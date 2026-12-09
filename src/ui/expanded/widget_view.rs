use std::cell::RefCell;

use skia_safe::{Canvas, ClipOp, Color, FontStyle, Paint, Rect};

use crate::core::config::LyricsFilterScope;
use crate::core::lyrics::{current_character_index, current_lyric_index};
use crate::core::media_info::MediaInfo;
use crate::icons::arrows::draw_arrow_left;
use crate::ui::expanded::music_view::draw_text_cached;
use crate::utils::color::{LyricGradientOptions, color_with_alpha, lyric_boundary_gradient_shader};
use crate::utils::font::{DrawTextCachedParams, FontManager};

thread_local! {
    static LYRIC_SCROLL_STATE: RefCell<LyricScrollState> = RefCell::new(LyricScrollState::new());
    static CURRENT_LINE_SCROLL: RefCell<CurrentLineScrollState> = RefCell::new(CurrentLineScrollState::new());
}

fn hash_text(text: &str) -> u64 {
    let mut hash: u64 = 5381;
    for byte in text.bytes() {
        hash = hash.wrapping_mul(33).wrapping_add(byte as u64);
    }
    hash
}

struct LyricScrollState {
    current_idx: usize,
    old_idx: usize,
    scroll_progress: f32,
    title_hash: u64,
}

impl LyricScrollState {
    fn new() -> Self {
        Self {
            current_idx: 0,
            old_idx: 0,
            scroll_progress: 1.0,
            title_hash: 0,
        }
    }

    fn update(&mut self, new_idx: usize, dt: f32, song_title: &str) {
        let hash = hash_text(song_title);
        if hash != self.title_hash {
            self.title_hash = hash;
            self.current_idx = 0;
            self.old_idx = 0;
            self.scroll_progress = 1.0;
        }
        if self.current_idx != new_idx {
            self.old_idx = self.current_idx;
            self.current_idx = new_idx;
            self.scroll_progress = 0.0;
        }
        if self.scroll_progress < 1.0 {
            self.scroll_progress += 4.8 * dt / 60.0;
            if self.scroll_progress > 1.0 {
                self.scroll_progress = 1.0;
            }
        }
    }

    fn is_animating(&self) -> bool {
        self.scroll_progress < 1.0
    }
}

struct CurrentLineScrollState {
    text_hash: u64,
    offset: f32,
    pause: f32,
    direction: i32,
}

impl CurrentLineScrollState {
    fn new() -> Self {
        Self {
            text_hash: 0,
            offset: 0.0,
            pause: 0.0,
            direction: 1,
        }
    }

    fn update(&mut self, text: &str, overflow: f32, dt: f32, scale: f32) {
        let hash = hash_text(text);
        if hash != self.text_hash {
            self.text_hash = hash;
            self.offset = 0.0;
            self.pause = 0.0;
            self.direction = 1;
        }

        if overflow <= 0.0 {
            self.offset = 0.0;
            return;
        }

        if self.pause > 0.0 {
            self.pause -= dt / 60.0;
            return;
        }

        let scroll_speed = 0.6 * scale * dt;
        self.offset += scroll_speed * self.direction as f32;

        if self.offset >= overflow {
            self.offset = overflow;
            self.pause = 1.5;
            self.direction = -1;
        } else if self.offset <= 0.0 {
            self.offset = 0.0;
            self.pause = 1.5;
            self.direction = 1;
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn draw_widget_page(
    canvas: &Canvas,
    ox: f32,
    oy: f32,
    w: f32,
    h: f32,
    alpha: u8,
    scale: f32,
    media: &MediaInfo,
    _font_size: f32,
    lyrics_delay: f64,
    lyrics_filter_scope: LyricsFilterScope,
    lyrics_filter_regex: Option<&regex::Regex>,
    dt: f32,
    text_color: Color,
    char_color_unplayed: Color,
    char_color_played: Color,
    char_gradient: LyricGradientOptions,
    char_highlight: bool,
    char_lift_animation: bool,
) -> bool {
    let arrow_alpha = alpha;
    if arrow_alpha > 0 {
        draw_arrow_left(
            canvas,
            ox + 12.0 * scale,
            oy + h / 2.0,
            arrow_alpha,
            scale,
            text_color,
        );
    }

    if alpha > 30 {
        let gear_size = 12.0 * scale;
        let gear_x = ox + w - 28.0 * scale;
        let gear_y = oy + h - 28.0 * scale;
        let mut gear_paint = Paint::default();
        gear_paint.set_anti_alias(true);
        gear_paint.set_color(Color::from_argb(
            (alpha as f32 * 0.5) as u8,
            text_color.r(),
            text_color.g(),
            text_color.b(),
        ));
        gear_paint.set_style(skia_safe::paint::Style::Stroke);
        gear_paint.set_stroke_width(1.5 * scale);
        canvas.draw_circle((gear_x, gear_y), gear_size * 0.5, &gear_paint);
        let inner_r = gear_size * 0.18;
        canvas.draw_circle((gear_x, gear_y), inner_r, &gear_paint);
        let tooth_count = 8;
        let outer_r = gear_size * 0.5;
        for t in 0..tooth_count {
            let angle = (t as f32 / tooth_count as f32) * std::f32::consts::TAU;
            let x1 = gear_x + angle.cos() * (outer_r - 1.5 * scale);
            let y1 = gear_y + angle.sin() * (outer_r - 1.5 * scale);
            let x2 = gear_x + angle.cos() * (outer_r + 2.0 * scale);
            let y2 = gear_y + angle.sin() * (outer_r + 2.0 * scale);
            canvas.draw_line((x1, y1), (x2, y2), &gear_paint);
        }
    }

    if alpha < 10 || media.lyrics.is_none() {
        return false;
    }

    let lyrics = media.lyrics.as_ref().unwrap();
    if lyrics.is_empty() {
        return false;
    }

    let current_pos = media.effective_position_ms((lyrics_delay * 1000.0) as i64);

    let Some(current_idx) = current_lyric_index(lyrics, current_pos) else {
        return false;
    };

    let lyric_area_left = ox + 40.0 * scale;
    let lyric_area_right = ox + w - 40.0 * scale;
    let lyric_area_top = oy + 12.0 * scale;
    let lyric_area_bottom = oy + h - 12.0 * scale;
    let lyric_area_w = lyric_area_right - lyric_area_left;
    let lyric_area_h = lyric_area_bottom - lyric_area_top;

    if lyric_area_w <= 0.0 || lyric_area_h <= 0.0 {
        return false;
    }

    let font_size = 16.0 * scale;
    let line_h = font_size * 2.0;
    let max_visible_lines = (lyric_area_h / line_h).floor() as usize;
    if max_visible_lines == 0 {
        return false;
    }

    let should_filter = lyrics_filter_scope.filters_all();
    let visible_indices = lyrics
        .iter()
        .enumerate()
        .filter_map(|(idx, line)| {
            let text = line.text.trim();
            if text.is_empty() {
                return None;
            }
            if should_filter && lyrics_filter_regex.is_some_and(|regex| regex.is_match(text)) {
                return None;
            }
            Some(idx)
        })
        .collect::<Vec<_>>();
    if visible_indices.is_empty() {
        return false;
    }

    let current_display_idx = match visible_indices.binary_search(&current_idx) {
        Ok(idx) => idx,
        Err(idx) => idx.saturating_sub(1).min(visible_indices.len() - 1),
    };

    let visible_count = max_visible_lines.min(visible_indices.len());
    let half = visible_count / 2;

    let (old_display_idx, scroll_progress, is_animating) = LYRIC_SCROLL_STATE.with(|cell| {
        let mut state = cell.borrow_mut();
        state.update(current_display_idx, dt, &media.title);
        (state.old_idx, state.scroll_progress, state.is_animating())
    });

    let center_y = oy + h / 2.0 + 4.0 * scale;
    let center_x = ox + w / 2.0;

    let idx_diff = current_display_idx as f32 - old_display_idx as f32;
    let ease_progress = scroll_progress * scroll_progress * (3.0 - 2.0 * scroll_progress);
    let scroll_offset = -idx_diff * line_h * (1.0 - ease_progress);

    let current_line_text = lyrics[visible_indices[current_display_idx]].text.trim();
    let current_font_sz = font_size + 6.0 * scale;
    let current_text_w = FontManager::global().measure_text_cached(
        current_line_text,
        current_font_sz,
        FontStyle::normal(),
    );
    let current_overflow = (current_text_w - lyric_area_w).max(0.0);

    let current_scroll_offset = CURRENT_LINE_SCROLL.with(|cell| {
        let mut state = cell.borrow_mut();
        state.update(current_line_text, current_overflow, dt, scale);
        state.offset
    });

    let is_current_scrolling = current_overflow > 0.0;

    canvas.save();
    canvas.clip_rect(
        Rect::from_xywh(lyric_area_left, lyric_area_top, lyric_area_w, lyric_area_h),
        ClipOp::Intersect,
        true,
    );

    let extra_lines = 3;

    for i in 0..(visible_count + extra_lines) {
        let display_idx =
            current_display_idx as isize - half as isize - extra_lines as isize / 2 + i as isize;
        if display_idx < 0 || display_idx >= visible_indices.len() as isize {
            continue;
        }
        let display_idx = display_idx as usize;
        let raw_idx = visible_indices[display_idx];

        let is_current = display_idx == current_display_idx;
        let is_old_current = display_idx == old_display_idx;
        let line_text = lyrics[raw_idx].text.trim();

        let line_y =
            center_y + (i as f32 - half as f32 - (extra_lines / 2) as f32) * line_h - scroll_offset;

        let (font_sz, text_alpha, should_scroll) = if is_current {
            let fade = if is_animating { ease_progress } else { 1.0 };
            (
                font_size + 6.0 * scale,
                (alpha as f32 / 255.0) * fade,
                is_current_scrolling,
            )
        } else if is_old_current && is_animating {
            let fade = 1.0 - ease_progress;
            (
                font_size + 6.0 * scale,
                (alpha as f32 / 255.0) * fade,
                false,
            )
        } else {
            let dist = (display_idx as f32 - current_display_idx as f32).abs();
            let scale_factor = 0.96_f32.powf(dist);
            let opacity_factor = 0.82_f32.powf(dist);
            (
                font_size * scale_factor,
                (alpha as f32 / 255.0) * opacity_factor,
                false,
            )
        };

        if text_alpha < 0.05 {
            continue;
        }

        if char_highlight
            && is_current
            && !is_old_current
            && let Some(chars) = lyrics[raw_idx].characters.as_ref()
        {
            let current_pos = media.effective_position_ms((lyrics_delay * 1000.0) as i64);
            let char_idx = current_character_index(chars, current_pos);
            if let Some(char_idx) = char_idx {
                let char_widths = chars
                    .iter()
                    .map(|c| {
                        FontManager::global().measure_text_cached(
                            &c.t,
                            font_sz,
                            FontStyle::normal(),
                        )
                    })
                    .collect::<Vec<_>>();
                let total_w: f32 = char_widths.iter().sum();
                let char_base_y = if char_lift_animation {
                    line_y + 2.0
                } else {
                    line_y
                };
                let start_x = if should_scroll {
                    lyric_area_left + 2.0 * scale - current_scroll_offset
                } else {
                    center_x - total_w / 2.0
                };
                let char_progress = chars
                    .get(char_idx)
                    .map(|ch| {
                        if ch.e > ch.s {
                            let raw =
                                (current_pos.saturating_sub(ch.s)) as f32 / (ch.e - ch.s) as f32;
                            if char_idx + 1 >= chars.len() {
                                raw.clamp(0.0, 2.0)
                            } else {
                                raw.clamp(0.0, 1.0)
                            }
                        } else {
                            0.5
                        }
                    })
                    .unwrap_or(0.5);
                let mut boundary_x = start_x
                    + char_widths.iter().take(char_idx).sum::<f32>()
                    + char_widths.get(char_idx).copied().unwrap_or(0.0) * char_progress.min(1.0);
                if char_idx + 1 >= char_widths.len() {
                    let ghost = char_widths.get(char_idx).copied().unwrap_or(0.0)
                        * (char_progress - 1.0).clamp(0.0, 1.0);
                    boundary_x += ghost;
                }
                let mut char_x = start_x;
                let char_alpha = (text_alpha * 255.0).min(255.0) as u8;
                let mut ch_paint = Paint::default();
                ch_paint.set_anti_alias(true);
                if let Some(shader) = lyric_boundary_gradient_shader(
                    boundary_x,
                    char_base_y,
                    font_sz * 0.6,
                    char_color_played,
                    char_color_unplayed,
                    char_alpha,
                    char_gradient,
                ) {
                    ch_paint.set_shader(shader);
                } else {
                    ch_paint.set_color(color_with_alpha(char_color_unplayed, char_alpha));
                }
                for (ci, ch) in chars.iter().enumerate() {
                    let ch_y = if char_lift_animation {
                        if ci <= char_idx {
                            char_base_y - 3.0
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
                        size: font_sz,
                        bold: false,
                        paint: &ch_paint,
                    });
                    char_x += char_widths.get(ci).copied().unwrap_or(0.0);
                }
                continue;
            }
        }

        let mut text_paint = Paint::default();
        text_paint.set_anti_alias(true);
        text_paint.set_color(Color::from_argb(
            (text_alpha * 255.0).min(255.0) as u8,
            text_color.r(),
            text_color.g(),
            text_color.b(),
        ));

        if should_scroll {
            let text_x = lyric_area_left + 2.0 * scale - current_scroll_offset;
            draw_text_cached(DrawTextCachedParams {
                canvas,
                text: line_text,
                x: text_x,
                y: line_y,
                size: font_sz,
                bold: false,
                paint: &text_paint,
            });
        } else {
            let lw =
                FontManager::global().measure_text_cached(line_text, font_sz, FontStyle::normal());
            draw_text_cached(DrawTextCachedParams {
                canvas,
                text: line_text,
                x: center_x - lw / 2.0,
                y: line_y,
                size: font_sz,
                bold: false,
                paint: &text_paint,
            });
        }
    }

    canvas.restore();

    is_animating || is_current_scrolling
}
