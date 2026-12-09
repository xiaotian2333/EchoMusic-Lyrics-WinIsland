use serde::{Deserialize, Serialize};
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const APP_AUTHOR: &str = "xiaotian2333";
pub const APP_HOMEPAGE: &str = "https://github.com/xiaotian2333/EchoMusic-Lyrics-WinIsland";
pub const WINDOW_TITLE: &str = "EchoMusic-Lyrics-WinIsland";
pub const TOP_OFFSET: i32 = 10;
pub const PADDING: f32 = 80.0;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(from = "String", into = "String")]
#[derive(Default)]
pub enum DockPosition {
    #[default]
    TopCenter,
    TopLeft,
    TopRight,
    BottomCenter,
    BottomLeft,
    BottomRight,
}

impl DockPosition {
    pub fn is_bottom(&self) -> bool {
        matches!(
            self,
            Self::BottomCenter | Self::BottomLeft | Self::BottomRight
        )
    }

    pub fn is_left(&self) -> bool {
        matches!(self, Self::TopLeft | Self::BottomLeft)
    }

    pub fn is_right(&self) -> bool {
        matches!(self, Self::TopRight | Self::BottomRight)
    }

    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::TopCenter => "top_center",
            Self::TopLeft => "top_left",
            Self::TopRight => "top_right",
            Self::BottomCenter => "bottom_center",
            Self::BottomLeft => "bottom_left",
            Self::BottomRight => "bottom_right",
        }
    }
}

impl std::fmt::Display for DockPosition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for DockPosition {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "top_center" => Ok(Self::TopCenter),
            "top_left" => Ok(Self::TopLeft),
            "top_right" => Ok(Self::TopRight),
            "bottom_center" => Ok(Self::BottomCenter),
            "bottom_left" => Ok(Self::BottomLeft),
            "bottom_right" => Ok(Self::BottomRight),
            _ => Err(()),
        }
    }
}

impl From<String> for DockPosition {
    fn from(value: String) -> Self {
        value.parse().unwrap_or_default()
    }
}

impl From<DockPosition> for String {
    fn from(value: DockPosition) -> Self {
        value.as_str().to_string()
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(from = "String", into = "String")]
pub enum LyricsFilterScope {
    #[default]
    Off,
    Desktop,
    All,
}

impl LyricsFilterScope {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Desktop => "desktop",
            Self::All => "all",
        }
    }

    pub const fn filters_desktop(&self) -> bool {
        matches!(self, Self::Desktop | Self::All)
    }

    pub const fn filters_all(&self) -> bool {
        matches!(self, Self::All)
    }
}

impl std::str::FromStr for LyricsFilterScope {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "desktop" => Ok(Self::Desktop),
            "all" => Ok(Self::All),
            "off" => Ok(Self::Off),
            _ => Err(()),
        }
    }
}

impl From<String> for LyricsFilterScope {
    fn from(value: String) -> Self {
        value.parse().unwrap_or_default()
    }
}

impl From<LyricsFilterScope> for String {
    fn from(value: LyricsFilterScope) -> Self {
        value.as_str().to_string()
    }
}

pub const DEFAULT_LYRICS_FILTER_REGEX: &str = r"^([^：]*)：.*$|^([^:]*):.*$|^([^翻唱]*)翻唱.*$|^([^许可]*)许可.*$|^([^音乐人]*)音乐人.*$|^([^国风]*)国风.*$|^([^纯音乐]*)纯音乐.*$|^([^星曜计划]*)星曜计划.*$";

/// 液态玻璃-WGC 样式值：Windows.Graphics.Capture 捕捉 + WDA 排除（原 `liquid_glass`，行为不变）。
pub const ISLAND_STYLE_LIQUID_GLASS_WGC: &str = "liquid_glass_wgc";
/// 液态玻璃-DXGI 样式值：DXGI Desktop Duplication 捕捉 + WCA_EXCLUDED_FROM_DDA 排除。
pub const ISLAND_STYLE_LIQUID_GLASS_DXGI: &str = "liquid_glass_dxgi";

/// 是否为液态玻璃样式（WGC 或 DXGI 变体）。
pub fn is_liquid_glass_style(style: &str) -> bool {
    style == ISLAND_STYLE_LIQUID_GLASS_WGC || style == ISLAND_STYLE_LIQUID_GLASS_DXGI
}

/// 旧版样式值迁移：原 `liquid_glass` 更名为 `liquid_glass_wgc`，其余原样。
pub fn normalize_island_style(style: &mut String) {
    if style == "liquid_glass" {
        *style = ISLAND_STYLE_LIQUID_GLASS_WGC.to_string();
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ProcessDockRule {
    pub process_name: String,
    pub dock_position: DockPosition,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AppConfig {
    pub non_expanded_scale: f32,
    pub expanded_scale: f32,
    pub base_width: f32,
    pub base_height: f32,
    pub expanded_width: f32,
    pub expanded_height: f32,
    pub motion_blur: bool,
    #[serde(default = "default_island_style")]
    pub island_style: String,
    #[serde(default = "default_liquid_glass_blur")]
    pub liquid_glass_blur: f32,
    #[serde(default = "default_liquid_glass_refraction")]
    pub liquid_glass_refraction: f32,
    #[serde(default = "default_liquid_glass_dispersion")]
    pub liquid_glass_dispersion: f32,
    #[serde(default = "default_liquid_glass_tint")]
    pub liquid_glass_tint: f32,
    #[serde(default = "default_liquid_glass_siri")]
    pub liquid_glass_siri: bool,
    /// 液态玻璃-WGC 兼容模式：放大镜采集背景，截图与录屏中灵动岛可见。
    #[serde(default = "default_liquid_glass_compat_capture")]
    pub liquid_glass_compat_capture: bool,
    #[serde(default = "default_glass_blur")]
    pub glass_blur: f32,
    #[serde(default = "default_lyrics_transition_animation")]
    pub lyrics_transition_animation: String,
    #[serde(default = "default_show_lyrics")]
    pub show_lyrics: bool,
    #[serde(default = "default_custom_font")]
    pub custom_font_path: Option<String>,
    #[serde(default = "default_auto_start")]
    pub auto_start: bool,
    #[serde(default = "default_auto_hide")]
    pub auto_hide: bool,
    #[serde(default = "default_auto_hide_delay")]
    pub auto_hide_delay: f32,
    #[serde(default = "default_hover_to_hide")]
    pub hover_to_hide: bool,
    #[serde(default = "default_hover_to_hide_distance")]
    pub hover_to_hide_distance: f32,
    #[serde(default = "default_hover_to_hide_delay")]
    pub hover_to_hide_delay: f32,
    #[serde(default = "default_spectrum_wheel_volume")]
    pub spectrum_wheel_volume: bool,
    #[serde(default = "default_non_expanded_wheel_volume")]
    pub non_expanded_wheel_volume: bool,
    #[serde(default = "default_volume_wheel_hint")]
    pub volume_wheel_hint: bool,
    #[serde(default = "default_check_for_updates")]
    pub check_for_updates: bool,
    #[serde(default = "default_update_check_interval")]
    pub update_check_interval: f32,
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default = "default_lyrics_delay")]
    pub lyrics_delay: f64,
    #[serde(default = "default_lyrics_scroll")]
    pub lyrics_scroll: bool,
    #[serde(default = "default_lyrics_scroll_max_width")]
    pub lyrics_scroll_max_width: f32,
    #[serde(default = "default_lyrics_scroll_infinite_loop")]
    pub lyrics_scroll_infinite_loop: bool,
    #[serde(default = "default_lyrics_filter_scope")]
    pub lyrics_filter_scope: LyricsFilterScope,
    #[serde(default = "default_lyrics_filter_regex")]
    pub lyrics_filter_regex: String,
    #[serde(default = "default_position_x_offset")]
    pub position_x_offset: i32,
    #[serde(default = "default_position_y_offset")]
    pub position_y_offset: i32,
    #[serde(default = "default_dock_position")]
    pub dock_position: DockPosition,
    #[serde(default = "default_process_dock_rules")]
    pub process_dock_rules: Vec<ProcessDockRule>,
    #[serde(default = "default_monitor_index")]
    pub monitor_index: i32,
    #[serde(default = "default_font_size")]
    pub font_size: f32,
    #[serde(default = "default_settings_theme")]
    pub settings_theme: String,
    #[serde(default = "default_mini_cover_shape")]
    pub mini_cover_shape: String,
    #[serde(default = "default_expanded_cover_shape")]
    pub expanded_cover_shape: String,
    #[serde(default = "default_cover_rotate")]
    pub cover_rotate: bool,
    #[serde(default = "default_audio_gate")]
    pub audio_gate: bool,
    #[serde(default = "default_mini_controls")]
    pub mini_controls: bool,
    #[serde(default = "default_lyrics_char_highlight")]
    pub lyrics_char_highlight: bool,
    #[serde(default = "default_lyrics_char_lift_animation")]
    pub lyrics_char_lift_animation: bool,
    #[serde(default = "default_lyrics_char_color_unplayed")]
    pub lyrics_char_color_unplayed: String,
    #[serde(default = "default_lyrics_char_color_played")]
    pub lyrics_char_color_played: String,
    #[serde(default = "default_lyrics_char_color_space")]
    pub lyrics_char_color_space: String,
    #[serde(default = "default_lyrics_char_hue_path")]
    pub lyrics_char_hue_path: String,
}

fn default_island_style() -> String {
    "default".to_string()
}

fn default_liquid_glass_blur() -> f32 {
    6.0
}

fn default_liquid_glass_refraction() -> f32 {
    200.0
}

fn default_liquid_glass_dispersion() -> f32 {
    40.0
}

fn default_liquid_glass_tint() -> f32 {
    100.0
}

fn default_liquid_glass_siri() -> bool {
    false
}

fn default_liquid_glass_compat_capture() -> bool {
    false
}

/// 毛玻璃额外模糊量，与 WinIsland 一致默认为 0（只使用宿主背板本身）。
fn default_glass_blur() -> f32 {
    0.0
}

/// 迷你歌词切换动画，与 WinIsland 一致默认为「模糊滑动」。
fn default_lyrics_transition_animation() -> String {
    "blur".to_string()
}

fn default_show_lyrics() -> bool {
    true
}

fn default_custom_font() -> Option<String> {
    None
}

fn default_auto_start() -> bool {
    false
}

fn default_auto_hide() -> bool {
    false
}

fn default_auto_hide_delay() -> f32 {
    5.0
}

fn default_hover_to_hide() -> bool {
    false
}

fn default_hover_to_hide_distance() -> f32 {
    80.0
}

fn default_hover_to_hide_delay() -> f32 {
    0.5
}

fn default_spectrum_wheel_volume() -> bool {
    true
}

fn default_non_expanded_wheel_volume() -> bool {
    false
}

fn default_volume_wheel_hint() -> bool {
    true
}

fn default_check_for_updates() -> bool {
    true
}

fn default_update_check_interval() -> f32 {
    4.0
}

fn default_language() -> String {
    "auto".to_string()
}

fn default_lyrics_delay() -> f64 {
    0.0
}

fn default_lyrics_scroll() -> bool {
    false
}

fn default_lyrics_scroll_max_width() -> f32 {
    300.0
}

fn default_lyrics_scroll_infinite_loop() -> bool {
    false
}

fn default_lyrics_filter_scope() -> LyricsFilterScope {
    LyricsFilterScope::Desktop
}

fn default_lyrics_filter_regex() -> String {
    DEFAULT_LYRICS_FILTER_REGEX.to_string()
}

fn default_position_x_offset() -> i32 {
    0
}

fn default_position_y_offset() -> i32 {
    0
}

fn default_dock_position() -> DockPosition {
    DockPosition::TopCenter
}

fn default_process_dock_rules() -> Vec<ProcessDockRule> {
    vec![]
}

fn default_monitor_index() -> i32 {
    0
}

fn default_font_size() -> f32 {
    0.0
}

fn default_settings_theme() -> String {
    "system".to_string()
}

fn default_mini_cover_shape() -> String {
    "square".to_string()
}

fn default_expanded_cover_shape() -> String {
    "square".to_string()
}

fn default_cover_rotate() -> bool {
    false
}

fn default_audio_gate() -> bool {
    true
}

fn default_mini_controls() -> bool {
    false
}

fn default_lyrics_char_highlight() -> bool {
    true
}

fn default_lyrics_char_lift_animation() -> bool {
    true
}

fn default_lyrics_char_color_unplayed() -> String {
    "auto".to_string()
}

fn default_lyrics_char_color_played() -> String {
    "auto".to_string()
}

fn default_lyrics_char_color_space() -> String {
    "lch".to_string()
}

fn default_lyrics_char_hue_path() -> String {
    "short".to_string()
}

pub fn is_valid_color(s: &str) -> bool {
    let s = s.trim();
    if s.eq_ignore_ascii_case("auto") {
        return true;
    }
    let hex = s.strip_prefix('#').unwrap_or(s);
    hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit())
}

fn finite_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

fn finite_or_f64(value: f64, fallback: f64) -> f64 {
    if value.is_finite() { value } else { fallback }
}

fn round_to(value: f32, step: f32) -> f32 {
    (value / step).round() * step
}

fn round_to_f64(value: f64, step: f64) -> f64 {
    (value / step).round() * step
}

impl AppConfig {
    /// 配置归一化的唯一实现：磁盘加载、设置进程保存与 WebSocket 远程写入
    /// 都必须经过这里，保证越界值在任何写入路径上都被钳制到合法区间。
    pub fn normalized(mut self) -> Self {
        let default = AppConfig::default();
        self.non_expanded_scale = round_to(
            finite_or(self.non_expanded_scale, default.non_expanded_scale),
            0.01,
        )
        .clamp(0.5, 5.0);
        self.expanded_scale =
            round_to(finite_or(self.expanded_scale, default.expanded_scale), 0.01).clamp(0.5, 5.0);
        self.base_width = finite_or(self.base_width, default.base_width).max(40.0);
        self.base_height = finite_or(self.base_height, default.base_height).max(15.0);
        self.expanded_width = finite_or(self.expanded_width, default.expanded_width).max(200.0);
        self.expanded_height = finite_or(self.expanded_height, default.expanded_height).max(100.0);
        self.liquid_glass_blur =
            finite_or(self.liquid_glass_blur, default.liquid_glass_blur).clamp(0.0, 30.0);
        self.liquid_glass_refraction = finite_or(
            self.liquid_glass_refraction,
            default.liquid_glass_refraction,
        )
        .clamp(0.0, 400.0);
        self.liquid_glass_dispersion = finite_or(
            self.liquid_glass_dispersion,
            default.liquid_glass_dispersion,
        )
        .clamp(0.0, 100.0);
        self.liquid_glass_tint =
            finite_or(self.liquid_glass_tint, default.liquid_glass_tint).clamp(0.0, 200.0);
        self.glass_blur = finite_or(self.glass_blur, default.glass_blur).clamp(0.0, 50.0);
        self.font_size = finite_or(self.font_size, default.font_size).clamp(0.0, 30.0);
        self.auto_hide_delay =
            finite_or(self.auto_hide_delay, default.auto_hide_delay).clamp(1.0, 60.0);
        self.hover_to_hide_distance =
            finite_or(self.hover_to_hide_distance, default.hover_to_hide_distance)
                .clamp(50.0, 300.0);
        self.hover_to_hide_delay = round_to(
            finite_or(self.hover_to_hide_delay, default.hover_to_hide_delay),
            0.1,
        )
        .clamp(0.2, 3.0);
        self.update_check_interval =
            finite_or(self.update_check_interval, default.update_check_interval).clamp(1.0, 24.0);
        self.lyrics_delay =
            round_to_f64(finite_or_f64(self.lyrics_delay, default.lyrics_delay), 0.1)
                .clamp(-10.0, 10.0);

        normalize_island_style(&mut self.island_style);
        if !matches!(
            self.lyrics_transition_animation.as_str(),
            "blur" | "slide" | "fade"
        ) {
            self.lyrics_transition_animation = default.lyrics_transition_animation;
        }
        let lyrics_scroll_min_width = (self.base_width + 35.0).max(100.0);
        self.lyrics_scroll_max_width = self.lyrics_scroll_max_width.clamp(
            lyrics_scroll_min_width,
            500.0_f32.max(lyrics_scroll_min_width),
        );
        if !matches!(self.language.as_str(), "auto" | "en" | "zh") {
            self.language = default.language;
        }
        if !matches!(self.settings_theme.as_str(), "system" | "light" | "dark") {
            self.settings_theme = default.settings_theme;
        }
        if !matches!(
            self.island_style.as_str(),
            "default"
                | "glass"
                | "mica"
                | "dynamic"
                | ISLAND_STYLE_LIQUID_GLASS_WGC
                | ISLAND_STYLE_LIQUID_GLASS_DXGI
        ) {
            self.island_style = default.island_style;
        }
        if !matches!(self.mini_cover_shape.as_str(), "square" | "circle") {
            self.mini_cover_shape = default.mini_cover_shape;
        }
        if !matches!(self.expanded_cover_shape.as_str(), "square" | "circle") {
            self.expanded_cover_shape = default.expanded_cover_shape;
        }
        if !self.spectrum_wheel_volume {
            self.non_expanded_wheel_volume = false;
        }
        if !is_valid_color(&self.lyrics_char_color_unplayed) {
            self.lyrics_char_color_unplayed = default.lyrics_char_color_unplayed;
        }
        if !is_valid_color(&self.lyrics_char_color_played) {
            self.lyrics_char_color_played = default.lyrics_char_color_played;
        }
        if !matches!(self.lyrics_char_color_space.as_str(), "lch" | "hsv") {
            self.lyrics_char_color_space = default.lyrics_char_color_space;
        }
        if !matches!(self.lyrics_char_hue_path.as_str(), "short" | "long") {
            self.lyrics_char_hue_path = default.lyrics_char_hue_path;
        }
        self
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            non_expanded_scale: 1.0,
            expanded_scale: 1.0,
            base_width: 120.0,
            base_height: 27.0,
            expanded_width: 360.0,
            expanded_height: 200.0,
            motion_blur: true,
            island_style: "default".to_string(),
            liquid_glass_blur: 6.0,
            liquid_glass_refraction: 200.0,
            liquid_glass_dispersion: 40.0,
            liquid_glass_tint: 100.0,
            liquid_glass_siri: false,
            liquid_glass_compat_capture: false,
            glass_blur: 0.0,
            lyrics_transition_animation: "blur".to_string(),
            show_lyrics: true,
            custom_font_path: None,
            auto_start: false,
            auto_hide: false,
            auto_hide_delay: 5.0,
            hover_to_hide: false,
            hover_to_hide_distance: 80.0,
            hover_to_hide_delay: 0.5,
            spectrum_wheel_volume: true,
            non_expanded_wheel_volume: false,
            volume_wheel_hint: true,
            check_for_updates: true,
            update_check_interval: 4.0,
            language: "auto".to_string(),
            lyrics_delay: 0.0,
            lyrics_scroll: false,
            lyrics_scroll_max_width: 300.0,
            lyrics_scroll_infinite_loop: false,
            lyrics_filter_scope: LyricsFilterScope::Desktop,
            lyrics_filter_regex: DEFAULT_LYRICS_FILTER_REGEX.to_string(),
            position_x_offset: 0,
            position_y_offset: 0,
            dock_position: DockPosition::TopCenter,
            process_dock_rules: vec![],
            monitor_index: 0,
            font_size: 0.0,
            settings_theme: "system".to_string(),
            mini_cover_shape: "square".to_string(),
            expanded_cover_shape: "square".to_string(),
            cover_rotate: false,
            audio_gate: true,
            mini_controls: false,
            lyrics_char_highlight: true,
            lyrics_char_lift_animation: true,
            lyrics_char_color_unplayed: "auto".to_string(),
            lyrics_char_color_played: "auto".to_string(),
            lyrics_char_color_space: default_lyrics_char_color_space(),
            lyrics_char_hue_path: default_lyrics_char_hue_path(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::AppConfig;

    #[test]
    fn legacy_config_defaults_lyrics_char_color_options() {
        let legacy_toml = r#"
non_expanded_scale = 1.0
expanded_scale = 1.0
base_width = 120.0
base_height = 27.0
expanded_width = 360.0
expanded_height = 200.0
motion_blur = true
"#;
        let config: AppConfig = toml::from_str(legacy_toml).expect("旧配置应能在内存中反序列化");

        assert_eq!(config.lyrics_char_color_space, "lch");
        assert_eq!(config.lyrics_char_hue_path, "short");
        assert_eq!(config, AppConfig::default());
    }

    #[test]
    fn lyrics_char_color_options_round_trip_all_combinations() {
        for color_space in ["lch", "hsv"] {
            for hue_path in ["short", "long"] {
                let config = AppConfig {
                    lyrics_char_color_space: color_space.to_string(),
                    lyrics_char_hue_path: hue_path.to_string(),
                    ..AppConfig::default()
                };
                let serialized = toml::to_string(&config).expect("合法配置应能序列化为 TOML");
                let restored: AppConfig =
                    toml::from_str(&serialized).expect("合法配置应能从 TOML 还原");

                assert_eq!(restored, config);
                assert_eq!(restored.normalized(), config);
            }
        }
    }

    #[test]
    fn invalid_lyrics_char_color_options_fall_back_to_defaults() {
        for (color_space, hue_path, expected_space, expected_path) in [
            ("", "", "lch", "short"),
            ("rgb", "clockwise", "lch", "short"),
            ("HSV", "LONG", "lch", "short"),
            (" hsv ", " long ", "lch", "short"),
            ("invalid", "long", "lch", "long"),
            ("hsv", "invalid", "hsv", "short"),
        ] {
            let config = AppConfig {
                lyrics_char_color_space: color_space.to_string(),
                lyrics_char_hue_path: hue_path.to_string(),
                ..AppConfig::default()
            }
            .normalized();

            assert_eq!(config.lyrics_char_color_space, expected_space);
            assert_eq!(config.lyrics_char_hue_path, expected_path);
        }
    }
}
