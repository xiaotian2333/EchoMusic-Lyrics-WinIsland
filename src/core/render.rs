use std::cell::RefCell;
use std::sync::Arc;
use std::time::Duration;

use skia_safe::canvas::SrcRectConstraint;
use skia_safe::{
    Canvas, ClipOp, Color, FilterMode, ISize, MipmapMode, Paint, RRect, Rect, SamplingOptions,
    Surface as SkSurface, image_filters, surfaces,
};
use softbuffer::Surface;
use winit::window::Window;

use crate::core::config::{
    DockPosition, ISLAND_STYLE_LIQUID_GLASS_DXGI, ISLAND_STYLE_LIQUID_GLASS_WGC, LyricsFilterScope,
    PADDING, TOP_OFFSET, is_liquid_glass_style,
};
use crate::core::i18n::tr;
use crate::core::lyrics::LyricCharacter;
use crate::core::media_info::MediaInfo;
use crate::icons::controls::draw_play_button;
use crate::icons::volume::draw_volume_icon;
use crate::ui::expanded::music_view::{
    DrawMusicPageParams, draw_music_page, draw_text_cached, get_cached_media_image,
    get_cached_media_image_with_key, get_media_palette, get_visualizer_hit_rect,
};
use crate::ui::expanded::spectrum::{
    DrawVisualizerParams, VizSlot, default_spectrum_fill, draw_visualizer, get_media_spectrum_fill,
};
use crate::ui::expanded::widget_view::draw_widget_page;
use crate::utils::backdrop::{
    get_blurred_cover_background, get_dynamic_bg_color, get_last_valid_color, get_mica_background,
};
use crate::utils::color::{
    LyricGradientOptions, PLAYED_FALLBACK_COLOR, color_with_alpha, liquid_unplayed_color,
    lyric_boundary_gradient_shader, pick_played_color,
};
use crate::utils::font::{DrawTextCachedParams, FontManager};
use crate::utils::glass::get_glass_background;
use crate::utils::liquid_glass::{
    Backdrop as LiquidBackdrop, LiquidGlassDrawParams, LiquidGlassParams, backdrop_luminance,
    display_luminance, draw_liquid_glass_with_backdrop, get_liquid_glass_background,
};

thread_local! {
    static SK_SURFACE: RefCell<Option<SkSurface>> = const { RefCell::new(None) };
    static MINI_COVER_ROTATION: RefCell<f32> = const { RefCell::new(0.0) };
    static CHAR_LIFT_ANIM: RefCell<f32> = const { RefCell::new(1.0) };
    static LAST_CHAR_IDX: RefCell<Option<usize>> = const { RefCell::new(None) };

}

/// 歌词切换动画的模糊强度上限（与 WinIsland 一致）。
const LYRIC_TRANSITION_BLUR_SIGMA: f32 = 6.0;
/// 模糊的横向系数；纵向取满强度，形成纵向拖影（与 WinIsland 一致）。
const LYRIC_TRANSITION_BLUR_X_SCALE: f32 = 0.25;
/// 歌词切换时旧行滑出、新行滑入的位移（与 WinIsland 一致）。
const LYRIC_TRANSITION_OFFSET: f32 = 10.0;
/// 低于该模糊量时不再生成图像滤镜。
const MIN_BLUR_SIGMA: f32 = 0.1;
/// 逐字上浮动画速度，按 dt/60 归一化；4.0 约等于 0.25 秒完成一次上浮。
///
/// 三种切换动画共用同一速度：早期实现里带模糊的分支取了 0.25，比这慢 16 倍，
/// 当前字在唱完前几乎不动，换字时直接跳到已上浮位置，看起来像瞬移。
const CHAR_LIFT_SPEED: f32 = 4.0;

/// dynamic 样式背景动画的时间基准：进程内单调时钟，NTP 校时不会引起相位跳变。
static ANIMATION_EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// 歌词切换进度缓动：WinIsland 使用 smoothstep 让进出更自然。
fn lyric_transition_progress(progress: f32) -> f32 {
    let progress = progress.clamp(0.0, 1.0);
    progress * progress * (3.0 - 2.0 * progress)
}

/// 歌词切换动画参数：模糊强度、滑出位移、旧行透明度、新行透明度。
///
/// 与 WinIsland 一致：blur 与 slide 共用 10px 位移，blur 额外叠加模糊；
/// fade 无位移无模糊，旧行在前半段淡出、新行在后半段淡入。
fn lyric_transition_style(mode: &str, progress: f32) -> (f32, f32, f32, f32) {
    let transition = lyric_transition_progress(progress);
    match mode {
        "slide" => (0.0, LYRIC_TRANSITION_OFFSET, 1.0 - transition, transition),
        "fade" => (
            0.0,
            0.0,
            1.0 - lyric_transition_progress(progress * 2.0),
            lyric_transition_progress(progress * 2.0 - 1.0),
        ),
        _ => (
            LYRIC_TRANSITION_BLUR_SIGMA,
            LYRIC_TRANSITION_OFFSET,
            1.0 - transition,
            transition,
        ),
    }
}

/// 按 WinIsland 的模糊参数（横向 1/4、纵向满强度）生成歌词切换滤镜。
fn lyric_transition_blur_filter(sigma: f32) -> Option<skia_safe::ImageFilter> {
    if sigma <= MIN_BLUR_SIGMA {
        return None;
    }
    image_filters::blur(
        (sigma * LYRIC_TRANSITION_BLUR_X_SCALE, sigma),
        None,
        None,
        None,
    )
}

pub struct DrawVolumeHintParams<'a> {
    pub canvas: &'a Canvas,
    pub offset_x: f32,
    pub offset_y: f32,
    pub w: f32,
    pub h: f32,
    pub scale: f32,
    /// 提示整体透明度（显示期 1.0，淡出期递减）
    pub alpha: f32,
    /// 当前音量值 0-音量上限（协议绝对上限 300）
    pub volume: f32,
    /// 音量上限：外部软件未上报时默认 100，超出 100 的部分以橙色覆盖提示
    pub volume_max: f32,
    pub color: Color,
}

/// 音量超出 100 部分的覆盖提示色（iOS 橙），深色岛背景上与常规文字色区分明显
const VOLUME_OVER_LIMIT_COLOR: Color = Color::from_rgb(0xFF, 0x9F, 0x0A);

/// 非展开态滚轮调音量时的音量提示：图标 + 标签 + 胶囊音量条，
/// 几何与上游 WinIsland 一致；显示期间替代 mini 原内容。
pub fn draw_volume_hint(params: DrawVolumeHintParams<'_>) {
    let DrawVolumeHintParams {
        canvas,
        offset_x,
        offset_y,
        w,
        h,
        scale,
        alpha,
        volume,
        volume_max,
        color,
    } = params;
    let alpha_u8 = (alpha.clamp(0.0, 1.0) * 255.0) as u8;
    if alpha_u8 == 0 {
        return;
    }
    let center_y = offset_y + h / 2.0;

    draw_volume_icon(
        canvas,
        offset_x + 21.0 * scale,
        center_y,
        alpha_u8,
        20.0 * scale,
        volume / 100.0,
        color,
    );

    let label = tr("volume");
    let label_size = 12.0 * scale;
    let label_x = offset_x + 37.0 * scale;
    let label_w = FontManager::global().measure_text_cached(
        &label,
        label_size,
        skia_safe::FontStyle::normal(),
    );
    let mut label_paint = Paint::default();
    label_paint.set_anti_alias(true);
    label_paint.set_color(Color::from_argb(alpha_u8, color.r(), color.g(), color.b()));
    draw_text_cached(DrawTextCachedParams {
        canvas,
        text: &label,
        x: label_x,
        y: center_y + 4.0 * scale,
        size: label_size,
        bold: false,
        paint: &label_paint,
    });

    let track_left = label_x + 11.0 * scale + label_w;
    let track_right = offset_x + w - 14.0 * scale;
    let track_w = (track_right - track_left).max(1.0);
    let track_h = 4.0 * scale;
    let track_y = center_y - track_h / 2.0;

    let mut track_paint = Paint::default();
    track_paint.set_anti_alias(true);
    track_paint.set_color(Color::from_argb(
        (alpha_u8 as f32 * 0.28) as u8,
        color.r(),
        color.g(),
        color.b(),
    ));
    canvas.draw_rrect(
        RRect::new_rect_xy(
            Rect::from_xywh(track_left, track_y, track_w, track_h),
            track_h / 2.0,
            track_h / 2.0,
        ),
        &track_paint,
    );

    if volume > 0.0 {
        let fill_w = (track_w * (volume.min(100.0) / 100.0)).max(track_h);
        let mut fill_paint = Paint::default();
        fill_paint.set_anti_alias(true);
        fill_paint.set_color(Color::from_argb(alpha_u8, color.r(), color.g(), color.b()));
        canvas.draw_rrect(
            RRect::new_rect_xy(
                Rect::from_xywh(track_left, track_y, fill_w, track_h),
                track_h / 2.0,
                track_h / 2.0,
            ),
            &fill_paint,
        );

        // 音量超过常规区（100）时，超出部分按增益区间（100→上限）从右端往左
        // 以橙色覆盖渲染，到达上限时覆盖整条轨道
        if volume > 100.0 && volume_max > 100.0 {
            let boost_ratio = ((volume - 100.0) / (volume_max - 100.0)).min(1.0);
            let boost_w = (track_w * boost_ratio).max(track_h);
            let mut boost_paint = Paint::default();
            boost_paint.set_anti_alias(true);
            boost_paint.set_color(Color::from_argb(
                alpha_u8,
                VOLUME_OVER_LIMIT_COLOR.r(),
                VOLUME_OVER_LIMIT_COLOR.g(),
                VOLUME_OVER_LIMIT_COLOR.b(),
            ));
            canvas.draw_rrect(
                RRect::new_rect_xy(
                    Rect::from_xywh(track_right - boost_w, track_y, boost_w, track_h),
                    track_h / 2.0,
                    track_h / 2.0,
                ),
                &boost_paint,
            );
        }
    }
}

#[derive(Clone, Copy)]
pub struct LayoutParams {
    pub current_w: f32,
    pub current_h: f32,
    pub current_r: f32,
    pub os_w: u32,
    pub os_h: u32,
    pub sigmas: (f32, f32),
    pub expansion_progress: f32,
    pub view_offset: f32,
    pub non_expanded_scale: f32,
    pub expanded_scale: f32,
    pub hide_progress: f32,
    pub dock_position: DockPosition,
}

pub struct MediaParams<'a> {
    pub media: &'a MediaInfo,
    pub music_active: bool,
}

pub struct LyricsParams<'a> {
    pub current_lyric: &'a str,
    pub old_lyric: &'a str,
    /// 旧行的逐字状态；Some 时过渡动画期间旧行保持已唱/未唱配色而不是退化成纯色
    pub old_chars: Option<OldLyricChars<'a>>,
    pub lyric_transition: f32,
    pub lyric_scroll_active: bool,
    pub lyric_scroll_offset: f32,
    pub lyric_scroll_loop: bool,
    pub lyric_scroll_loop_gap: f32,
    pub current_characters: Option<&'a [LyricCharacter]>,
    pub current_char_idx: Option<usize>,
    pub current_char_progress: Option<f32>,
    pub char_color_unplayed: Option<Color>,
    pub char_color_played: Option<Color>,
    pub char_gradient: LyricGradientOptions,
    pub char_highlight: bool,
    pub char_lift_animation: bool,
}

/// 旧行（正在离场的那一行）的逐字状态快照。
pub struct OldLyricChars<'a> {
    pub characters: &'a [LyricCharacter],
    pub char_idx: usize,
    pub char_progress: f32,
}

pub struct WindowParams {
    pub win_x: i32,
    pub win_y: i32,
    pub monitor_x: i32,
    pub monitor_y: i32,
    pub monitor_w: u32,
    pub monitor_h: u32,
}

pub struct StyleParams<'a> {
    pub island_style: &'a str,
    pub use_blur: bool,
    pub font_size: f32,
    pub mini_cover_shape: &'a str,
    pub expanded_cover_shape: &'a str,
    pub cover_rotate: bool,
    pub mini_controls: bool,
    pub lyrics_delay: f64,
    pub lyrics_filter_scope: LyricsFilterScope,
    pub lyrics_filter_regex: Option<&'a regex::Regex>,
    pub dt: f32,
    pub liquid_glass_blur: f32,
    pub liquid_glass_refraction: f32,
    pub liquid_glass_dispersion: f32,
    pub liquid_glass_tint: f32,
    pub liquid_glass_siri: bool,
    /// 液态玻璃兼容模式：岛对截图可见、背景由放大镜提供，GDI 取色会采到岛屿自身
    pub liquid_glass_compat: bool,
    /// 毛玻璃宿主背板是否已就绪；就绪时背景由合成视觉提供，这里只画暗色覆盖层
    pub host_backdrop: bool,
    /// 迷你歌词切换动画：blur / slide / fade（WinIsland 原版三选一）
    pub lyrics_transition_animation: &'a str,
    /// dynamic 样式切歌间隙沿用旧封面背景的宽限时长
    pub dynamic_cover_grace: Duration,
    /// 非展开态滚轮音量提示：alpha（0 为隐藏）与当前音量值 0-100
    pub volume_hint_alpha: f32,
    pub volume_hint_value: f32,
}

/// 计算岛屿在窗口内的左上角偏移；`layout.hide_progress` 会把岛屿推出屏幕。
pub fn island_offset(layout: &LayoutParams) -> (f32, f32) {
    let LayoutParams {
        current_w,
        current_h,
        os_w,
        os_h,
        non_expanded_scale,
        hide_progress,
        dock_position,
        ..
    } = *layout;
    let dock_bottom = dock_position.is_bottom();
    let offset_x = if dock_position.is_left() {
        PADDING / 2.0
    } else if dock_position.is_right() {
        (os_w as f32 - PADDING / 2.0 - current_w).max(0.0)
    } else {
        (os_w as f32 - current_w) / 2.0
    };
    let base_y = if dock_bottom {
        os_h as f32 - PADDING / 2.0 - current_h
    } else {
        PADDING / 2.0
    };
    let hidden_peek_h = (5.0 * non_expanded_scale).max(3.0);
    let hide_distance = if dock_bottom {
        (current_h - hidden_peek_h).max(0.0)
    } else {
        (current_h - hidden_peek_h + TOP_OFFSET as f32).max(0.0)
    };
    let hide_y_offset = hide_progress * hide_distance;
    let offset_y = if dock_bottom {
        base_y + hide_y_offset
    } else {
        base_y - hide_y_offset
    };
    (offset_x, offset_y)
}

pub fn get_mini_visualizer_hit_rect(
    offset_x: f32,
    offset_y: f32,
    current_w: f32,
    current_h: f32,
    non_expanded_scale: f32,
    expansion_progress: f32,
) -> (f32, f32, f32, f32) {
    let viz_h_scale = 0.45 + (1.0 - 0.45) * expansion_progress;
    get_visualizer_hit_rect(
        offset_x + current_w - 17.0 * non_expanded_scale,
        offset_y + current_h / 2.0,
        0.55 * non_expanded_scale,
        viz_h_scale * non_expanded_scale,
    )
}

pub struct DrawIslandParams<'a> {
    pub layout: LayoutParams,
    pub media: MediaParams<'a>,
    pub lyrics: LyricsParams<'a>,
    pub window: WindowParams,
    pub style: StyleParams<'a>,
}

fn measure_lyric_character_widths(characters: &[LyricCharacter], font_size: f32) -> Vec<f32> {
    characters
        .iter()
        .map(|ch| {
            FontManager::global().measure_text_cached(
                &ch.t,
                font_size,
                skia_safe::FontStyle::normal(),
            )
        })
        .collect()
}

fn lyric_character_boundary_x(
    widths: &[f32],
    start_x: f32,
    char_idx: usize,
    char_progress: f32,
) -> f32 {
    let played_w: f32 = widths.iter().take(char_idx).sum();
    let last_w = widths.get(char_idx).copied().unwrap_or(0.0);
    let base = played_w + last_w * char_progress.min(1.0);
    if char_idx + 1 >= widths.len() {
        let ghost = last_w * (char_progress - 1.0).clamp(0.0, 1.0);
        start_x + base + ghost
    } else {
        start_x + base
    }
}

/// 逐字上浮动画的每帧增量；`dt` 以 60fps 为 1.0 归一化。
fn char_lift_step(dt: f32) -> f32 {
    CHAR_LIFT_SPEED * dt / 60.0
}

struct DrawCurrentLyricCharactersParams<'a> {
    canvas: &'a skia_safe::Canvas,
    chars: &'a [LyricCharacter],
    char_idx: usize,
    current_char_progress: Option<f32>,
    text_x: f32,
    text_y: f32,
    text_centered: bool,
    lyric_font_sz: f32,
    fade_alpha: u8,
    resolved_char_played: Color,
    resolved_char_unplayed: Color,
    char_gradient: LyricGradientOptions,
    char_lift_animation: bool,
    /// 是否推进全局逐字上浮进度；旧行只读取终态，不推进也不重置
    advance_lift: bool,
    dt: f32,
    blur_filter: Option<&'a skia_safe::ImageFilter>,
}

fn draw_current_lyric_characters(params: DrawCurrentLyricCharactersParams<'_>) -> f32 {
    let DrawCurrentLyricCharactersParams {
        canvas,
        chars,
        char_idx,
        current_char_progress,
        text_x,
        text_y,
        text_centered,
        lyric_font_sz,
        fade_alpha,
        resolved_char_played,
        resolved_char_unplayed,
        char_gradient,
        char_lift_animation,
        advance_lift,
        dt,
        blur_filter,
    } = params;

    let char_widths = measure_lyric_character_widths(chars, lyric_font_sz);
    let total_w: f32 = char_widths.iter().sum();
    let start_x = if text_centered {
        text_x - total_w / 2.0
    } else {
        text_x
    };
    let char_base_y = if char_lift_animation {
        text_y + 2.0
    } else {
        text_y
    };
    let char_progress = current_char_progress.unwrap_or(0.5);
    let boundary_x = lyric_character_boundary_x(&char_widths, start_x, char_idx, char_progress);
    let mut char_x = start_x;
    let anim_progress = if char_lift_animation && advance_lift {
        CHAR_LIFT_ANIM.with(|cell| {
            LAST_CHAR_IDX.with(|last| {
                let mut last = last.borrow_mut();
                if *last != Some(char_idx) {
                    *last = Some(char_idx);
                    cell.replace(0.0);
                }
            });
            let val = *cell.borrow();
            if val < 1.0 {
                *cell.borrow_mut() += char_lift_step(dt);
                if *cell.borrow() > 1.0 {
                    *cell.borrow_mut() = 1.0;
                }
            }
            *cell.borrow()
        })
    } else {
        // 旧行或未开启上浮动画时直接取终态：已唱字停在已上浮位置，与当前行对齐
        1.0
    };
    let mut ch_paint = Paint::default();
    ch_paint.set_anti_alias(true);
    if let Some(shader) = lyric_boundary_gradient_shader(
        boundary_x,
        char_base_y,
        lyric_font_sz * 0.6,
        resolved_char_played,
        resolved_char_unplayed,
        fade_alpha,
        char_gradient,
    ) {
        ch_paint.set_shader(shader);
    } else {
        ch_paint.set_color(color_with_alpha(resolved_char_unplayed, fade_alpha));
    }
    if let Some(filter) = blur_filter {
        ch_paint.set_image_filter(filter.clone());
    }
    for (i, ch) in chars.iter().enumerate() {
        let ch_y = if char_lift_animation {
            if i < char_idx {
                char_base_y - 3.0
            } else if i == char_idx {
                char_base_y - 3.0 * anim_progress
            } else {
                char_base_y
            }
        } else {
            char_base_y
        };
        draw_text_cached(DrawTextCachedParams {
            canvas,
            text: &ch.t,
            x: char_x,
            y: ch_y,
            size: lyric_font_sz,
            bold: false,
            paint: &ch_paint,
        });
        char_x += char_widths.get(i).copied().unwrap_or(0.0);
    }
    total_w
}

/// CPU 光栅路径：把整帧绘制到软缓冲表面并呈现。
pub fn draw_island(
    surface: &mut Surface<Arc<Window>, Arc<Window>>,
    params: DrawIslandParams<'_>,
) -> bool {
    // 软缓冲与光栅表面都可能因 OOM/设备丢失失败，这里返回静默失败而非 panic
    let Ok(mut buffer) = surface.buffer_mut() else {
        return false;
    };
    let (os_w, os_h) = (params.layout.os_w, params.layout.os_h);
    let Some(mut sk_surface) = SK_SURFACE.with(|cell| {
        let mut opt = cell.borrow_mut();
        if let Some(ref s) = *opt
            && s.width() == os_w as i32
            && s.height() == os_h as i32
        {
            return Some(s.clone());
        }
        let new_surface = surfaces::raster_n32_premul(ISize::new(os_w as i32, os_h as i32))?;
        *opt = Some(new_surface.clone());
        Some(new_surface)
    }) else {
        return false;
    };
    let widget_animating = draw_island_canvas(sk_surface.canvas(), params, None);

    let info = skia_safe::ImageInfo::new(
        skia_safe::ISize::new(os_w as i32, os_h as i32),
        skia_safe::ColorType::BGRA8888,
        skia_safe::AlphaType::Premul,
        None,
    );
    let dst_row_bytes = (os_w * 4) as usize;
    let u8_buffer: &mut [u8] = bytemuck::cast_slice_mut(&mut buffer);
    let _ = sk_surface.read_pixels(&info, u8_buffer, dst_row_bytes, (0, 0));
    if let Err(e) = buffer.present() {
        log::error!("Present failed: {:?}", e);
    }

    widget_animating
}

/// 在任意 Skia 画布上绘制整帧（CPU 光栅路径与 GPU 合成交换链共用）。
///
/// `gpu_backdrop` 为 WinIsland 风格 GPU 渲染管线提供的屏幕背板；
/// 为 None 时液态玻璃分支回退到 CPU 截屏实现。
pub fn draw_island_canvas(
    canvas: &Canvas,
    params: DrawIslandParams<'_>,
    gpu_backdrop: Option<&LiquidBackdrop>,
) -> bool {
    let DrawIslandParams {
        layout,
        media,
        lyrics,
        window,
        style,
    } = params;

    let (offset_x, offset_y) = island_offset(&layout);
    let LayoutParams {
        current_w,
        current_h,
        current_r,
        os_w,
        os_h,
        sigmas,
        expansion_progress,
        view_offset,
        non_expanded_scale,
        expanded_scale,
        hide_progress,
        dock_position: _,
    } = layout;
    let MediaParams {
        media,
        music_active,
    } = media;
    let LyricsParams {
        current_lyric,
        old_lyric,
        old_chars,
        lyric_transition,
        lyric_scroll_active,
        lyric_scroll_offset,
        lyric_scroll_loop,
        lyric_scroll_loop_gap,
        current_characters,
        current_char_idx,
        current_char_progress,
        char_color_unplayed,
        char_color_played,
        char_gradient,
        char_highlight,
        char_lift_animation,
    } = lyrics;
    let WindowParams {
        win_x,
        win_y,
        monitor_x,
        monitor_y,
        monitor_w,
        monitor_h,
    } = window;
    let StyleParams {
        island_style,
        use_blur,
        font_size,
        mini_cover_shape,
        expanded_cover_shape,
        cover_rotate,
        mini_controls: _,
        lyrics_delay,
        lyrics_filter_scope,
        lyrics_filter_regex,
        dt,
        liquid_glass_blur,
        liquid_glass_refraction,
        liquid_glass_dispersion,
        liquid_glass_tint,
        liquid_glass_siri,
        liquid_glass_compat,
        host_backdrop,
        lyrics_transition_animation,
        dynamic_cover_grace,
        volume_hint_alpha,
        volume_hint_value,
    } = style;
    canvas.clear(Color::TRANSPARENT);

    let rect = Rect::from_xywh(offset_x, offset_y, current_w, current_h);
    let rrect = RRect::new_rect_xy(rect, current_r, current_r);
    let has_blur = sigmas.0 > 0.1 || sigmas.1 > 0.1;
    let blur_filter = if has_blur {
        image_filters::blur(sigmas, None, None, None)
    } else {
        None
    };

    let mut bg_color = Color::BLACK;

    // Liquid glass text uses a tint derived from the music palette — keeps it
    // readable on the dark refractive background while feeling cohesive.
    let liquid_palette = if is_liquid_glass_style(island_style) {
        let p = get_media_palette(media);
        if p.is_empty() || (p[0].r() >= 250 && p[0].g() >= 250 && p[0].b() >= 250) {
            vec![Color::from_rgb(200, 200, 200)]
        } else {
            p
        }
    } else {
        vec![Color::from_rgb(200, 200, 200)]
    };

    let text_color = if is_liquid_glass_style(island_style) {
        let c = &liquid_palette[0];
        Color::from_rgb(
            (c.r() as f32 * 0.25 + 255.0 * 0.75) as u8,
            (c.g() as f32 * 0.25 + 255.0 * 0.75) as u8,
            (c.b() as f32 * 0.25 + 255.0 * 0.75) as u8,
        )
    } else {
        Color::WHITE
    };
    let text_color_sec = if is_liquid_glass_style(island_style) {
        let c = &liquid_palette[0];
        Color::from_rgb(
            (c.r() as f32 * 0.15 + 255.0 * 0.85) as u8,
            (c.g() as f32 * 0.15 + 255.0 * 0.85) as u8,
            (c.b() as f32 * 0.15 + 255.0 * 0.85) as u8,
        )
    } else {
        Color::WHITE
    };

    if is_liquid_glass_style(island_style) {
        let liquid_scale =
            non_expanded_scale + (expanded_scale - non_expanded_scale) * expansion_progress;
        let draw_params = LiquidGlassDrawParams {
            offset_x,
            offset_y,
            width: current_w,
            height: current_h,
            corner_radius: current_r,
            scale: liquid_scale,
            refraction: liquid_glass_refraction / 100.0,
            dispersion: liquid_glass_dispersion / 100.0,
            tint: liquid_glass_tint / 100.0,
            siri: liquid_glass_siri,
        };
        // GPU 路径使用 WinIsland 原版渲染管线提供的背板；否则回退到 CPU 截屏实现。
        // DXGI 变体不设 WDA，GDI 兜底截屏会把岛屿自身上一帧的玻璃画面截进背景，
        // 再叠一层 frost 模糊形成「玻璃与自身叠加」，因此直接落到下方暗色底兜底。
        let drawn = if let Some(backdrop) = gpu_backdrop {
            if island_style == ISLAND_STYLE_LIQUID_GLASS_DXGI {
                // 隐藏位移期间保持岛原位采样：把手只露出玻璃的边缘条，按绘制位置
                // 采样会折射屏幕边缘的静态内容，看起来背景被固定；反向偏移 origin
                // 让这块玻璃始终折射展开位置下的桌面内容
                let sample_shift = if hide_progress > 0.0 {
                    island_offset(&LayoutParams {
                        hide_progress: 0.0,
                        ..layout
                    })
                    .1 - offset_y
                } else {
                    0.0
                };
                let backdrop = LiquidBackdrop {
                    image: backdrop.image.clone(),
                    blur_scale: backdrop.blur_scale,
                    origin: (0.0, -sample_shift),
                    luminance: backdrop.luminance,
                };
                draw_liquid_glass_with_backdrop(canvas, &backdrop, &draw_params)
            } else {
                draw_liquid_glass_with_backdrop(canvas, backdrop, &draw_params)
            }
        } else if island_style == ISLAND_STYLE_LIQUID_GLASS_DXGI || liquid_glass_compat {
            false
        } else {
            match get_liquid_glass_background(&LiquidGlassParams {
                win_x,
                win_y,
                os_w,
                os_h,
                offset_x,
                offset_y,
                width: current_w,
                height: current_h,
                corner_radius: current_r,
                scale: liquid_scale,
                blur: liquid_glass_blur,
                refraction: liquid_glass_refraction / 100.0,
                dispersion: liquid_glass_dispersion / 100.0,
                tint: liquid_glass_tint / 100.0,
                siri: liquid_glass_siri,
                monitor_x,
                monitor_y,
                monitor_w,
                monitor_h,
            }) {
                Some(frame) => {
                    let mut paint = Paint::default();
                    paint.set_anti_alias(true);
                    let sampling = SamplingOptions::new(FilterMode::Linear, MipmapMode::None);
                    let dst = Rect::from_xywh(
                        offset_x - frame.margin,
                        offset_y - frame.margin,
                        frame.image.width() as f32,
                        frame.image.height() as f32,
                    );
                    canvas.draw_image_rect_with_sampling_options(
                        &frame.image,
                        None,
                        dst,
                        sampling,
                        &paint,
                    );
                    true
                }
                None => false,
            }
        };

        if !drawn {
            let mut bg_paint = Paint::default();
            bg_paint.set_color(Color::from_argb(180, 32, 32, 36));
            bg_paint.set_anti_alias(true);
            canvas.draw_rrect(rrect, &bg_paint);
        }

        canvas.save();
        canvas.clip_rrect(rrect, ClipOp::Intersect, true);
    } else if island_style == "glass" {
        canvas.save();
        canvas.clip_rrect(rrect, ClipOp::Intersect, true);
        if host_backdrop {
            // WinIsland 原版毛玻璃：真实桌面内容由伴随窗口的宿主背板合成视觉提供，
            // 主岛这里只叠加一层半透明暗色覆盖，保证前景文字可读
            let mut host_paint = Paint::default();
            host_paint.set_color(Color::from_argb(150, 10, 10, 14));
            host_paint.set_anti_alias(true);
            canvas.draw_rrect(rrect, &host_paint);
        } else if let Some(bg_img) = get_glass_background(
            win_x + offset_x as i32,
            win_y + offset_y as i32,
            current_w as u32,
            current_h as u32,
            40.0 * (non_expanded_scale
                + (expanded_scale - non_expanded_scale) * expansion_progress),
        ) {
            // 宿主背板不可用时回退到 CPU 截屏毛玻璃
            let mut paint = Paint::default();
            paint.set_anti_alias(true);
            let sampling = SamplingOptions::new(FilterMode::Linear, MipmapMode::None);
            canvas.draw_image_rect_with_sampling_options(&bg_img, None, rect, sampling, &paint);
        } else {
            let mut bg_paint = Paint::default();
            bg_paint.set_color(Color::from_argb(205, 32, 32, 36));
            bg_paint.set_anti_alias(true);
            canvas.draw_rrect(rrect, &bg_paint);
        }
    } else if island_style == "mica" {
        let screen_x = win_x + offset_x as i32;
        let screen_y = win_y + offset_y as i32;
        canvas.save();
        canvas.clip_rrect(rrect, ClipOp::Intersect, true);
        if let Some(bg_img) = get_mica_background(
            screen_x,
            screen_y,
            current_w as u32,
            current_h as u32,
            monitor_x,
            monitor_y,
            monitor_w,
            monitor_h,
        ) {
            let mut paint = Paint::default();
            paint.set_anti_alias(true);
            let sampling = SamplingOptions::new(FilterMode::Linear, MipmapMode::None);
            canvas.draw_image_rect_with_sampling_options(&bg_img, None, rect, sampling, &paint);

            let mut overlay = Paint::default();
            overlay.set_color(Color::from_argb(110, 32, 32, 32));
            overlay.set_anti_alias(true);
            canvas.draw_rrect(rrect, &overlay);
        } else {
            let mut bg_paint = Paint::default();
            bg_paint.set_color(Color::from_argb(205, 32, 32, 36));
            bg_paint.set_anti_alias(true);
            canvas.draw_rrect(rrect, &bg_paint);
        }
    } else if island_style == "dynamic" {
        canvas.save();
        canvas.clip_rrect(rrect, ClipOp::Intersect, true);
        if let Some(blurred_cover) = get_blurred_cover_background(media, dynamic_cover_grace) {
            // 防露底：铺一层深灰底，避免模糊图外缘透明带露出默认黑
            let mut base_paint = Paint::default();
            base_paint.set_color(Color::from_rgb(32, 32, 36));
            base_paint.set_anti_alias(true);
            canvas.draw_rect(rect, &base_paint);

            // 动画相位取绝对时间，与启动时刻无关，展开/收起不会产生跳变；
            // 旋转 0.03 rad/s、漂移幅值 20/15（与上游 WinIsland 一致）
            const ROTATE_SPEED: f64 = 0.03;
            const DRIFT_SPEED_X: f64 = 0.15;
            const DRIFT_SPEED_Y: f64 = 0.12;
            const DRIFT_AMP_X: f64 = 20.0;
            const DRIFT_AMP_Y: f64 = 15.0;
            let now = ANIMATION_EPOCH
                .get_or_init(std::time::Instant::now)
                .elapsed()
                .as_secs_f64();
            let angle_rad = (now * ROTATE_SPEED) % (2.0 * std::f64::consts::PI);
            let dx = (now * DRIFT_SPEED_X).sin() * DRIFT_AMP_X;
            let dy = (now * DRIFT_SPEED_Y).cos() * DRIFT_AMP_Y;

            let cx = offset_x + current_w / 2.0;
            let cy = offset_y + current_h / 2.0;
            // 2.6 倍对角线：旋转任意角度时圆角矩形仍被放大封面完全覆盖
            let side_len = 2.6 * (current_w / 2.0).hypot(current_h / 2.0);

            canvas.save();
            canvas.translate(((cx + dx as f32), (cy + dy as f32)));
            canvas.rotate(angle_rad.to_degrees() as f32, None);
            let mut cover_paint = Paint::default();
            cover_paint.set_anti_alias(true);
            let sampling = SamplingOptions::new(FilterMode::Linear, MipmapMode::None);
            canvas.draw_image_rect_with_sampling_options(
                &blurred_cover,
                None,
                Rect::from_xywh(-side_len / 2.0, -side_len / 2.0, side_len, side_len),
                sampling,
                &cover_paint,
            );
            canvas.restore();

            // 暗罩：保证前景文字可读
            let mut overlay_paint = Paint::default();
            overlay_paint.set_color(Color::from_argb(120, 20, 20, 24));
            overlay_paint.set_anti_alias(true);
            canvas.draw_rect(rect, &overlay_paint);
        } else {
            // 无封面回退链：封面主色（平滑过渡）→ 上次有效主色 → 黑
            if let Some((img, cache_key)) = get_cached_media_image_with_key(media) {
                bg_color = get_dynamic_bg_color(&img, &cache_key);
            } else if let Some(last_color) = get_last_valid_color() {
                bg_color = last_color;
            }
            let mut bg_paint = Paint::default();
            bg_paint.set_color(bg_color);
            bg_paint.set_anti_alias(true);
            canvas.draw_rrect(rrect, &bg_paint);
        }
    } else {
        canvas.save();
        canvas.clip_rrect(rrect, ClipOp::Intersect, true);
        let mut bg_paint = Paint::default();
        bg_paint.set_color(bg_color);
        bg_paint.set_anti_alias(true);
        canvas.draw_rrect(rrect, &bg_paint);
    }

    let expanded_alpha_f = (expansion_progress.powf(2.0)).clamp(0.0, 1.0) * (1.0 - hide_progress);
    let mini_alpha_f = (1.0 - expansion_progress * 1.5).clamp(0.0, 1.0) * (1.0 - hide_progress);

    // 液态玻璃未播放色的自动取值：按玻璃着色后的背景亮度在黑白两档间切换。
    // 背景是实时折射的桌面内容，固定的浅色在亮背景上会糊；采样不可用时回退到默认文字色。
    // WGC 变体沿用 GDI 采样（窗口由 WDA 排除，采到的是岛屿下方内容）；DXGI 变体
    // 改用 GPU 背板亮度采样器（渲染帧尾异步拷贝、跨帧收割，亮度随背板就绪传入，
    // 详见 gpu::backdrop::LuminanceSampler）；GPU 背板未就绪时（CPU 兜底/捕获重试）
    // GDI 采样会把岛上歌词算进来形成自反馈抖动，直接停用自动取色回退默认文字色。
    let liquid_unplayed = if is_liquid_glass_style(island_style) && char_color_unplayed.is_none() {
        let island_rect = (
            win_x + offset_x.round() as i32,
            win_y + offset_y.round() as i32,
            current_w.round() as i32,
            current_h.round() as i32,
        );
        let monitor_rect = (monitor_x, monitor_y, monitor_w as i32, monitor_h as i32);
        // 兼容模式不设 WDA，GDI 采样区域会包含岛屿自身，形成字色亮度自反馈，直接停用
        let content = if island_style == ISLAND_STYLE_LIQUID_GLASS_WGC {
            if liquid_glass_compat {
                None
            } else {
                backdrop_luminance(island_rect, monitor_rect)
            }
        } else if let Some(backdrop) = gpu_backdrop {
            backdrop.luminance
        } else {
            None
        };
        content.map(|content| {
            liquid_unplayed_color(
                display_luminance(content, liquid_glass_tint / 100.0, liquid_glass_siri),
                dt,
            )
        })
    } else {
        None
    };
    let resolved_char_unplayed = char_color_unplayed
        .or(liquid_unplayed)
        .unwrap_or(text_color);
    // 自动取值：从封面图像按色相投票选出主色，只有黑白灰的封面用浅蓝兜底
    let resolved_char_played = char_color_played.unwrap_or_else(|| {
        get_cached_media_image_with_key(media)
            .map(|(image, key)| pick_played_color(&image, &key))
            .unwrap_or(PLAYED_FALLBACK_COLOR)
    });

    // 频谱填充：可见时取封面主色网格，不可见时用默认配色（避免无谓的解码开销）
    let spectrum_fill = if expanded_alpha_f > 0.01 || mini_alpha_f > 0.01 {
        get_media_spectrum_fill(media)
    } else {
        default_spectrum_fill()
    };

    let viz_h_scale = 0.45 + (1.0 - 0.45) * expansion_progress;

    let mut widget_animating = false;
    if expanded_alpha_f > 0.01 {
        let alpha = (expanded_alpha_f * 255.0) as u8;
        canvas.save();
        if let Some(ref filter) = blur_filter {
            let mut layer_paint = Paint::default();
            layer_paint.set_image_filter(filter.clone());
            canvas.save_layer(&skia_safe::canvas::SaveLayerRec::default().paint(&layer_paint));
        }

        let page_shift = view_offset * current_w;

        canvas.save();
        canvas.translate((-page_shift, 0.0));
        let _ = draw_music_page(DrawMusicPageParams {
            canvas,
            ox: offset_x,
            oy: offset_y,
            w: current_w,
            h: current_h,
            alpha,
            media,
            music_active,
            view_offset,
            scale: expanded_scale,
            expansion_progress,
            viz_h_scale: viz_h_scale * expanded_scale,
            use_blur,
            font_size,
            cover_shape: expanded_cover_shape,
            cover_rotate,
            dt,
            text_color,
            text_color_sec,
            spectrum_fill: &spectrum_fill,
        });
        canvas.restore();

        canvas.save();
        canvas.translate((current_w - page_shift, 0.0));
        let widget_anim = draw_widget_page(
            canvas,
            offset_x,
            offset_y,
            current_w,
            current_h,
            alpha,
            expanded_scale,
            media,
            font_size,
            lyrics_delay,
            lyrics_filter_scope,
            lyrics_filter_regex,
            dt,
            text_color,
            resolved_char_unplayed,
            resolved_char_played,
            char_gradient,
            char_highlight,
            char_lift_animation,
        );
        canvas.restore();

        widget_animating = widget_anim;

        if blur_filter.is_some() {
            canvas.restore();
        }
        canvas.restore();
    }
    if volume_hint_alpha > 0.01 {
        draw_volume_hint(DrawVolumeHintParams {
            canvas,
            offset_x,
            offset_y,
            w: current_w,
            h: current_h,
            scale: non_expanded_scale,
            alpha: volume_hint_alpha,
            volume: volume_hint_value,
            volume_max: media.volume_max,
            color: text_color,
        });
    } else if mini_alpha_f > 0.01 && current_w > 45.0 * non_expanded_scale && music_active {
        let alpha = (mini_alpha_f * 255.0) as u8;
        if let Some(image) = get_cached_media_image(media) {
            let base_size = 18.0 * non_expanded_scale;
            let (size, ix, iy) = if mini_cover_shape == "circle" {
                let s = base_size * 1.15;
                let x = offset_x + 10.0 * non_expanded_scale - (s - base_size) / 2.0;
                let y = offset_y + (current_h - s) / 2.0;
                (s, x, y)
            } else {
                (
                    base_size,
                    offset_x + 10.0 * non_expanded_scale,
                    offset_y + (current_h - base_size) / 2.0,
                )
            };
            let mut paint = Paint::default();
            paint.set_anti_alias(true);
            paint.set_alpha_f(alpha as f32 / 255.0);
            canvas.save();

            let is_mini_rotating = cover_rotate && mini_cover_shape == "circle" && media.is_playing;
            let mini_rotation_angle = MINI_COVER_ROTATION.with(|cell| {
                let mut angle = cell.borrow_mut();
                if is_mini_rotating {
                    *angle += 0.5 * dt;
                    if *angle >= 360.0 {
                        *angle -= 360.0;
                    }
                }
                *angle
            });

            if cover_rotate && mini_cover_shape == "circle" {
                let img_cx = ix + size / 2.0;
                let img_cy = iy + size / 2.0;
                canvas.translate((img_cx, img_cy));
                canvas.rotate(mini_rotation_angle, None);
                canvas.translate((-img_cx, -img_cy));
            }

            if mini_cover_shape == "circle" {
                canvas.clip_rrect(
                    RRect::new_rect_xy(Rect::from_xywh(ix, iy, size, size), size / 2.0, size / 2.0),
                    ClipOp::Intersect,
                    true,
                );
            } else {
                canvas.clip_rrect(
                    RRect::new_rect_xy(
                        Rect::from_xywh(ix, iy, size, size),
                        5.0 * non_expanded_scale,
                        5.0 * non_expanded_scale,
                    ),
                    ClipOp::Intersect,
                    true,
                );
            }
            let sampling = SamplingOptions::new(FilterMode::Linear, MipmapMode::Linear);
            let img_w = image.width() as f32;
            let img_h = image.height() as f32;
            let src_rect = if img_w > 0.0 && img_h > 0.0 {
                let aspect = img_w / img_h;
                let src = if aspect > 1.0 {
                    let crop_w = img_h;
                    let offset_x = (img_w - crop_w) / 2.0;
                    Rect::from_xywh(offset_x, 0.0, crop_w, img_h)
                } else {
                    let crop_h = img_w;
                    let offset_y = (img_h - crop_h) / 2.0;
                    Rect::from_xywh(0.0, offset_y, img_w, crop_h)
                };
                Some(src)
            } else {
                None
            };
            canvas.draw_image_rect_with_sampling_options(
                &image,
                src_rect.as_ref().map(|r| (r, SrcRectConstraint::Fast)),
                Rect::from_xywh(ix, iy, size, size),
                sampling,
                &paint,
            );
            canvas.restore();

            if is_mini_rotating {
                widget_animating = true;
            }
        }
        let viz_x = offset_x + current_w - 17.0 * non_expanded_scale;
        let viz_y = offset_y + current_h / 2.0;
        draw_visualizer(DrawVisualizerParams {
            canvas,
            x: viz_x,
            y: viz_y,
            alpha,
            is_playing: media.is_playing,
            fill: &spectrum_fill,
            spectrum: &media.spectrum,
            w_scale: 0.55 * non_expanded_scale,
            h_scale: viz_h_scale * non_expanded_scale,
            smooth_factors: (0.6, 0.08),
            dt: style.dt,
            slot: VizSlot::Mini,
        });

        let is_paused = music_active && !media.is_playing && style.mini_controls;

        if is_paused {
            let lyric_fade_f = (1.0 - expansion_progress * 2.5).clamp(0.0, 1.0);
            let ctrl_alpha = (alpha as f32 * lyric_fade_f) as u8;

            if ctrl_alpha > 0 {
                let space_left = offset_x + 30.0 * non_expanded_scale;
                let space_right = offset_x + current_w - 29.0 * non_expanded_scale;
                let center_x = (space_left + space_right) / 2.0;
                let center_y = offset_y + current_h / 2.0;

                let btn_scale = 0.28 * non_expanded_scale;

                canvas.save();
                canvas.translate((center_x, center_y));
                draw_play_button(canvas, 0.0, 0.0, ctrl_alpha, btn_scale, text_color);
                canvas.restore();
            }
        } else if !current_lyric.is_empty() || !old_lyric.is_empty() {
            let lyric_fade_f = (1.0 - expansion_progress * 2.5).clamp(0.0, 1.0);
            let alpha = (alpha as f32 * lyric_fade_f) as u8;

            if alpha > 0 {
                let lyric_font_sz = if font_size > 0.0 {
                    font_size * 0.8 * non_expanded_scale
                } else {
                    12.0 * non_expanded_scale
                };
                let space_left = offset_x + 30.0 * non_expanded_scale;
                let space_right = offset_x + current_w - 29.0 * non_expanded_scale;
                let available_w = space_right - space_left;
                let scrolling = lyric_scroll_active;
                let text_x = if scrolling {
                    space_left - lyric_scroll_offset
                } else {
                    space_left + available_w / 2.0
                };
                let text_centered = !scrolling;

                canvas.save();
                let clip_rect = Rect::from_xywh(space_left, offset_y, available_w, current_h);
                canvas.clip_rect(clip_rect, ClipOp::Intersect, true);

                // 歌词切换动画：与 WinIsland 一致，在 blur / slide / fade 三选一
                let (blur_sigma, offset, old_opacity, new_opacity) =
                    lyric_transition_style(lyrics_transition_animation, lyric_transition);
                let transition = lyric_transition_progress(lyric_transition);
                let center_y = offset_y + current_h / 2.0 + 4.0 * non_expanded_scale;

                if old_opacity > 0.0 && !old_lyric.is_empty() {
                    let old_alpha = (alpha as f32 * old_opacity) as u8;
                    let old_blur = lyric_transition_blur_filter(
                        transition * transition * blur_sigma * non_expanded_scale,
                    );
                    let text_y = center_y - offset * non_expanded_scale * transition;
                    // 有逐字状态时按逐字绘制，保留旧行的已唱/未唱配色与字位；
                    // 滚动循环需要整行重复绘制，此时退回纯文本路径
                    match old_chars.filter(|_| !lyric_scroll_loop) {
                        Some(old) => {
                            draw_current_lyric_characters(DrawCurrentLyricCharactersParams {
                                canvas,
                                chars: old.characters,
                                char_idx: old.char_idx,
                                current_char_progress: Some(old.char_progress),
                                text_x,
                                text_y,
                                text_centered,
                                lyric_font_sz,
                                fade_alpha: old_alpha,
                                resolved_char_played,
                                resolved_char_unplayed,
                                char_gradient,
                                char_lift_animation,
                                advance_lift: false,
                                dt,
                                blur_filter: old_blur.as_ref(),
                            });
                        }
                        None => {
                            let mut text_paint = Paint::default();
                            text_paint.set_anti_alias(true);
                            text_paint.set_color(Color::from_argb(
                                old_alpha,
                                text_color.r(),
                                text_color.g(),
                                text_color.b(),
                            ));
                            if let Some(filter) = old_blur {
                                text_paint.set_image_filter(filter);
                            }
                            let old_lx = if text_centered {
                                let w = FontManager::global().measure_text_cached(
                                    old_lyric,
                                    lyric_font_sz,
                                    skia_safe::FontStyle::normal(),
                                );
                                text_x - w / 2.0
                            } else {
                                text_x
                            };
                            draw_text_cached(DrawTextCachedParams {
                                canvas,
                                text: old_lyric,
                                x: old_lx,
                                y: text_y,
                                size: lyric_font_sz,
                                bold: false,
                                paint: &text_paint,
                            });
                        }
                    }
                }

                if new_opacity > 0.0 && !current_lyric.is_empty() {
                    let fade_alpha = (alpha as f32 * new_opacity) as u8;
                    let text_y = center_y + offset * non_expanded_scale * (1.0 - transition);
                    let blur_filter = lyric_transition_blur_filter(
                        (1.0 - transition) * (1.0 - transition) * blur_sigma * non_expanded_scale,
                    );

                    if let (Some(chars), Some(char_idx)) = (current_characters, current_char_idx) {
                        let char_total_w =
                            draw_current_lyric_characters(DrawCurrentLyricCharactersParams {
                                canvas,
                                chars,
                                char_idx,
                                current_char_progress,
                                text_x,
                                text_y,
                                text_centered,
                                lyric_font_sz,
                                fade_alpha,
                                resolved_char_played,
                                resolved_char_unplayed,
                                char_gradient,
                                char_lift_animation,
                                advance_lift: true,
                                dt,
                                blur_filter: blur_filter.as_ref(),
                            });
                        // 逐字唱完后的循环：尾部补一份接续副本，让下一轮从右侧平滑接入
                        if lyric_scroll_loop && !text_centered {
                            draw_current_lyric_characters(DrawCurrentLyricCharactersParams {
                                canvas,
                                chars,
                                char_idx,
                                current_char_progress,
                                text_x: text_x + char_total_w + lyric_scroll_loop_gap,
                                text_y,
                                text_centered,
                                lyric_font_sz,
                                fade_alpha,
                                resolved_char_played,
                                resolved_char_unplayed,
                                char_gradient,
                                char_lift_animation,
                                advance_lift: false,
                                dt,
                                blur_filter: blur_filter.as_ref(),
                            });
                        }
                    } else {
                        let mut text_paint = Paint::default();
                        text_paint.set_anti_alias(true);
                        text_paint.set_color(Color::from_argb(
                            fade_alpha,
                            text_color.r(),
                            text_color.g(),
                            text_color.b(),
                        ));
                        if let Some(ref filter) = blur_filter {
                            text_paint.set_image_filter(filter.clone());
                        }
                        let current_text_w = FontManager::global().measure_text_cached(
                            current_lyric,
                            lyric_font_sz,
                            skia_safe::FontStyle::normal(),
                        );
                        let cur_lx = if text_centered {
                            text_x - current_text_w / 2.0
                        } else {
                            text_x
                        };
                        draw_text_cached(DrawTextCachedParams {
                            canvas,
                            text: current_lyric,
                            x: cur_lx,
                            y: text_y,
                            size: lyric_font_sz,
                            bold: false,
                            paint: &text_paint,
                        });
                        if lyric_scroll_loop && !text_centered {
                            draw_text_cached(DrawTextCachedParams {
                                canvas,
                                text: current_lyric,
                                x: cur_lx + current_text_w + lyric_scroll_loop_gap,
                                y: text_y,
                                size: lyric_font_sz,
                                bold: false,
                                paint: &text_paint,
                            });
                        }
                    }
                }
                canvas.restore();
            }
        }
    }
    canvas.restore();

    if !is_liquid_glass_style(island_style) {
        let mut border_paint = Paint::default();
        border_paint.set_anti_alias(true);
        border_paint.set_style(skia_safe::PaintStyle::Stroke);
        border_paint.set_stroke_width(1.0);
        if island_style == "default" {
            border_paint.set_color(Color::from_argb(30, 255, 255, 255));
        } else {
            border_paint.set_color(Color::from_argb(40, 255, 255, 255));
        }
        let border_rrect = RRect::new_rect_xy(
            Rect::from_xywh(
                offset_x + 0.5,
                offset_y + 0.5,
                current_w - 1.0,
                current_h - 1.0,
            ),
            current_r,
            current_r,
        );
        canvas.draw_rrect(border_rrect, &border_paint);
    }

    widget_animating
}

#[allow(clippy::type_complexity)]
pub fn get_mini_control_rects(
    offset_x: f32,
    offset_y: f32,
    current_w: f32,
    current_h: f32,
    non_expanded_scale: f32,
) -> (
    Option<(f32, f32, f32, f32)>,
    Option<(f32, f32, f32, f32)>,
    Option<(f32, f32, f32, f32)>,
) {
    let space_left = offset_x + 30.0 * non_expanded_scale;
    let space_right = offset_x + current_w - 29.0 * non_expanded_scale;
    let center_x = (space_left + space_right) / 2.0;
    let center_y = offset_y + current_h / 2.0;

    let hit_size = 20.0 * non_expanded_scale;

    let play_rect = (
        center_x - hit_size / 2.0,
        center_y - hit_size / 2.0,
        hit_size,
        hit_size,
    );

    // Only the play/pause button is rendered; prev/next are invisible.
    (None, Some(play_rect), None)
}

#[cfg(test)]
mod tests {
    use super::{
        LYRIC_TRANSITION_BLUR_SIGMA, LYRIC_TRANSITION_OFFSET, char_lift_step,
        lyric_transition_progress, lyric_transition_style,
    };

    #[test]
    fn lyric_transition_progress_is_smoothstep() {
        assert_eq!(lyric_transition_progress(0.0), 0.0);
        assert_eq!(lyric_transition_progress(0.5), 0.5);
        assert_eq!(lyric_transition_progress(1.0), 1.0);
        // 越界输入被夹紧，避免过渡结束后继续漂移
        assert_eq!(lyric_transition_progress(-1.0), 0.0);
        assert_eq!(lyric_transition_progress(2.0), 1.0);
    }

    #[test]
    fn lyric_transition_style_matches_winisland_modes() {
        let (blur, offset, old_alpha, new_alpha) = lyric_transition_style("blur", 0.0);
        assert_eq!(blur, LYRIC_TRANSITION_BLUR_SIGMA);
        assert_eq!(offset, LYRIC_TRANSITION_OFFSET);
        assert_eq!((old_alpha, new_alpha), (1.0, 0.0));

        let (blur, offset, old_alpha, new_alpha) = lyric_transition_style("slide", 0.0);
        assert_eq!(blur, 0.0);
        assert_eq!(offset, LYRIC_TRANSITION_OFFSET);
        assert_eq!((old_alpha, new_alpha), (1.0, 0.0));

        // fade 无位移无模糊，且前半段只有旧行、后半段只有新行
        let (blur, offset, old_alpha, new_alpha) = lyric_transition_style("fade", 0.25);
        assert_eq!((blur, offset), (0.0, 0.0));
        assert_eq!((old_alpha, new_alpha), (0.5, 0.0));
        let (_, _, old_alpha, new_alpha) = lyric_transition_style("fade", 0.75);
        assert_eq!((old_alpha, new_alpha), (0.0, 0.5));
    }

    #[test]
    fn lyric_transition_style_unknown_mode_falls_back_to_blur() {
        assert_eq!(
            lyric_transition_style("random", 0.0),
            lyric_transition_style("blur", 0.0)
        );
    }

    /// 逐字上浮必须在当前字唱完前走完，否则换字时会看到瞬移。
    #[test]
    fn char_lift_finishes_quickly_enough() {
        // dt = 1.0 对应 60fps 下的标准帧步进
        let frames = 1.0 / char_lift_step(1.0);
        assert!(
            frames <= 30.0,
            "逐字上浮耗时过长，看起来像瞬移: {frames} 帧"
        );
        assert!(frames >= 2.0, "逐字上浮过快，会失去动画感: {frames} 帧");
    }

    /// 旧行渲染不得推进或重置当前行的逐字上浮进度，
    /// 否则当前行的上浮动画会被每帧打断，退化成瞬移。
    #[test]
    fn old_line_does_not_touch_lift_progress() {
        use super::{
            CHAR_LIFT_ANIM, DrawCurrentLyricCharactersParams, draw_current_lyric_characters,
        };
        use crate::core::lyrics::LyricCharacter;
        use skia_safe::{Color, ISize, surfaces};

        let mut surface = surfaces::raster_n32_premul(ISize::new(160, 48)).unwrap();
        let chars = [
            LyricCharacter {
                s: 0,
                e: 500,
                t: "你".to_string(),
            },
            LyricCharacter {
                s: 500,
                e: 1000,
                t: "好".to_string(),
            },
        ];
        let mut draw = |char_idx: usize, advance_lift: bool| {
            draw_current_lyric_characters(DrawCurrentLyricCharactersParams {
                canvas: surface.canvas(),
                chars: &chars,
                char_idx,
                current_char_progress: Some(0.5),
                text_x: 8.0,
                text_y: 24.0,
                text_centered: false,
                lyric_font_sz: 14.0,
                fade_alpha: 255,
                resolved_char_played: Color::BLUE,
                resolved_char_unplayed: Color::WHITE,
                char_gradient: Default::default(),
                char_lift_animation: true,
                advance_lift,
                dt: 1.0,
                blur_filter: None,
            });
        };
        for _ in 0..3 {
            draw(0, true);
        }
        let before = CHAR_LIFT_ANIM.with(|cell| *cell.borrow());
        assert!(
            before > 0.0 && before < 1.0,
            "当前行的上浮进度没有推进: {before}"
        );
        draw(1, false);
        let after = CHAR_LIFT_ANIM.with(|cell| *cell.borrow());
        assert_eq!(before, after, "旧行渲染改动了当前行的上浮进度");
    }
}
