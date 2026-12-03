//! 各家服务器统一后的数据模型。
//!
//! 地址都是字符串，时间都是秒（日期从 1970 年起算），各平台自己转成本地类型。

use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum ServerKind {
    Jellyfin,
    Emby,
    Plex,
    Fnos,
}

impl ServerKind {
    pub(crate) fn display_name(self) -> &'static str {
        match self {
            ServerKind::Jellyfin => "Jellyfin",
            ServerKind::Emby => "Emby",
            ServerKind::Plex => "Plex",
            ServerKind::Fnos => "飞牛影视",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum MediaKind {
    Movie,
    Series,
    Season,
    Episode,
    Collection,
    Folder,
    Video,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum LibraryKind {
    Movies,
    TvShows,
    Collections,
    Mixed,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct MediaLibrary {
    pub id: String,
    pub name: String,
    pub kind: LibraryKind,
    pub image_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct MediaPerson {
    pub id: String,
    pub name: String,
    pub role: Option<String>,
    pub image_url: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum StreamKind {
    Video,
    Audio,
    Subtitle,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct MediaStream {
    pub index: i64,
    pub kind: StreamKind,
    pub codec: Option<String>,
    pub language: Option<String>,
    pub title: Option<String>,
    pub is_default: bool,
    pub is_forced: bool,
    pub is_external: bool,
    /// 外挂字幕的下载地址（已带鉴权参数）
    pub delivery_url: Option<String>,
    pub channels: Option<i64>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub bit_rate: Option<i64>,
    /// SDR / HDR10 / HLG / DOVI 等
    pub video_range: Option<String>,
    pub profile: Option<String>,
    pub level: Option<i64>,
    pub aspect_ratio: Option<String>,
    pub is_interlaced: Option<bool>,
    pub frame_rate: Option<f64>,
    pub bit_depth: Option<i64>,
    pub pixel_format: Option<String>,
    pub ref_frames: Option<i64>,
    pub sample_rate: Option<i64>,
    pub channel_layout: Option<String>,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct MediaSource {
    pub id: String,
    pub name: String,
    pub container: Option<String>,
    pub size: Option<i64>,
    pub bitrate: Option<i64>,
    pub path: Option<String>,
    pub streams: Vec<MediaStream>,
    /// 直连播放地址（已带鉴权参数）
    pub direct_url: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, uniffi::Record)]
pub struct UserState {
    pub is_played: bool,
    pub is_favorite: bool,
    pub playback_position: f64,
    pub play_count: i64,
    pub unplayed_count: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct MediaItem {
    pub id: String,
    pub kind: MediaKind,
    pub name: String,
    pub original_title: Option<String>,
    pub overview: Option<String>,
    pub tagline: Option<String>,
    pub year: Option<i64>,
    pub premiere_date: Option<f64>,
    pub runtime: Option<f64>,
    pub community_rating: Option<f64>,
    pub critic_rating: Option<f64>,
    pub official_rating: Option<String>,
    pub genres: Vec<String>,
    pub studios: Vec<String>,
    pub people: Vec<MediaPerson>,
    pub poster_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub thumb_url: Option<String>,
    pub logo_url: Option<String>,
    pub series_id: Option<String>,
    pub series_name: Option<String>,
    pub season_id: Option<String>,
    pub season_number: Option<i64>,
    pub episode_number: Option<i64>,
    pub child_count: Option<i64>,
    pub user_state: UserState,
    pub media_sources: Vec<MediaSource>,
    /// 键是小写的来源名：tmdb、imdb、tvdb
    pub provider_ids: HashMap<String, String>,
    pub date_added: Option<f64>,
    pub end_date: Option<f64>,
    /// 剧集连载状态，服务器原值（Continuing / Ended）
    pub series_status: Option<String>,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct PagedItems {
    pub items: Vec<MediaItem>,
    /// 服务器没给总数时：这一页为空是 0，否则是 -1
    pub total: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum SortOption {
    Name,
    DateAdded,
    PremiereDate,
    Rating,
    Runtime,
    Random,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum FilterOption {
    All,
    Unplayed,
    Played,
    Resumable,
    Favorites,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct LibraryQuery {
    pub sort: SortOption,
    pub ascending: bool,
    pub filter: FilterOption,
    pub genre: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum SegmentKind {
    Intro,
    Recap,
    Commercial,
    Credits,
    Preview,
}

impl SegmentKind {
    pub(crate) fn from_server(raw: &str) -> Option<Self> {
        match raw.to_lowercase().as_str() {
            "intro" | "opening" => Some(Self::Intro),
            "recap" | "previously" => Some(Self::Recap),
            "commercial" | "advertisement" | "ad" => Some(Self::Commercial),
            "outro" | "credits" | "ending" | "endcredits" => Some(Self::Credits),
            "preview" => Some(Self::Preview),
            _ => None,
        }
    }

    pub(crate) fn slug(self) -> &'static str {
        match self {
            Self::Intro => "intro",
            Self::Recap => "recap",
            Self::Commercial => "commercial",
            Self::Credits => "credits",
            Self::Preview => "preview",
        }
    }
}

/// 服务器标记的一段可跳过内容，时间单位为秒
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct MediaSegment {
    pub id: String,
    pub kind: SegmentKind,
    pub start: f64,
    pub end: f64,
}

/// 丢掉过短或长得不像标记的区间，按开始时间排好
pub(crate) fn sanitized(mut segments: Vec<MediaSegment>) -> Vec<MediaSegment> {
    segments.retain(|segment| {
        let length = segment.end - segment.start;
        segment.start >= 0.0 && length >= 1.0 && length <= 20.0 * 60.0
    });
    segments.sort_by(|left, right| left.start.total_cmp(&right.start));
    segments
}

/// 播放进度上报
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct PlaybackReport {
    pub item_id: String,
    pub media_source_id: Option<String>,
    pub play_session_id: String,
    pub position: f64,
    pub duration: f64,
    pub is_paused: bool,
    pub is_transcoding: bool,
}

/// 本机的客户端信息，登录和上报时告诉服务器
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct DeviceInfo {
    pub client_name: String,
    pub device_name: String,
    pub device_id: String,
    pub version: String,
    /// iPhone、iPad、Mac
    pub model: String,
    /// 报给 Plex 的平台名
    pub platform: String,
    pub system_version: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_are_filtered_and_sorted() {
        let segment = |id: &str, start: f64, end: f64| MediaSegment { id: id.into(), kind: SegmentKind::Intro, start, end };
        let result = sanitized(vec![
            segment("late", 100.0, 160.0),
            segment("short", 5.0, 5.5),
            segment("long", 0.0, 1300.0),
            segment("negative", -1.0, 30.0),
            segment("early", 10.0, 40.0),
        ]);
        assert_eq!(result.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(), ["early", "late"]);
    }

    #[test]
    fn server_segment_names() {
        assert_eq!(SegmentKind::from_server("Outro"), Some(SegmentKind::Credits));
        assert_eq!(SegmentKind::from_server("INTRO"), Some(SegmentKind::Intro));
        assert_eq!(SegmentKind::from_server("chapter"), None);
    }
}
