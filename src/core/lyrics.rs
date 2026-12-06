use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value};

const MAX_COVER_IMAGE_BYTES: usize = 5 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct LyricCharacter {
    pub s: u64,
    pub e: u64,
    pub t: String,
}

#[derive(Clone, Default, Debug)]
pub struct LyricLine {
    pub time_ms: u64,
    pub text: String,
    pub characters: Option<Vec<LyricCharacter>>,
}

pub fn current_lyric_index(lyrics: &[LyricLine], current_pos: u64) -> Option<usize> {
    if lyrics.is_empty() {
        return None;
    }
    match lyrics.binary_search_by_key(&current_pos, |line| line.time_ms) {
        Ok(idx) => Some(idx),
        Err(idx) => idx.checked_sub(1),
    }
}

pub fn current_character_index(characters: &[LyricCharacter], current_pos: u64) -> Option<usize> {
    if characters.is_empty() {
        return None;
    }
    characters.iter().rposition(|c| current_pos >= c.s)
}

/// 逐字行是否已经唱完：字下标到达末字且已到末字结束时间。
/// 唱完后逐字数据仍然存在，循环滚动需要靠它而不是“无逐字数据”来判断。
pub fn lyric_characters_finished(
    characters: &[LyricCharacter],
    char_idx: usize,
    current_pos: u64,
) -> bool {
    let Some(last) = characters.last() else {
        return false;
    };
    char_idx + 1 >= characters.len() && current_pos >= last.e
}

pub fn filtered_lyric_text<F>(
    lyrics: &[LyricLine],
    current_idx: usize,
    title: &str,
    matcher: F,
) -> String
where
    F: Fn(&str) -> bool,
{
    if current_idx >= lyrics.len() {
        return title.to_string();
    }
    let current = lyrics[current_idx].text.trim();
    if !matcher(current) {
        return current.to_string();
    }
    lyrics[..current_idx]
        .iter()
        .rev()
        .map(|line| line.text.trim())
        .find(|text| !text.is_empty() && !matcher(text))
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| title.to_string())
}

/// 歌曲高潮位置标记：开始与结束点均可选，未提供的一侧不标记。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClimaxMarker {
    pub start_ms: Option<u64>,
    pub end_ms: Option<u64>,
}

#[derive(Clone, Default, Debug)]
pub struct MusicMetadata {
    pub track_id: Option<String>,
    pub title: String,
    pub artist: String,
    pub artists: Vec<String>,
    pub cover: Option<Arc<Vec<u8>>>,
    pub is_favorite: bool,
    pub play_mode: String,
    pub climax_marker: Option<ClimaxMarker>,
}

#[derive(Clone, Default, Debug)]
pub struct MusicData {
    pub metadata: MusicMetadata,
    pub lyrics: Arc<Vec<LyricLine>>,
}

fn parse_marker_position(marker: &Map<String, Value>, key: &str) -> Option<u64> {
    let value = marker.get(key)?.as_f64()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    Some(value.round() as u64)
}

/// 结束点必须大于开始点，否则按单点标记处理（与宿主进度条的绘制规则一致）。
fn parse_climax_marker(metadata: &Value) -> Option<ClimaxMarker> {
    let marker = metadata.get("Marker")?.as_object()?;
    let start_ms = parse_marker_position(marker, "position_start");
    let end_ms = parse_marker_position(marker, "position_end")
        .filter(|end_ms| start_ms.is_none_or(|start_ms| *end_ms > start_ms));
    if start_ms.is_none() && end_ms.is_none() {
        return None;
    }
    Some(ClimaxMarker { start_ms, end_ms })
}

pub fn parse_music_data_payload(payload: &Value) -> Option<MusicData> {
    let metadata = payload.get("Metadata")?;
    let title = metadata.get("title")?.as_str()?.trim().to_string();
    if title.is_empty() {
        return None;
    }

    let track_id = metadata
        .get("id")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let artist = metadata
        .get("artist")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let artists = metadata
        .get("artists")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let cover = metadata
        .get("cover_base64")
        .and_then(|v| v.as_str())
        .and_then(|cover_base64| match decode_cover_base64(cover_base64) {
            Ok(cover) => cover.map(Arc::new),
            Err(err) => {
                log::warn!("已忽略无效 MusicData 封面: {}", err);
                None
            }
        });
    let is_favorite = metadata
        .get("is_favorite")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let play_mode = metadata
        .get("play_mode")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| String::from("list"));

    let lyrics = payload
        .get("lyrics")?
        .as_array()?
        .iter()
        .filter_map(|line| {
            let text = line.get("text")?.as_str()?.trim().to_string();
            let time_ms = line.get("time_ms")?.as_f64()?;
            if !time_ms.is_finite() || time_ms < 0.0 {
                return None;
            }
            let characters = line
                .get("characters")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|c| {
                            let s = c.get("s")?.as_f64()?;
                            let e = c.get("e")?.as_f64()?;
                            let t = c.get("t")?.as_str()?.to_string();
                            if !s.is_finite() || s < 0.0 || !e.is_finite() || e < 0.0 {
                                return None;
                            }
                            Some(LyricCharacter {
                                s: s.round() as u64,
                                e: e.round() as u64,
                                t,
                            })
                        })
                        .collect::<Vec<_>>()
                })
                .filter(|chars: &Vec<LyricCharacter>| !chars.is_empty());
            Some(LyricLine {
                time_ms: time_ms.round() as u64,
                text,
                characters,
            })
        })
        .collect::<Vec<_>>();

    let mut lyrics: Vec<LyricLine> = lyrics;
    lyrics.sort_by_key(|line| line.time_ms);

    Some(MusicData {
        metadata: MusicMetadata {
            track_id,
            title,
            artist,
            artists,
            cover,
            is_favorite,
            play_mode,
            climax_marker: parse_climax_marker(metadata),
        },
        lyrics: Arc::new(lyrics),
    })
}

fn decode_cover_base64(input: &str) -> Result<Option<Vec<u8>>, &'static str> {
    if input.trim().is_empty() {
        return Ok(None);
    }
    if input.trim_start().starts_with("data:") || input.contains(',') {
        return Err("封面必须是纯 Base64，不应包含 data URL 前缀");
    }

    let max_base64_chars = MAX_COVER_IMAGE_BYTES.div_ceil(3) * 4 + 4;
    let mut cleaned = Vec::new();
    for byte in input.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        cleaned.push(byte);
        if cleaned.len() > max_base64_chars {
            return Err("封面 Base64 超过大小限制");
        }
    }

    if cleaned.is_empty() {
        return Ok(None);
    }

    let first_padding = cleaned.iter().position(|&byte| byte == b'=');
    let explicit_padding = if let Some(idx) = first_padding {
        if cleaned[idx..].iter().any(|&byte| byte != b'=') {
            return Err("封面 Base64 padding 位置非法");
        }
        let padding = cleaned.len() - idx;
        if padding > 2 || cleaned.len() % 4 != 0 {
            return Err("封面 Base64 padding 非法");
        }
        padding
    } else {
        0
    };

    for &byte in cleaned.iter().take(cleaned.len() - explicit_padding) {
        if !matches!(byte, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/') {
            return Err("封面 Base64 包含非法字符");
        }
    }

    let remainder = cleaned.len() % 4;
    if explicit_padding == 0 && remainder == 1 {
        return Err("封面 Base64 长度非法");
    }
    let implicit_padding = if explicit_padding == 0 {
        match remainder {
            0 => 0,
            2 => 2,
            3 => 1,
            _ => return Err("封面 Base64 长度非法"),
        }
    } else {
        0
    };
    let total_padding = explicit_padding + implicit_padding;
    let padded_len = cleaned.len() + implicit_padding;
    let output_len = padded_len / 4 * 3 - total_padding;
    if output_len > MAX_COVER_IMAGE_BYTES {
        return Err("封面图片超过大小限制");
    }

    cleaned.resize(cleaned.len() + implicit_padding, b'=');

    let output = STANDARD
        .decode(&cleaned)
        .map_err(|_| "封面 Base64 包含非法字符")?;
    if output.len() != output_len {
        return Err("封面 Base64 padding 非法");
    }
    Ok(Some(output))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_music_data_payload_accepts_new_shape() {
        let payload = json!({
            "Metadata": {
                "id": "123456",
                "title": " 歌曲名 ",
                "artist": "歌手 A、歌手 B",
                "artists": ["歌手 A", "", " 歌手 B "],
                "cover_base64": "AQIDBA==",
                "is_favorite": true
            },
            "lyrics": [
                { "time_ms": 15620, "text": "第二句歌词" },
                { "time_ms": 3430, "text": "第一句歌词" }
            ]
        });

        let music_data = parse_music_data_payload(&payload).expect("应能解析 MusicData");
        assert_eq!(music_data.metadata.track_id.as_deref(), Some("123456"));
        assert_eq!(music_data.metadata.title, "歌曲名");
        assert_eq!(music_data.metadata.artist, "歌手 A、歌手 B");
        assert_eq!(music_data.metadata.artists, vec!["歌手 A", "歌手 B"]);
        assert!(music_data.metadata.is_favorite);
        assert_eq!(
            music_data.metadata.cover.as_deref().map(Vec::as_slice),
            Some(&[1, 2, 3, 4][..])
        );
        assert_eq!(music_data.lyrics[0].time_ms, 3430);
        assert_eq!(music_data.lyrics[0].characters, None);
        assert_eq!(music_data.lyrics[1].time_ms, 15620);
    }

    #[test]
    fn parse_music_data_payload_with_characters() {
        let payload = json!({
            "Metadata": { "title": "歌曲名", "cover_base64": "" },
            "lyrics": [
                {
                    "time_ms": 3430,
                    "text": "第一句歌词",
                    "characters": [
                        { "s": 3430, "e": 3550, "t": "第" },
                        { "s": 3550, "e": 3670, "t": "一" },
                        { "s": 3670, "e": 3790, "t": "句" }
                    ]
                },
                {
                    "time_ms": 15620,
                    "text": "第二句歌词"
                }
            ]
        });

        let music_data = parse_music_data_payload(&payload).expect("应能解析带逐字的 MusicData");
        let line0 = &music_data.lyrics[0];
        let chars = line0.characters.as_ref().expect("应有逐字数据");
        assert_eq!(chars.len(), 3);
        assert_eq!(chars[0].s, 3430);
        assert_eq!(chars[0].e, 3550);
        assert_eq!(chars[0].t, "第");
        assert_eq!(chars[2].t, "句");
        assert!(music_data.lyrics[1].characters.is_none());
    }

    #[test]
    fn parse_music_data_payload_accepts_empty_lyrics() {
        let payload = json!({
            "Metadata": { "title": "歌曲名", "cover_base64": "" },
            "lyrics": []
        });

        let music_data = parse_music_data_payload(&payload).expect("空歌词 MusicData 应被接受");
        assert_eq!(music_data.metadata.title, "歌曲名");
        assert!(!music_data.metadata.is_favorite);
        assert!(music_data.lyrics.is_empty());
    }

    #[test]
    fn parse_music_data_payload_rejects_track_field() {
        let payload = json!({
            "track": { "title": "旧字段" },
            "lyrics": [{ "time_ms": 0, "text": "歌词" }]
        });

        assert!(parse_music_data_payload(&payload).is_none());
    }

    #[test]
    fn parse_music_data_payload_reads_climax_marker() {
        let payload = json!({
            "Metadata": {
                "title": "歌曲名",
                "Marker": { "position_start": 3430, "position_end": 15620 }
            },
            "lyrics": []
        });

        let music_data = parse_music_data_payload(&payload).expect("应能解析 MusicData");
        assert_eq!(
            music_data.metadata.climax_marker,
            Some(ClimaxMarker {
                start_ms: Some(3430),
                end_ms: Some(15620),
            })
        );
    }

    #[test]
    fn parse_music_data_payload_accepts_single_point_climax_marker() {
        let cases = [
            (json!({ "position_start": 60000 }), Some(60000), None),
            (json!({ "position_end": 60000 }), None, Some(60000)),
            // 结束点不大于开始点：视为未提供结束点
            (
                json!({ "position_start": 60000, "position_end": 60000 }),
                Some(60000),
                None,
            ),
            (
                json!({ "position_start": 60000, "position_end": 30000 }),
                Some(60000),
                None,
            ),
            (json!({ "position_start": 3430.6 }), Some(3431), None),
        ];

        for (marker, start_ms, end_ms) in cases {
            let payload =
                json!({ "Metadata": { "title": "歌曲名", "Marker": marker }, "lyrics": [] });
            let music_data = parse_music_data_payload(&payload).expect("应能解析 MusicData");
            assert_eq!(
                music_data.metadata.climax_marker,
                Some(ClimaxMarker { start_ms, end_ms }),
                "Marker = {marker}"
            );
        }
    }

    #[test]
    fn parse_music_data_payload_treats_unusable_climax_marker_as_absent() {
        let payload = json!({
            "Metadata": { "title": "歌曲名" },
            "lyrics": []
        });
        let music_data = parse_music_data_payload(&payload).expect("应能解析 MusicData");
        assert_eq!(music_data.metadata.climax_marker, None);

        for marker in [
            json!({}),
            json!(null),
            json!([{ "position_start": 3430 }]),
            json!({ "position_start": -1, "position_end": "15620" }),
            json!("60000"),
        ] {
            let payload =
                json!({ "Metadata": { "title": "歌曲名", "Marker": marker }, "lyrics": [] });
            let music_data =
                parse_music_data_payload(&payload).expect("非法 Marker 不应影响 MusicData");
            assert_eq!(music_data.metadata.climax_marker, None, "Marker = {marker}");
        }
    }

    #[test]
    fn parse_music_data_payload_ignores_invalid_cover_but_keeps_lyrics() {
        let payload = json!({
            "Metadata": {
                "title": "歌曲名",
                "cover_base64": "非法 base64"
            },
            "lyrics": [{ "time_ms": 0, "text": "歌词" }]
        });

        let music_data = parse_music_data_payload(&payload).expect("非法封面不应影响歌词");
        assert!(music_data.metadata.cover.is_none());
        assert_eq!(music_data.lyrics.len(), 1);
    }

    #[test]
    fn decode_cover_base64_rejects_data_url_prefix() {
        assert!(decode_cover_base64("data:image/png;base64,AQID").is_err());
    }

    #[test]
    fn decode_cover_base64_rejects_oversized_input() {
        let input = "A".repeat(MAX_COVER_IMAGE_BYTES.div_ceil(3) * 4 + 8);
        assert!(decode_cover_base64(&input).is_err());
    }

    #[test]
    fn lyric_characters_finished_requires_last_char_end() {
        let characters = vec![
            LyricCharacter {
                s: 1000,
                e: 1200,
                t: "一".into(),
            },
            LyricCharacter {
                s: 1200,
                e: 1400,
                t: "句".into(),
            },
        ];
        assert!(!lyric_characters_finished(&characters, 0, 1300));
        assert!(!lyric_characters_finished(&characters, 1, 1399));
        assert!(lyric_characters_finished(&characters, 1, 1400));
        assert!(!lyric_characters_finished(&[], 0, 1400));
    }
}
