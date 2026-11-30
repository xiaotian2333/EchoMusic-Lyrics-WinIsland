use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::core::lyrics::{LyricLine, current_lyric_index};
use crate::core::lyrics_ws::VOLUME_MAX_DEFAULT;

/// 播放位置外推的最大时长：超过此阈值说明时间基准已失效（如睡眠唤醒后
/// `Instant` 继续计时），冻结在外推上限处等待下次状态同步，避免回退。
const MAX_EXTRAPOLATION: Duration = Duration::from_secs(2);

#[derive(Clone, Debug)]
pub struct MediaInfo {
    pub track_id: Option<String>,
    pub title: String,
    pub artist: String,
    pub is_playing: bool,
    pub is_favorite: bool,
    pub thumbnail: Option<Arc<Vec<u8>>>,
    pub thumbnail_hash: u64,
    pub spectrum: [f32; 6],
    pub position_ms: u64,
    pub last_update: Instant,
    pub lyrics: Option<Arc<Vec<LyricLine>>>,
    pub duration_ms: u64,
    pub volume: Option<f32>,
    /// 音量上限：外部软件未上报时默认 100，协议绝对上限 300
    pub volume_max: f32,
    pub play_mode: String,
}

impl Default for MediaInfo {
    fn default() -> Self {
        Self {
            track_id: None,
            title: String::new(),
            artist: String::new(),
            is_playing: false,
            is_favorite: false,
            thumbnail: None,
            thumbnail_hash: 0,
            spectrum: [0.0; 6],
            position_ms: 0,
            last_update: Instant::now(),
            lyrics: None,
            duration_ms: 0,
            volume: None,
            volume_max: VOLUME_MAX_DEFAULT,
            play_mode: String::from("list"),
        }
    }
}

impl MediaInfo {
    pub fn effective_duration_ms(&self) -> u64 {
        self.duration_ms
    }

    /// 自上次上报以来可外推的时间量：超过阈值即视为时间基准失效并截断，
    /// 防止睡眠唤醒后进度条跳满、歌词跳到结尾。
    fn extrapolated_elapsed_ms(&self) -> u64 {
        self.last_update
            .elapsed()
            .min(MAX_EXTRAPOLATION)
            .as_millis() as u64
    }

    fn raw_position_ms(&self) -> u64 {
        if self.is_playing {
            self.position_ms
                .saturating_add(self.extrapolated_elapsed_ms())
        } else {
            self.position_ms
        }
    }

    pub fn current_lyric(&self, delay_ms: i64) -> Option<String> {
        let lyrics = self.lyrics.as_ref()?;
        if lyrics.is_empty() {
            return None;
        }

        let current_pos = (self.raw_position_ms() as i64 + delay_ms).max(0) as u64;

        current_lyric_index(lyrics, current_pos).map(|idx| lyrics[idx].text.clone())
    }

    pub fn effective_position_ms(&self, delay_ms: i64) -> u64 {
        (self.raw_position_ms() as i64 + delay_ms).max(0) as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::lyrics::{LyricCharacter, current_character_index};

    #[test]
    fn delayed_sync_does_not_rewind_position_or_lyrics() {
        let mut media = MediaInfo {
            is_playing: true,
            position_ms: 10_000,
            last_update: Instant::now() - Duration::from_millis(1_900),
            lyrics: Some(Arc::new(vec![
                LyricLine {
                    time_ms: 9_000,
                    text: String::from("1234"),
                    ..Default::default()
                },
                LyricLine {
                    time_ms: 11_000,
                    text: String::from("56789"),
                    ..Default::default()
                },
            ])),
            ..Default::default()
        };
        let before_timeout = media.effective_position_ms(0);
        assert_eq!(media.current_lyric(0).as_deref(), Some("56789"));

        media.last_update = Instant::now() - Duration::from_millis(2_100);

        assert!(media.effective_position_ms(0) >= before_timeout);
        assert_eq!(media.effective_position_ms(0), 12_000);
        assert_eq!(media.current_lyric(0).as_deref(), Some("56789"));
        assert_eq!(media.effective_position_ms(-500), 11_500);
    }

    #[test]
    fn long_sync_gap_freezes_at_extrapolation_limit() {
        let media = MediaInfo {
            is_playing: true,
            position_ms: 10_000,
            last_update: Instant::now() - Duration::from_secs(3_600),
            ..Default::default()
        };

        assert_eq!(media.effective_position_ms(0), 12_000);
    }

    #[test]
    fn paused_position_is_not_extrapolated() {
        let media = MediaInfo {
            position_ms: 10_000,
            last_update: Instant::now() - Duration::from_secs(3),
            ..Default::default()
        };

        assert_eq!(media.effective_position_ms(0), 10_000);
    }

    #[test]
    fn fresh_sync_can_seek_back_after_extrapolation_freezes() {
        let mut media = MediaInfo {
            is_playing: true,
            position_ms: 10_000,
            last_update: Instant::now() - Duration::from_secs(3),
            ..Default::default()
        };
        assert_eq!(media.effective_position_ms(0), 12_000);

        media.position_ms = 3_000;
        media.last_update = Instant::now() - Duration::from_secs(3);

        assert_eq!(media.effective_position_ms(0), 5_000);
    }

    #[test]
    fn fresh_sync_can_seek_forward_after_extrapolation_freezes() {
        let mut media = MediaInfo {
            is_playing: true,
            position_ms: 10_000,
            last_update: Instant::now() - Duration::from_secs(3),
            ..Default::default()
        };
        assert_eq!(media.effective_position_ms(0), 12_000);

        media.position_ms = 20_000;
        media.last_update = Instant::now() - Duration::from_secs(3);

        assert_eq!(media.effective_position_ms(0), 22_000);
    }

    #[test]
    fn stale_position_keeps_character_highlight_on_the_current_word() {
        let characters = vec![
            LyricCharacter {
                s: 11_000,
                e: 11_500,
                t: String::from("5"),
            },
            LyricCharacter {
                s: 11_500,
                e: 11_750,
                t: String::from("6"),
            },
            LyricCharacter {
                s: 11_750,
                e: 12_250,
                t: String::from("7"),
            },
            LyricCharacter {
                s: 12_250,
                e: 12_500,
                t: String::from("8"),
            },
            LyricCharacter {
                s: 12_500,
                e: 13_000,
                t: String::from("9"),
            },
        ];
        let media = MediaInfo {
            is_playing: true,
            position_ms: 10_000,
            last_update: Instant::now() - Duration::from_secs(3),
            ..Default::default()
        };

        assert_eq!(
            current_character_index(&characters, media.effective_position_ms(0)),
            Some(2)
        );
    }

    #[test]
    fn lyric_offsets_still_apply_and_clamp_at_zero() {
        let media = MediaInfo {
            is_playing: true,
            position_ms: 10_000,
            last_update: Instant::now() - Duration::from_secs(3),
            ..Default::default()
        };

        assert_eq!(media.effective_position_ms(500), 12_500);
        assert_eq!(media.effective_position_ms(-500), 11_500);
        assert_eq!(media.effective_position_ms(-13_000), 0);
    }

    #[test]
    fn pause_and_resume_use_the_latest_reported_baseline() {
        let mut media = MediaInfo {
            is_playing: true,
            position_ms: 10_000,
            last_update: Instant::now() - Duration::from_secs(3),
            ..Default::default()
        };
        assert_eq!(media.effective_position_ms(0), 12_000);

        media.is_playing = false;
        media.position_ms = 11_500;
        assert_eq!(media.effective_position_ms(0), 11_500);

        media.is_playing = true;
        media.last_update = Instant::now() - Duration::from_secs(3);
        assert_eq!(media.effective_position_ms(0), 13_500);
    }

    #[test]
    fn missing_lyrics_and_duration_still_return_their_existing_values() {
        let mut media = MediaInfo {
            is_playing: true,
            position_ms: 10_000,
            last_update: Instant::now() - Duration::from_secs(3),
            duration_ms: 60_000,
            ..Default::default()
        };

        assert_eq!(media.current_lyric(0), None);
        media.lyrics = Some(Arc::new(Vec::new()));
        assert_eq!(media.current_lyric(0), None);
        assert_eq!(media.effective_duration_ms(), 60_000);
    }
}
