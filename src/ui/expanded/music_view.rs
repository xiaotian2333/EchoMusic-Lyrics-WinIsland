use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};

use skia_safe::canvas::SrcRectConstraint;
use skia_safe::{
    Canvas, Color, Data, FilterMode, FontStyle, ISize, Image, ImageInfo, MipmapMode, Paint, Point,
    RRect, Rect, SamplingOptions, image_filters, images,
};

use crate::core::lyrics::ClimaxMarker;
use crate::core::media_info::MediaInfo;
use crate::icons::arrows::draw_arrow_right;
use crate::icons::controls::{
    draw_control_triangle, draw_pause_button, draw_play_button, draw_star_button,
};
use crate::icons::play_mode::draw_play_mode_icon;
use crate::utils::font::{DrawTextCachedParams, FontManager};
use crate::utils::physics::{Spring, dt_smoothing_factor};
use crate::utils::scroll::{ScrollDrawParams, ScrollText};

use super::spectrum::{
    DrawVisualizerParams, SpectrumFill, VizSlot, clear_spectrum_cache, draw_visualizer,
};

const CONTROL_BUTTON_GAP: f32 = 75.0;
const FAVORITE_BUTTON_SCALE: f32 = 1.12;
const CLIMAX_TICK_WIDTH: f32 = 3.0;
const CLIMAX_TICK_OUTSET: f32 = 2.0;

type PaletteCache = (HashMap<String, Vec<Color>>, VecDeque<String>);

thread_local! {
    static IMG_CACHE: RefCell<Option<(String, Image)>> = const { RefCell::new(None) };
    /// 解码失败缓存键：同一份损坏封面只解码一次，避免每帧重复全量解码与告警刷屏
    static IMG_FAILED_KEY: RefCell<Option<String>> = const { RefCell::new(None) };
    static COLOR_CACHE: RefCell<PaletteCache> = RefCell::new((HashMap::new(), VecDeque::new()));
    static PROGRESS_SMOOTH: RefCell<f32> = const { RefCell::new(-1.0) };
    static PAUSE_ANIM: RefCell<f32> = const { RefCell::new(0.0) };
    static PAUSE_SPRING: RefCell<Spring> = RefCell::new(Spring::new(1.0));
    static PREV_SKIP_ANIM: RefCell<Option<std::time::Instant>> = const { RefCell::new(None) };
    static NEXT_SKIP_ANIM: RefCell<Option<std::time::Instant>> = const { RefCell::new(None) };
    static LOCAL_PLAY_STATE: RefCell<Option<(bool, std::time::Instant)>> = const { RefCell::new(None) };
    static TITLE_SCROLL: RefCell<ScrollText> = RefCell::new(ScrollText::new());
    static ARTIST_SCROLL: RefCell<ScrollText> = RefCell::new(ScrollText::new());
    static COVER_FLIP_ANIM: RefCell<Option<std::time::Instant>> = const { RefCell::new(None) };
    static COVER_FLIP_OLD_IMG: RefCell<Option<Image>> = const { RefCell::new(None) };
    static PROGRESS_HOVER: RefCell<(bool, f32)> = const { RefCell::new((false, 0.0)) };
    static PROGRESS_DRAGGING: RefCell<bool> = const { RefCell::new(false) };
    static COVER_ROTATION: RefCell<f32> = const { RefCell::new(0.0) };
}

pub fn set_progress_dragging(active: bool) {
    PROGRESS_DRAGGING.with(|cell| {
        *cell.borrow_mut() = active;
    });
}

pub fn trigger_pause_click(current_is_playing: bool) {
    PAUSE_SPRING.with(|cell| {
        let mut s = cell.borrow_mut();
        s.velocity = -0.25;
    });
    LOCAL_PLAY_STATE.with(|cell| {
        *cell.borrow_mut() = Some((!current_is_playing, std::time::Instant::now()));
    });
}

pub fn trigger_prev_click() {
    PREV_SKIP_ANIM.with(|cell| {
        *cell.borrow_mut() = Some(std::time::Instant::now());
    });
}

pub fn trigger_next_click() {
    NEXT_SKIP_ANIM.with(|cell| {
        *cell.borrow_mut() = Some(std::time::Instant::now());
    });
}

fn ease_out_back(t: f32) -> f32 {
    let c1 = 1.70158_f32;
    let c3 = c1 + 1.0;
    1.0 + c3 * (t - 1.0).powi(3) + c1 * (t - 1.0).powi(2)
}

/// 切歌按钮飞出动画的进度；动画超过 0.5 秒后自动清空状态。
fn skip_anim_progress(
    cell: &'static std::thread::LocalKey<RefCell<Option<std::time::Instant>>>,
) -> Option<f32> {
    cell.with(|cell| {
        let start = *cell.borrow();
        match start {
            Some(s) => {
                let t = s.elapsed().as_secs_f32() / 0.5;
                if t >= 1.0 {
                    *cell.borrow_mut() = None;
                    return None;
                }
                Some(t)
            }
            None => None,
        }
    })
}

/// 绘制切歌时的按钮飞出动画；`mirrored` 为上一首按钮（左侧镜像绘制）。
struct SkipAnimParams<'a> {
    canvas: &'a Canvas,
    cx: f32,
    cy: f32,
    alpha: u8,
    scale: f32,
    use_blur: bool,
    text_color: Color,
    progress: Option<f32>,
    mirrored: bool,
}

fn draw_skip_anim(params: SkipAnimParams<'_>) {
    let SkipAnimParams {
        canvas,
        cx,
        cy,
        alpha,
        scale,
        use_blur,
        text_color,
        progress,
        mirrored,
    } = params;
    canvas.save();
    canvas.translate((cx, cy));
    if mirrored {
        canvas.scale((-1.0, 1.0));
    }
    if let Some(t) = progress {
        let skip_blur = (1.0 - t / 0.3).max(0.0) * 6.0 * scale;
        if skip_blur > 0.1 && use_blur {
            let mut blur_paint = Paint::default();
            blur_paint.set_image_filter(image_filters::blur(
                (skip_blur, skip_blur * 0.3),
                None,
                None,
                None,
            ));
            canvas.save_layer(&skia_safe::canvas::SaveLayerRec::default().paint(&blur_paint));
        }

        let shoot_t = (t / 0.25).min(1.0);
        let shoot_x = 10.92 * scale + 22.0 * scale * shoot_t;
        let shoot_alpha = ((alpha as f32) * (1.0 - shoot_t)) as u8;
        if shoot_alpha > 0 {
            draw_control_triangle(canvas, shoot_x, 0.0, shoot_alpha, 0.055, scale, text_color);
        }

        let move_t = (t / 0.55).min(1.0);
        let mid_x = -10.92 * scale + (10.92 * 2.0) * scale * move_t;
        let mid_s = 0.050 + (0.055 - 0.050) * move_t;
        draw_control_triangle(canvas, mid_x, 0.0, alpha, mid_s, scale, text_color);

        let fade_raw = ((t - 0.15) / 0.85).clamp(0.0, 1.0);
        let fade_eased = ease_out_back(fade_raw);
        let new_x = -25.0 * scale + (25.0 - 10.92) * scale * fade_eased;
        let new_alpha = ((alpha as f32) * fade_raw) as u8;
        if new_alpha > 0 {
            draw_control_triangle(canvas, new_x, 0.0, new_alpha, 0.050, scale, text_color);
        }

        if skip_blur > 0.1 && use_blur {
            canvas.restore();
        }
    } else {
        draw_control_triangle(canvas, -10.92 * scale, 0.0, alpha, 0.050, scale, text_color);
        draw_control_triangle(canvas, 10.92 * scale, 0.0, alpha, 0.055, scale, text_color);
    }
    canvas.restore();
}

struct CoverLayout {
    size: f32,
    x: f32,
    y: f32,
}

fn cover_layout(ox: f32, oy: f32, scale: f32, cover_shape: &str) -> CoverLayout {
    let base_size = 72.0 * scale;
    if cover_shape == "circle" {
        let size = base_size * 1.08;
        let offset = (size - base_size) / 2.0;
        CoverLayout {
            size,
            x: ox + 28.0 * scale - offset,
            y: oy + 24.0 * scale - offset,
        }
    } else {
        CoverLayout {
            size: base_size,
            x: ox + 28.0 * scale,
            y: oy + 24.0 * scale,
        }
    }
}

pub fn trigger_cover_flip() {
    let old_img = IMG_CACHE.with(|cache| cache.borrow().as_ref().map(|(_, img)| img.clone()));
    COVER_FLIP_OLD_IMG.with(|cell| {
        *cell.borrow_mut() = old_img;
    });
    COVER_FLIP_ANIM.with(|cell| {
        *cell.borrow_mut() = Some(std::time::Instant::now());
    });
}

pub fn set_progress_hover(active: bool) {
    PROGRESS_HOVER.with(|cell| {
        cell.borrow_mut().0 = active;
    });
}

pub fn get_pause_btn_rect(
    ox: f32,
    oy: f32,
    w: f32,
    _h: f32,
    scale: f32,
    cover_shape: &str,
) -> (f32, f32, f32, f32) {
    let cover = cover_layout(ox, oy, scale, cover_shape);
    let bar_y = cover.y + cover.size + 18.0 * scale;
    let btn_cy = bar_y + 42.0 * scale;
    let hit = 40.0 * scale;
    let btn_cx = ox + w / 2.0;
    (btn_cx - hit / 2.0, btn_cy - hit / 2.0, hit, hit)
}

pub fn get_prev_btn_rect(
    ox: f32,
    oy: f32,
    w: f32,
    _h: f32,
    scale: f32,
    cover_shape: &str,
) -> (f32, f32, f32, f32) {
    let cover = cover_layout(ox, oy, scale, cover_shape);
    let bar_y = cover.y + cover.size + 18.0 * scale;
    let btn_cy = bar_y + 42.0 * scale;
    let hit = 36.0 * scale;
    let btn_cx = ox + w / 2.0 - CONTROL_BUTTON_GAP * scale;
    (btn_cx - hit / 2.0, btn_cy - hit / 2.0, hit, hit)
}

pub fn get_next_btn_rect(
    ox: f32,
    oy: f32,
    w: f32,
    _h: f32,
    scale: f32,
    cover_shape: &str,
) -> (f32, f32, f32, f32) {
    let cover = cover_layout(ox, oy, scale, cover_shape);
    let bar_y = cover.y + cover.size + 18.0 * scale;
    let btn_cy = bar_y + 42.0 * scale;
    let hit = 36.0 * scale;
    let btn_cx = ox + w / 2.0 + CONTROL_BUTTON_GAP * scale;
    (btn_cx - hit / 2.0, btn_cy - hit / 2.0, hit, hit)
}

pub fn get_play_mode_btn_rect(
    ox: f32,
    oy: f32,
    w: f32,
    _h: f32,
    scale: f32,
    cover_shape: &str,
) -> (f32, f32, f32, f32) {
    let cover = cover_layout(ox, oy, scale, cover_shape);
    let bar_y = cover.y + cover.size + 18.0 * scale;
    let btn_cy = bar_y + 42.0 * scale;
    let hit = 36.0 * scale;
    let btn_cx = ox + w / 2.0 + CONTROL_BUTTON_GAP * 2.0 * scale;
    (btn_cx - hit / 2.0, btn_cy - hit / 2.0, hit, hit)
}

pub fn get_favorite_btn_rect(
    ox: f32,
    oy: f32,
    w: f32,
    _h: f32,
    scale: f32,
    cover_shape: &str,
) -> (f32, f32, f32, f32) {
    let cover = cover_layout(ox, oy, scale, cover_shape);
    let bar_y = cover.y + cover.size + 18.0 * scale;
    let btn_cy = bar_y + 42.0 * scale;
    let hit = 36.0 * FAVORITE_BUTTON_SCALE * scale;
    let btn_cx = ox + w / 2.0 - CONTROL_BUTTON_GAP * 2.0 * scale;
    (btn_cx - hit / 2.0, btn_cy - hit / 2.0, hit, hit)
}

pub fn get_music_info_rect(
    ox: f32,
    oy: f32,
    w: f32,
    scale: f32,
    cover_shape: &str,
) -> (f32, f32, f32, f32) {
    let cover = cover_layout(ox, oy, scale, cover_shape);
    let text_x = cover.x + cover.size + 16.0 * scale;
    let max_text_w = w - (text_x - ox) - 100.0 * scale;
    let title_y = cover.y + 26.0 * scale;
    let artist_y = title_y + 22.0 * scale;
    let padding = 8.0 * scale;
    let right = (text_x + max_text_w).max(cover.x + cover.size);
    let bottom = (artist_y + padding).max(cover.y + cover.size);
    (cover.x, cover.y, right - cover.x, bottom - cover.y)
}

pub fn get_progress_bar_rect(
    ox: f32,
    oy: f32,
    w: f32,
    _media: &MediaInfo,
    music_active: bool,
    scale: f32,
    cover_shape: &str,
) -> Option<(f32, f32, f32, f32)> {
    if !music_active {
        return None;
    }
    let cover = cover_layout(ox, oy, scale, cover_shape);
    let bar_y = cover.y + cover.size + 18.0 * scale;
    let time_w = 36.0 * scale;
    let bar_full_left = cover.x;
    let bar_full_right = cover.x + w - 48.0 * scale;
    let bar_left = bar_full_left + time_w + 4.0 * scale;
    let bar_right = bar_full_right - time_w - 4.0 * scale;
    let hit_h = 16.0 * scale;
    Some((bar_left, bar_right, bar_y - hit_h / 2.0, hit_h))
}

/// 高潮标记竖条在进度条上的水平中心；时长未知时无法定位，两端点都不返回
fn climax_tick_centers(
    marker: ClimaxMarker,
    duration_ms: u64,
    bar_left: f32,
    bar_w: f32,
) -> (Option<f32>, Option<f32>) {
    if duration_ms == 0 || bar_w <= 0.0 {
        return (None, None);
    }
    let center = |position_ms: u64| {
        bar_left + bar_w * (position_ms as f32 / duration_ms as f32).clamp(0.0, 1.0)
    };
    (marker.start_ms.map(center), marker.end_ms.map(center))
}

pub fn draw_text_cached(params: DrawTextCachedParams<'_>) {
    FontManager::global().draw_text_cached(params);
}

pub fn get_cached_media_image(media: &MediaInfo) -> Option<Image> {
    get_cached_media_image_with_key(media).map(|(img, _)| img)
}

fn bytes_to_skia_image(data: &[u8]) -> Option<Image> {
    if let Some(image) = Image::from_encoded(Data::new_copy(data)) {
        return Some(image);
    }
    log::debug!(
        "Skia 无法解码封面 ({} bytes)，尝试 image crate 后备",
        data.len()
    );
    let img = image::load_from_memory(data).ok()?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let raw = rgba.into_raw();
    let info = ImageInfo::new(
        ISize::new(w as i32, h as i32),
        skia_safe::ColorType::RGBA8888,
        skia_safe::AlphaType::Unpremul,
        None,
    );
    let pixel_data = Data::new_copy(&raw);
    images::raster_from_data(&info, pixel_data, (w * 4) as usize)
}

pub fn get_cached_media_image_with_key(media: &MediaInfo) -> Option<(Image, String)> {
    if media.title.is_empty() {
        return None;
    }
    let cache_key = format!(
        "{}|{}|{:016x}",
        media.title, media.artist, media.thumbnail_hash
    );

    let mut result: Option<(Image, String)> = None;
    IMG_CACHE.with(|cache| {
        let mut cache_mut = cache.borrow_mut();
        if let Some((key, img)) = cache_mut.as_ref()
            && key == &cache_key
        {
            result = Some((img.clone(), key.clone()));
            return;
        }
        // 同一份损坏封面已解码失败过，直接跳过，避免每帧重试
        let already_failed =
            IMG_FAILED_KEY.with(|failed| failed.borrow().as_ref() == Some(&cache_key));
        if already_failed {
            return;
        }
        if let Some(ref bytes_arc) = media.thumbnail
            && let Some(image) = bytes_to_skia_image(bytes_arc)
        {
            *cache_mut = Some((cache_key.clone(), image.clone()));
            result = Some((image, cache_key));
        } else if media.thumbnail.is_some() {
            IMG_FAILED_KEY.with(|failed| {
                *failed.borrow_mut() = Some(cache_key);
            });
        }
    });
    result
}

pub fn get_media_palette(media: &MediaInfo) -> Vec<Color> {
    if let Some((img, cache_key)) = get_cached_media_image_with_key(media) {
        get_palette_from_image(&img, &cache_key)
    } else {
        vec![
            Color::from_rgb(180, 180, 180),
            Color::from_rgb(100, 100, 100),
        ]
    }
}

pub fn clear_cover_cache() {
    IMG_CACHE.with(|cell| {
        *cell.borrow_mut() = None;
    });
    IMG_FAILED_KEY.with(|cell| {
        *cell.borrow_mut() = None;
    });
    COVER_FLIP_OLD_IMG.with(|cell| {
        *cell.borrow_mut() = None;
    });
    // 频谱填充派生自封面，封面缓存失效时同步失效
    clear_spectrum_cache();
}

pub struct DrawMusicPageParams<'a> {
    pub canvas: &'a Canvas,
    pub ox: f32,
    pub oy: f32,
    pub w: f32,
    pub h: f32,
    pub alpha: u8,
    pub media: &'a MediaInfo,
    pub music_active: bool,
    pub view_offset: f32,
    pub scale: f32,
    pub expansion_progress: f32,
    pub viz_h_scale: f32,
    pub use_blur: bool,
    pub font_size: f32,
    pub cover_shape: &'a str,
    pub cover_rotate: bool,
    pub dt: f32,
    pub text_color: Color,
    pub text_color_sec: Color,
    /// 频谱条填充来源（WinIsland 原版：封面主色网格或默认配色）
    pub spectrum_fill: &'a SpectrumFill,
}

pub fn get_visualizer_hit_rect(x: f32, y: f32, w_scale: f32, h_scale: f32) -> (f32, f32, f32, f32) {
    let bar_count = 6.0;
    let bar_w = 3.0 * w_scale;
    let spacing = 2.0 * w_scale;
    let max_h = 28.0 * h_scale;
    let width = bar_count * (bar_w + spacing);
    let start_x = x - width / 2.0;
    let padding = 6.0 * w_scale.max(0.8);
    (
        start_x - padding,
        y - max_h / 2.0 - padding,
        width + padding * 2.0,
        max_h + padding * 2.0,
    )
}

pub fn get_expanded_visualizer_hit_rect(
    ox: f32,
    oy: f32,
    w: f32,
    scale: f32,
    expansion_progress: f32,
    cover_shape: &str,
) -> (f32, f32, f32, f32) {
    let cover = cover_layout(ox, oy, scale, cover_shape);
    let title_y = cover.y + 26.0 * scale;
    let viz_x_offset = 17.0 + (45.0 - 17.0) * expansion_progress;
    let viz_h_scale = (0.45 + (1.0 - 0.45) * expansion_progress) * scale;
    get_visualizer_hit_rect(
        ox + w - viz_x_offset * scale,
        title_y - 4.0 * scale,
        scale,
        viz_h_scale,
    )
}

pub fn draw_music_page(params: DrawMusicPageParams<'_>) -> bool {
    let DrawMusicPageParams {
        canvas,
        ox,
        oy,
        w,
        h,
        alpha,
        media,
        music_active,
        view_offset,
        scale,
        expansion_progress,
        viz_h_scale,
        use_blur,
        font_size,
        cover_shape,
        cover_rotate,
        dt,
        text_color,
        text_color_sec,
        spectrum_fill,
    } = params;

    let arrow_alpha = (alpha as f32 * (1.0 - view_offset * 5.0).clamp(0.0, 1.0)) as u8;
    if arrow_alpha > 0 {
        draw_arrow_right(
            canvas,
            ox + w - 12.0 * scale,
            oy + h / 2.0,
            arrow_alpha,
            scale,
            text_color,
        );
    }
    let cover = cover_layout(ox, oy, scale, cover_shape);
    let img_size = cover.size;
    let img_x = cover.x;
    let img_y = cover.y;
    let image_to_draw = if music_active {
        get_cached_media_image(media)
    } else {
        None
    };

    let pause_s = PAUSE_SPRING.with(|cell| cell.borrow().value);
    let mut effective_is_playing = media.is_playing;
    LOCAL_PLAY_STATE.with(|cell| {
        let mut opt = cell.borrow_mut();
        if let Some((opt_val, time)) = *opt {
            if media.is_playing == opt_val || time.elapsed().as_millis() > 2000 {
                *opt = None;
            } else {
                effective_is_playing = opt_val;
            }
        }
    });

    let pause_t = PAUSE_ANIM.with(|cell| {
        let mut v = cell.borrow_mut();
        let target = if effective_is_playing { 1.0_f32 } else { 0.0 };
        if pause_s < 0.15 {
            *v = target;
        } else {
            *v += (target - *v) * dt_smoothing_factor(0.12, dt);
            if (*v - target).abs() < 0.005 {
                *v = target;
            }
        }
        *v
    });

    let cover_scale = 0.85 + 0.15 * pause_t;
    let cover_brightness = 0.75 + 0.25 * pause_t;

    let (flip_scale_x, flip_blur_sigma, flip_use_old) = COVER_FLIP_ANIM.with(|cell| {
        let start = *cell.borrow();
        match start {
            Some(s) => {
                let t = (s.elapsed().as_secs_f32() / 0.5).min(1.0);
                if t >= 1.0 {
                    *cell.borrow_mut() = None;
                    (1.0_f32, 0.0_f32, false)
                } else {
                    let cos_val = (t * std::f32::consts::PI).cos();
                    let sx = cos_val.abs().max(0.05);
                    let blur = (1.0 - cos_val.abs()) * 10.0 * scale;
                    (sx, blur, cos_val > 0.0)
                }
            }
            None => (1.0, 0.0, false),
        }
    });

    let flip_old_img = if flip_use_old {
        COVER_FLIP_OLD_IMG.with(|cell| cell.borrow().clone())
    } else {
        None
    };

    let cover_img = if flip_use_old {
        flip_old_img.or(image_to_draw.clone())
    } else {
        image_to_draw.clone()
    };

    canvas.save();
    let img_cx = img_x + img_size / 2.0;
    let img_cy = img_y + img_size / 2.0;
    canvas.translate((img_cx, img_cy));

    let is_rotating = cover_rotate && cover_shape == "circle" && effective_is_playing;
    let rotation_angle = COVER_ROTATION.with(|cell| {
        let mut angle = cell.borrow_mut();
        if is_rotating {
            *angle += 0.5 * dt;
            if *angle >= 360.0 {
                *angle -= 360.0;
            }
        }
        *angle
    });

    if cover_rotate && cover_shape == "circle" {
        canvas.rotate(rotation_angle, None);
    }

    canvas.scale((cover_scale * flip_scale_x, cover_scale));
    canvas.translate((-img_cx, -img_cy));

    if flip_blur_sigma > 0.1 && use_blur {
        let mut blur_paint = Paint::default();
        blur_paint.set_image_filter(image_filters::blur(
            (flip_blur_sigma, flip_blur_sigma * 0.3),
            None,
            None,
            None,
        ));
        canvas.save_layer(&skia_safe::canvas::SaveLayerRec::default().paint(&blur_paint));
    }

    if cover_shape == "circle" {
        canvas.clip_rrect(
            RRect::new_rect_xy(
                Rect::from_xywh(img_x, img_y, img_size, img_size),
                img_size / 2.0,
                img_size / 2.0,
            ),
            skia_safe::ClipOp::Intersect,
            true,
        );
    } else {
        canvas.clip_rrect(
            RRect::new_rect_xy(
                Rect::from_xywh(img_x, img_y, img_size, img_size),
                14.0 * scale,
                14.0 * scale,
            ),
            skia_safe::ClipOp::Intersect,
            true,
        );
    }
    if let Some(img) = cover_img {
        let mut img_paint = Paint::default();
        img_paint.set_anti_alias(true);
        let final_alpha = (alpha as f32 * cover_brightness) / 255.0;
        img_paint.set_alpha_f(final_alpha);
        let img_w = img.width() as f32;
        let img_h = img.height() as f32;
        let src_rect = if img_w > 0.0 && img_h > 0.0 {
            let aspect = img_w / img_h;
            let src: Rect = if aspect > 1.0 {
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
            &img,
            src_rect.as_ref().map(|r| (r, SrcRectConstraint::Fast)),
            Rect::from_xywh(img_x, img_y, img_size, img_size),
            SamplingOptions::new(FilterMode::Linear, MipmapMode::Linear),
            &img_paint,
        );
    } else {
        draw_placeholder(canvas, img_x, img_y, img_size, alpha, scale, text_color);
    }
    if flip_blur_sigma > 0.1 && use_blur {
        canvas.restore();
    }
    canvas.restore();
    let text_x = img_x + img_size + 16.0 * scale;
    let max_text_w = w - (text_x - ox) - 100.0 * scale;
    let title_y = img_y + 26.0 * scale;
    let mut text_paint = Paint::default();
    text_paint.set_anti_alias(true);
    let no_music = crate::core::i18n::tr("no_music_playing");
    let unknown_artist = crate::core::i18n::tr("unknown_artist");
    let title = if !music_active || media.title.is_empty() {
        no_music.as_str()
    } else {
        &media.title
    };
    let artist = if !music_active || media.artist.is_empty() {
        unknown_artist.as_str()
    } else {
        &media.artist
    };

    text_paint.set_color(Color::from_argb(
        alpha,
        text_color.r(),
        text_color.g(),
        text_color.b(),
    ));
    let title_font_size = if font_size > 0.0 {
        font_size * scale
    } else {
        15.0 * scale
    };
    let title_style = FontStyle::bold();

    TITLE_SCROLL.with(|cell| {
        let mut scroll = cell.borrow_mut();
        scroll.draw(ScrollDrawParams {
            canvas,
            text: title,
            x: text_x,
            y: title_y,
            max_w: max_text_w,
            size: title_font_size,
            style: title_style,
            paint: &text_paint,
            scale,
        });
    });

    text_paint.set_color(Color::from_argb(
        (alpha as f32 * 0.6) as u8,
        text_color_sec.r(),
        text_color_sec.g(),
        text_color_sec.b(),
    ));
    let artist_y = title_y + 22.0 * scale;
    let artist_font_size = if font_size > 0.0 {
        font_size * scale
    } else {
        15.0 * scale
    };
    let artist_style = FontStyle::normal();

    ARTIST_SCROLL.with(|cell| {
        let mut scroll = cell.borrow_mut();
        scroll.draw(ScrollDrawParams {
            canvas,
            text: artist,
            x: text_x,
            y: artist_y,
            max_w: max_text_w,
            size: artist_font_size,
            style: artist_style,
            paint: &text_paint,
            scale,
        });
    });

    if music_active {
        let bar_y = img_y + img_size + 18.0 * scale;
        let time_font_size = if font_size > 0.0 {
            font_size * 0.67 * scale
        } else {
            10.0 * scale
        };
        let time_w = 36.0 * scale;

        let current_pos_ms = media.effective_position_ms(0);
        let duration_ms = media.effective_duration_ms();
        let current_pos_ms = if duration_ms > 0 {
            current_pos_ms.min(duration_ms)
        } else {
            current_pos_ms
        };
        let raw_progress = if duration_ms > 0 {
            current_pos_ms as f32 / duration_ms as f32
        } else {
            0.0
        };

        let progress = PROGRESS_SMOOTH.with(|cell| {
            let mut smooth = cell.borrow_mut();
            let dragging = PROGRESS_DRAGGING.with(|d| *d.borrow());
            if dragging || *smooth < 0.0 || (*smooth < 0.02 && raw_progress > 0.02) {
                *smooth = raw_progress;
            } else {
                let diff = (raw_progress - *smooth).abs();
                if diff > 0.3 {
                    *smooth = raw_progress;
                } else {
                    *smooth += (raw_progress - *smooth) * dt_smoothing_factor(0.15, dt);
                }
            }
            *smooth
        });

        let elapsed_secs = (current_pos_ms / 1000) as u32;
        let elapsed_str = format!("{}:{:02}", elapsed_secs / 60, elapsed_secs % 60);
        let remaining_str = if duration_ms > 0 {
            let remaining_secs = (duration_ms.saturating_sub(current_pos_ms) / 1000) as u32;
            format!("-{}:{:02}", remaining_secs / 60, remaining_secs % 60)
        } else {
            "--:--".to_string()
        };

        let bar_full_left = img_x;
        let bar_full_right = img_x + w - 48.0 * scale;

        let bar_left = bar_full_left + time_w + 4.0 * scale;
        let bar_right = bar_full_right - time_w - 4.0 * scale;
        let bar_total_w = bar_right - bar_left;

        let hover_t = PROGRESS_HOVER.with(|cell| {
            let mut state = cell.borrow_mut();
            let target = if state.0 { 1.0_f32 } else { 0.0 };
            state.1 += (target - state.1) * dt_smoothing_factor(0.18, dt);
            if (state.1 - target).abs() < 0.005 {
                state.1 = target;
            }
            state.1
        });

        let bar_h = (5.5 + 3.5 * hover_t) * scale;
        let bar_center_y = bar_y;
        let bar_radius = bar_h / 2.0;

        let text_baseline_y = bar_center_y + time_font_size * 0.35;

        let time_alpha_factor = 0.5 + 0.5 * hover_t;
        let mut time_paint = Paint::default();
        time_paint.set_anti_alias(true);
        time_paint.set_color(Color::from_argb(
            (alpha as f32 * time_alpha_factor) as u8,
            text_color.r(),
            text_color.g(),
            text_color.b(),
        ));

        let elapsed_w = FontManager::global().measure_text_cached(
            &elapsed_str,
            time_font_size,
            FontStyle::normal(),
        );
        draw_text_cached(DrawTextCachedParams {
            canvas,
            text: &elapsed_str,
            x: bar_left - elapsed_w - 6.0 * scale,
            y: text_baseline_y,
            size: time_font_size,
            bold: false,
            paint: &time_paint,
        });

        draw_text_cached(DrawTextCachedParams {
            canvas,
            text: &remaining_str,
            x: bar_right + 6.0 * scale,
            y: text_baseline_y,
            size: time_font_size,
            bold: false,
            paint: &time_paint,
        });

        let mut track_paint = Paint::default();
        track_paint.set_anti_alias(true);
        track_paint.set_color(Color::from_argb(
            (alpha as f32 * 0.25) as u8,
            text_color.r(),
            text_color.g(),
            text_color.b(),
        ));
        let track_rect = Rect::from_xywh(bar_left, bar_center_y - bar_h / 2.0, bar_total_w, bar_h);
        canvas.draw_round_rect(track_rect, bar_radius, bar_radius, &track_paint);

        let filled_w = (bar_total_w * progress).max(bar_h);
        let mut fill_paint = Paint::default();
        fill_paint.set_anti_alias(true);
        fill_paint.set_color(Color::from_argb(
            alpha,
            text_color.r(),
            text_color.g(),
            text_color.b(),
        ));
        let fill_rect = Rect::from_xywh(bar_left, bar_center_y - bar_h / 2.0, filled_w, bar_h);
        let fill_rrect = RRect::new_rect_radii(
            fill_rect,
            &[
                Point::new(bar_radius, bar_radius),
                Point::new(0.0, 0.0),
                Point::new(0.0, 0.0),
                Point::new(bar_radius, bar_radius),
            ],
        );
        canvas.draw_rrect(fill_rrect, &fill_paint);

        // 高潮标记竖条与已播放填充同色，需略高于进度条才能在已播放区分辨出来
        if let Some(marker) = media.climax_marker {
            let tick_w = CLIMAX_TICK_WIDTH * scale;
            let tick_h = bar_h + CLIMAX_TICK_OUTSET * 2.0 * scale;
            let (start_x, end_x) = climax_tick_centers(marker, duration_ms, bar_left, bar_total_w);
            for center_x in [start_x, end_x].into_iter().flatten() {
                let tick_rect = Rect::from_xywh(
                    center_x - tick_w / 2.0,
                    bar_center_y - tick_h / 2.0,
                    tick_w,
                    tick_h,
                );
                canvas.draw_round_rect(tick_rect, tick_w / 2.0, tick_w / 2.0, &fill_paint);
            }
        }

        let btn_cx = ox + w / 2.0;
        let btn_cy = bar_center_y + bar_h / 2.0 + 42.0 * scale;
        let skip_gap = CONTROL_BUTTON_GAP * scale;

        let (fav_x, _, fav_w, _) = get_favorite_btn_rect(ox, oy, w, h, scale, cover_shape);
        let fav_cx = fav_x + fav_w / 2.0;
        let fav_color = if media.is_favorite {
            text_color
        } else {
            text_color_sec
        };
        let fav_alpha = if media.is_favorite {
            alpha
        } else {
            (alpha as f32 * 0.55) as u8
        };
        draw_star_button(
            canvas,
            fav_cx,
            btn_cy,
            fav_alpha,
            scale * FAVORITE_BUTTON_SCALE,
            fav_color,
        );

        let prev_t = skip_anim_progress(&PREV_SKIP_ANIM);
        draw_skip_anim(SkipAnimParams {
            canvas,
            cx: btn_cx - skip_gap,
            cy: btn_cy,
            alpha,
            scale,
            use_blur,
            text_color,
            progress: prev_t,
            mirrored: true,
        });

        let (pause_s, pause_blur) = PAUSE_SPRING.with(|cell| {
            let mut s = cell.borrow_mut();
            if s.velocity < 0.0 {
                s.value = (s.value + s.velocity * dt).max(0.01);
                s.velocity *= 0.8_f32.powf(dt);
                if s.velocity > -0.01 || s.value <= 0.01 {
                    s.velocity = 0.0;
                }
            } else {
                s.velocity = (1.0 - s.value) * 0.15 * dt;
                s.value += s.velocity;
            }
            (s.value, (s.velocity.abs() * 40.0 * scale).clamp(0.0, 15.0))
        });

        canvas.save();
        if pause_blur > 0.1 && use_blur {
            let mut blur_paint = Paint::default();
            blur_paint.set_image_filter(image_filters::blur(
                (pause_blur, pause_blur),
                None,
                None,
                None,
            ));
            canvas.save_layer(&skia_safe::canvas::SaveLayerRec::default().paint(&blur_paint));
        }
        canvas.translate((btn_cx, btn_cy));
        canvas.scale((pause_s, pause_s));
        if pause_t > 0.99 {
            draw_pause_button(canvas, 0.0, 0.0, alpha, scale, text_color);
        } else if pause_t < 0.01 {
            draw_play_button(canvas, 0.0, 0.0, alpha, scale, text_color);
        } else {
            let pause_alpha = (alpha as f32 * pause_t) as u8;
            let play_alpha = (alpha as f32 * (1.0 - pause_t)) as u8;

            if pause_alpha > 0 {
                draw_pause_button(canvas, 0.0, 0.0, pause_alpha, scale, text_color);
            }

            if play_alpha > 0 {
                draw_play_button(canvas, 0.0, 0.0, play_alpha, scale, text_color);
            }
        }
        if pause_blur > 0.1 && use_blur {
            canvas.restore();
        }
        canvas.restore();

        let next_t = skip_anim_progress(&NEXT_SKIP_ANIM);
        draw_skip_anim(SkipAnimParams {
            canvas,
            cx: btn_cx + skip_gap,
            cy: btn_cy,
            alpha,
            scale,
            use_blur,
            text_color,
            progress: next_t,
            mirrored: false,
        });

        let play_mode_cx = btn_cx + skip_gap * 2.0;
        let play_mode_hit = 36.0 * scale;
        let _pm_rect = (
            play_mode_cx - play_mode_hit / 2.0,
            btn_cy - play_mode_hit / 2.0,
            play_mode_hit,
            play_mode_hit,
        );
        draw_play_mode_icon(
            canvas,
            play_mode_cx,
            btn_cy,
            alpha,
            scale,
            text_color,
            &media.play_mode,
        );
    }

    let viz_x_offset = 17.0 + (45.0 - 17.0) * expansion_progress;
    draw_visualizer(DrawVisualizerParams {
        canvas,
        x: ox + w - viz_x_offset * scale,
        y: title_y - 4.0 * scale,
        alpha,
        is_playing: music_active && media.is_playing,
        fill: spectrum_fill,
        spectrum: &media.spectrum,
        w_scale: scale,
        h_scale: viz_h_scale,
        smooth_factors: (0.6, 0.08),
        dt,
        slot: VizSlot::Expanded,
    });

    is_rotating
}

fn get_palette_from_image(img: &Image, cache_key: &str) -> Vec<Color> {
    COLOR_CACHE.with(|cache| {
        let mut cache_mut = cache.borrow_mut();
        let (palettes, order) = &mut *cache_mut;
        if let Some(palette) = palettes.get(cache_key) {
            return palette.clone();
        }
        let mut palette = Vec::new();
        let info = skia_safe::ImageInfo::new(
            skia_safe::ISize::new(img.width(), img.height()),
            skia_safe::ColorType::BGRA8888,
            skia_safe::AlphaType::Premul,
            None,
        );
        let mut pixels = vec![0u8; (img.width() * img.height() * 4) as usize];
        if img.read_pixels(
            &info,
            &mut pixels,
            (img.width() * 4) as usize,
            (0, 0),
            skia_safe::image::CachingHint::Allow,
        ) {
            let step_x = img.width() / 8;
            let step_y = img.height() / 8;
            let mut r_total = 0u32;
            let mut g_total = 0u32;
            let mut b_total = 0u32;
            let mut count = 0u32;
            for y in 1..8 {
                for x in 1..8 {
                    let idx = ((y * step_y * img.width() + x * step_x) * 4) as usize;
                    if idx + 2 < pixels.len() {
                        b_total += pixels[idx] as u32;
                        g_total += pixels[idx + 1] as u32;
                        r_total += pixels[idx + 2] as u32;
                        count += 1;
                    }
                }
            }
            if count > 0 {
                let r_avg = r_total as f32 / count as f32;
                let g_avg = g_total as f32 / count as f32;
                let b_avg = b_total as f32 / count as f32;

                let brighten = |r: f32, g: f32, b: f32, factor: f32| -> Color {
                    let mut r = r * factor;
                    let mut g = g * factor;
                    let mut b = b * factor;

                    let brightness = r * 0.299 + g * 0.587 + b * 0.114;
                    if brightness < 80.0 {
                        let boost = 80.0 - brightness;
                        r += boost;
                        g += boost;
                        b += boost;
                    }

                    Color::from_rgb(r.min(255.0) as u8, g.min(255.0) as u8, b.min(255.0) as u8)
                };

                let primary = brighten(r_avg, g_avg, b_avg, 1.3);
                let secondary = brighten(r_avg, g_avg, b_avg, 1.5);

                palette.push(primary);
                palette.push(secondary);
                palette.push(primary);
            }
        }
        if palette.is_empty() {
            palette.push(Color::from_rgb(200, 200, 200));
        }
        while palettes.len() >= 50 {
            let Some(oldest_key) = order.pop_front() else {
                break;
            };
            palettes.remove(&oldest_key);
        }
        order.push_back(cache_key.to_string());
        palettes.insert(cache_key.to_string(), palette.clone());
        palette
    })
}

fn draw_placeholder(
    canvas: &Canvas,
    x: f32,
    y: f32,
    size: f32,
    alpha: u8,
    scale: f32,
    text_color: Color,
) {
    let mut paint = Paint::default();
    paint.set_anti_alias(true);
    paint.set_color(Color::from_argb(
        (alpha as f32 * 0.15) as u8,
        text_color.r(),
        text_color.g(),
        text_color.b(),
    ));
    canvas.draw_round_rect(
        Rect::from_xywh(x, y, size, size),
        14.0 * scale,
        14.0 * scale,
        &paint,
    );

    let cx = x + size / 2.0;
    let cy = y + size / 2.0;
    crate::icons::music::draw_music_icon(canvas, cx, cy, alpha, scale * 1.8, text_color);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn climax_tick_centers_map_marker_onto_the_bar() {
        let marker = ClimaxMarker {
            start_ms: Some(30_000),
            end_ms: Some(120_000),
        };

        assert_eq!(
            climax_tick_centers(marker, 240_000, 100.0, 200.0),
            (Some(125.0), Some(200.0))
        );
    }

    #[test]
    fn climax_tick_centers_clamp_positions_beyond_the_track() {
        let marker = ClimaxMarker {
            start_ms: Some(0),
            end_ms: Some(999_999),
        };

        assert_eq!(
            climax_tick_centers(marker, 240_000, 100.0, 200.0),
            (Some(100.0), Some(300.0))
        );
    }

    #[test]
    fn climax_tick_centers_skip_missing_points_and_unknown_duration() {
        let end_only = ClimaxMarker {
            start_ms: None,
            end_ms: Some(60_000),
        };
        assert_eq!(
            climax_tick_centers(end_only, 240_000, 100.0, 200.0),
            (None, Some(150.0))
        );

        let start_only = ClimaxMarker {
            start_ms: Some(60_000),
            end_ms: None,
        };
        assert_eq!(
            climax_tick_centers(start_only, 0, 100.0, 200.0),
            (None, None)
        );
    }
}
