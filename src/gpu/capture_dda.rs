//! DXGI Desktop Duplication 背板捕获（液态玻璃-DXGI 后端）。
//!
//! 复制会话仅声明 B8G8R8A8_UNORM：SDR 桌面按原格式输出，HDR 桌面（FP16 scRGB）
//! 由 DXGI 在系统端转换为 BGRA8，下游共享纹理管线无需感知格式差异。
//! 轮询线程使用同适配器上的独立 D3D11 设备与即时上下文，AcquireNextFrame
//! 不再与渲染线程的拷贝/围栏提交争锁。按脏区/移动区相关性过滤后，仅把 interest
//! 交叠盒（窗口所在区域）拷入三个 NT 共享纹理组成的有界池；纯指针更新与区域外
//! 更新不产生拷贝或唤醒。发布后的 Arc 帧租约禁止覆写，跨设备 GPU 访问再由
//! keyed mutex 保护：双方都只尝试 key=0、timeout=0，渲染线程忙时保留已呈现背板。
//! 池满只由生产线程短睡重试，并持有 DDA 当前帧，避免丢失静态桌面的最后一次更新。
//! 消费者在自己的设备上打开纹理视图，再沿用共享纹理管线拷进 D3D12 背板。
//! 会话（重）启动时尽力重新应用 WCA_EXCLUDED_FROM_DDA；部分系统会静默忽略
//! 该标志，此时捕获包含岛屿自身渲染内容，由液态玻璃的重度模糊掩盖，
//! 不做任何后端替换。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows62::Graphics::SizeInt32;
use windows62::Win32::Foundation::{CloseHandle, RECT, S_OK, WAIT_TIMEOUT};
use windows62::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX,
    D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Device1,
    ID3D11Device5, ID3D11DeviceContext4, ID3D11Texture2D,
};
use windows62::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows62::Win32::Graphics::Dxgi::{
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_MOVE_RECT,
    DXGI_SHARED_RESOURCE_READ, DXGI_SHARED_RESOURCE_WRITE, IDXGIAdapter, IDXGIDevice,
    IDXGIKeyedMutex, IDXGIOutput, IDXGIOutput1, IDXGIOutput5, IDXGIOutputDuplication,
    IDXGIResource, IDXGIResource1,
};
use windows62::Win32::Graphics::Gdi::HMONITOR;
use windows62::core::{Error, HRESULT, Interface, PCWSTR};

use super::Rect;
use super::capture::{FrameSource, Shared, intersects, lock};

/// AcquireNextFrame 的阻塞超时：桌面无更新时的轮询间隔，也决定停止响应粒度
/// （会话停机 join 最多阻塞调用方一个超时周期）。
const POLL_TIMEOUT_MS: u32 = 30;
/// 退避睡眠的分片粒度。
const STOP_CHECK_INTERVAL: Duration = Duration::from_millis(50);
/// 复制会话重建退避的起始与上限。
const REBUILD_BACKOFF_MIN: Duration = Duration::from_millis(100);
const REBUILD_BACKOFF_MAX: Duration = Duration::from_millis(2_000);
/// 池满或 GPU 尚未释放槽时，仅生产线程按此粒度重试并响应停止。
const BUFFER_RETRY_INTERVAL: Duration = Duration::from_millis(1);

/// 同一共享资源在两个独立设备上的视图；帧源的 Arc 同时充当池槽租约。
pub(super) struct DdaBuffer {
    /// 消费设备打开的纹理，只能在持有 try_read() 返回的 guard 时提交读取。
    pub(super) texture: ID3D11Texture2D,
    pub(super) size: (u32, u32),
    producer_texture: ID3D11Texture2D,
    producer_mutex: IDXGIKeyedMutex,
    consumer_mutex: IDXGIKeyedMutex,
}

impl DdaBuffer {
    fn new(
        producer_device: &ID3D11Device5,
        consumer_device: &ID3D11Device5,
        size: (u32, u32),
    ) -> windows62::core::Result<Self> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED_NTHANDLE | D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX)
                .0 as u32,
            ..Default::default()
        };
        let mut texture = None;
        // SAFETY: 描述符为单层 BGRA8 共享纹理，输出 Option 由本次调用初始化并拥有。
        unsafe { producer_device.CreateTexture2D(&desc, None, Some(&mut texture))? };
        let producer_texture = texture.ok_or_else(Error::empty)?;
        let producer_mutex = producer_texture.cast::<IDXGIKeyedMutex>()?;
        let resource = producer_texture.cast::<IDXGIResource1>()?;
        let consumer_device = consumer_device.cast::<ID3D11Device1>()?;
        // SAFETY: 共享资源存活；匿名 NT 句柄仅用于本进程跨设备导入，不传递安全描述符。
        let handle = unsafe {
            resource.CreateSharedHandle(
                None,
                (DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE).0,
                PCWSTR::null(),
            )?
        };
        // SAFETY: 句柄仍开启且有读写权限；导入成功后消费者纹理持有独立资源引用。
        let opened = unsafe { consumer_device.OpenSharedResource1::<ID3D11Texture2D>(handle) };
        // SAFETY: NT 句柄由上面的 CreateSharedHandle 独占创建；无论导入成功与否都关闭一次。
        let _ = unsafe { CloseHandle(handle) };
        let texture = opened?;
        let consumer_mutex = texture.cast::<IDXGIKeyedMutex>()?;
        Ok(Self {
            texture,
            size,
            producer_texture,
            producer_mutex,
            consumer_mutex,
        })
    }

    /// 不等待生产者 GPU；调用方须保留帧 Arc，并在提交读取及 Flush 后释放 guard。
    pub(super) fn try_read(&self) -> windows62::core::Result<Option<DdaReadGuard>> {
        Ok(KeyedMutexGuard::try_acquire(&self.consumer_mutex)?
            .map(|lease| DdaReadGuard { _lease: lease }))
    }
}

/// 消费者读租约；内部持有消费者 mutex 的克隆，Drop 以 key=0 交还访问权。
#[must_use = "读取共享纹理期间必须持有此 guard"]
pub(super) struct DdaReadGuard {
    _lease: KeyedMutexGuard,
}

/// 两端共用的互斥租约；显式释放用于生产端检查错误，提前返回仍由 Drop 兜底。
struct KeyedMutexGuard {
    mutex: Option<IDXGIKeyedMutex>,
}

impl KeyedMutexGuard {
    fn try_acquire(mutex: &IDXGIKeyedMutex) -> windows62::core::Result<Option<Self>> {
        // SAFETY: mutex 为存活的 COM 接口；直接调用同签名 vtable 保留原始 HRESULT。
        // 生成的 AcquireSync 包装把正数 WAIT_TIMEOUT/WAIT_ABANDONED 也当成 Ok，不能使用。
        let status = unsafe { (mutex.vtable().AcquireSync)(mutex.as_raw(), 0, 0) };
        Ok(keyed_mutex_acquired(status)?.then(|| Self {
            mutex: Some(mutex.clone()),
        }))
    }

    fn release(mut self) -> windows62::core::Result<()> {
        let Some(mutex) = self.mutex.take() else {
            return Ok(());
        };
        // SAFETY: 仅 S_OK 才建立租约；取走接口确保显式释放与 Drop 不会重复 ReleaseSync。
        unsafe { mutex.ReleaseSync(0) }
    }
}

impl Drop for KeyedMutexGuard {
    fn drop(&mut self) {
        if let Some(mutex) = self.mutex.take() {
            // SAFETY: 租约尚未释放，mutex 克隆保证 COM 接口存活；两端均以 key=0 交还。
            if let Err(error) = unsafe { mutex.ReleaseSync(0) } {
                log::warn!("DDA 共享纹理互斥租约释放失败: {error}");
            }
        }
    }
}

/// 仅 S_OK 表示获得所有权；WAIT_ABANDONED 与其它非零结果必须显式进入错误分支。
fn keyed_mutex_acquired(status: HRESULT) -> windows62::core::Result<bool> {
    if status == S_OK {
        Ok(true)
    } else if status.0 == WAIT_TIMEOUT.0 as i32 {
        Ok(false)
    } else {
        Err(Error::from_hresult(status))
    }
}

fn create_buffer_pool(
    producer_device: &ID3D11Device5,
    consumer_device: &ID3D11Device5,
    size: (u32, u32),
) -> windows62::core::Result<[Arc<DdaBuffer>; 3]> {
    let create = || DdaBuffer::new(producer_device, consumer_device, size).map(Arc::new);
    Ok([create()?, create()?, create()?])
}

/// 池不创建 Weak，且仅由 worker 修改；计数为 1 后外部已无法再克隆该槽的帧租约。
fn slot_is_unleased<T>(slot: &Arc<T>) -> bool {
    Arc::strong_count(slot) == 1
}

fn try_write_buffer(
    pool: &[Arc<DdaBuffer>; 3],
) -> windows62::core::Result<Option<(Arc<DdaBuffer>, KeyedMutexGuard)>> {
    for buffer in pool {
        if !slot_is_unleased(buffer) {
            continue;
        }
        // CPU 租约已结束不代表 GPU 已读完；零超时再确认跨设备访问权。
        if let Some(guard) = KeyedMutexGuard::try_acquire(&buffer.producer_mutex)? {
            return Ok(Some((Arc::clone(buffer), guard)));
        }
    }
    Ok(None)
}

/// DDA 捕获会话：输出定位一次，复制会话由轮询线程在失效时自行重建。
pub(super) struct DdaSession {
    monitor: HMONITOR,
    origin: (i32, i32),
    rate_hz: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl DdaSession {
    /// 在窗口所在显示器对应的输出上启动 DDA 捕获轮询线程。
    pub(super) fn start(
        hwnd_raw: isize,
        monitor: HMONITOR,
        shared: &Arc<Shared>,
        rate_hz: u32,
        device: &ID3D11Device5,
    ) -> Result<Self, String> {
        // 会话（重）启动时重新应用排除标志：应用层只在样式切换时设置一次，DWM
        // 可能因窗口属性变动丢失；尽力而为，设置结果不影响会话启动
        if !super::set_excluded_from_dda(hwnd_raw, true) {
            log::warn!("WCA_EXCLUDED_FROM_DDA 设置失败，DDA 捕获将包含岛屿自身");
        }
        let dxgi_device: IDXGIDevice = device
            .cast()
            .map_err(|error| format!("捕获 DXGI 设备不可用: {error}"))?;
        // SAFETY: 设备存活，返回其所属适配器。
        let adapter: IDXGIAdapter = unsafe { dxgi_device.GetAdapter() }
            .map_err(|error| format!("捕获适配器获取失败: {error}"))?;
        // SAFETY: 仅读取消费设备所属适配器的 LUID，生产设备必须在同一适配器上创建。
        let adapter_desc = unsafe { adapter.GetDesc() }
            .map_err(|error| format!("捕获适配器描述获取失败: {error}"))?;
        let luid = u64::from(adapter_desc.AdapterLuid.LowPart)
            | (u64::from(adapter_desc.AdapterLuid.HighPart as u32) << 32);
        let (producer_device, producer_context) = super::capture::create_device(luid)?;
        let output = find_output(&adapter, monitor)?;
        let duplication = create_duplication(&output, &producer_device)?;
        let origin = {
            // SAFETY: output 由适配器枚举拥有，desc 为输出结构。
            let desc = unsafe { output.GetDesc() }
                .map_err(|error| format!("输出描述获取失败: {error}"))?;
            (desc.DesktopCoordinates.left, desc.DesktopCoordinates.top)
        };
        // SAFETY: 仅读取复制会话描述，用于记录分辨率。
        let desc = unsafe { duplication.GetDesc() };
        log::info!(
            "DXGI 背板捕获已启动：{}x{} 格式 {:?}",
            desc.ModeDesc.Width,
            desc.ModeDesc.Height,
            desc.ModeDesc.Format
        );
        let rate_hz = Arc::new(AtomicU32::new(rate_hz));
        let stop = Arc::new(AtomicBool::new(false));
        let worker = Worker {
            hwnd_raw,
            origin,
            shared: shared.clone(),
            adapter_luid: luid,
            producer_device,
            producer_context,
            consumer_device: device.clone(),
            output,
            duplication: Some(duplication),
            buffers: None,
            rate_hz: Arc::clone(&rate_hz),
            stop: Arc::clone(&stop),
            backoff: REBUILD_BACKOFF_MIN,
            last_wake: Instant::now(),
            deferred_wake: None,
            dirty_buf: Vec::new(),
            move_buf: Vec::new(),
            fresh_session: true,
            format_warned: false,
        };
        let handle = std::thread::Builder::new()
            .name("backdrop-dda".to_string())
            .spawn(move || worker.run())
            .map_err(|error| format!("DDA 捕获线程启动失败: {error}"))?;
        Ok(Self {
            monitor,
            origin,
            rate_hz,
            stop,
            worker: Some(handle),
        })
    }

    pub(super) fn monitor(&self) -> HMONITOR {
        self.monitor
    }

    pub(super) fn origin(&self) -> (i32, i32) {
        self.origin
    }

    pub(super) fn sync_rate(&self, rate_hz: u32) {
        self.rate_hz.store(rate_hz, Ordering::Release);
    }
}

impl Drop for DdaSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// 轮询线程独占生产设备/即时上下文；消费者设备仅用于打开共享资源，不访问其上下文。
struct Worker {
    hwnd_raw: isize,
    /// 输出左上角的桌面坐标，全帧兜底拷贝时作为共享纹理原点发布。
    origin: (i32, i32),
    shared: Arc<Shared>,
    adapter_luid: u64,
    producer_device: ID3D11Device5,
    producer_context: ID3D11DeviceContext4,
    consumer_device: ID3D11Device5,
    output: IDXGIOutput,
    duplication: Option<IDXGIOutputDuplication>,
    /// 当前尺寸的固定三槽池；latest 或消费端持有 Arc 的槽绝不覆写。
    buffers: Option<[Arc<DdaBuffer>; 3]>,
    rate_hz: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    backoff: Duration,
    last_wake: Instant,
    /// 节流窗内攒下的补发唤醒时刻；窗口结束时补发一次，突发末帧不被吞。
    deferred_wake: Option<Instant>,
    /// 帧脏区元数据缓冲，跨帧复用避免高频分配。
    dirty_buf: Vec<RECT>,
    /// 帧移动区元数据缓冲，跨帧复用避免高频分配。
    move_buf: Vec<DXGI_OUTDUPL_MOVE_RECT>,
    /// 复制会话（重）建后是否尚未处理过任何帧；首帧整幅放行。
    fresh_session: bool,
    /// 帧格式告警是否已输出（只告警一次，避免每帧刷屏）。
    format_warned: bool,
}

impl Worker {
    fn run(mut self) {
        loop {
            if self.stop.load(Ordering::Acquire) {
                return;
            }
            self.fire_deferred_wake();
            let Some(duplication) = self.duplication.clone() else {
                self.rebuild();
                continue;
            };
            let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;
            // SAFETY: 复制会话存活；输出 Option 由本次调用初始化并拥有。
            // 有补发唤醒待触发时把超时截止到补发时刻，保证空闲时准时醒来补发。
            match unsafe {
                duplication.AcquireNextFrame(self.wake_wait_ms(), &mut frame_info, &mut resource)
            } {
                // 桌面无更新，继续等待
                Err(error) if error.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
                // 模式切换/安全桌面/并发上限等：丢弃会话，退避重建
                Err(error) => {
                    log::info!("DXGI 背板捕获会话失效，稍后重建: {error}");
                    self.duplication = None;
                    continue;
                }
                Ok(()) => {}
            }
            // 脏区与移动区必须在 ReleaseFrame 之前读取；相关性在拷贝之前判断，
            // 不相关的桌面更新不再产生拷贝与唤醒。interest 为空表示渲染端尚未
            // 确认本会话（其写入依赖先看到帧源），此时必须放行走全帧兜底，
            // 否则「等 interest 才产 source、等 source 才写 interest」互相死锁
            let dirty_rects = read_frame_rects(
                frame_info.TotalMetadataBufferSize,
                &mut self.dirty_buf,
                |size, pointer, required| unsafe {
                    duplication.GetFrameDirtyRects(size, pointer, required)
                },
            );
            let move_rects = read_frame_rects(
                frame_info.TotalMetadataBufferSize,
                &mut self.move_buf,
                |size, pointer, required| unsafe {
                    duplication.GetFrameMoveRects(size, pointer, required)
                },
            );
            // 会话（重）建后的首帧整幅放行：重建后内容口径（分辨率/内容尺寸）立即恢复
            let fresh_session = self.fresh_session;
            self.fresh_session = false;
            // 空元数据且无呈现的帧是纯指针更新（形状变化不产生像素，位置变化不经
            // 桌面图像），跳过拷贝与唤醒；其余空元数据帧按整幅更新放行
            let pointer_only = !fresh_session
                && frame_info.LastPresentTime == 0
                && dirty_rects.is_empty()
                && move_rects.is_empty();
            let interest = *lock(&self.shared.interest);
            let interest_ready = interest.right > interest.left && interest.bottom > interest.top;
            let relevant = !interest_ready
                || (!pointer_only
                    && (dirty_rects.is_empty() && move_rects.is_empty()
                        || dirty_rects
                            .iter()
                            .any(|rect| intersects(rect_bounds(rect), interest))
                        || move_rects.iter().any(|move_rect| {
                            intersects(rect_bounds(&move_rect.DestinationRect), interest)
                        })));
            let copied = relevant
                && resource
                    .and_then(|resource| resource.cast::<ID3D11Texture2D>().ok())
                    .is_some_and(|texture| self.copy_frame(&texture, &interest));
            // SAFETY: 帧已处理完毕，释放后表面交还 DWM；拷贝命令已提交到上下文。
            let _ = unsafe { duplication.ReleaseFrame() };
            if copied {
                self.publish_frame();
            }
        }
    }

    /// 复制会话缺失时按退避重建；等待期间分片响应停止标志。
    fn rebuild(&mut self) {
        if !sleep_interruptible(self.backoff, &self.stop) {
            return;
        }
        if !super::set_excluded_from_dda(self.hwnd_raw, true) {
            log::warn!("WCA_EXCLUDED_FROM_DDA 重新应用失败，DDA 捕获将包含岛屿自身");
        }
        let duplication = self
            .ensure_producer_device()
            .and_then(|()| create_duplication(&self.output, &self.producer_device));
        match duplication {
            Ok(duplication) => {
                self.duplication = Some(duplication);
                self.backoff = REBUILD_BACKOFF_MIN;
                self.fresh_session = true;
            }
            Err(error) => {
                log::info!("DXGI 背板复制会话重建失败: {error}");
                self.backoff = (self.backoff * 2).min(REBUILD_BACKOFF_MAX);
            }
        }
    }

    fn ensure_producer_device(&mut self) -> Result<(), String> {
        // SAFETY: 仅读取 worker 独占生产设备的移除状态。
        if let Err(error) = unsafe { self.producer_device.GetDeviceRemovedReason() } {
            // 独立设备的故障不会被渲染设备健康检查发现，不能永久用失效设备重试复制会话。
            log::warn!("DDA 生产设备已失效，重建设备与纹理池: {error}");
            let (device, context) = super::capture::create_device(self.adapter_luid)?;
            self.buffers = None;
            self.producer_device = device;
            self.producer_context = context;
        }
        Ok(())
    }

    /// 把新桌面帧的 interest 交叠盒拷入空闲池槽，完成提交与互斥交接后才原子发布。
    ///
    /// interest 为空（渲染端尚未写入）时回退全帧拷贝，保持启动期行为。
    /// 只拷贝窗口所在区域把每帧 GPU 拷贝量从全桌面（4K 约 31.6MB）降到 interest
    /// 盒（约 0.1MB），避免以桌面刷新率全速执行的大拷贝与主线程渲染争抢 GPU。
    fn copy_frame(&mut self, texture: &ID3D11Texture2D, interest: &Rect) -> bool {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: desc 为输出结构，由本次调用初始化。
        unsafe { texture.GetDesc(&mut desc) };
        // 帧纹理格式运行时检查：桌面为 HDR（FP16）时复制描述符仍报 FP16，但
        // 两条复制路径交付的帧都应已转换为 BGRA8；异常格式直接拒绝本帧
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            if !self.format_warned {
                self.format_warned = true;
                log::warn!("DDA 帧格式异常: {:?}，跳过拷贝", desc.Format);
            }
            return false;
        }
        // interest 盒裁剪到帧范围；完全落在帧外时本帧无事可做
        let interest_box = if interest.right > interest.left && interest.bottom > interest.top {
            let left = interest.left.clamp(0, desc.Width as i32);
            let top = interest.top.clamp(0, desc.Height as i32);
            let right = interest.right.clamp(0, desc.Width as i32);
            let bottom = interest.bottom.clamp(0, desc.Height as i32);
            if right <= left || bottom <= top {
                return false;
            }
            Some(D3D11_BOX {
                left: left as u32,
                top: top as u32,
                front: 0,
                right: right as u32,
                bottom: bottom as u32,
                back: 1,
            })
        } else {
            None
        };
        let (width, height) = match &interest_box {
            Some(box_) => (box_.right - box_.left, box_.bottom - box_.top),
            None => (desc.Width, desc.Height),
        };
        // 共享纹理左上角的桌面坐标：全帧兜底为输出原点，裁剪盒为其偏移后的原点
        let texture_origin = match &interest_box {
            Some(box_) => (
                self.origin.0 + box_.left as i32,
                self.origin.1 + box_.top as i32,
            ),
            None => self.origin,
        };
        let size = (width, height);
        let size_matches = self
            .buffers
            .as_ref()
            .is_some_and(|pool| pool[0].size == size);
        if !size_matches {
            match create_buffer_pool(&self.producer_device, &self.consumer_device, size) {
                Ok(pool) => self.buffers = Some(pool),
                Err(error) => {
                    log::warn!("DDA 共享帧纹理池创建失败: {error}");
                    return false;
                }
            }
        }
        let (buffer, guard) = loop {
            if self.stop.load(Ordering::Acquire) {
                return false;
            }
            // 重试期间仍补发先前帧的尾帧唤醒，不能因池满使消费者一直休眠。
            self.fire_deferred_wake();
            let Some(pool) = self.buffers.as_ref() else {
                return false;
            };
            match try_write_buffer(pool) {
                Ok(Some(lease)) => break lease,
                Ok(None) => std::thread::sleep(BUFFER_RETRY_INTERVAL),
                Err(error) => {
                    log::warn!("DDA 共享纹理写租约获取失败，重建捕获: {error}");
                    self.buffers = None;
                    self.duplication = None;
                    return false;
                }
            }
            // 不返回 run()/ReleaseFrame：持有当前桌面帧直到拷贝成功或停止，
            // 否则静态桌面的最后一帧可能永远不会由 AcquireNextFrame 再次交付。
        };
        // SAFETY: 拷贝盒位于源纹理内且与目标尺寸一致；生产上下文由 worker 独占。
        // 槽仅由池与本次写租约持有，且已取得生产端 keyed mutex，不会覆写任何已发布帧。
        unsafe {
            match &interest_box {
                Some(box_) => self.producer_context.CopySubresourceRegion(
                    &buffer.producer_texture,
                    0,
                    0,
                    0,
                    0,
                    texture,
                    0,
                    Some(box_),
                ),
                None => self
                    .producer_context
                    .CopyResource(&buffer.producer_texture, texture),
            }
            // 先提交 GPU 写，再交还互斥访问权；消费者仍以零超时确认写入已经完成。
            self.producer_context.Flush();
        }
        if let Err(error) = guard.release() {
            log::warn!("DDA 共享纹理写租约释放失败，重建捕获: {error}");
            self.buffers = None;
            self.duplication = None;
            return false;
        }
        *lock(&self.shared.content) = SizeInt32 {
            Width: width as i32,
            Height: height as i32,
        };
        // 图像、原点、序号一起发布；尺寸变化时旧池仍由旧帧 Arc 保活，不修改旧帧。
        let mut latest = lock(&self.shared.latest);
        latest.source = Some(FrameSource::Dda {
            buffer,
            origin: texture_origin,
        });
        latest.sequence += 1;
        latest.frame_at = Some(Instant::now());
        true
    }

    /// 帧已在 copy_frame 中原子发布，此处只按速率节流唤醒渲染线程。
    ///
    /// 被节流的只有唤醒：窗内的唤醒推迟到窗口结束补发而不是丢弃，突发末帧
    /// 也能到达渲染端。补发不再递增序号，后续帧的拷贝与发布不受影响。
    fn publish_frame(&mut self) {
        let rate_hz = self.rate_hz.load(Ordering::Acquire).max(1);
        let min_interval = Duration::from_millis(1000 / u64::from(rate_hz));
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_wake);
        if elapsed < min_interval {
            // 只保留最早的补发时刻；窗口结束前统一醒来发一次
            if self.deferred_wake.is_none() {
                self.deferred_wake = Some(now + (min_interval - elapsed));
            }
            return;
        }
        self.fire_wake();
    }

    /// 唤醒渲染线程并记录唤醒时刻（节流窗口基准），常规路径与补发路径共用。
    fn fire_wake(&mut self) {
        self.last_wake = Instant::now();
        if !self.shared.pending.swap(true, Ordering::AcqRel) {
            crate::gpu::wake();
        }
    }

    /// 补发节流窗内攒下的唤醒；突发末帧的唤醒不再被节流丢弃。
    fn fire_deferred_wake(&mut self) {
        let Some(deadline) = self.deferred_wake else {
            return;
        };
        if Instant::now() < deadline {
            return;
        }
        self.deferred_wake = None;
        self.fire_wake();
    }

    /// AcquireNextFrame 的等待时长：无补发时用常规轮询间隔；有补发时截止到
    /// 补发时刻（至少 1ms），空闲桌面下也能准时醒来补发。
    fn wake_wait_ms(&self) -> u32 {
        self.deferred_wake.map_or(POLL_TIMEOUT_MS, |deadline| {
            let remaining = deadline.saturating_duration_since(Instant::now());
            (remaining.as_millis() as u32 + 1).min(POLL_TIMEOUT_MS)
        })
    }
}

/// 读取帧元数据矩形（脏区或移动区）；必须在 ReleaseFrame 之前调用，复用调用方
/// 缓冲避免高频分配，失败或无数据时清空后返回空切片。
///
/// TotalMetadataBufferSize 是移动区与脏区元数据的总上限，按元素大小换算的
/// 容量对任意一次调用都必然足够。
fn read_frame_rects<T: Default + Clone>(
    total_metadata: u32,
    buffer: &mut Vec<T>,
    fill: impl FnOnce(u32, *mut T, &mut u32) -> windows62::core::Result<()>,
) -> &[T] {
    if total_metadata == 0 {
        buffer.clear();
        return &[];
    }
    let element_size = std::mem::size_of::<T>();
    let capacity = total_metadata as usize / element_size + 1;
    buffer.clear();
    buffer.resize(capacity, T::default());
    let mut required: u32 = 0;
    // SAFETY: 缓冲区不小于元数据总上限；所需字节数写入 required。
    if let Err(error) = fill(
        (buffer.len() * element_size) as u32,
        buffer.as_mut_ptr(),
        &mut required,
    ) {
        log::debug!("读取帧元数据失败: {error}");
        buffer.clear();
        return &[];
    }
    let count = (required as usize / element_size).min(buffer.len());
    buffer.truncate(count);
    buffer
}

/// RECT → 输出坐标系下的屏幕像素矩形。
fn rect_bounds(rect: &RECT) -> Rect {
    Rect {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    }
}

/// 在适配器上查找包含指定显示器的输出。
fn find_output(adapter: &IDXGIAdapter, monitor: HMONITOR) -> Result<IDXGIOutput, String> {
    for index in 0_u32.. {
        // SAFETY: adapter 存活；枚举越界返回 Err 即结束。
        let output = match unsafe { adapter.EnumOutputs(index) } {
            Ok(output) => output,
            Err(_) => break,
        };
        // SAFETY: output 由本次枚举拥有，desc 为输出结构。
        if let Ok(desc) = unsafe { output.GetDesc() }
            && desc.Monitor == monitor
        {
            return Ok(output);
        }
    }
    Err("显示器对应的 DXGI 输出不在捕获适配器上".to_string())
}

/// 在输出上创建桌面复制会话；优先 DuplicateOutput1（仅声明 BGRA8），失败时
/// 回退旧版 DuplicateOutput（文档保证恒定转换为 32 位 BGRA）。
///
/// 注意：复制描述符的 ModeDesc.Format 始终是桌面原生格式（HDR 桌面下为 FP16），
/// 而格式转换发生在 AcquireNextFrame 交付的帧上，因此这里不做描述符级格式
/// 校验（否则 HDR 桌面下会话永远起不来），改由 copy_frame 对实际收到的帧
/// 纹理格式做运行时检查。
fn create_duplication(
    output: &IDXGIOutput,
    device: &ID3D11Device5,
) -> Result<IDXGIOutputDuplication, String> {
    if let Ok(output5) = output.cast::<IDXGIOutput5>() {
        // SAFETY: device 与 output 属于同一适配器且均存活。
        match unsafe { output5.DuplicateOutput1(device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]) } {
            Ok(duplication) => return Ok(duplication),
            Err(error) => {
                log::warn!("DuplicateOutput1 不可用，回退旧版 DuplicateOutput: {error}");
            }
        }
    }
    let output1: IDXGIOutput1 = output
        .cast()
        .map_err(|error| format!("IDXGIOutput1 不可用: {error}"))?;
    // SAFETY: device 与 output 属于同一适配器且均存活。
    let duplication = unsafe { output1.DuplicateOutput(device) }
        .map_err(|error| format!("桌面复制会话创建失败: {error}"))?;
    Ok(duplication)
}

/// 分片睡眠，期间响应停止标志；返回 false 表示线程应退出。
fn sleep_interruptible(total: Duration, stop: &AtomicBool) -> bool {
    let deadline = Instant::now() + total;
    loop {
        if stop.load(Ordering::Acquire) {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        std::thread::sleep(STOP_CHECK_INTERVAL.min(deadline - now));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows62::Win32::Foundation::{E_FAIL, S_FALSE, WAIT_ABANDONED};

    #[test]
    fn keyed_mutex_accepts_only_s_ok() {
        assert!(keyed_mutex_acquired(S_OK).unwrap());
        for status in [
            S_FALSE,
            HRESULT(WAIT_ABANDONED.0 as i32),
            E_FAIL,
            DXGI_ERROR_WAIT_TIMEOUT,
        ] {
            assert_eq!(keyed_mutex_acquired(status).unwrap_err().code(), status);
        }
    }

    #[test]
    fn keyed_mutex_timeout_does_not_grant_a_lease() {
        let status = HRESULT(WAIT_TIMEOUT.0 as i32);
        // 普通 HRESULT 成功判别会误认为超时已获得互斥锁。
        assert!(status.is_ok());
        assert!(!keyed_mutex_acquired(status).unwrap());
    }

    #[test]
    fn pool_slot_requires_exclusive_arc_ownership() {
        let pool = [Arc::new(0_u8), Arc::new(1_u8), Arc::new(2_u8)];
        assert!(pool.iter().all(slot_is_unleased));
        let mut latest = Arc::clone(&pool[0]);
        let reading = Arc::clone(&latest);
        assert!(!slot_is_unleased(&pool[0]));

        // latest 已换到下一槽，旧帧只要还被消费就仍不能覆写。
        latest = Arc::clone(&pool[1]);
        assert!(!slot_is_unleased(&pool[0]));
        assert!(!slot_is_unleased(&pool[1]));
        assert!(slot_is_unleased(&pool[2]));
        drop(reading);
        assert!(slot_is_unleased(&pool[0]));
        drop(latest);
        assert!(pool.iter().all(slot_is_unleased));
    }
}
