//! Plex 媒体服务器，以及 plex.tv 的登录流程。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures_util::future::join_all;
use serde_json::Value;

use crate::client::ClientConfig;
use crate::dates::parse_date;
use crate::http::{absolute, checked, encode_query, fetch_json, merged, missing, parse_json, query, relative, request, ApiError, HttpTransport, Query, ServerConnection};
use crate::json::{as_int, field, flag, int, list, number, text};
use crate::models::*;
use crate::request_auth::scoped_url;

/// 每个请求都带的客户端标识
#[uniffi::export]
pub fn plex_client_headers(device: DeviceInfo) -> HashMap<String, String> {
    HashMap::from([
        ("Accept".to_string(), "application/json".to_string()),
        ("X-Plex-Product".to_string(), device.client_name),
        ("X-Plex-Version".to_string(), device.version),
        ("X-Plex-Client-Identifier".to_string(), device.device_id),
        ("X-Plex-Device".to_string(), device.model),
        ("X-Plex-Device-Name".to_string(), device.device_name),
        ("X-Plex-Platform".to_string(), device.platform),
        ("X-Plex-Platform-Version".to_string(), device.system_version),
    ])
}

fn signed_headers(device: &DeviceInfo, token: Option<&str>) -> HashMap<String, String> {
    let mut headers = plex_client_headers(device.clone());
    if let Some(token) = token {
        headers.insert("X-Plex-Token".to_string(), token.to_string());
    }
    headers
}

// plex.tv 登录（PIN 流程）

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct PlexPin {
    pub id: i64,
    pub code: String,
    pub auth_token: Option<String>,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct PlexConnection {
    pub uri: String,
    pub local: bool,
    pub relay: bool,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct PlexResource {
    pub name: String,
    pub provides: String,
    pub client_identifier: String,
    pub access_token: Option<String>,
    pub connections: Vec<PlexConnection>,
}

fn pin(value: &Value) -> Result<PlexPin, ApiError> {
    Ok(PlexPin {
        id: value.get("id").and_then(as_int).ok_or_else(|| missing("id"))?,
        code: value.get("code").and_then(Value::as_str).ok_or_else(|| missing("code"))?.to_string(),
        auth_token: value.get("authToken").and_then(Value::as_str).map(str::to_string),
    })
}

#[uniffi::export]
pub async fn plex_create_pin(transport: Arc<dyn HttpTransport>, device: DeviceInfo) -> Result<PlexPin, ApiError> {
    let call = request("POST", "https://plex.tv/api/v2/pins?strong=true".to_string(), plex_client_headers(device), None);
    pin(&fetch_json(&transport, call).await?)
}

/// 用户在网页上登录后，这里返回令牌；还没登录时返回 None
#[uniffi::export]
pub async fn plex_check_pin(transport: Arc<dyn HttpTransport>, device: DeviceInfo, pin_id: i64) -> Result<Option<String>, ApiError> {
    let call = request("GET", format!("https://plex.tv/api/v2/pins/{pin_id}"), plex_client_headers(device), None);
    Ok(pin(&fetch_json(&transport, call).await?)?.auth_token)
}

/// 让用户在浏览器里打开的登录页
#[uniffi::export]
pub fn plex_auth_url(device: DeviceInfo, code: String, forward_url: String) -> String {
    let fragment = [
        ("clientID", device.device_id.as_str()),
        ("code", code.as_str()),
        ("forwardUrl", forward_url.as_str()),
        ("context[device][product]", device.client_name.as_str()),
    ]
    .map(|(name, value)| encode_query(&query([(name, value)])))
    .join("&");
    format!("https://app.plex.tv/auth#?{fragment}")
}

#[uniffi::export]
pub async fn plex_username(transport: Arc<dyn HttpTransport>, device: DeviceInfo, token: String) -> Option<String> {
    let call = request("GET", "https://plex.tv/api/v2/user".to_string(), signed_headers(&device, Some(&token)), None);
    fetch_json(&transport, call).await.ok()?.get("username")?.as_str().map(str::to_string)
}

/// 这个账号下的媒体服务器，连同它们的局域网、远程和中继地址
#[uniffi::export]
pub async fn plex_servers(transport: Arc<dyn HttpTransport>, device: DeviceInfo, token: String) -> Result<Vec<PlexResource>, ApiError> {
    let url = "https://clients.plex.tv/api/v2/resources?includeHttps=1&includeRelay=1".to_string();
    let result = fetch_json(&transport, request("GET", url, signed_headers(&device, Some(&token)), None)).await?;
    let resources = result.as_array().ok_or_else(|| missing("设备列表"))?;
    Ok(resources
        .iter()
        .filter_map(|resource| {
            let read = |key: &str| resource.get(key).and_then(Value::as_str).map(str::to_string);
            let provides = read("provides")?;
            if !provides.contains("server") {
                return None;
            }
            let connections = resource
                .get("connections")
                .and_then(Value::as_array)
                .map(|connections| {
                    connections
                        .iter()
                        .filter_map(|connection| {
                            Some(PlexConnection {
                                uri: connection.get("uri")?.as_str()?.to_string(),
                                local: connection.get("local").and_then(Value::as_bool).unwrap_or(false),
                                relay: connection.get("relay").and_then(Value::as_bool).unwrap_or(false),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(PlexResource {
                name: read("name")?,
                provides,
                client_identifier: read("clientIdentifier")?,
                access_token: read("accessToken"),
                connections,
            })
        })
        .collect())
}

/// 同时测试服务器的各个地址，返回能用的里面最优先的（局域网直连在前，中继最后）
#[uniffi::export]
pub async fn plex_best_connection(transport: Arc<dyn HttpTransport>, device: DeviceInfo, resource: PlexResource) -> Option<String> {
    let rank = |connection: &PlexConnection| if connection.relay { 2 } else if connection.local { 0 } else { 1 };
    let mut ordered = resource.connections.clone();
    ordered.sort_by_key(rank);
    let headers = signed_headers(&device, resource.access_token.as_deref());
    let checks = ordered.iter().map(|connection| {
        let mut call = request("GET", absolute(&connection.uri, "/identity", &Query::new()), headers.clone(), None);
        call.timeout = Some(6.0);
        let transport = transport.clone();
        async move { transport.send(call).await.map_err(ApiError::from).and_then(checked).is_ok() }
    });
    let reachable = join_all(checks).await;
    ordered.into_iter().zip(reachable).find(|(_, ok)| *ok).map(|(connection, _)| connection.uri)
}

// 服务器

pub(crate) struct Plex {
    pub config: ClientConfig,
    pub connection: Arc<dyn ServerConnection>,
    /// 资料库 → 类型名 → 筛选时要用的键
    pub genre_keys: Mutex<HashMap<String, HashMap<String, String>>>,
}

impl Plex {
    fn token(&self) -> Option<&str> {
        self.config.token.as_deref()
    }

    pub fn headers(&self) -> HashMap<String, String> {
        signed_headers(&self.config.device, self.token())
    }

    async fn container(&self, path: &str, query: Query) -> Result<Value, ApiError> {
        let call = request("GET", relative(path, &query), self.headers(), None);
        let mut result = parse_json(&checked(self.connection.send(call).await?)?)?;
        match result.get_mut("MediaContainer") {
            Some(container) if container.is_object() => Ok(container.take()),
            _ => Err(missing("MediaContainer")),
        }
    }

    async fn metadata(&self, path: &str, query: Query) -> Result<Vec<MediaItem>, ApiError> {
        let container = self.container(path, merged(query, crate::http::query([("includeGuids", "1")]))).await?;
        Ok(self.map_all(&container))
    }

    fn map_all(&self, container: &Value) -> Vec<MediaItem> {
        let base = self.connection.base_url();
        list(container, "Metadata").iter().filter_map(|metadata| self.map(metadata, &base)).collect()
    }

    // 浏览

    pub async fn libraries(&self) -> Result<Vec<MediaLibrary>, ApiError> {
        let result = self.container("/library/sections", Query::new()).await?;
        let base = self.connection.base_url();
        Ok(list(&result, "Directory")
            .iter()
            .filter_map(|directory| {
                let kind = match text(directory, "type").as_deref() {
                    Some("movie") => LibraryKind::Movies,
                    Some("show") => LibraryKind::TvShows,
                    _ => return None,
                };
                let art = text(directory, "art").or_else(|| text(directory, "thumb"));
                Some(MediaLibrary {
                    id: text(directory, "key")?,
                    name: text(directory, "title").unwrap_or_default(),
                    kind,
                    image_url: self.image(&base, art.as_deref(), 800, 450),
                })
            })
            .collect())
    }

    pub async fn resume_items(&self, limit: i64) -> Result<Vec<MediaItem>, ApiError> {
        let items = self.metadata("/hubs/continueWatching/items", query([("X-Plex-Container-Size", &limit.to_string())])).await?;
        Ok(items.into_iter().filter(|item| item.user_state.playback_position > 0.0).collect())
    }

    pub async fn next_up(&self, limit: i64) -> Result<Vec<MediaItem>, ApiError> {
        let items = self.metadata("/library/onDeck", query([("X-Plex-Container-Size", &limit.to_string())])).await?;
        Ok(items.into_iter().filter(|item| item.kind == MediaKind::Episode && item.user_state.playback_position == 0.0).collect())
    }

    pub async fn latest(&self, library_id: &str, limit: i64) -> Result<Vec<MediaItem>, ApiError> {
        let path = format!("/library/sections/{library_id}/recentlyAdded");
        self.metadata(&path, query([("X-Plex-Container-Size", &limit.to_string())])).await
    }

    pub async fn items(&self, parent_id: &str, kind: LibraryKind, options: &LibraryQuery, start: i64, limit: i64) -> Result<PagedItems, ApiError> {
        let is_section = !parent_id.starts_with('/');
        let direction = if options.ascending { "" } else { ":desc" };
        let mut params = query([
            ("X-Plex-Container-Start", start.to_string().as_str()),
            ("X-Plex-Container-Size", limit.to_string().as_str()),
            ("includeGuids", "1"),
        ]);
        let mut set = |name: &str, value: &str| params.insert(name.to_string(), value.to_string());
        let sort = match options.sort {
            SortOption::Name => format!("titleSort{direction}"),
            SortOption::DateAdded => format!("addedAt{direction}"),
            SortOption::PremiereDate => format!("originallyAvailableAt{direction}"),
            SortOption::Rating => format!("audienceRating{direction}"),
            SortOption::Runtime => format!("duration{direction}"),
            SortOption::Random => "random".to_string(),
        };
        set("sort", &sort);
        if is_section {
            let shows = kind == LibraryKind::TvShows;
            let unwatched = if shows { "unwatchedLeaves" } else { "unwatched" };
            set("type", if shows { "2" } else { "1" });
            match options.filter {
                FilterOption::Unplayed => set(unwatched, "1"),
                FilterOption::Played => set(unwatched, "0"),
                FilterOption::Resumable => set("inProgress", "1"),
                FilterOption::Favorites => set("favorite", "1"),
                FilterOption::All => None,
            };
            if let Some(genre) = &options.genre {
                let key = self.genre_keys.lock().unwrap().get(parent_id).and_then(|keys| keys.get(genre)).cloned();
                set("genre", key.as_deref().unwrap_or(genre));
            }
        }
        let path = if is_section { format!("/library/sections/{parent_id}/all") } else { parent_id.to_string() };
        let result = self.container(&path, params).await?;
        let items = self.map_all(&result);
        let total = int(&result, "totalSize").unwrap_or(if items.is_empty() { 0 } else { -1 });
        Ok(PagedItems { items, total })
    }

    pub async fn genres(&self, parent_id: &str) -> Result<Vec<String>, ApiError> {
        if parent_id.starts_with('/') {
            return Ok(Vec::new());
        }
        let result = self.container(&format!("/library/sections/{parent_id}/genre"), Query::new()).await?;
        let mut keys = HashMap::new();
        let mut names = Vec::new();
        for directory in list(&result, "Directory") {
            let (Some(title), Some(key)) = (text(directory, "title"), text(directory, "key")) else { continue };
            keys.insert(title.clone(), key);
            names.push(title);
        }
        self.genre_keys.lock().unwrap().insert(parent_id.to_string(), keys);
        Ok(names)
    }

    pub async fn item(&self, id: &str) -> Result<MediaItem, ApiError> {
        let items = self.metadata(&format!("/library/metadata/{id}"), Query::new()).await?;
        items.into_iter().next().ok_or(ApiError::NotFound)
    }

    pub async fn seasons(&self, series_id: &str) -> Result<Vec<MediaItem>, ApiError> {
        let items = self.metadata(&format!("/library/metadata/{series_id}/children"), Query::new()).await?;
        Ok(items.into_iter().filter(|item| item.kind == MediaKind::Season).collect())
    }

    pub async fn episodes(&self, series_id: &str) -> Result<Vec<MediaItem>, ApiError> {
        self.metadata(&format!("/library/metadata/{series_id}/allLeaves"), Query::new()).await
    }

    pub async fn similar(&self, item_id: &str, limit: i64) -> Result<Vec<MediaItem>, ApiError> {
        self.metadata(&format!("/library/metadata/{item_id}/similar"), query([("count", &limit.to_string())])).await
    }

    pub async fn favorites(&self) -> Result<Vec<MediaItem>, ApiError> {
        let mut items = Vec::new();
        for library in self.libraries().await? {
            let kind = if library.kind == LibraryKind::TvShows { "2" } else { "1" };
            let path = format!("/library/sections/{}/all", library.id);
            items.extend(self.metadata(&path, query([("favorite", "1"), ("type", kind)])).await.unwrap_or_default());
        }
        Ok(items)
    }

    pub async fn segments(&self, item_id: &str) -> Vec<MediaSegment> {
        let Ok(result) = self.container(&format!("/library/metadata/{item_id}"), query([("includeMarkers", "1")])).await else {
            return Vec::new();
        };
        let Some(markers) = list(&result, "Metadata").first().and_then(|metadata| metadata.get("Marker")) else {
            return Vec::new();
        };
        // Plex 有时把单个 Marker 放成对象，有时放成数组
        let markers = match markers {
            Value::Array(many) => many.iter().collect::<Vec<_>>(),
            one @ Value::Object(_) => vec![one],
            _ => Vec::new(),
        };
        let mapped = markers
            .into_iter()
            .filter_map(|marker| {
                let raw = text(marker, "type")?;
                let kind = SegmentKind::from_server(&raw)?;
                let start = int(marker, "startTimeOffset")?;
                let end = int(marker, "endTimeOffset")?;
                Some(MediaSegment {
                    id: int(marker, "id").map(|id| id.to_string()).unwrap_or_else(|| format!("{raw}-{start}")),
                    kind,
                    start: start as f64 / 1000.0,
                    end: end as f64 / 1000.0,
                })
            })
            .collect();
        sanitized(mapped)
    }

    pub async fn search(&self, term: &str, limit: i64) -> Result<Vec<MediaItem>, ApiError> {
        let params = query([
            ("query", term),
            ("limit", &limit.to_string()),
            ("includeGuids", "1"),
            // 不要把 Plex 在线资料和“你可能还喜欢”混进片库搜索
            ("includeExternalMedia", "0"),
            ("includeCollections", "1"),
        ]);
        let result = self.container("/hubs/search", params).await?;
        Ok(list(&result, "Hub")
            .iter()
            .filter(|hub| {
                let kind = text(hub, "type").unwrap_or_default();
                if !["movie", "show", "episode", "collection"].contains(&kind.as_str()) {
                    return false;
                }
                let label = text(hub, "title").or_else(|| text(hub, "hubIdentifier")).unwrap_or_default().to_lowercase();
                !label.contains("discover") && !label.contains("recommend") && !label.contains("推荐")
            })
            .flat_map(|hub| self.map_all(hub))
            .collect())
    }

    async fn call(&self, method: &str, path: &str, query: Query, extra: Option<(&str, &str)>) -> Result<(), ApiError> {
        let mut headers = self.headers();
        if let Some((name, value)) = extra {
            headers.insert(name.to_string(), value.to_string());
        }
        checked(self.connection.send(request(method, relative(path, &query), headers, None)).await?).map(|_| ())
    }

    pub async fn set_played(&self, played: bool, item_id: &str) -> Result<(), ApiError> {
        let path = if played { "/:/scrobble" } else { "/:/unscrobble" };
        self.call("GET", path, query([("identifier", "com.plexapp.plugins.library"), ("key", item_id)]), None).await
    }

    pub async fn set_favorite(&self, favorite: bool, item_id: &str) -> Result<(), ApiError> {
        let path = format!("/library/metadata/{item_id}");
        self.call("PUT", &path, query([("favorite", if favorite { "1" } else { "0" })]), None).await
    }

    // 播放

    pub fn hls_url(&self, item_id: &str, source_id: &str, play_session_id: &str) -> Option<String> {
        let device = &self.config.device;
        let mut params = query([
            ("path", format!("/library/metadata/{item_id}").as_str()),
            ("mediaIndex", media_index(source_id).as_str()),
            ("partIndex", "0"),
            ("protocol", "hls"),
            ("fastSeek", "1"),
            ("directPlay", "0"),
            ("directStream", "1"),
            ("directStreamAudio", "1"),
            ("subtitles", "auto"),
            ("copyts", "1"),
            ("session", play_session_id),
            ("X-Plex-Session-Identifier", play_session_id),
            ("X-Plex-Client-Identifier", &device.device_id),
            ("X-Plex-Product", &device.client_name),
            ("X-Plex-Platform", &device.platform),
            (
                "X-Plex-Client-Profile-Extra",
                "add-transcode-target(type=videoProfile&context=streaming&protocol=hls&container=mpegts&videoCodec=h264,hevc&audioCodec=aac,ac3,eac3)",
            ),
        ]);
        if let Some(token) = self.token() {
            params.insert("X-Plex-Token".to_string(), token.to_string());
        }
        Some(absolute(&self.connection.base_url(), "/video/:/transcode/universal/start.m3u8", &params))
    }

    pub async fn timeline(&self, report: &PlaybackReport, state: &str) {
        let position = ((report.position * 1000.0) as i64).to_string();
        let params = query([
            ("ratingKey", report.item_id.as_str()),
            ("key", format!("/library/metadata/{}", report.item_id).as_str()),
            ("state", state),
            ("time", &position),
            ("duration", &((report.duration * 1000.0) as i64).to_string()),
            ("playbackTime", &position),
        ]);
        let _ = self.call("GET", "/:/timeline", params, Some(("X-Plex-Session-Identifier", &report.play_session_id))).await;
    }

    // 映射

    fn image(&self, base: &str, path: Option<&str>, width: i64, height: i64) -> Option<String> {
        let path = path.filter(|path| !path.is_empty())?;
        if path.starts_with("http") {
            return Some(scoped_url(path.to_string(), self.config.server_id.clone()));
        }
        let mut params = query([
            ("url", path),
            ("width", &width.to_string()),
            ("height", &height.to_string()),
            ("minSize", "1"),
            ("upscale", "1"),
        ]);
        if let Some(token) = self.token() {
            params.insert("X-Plex-Token".to_string(), token.to_string());
        }
        Some(scoped_url(absolute(base, "/photo/:/transcode", &params), self.config.server_id.clone()))
    }

    fn map(&self, m: &Value, base: &str) -> Option<MediaItem> {
        let id = text(m, "ratingKey")?;
        let kind = match text(m, "type").as_deref() {
            Some("movie") => MediaKind::Movie,
            Some("show") => MediaKind::Series,
            Some("season") => MediaKind::Season,
            Some("episode") => MediaKind::Episode,
            Some("collection") => MediaKind::Collection,
            Some("clip") => MediaKind::Video,
            _ => MediaKind::Other,
        };
        let own = |key: &str| text(m, key);
        let is_episode = kind == MediaKind::Episode;
        let is_season = kind == MediaKind::Season;

        let mut provider_ids = HashMap::new();
        for guid in list(m, "Guid") {
            if let Some((source, value)) = text(guid, "id").as_deref().and_then(|id| id.split_once("://")) {
                if !value.contains("://") {
                    provider_ids.insert(source.to_string(), value.to_string());
                }
            }
        }

        let poster = match kind {
            MediaKind::Episode => self.image(base, own("grandparentThumb").or_else(|| own("parentThumb")).as_deref(), 400, 600),
            MediaKind::Season => self.image(base, own("thumb").or_else(|| own("parentThumb")).as_deref(), 400, 600),
            _ => self.image(base, own("thumb").as_deref(), 400, 600),
        };
        let backdrop = self.image(base, own("art").or_else(|| own("grandparentArt")).as_deref(), 1600, 900);
        let thumb = if is_episode { self.image(base, own("thumb").as_deref(), 800, 450).or(backdrop.clone()) } else { backdrop.clone() };
        let logo_path = list(m, "Image").iter().find(|image| text(image, "type").as_deref() == Some("clearLogo")).and_then(|image| text(image, "url"));
        let logo = self.image(base, logo_path.as_deref(), 800, 300);

        let view_count = int(m, "viewCount").unwrap_or(0);
        let mut user_state = UserState {
            playback_position: int(m, "viewOffset").unwrap_or(0) as f64 / 1000.0,
            play_count: view_count,
            is_played: view_count > 0,
            ..UserState::default()
        };
        if let Some(leaves) = int(m, "leafCount").filter(|_| kind == MediaKind::Series || is_season) {
            let viewed = int(m, "viewedLeafCount").unwrap_or(0);
            user_state.unplayed_count = Some((leaves - viewed).max(0));
            user_state.is_played = leaves > 0 && viewed >= leaves;
        }
        user_state.is_favorite = field(m, "userState")
            .and_then(|state| state.get("favorite"))
            .or_else(|| m.get("favorite"))
            .is_some_and(truthy);

        let media_sources = list(m, "Media")
            .iter()
            .enumerate()
            .filter_map(|(index, media)| self.map_source(index, media, base))
            .collect();

        let rating = number(m, "rating");
        Some(MediaItem {
            kind,
            name: own("title").unwrap_or_default(),
            original_title: own("originalTitle"),
            overview: own("summary"),
            tagline: own("tagline"),
            year: int(m, "year").or_else(|| int(m, "parentYear")),
            premiere_date: parse_date(own("originallyAvailableAt")),
            runtime: int(m, "duration").map(|duration| duration as f64 / 1000.0),
            community_rating: number(m, "audienceRating").or(rating),
            critic_rating: rating.map(|rating| rating * 10.0),
            official_rating: own("contentRating"),
            genres: list(m, "Genre").iter().filter_map(|genre| text(genre, "tag")).collect(),
            studios: own("studio").into_iter().collect(),
            people: list(m, "Role")
                .iter()
                .filter_map(|person| {
                    let name = text(person, "tag")?;
                    Some(MediaPerson {
                        id: format!("{}-{name}", int(person, "id").unwrap_or(0)),
                        role: text(person, "role"),
                        image_url: self.image(base, text(person, "thumb").as_deref(), 300, 450),
                        name,
                    })
                })
                .collect(),
            poster_url: poster,
            backdrop_url: backdrop,
            thumb_url: thumb,
            logo_url: logo,
            series_id: if is_episode { own("grandparentRatingKey") } else if is_season { own("parentRatingKey") } else { None },
            series_name: if is_episode { own("grandparentTitle") } else if is_season { own("parentTitle") } else { None },
            season_id: if is_episode { own("parentRatingKey") } else { None },
            season_number: if is_episode { int(m, "parentIndex") } else if is_season { int(m, "index") } else { None },
            episode_number: if is_episode { int(m, "index") } else { None },
            child_count: int(m, "childCount").or_else(|| int(m, "leafCount")),
            user_state,
            media_sources,
            provider_ids,
            date_added: int(m, "addedAt").map(|seconds| seconds as f64),
            end_date: None,
            series_status: None,
            id,
        })
    }

    fn map_source(&self, index: usize, media: &Value, base: &str) -> Option<MediaSource> {
        let media_id = int(media, "id")?;
        let part = list(media, "Part").first()?;
        let part_key = text(part, "key")?;
        let token = self.token().unwrap_or_default();
        let base = base.trim_end_matches('/');
        let streams = list(part, "Stream")
            .iter()
            .filter_map(|stream| {
                let kind = match int(stream, "streamType")? {
                    1 => StreamKind::Video,
                    2 => StreamKind::Audio,
                    3 => StreamKind::Subtitle,
                    _ => return None,
                };
                let key = text(stream, "key");
                let delivery_url = key.as_ref().map(|key| {
                    let joiner = if key.contains('?') { '&' } else { '?' };
                    format!("{base}{key}{joiner}X-Plex-Token={token}")
                });
                let transfer = text(stream, "colorTrc");
                let video_range = if flag(stream, "DOVIPresent") == Some(true) {
                    Some("DOVI")
                } else {
                    match transfer.as_deref() {
                        Some("smpte2084") => Some("HDR10"),
                        Some("arib-std-b67") => Some("HLG"),
                        _ => None,
                    }
                };
                Some(MediaStream {
                    index: int(stream, "index").or_else(|| int(stream, "id"))?,
                    kind,
                    codec: text(stream, "codec"),
                    language: text(stream, "languageCode").or_else(|| text(stream, "language")),
                    title: text(stream, "extendedDisplayTitle").or_else(|| text(stream, "displayTitle")),
                    is_default: flag(stream, "selected").or_else(|| flag(stream, "default")).unwrap_or(false),
                    is_forced: flag(stream, "forced").unwrap_or(false),
                    is_external: key.is_some(),
                    delivery_url,
                    channels: int(stream, "channels"),
                    width: int(stream, "width"),
                    height: int(stream, "height"),
                    bit_rate: int(stream, "bitrate").map(|rate| rate * 1000),
                    video_range: video_range.map(str::to_string),
                    profile: text(stream, "profile"),
                    level: int(stream, "level"),
                    aspect_ratio: None,
                    is_interlaced: text(stream, "scanType").map(|scan| scan == "interlaced"),
                    frame_rate: number(stream, "frameRate"),
                    bit_depth: int(stream, "bitDepth"),
                    pixel_format: text(stream, "chromaSubsampling"),
                    ref_frames: int(stream, "refFrames"),
                    sample_rate: int(stream, "samplingRate"),
                    channel_layout: text(stream, "audioChannelLayout"),
                })
            })
            .collect();
        let name = match text(media, "videoResolution") {
            Some(resolution) if index > 0 => format!("{} #{}", resolution.to_uppercase(), index + 1),
            Some(resolution) => resolution.to_uppercase(),
            None => format!("版本 {}", index + 1),
        };
        Some(MediaSource {
            id: format!("{index}|{media_id}"),
            name,
            container: text(part, "container").or_else(|| text(media, "container")),
            size: int(part, "size"),
            bitrate: int(media, "bitrate").map(|rate| rate * 1000),
            path: text(part, "file"),
            streams,
            direct_url: Some(format!("{base}{part_key}?X-Plex-Token={token}")),
        })
    }
}

/// Plex 的开关有时是布尔值，有时是数字或字符串
fn truthy(value: &Value) -> bool {
    match value {
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => text == "1" || text.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// 版本在媒体数组里的下标。标识形如 `0|12345`，旧数据没有下标时用第一版。
fn media_index(source_id: &str) -> String {
    source_id
        .split_once('|')
        .and_then(|(index, _)| index.parse::<u32>().ok())
        .map(|index| index.to_string())
        .unwrap_or_else(|| "0".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::testing::Replay;
    use futures_executor::block_on;

    const SERVER: &str = "22222222-2222-2222-2222-222222222222";

    fn device() -> DeviceInfo {
        DeviceInfo {
            client_name: "Origin".into(),
            device_name: "测试机".into(),
            device_id: "dev-1".into(),
            version: "1.0".into(),
            model: "Mac".into(),
            platform: "iOS".into(),
            system_version: "26.0".into(),
        }
    }

    fn client(replay: &Arc<Replay>) -> Plex {
        Plex {
            config: ClientConfig {
                kind: ServerKind::Plex,
                server_id: SERVER.into(),
                user_id: String::new(),
                token: Some("tok".into()),
                machine_id: Some("machine".into()),
                device: device(),
            },
            connection: replay.clone(),
            genre_keys: Mutex::default(),
        }
    }

    const EPISODE: &str = r#"{"MediaContainer": {"Metadata": [{
        "ratingKey": "101", "type": "episode", "title": "试播集", "summary": "简介", "index": 3, "parentIndex": 2,
        "grandparentRatingKey": "10", "grandparentTitle": "某剧", "parentRatingKey": "20",
        "grandparentThumb": "/library/metadata/10/thumb/1", "thumb": "/library/metadata/101/thumb/2", "grandparentArt": "/art",
        "duration": 2700000, "viewOffset": 600000, "viewCount": 0, "addedAt": 1700000000, "rating": 8.1, "audienceRating": 9.2,
        "originallyAvailableAt": "2024-02-29", "userState": {"favorite": 1},
        "Guid": [{"id": "tmdb://42"}, {"id": "imdb://tt1"}, {"id": "broken"}],
        "Image": [{"type": "clearLogo", "url": "https://img.invalid/logo.png"}],
        "Role": [{"id": 7, "tag": "演员", "role": "主角"}],
        "Media": [
            {"id": 900, "videoResolution": "4k", "bitrate": 8000, "container": "mkv", "Part": [{
                "key": "/library/parts/1/file.mkv", "file": "/media/a.mkv", "size": 123, "Stream": [
                    {"id": 1, "streamType": 1, "index": 0, "codec": "hevc", "DOVIPresent": true, "bitrate": 7000},
                    {"id": 2, "streamType": 2, "index": 1, "codec": "eac3", "languageCode": "eng", "selected": true},
                    {"id": 3, "streamType": 3, "codec": "srt", "key": "/library/streams/3", "language": "中文"},
                    {"id": 4, "streamType": 4}
                ]}]},
            {"id": 901, "videoResolution": "1080", "Part": [{"key": "/library/parts/2/file.mp4"}]},
            {"id": 902, "Part": []}
        ]
    }]}}"#;

    #[test]
    fn maps_an_episode() {
        let replay = Replay::new("https://plex.invalid:32400");
        replay.on("/library/metadata/101", 200, EPISODE);
        let item = block_on(client(&replay).item("101")).unwrap();

        assert_eq!(item.kind, MediaKind::Episode);
        assert_eq!((item.series_id.as_deref(), item.season_id.as_deref()), (Some("10"), Some("20")));
        assert_eq!((item.season_number, item.episode_number), (Some(2), Some(3)));
        assert_eq!(item.runtime, Some(2700.0));
        assert_eq!(item.user_state.playback_position, 600.0);
        assert!(item.user_state.is_favorite && !item.user_state.is_played);
        assert_eq!((item.community_rating, item.critic_rating), (Some(9.2), Some(81.0)));
        assert_eq!(item.premiere_date, Some(1_709_164_800.0));
        assert_eq!(item.date_added, Some(1_700_000_000.0));
        assert_eq!(item.provider_ids, HashMap::from([("tmdb".to_string(), "42".to_string()), ("imdb".to_string(), "tt1".to_string())]));
        assert_eq!(item.people[0].id, "7-演员");
        let scope = format!("#origin-server:{SERVER}");
        assert_eq!(
            item.poster_url.as_deref(),
            Some(format!("https://plex.invalid:32400/photo/:/transcode?X-Plex-Token=tok&height=600&minSize=1&upscale=1&url=/library/metadata/10/thumb/1&width=400{scope}").as_str())
        );
        assert_eq!(item.logo_url.as_deref(), Some(format!("https://img.invalid/logo.png{scope}").as_str()));

        assert_eq!(item.media_sources.iter().map(|source| (source.id.as_str(), source.name.as_str())).collect::<Vec<_>>(), [("0|900", "4K"), ("1|901", "1080 #2")]);
        let source = &item.media_sources[0];
        assert_eq!(source.direct_url.as_deref(), Some("https://plex.invalid:32400/library/parts/1/file.mkv?X-Plex-Token=tok"));
        assert_eq!(source.bitrate, Some(8_000_000));
        assert_eq!(source.streams.len(), 3);
        assert_eq!(source.streams[0].video_range.as_deref(), Some("DOVI"));
        assert!(source.streams[1].is_default);
        assert_eq!(source.streams[2].index, 3);
        assert_eq!(source.streams[2].delivery_url.as_deref(), Some("https://plex.invalid:32400/library/streams/3?X-Plex-Token=tok"));

        let sent = &replay.seen.lock().unwrap()[0];
        assert_eq!(sent.url, "/library/metadata/101?includeGuids=1");
        assert_eq!(sent.headers["X-Plex-Token"], "tok");
        assert_eq!(sent.headers["X-Plex-Client-Identifier"], "dev-1");
    }

    #[test]
    fn series_progress_counts_leaves() {
        let replay = Replay::new("https://plex.invalid");
        replay.on("/library/metadata/10", 200, r#"{"MediaContainer": {"Metadata": [
            {"ratingKey": "10", "type": "show", "leafCount": 12, "viewedLeafCount": 12, "viewCount": 0, "favorite": "true"}]}}"#);
        let item = block_on(client(&replay).item("10")).unwrap();
        assert!(item.user_state.is_played && item.user_state.is_favorite);
        assert_eq!(item.user_state.unplayed_count, Some(0));
        assert_eq!(item.child_count, Some(12));

        let empty = Replay::new("https://plex.invalid");
        empty.on("/library/metadata/10", 200, r#"{"MediaContainer": {"size": 0}}"#);
        assert_eq!(block_on(client(&empty).item("10")), Err(ApiError::NotFound));
    }

    #[test]
    fn genre_filter_uses_the_key_learned_from_the_server() {
        let replay = Replay::new("https://plex.invalid");
        replay.on("/genre", 200, r#"{"MediaContainer": {"Directory": [{"key": "77", "title": "动作"}, {"key": "78"}]}}"#);
        replay.on("/all", 200, r#"{"MediaContainer": {"totalSize": 5, "Metadata": [{"ratingKey": "1", "type": "show"}]}}"#);
        let plex = client(&replay);
        assert_eq!(block_on(plex.genres("3")).unwrap(), ["动作"]);
        let options = LibraryQuery { sort: SortOption::DateAdded, ascending: false, filter: FilterOption::Unplayed, genre: Some("动作".into()) };
        let page = block_on(plex.items("3", LibraryKind::TvShows, &options, 0, 50)).unwrap();
        assert_eq!(page.total, 5);
        let url = replay.urls().pop().unwrap();
        for part in ["/library/sections/3/all?", "genre=77", "sort=addedAt:desc", "type=2", "unwatchedLeaves=1", "X-Plex-Container-Size=50"] {
            assert!(url.contains(part), "{part} 不在 {url}");
        }

        // 合集里的条目按路径取，不带资料库的筛选
        block_on(plex.items("/library/metadata/9/children", LibraryKind::Mixed, &options, 0, 50)).unwrap_err();
        let url = replay.urls().pop().unwrap();
        assert!(url.starts_with("/library/metadata/9/children?") && !url.contains("genre=") && !url.contains("type="), "{url}");
        assert!(block_on(plex.genres("/library/metadata/9/children")).unwrap().is_empty());
    }

    #[test]
    fn search_skips_online_hubs() {
        let replay = Replay::new("https://plex.invalid");
        replay.on("/hubs/search", 200, r#"{"MediaContainer": {"Hub": [
            {"type": "movie", "title": "Movies", "Metadata": [{"ratingKey": "1", "type": "movie"}]},
            {"type": "movie", "title": "Discover", "Metadata": [{"ratingKey": "2", "type": "movie"}]},
            {"type": "artist", "title": "Artists", "Metadata": [{"ratingKey": "3"}]},
            {"type": "show", "hubIdentifier": "show", "Metadata": [{"ratingKey": "4", "type": "show"}]}]}}"#);
        let found = block_on(client(&replay).search("a b", 20)).unwrap();
        assert_eq!(found.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(), ["1", "4"]);
        assert!(replay.urls()[0].contains("query=a%20b"));
    }

    #[test]
    fn markers_come_as_object_or_array() {
        for marker in [
            r#"{"id": 5, "type": "intro", "startTimeOffset": 30000, "endTimeOffset": 120000}"#,
            r#"[{"id": 5, "type": "intro", "startTimeOffset": 30000, "endTimeOffset": 120000}, {"type": "credits", "startTimeOffset": 0}]"#,
        ] {
            let replay = Replay::new("https://plex.invalid");
            replay.on("includeMarkers=1", 200, &format!(r#"{{"MediaContainer": {{"Metadata": [{{"ratingKey": "1", "Marker": {marker}}}]}}}}"#));
            let found = block_on(client(&replay).segments("1"));
            assert_eq!(found, [MediaSegment { id: "5".into(), kind: SegmentKind::Intro, start: 30.0, end: 120.0 }]);
        }
    }

    #[test]
    fn playback_urls_and_timeline() {
        let replay = Replay::new("https://plex.invalid/");
        let plex = client(&replay);
        let url = plex.hls_url("101", "1|901", "ps").unwrap();
        assert!(url.starts_with("https://plex.invalid/video/:/transcode/universal/start.m3u8?"), "{url}");
        for part in ["mediaIndex=1", "path=/library/metadata/101", "X-Plex-Token=tok", "session=ps", "X-Plex-Client-Profile-Extra=add-transcode-target(type%3DvideoProfile%26context"] {
            assert!(url.contains(part), "{part} 不在 {url}");
        }
        assert_eq!(media_index("900"), "0");
        assert_eq!(media_index("x|900"), "0");

        let report = PlaybackReport {
            item_id: "101".into(),
            media_source_id: None,
            play_session_id: "ps".into(),
            position: 12.5,
            duration: 100.0,
            is_paused: false,
            is_transcoding: false,
        };
        block_on(plex.timeline(&report, "playing"));
        block_on(plex.set_played(false, "101")).unwrap_err();
        let seen = replay.seen.lock().unwrap();
        assert_eq!(seen[0].url, "/:/timeline?duration=100000&key=/library/metadata/101&playbackTime=12500&ratingKey=101&state=playing&time=12500");
        assert_eq!(seen[0].headers["X-Plex-Session-Identifier"], "ps");
        assert_eq!(seen[1].url, "/:/unscrobble?identifier=com.plexapp.plugins.library&key=101");
    }

    #[test]
    fn sign_in_flow() {
        let replay = Replay::new("");
        replay.on("/pins?strong=true", 200, r#"{"id": 12, "code": "abcd", "authToken": null}"#);
        replay.on("/pins/12", 200, r#"{"id": 12, "code": "abcd", "authToken": "user-token"}"#);
        replay.on("/api/v2/user", 200, r#"{"username": "me"}"#);
        replay.on("/resources", 200, r#"[
            {"name": "播放器", "provides": "client,player", "clientIdentifier": "c1", "connections": []},
            {"name": "NAS", "provides": "server", "clientIdentifier": "machine", "accessToken": "srv",
             "connections": [{"uri": "https://relay.invalid", "local": false, "relay": true},
                             {"uri": "https://remote.invalid", "local": false, "relay": false},
                             {"uri": "http://10.0.0.5:32400", "local": true, "relay": false}]}]"#);
        replay.on("https://remote.invalid/identity", 200, "{}");
        replay.on("https://relay.invalid/identity", 200, "{}");
        replay.on("http://10.0.0.5:32400/identity", 0, "不在家");
        let transport: Arc<dyn HttpTransport> = replay.clone();

        let pin = block_on(plex_create_pin(transport.clone(), device())).unwrap();
        assert_eq!(pin, PlexPin { id: 12, code: "abcd".into(), auth_token: None });
        assert_eq!(replay.seen.lock().unwrap()[0].method, "POST");
        assert_eq!(
            plex_auth_url(device(), pin.code.clone(), "origin://plex-auth".into()),
            "https://app.plex.tv/auth#?clientID=dev-1&code=abcd&forwardUrl=origin://plex-auth&context%5Bdevice%5D%5Bproduct%5D=Origin"
        );
        let token = block_on(plex_check_pin(transport.clone(), device(), pin.id)).unwrap().unwrap();
        assert_eq!(block_on(plex_username(transport.clone(), device(), token.clone())).as_deref(), Some("me"));

        let servers = block_on(plex_servers(transport.clone(), device(), token)).unwrap();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].connections.len(), 3);
        // 局域网地址不通时退到远程地址，中继排最后
        assert_eq!(block_on(plex_best_connection(transport, device(), servers[0].clone())).as_deref(), Some("https://remote.invalid"));
        let seen = replay.seen.lock().unwrap();
        let probe = seen.iter().find(|request| request.url.ends_with("/identity")).unwrap();
        assert_eq!((probe.headers["X-Plex-Token"].as_str(), probe.timeout), ("srv", Some(6.0)));
    }
}
