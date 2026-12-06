use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::core::lyrics::{ClimaxMarker, LyricLine, current_lyric_index};
use crate::core::lyrics_ws::VOLUME_MAX_DEFAULT;

/// 播放状态轮询周期：`ws_media_loop` 按此间隔请求 `get_playback_state`
pub const STATE_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// 播放位置外推的最大时长：超过此阈值说明时间基准已失效（如睡眠唤醒后
/// `Instant` 继续计时），冻结在外推上限处等待下次状态同步，避免回退。
const MAX_EXTRAPOLATION: Duration = Duration::from_secs(3);

/// 编译期保证外推上限长于轮询周期：两者相等时，每次轮询的往返延迟都会顶到
/// 上限，显示进度在每个周期末尾先冻结再前跳，正是本次要消除的抖动。
const _: () = assert!(
    MAX_EXTRAPOLATION.as_secs() > STATE_POLL_INTERVAL.as_secs(),
    "外推上限必须大于状态轮询周期"
);

#[derive(Clone, Debug)]
pub struct MediaInfo {
    pub track_id: Option<String>,
    pub title: String,
    pub artist: String,
    pub is_playing: bool,
    /// 进度是否真实推进：缓冲、引擎 seek 期间播放意图仍可能为播放态，
    /// 此时不得外推，否则恢复推进后要把已经显示出去的进度退回来
    pub is_advancing: bool,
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
    /// 当前曲目高潮起止点，随 `MusicData` 整包覆盖；切歌时清空
    pub climax_marker: Option<ClimaxMarker>,
}

impl Default for MediaInfo {
    fn default() -> Self {
        Self {
            track_id: None,
            title: String::new(),
            artist: String::new(),
            is_playing: false,
            is_advancing: true,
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
            climax_marker: None,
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

    /// 只有播放意图与真实推进同时成立才外推：缓冲或引擎 seek 期间位置是停住
    /// 的，此时外推会在恢复推进后产生回退
    fn raw_position_ms(&self) -> u64 {
        if self.is_playing && self.is_advancing {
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

    /// 外推上限对应的毫秒数：断言冻结点时跟随常量，避免调整上限后测试集体失效
    const LIMIT_MS: u64 = MAX_EXTRAPOLATION.as_millis() as u64;

    fn recent_before(duration: Duration) -> Instant {
        Instant::now()
            .checked_sub(duration)
            .expect("测试时长超出 Instant 可表示范围")
    }

    fn playing(position_ms: u64, age: Duration) -> MediaInfo {
        MediaInfo {
            is_playing: true,
            position_ms,
            last_update: recent_before(age),
            ..Default::default()
        }
    }

    #[test]
    fn extrapolation_limit_outlives_poll_interval() {
        assert!(MAX_EXTRAPOLATION > STATE_POLL_INTERVAL);
        let margin = MAX_EXTRAPOLATION - STATE_POLL_INTERVAL;
        assert!(
            margin >= Duration::from_secs(1),
            "外推上限仅比轮询周期长 {margin:?}，轮询延迟会顶到上限"
        );
    }

    #[test]
    fn delayed_sync_does_not_rewind_position_or_lyrics() {
        let mut media = MediaInfo {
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
            ..playing(10_000, Duration::from_millis(1_900))
        };
        assert_eq!(media.effective_position_ms(0), 11_900);
        assert_eq!(media.current_lyric(0).as_deref(), Some("56789"));

        media.last_update = recent_before(Duration::from_millis(2_100));

        assert_eq!(media.effective_position_ms(0), 12_100);
        assert_eq!(media.current_lyric(0).as_deref(), Some("56789"));
        assert_eq!(media.effective_position_ms(-500), 11_600);
    }

    #[test]
    fn position_keeps_advancing_across_the_former_timeout_boundary() {
        let mut media = playing(10_000, STATE_POLL_INTERVAL - Duration::from_millis(10));
        let just_before = media.effective_position_ms(0);

        media.last_update = recent_before(STATE_POLL_INTERVAL + Duration::from_millis(10));

        let just_after = media.effective_position_ms(0);
        assert!(
            just_after > just_before,
            "轮询周期边界不应停止推进：{just_before} -> {just_after}"
        );
    }

    #[test]
    fn poll_latency_never_freezes_before_sync_arrives() {
        let mut media = playing(10_000, Duration::ZERO);

        for offset in [
            STATE_POLL_INTERVAL,
            STATE_POLL_INTERVAL + Duration::from_millis(250),
            STATE_POLL_INTERVAL + Duration::from_millis(900),
        ] {
            media.last_update = recent_before(offset);
            assert!(
                media.effective_position_ms(0) < 10_000 + LIMIT_MS,
                "轮询周期内的往返延迟不应顶到外推上限"
            );
        }
    }

    #[test]
    fn long_sync_gap_freezes_at_extrapolation_limit() {
        let media = playing(10_000, Duration::from_secs(3_600));

        assert_eq!(media.effective_position_ms(0), 10_000 + LIMIT_MS);
    }

    #[test]
    fn paused_position_is_not_extrapolated() {
        let media = MediaInfo {
            position_ms: 10_000,
            last_update: recent_before(Duration::from_secs(3)),
            ..Default::default()
        };

        assert_eq!(media.effective_position_ms(0), 10_000);
    }

    #[test]
    fn buffering_does_not_extrapolate_and_never_rewinds_on_resume() {
        let mut media = playing(10_000, Duration::from_secs(1));
        assert_eq!(media.effective_position_ms(0), 11_000);

        media.is_advancing = false;
        assert_eq!(media.effective_position_ms(0), 10_000);

        media.last_update = recent_before(Duration::from_millis(1_000));
        assert_eq!(media.effective_position_ms(0), 10_000);

        media.is_advancing = true;
        assert_eq!(media.effective_position_ms(0), 11_000);
    }

    #[test]
    fn stale_advancing_flag_still_freezes_at_the_limit() {
        let media = MediaInfo {
            is_advancing: false,
            ..playing(10_000, Duration::from_secs(3_600))
        };

        assert_eq!(media.effective_position_ms(0), 10_000);
    }

    #[test]
    fn fresh_sync_can_seek_back_after_extrapolation_freezes() {
        let mut media = playing(10_000, Duration::from_secs(3));
        assert_eq!(media.effective_position_ms(0), 10_000 + LIMIT_MS);

        media.position_ms = 3_000;
        media.last_update = recent_before(Duration::from_secs(3));

        assert_eq!(media.effective_position_ms(0), 3_000 + LIMIT_MS);
    }

    #[test]
    fn fresh_sync_can_seek_forward_after_extrapolation_freezes() {
        let mut media = playing(10_000, Duration::from_secs(3));
        assert_eq!(media.effective_position_ms(0), 10_000 + LIMIT_MS);

        media.position_ms = 20_000;
        media.last_update = recent_before(Duration::from_secs(3));

        assert_eq!(media.effective_position_ms(0), 20_000 + LIMIT_MS);
    }

    #[test]
    fn stale_position_keeps_character_highlight_on_the_current_word() {
        let characters = vec![
            LyricCharacter {
                s: 11_000,
                e: 12_000,
                t: String::from("5"),
            },
            LyricCharacter {
                s: 12_000,
                e: 12_500,
                t: String::from("6"),
            },
            LyricCharacter {
                s: 12_500,
                e: 14_500,
                t: String::from("7"),
            },
            LyricCharacter {
                s: 14_500,
                e: 15_000,
                t: String::from("8"),
            },
        ];
        let media = playing(10_000, Duration::from_secs(3));

        assert_eq!(
            current_character_index(&characters, media.effective_position_ms(0)),
            Some(2)
        );
    }

    #[test]
    fn lyric_offsets_still_apply_and_clamp_at_zero() {
        let media = playing(10_000, Duration::from_secs(3));

        assert_eq!(media.effective_position_ms(500), 10_500 + LIMIT_MS);
        assert_eq!(media.effective_position_ms(-500), 9_500 + LIMIT_MS);
        assert_eq!(media.effective_position_ms(-13_000), 0);
    }

    #[test]
    fn pause_and_resume_use_the_latest_reported_baseline() {
        let mut media = playing(10_000, Duration::from_secs(3));
        assert_eq!(media.effective_position_ms(0), 10_000 + LIMIT_MS);

        media.is_playing = false;
        media.is_advancing = false;
        media.position_ms = 11_500;
        assert_eq!(media.effective_position_ms(0), 11_500);

        media.is_playing = true;
        media.is_advancing = true;
        media.last_update = recent_before(Duration::from_secs(3));
        assert_eq!(media.effective_position_ms(0), 11_500 + LIMIT_MS);
    }

    #[test]
    fn missing_lyrics_and_duration_still_return_their_existing_values() {
        let mut media = MediaInfo {
            duration_ms: 60_000,
            ..playing(10_000, Duration::from_secs(3))
        };

        assert_eq!(media.current_lyric(0), None);
        media.lyrics = Some(Arc::new(Vec::new()));
        assert_eq!(media.current_lyric(0), None);
        assert_eq!(media.effective_duration_ms(), 60_000);
    }
}
