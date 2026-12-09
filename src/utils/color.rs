use std::cell::{Cell, RefCell};

use skia_safe::{
    AlphaType, Color, ColorType, FilterMode, ISize, Image, ImageInfo, MipmapMode, Paint, Point,
    Rect, SamplingOptions, TileMode, gradient_shader, image, surfaces,
};

const BOUNDARY_GRADIENT_STEPS: usize = 257;
const LAB_EPSILON: f64 = 216.0 / 24389.0;
const LAB_KAPPA: f64 = 24389.0 / 27.0;
const D50_X: f64 = 0.3457 / 0.3585;
const D50_Z: f64 = (1.0 - 0.3457 - 0.3585) / 0.3585;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum LyricColorSpace {
    #[default]
    Lch,
    Hsv,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum LyricHueRoute {
    #[default]
    Short,
    Long,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LyricGradientOptions {
    space: LyricColorSpace,
    route: LyricHueRoute,
}

impl LyricGradientOptions {
    pub fn from_settings(space: &str, route: &str) -> Self {
        Self {
            space: if space == "hsv" {
                LyricColorSpace::Hsv
            } else {
                LyricColorSpace::Lch
            },
            route: if route == "long" {
                LyricHueRoute::Long
            } else {
                LyricHueRoute::Short
            },
        }
    }
}

struct BoundaryGradientCache {
    played: Color,
    unplayed: Color,
    options: LyricGradientOptions,
    colors: [Color; BOUNDARY_GRADIENT_STEPS],
}

// 封面取色（参考 EchoMusic 的主题强调色取色：extractDominantColor + normalizeAccent）。
/// 采样边长：先缩到该尺寸再逐像素投票，代价与封面原尺寸无关。
const COVER_SAMPLE_SIZE: i32 = 64;
/// 色相分桶数量，每桶 20°。
const COVER_HUE_BUCKETS: usize = 18;
/// 明度低于该值的像素视为近黑，不参与投票。
const COVER_DARK_LIMIT: f32 = 0.15;
/// 明度高于该值的像素视为近白，不参与投票。
const COVER_LIGHT_LIMIT: f32 = 0.92;
/// 饱和度低于该值的像素视为灰，不参与投票。
const COVER_MIN_PIXEL_SATURATION: f32 = 0.18;
/// 封面平均饱和度低于该值时视为无彩色封面，不再取色。
const COVER_MIN_MEAN_SATURATION: f32 = 0.15;
/// 中亮度偏好：明度偏离 0.5 时评分的衰减系数。
const COVER_LIGHTNESS_PENALTY: f32 = 1.2;
/// 评分下限，避免极暗或极亮的像素完全不计票。
const COVER_MIN_SCORE: f32 = 0.15;
/// 已播放色规范化后的饱和度区间，保证在深色岛上鲜艳可辨又不过艳。
const PLAYED_SATURATION_RANGE: (f32, f32) = (0.45, 0.85);
/// 已播放色规范化后的明度区间，兼顾深色岛上的可读性与色彩厚度。
const PLAYED_LIGHTNESS_RANGE: (f32, f32) = (0.55, 0.72);
/// 主色饱和度低于该值视为灰，回落兜底色。
const PLAYED_MIN_SATURATION: f32 = 0.08;
/// 封面确实只有黑白灰、或取色失败时的兜底浅蓝。
pub const PLAYED_FALLBACK_COLOR: Color = Color::from_rgb(120, 190, 255);

/// 液态玻璃未播放歌词的浅色档：背景偏暗时使用。
const LIQUID_UNPLAYED_LIGHT: Color = Color::WHITE;
/// 液态玻璃未播放歌词的深色档：背景偏亮时使用；纯黑落在玻璃上过于生硬。
const LIQUID_UNPLAYED_DARK: Color = Color::from_rgb(20, 20, 20);
/// 背景显示亮度低于该值即切到浅色档。
const LIQUID_UNPLAYED_LIGHT_BELOW: f32 = 0.45;
/// 背景显示亮度高于该值即切到深色档；两阈值之间是滞回区。
const LIQUID_UNPLAYED_DARK_ABOVE: f32 = 0.55;
/// 换档时灰度的过渡速度，按 dt/60 归一化；4.0 约等于 0.25 秒走完全程。
const LIQUID_UNPLAYED_FADE_SPEED: f32 = 4.0;

thread_local! {
    /// 未播放歌词的当前档位（true = 亮背景档，深色文字）与显示中的灰度值。
    static LIQUID_UNPLAYED: Cell<(bool, f32)> = const { Cell::new((false, 255.0)) };
    /// 已播放色的自动取值缓存：同一张封面只统计一次。
    static PLAYED_COLOR_CACHE: RefCell<Option<(String, Color)>> = const { RefCell::new(None) };
    static BOUNDARY_GRADIENT_CACHE: RefCell<Option<BoundaryGradientCache>> = const { RefCell::new(None) };
}

pub fn color_with_alpha(color: Color, alpha: u8) -> Color {
    Color::from_argb(alpha, color.r(), color.g(), color.b())
}

/// 逐字歌词已播放色的自动取值：从封面图像里按色相投票选出主色。
///
/// 算法参考 EchoMusic 的主题强调色取色（`extractDominantColor` + `normalizeAccent`）：
/// 封面先缩到 64×64，逐像素剔除近黑、近白与灰像素，再按「饱和度 × 中亮度偏好」给
/// 18 个色相桶加权投票；票数最高的色相桶取加权平均色，最后把 HSL 的饱和度与明度
/// 钳到深色背景上可读的区间。封面整体偏灰、或取色失败时返回浅蓝兜底色。
///
/// `cache_key` 用于缓存同一张封面的结果：绘制每帧都会取一次色。
pub fn pick_played_color(img: &Image, cache_key: &str) -> Color {
    PLAYED_COLOR_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some((key, color)) = cache.as_ref()
            && key == cache_key
        {
            return *color;
        }
        let color = cover_dominant_color(img)
            .map(normalize_played_color)
            .unwrap_or(PLAYED_FALLBACK_COLOR);
        *cache = Some((cache_key.to_string(), color));
        color
    })
}

/// 缩到固定尺寸后逐像素投票，返回封面主色；封面偏灰或读取失败时返回 None。
fn cover_dominant_color(img: &Image) -> Option<Color> {
    let size = ISize::new(COVER_SAMPLE_SIZE, COVER_SAMPLE_SIZE);
    let mut surface = surfaces::raster_n32_premul(size)?;
    let mut paint = Paint::default();
    paint.set_anti_alias(true);
    // 缩放到固定尺寸：代价与封面原尺寸无关，且与 EchoMusic 的 64×64 采样口径一致
    surface.canvas().draw_image_rect_with_sampling_options(
        img,
        None,
        Rect::from_xywh(0.0, 0.0, COVER_SAMPLE_SIZE as f32, COVER_SAMPLE_SIZE as f32),
        SamplingOptions::new(FilterMode::Linear, MipmapMode::Linear),
        &paint,
    );
    let scaled = surface.image_snapshot();
    let info = ImageInfo::new(size, ColorType::BGRA8888, AlphaType::Premul, None);
    let mut pixels = vec![0_u8; (COVER_SAMPLE_SIZE * COVER_SAMPLE_SIZE * 4) as usize];
    if !scaled.read_pixels(
        &info,
        &mut pixels,
        (COVER_SAMPLE_SIZE * 4) as usize,
        (0, 0),
        image::CachingHint::Allow,
    ) {
        return None;
    }
    dominant_color_from_bgra(&pixels)
}

/// 按色相分桶投票选出主色；输入是 BGRA 像素缓冲，整体偏灰时返回 None。
fn dominant_color_from_bgra(pixels: &[u8]) -> Option<Color> {
    // 每桶累加 (权重, r, g, b)
    let mut buckets = [(0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32); COVER_HUE_BUCKETS];
    let mut sampled = 0_u32;
    let mut saturation_sum = 0.0_f32;
    for pixel in pixels.as_chunks::<4>().0 {
        if pixel[3] < 200 {
            continue;
        }
        let (r, g, b) = (
            f32::from(pixel[2]),
            f32::from(pixel[1]),
            f32::from(pixel[0]),
        );
        let (hue, saturation, lightness) = rgb_to_hsl(r, g, b);
        // 近黑、近白与灰像素不参与投票
        if !(COVER_DARK_LIMIT..=COVER_LIGHT_LIMIT).contains(&lightness)
            || saturation < COVER_MIN_PIXEL_SATURATION
        {
            continue;
        }
        sampled += 1;
        saturation_sum += saturation;
        // 越饱和、明度越接近中值的像素票数越高
        let lightness_score = 1.0 - (lightness - 0.5).abs() * COVER_LIGHTNESS_PENALTY;
        let score = saturation * lightness_score.max(COVER_MIN_SCORE);
        let index =
            ((hue / (360.0 / COVER_HUE_BUCKETS as f32)) as usize).min(COVER_HUE_BUCKETS - 1);
        let bucket = &mut buckets[index];
        bucket.0 += score;
        bucket.1 += r * score;
        bucket.2 += g * score;
        bucket.3 += b * score;
    }
    // 没采到像素，或封面整体太灰，放弃取色
    if sampled == 0 || saturation_sum / (sampled as f32) < COVER_MIN_MEAN_SATURATION {
        return None;
    }
    let best = buckets.iter().max_by(|a, b| a.0.total_cmp(&b.0))?;
    if best.0 <= 0.0 {
        return None;
    }
    Some(Color::from_rgb(
        (best.1 / best.0).round().clamp(0.0, 255.0) as u8,
        (best.2 / best.0).round().clamp(0.0, 255.0) as u8,
        (best.3 / best.0).round().clamp(0.0, 255.0) as u8,
    ))
}

/// 把主色钳到深色背景上可读的饱和度与明度区间，色相保持不变。
fn normalize_played_color(color: Color) -> Color {
    let (hue, saturation, lightness) = rgb_to_hsl(
        f32::from(color.r()),
        f32::from(color.g()),
        f32::from(color.b()),
    );
    if saturation < PLAYED_MIN_SATURATION {
        return PLAYED_FALLBACK_COLOR;
    }
    let (min_saturation, max_saturation) = PLAYED_SATURATION_RANGE;
    let (min_lightness, max_lightness) = PLAYED_LIGHTNESS_RANGE;
    hsl_to_color(
        hue,
        saturation.clamp(min_saturation, max_saturation),
        lightness.clamp(min_lightness, max_lightness),
    )
}

/// RGB（0~255）转 HSL：色相 0~360，饱和度与明度 0~1。
///
/// 取色算法用的是 HSL 明度 `(max+min)/2`，与 Skia 的 HSV 明度不是一回事，
/// 因此这里单独换算。
fn rgb_to_hsl(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let (r, g, b) = (r / 255.0, g / 255.0, b / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let lightness = (max + min) / 2.0;
    if delta <= f32::EPSILON {
        return (0.0, 0.0, lightness);
    }
    let saturation = (delta / (1.0 - (2.0 * lightness - 1.0).abs())).clamp(0.0, 1.0);
    let hue = if max == r {
        ((g - b) / delta).rem_euclid(6.0)
    } else if max == g {
        (b - r) / delta + 2.0
    } else {
        (r - g) / delta + 4.0
    } * 60.0;
    (hue, saturation, lightness)
}

/// HSL 转不透明的 Skia 颜色。
fn hsl_to_color(hue: f32, saturation: f32, lightness: f32) -> Color {
    let saturation = saturation.clamp(0.0, 1.0);
    let lightness = lightness.clamp(0.0, 1.0);
    let chroma = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let sector = hue.rem_euclid(360.0) / 60.0;
    let second = chroma * (1.0 - (sector % 2.0 - 1.0).abs());
    let (r, g, b) = match sector as u32 {
        0 => (chroma, second, 0.0),
        1 => (second, chroma, 0.0),
        2 => (0.0, chroma, second),
        3 => (0.0, second, chroma),
        4 => (second, 0.0, chroma),
        _ => (chroma, 0.0, second),
    };
    let offset = lightness - chroma / 2.0;
    let channel = |value: f32| ((value + offset) * 255.0).round().clamp(0.0, 255.0) as u8;
    Color::from_rgb(channel(r), channel(g), channel(b))
}

/// 液态玻璃模式下未播放歌词的自动颜色：按背景显示亮度在黑白两档间取值。
///
/// 背景越亮文字越深，两档各自是无彩色，保证任何背景下都清晰。两阈值之间是
/// 滞回区：亮度在其中波动时保持上一档，避免文字在临界亮度上反复跳色；换档
/// 本身也按 `dt` 平滑过渡而非硬切。
///
/// `display_luma` 是玻璃着色**之后**的显示亮度而非桌面内容亮度，换算见
/// [`crate::utils::liquid_glass::display_luminance`]。
pub fn liquid_unplayed_color(display_luma: f32, dt: f32) -> Color {
    LIQUID_UNPLAYED.with(|cell| {
        let (mut on_light, mut gray) = cell.get();
        // 只有越过对侧阈值才换档，两阈值之间维持上一档
        if display_luma >= LIQUID_UNPLAYED_DARK_ABOVE {
            on_light = true;
        } else if display_luma <= LIQUID_UNPLAYED_LIGHT_BELOW {
            on_light = false;
        }
        let target = f32::from(if on_light {
            LIQUID_UNPLAYED_DARK.b()
        } else {
            LIQUID_UNPLAYED_LIGHT.b()
        });
        let step = LIQUID_UNPLAYED_FADE_SPEED * dt / 60.0 * 255.0;
        gray = if (target - gray).abs() <= step {
            target
        } else {
            gray + step.copysign(target - gray)
        };
        cell.set((on_light, gray));
        let value = gray.round().clamp(0.0, 255.0) as u8;
        Color::from_rgb(value, value, value)
    })
}

pub fn parse_hex_color(hex: &str) -> Option<Color> {
    let hex = hex.trim();
    if hex.is_empty() || hex.eq_ignore_ascii_case("auto") {
        return None;
    }
    let hex = hex.strip_prefix('#').unwrap_or(hex);
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(Color::from_rgb(r, g, b))
}

pub fn lyric_boundary_gradient_shader(
    boundary_x: f32,
    y: f32,
    transition_half_width: f32,
    played_color: Color,
    unplayed_color: Color,
    alpha: u8,
    options: LyricGradientOptions,
) -> Option<skia_safe::Shader> {
    if !boundary_x.is_finite() || !y.is_finite() {
        return None;
    }

    let half_width = transition_half_width.max(0.5);
    let colors = boundary_gradient_colors(played_color, unplayed_color, alpha, options);
    gradient_shader::linear(
        (
            Point::new(boundary_x - half_width, y),
            Point::new(boundary_x + half_width, y),
        ),
        colors.as_slice(),
        None,
        TileMode::Clamp,
        None,
        None,
    )
}

/// 均匀明度始终开启；缓存区分颜色空间和路线，透明度不参与颜色计算。
pub(crate) fn boundary_gradient_colors(
    played: Color,
    unplayed: Color,
    alpha: u8,
    options: LyricGradientOptions,
) -> [Color; BOUNDARY_GRADIENT_STEPS] {
    let played = color_with_alpha(played, 255);
    let unplayed = color_with_alpha(unplayed, 255);
    BOUNDARY_GRADIENT_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let entry =
            cache.get_or_insert_with(|| BoundaryGradientCache::new(played, unplayed, options));
        if entry.played != played || entry.unplayed != unplayed || entry.options != options {
            *entry = BoundaryGradientCache::new(played, unplayed, options);
        }
        entry.colors.map(|color| color_with_alpha(color, alpha))
    })
}

impl BoundaryGradientCache {
    fn new(played: Color, unplayed: Color, options: LyricGradientOptions) -> Self {
        let sampler = LyricGradientSampler::new(played, unplayed, options);
        Self {
            played,
            unplayed,
            options,
            colors: std::array::from_fn(|index| {
                sampler.sample(index as f64 / (BOUNDARY_GRADIENT_STEPS - 1) as f64)
            }),
        }
    }
}

struct LyricGradientSampler {
    from: Color,
    to: Color,
    chroma: (f64, f64),
    hue: (f64, f64),
    lightness: (f64, f64),
    space: LyricColorSpace,
}

impl LyricGradientSampler {
    fn new(from: Color, to: Color, options: LyricGradientOptions) -> Self {
        let coordinates = match options.space {
            LyricColorSpace::Lch => color_to_lch,
            LyricColorSpace::Hsv => color_to_hsv,
        };
        let (from_chroma, from_hue) = coordinates(from);
        let (to_chroma, to_hue) = coordinates(to);
        Self {
            from,
            to,
            space: options.space,
            chroma: (from_chroma, to_chroma),
            hue: hue_path(from_hue, to_hue, options.route),
            lightness: (
                lightness_from_y(linear_luminance(color_to_linear(from))),
                lightness_from_y(linear_luminance(color_to_linear(to))),
            ),
        }
    }

    fn sample(&self, t: f64) -> Color {
        if t <= 0.0 || self.from == self.to {
            return self.from;
        }
        if t >= 1.0 {
            return self.to;
        }
        let chroma = self.chroma.0 + (self.chroma.1 - self.chroma.0) * t;
        let hue = (self.hue.0 + self.hue.1 * t).rem_euclid(360.0);
        let lightness = self.lightness.0 + (self.lightness.1 - self.lightness.0) * t;
        let target_y = y_from_lightness(lightness).clamp(0.0, 1.0);
        let solve = |chroma| match self.space {
            LyricColorSpace::Lch => solve_lch_lightness(chroma, hue, target_y),
            LyricColorSpace::Hsv => solve_hsv_lightness(chroma, hue, target_y),
        };
        let mut linear = None;
        if chroma > 1e-10 && target_y > 0.0 && target_y < 1.0 {
            linear = solve(chroma);
            if linear.is_none() {
                let (mut low, mut high) = (0.0, chroma);
                for _ in 0..14 {
                    let mid = (low + high) / 2.0;
                    if let Some(candidate) = solve(mid) {
                        low = mid;
                        linear = Some(candidate);
                    } else {
                        high = mid;
                    }
                }
            }
        }
        let displayed = map_srgb_gamut(linear.unwrap_or([target_y; 3]));
        let y = linear_luminance(displayed);
        let channels = displayed.map(|channel| {
            let corrected = if target_y <= y {
                if y > 0.0 { channel * target_y / y } else { 0.0 }
            } else if y < 1.0 {
                1.0 - (1.0 - channel) * (1.0 - target_y) / (1.0 - y)
            } else {
                1.0
            };
            (encode_srgb(corrected.clamp(0.0, 1.0)) * 255.0 + 1e-9).round() as u8
        });
        Color::from_rgb(channels[0], channels[1], channels[2])
    }
}

fn hue_path(from: Option<f64>, to: Option<f64>, route: LyricHueRoute) -> (f64, f64) {
    let start = from.or(to).unwrap_or(0.0);
    let end = to.unwrap_or(start);
    if from.is_none() || to.is_none() {
        return (start, 0.0);
    }
    let mut delta = (end - start).rem_euclid(360.0);
    if delta > 180.0 || (delta == 180.0 && end < start) {
        delta -= 360.0;
    }
    if route == LyricHueRoute::Long {
        delta = if delta > 0.0 {
            delta - 360.0
        } else {
            delta + 360.0
        };
    }
    (start, delta)
}

fn decode_srgb(value: f64) -> f64 {
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

fn encode_srgb(value: f64) -> f64 {
    let magnitude = value.abs();
    if magnitude <= 0.0031308 {
        value * 12.92
    } else {
        (1.055 * magnitude.powf(1.0 / 2.4) - 0.055).copysign(value)
    }
}

fn color_to_linear(color: Color) -> [f64; 3] {
    [color.r(), color.g(), color.b()].map(|value| decode_srgb(f64::from(value) / 255.0))
}

fn linear_luminance([r, g, b]: [f64; 3]) -> f64 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn lightness_from_y(y: f64) -> f64 {
    if y > LAB_EPSILON {
        116.0 * y.cbrt() - 16.0
    } else {
        LAB_KAPPA * y
    }
}

fn y_from_lightness(lightness: f64) -> f64 {
    if lightness > 8.0 {
        ((lightness + 16.0) / 116.0).powi(3)
    } else {
        lightness / LAB_KAPPA
    }
}

fn color_to_lch(color: Color) -> (f64, Option<f64>) {
    if color.r() == color.g() && color.g() == color.b() {
        return (0.0, None);
    }
    let [r, g, b] = color_to_linear(color);
    let x = (0.436065742824811 * r + 0.3851514688337912 * g + 0.14307845442264197 * b) / D50_X;
    let y = 0.22249319175623702 * r + 0.7168870538238823 * g + 0.06061979053616537 * b;
    let z = (0.013923904500943465 * r + 0.09708128566574634 * g + 0.7140993584005155 * b) / D50_Z;
    let f = |value: f64| (lightness_from_y(value) + 16.0) / 116.0;
    let a = 500.0 * (f(x) - f(y));
    let b = 200.0 * (f(y) - f(z));
    (a.hypot(b), Some(b.atan2(a).to_degrees().rem_euclid(360.0)))
}

fn color_to_hsv(color: Color) -> (f64, Option<f64>) {
    let [r, g, b] = [color.r(), color.g(), color.b()].map(|value| f64::from(value) / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    if delta == 0.0 {
        return (0.0, None);
    }
    let sector = if max == r {
        (g - b) / delta
    } else if max == g {
        (b - r) / delta + 2.0
    } else {
        (r - g) / delta + 4.0
    };
    (delta / max, Some((sector * 60.0).rem_euclid(360.0)))
}

fn hsv_to_linear(saturation: f64, hue: f64, value: f64) -> [f64; 3] {
    let chroma = value * saturation;
    let sector = hue.rem_euclid(360.0) / 60.0;
    let second = chroma * (1.0 - (sector % 2.0 - 1.0).abs());
    let channels = match sector as u32 {
        0 => [chroma, second, 0.0],
        1 => [second, chroma, 0.0],
        2 => [0.0, chroma, second],
        3 => [0.0, second, chroma],
        4 => [second, 0.0, chroma],
        _ => [chroma, 0.0, second],
    };
    channels.map(|channel| decode_srgb(channel + value - chroma))
}

fn lab_to_linear(lightness: f64, a: f64, b: f64) -> [f64; 3] {
    let fy = (lightness + 16.0) / 116.0;
    let inverse = |value: f64| {
        let cube = value.powi(3);
        if cube > LAB_EPSILON {
            cube
        } else {
            (116.0 * value - 16.0) / LAB_KAPPA
        }
    };
    let x = inverse(fy + a / 500.0) * D50_X;
    let y = inverse(fy);
    let z = inverse(fy - b / 200.0) * D50_Z;
    [
        3.1341359569958707 * x - 1.6173863321612538 * y - 0.4906619460083532 * z,
        -0.978795502912089 * x + 1.916254567259524 * y + 0.03344273116131949 * z,
        0.07195537988411677 * x - 0.2289768264158322 * y + 1.405386058324125 * z,
    ]
}

fn solve_lch_lightness(chroma: f64, hue: f64, target_y: f64) -> Option<[f64; 3]> {
    let (sin, cos) = hue.to_radians().sin_cos();
    let (a, b) = (chroma * cos, chroma * sin);
    solve_lightness(target_y, 100.0, |lightness| lab_to_linear(lightness, a, b))
}

fn solve_hsv_lightness(saturation: f64, hue: f64, target_y: f64) -> Option<[f64; 3]> {
    solve_lightness(target_y, 1.0, |value| hsv_to_linear(saturation, hue, value))
}

fn solve_lightness(
    target_y: f64,
    max_lightness: f64,
    to_linear: impl Fn(f64) -> [f64; 3],
) -> Option<[f64; 3]> {
    let (mut low, mut high) = (0.0, max_lightness);
    if target_y < linear_luminance(to_linear(low)) - 1e-8
        || target_y > linear_luminance(to_linear(high)) + 1e-8
    {
        return None;
    }
    for _ in 0..18 {
        let mid = (low + high) / 2.0;
        if linear_luminance(to_linear(mid)) < target_y {
            low = mid;
        } else {
            high = mid;
        }
    }
    Some(to_linear((low + high) / 2.0))
}

fn linear_to_oklab([r, g, b]: [f64; 3]) -> [f64; 3] {
    let l = (0.412221469470763 * r + 0.5363325372617348 * g + 0.0514459932675022 * b).cbrt();
    let m = (0.2119034958178252 * r + 0.6806995506452344 * g + 0.1073969535369406 * b).cbrt();
    let s = (0.0883024591900564 * r + 0.2817188391361215 * g + 0.6299787016738222 * b).cbrt();
    [
        0.210454268309314 * l + 0.7936177747023054 * m - 0.0040720430116193 * s,
        1.9779985324311684 * l - 2.42859224204858 * m + 0.450593709617411 * s,
        0.0259040424655478 * l + 0.7827717124575296 * m - 0.8086757549230774 * s,
    ]
}

fn oklab_to_linear([l, a, b]: [f64; 3]) -> [f64; 3] {
    let l_root = (l + 0.3963377773761749 * a + 0.2158037573099136 * b).powi(3);
    let m_root = (l - 0.1055613458156586 * a - 0.0638541728258133 * b).powi(3);
    let s_root = (l - 0.0894841775298119 * a - 1.2914855480194092 * b).powi(3);
    [
        4.076741636075957 * l_root - 3.3077115392580616 * m_root + 0.2309699031821044 * s_root,
        -1.2684379732850317 * l_root + 2.6097573492876887 * m_root - 0.3413193760026573 * s_root,
        -0.0041960761386756 * l_root - 0.7034186179359362 * m_root + 1.7076146940746117 * s_root,
    ]
}

/// 色域外颜色按 OKLCH local-MINDE 降低色度，不能直接截断 LCH 转出的 RGB。
fn map_srgb_gamut(linear: [f64; 3]) -> [f64; 3] {
    let clip = |rgb: [f64; 3]| rgb.map(|value| value.clamp(0.0, 1.0));
    if linear
        .iter()
        .all(|&value| (-1e-7..=1.0 + 1e-7).contains(&encode_srgb(value)))
    {
        return clip(linear);
    }
    let [l, a, b] = linear_to_oklab(linear);
    if l >= 1.0 {
        return [1.0; 3];
    }
    if l <= 0.0 {
        return [0.0; 3];
    }
    let chroma = a.hypot(b);
    if chroma <= f64::EPSILON {
        return clip(oklab_to_linear([l, 0.0, 0.0]));
    }
    let (mut low, mut high) = (0.0, chroma);
    let mut clipped = clip(linear);
    while high - low > 0.0001 {
        let mid = (low + high) / 2.0;
        let candidate = [l, a * mid / chroma, b * mid / chroma];
        let rgb = oklab_to_linear(candidate);
        clipped = clip(rgb);
        let clipped_lab = linear_to_oklab(clipped);
        let distance = candidate
            .iter()
            .zip(clipped_lab)
            .map(|(a, b)| (a - b).powi(2))
            .sum::<f64>();
        if rgb.iter().all(|value| (0.0..=1.0).contains(value)) || distance <= 0.02_f64.powi(2) {
            low = mid;
        } else {
            high = mid;
        }
    }
    clipped
}

#[cfg(test)]
mod tests {
    use super::{
        BOUNDARY_GRADIENT_CACHE, BOUNDARY_GRADIENT_STEPS, LIQUID_UNPLAYED, LIQUID_UNPLAYED_DARK,
        LIQUID_UNPLAYED_LIGHT, LyricColorSpace, LyricGradientOptions, LyricGradientSampler,
        LyricHueRoute, PLAYED_FALLBACK_COLOR, PLAYED_LIGHTNESS_RANGE, PLAYED_SATURATION_RANGE,
        boundary_gradient_colors, color_to_hsv, color_to_lch, color_to_linear,
        cover_dominant_color, dominant_color_from_bgra, hsl_to_color, hue_path, lightness_from_y,
        linear_luminance, liquid_unplayed_color, lyric_boundary_gradient_shader,
        normalize_played_color, parse_hex_color, pick_played_color, rgb_to_hsl,
    };
    use skia_safe::{AlphaType, Color, ColorType, ISize, ImageInfo, Paint, Rect, image, surfaces};

    fn gradient_options() -> [LyricGradientOptions; 4] {
        [
            LyricGradientOptions::from_settings("lch", "short"),
            LyricGradientOptions::from_settings("lch", "long"),
            LyricGradientOptions::from_settings("hsv", "short"),
            LyricGradientOptions::from_settings("hsv", "long"),
        ]
    }

    /// 复位未播放歌词的档位与灰度状态，避免用例之间互相影响。
    fn reset_liquid_unplayed() {
        LIQUID_UNPLAYED.with(|cell| cell.set((false, 255.0)));
    }

    /// 以固定背景亮度推进 1 秒（60 帧），返回最终颜色；过渡此时必然已走完。
    fn liquid_unplayed_after_one_second(display_luma: f32) -> Color {
        (0..60).fold(Color::WHITE, |_, _| {
            liquid_unplayed_color(display_luma, 1.0)
        })
    }

    /// 暗背景取浅色档、亮背景取深色档，且两档都不掺色相。
    #[test]
    fn liquid_unplayed_color_follows_background_luminance() {
        reset_liquid_unplayed();
        let dark_background = liquid_unplayed_after_one_second(0.1);
        assert_eq!(dark_background, LIQUID_UNPLAYED_LIGHT);

        reset_liquid_unplayed();
        let light_background = liquid_unplayed_after_one_second(0.9);
        assert_eq!(light_background, LIQUID_UNPLAYED_DARK);

        for color in [dark_background, light_background] {
            let hsv = color.to_hsv();
            assert!(hsv.s < 0.05, "未播放歌词色必须落在黑白灰里: {hsv:?}");
        }
    }

    /// 亮度落在滞回区内时保持上一档，避免文字在临界亮度上反复跳色。
    #[test]
    fn liquid_unplayed_color_holds_band_inside_hysteresis() {
        reset_liquid_unplayed();
        assert_eq!(liquid_unplayed_after_one_second(0.9), LIQUID_UNPLAYED_DARK);
        assert_eq!(
            liquid_unplayed_after_one_second(0.5),
            LIQUID_UNPLAYED_DARK,
            "滞回区内不应换档"
        );

        reset_liquid_unplayed();
        assert_eq!(liquid_unplayed_after_one_second(0.1), LIQUID_UNPLAYED_LIGHT);
        assert_eq!(
            liquid_unplayed_after_one_second(0.5),
            LIQUID_UNPLAYED_LIGHT,
            "滞回区内不应换档"
        );
    }

    /// 换档是渐变而非硬切：单帧不会直接跳到目标灰度。
    #[test]
    fn liquid_unplayed_color_fades_instead_of_jumping() {
        reset_liquid_unplayed();
        let first_frame = liquid_unplayed_color(0.9, 1.0);
        assert!(
            first_frame.to_hsv().v > 0.6,
            "单帧就跳到深色档会显得生硬: {first_frame:?}"
        );
        assert_eq!(liquid_unplayed_after_one_second(0.9), LIQUID_UNPLAYED_DARK);
    }

    /// 采样缺失（`None` 由调用方回退）时不应把状态推进到目标档之外。
    #[test]
    fn liquid_unplayed_color_stays_within_band_bounds() {
        reset_liquid_unplayed();
        for luma in [0.0, 0.3, 0.45, 0.55, 0.7, 1.0] {
            for _ in 0..120 {
                let color = liquid_unplayed_color(luma, 1.0);
                let value = color.b();
                assert!(
                    value >= LIQUID_UNPLAYED_DARK.b() && value <= LIQUID_UNPLAYED_LIGHT.b(),
                    "灰度越出两档范围: {value}"
                );
            }
        }
    }

    fn assert_color_near(actual: Color, expected: Color, tolerance: u8) {
        assert!(
            actual.r().abs_diff(expected.r()) <= tolerance
                && actual.g().abs_diff(expected.g()) <= tolerance
                && actual.b().abs_diff(expected.b()) <= tolerance,
            "色值不匹配: {actual:?}，预期 {expected:?}"
        );
    }

    #[test]
    fn gradient_matches_mudong_short_uniform_samples() {
        // 来自参考站 color-core.js 的 LCH、short、uniformLightness=true 八点取样。
        let fixtures = [
            [
                "9383CA", "BB88C5", "D891BC", "EC9EB3", "F6AFAC", "FAC2AB", "F9D6B1", "F6E9BF",
            ],
            [
                "0000FF", "8200C3", "A4009B", "BA0083", "CC006E", "DE0059", "EF003D", "FF0000",
            ],
            [
                "FFFFFF", "EBDEFF", "D6BDFF", "BE9DFF", "A47CFF", "865BFF", "5F38FF", "0000FF",
            ],
            [
                "808080", "987970", "AD715F", "C0674F", "D15B3F", "E14C2E", "F0361B", "FF0000",
            ],
            [
                "00FF00", "26E18D", "36C4AF", "35AAB4", "3692A0", "557978", "3A6669", "0000FF",
            ],
            [
                "FFFF00", "E4FFA5", "D1FFB9", "BFFFC3", "AAFFCE", "90FFDC", "69FFED", "00FFFF",
            ],
            [
                "000000", "242424", "434343", "656565", "898989", "AFAFAF", "D6D6D6", "FFFFFF",
            ],
            [
                "FF8000", "FF7601", "FF6B02", "FF5F03", "FF5103", "FF4202", "FF2D02", "FF0000",
            ],
        ];
        for fixture in fixtures {
            let expected = fixture.map(|hex| parse_hex_color(hex).unwrap());
            let sampler = LyricGradientSampler::new(
                expected[0],
                expected[7],
                LyricGradientOptions::default(),
            );
            for (index, color) in expected.into_iter().enumerate() {
                assert_color_near(sampler.sample(index as f64 / 7.0), color, 1);
            }
        }
    }

    #[test]
    fn gradient_matches_mudong_space_and_route_samples() {
        let fixtures = [
            (
                "lch",
                "long",
                [
                    "9383CA", "729BDA", "5AB0D9", "5EC2CE", "7DD0BE", "A6DAB3", "D0E2B3", "F6E9BF",
                ],
            ),
            (
                "lch",
                "long",
                [
                    "0000FF", "3E5858", "465F5D", "1F6C68", "13783E", "3B7F06", "A56B00", "FF0000",
                ],
            ),
            (
                "hsv",
                "short",
                [
                    "9383CA", "B38ACF", "D091D4", "E29FCD", "F1AEC4", "FEBEBC", "F9D5BD", "F6E9BF",
                ],
            ),
            (
                "hsv",
                "long",
                [
                    "9383CA", "8799CA", "81AEBC", "86BFB0", "95CEA3", "AFDAA1", "D4E2AB", "F6E9BF",
                ],
            ),
            (
                "hsv",
                "short",
                [
                    "0000FF", "4900FF", "8200E3", "A600C2", "C100A5", "D9007C", "EE0044", "FF0000",
                ],
            ),
            (
                "hsv",
                "long",
                [
                    "0000FF", "005595", "006658", "007220", "237900", "677800", "B16500", "FF0000",
                ],
            ),
            (
                "hsv",
                "short",
                [
                    "FFFFFF", "E1E1FF", "C3C3FF", "A5A5FF", "8787FF", "6767FF", "4343FF", "0000FF",
                ],
            ),
            (
                "hsv",
                "long",
                [
                    "808080", "907B7B", "A27474", "B86969", "D05959", "E74242", "F82323", "FF0000",
                ],
            ),
            (
                "hsv",
                "short",
                [
                    "FF8000", "FF760E", "FF6A17", "FF5E1E", "FF5121", "FF4121", "FF2C1C", "FF0000",
                ],
            ),
        ];
        for (space, route, fixture) in fixtures {
            let expected = fixture.map(|hex| parse_hex_color(hex).unwrap());
            let options = LyricGradientOptions::from_settings(space, route);
            let sampler = LyricGradientSampler::new(expected[0], expected[7], options);
            for (index, color) in expected.into_iter().enumerate() {
                assert_color_near(sampler.sample(index as f64 / 7.0), color, 1);
            }
        }
    }

    #[test]
    fn gradient_options_parse_and_default_to_lch_short() {
        assert_eq!(
            LyricGradientOptions::from_settings("", "invalid"),
            LyricGradientOptions::default()
        );
        assert_eq!(
            LyricGradientOptions::default(),
            LyricGradientOptions {
                space: LyricColorSpace::Lch,
                route: LyricHueRoute::Short
            }
        );
        assert_eq!(
            LyricGradientOptions::from_settings("hsv", "long"),
            LyricGradientOptions {
                space: LyricColorSpace::Hsv,
                route: LyricHueRoute::Long
            }
        );
    }

    #[test]
    fn gradient_uses_selected_hue_path_and_borrows_achromatic_hue() {
        for (route, delta) in [(LyricHueRoute::Short, 20.0), (LyricHueRoute::Long, -340.0)] {
            assert_eq!(hue_path(Some(350.0), Some(10.0), route), (350.0, delta));
            assert_eq!(hue_path(Some(10.0), Some(350.0), route), (10.0, -delta));
            let opposite = if route == LyricHueRoute::Short {
                180.0
            } else {
                -180.0
            };
            assert_eq!(hue_path(Some(0.0), Some(180.0), route), (0.0, opposite));
            assert_eq!(hue_path(Some(180.0), Some(0.0), route), (180.0, -opposite));
            assert_eq!(hue_path(None, Some(270.0), route), (270.0, 0.0));
            assert_eq!(hue_path(Some(270.0), None, route), (270.0, 0.0));
            assert_eq!(hue_path(None, None, route), (0.0, 0.0));
        }
        assert_eq!(
            hue_path(Some(90.0), Some(90.0), LyricHueRoute::Long),
            (90.0, 360.0)
        );
        for value in 0..=255 {
            let gray = Color::from_rgb(value, value, value);
            assert_eq!(color_to_lch(gray), (0.0, None));
            assert_eq!(color_to_hsv(gray), (0.0, None));
        }
    }

    #[test]
    fn gradient_has_uniform_display_lightness_after_gamut_mapping() {
        for (from, to) in [
            ("9383CA", "F6E9BF"),
            ("0000FF", "FF0000"),
            ("00FF00", "0000FF"),
            ("FFFF00", "00FFFF"),
            ("FFFFFF", "0000FF"),
            ("000000", "FFFFFF"),
            ("141414", "78BEFF"),
            ("FF8000", "FF0000"),
            ("000001", "FFFFFE"),
        ] {
            let from = parse_hex_color(from).unwrap();
            let to = parse_hex_color(to).unwrap();
            for options in gradient_options() {
                let sampler = LyricGradientSampler::new(from, to, options);
                let lightness = |color| lightness_from_y(linear_luminance(color_to_linear(color)));
                for index in 0..BOUNDARY_GRADIENT_STEPS {
                    let t = index as f64 / (BOUNDARY_GRADIENT_STEPS - 1) as f64;
                    let target = lightness(from) + (lightness(to) - lightness(from)) * t;
                    let actual = lightness(sampler.sample(t));
                    assert!(
                        (actual - target).abs() < 0.25,
                        "显示明度不均匀: {options:?}, {from:?} -> {to:?}, t={t}, {actual} != {target}"
                    );
                }
            }
        }
    }

    #[test]
    fn gradient_preserves_endpoints_alpha_and_invalidates_cache() {
        for (from, to) in [
            (Color::WHITE, Color::BLUE),
            (Color::RED, Color::GREEN),
            (Color::BLACK, Color::WHITE),
            (Color::BLUE, Color::BLUE),
        ] {
            for options in gradient_options() {
                let opaque = boundary_gradient_colors(from, to, 255, options);
                let sampler = LyricGradientSampler::new(from, to, options);
                assert_eq!(opaque[0], from);
                assert_eq!(opaque[BOUNDARY_GRADIENT_STEPS - 1], to);
                assert_eq!(opaque[BOUNDARY_GRADIENT_STEPS / 2], sampler.sample(0.5));
                for alpha in [0, 1, 128, 200, 255] {
                    let colors = boundary_gradient_colors(from, to, alpha, options);
                    for (actual, expected) in colors.into_iter().zip(opaque) {
                        assert_eq!(actual.a(), alpha);
                        assert_color_near(actual, expected, 0);
                    }
                    BOUNDARY_GRADIENT_CACHE.with(|cell| {
                        let cache = cell.borrow();
                        let entry = cache.as_ref().unwrap();
                        assert_eq!(
                            (entry.played, entry.unplayed, entry.options),
                            (from, to, options)
                        );
                        assert_eq!(entry.colors, opaque);
                    });
                }
            }
        }
    }

    #[test]
    fn gradient_stays_neutral_and_reverses_consistently() {
        for options in gradient_options() {
            let grays = boundary_gradient_colors(Color::BLACK, Color::WHITE, 255, options);
            for color in grays {
                assert_eq!(color.r(), color.g());
                assert_eq!(color.g(), color.b());
            }
            for color in [
                Color::BLACK,
                Color::WHITE,
                Color::RED,
                Color::from_rgb(147, 131, 202),
            ] {
                assert!(
                    boundary_gradient_colors(color, color, 255, options)
                        .iter()
                        .all(|&value| value == color)
                );
                let forward = boundary_gradient_colors(color, Color::BLUE, 255, options);
                let reverse = boundary_gradient_colors(Color::BLUE, color, 255, options);
                for (a, b) in forward.into_iter().zip(reverse.into_iter().rev()) {
                    assert_color_near(a, b, 1);
                }
            }
        }
    }

    #[test]
    fn gradient_shader_renders_samples_and_clamps_endpoints() {
        let from = Color::from_rgb(147, 131, 202);
        let to = Color::from_rgb(246, 233, 191);
        for (options, alpha) in gradient_options()
            .into_iter()
            .flat_map(|options| [128, 255].map(|alpha| (options, alpha)))
        {
            let colors = boundary_gradient_colors(from, to, 255, options);
            let mut surface = surfaces::raster_n32_premul(ISize::new(259, 1)).unwrap();
            surface.canvas().clear(Color::TRANSPARENT);
            let mut paint = Paint::default();
            paint.set_shader(
                lyric_boundary_gradient_shader(129.5, 0.0, 128.0, from, to, alpha, options)
                    .unwrap(),
            );
            surface
                .canvas()
                .draw_rect(Rect::from_wh(259.0, 1.0), &paint);
            let info = ImageInfo::new(
                ISize::new(259, 1),
                ColorType::RGBA8888,
                AlphaType::Unpremul,
                None,
            );
            let mut pixels = vec![0_u8; 259 * 4];
            assert!(surface.image_snapshot().read_pixels(
                &info,
                &mut pixels,
                259 * 4,
                (0, 0),
                image::CachingHint::Allow
            ));
            for x in [0_usize, 1, 65, 129, 193, 257, 258] {
                let pixel = &pixels[x * 4..x * 4 + 4];
                assert_eq!(pixel[3], alpha);
                assert_color_near(
                    Color::from_rgb(pixel[0], pixel[1], pixel[2]),
                    colors[x.saturating_sub(1).min(256)],
                    2,
                );
            }
        }
        let options = LyricGradientOptions::default();
        assert!(
            lyric_boundary_gradient_shader(f32::NAN, 0.0, 1.0, from, to, 255, options).is_none()
        );
        assert!(
            lyric_boundary_gradient_shader(0.0, f32::INFINITY, 1.0, from, to, 255, options)
                .is_none()
        );
    }

    /// 按色相投票选主色：占比最大的色相胜出，近黑、近白、灰与半透明像素不参与投票。
    #[test]
    fn dominant_color_votes_by_hue() {
        // 红多于蓝时应选出红（BGRA 字节序）
        let mut pixels = Vec::new();
        for _ in 0..3 {
            pixels.extend_from_slice(&[0, 0, 255, 255]);
        }
        pixels.extend_from_slice(&[255, 0, 0, 255]);
        let picked = dominant_color_from_bgra(&pixels).expect("应能选出主色");
        let (hue, _, _) = rgb_to_hsl(
            f32::from(picked.r()),
            f32::from(picked.g()),
            f32::from(picked.b()),
        );
        assert!(hue < 20.0 || hue > 340.0, "应选出占比更高的红色相: {hue}");

        // 近黑、近白与灰像素都被过滤，纯灰封面取不到颜色
        let achromatic: Vec<u8> = [
            [200, 200, 200, 255],
            [30, 30, 30, 255],
            [128, 128, 128, 255],
            [250, 250, 250, 255],
        ]
        .into_iter()
        .flatten()
        .collect();
        assert_eq!(dominant_color_from_bgra(&achromatic), None);
        assert_eq!(dominant_color_from_bgra(&[]), None);
        // 半透明像素不参与投票
        assert_eq!(dominant_color_from_bgra(&[0, 0, 255, 100]), None);
    }

    /// 主色被规范化到深色背景上可读的区间，色相保持不变。
    #[test]
    fn normalize_played_color_clamps_saturation_and_lightness() {
        // 淡粉：饱和度 0.30 偏低、明度 0.80 偏高，两个方向都要被拉进区间
        let pale = Color::from_rgb(220, 190, 190);
        let normalized = normalize_played_color(pale);
        let (hue_before, _, _) = rgb_to_hsl(220.0, 190.0, 190.0);
        let (hue_after, saturation, lightness) = rgb_to_hsl(
            f32::from(normalized.r()),
            f32::from(normalized.g()),
            f32::from(normalized.b()),
        );
        assert!(
            (hue_before - hue_after).abs() < 2.0,
            "规范化不应改变色相: {hue_before} -> {hue_after}"
        );
        assert!(
            saturation >= PLAYED_SATURATION_RANGE.0 - 0.02,
            "偏淡的主色饱和度没有被提升: {saturation}"
        );
        assert!(
            lightness <= PLAYED_LIGHTNESS_RANGE.1 + 0.02,
            "过亮的主色明度没有被压低: {lightness}"
        );

        // 过艳的主色饱和度被压回上限
        let vivid = normalize_played_color(Color::from_rgb(0, 255, 0));
        let (_, saturation, _) = rgb_to_hsl(
            f32::from(vivid.r()),
            f32::from(vivid.g()),
            f32::from(vivid.b()),
        );
        assert!(
            saturation <= PLAYED_SATURATION_RANGE.1 + 0.02,
            "过艳的主色饱和度没有被压低: {saturation}"
        );

        // 灰色主色回落兜底色
        assert_eq!(
            normalize_played_color(Color::from_rgb(128, 128, 128)),
            PLAYED_FALLBACK_COLOR
        );
    }

    /// 封面图像走完整链路（缩放 → 读取像素 → 投票）能取到主色。
    #[test]
    fn cover_dominant_color_reads_image_pixels() {
        let mut surface = surfaces::raster_n32_premul(ISize::new(32, 32)).unwrap();
        surface.canvas().clear(Color::from_rgb(20, 120, 60));
        let picked = cover_dominant_color(&surface.image_snapshot()).expect("纯色封面应能取到主色");
        let (hue, _, _) = rgb_to_hsl(
            f32::from(picked.r()),
            f32::from(picked.g()),
            f32::from(picked.b()),
        );
        // (20, 120, 60) 的色相约 144°
        assert!((hue - 144.0).abs() < 6.0, "取到的色相不对: {hue}");
    }

    /// 端到端：彩色封面取到主色，黑白封面回落兜底色。
    #[test]
    fn pick_played_color_handles_chromatic_and_achromatic_covers() {
        let mut surface = surfaces::raster_n32_premul(ISize::new(32, 32)).unwrap();
        surface.canvas().clear(Color::from_rgb(200, 40, 40));
        let picked = pick_played_color(&surface.image_snapshot(), "chromatic");
        let (hue, _, _) = rgb_to_hsl(
            f32::from(picked.r()),
            f32::from(picked.g()),
            f32::from(picked.b()),
        );
        assert!(hue < 20.0 || hue > 340.0, "红色封面应取到红色: {hue}");

        let mut surface = surfaces::raster_n32_premul(ISize::new(32, 32)).unwrap();
        surface.canvas().clear(Color::from_rgb(180, 180, 180));
        assert_eq!(
            pick_played_color(&surface.image_snapshot(), "achromatic"),
            PLAYED_FALLBACK_COLOR
        );
    }

    /// HSL 与 RGB 往返一致，且灰度没有色相。
    #[test]
    fn hsl_conversion_round_trips() {
        for (r, g, b) in [
            (255.0, 0.0, 0.0),
            (0.0, 128.0, 0.0),
            (12.0, 34.0, 56.0),
            (200.0, 200.0, 200.0),
        ] {
            let (hue, saturation, lightness) = rgb_to_hsl(r, g, b);
            let color = hsl_to_color(hue, saturation, lightness);
            assert!(
                (f32::from(color.r()) - r).abs() <= 1.0
                    && (f32::from(color.g()) - g).abs() <= 1.0
                    && (f32::from(color.b()) - b).abs() <= 1.0,
                "HSL 往返后颜色变了: ({r}, {g}, {b}) -> {color:?}"
            );
        }
        let (hue, saturation, lightness) = rgb_to_hsl(128.0, 128.0, 128.0);
        assert_eq!((hue, saturation), (0.0, 0.0));
        assert!((lightness - 128.0 / 255.0).abs() < 1e-6);
    }
}
