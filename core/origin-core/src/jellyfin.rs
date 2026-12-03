//! Jellyfin、Emby 与飞牛影视共用的客户端（API 同源，仅部分路径和鉴权头不同）。
//!
//! 飞牛影视内置的是一个不完整的 Jellyfin 兼容层：查询参数名区分大小写（只认小驼峰）、
//! 只接受请求头鉴权、没有 Resume / Latest / Genres / Similar / 收藏 / HLS 接口，
//! 条目里的媒体流信息也不全，需要另取 PlaybackInfo。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use futures_util::future::join_all;
use serde_json::{json, Value};

use crate::client::ClientConfig;
use crate::dates::parse_date;
use crate::endpoint::normalize_server_address;
use crate::http::{absolute, checked, fetch_json, merged, missing, parse_json, query, relative, request, ApiError, HttpTransport, Query, ServerConnection};
use crate::json::{field, flag, has_list, int, list, number, strings, text, text_ignoring_case};
use crate::models::*;
use crate::request_auth::scoped_url;

const LIST_FIELDS: &str = "Overview,Genres,ProductionYear,ProviderIds,DateCreated,ChildCount,PrimaryImageAspectRatio,OfficialRating,CommunityRating";
const DETAIL_FIELDS: &str = "Overview,Genres,ProductionYear,ProviderIds,DateCreated,ChildCount,PrimaryImageAspectRatio,OfficialRating,CommunityRating,People,Studios,Taglines,OriginalTitle,MediaSources,MediaStreams,Path,CriticRating,PremiereDate";
const TICKS: f64 = 10_000_000.0;

/// `/System/Info/Public` 里用得到的部分
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct ServerPublicInfo {
    pub kind: ServerKind,
    pub server_name: Option<String>,
    pub version: Option<String>,
    pub product_name: Option<String>,
    pub operating_system: Option<String>,
    pub id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct AuthResult {
    pub user_id: String,
    pub username: String,
    pub token: String,
    pub server_name: String,
}

pub(crate) fn auth_headers(kind: ServerKind, token: Option<&str>, device: &DeviceInfo) -> HashMap<String, String> {
    let mut value = format!(
        "MediaBrowser Client=\"{}\", Device=\"{}\", DeviceId=\"{}\", Version=\"{}\"",
        device.client_name, device.device_name, device.device_id, device.version
    );
    if let Some(token) = token {
        value.push_str(&format!(", Token=\"{token}\""));
    }
    let mut headers = HashMap::from([("Accept".to_string(), "application/json".to_string())]);
    if matches!(kind, ServerKind::Emby | ServerKind::Fnos) {
        headers.insert("X-Emby-Authorization".to_string(), value);
        if let Some(token) = token {
            headers.insert("X-Emby-Token".to_string(), token.to_string());
        }
    } else {
        headers.insert("Authorization".to_string(), value);
    }
    headers
}

/// 探测服务器类型（Jellyfin / Emby / 飞牛影视）
#[uniffi::export]
pub async fn probe_server(transport: Arc<dyn HttpTransport>, base_url: String, timeout: Option<f64>) -> Result<ServerPublicInfo, ApiError> {
    let mut probe = request("GET", absolute(&base_url, "/System/Info/Public", &Query::new()), HashMap::new(), None);
    probe.timeout = timeout;
    let info = fetch_json(&transport, probe).await?;
    if !info.is_object() {
        return Err(missing("服务器信息"));
    }
    let operating_system = text(&info, "operatingSystem");
    let product_name = text(&info, "productName");
    let kind = if operating_system.as_deref().is_some_and(|name| name.eq_ignore_ascii_case("fnOS")) {
        ServerKind::Fnos
    } else if product_name.as_deref().is_some_and(|name| name.to_lowercase().contains("jellyfin")) {
        ServerKind::Jellyfin
    } else {
        ServerKind::Emby
    };
    Ok(ServerPublicInfo {
        kind,
        server_name: text(&info, "serverName"),
        version: text(&info, "version"),
        product_name,
        operating_system,
        id: text(&info, "id"),
    })
}

#[uniffi::export]
pub async fn authenticate_by_name(
    transport: Arc<dyn HttpTransport>,
    base_url: String,
    kind: ServerKind,
    username: String,
    password: String,
    device: DeviceInfo,
    timeout: Option<f64>,
) -> Result<AuthResult, ApiError> {
    let info = probe_server(transport.clone(), base_url.clone(), timeout).await?;
    let body = json!({"Username": username, "Pw": password, "Password": password});
    let mut login = request(
        "POST",
        absolute(&base_url, "/Users/AuthenticateByName", &Query::new()),
        auth_headers(kind, None, &device),
        Some(&body),
    );
    login.timeout = timeout;
    let response = fetch_json(&transport, login).await?;
    let user = field(&response, "user").ok_or_else(|| missing("User"))?;
    Ok(AuthResult {
        user_id: text(user, "id").ok_or_else(|| missing("User.Id"))?,
        username: text(user, "name").ok_or_else(|| missing("User.Name"))?,
        token: text(&response, "accessToken").ok_or_else(|| missing("AccessToken"))?,
        server_name: info.server_name.unwrap_or_else(|| kind.display_name().to_string()),
    })
}

pub(crate) struct Jellyfin {
    pub config: ClientConfig,
    pub connection: Arc<dyn ServerConnection>,
}

impl Jellyfin {
    fn is_emby(&self) -> bool {
        self.config.kind == ServerKind::Emby
    }

    fn is_fnos(&self) -> bool {
        self.config.kind == ServerKind::Fnos
    }

    pub fn headers(&self) -> HashMap<String, String> {
        auth_headers(self.config.kind, self.config.token.as_deref(), &self.config.device)
    }

    // 请求

    fn relative(&self, path: &str, query: &Query) -> String {
        if !self.is_fnos() {
            return relative(path, query);
        }
        let camel: Query = query
            .iter()
            .map(|(name, value)| {
                let mut letters = name.chars();
                let first = letters.next().map(|letter| letter.to_lowercase().collect::<String>()).unwrap_or_default();
                (first + letters.as_str(), value.clone())
            })
            .collect();
        relative(path, &camel)
    }

    async fn get(&self, path: &str, query: Query) -> Result<Value, ApiError> {
        let call = request("GET", self.relative(path, &query), self.headers(), None);
        parse_json(&checked(self.connection.send(call).await?)?)
    }

    async fn send(&self, method: &str, path: &str, query: Query, body: Option<Value>) -> Result<(), ApiError> {
        let call = request(method, self.relative(path, &query), self.headers(), body.as_ref());
        checked(self.connection.send(call).await?).map(|_| ())
    }

    /// Jellyfin 10.9+ 使用 /Items?userId= 形式；Emby 仍使用 /Users/{id}/Items
    fn user_path(&self, jellyfin: &str, emby: &str) -> String {
        if self.is_emby() {
            format!("/Users/{}{emby}", self.config.user_id)
        } else {
            jellyfin.to_string()
        }
    }

    fn user_query(&self) -> Query {
        query([("userId", &self.config.user_id)])
    }

    fn common_query(&self) -> Query {
        query([("Fields", LIST_FIELDS), ("EnableImageTypes", "Primary,Backdrop,Thumb,Logo"), ("ImageTypeLimit", "1")])
    }

    async fn fetch_dtos(&self, path: &str, query: Query) -> Result<(Vec<Value>, Option<i64>), ApiError> {
        let mut result = self.get(path, merged(query, self.user_query())).await?;
        if !has_list(&result, "items") {
            return Err(missing("Items"));
        }
        let total = int(&result, "totalRecordCount");
        let key = if result.get("Items").is_some() { "Items" } else { "items" };
        let items = match result[key].take() {
            Value::Array(items) => items,
            _ => Vec::new(),
        };
        Ok((items.into_iter().filter(|item| text(item, "id").is_some()).collect(), total))
    }

    async fn fetch_items(&self, path: &str, query: Query) -> Result<PagedItems, ApiError> {
        let (items, total) = self.fetch_dtos(path, query).await?;
        let total = total.unwrap_or(if items.is_empty() { 0 } else { -1 });
        let base = self.connection.base_url();
        Ok(PagedItems { items: items.iter().map(|item| self.map(item, &base)).collect(), total })
    }

    // 浏览

    pub async fn libraries(&self) -> Result<Vec<MediaLibrary>, ApiError> {
        let (items, _) = self.fetch_dtos(&self.user_path("/UserViews", "/Views"), Query::new()).await?;
        let base = self.connection.base_url();
        Ok(items
            .iter()
            .filter_map(|dto| {
                let kind = match text(dto, "collectionType").map(|kind| kind.to_lowercase()).as_deref() {
                    Some("movies") => LibraryKind::Movies,
                    Some("tvshows") => LibraryKind::TvShows,
                    Some("boxsets") => LibraryKind::Collections,
                    Some("music" | "books" | "photos" | "playlists" | "livetv" | "audiobooks") => return None,
                    _ => LibraryKind::Mixed,
                };
                let id = text(dto, "id")?;
                let tag = field(dto, "imageTags").and_then(|tags| text_ignoring_case(tags, "primary"));
                let image_url = self.image(&base, Some(&id), "Primary", tag.as_deref(), 800, None);
                Some(MediaLibrary { id, name: text(dto, "name").unwrap_or_default(), kind, image_url })
            })
            .collect())
    }

    /// 服务器公布的公网地址。局域网连上后记下来，蜂窝网络下可以改走它
    pub async fn wan_address(&self) -> Option<String> {
        let info = self.get("/System/Info", Query::new()).await.ok()?;
        normalize_server_address(text(&info, "wanAddress")?)
    }

    pub async fn resume_items(&self, limit: i64) -> Result<Vec<MediaItem>, ApiError> {
        if self.is_fnos() {
            return self.fnos_resume_items(limit).await;
        }
        let params = merged(
            self.common_query(),
            query([("Limit", &limit.to_string()), ("MediaTypes", "Video"), ("Recursive", "true")]),
        );
        Ok(self.fetch_items(&self.user_path("/UserItems/Resume", "/Items/Resume"), params).await?.items)
    }

    /// 飞牛影视忽略 filters / sortBy，includeItemTypes 只认单个类型，且不带 parentId 的查询一律为空，
    /// 只能逐库、逐类型分页取回后在本地筛选。单次不要拉太多，否则会顶满超时，继续观看就空了。
    async fn fnos_resume_items(&self, limit: i64) -> Result<Vec<MediaItem>, ApiError> {
        let libraries = self.libraries().await?;
        let searches = libraries
            .iter()
            .flat_map(|library| ["Movie", "Episode"].map(|kind| self.fnos_in_progress(&library.id, kind)));
        let mut candidates: Vec<Value> = join_all(searches).await.into_iter().flatten().collect();
        let played_at = |dto: &Value| field(dto, "userData").and_then(|data| text(data, "lastPlayedDate")).unwrap_or_default();
        candidates.sort_by_cached_key(|dto| std::cmp::Reverse(played_at(dto)));
        let base = self.connection.base_url();
        Ok(candidates.iter().take(limit.max(0) as usize).map(|dto| self.map(dto, &base)).collect())
    }

    async fn fnos_in_progress(&self, library_id: &str, kind: &str) -> Vec<Value> {
        const PAGE: usize = 200;
        let mut matched = Vec::new();
        let mut seen = HashSet::new();
        let mut start = 0;
        for _ in 0..15 {
            let params = query([
                ("ParentId", library_id),
                ("Recursive", "true"),
                ("IncludeItemTypes", kind),
                ("StartIndex", &start.to_string()),
                ("Limit", &PAGE.to_string()),
                ("Fields", LIST_FIELDS),
            ]);
            let items = self.fetch_dtos("/Items", params).await.map(|(items, _)| items).unwrap_or_default();
            if items.is_empty() {
                break;
            }
            let count = items.len();
            let fresh: Vec<Value> = items.into_iter().filter(|item| seen.insert(text(item, "id").unwrap_or_default())).collect();
            if fresh.is_empty() {
                break;
            }
            matched.extend(fresh.into_iter().filter(|dto| {
                field(dto, "userData").is_some_and(|data| {
                    int(data, "playbackPositionTicks").unwrap_or(0) > 0 && flag(data, "played") != Some(true)
                })
            }));
            if count < PAGE {
                break;
            }
            start += count;
        }
        matched
    }

    pub async fn next_up(&self, limit: i64) -> Result<Vec<MediaItem>, ApiError> {
        let params = merged(
            self.common_query(),
            query([("Limit", &limit.to_string()), ("EnableResumable", "false"), ("UserId", &self.config.user_id)]),
        );
        Ok(self.fetch_items("/Shows/NextUp", params).await?.items)
    }

    pub async fn latest(&self, library_id: &str, limit: i64) -> Result<Vec<MediaItem>, ApiError> {
        let limit = limit.to_string();
        if self.is_fnos() {
            // 飞牛影视库内默认就按添加时间倒序
            let params = merged(self.common_query(), query([("ParentId", library_id), ("Limit", &limit)]));
            return Ok(self.fetch_items("/Items", params).await?.items);
        }
        let params = merged(
            merged(self.common_query(), self.user_query()),
            query([("ParentId", library_id), ("Limit", &limit), ("GroupItems", "true")]),
        );
        let result = self.get(&self.user_path("/Items/Latest", "/Items/Latest"), params).await?;
        let items = result.as_array().ok_or_else(|| missing("条目列表"))?;
        let base = self.connection.base_url();
        Ok(items.iter().filter(|item| text(item, "id").is_some()).map(|item| self.map(item, &base)).collect())
    }

    pub async fn items(&self, parent_id: &str, kind: LibraryKind, options: &LibraryQuery, start: i64, limit: i64) -> Result<PagedItems, ApiError> {
        let mut params = self.common_query();
        let mut set = |name: &str, value: &str| params.insert(name.to_string(), value.to_string());
        set("ParentId", parent_id);
        set("StartIndex", &start.to_string());
        set("Limit", &limit.to_string());
        set("SortOrder", if options.ascending { "Ascending" } else { "Descending" });
        set(
            "SortBy",
            match options.sort {
                SortOption::Name => "SortName",
                SortOption::DateAdded => "DateCreated,SortName",
                SortOption::PremiereDate => "PremiereDate,ProductionYear,SortName",
                SortOption::Rating => "CommunityRating,SortName",
                SortOption::Runtime => "Runtime,SortName",
                SortOption::Random => "Random",
            },
        );
        match kind {
            LibraryKind::Movies => {
                set("IncludeItemTypes", "Movie");
                set("Recursive", "true");
            }
            LibraryKind::TvShows => {
                set("IncludeItemTypes", "Series");
                set("Recursive", "true");
            }
            LibraryKind::Collections | LibraryKind::Mixed => {
                set("Recursive", "false");
            }
        }
        let filter = match options.filter {
            FilterOption::All => None,
            FilterOption::Unplayed => Some("IsUnplayed"),
            FilterOption::Played => Some("IsPlayed"),
            FilterOption::Resumable => Some("IsResumable"),
            FilterOption::Favorites => Some("IsFavorite"),
        };
        if let Some(filter) = filter {
            set("Filters", filter);
        }
        if let Some(genre) = &options.genre {
            set("Genres", genre);
        }
        self.fetch_items(&self.user_path("/Items", "/Items"), params).await
    }

    pub async fn genres(&self, parent_id: &str) -> Result<Vec<String>, ApiError> {
        if self.is_fnos() {
            return Ok(Vec::new());
        }
        let params = query([("ParentId", parent_id), ("UserId", &self.config.user_id), ("SortBy", "SortName")]);
        let result = self.get("/Genres", params).await?;
        if !has_list(&result, "items") {
            return Err(missing("Items"));
        }
        Ok(list(&result, "items").iter().filter_map(|item| text(item, "name")).collect())
    }

    pub async fn item(&self, id: &str) -> Result<MediaItem, ApiError> {
        let path = format!("/Items/{id}");
        let params = merged(self.user_query(), query([("Fields", DETAIL_FIELDS)]));
        let mut dto = self.get(&self.user_path(&path, &path), params).await?;
        if text(&dto, "id").is_none() {
            return Err(missing("Id"));
        }
        // 飞牛影视的 PlaybackInfo 带 userId 时部分条目会返回 400，改用 mediaSourceId
        if self.is_fnos() {
            if let Some(source_id) = list(&dto, "mediaSources").first().and_then(|source| text(source, "id")) {
                let info = self.get(&format!("/Items/{id}/PlaybackInfo"), query([("MediaSourceId", &source_id)])).await;
                if let Ok(info) = info {
                    if let Some(sources) = field(&info, "mediaSources").filter(|sources| sources.is_array()) {
                        let key = if dto.get("mediaSources").is_some() { "mediaSources" } else { "MediaSources" };
                        dto[key] = sources.clone();
                    }
                }
            }
        }
        Ok(self.map(&dto, &self.connection.base_url()))
    }

    pub async fn seasons(&self, series_id: &str) -> Result<Vec<MediaItem>, ApiError> {
        let params = merged(self.common_query(), query([("UserId", &self.config.user_id)]));
        Ok(self.fetch_items(&format!("/Shows/{series_id}/Seasons"), params).await?.items)
    }

    pub async fn episodes(&self, series_id: &str) -> Result<Vec<MediaItem>, ApiError> {
        let fields = format!("{LIST_FIELDS},MediaSources");
        let params = query([
            ("Fields", fields.as_str()),
            ("UserId", &self.config.user_id),
            ("EnableImageTypes", "Primary,Thumb"),
            ("ImageTypeLimit", "1"),
        ]);
        let path = format!("/Shows/{series_id}/Episodes");
        if !self.is_fnos() {
            return Ok(self.fetch_items(&path, params).await?.items);
        }
        // 飞牛影视不带 seasonId 时返回 null，只能逐季获取
        let mut result = Vec::new();
        for season in self.seasons(series_id).await? {
            let params = merged(params.clone(), query([("SeasonId", &season.id)]));
            result.extend(self.fetch_items(&path, params).await?.items);
        }
        Ok(result)
    }

    pub async fn similar(&self, item_id: &str, limit: i64) -> Result<Vec<MediaItem>, ApiError> {
        if self.is_fnos() {
            return Ok(Vec::new());
        }
        let params = merged(self.common_query(), query([("Limit", &limit.to_string())]));
        Ok(self.fetch_items(&format!("/Items/{item_id}/Similar"), params).await?.items)
    }

    pub async fn favorites(&self) -> Result<Vec<MediaItem>, ApiError> {
        if self.is_fnos() {
            return Ok(Vec::new());
        }
        let params = merged(
            self.common_query(),
            query([
                ("Filters", "IsFavorite"),
                ("Recursive", "true"),
                ("IncludeItemTypes", "Movie,Series,Episode"),
                ("SortBy", "SortName"),
                ("Limit", "60"),
            ]),
        );
        Ok(self.fetch_items(&self.user_path("/Items", "/Items"), params).await?.items)
    }

    pub async fn search(&self, term: &str, limit: i64) -> Result<Vec<MediaItem>, ApiError> {
        let params = merged(
            self.common_query(),
            query([
                ("SearchTerm", term),
                ("Recursive", "true"),
                ("IncludeItemTypes", "Movie,Series,Episode,BoxSet"),
                ("Limit", &limit.to_string()),
            ]),
        );
        Ok(self.fetch_items(&self.user_path("/Items", "/Items"), params).await?.items)
    }

    pub async fn segments(&self, item_id: &str) -> Vec<MediaSegment> {
        if let Ok(remote) = self.get(&format!("/MediaSegments/{item_id}"), Query::new()).await {
            let items = list(&remote, "items");
            if !items.is_empty() {
                return sanitized(items.iter().filter_map(segment).collect());
            }
        }
        self.chapter_segments(item_id).await
    }

    /// 没有 MediaSegments 时，用名为片头/片尾的章节推算区间
    async fn chapter_segments(&self, item_id: &str) -> Vec<MediaSegment> {
        let path = format!("/Items/{item_id}");
        let params = merged(self.user_query(), query([("Fields", "Chapters")]));
        let Ok(dto) = self.get(&self.user_path(&path, &path), params).await else { return Vec::new() };
        let mut chapters: Vec<(i64, Option<String>)> = list(&dto, "chapters")
            .iter()
            .filter_map(|chapter| Some((int(chapter, "startPositionTicks")?, text(chapter, "name"))))
            .collect();
        if chapters.is_empty() {
            return Vec::new();
        }
        let runtime = int(&dto, "runTimeTicks").unwrap_or(0) as f64 / TICKS;
        chapters.sort_by_key(|(start, _)| *start);
        let mut result = Vec::new();
        for (index, (start, name)) in chapters.iter().enumerate() {
            let Some(kind) = chapter_kind(name.as_deref()) else { continue };
            let start = *start as f64 / TICKS;
            let end = match chapters.get(index + 1) {
                Some((next, _)) => *next as f64 / TICKS,
                None if runtime > start => runtime,
                None => continue,
            };
            result.push(MediaSegment { id: format!("chapter-{index}-{}", kind.slug()), kind, start, end });
        }
        sanitized(result)
    }

    pub async fn set_played(&self, played: bool, item_id: &str) -> Result<(), ApiError> {
        let method = if played { "POST" } else { "DELETE" };
        if self.is_fnos() {
            let path = format!("/Users/{}/PlayedItems/{item_id}", self.config.user_id);
            return self.send(method, &path, Query::new(), None).await;
        }
        let path = self.user_path(&format!("/UserPlayedItems/{item_id}"), &format!("/PlayedItems/{item_id}"));
        self.send(method, &path, if self.is_emby() { Query::new() } else { self.user_query() }, None).await
    }

    pub async fn set_favorite(&self, favorite: bool, item_id: &str) -> Result<(), ApiError> {
        let method = if favorite { "POST" } else { "DELETE" };
        let path = self.user_path(&format!("/UserFavoriteItems/{item_id}"), &format!("/FavoriteItems/{item_id}"));
        self.send(method, &path, if self.is_emby() { Query::new() } else { self.user_query() }, None).await
    }

    // 播放

    fn auth_query(&self) -> Query {
        let Some(token) = self.config.token.as_deref() else { return Query::new() };
        if self.is_emby() {
            query([("api_key", token)])
        } else {
            query([("ApiKey", token), ("api_key", token)])
        }
    }

    pub fn hls_url(&self, item_id: &str, source_id: &str, play_session_id: &str) -> Option<String> {
        let params = merged(
            self.auth_query(),
            query([
                ("MediaSourceId", source_id),
                ("DeviceId", &self.config.device.device_id),
                ("PlaySessionId", play_session_id),
                ("VideoCodec", "hevc,h264"),
                ("AudioCodec", "aac,ac3,eac3,mp3,flac,alac"),
                ("SegmentContainer", "mp4"),
                ("AllowVideoStreamCopy", "true"),
                ("AllowAudioStreamCopy", "true"),
                ("TranscodingMaxAudioChannels", "8"),
                ("RequireAvc", "false"),
                ("SubtitleMethod", "Hls"),
                ("BreakOnNonKeyFrames", "true"),
            ]),
        );
        Some(absolute(&self.connection.base_url(), &format!("/Videos/{item_id}/master.m3u8"), &params))
    }

    fn report_body(&self, report: &PlaybackReport) -> Value {
        let mut body = json!({
            "ItemId": report.item_id,
            "PlaySessionId": report.play_session_id,
            "PositionTicks": (report.position * TICKS) as i64,
            "IsPaused": report.is_paused,
            "CanSeek": true,
            "PlayMethod": if report.is_transcoding { "Transcode" } else { "DirectPlay" },
        });
        if let Some(id) = &report.media_source_id {
            body["MediaSourceId"] = json!(id);
        }
        body
    }

    pub async fn report_start(&self, report: &PlaybackReport) {
        let _ = self.send("POST", "/Sessions/Playing", Query::new(), Some(self.report_body(report))).await;
    }

    pub async fn report_progress(&self, report: &PlaybackReport) {
        let mut body = self.report_body(report);
        body["EventName"] = json!(if report.is_paused { "Pause" } else { "TimeUpdate" });
        let _ = self.send("POST", "/Sessions/Playing/Progress", Query::new(), Some(body)).await;
    }

    pub async fn report_stop(&self, report: &PlaybackReport) {
        let _ = self.send("POST", "/Sessions/Playing/Stopped", Query::new(), Some(self.report_body(report))).await;
        if report.is_transcoding {
            let params = query([("DeviceId", &self.config.device.device_id), ("PlaySessionId", &report.play_session_id)]);
            let _ = self.send("DELETE", "/Videos/ActiveEncodings", params, None).await;
        }
    }

    // 映射

    fn image(&self, base: &str, id: Option<&str>, kind: &str, tag: Option<&str>, width: i64, index: Option<i64>) -> Option<String> {
        let (id, tag) = (id?, tag?);
        // 飞牛影视不支持带序号的图片路径
        let suffix = index.filter(|_| !self.is_fnos()).map(|index| format!("/{index}")).unwrap_or_default();
        let path = format!("/Items/{id}/Images/{kind}{suffix}");
        let url = absolute(base, &path, &query([("tag", tag), ("maxWidth", &width.to_string()), ("quality", "90")]));
        Some(scoped_url(url, self.config.server_id.clone()))
    }

    fn runtime(&self, dto: &Value) -> Option<f64> {
        // 未解析的文件（如 ISO）媒体源时长是占位的 1 秒
        if let Some(ticks) = list(dto, "mediaSources").first().and_then(|source| int(source, "runTimeTicks")) {
            if ticks > 60 * 10_000_000 {
                return Some(ticks as f64 / TICKS);
            }
        }
        let ticks = int(dto, "runTimeTicks").filter(|ticks| *ticks > 0)?;
        let value = ticks as f64 / TICKS;
        // 飞牛影视条目上的 RunTimeTicks 实际是“分钟 × 10⁷”，媒体源上的才是真正的 ticks
        Some(if self.is_fnos() && value < 600.0 { value * 60.0 } else { value })
    }

    fn map(&self, dto: &Value, base: &str) -> MediaItem {
        let id = text(dto, "id").unwrap_or_default();
        let kind = match text(dto, "type").map(|kind| kind.to_lowercase()).as_deref() {
            Some("movie") => MediaKind::Movie,
            Some("series") => MediaKind::Series,
            Some("season") => MediaKind::Season,
            Some("episode") => MediaKind::Episode,
            Some("boxset") => MediaKind::Collection,
            Some("folder" | "collectionfolder" | "userview" | "playlist") => MediaKind::Folder,
            Some("video" | "musicvideo" | "trailer") => MediaKind::Video,
            _ if flag(dto, "isFolder") == Some(true) => MediaKind::Folder,
            _ => MediaKind::Other,
        };
        let tag = |name: &str| field(dto, "imageTags").and_then(|tags| text_ignoring_case(tags, name));
        let own = |name: &str| text(dto, name);
        let first = |name: &str| strings(dto, name).into_iter().next();

        let own_poster = self.image(base, Some(&id), "Primary", tag("primary").as_deref(), 500, None);
        let series_poster = self.image(base, own("seriesId").as_deref(), "Primary", own("seriesPrimaryImageTag").as_deref(), 500, None);
        let poster = match kind {
            MediaKind::Episode => series_poster.or(own_poster.clone()),
            MediaKind::Season => own_poster.clone().or(series_poster),
            _ => own_poster.clone(),
        };

        let backdrop = self
            .image(base, Some(&id), "Backdrop", first("backdropImageTags").as_deref(), 1600, Some(0))
            .or_else(|| self.image(base, own("parentBackdropItemId").as_deref(), "Backdrop", first("parentBackdropImageTags").as_deref(), 1600, Some(0)));

        let parent_thumb = || self.image(base, own("parentThumbItemId").as_deref(), "Thumb", own("parentThumbImageTag").as_deref(), 800, None);
        let thumb = match kind {
            MediaKind::Episode => own_poster.or_else(parent_thumb).or(backdrop.clone()),
            _ => self.image(base, Some(&id), "Thumb", tag("thumb").as_deref(), 800, None).or_else(parent_thumb).or(backdrop.clone()),
        };

        let logo = self
            .image(base, Some(&id), "Logo", tag("logo").as_deref(), 800, None)
            .or_else(|| self.image(base, own("parentLogoItemId").as_deref(), "Logo", own("parentLogoImageTag").as_deref(), 800, None));

        let user_state = field(dto, "userData").map_or_else(UserState::default, |data| UserState {
            is_played: flag(data, "played").unwrap_or(false),
            is_favorite: flag(data, "isFavorite").unwrap_or(false),
            playback_position: int(data, "playbackPositionTicks").unwrap_or(0) as f64 / TICKS,
            play_count: int(data, "playCount").unwrap_or(0),
            unplayed_count: int(data, "unplayedItemCount"),
        });

        let name = text(dto, "name");
        // 飞牛影视条目里的媒体源缺少容器和音视频流，丢弃后由 item() 用 PlaybackInfo 补齐
        let media_sources = list(dto, "mediaSources")
            .iter()
            .filter(|source| text(source, "id").is_some())
            .filter(|source| !self.is_fnos() || text(source, "container").is_some() || is_disc_image(source))
            .map(|source| self.map_source(source, &id, name.as_deref(), base))
            .collect();

        let provider_ids = field(dto, "providerIds")
            .and_then(Value::as_object)
            .map(|ids| ids.iter().filter_map(|(key, value)| Some((key.to_lowercase(), value.as_str()?.to_string()))).collect())
            .unwrap_or_default();

        let people = list(dto, "people")
            .iter()
            .enumerate()
            .map(|(index, person)| {
                let person_id = text(person, "id");
                let person_name = text(person, "name");
                MediaPerson {
                    image_url: self.image(base, person_id.as_deref(), "Primary", text(person, "primaryImageTag").as_deref(), 300, None),
                    id: person_id.or_else(|| person_name.clone()).unwrap_or_else(|| format!("person-{index}")),
                    name: person_name.unwrap_or_default(),
                    role: text(person, "role").or_else(|| text(person, "type")),
                }
            })
            .collect();

        MediaItem {
            kind,
            name: name.clone().unwrap_or_default(),
            original_title: own("originalTitle"),
            overview: own("overview"),
            tagline: first("taglines"),
            year: int(dto, "productionYear"),
            premiere_date: parse_date(own("premiereDate")),
            runtime: self.runtime(dto),
            community_rating: number(dto, "communityRating"),
            critic_rating: number(dto, "criticRating"),
            official_rating: own("officialRating"),
            genres: strings(dto, "genres"),
            studios: list(dto, "studios").iter().filter_map(|studio| text(studio, "name")).collect(),
            people,
            poster_url: poster,
            backdrop_url: backdrop,
            thumb_url: thumb,
            logo_url: logo,
            series_id: own("seriesId"),
            series_name: own("seriesName"),
            season_id: own("seasonId"),
            season_number: if kind == MediaKind::Season { int(dto, "indexNumber") } else { int(dto, "parentIndexNumber") },
            episode_number: if kind == MediaKind::Episode { int(dto, "indexNumber") } else { None },
            child_count: int(dto, "childCount"),
            user_state,
            media_sources,
            provider_ids,
            date_added: parse_date(own("dateCreated")),
            end_date: parse_date(own("endDate")),
            series_status: own("status"),
            id,
        }
    }

    fn map_source(&self, source: &Value, item_id: &str, item_name: Option<&str>, base: &str) -> MediaSource {
        let source_id = text(source, "id").unwrap_or_default();
        let streams = list(source, "mediaStreams")
            .iter()
            .enumerate()
            .filter_map(|(position, stream)| {
                let kind = match text(stream, "type").map(|kind| kind.to_lowercase()).as_deref() {
                    Some("video") => StreamKind::Video,
                    Some("audio") => StreamKind::Audio,
                    Some("subtitle") => StreamKind::Subtitle,
                    _ => return None,
                };
                let codec = text(stream, "codec");
                let is_external = flag(stream, "isExternal").unwrap_or(false);
                let index = int(stream, "index");
                let delivery_url = match index {
                    Some(index) if kind == StreamKind::Subtitle && is_external => {
                        let format = codec
                            .as_deref()
                            .map(str::to_lowercase)
                            .filter(|codec| ["ass", "ssa", "srt", "vtt"].contains(&codec.as_str()))
                            .unwrap_or_else(|| "srt".to_string());
                        let path = format!("/Videos/{item_id}/{source_id}/Subtitles/{index}/0/Stream.{format}");
                        Some(absolute(base, &path, &self.auth_query()))
                    }
                    _ => None,
                };
                Some(MediaStream {
                    // 飞牛影视所有流的 Index 都是 0，改用出现顺序
                    index: if self.is_fnos() { position as i64 } else { index.unwrap_or(0) },
                    kind,
                    codec,
                    language: text(stream, "language"),
                    title: text(stream, "displayTitle").or_else(|| text(stream, "title")),
                    is_default: flag(stream, "isDefault").unwrap_or(false),
                    is_forced: flag(stream, "isForced").unwrap_or(false),
                    is_external,
                    delivery_url,
                    channels: int(stream, "channels"),
                    width: int(stream, "width"),
                    height: int(stream, "height"),
                    bit_rate: int(stream, "bitRate"),
                    video_range: text(stream, "videoRangeType").or_else(|| text(stream, "videoRange")),
                    profile: text(stream, "profile").filter(|profile| !profile.is_empty()),
                    level: number(stream, "level").filter(|level| *level > 0.0).map(|level| level as i64),
                    aspect_ratio: text(stream, "aspectRatio"),
                    is_interlaced: if kind == StreamKind::Video { flag(stream, "isInterlaced") } else { None },
                    frame_rate: number(stream, "realFrameRate").or_else(|| number(stream, "averageFrameRate")),
                    bit_depth: int(stream, "bitDepth"),
                    pixel_format: text(stream, "pixelFormat"),
                    ref_frames: int(stream, "refFrames"),
                    sample_rate: int(stream, "sampleRate"),
                    channel_layout: text(stream, "channelLayout"),
                })
            })
            .collect();
        let stream_path = format!("/Videos/{item_id}/stream");
        // 飞牛影视只认 static + MediaSourceId（大写 M）这一种写法，鉴权走请求头；ISO 原盘不提供播放流
        let direct_url = if self.is_fnos() {
            (!is_disc_image(source)).then(|| absolute(base, &stream_path, &query([("static", "true"), ("MediaSourceId", &source_id)])))
        } else {
            let params = merged(
                self.auth_query(),
                query([("static", "true"), ("mediaSourceId", &source_id), ("deviceId", &self.config.device.device_id)]),
            );
            Some(absolute(base, &stream_path, &params))
        };
        MediaSource {
            name: text(source, "name").or_else(|| item_name.map(str::to_string)).unwrap_or_default(),
            container: text(source, "container"),
            size: int(source, "size"),
            bitrate: int(source, "bitrate"),
            path: text(source, "path"),
            streams,
            direct_url,
            id: source_id,
        }
    }
}

fn is_disc_image(source: &Value) -> bool {
    text(source, "path").is_some_and(|path| path.to_lowercase().ends_with(".iso"))
}

fn segment(value: &Value) -> Option<MediaSegment> {
    let raw = text(value, "type")?;
    let kind = SegmentKind::from_server(&raw)?;
    let start = int(value, "startTicks")?;
    let end = int(value, "endTicks")?;
    Some(MediaSegment {
        id: text(value, "id").unwrap_or_else(|| format!("{raw}-{start}")),
        kind,
        start: start as f64 / TICKS,
        end: end as f64 / TICKS,
    })
}

/// “Intro End”只是片头的结束点，不能再当成一段片头
fn chapter_kind(name: Option<&str>) -> Option<SegmentKind> {
    let name = name?.trim().to_lowercase();
    if name.is_empty() {
        return None;
    }
    let has = |words: &[&str]| words.iter().any(|word| name.contains(word));
    let intro = has(&["片头", "intro", "opening"]) || name == "op";
    let recap = has(&["前情", "recap", "previously"]);
    let preview = has(&["预告", "preview", "coming up"]);
    let credits = has(&["片尾", "credit", "ending"]) || name == "ed";
    let end_boundary = has(&["end", "结束"]) && !credits && (intro || recap);
    if end_boundary {
        None
    } else if recap {
        Some(SegmentKind::Recap)
    } else if preview {
        Some(SegmentKind::Preview)
    } else if intro {
        Some(SegmentKind::Intro)
    } else if credits {
        Some(SegmentKind::Credits)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::testing::Replay;
    use futures_executor::block_on;

    const SERVER: &str = "11111111-1111-1111-1111-111111111111";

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

    fn client(kind: ServerKind, replay: &Arc<Replay>) -> Jellyfin {
        Jellyfin {
            config: ClientConfig { kind, server_id: SERVER.into(), user_id: "u1".into(), token: Some("tok".into()), machine_id: None, device: device() },
            connection: replay.clone(),
        }
    }

    const EPISODE: &str = r#"{
        "Id": "e1", "Name": "试播集", "Type": "Episode", "SeriesId": "s1", "SeriesName": "某剧", "SeasonId": "se1",
        "SeriesPrimaryImageTag": "sp", "IndexNumber": 3, "ParentIndexNumber": 2, "RunTimeTicks": 27000000000,
        "ImageTags": {"Primary": "p1"}, "ParentBackdropItemId": "s1", "ParentBackdropImageTags": ["bd"],
        "PremiereDate": "2024-02-29T12:00:00.0000000Z", "ProviderIds": {"Tmdb": "42", "Imdb": "tt1"},
        "UserData": {"PlaybackPositionTicks": 6000000000, "Played": false, "IsFavorite": true, "PlayCount": 2},
        "MediaSources": [{
            "Id": "ms1", "Container": "mkv", "Size": 123, "Bitrate": 8000000, "Path": "/media/a.mkv", "RunTimeTicks": 27000000000,
            "MediaStreams": [
                {"Type": "Video", "Codec": "hevc", "Index": 0, "Width": 3840, "Height": 2160, "VideoRangeType": "DOVI", "Level": 153.0, "RealFrameRate": 23.976},
                {"Type": "Audio", "Codec": "eac3", "Index": 1, "Language": "eng", "Channels": 6, "IsDefault": true, "DisplayTitle": "English 5.1"},
                {"Type": "Subtitle", "Codec": "ASS", "Index": 2, "Language": "chi", "IsExternal": true},
                {"Type": "Data", "Index": 3}
            ]
        }]
    }"#;

    #[test]
    fn maps_an_episode() {
        let replay = Replay::new("https://jf.invalid/base");
        replay.on("/Items/e1", 200, EPISODE);
        let item = block_on(client(ServerKind::Jellyfin, &replay).item("e1")).unwrap();

        assert_eq!(item.kind, MediaKind::Episode);
        assert_eq!(item.name, "试播集");
        assert_eq!((item.season_number, item.episode_number), (Some(2), Some(3)));
        assert_eq!(item.runtime, Some(2700.0));
        assert_eq!(item.premiere_date, Some(1_709_208_000.0));
        assert_eq!(item.provider_ids.get("tmdb").map(String::as_str), Some("42"));
        assert_eq!(item.user_state.playback_position, 600.0);
        assert!(item.user_state.is_favorite && !item.user_state.is_played);
        let scope = format!("#origin-server:{SERVER}");
        assert_eq!(item.poster_url.as_deref(), Some(format!("https://jf.invalid/base/Items/s1/Images/Primary?maxWidth=500&quality=90&tag=sp{scope}").as_str()));
        assert_eq!(item.thumb_url.as_deref(), Some(format!("https://jf.invalid/base/Items/e1/Images/Primary?maxWidth=500&quality=90&tag=p1{scope}").as_str()));
        assert_eq!(item.backdrop_url.as_deref(), Some(format!("https://jf.invalid/base/Items/s1/Images/Backdrop/0?maxWidth=1600&quality=90&tag=bd{scope}").as_str()));

        let source = &item.media_sources[0];
        assert_eq!(source.name, "试播集");
        assert_eq!(
            source.direct_url.as_deref(),
            Some("https://jf.invalid/base/Videos/e1/stream?ApiKey=tok&api_key=tok&deviceId=dev-1&mediaSourceId=ms1&static=true")
        );
        assert_eq!(source.streams.len(), 3);
        assert_eq!(source.streams[0].video_range.as_deref(), Some("DOVI"));
        assert_eq!(source.streams[0].level, Some(153));
        assert_eq!(source.streams[1].title.as_deref(), Some("English 5.1"));
        assert_eq!(
            source.streams[2].delivery_url.as_deref(),
            Some("https://jf.invalid/base/Videos/e1/ms1/Subtitles/2/0/Stream.ass?ApiKey=tok&api_key=tok")
        );

        let sent = &replay.seen.lock().unwrap()[0];
        assert!(sent.url.starts_with("/Items/e1?Fields=Overview"), "{}", sent.url);
        assert!(sent.url.ends_with("&userId=u1"), "{}", sent.url);
        assert!(sent.headers["Authorization"].contains("Token=\"tok\""));
        assert!(!sent.headers.contains_key("X-Emby-Token"));
    }

    #[test]
    fn emby_uses_user_paths_and_its_own_headers() {
        let replay = Replay::new("http://10.0.0.2:8096");
        replay.on("/Users/u1/Items", 200, r#"{"Items": [{"Id": "m1", "Type": "Movie", "Name": "电影"}], "TotalRecordCount": 40}"#);
        let emby = client(ServerKind::Emby, &replay);
        let options = LibraryQuery { sort: SortOption::Rating, ascending: false, filter: FilterOption::Unplayed, genre: Some("动作".into()) };
        let page = block_on(emby.items("lib", LibraryKind::Movies, &options, 20, 10)).unwrap();
        assert_eq!(page.total, 40);
        assert_eq!(page.items[0].kind, MediaKind::Movie);

        let sent = replay.seen.lock().unwrap()[0].clone();
        for part in ["/Users/u1/Items?", "Filters=IsUnplayed", "Genres=%E5%8A%A8%E4%BD%9C", "IncludeItemTypes=Movie", "SortBy=CommunityRating,SortName", "SortOrder=Descending", "StartIndex=20", "Limit=10", "Recursive=true"] {
            assert!(sent.url.contains(part), "{part} 不在 {}", sent.url);
        }
        assert_eq!(sent.headers["X-Emby-Token"], "tok");

        block_on(emby.set_played(true, "m1")).unwrap_err();
        let last = replay.seen.lock().unwrap().last().unwrap().clone();
        assert_eq!((last.method.as_str(), last.url.as_str()), ("POST", "/Users/u1/PlayedItems/m1"));
    }

    #[test]
    fn fnos_quirks() {
        let replay = Replay::new("http://10.0.0.3:8005");
        replay.on("/PlaybackInfo", 200, r#"{"MediaSources": [{"Id": "ms", "Container": "mkv", "Path": "/a.mkv", "MediaStreams": [
            {"Type": "Video", "Index": 0, "Codec": "h264"}, {"Type": "Audio", "Index": 0, "Codec": "aac"}]}]}"#);
        replay.on("/Items/m1", 200, r#"{"Id": "m1", "Type": "Movie", "Name": "片", "RunTimeTicks": 1200000000,
            "ImageTags": {"Primary": "p"}, "BackdropImageTags": ["b"], "MediaSources": [{"Id": "ms"}]}"#);
        let fnos = client(ServerKind::Fnos, &replay);
        let item = block_on(fnos.item("m1")).unwrap();

        // 条目上的时长其实是分钟
        assert_eq!(item.runtime, Some(7200.0));
        let source = &item.media_sources[0];
        assert_eq!(source.direct_url.as_deref(), Some("http://10.0.0.3:8005/Videos/m1/stream?MediaSourceId=ms&static=true"));
        assert_eq!(source.streams.iter().map(|stream| stream.index).collect::<Vec<_>>(), [0, 1]);
        assert!(item.backdrop_url.unwrap().contains("/Images/Backdrop?"));

        let urls = replay.urls();
        assert!(urls[0].contains("fields=") && urls[0].contains("userId=u1") && !urls[0].contains("Fields="), "{}", urls[0]);
        assert_eq!(urls[1], "/Items/m1/PlaybackInfo?mediaSourceId=ms");

        assert!(block_on(fnos.genres("x")).unwrap().is_empty());
        assert!(block_on(fnos.favorites()).unwrap().is_empty());
    }

    #[test]
    fn fnos_disc_images_have_no_stream() {
        let replay = Replay::new("http://10.0.0.3:8005");
        replay.on("/Items/m1", 200, r#"{"Id": "m1", "Type": "Movie", "MediaSources": [{"Id": "ms", "Path": "/a/b.ISO"}]}"#);
        let item = block_on(client(ServerKind::Fnos, &replay).item("m1")).unwrap();
        assert_eq!(item.media_sources.len(), 1);
        assert_eq!(item.media_sources[0].direct_url, None);
    }

    #[test]
    fn fnos_resume_is_filtered_locally() {
        let replay = Replay::new("http://10.0.0.3:8005");
        replay.on("/UserViews", 200, r#"{"Items": [{"Id": "lib", "Name": "电影", "CollectionType": "movies"}, {"Id": "mu", "CollectionType": "music"}]}"#);
        replay.on("includeItemTypes=Movie", 200, r#"{"Items": [
            {"Id": "a", "Type": "Movie", "UserData": {"PlaybackPositionTicks": 5, "LastPlayedDate": "2024-01-01"}},
            {"Id": "b", "Type": "Movie", "UserData": {"PlaybackPositionTicks": 5, "Played": true}},
            {"Id": "c", "Type": "Movie", "UserData": {"PlaybackPositionTicks": 0}},
            {"Id": "d", "Type": "Movie", "UserData": {"PlaybackPositionTicks": 9, "LastPlayedDate": "2024-03-01"}}]}"#);
        replay.on("includeItemTypes=Episode", 200, r#"{"Items": []}"#);
        let items = block_on(client(ServerKind::Fnos, &replay).resume_items(5)).unwrap();
        assert_eq!(items.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(), ["d", "a"]);
        // 音乐库不参与
        assert_eq!(replay.urls().iter().filter(|url| url.contains("parentId=mu")).count(), 0);
    }

    #[test]
    fn segments_fall_back_to_chapters() {
        let replay = Replay::new("https://jf.invalid");
        replay.on("/MediaSegments/e1", 200, r#"{"Items": []}"#);
        replay.on("/Items/e1", 200, r#"{"RunTimeTicks": 15000000000, "Chapters": [
            {"StartPositionTicks": 0, "Name": "Recap"}, {"StartPositionTicks": 300000000, "Name": "Intro"},
            {"StartPositionTicks": 1200000000, "Name": "Intro End"}, {"StartPositionTicks": 14000000000, "Name": "片尾"}]}"#);
        let found = block_on(client(ServerKind::Jellyfin, &replay).segments("e1"));
        let summary: Vec<_> = found.iter().map(|segment| (segment.kind, segment.start, segment.end)).collect();
        assert_eq!(summary, [(SegmentKind::Recap, 0.0, 30.0), (SegmentKind::Intro, 30.0, 120.0), (SegmentKind::Credits, 1400.0, 1500.0)]);

        let replay = Replay::new("https://jf.invalid");
        replay.on("/MediaSegments/e1", 200, r#"{"Items": [{"Type": "Outro", "StartTicks": 14000000000, "EndTicks": 15000000000},
            {"Id": "x", "Type": "Unknown", "StartTicks": 0, "EndTicks": 100000000}]}"#);
        let found = block_on(client(ServerKind::Jellyfin, &replay).segments("e1"));
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].id.as_str(), found[0].kind), ("Outro-14000000000", SegmentKind::Credits));
    }

    #[test]
    fn chapter_names() {
        assert_eq!(chapter_kind(Some(" OP ")), Some(SegmentKind::Intro));
        assert_eq!(chapter_kind(Some("Opening Credits")), Some(SegmentKind::Intro));
        assert_eq!(chapter_kind(Some("End Credits")), Some(SegmentKind::Credits));
        assert_eq!(chapter_kind(Some("片头结束")), None);
        assert_eq!(chapter_kind(Some("下集预告")), Some(SegmentKind::Preview));
        assert_eq!(chapter_kind(Some("Chapter 3")), None);
        assert_eq!(chapter_kind(None), None);
    }

    #[test]
    fn reports_progress_and_stops_transcoding() {
        let replay = Replay::new("https://jf.invalid");
        let jellyfin = client(ServerKind::Jellyfin, &replay);
        let report = PlaybackReport {
            item_id: "e1".into(),
            media_source_id: Some("ms1".into()),
            play_session_id: "ps".into(),
            position: 12.5,
            duration: 100.0,
            is_paused: true,
            is_transcoding: true,
        };
        block_on(jellyfin.report_progress(&report));
        block_on(jellyfin.report_stop(&report));
        let seen = replay.seen.lock().unwrap();
        let body: Value = serde_json::from_slice(seen[0].body.as_ref().unwrap()).unwrap();
        assert_eq!(body["PositionTicks"], 125_000_000);
        assert_eq!(body["EventName"], "Pause");
        assert_eq!(body["PlayMethod"], "Transcode");
        assert_eq!(body["MediaSourceId"], "ms1");
        assert_eq!(seen[0].headers["Content-Type"], "application/json");
        assert_eq!(seen[1].url, "/Sessions/Playing/Stopped");
        assert_eq!((seen[2].method.as_str(), seen[2].url.as_str()), ("DELETE", "/Videos/ActiveEncodings?DeviceId=dev-1&PlaySessionId=ps"));
    }

    #[test]
    fn probes_and_signs_in() {
        let replay = Replay::new("");
        replay.on("/System/Info/Public", 200, r#"{"ServerName": "家", "Version": "10.9.1", "ProductName": "Jellyfin Server", "Id": "abc"}"#);
        replay.on("/Users/AuthenticateByName", 200, r#"{"User": {"Id": "u9", "Name": "me"}, "AccessToken": "secret"}"#);
        let transport: Arc<dyn HttpTransport> = replay.clone();
        let info = block_on(probe_server(transport.clone(), "http://10.0.0.2:8096/".into(), Some(2.0))).unwrap();
        assert_eq!((info.kind, info.version.as_deref()), (ServerKind::Jellyfin, Some("10.9.1")));
        assert_eq!(replay.seen.lock().unwrap()[0].timeout, Some(2.0));

        let result = block_on(authenticate_by_name(transport, "http://10.0.0.2:8096".into(), ServerKind::Jellyfin, "me".into(), "pw".into(), device(), None)).unwrap();
        assert_eq!(result, AuthResult { user_id: "u9".into(), username: "me".into(), token: "secret".into(), server_name: "家".into() });
        let seen = replay.seen.lock().unwrap();
        let login = seen.last().unwrap();
        assert_eq!(login.url, "http://10.0.0.2:8096/Users/AuthenticateByName");
        let body: Value = serde_json::from_slice(login.body.as_ref().unwrap()).unwrap();
        assert_eq!(body, json!({"Username": "me", "Pw": "pw", "Password": "pw"}));
    }

    #[test]
    fn probe_tells_the_three_kinds_apart() {
        let kind = |body: &str| {
            let replay = Replay::new("");
            replay.on("/System/Info/Public", 200, body);
            block_on(probe_server(replay, "http://h".into(), None)).map(|info| info.kind)
        };
        assert_eq!(kind(r#"{"OperatingSystem": "fnos", "ProductName": "Jellyfin Server"}"#), Ok(ServerKind::Fnos));
        assert_eq!(kind(r#"{"ServerName": "x"}"#), Ok(ServerKind::Emby));
        assert!(matches!(kind("<html>"), Err(ApiError::Decoding { .. })));
        assert!(matches!(kind("[]"), Err(ApiError::Decoding { .. })));
    }

    #[test]
    fn errors_come_through() {
        let replay = Replay::new("https://jf.invalid");
        replay.on("/UserViews", 401, "");
        replay.on("/Shows/NextUp", 0, "连不上");
        replay.on("/Genres", 200, r#"{"unexpected": true}"#);
        let jellyfin = client(ServerKind::Jellyfin, &replay);
        assert_eq!(block_on(jellyfin.libraries()), Err(ApiError::Unauthorized));
        assert_eq!(block_on(jellyfin.next_up(5)), Err(ApiError::Network { code: -1004, message: "连不上".into() }));
        assert!(matches!(block_on(jellyfin.genres("x")), Err(ApiError::Decoding { .. })));
        assert_eq!(block_on(jellyfin.item("nope")), Err(ApiError::NotFound));
    }
}
