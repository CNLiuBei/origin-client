//! Emby / Jellyfin / 飞牛影视 / Plex 的统一入口。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::http::{ApiError, ServerConnection};
use crate::jellyfin::Jellyfin;
use crate::models::*;
use crate::plex::Plex;
use crate::route::ServerLink;

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct ClientConfig {
    pub kind: ServerKind,
    /// 账号的 UUID。图片地址用它标出属于哪个账号
    pub server_id: String,
    pub user_id: String,
    pub token: Option<String>,
    /// Plex 服务器的 machineIdentifier
    pub machine_id: Option<String>,
    pub device: DeviceInfo,
}

enum Backend {
    Jellyfin(Jellyfin),
    Plex(Plex),
}

/// 一台媒体服务器。按 `config.kind` 选用对应的接口
#[derive(uniffi::Object)]
pub struct MediaClient {
    backend: Backend,
    link: Option<Arc<ServerLink>>,
}

/// 播放器请求媒体文件、图片时要带的请求头
#[uniffi::export]
pub fn stream_headers(config: ClientConfig) -> HashMap<String, String> {
    match config.kind {
        ServerKind::Plex => {
            let mut headers = crate::plex::plex_client_headers(config.device);
            if let Some(token) = config.token {
                headers.insert("X-Plex-Token".to_string(), token);
            }
            headers
        }
        kind => crate::jellyfin::auth_headers(kind, config.token.as_deref(), &config.device),
    }
}

#[uniffi::export]
impl MediaClient {
    #[uniffi::constructor]
    pub fn new(config: ClientConfig, connection: Arc<dyn ServerConnection>) -> Self {
        let backend = match config.kind {
            ServerKind::Plex => Backend::Plex(Plex { config, connection, genre_keys: Mutex::default() }),
            _ => Backend::Jellyfin(Jellyfin { config, connection }),
        };
        Self { backend, link: None }
    }

    /// 已保存的服务器。线路由 `link` 来选，连不上时自动换一条
    #[uniffi::constructor]
    pub fn routed(link: Arc<ServerLink>) -> Self {
        let connection: Arc<dyn ServerConnection> = link.clone();
        Self { link: Some(link.clone()), ..Self::new(link.config(), connection) }
    }

    /// 向服务器问一次它公布的公网地址并记下来，换到蜂窝网络时可以改走它。
    /// 在局域网里连上之后调用；每台服务器只问一回
    pub async fn learn_remote_address(&self) {
        let Some(link) = self.link.as_ref().filter(|link| link.claim_remote_learning()) else { return };
        if let Some(remote) = self.wan_address().await {
            link.remember_remote(remote);
        }
    }

    pub fn supports_favorites(&self) -> bool {
        !self.is_fnos()
    }

    /// 服务器能否把不兼容的文件转封装/转码成 HLS
    pub fn supports_hls(&self) -> bool {
        !self.is_fnos()
    }

    /// 服务器是否支持媒体库的排序与筛选参数
    pub fn supports_library_query(&self) -> bool {
        !self.is_fnos()
    }

    pub fn stream_headers(&self) -> HashMap<String, String> {
        match &self.backend {
            Backend::Jellyfin(client) => client.headers(),
            Backend::Plex(client) => client.headers(),
        }
    }

    pub async fn libraries(&self) -> Result<Vec<MediaLibrary>, ApiError> {
        match &self.backend {
            Backend::Jellyfin(client) => client.libraries().await,
            Backend::Plex(client) => client.libraries().await,
        }
    }

    pub async fn resume_items(&self, limit: i64) -> Result<Vec<MediaItem>, ApiError> {
        match &self.backend {
            Backend::Jellyfin(client) => client.resume_items(limit).await,
            Backend::Plex(client) => client.resume_items(limit).await,
        }
    }

    pub async fn next_up(&self, limit: i64) -> Result<Vec<MediaItem>, ApiError> {
        match &self.backend {
            Backend::Jellyfin(client) => client.next_up(limit).await,
            Backend::Plex(client) => client.next_up(limit).await,
        }
    }

    pub async fn latest(&self, library_id: String, limit: i64) -> Result<Vec<MediaItem>, ApiError> {
        match &self.backend {
            Backend::Jellyfin(client) => client.latest(&library_id, limit).await,
            Backend::Plex(client) => client.latest(&library_id, limit).await,
        }
    }

    pub async fn items(&self, parent_id: String, kind: LibraryKind, query: LibraryQuery, start: i64, limit: i64) -> Result<PagedItems, ApiError> {
        match &self.backend {
            Backend::Jellyfin(client) => client.items(&parent_id, kind, &query, start, limit).await,
            Backend::Plex(client) => client.items(&parent_id, kind, &query, start, limit).await,
        }
    }

    pub async fn genres(&self, parent_id: String) -> Result<Vec<String>, ApiError> {
        match &self.backend {
            Backend::Jellyfin(client) => client.genres(&parent_id).await,
            Backend::Plex(client) => client.genres(&parent_id).await,
        }
    }

    /// 合集 / 文件夹作为 parent_id 浏览时使用的标识
    pub fn children_parent_id(&self, item_id: String) -> String {
        match &self.backend {
            Backend::Jellyfin(_) => item_id,
            Backend::Plex(_) => format!("/library/metadata/{item_id}/children"),
        }
    }

    pub async fn item(&self, id: String) -> Result<MediaItem, ApiError> {
        match &self.backend {
            Backend::Jellyfin(client) => client.item(&id).await,
            Backend::Plex(client) => client.item(&id).await,
        }
    }

    pub async fn seasons(&self, series_id: String) -> Result<Vec<MediaItem>, ApiError> {
        match &self.backend {
            Backend::Jellyfin(client) => client.seasons(&series_id).await,
            Backend::Plex(client) => client.seasons(&series_id).await,
        }
    }

    pub async fn episodes(&self, series_id: String) -> Result<Vec<MediaItem>, ApiError> {
        match &self.backend {
            Backend::Jellyfin(client) => client.episodes(&series_id).await,
            Backend::Plex(client) => client.episodes(&series_id).await,
        }
    }

    /// 单集和季按所属剧集找相似内容，所以传 `series_id ?? id`
    pub async fn similar(&self, item_id: String, limit: i64) -> Result<Vec<MediaItem>, ApiError> {
        match &self.backend {
            Backend::Jellyfin(client) => client.similar(&item_id, limit).await,
            Backend::Plex(client) => client.similar(&item_id, limit).await,
        }
    }

    pub async fn favorites(&self) -> Result<Vec<MediaItem>, ApiError> {
        match &self.backend {
            Backend::Jellyfin(client) => client.favorites().await,
            Backend::Plex(client) => client.favorites().await,
        }
    }

    pub async fn search(&self, term: String, limit: i64) -> Result<Vec<MediaItem>, ApiError> {
        match &self.backend {
            Backend::Jellyfin(client) => client.search(&term, limit).await,
            Backend::Plex(client) => client.search(&term, limit).await,
        }
    }

    /// 片头、片尾、前情、预告。服务器没有标记或请求失败时返回空数组
    pub async fn segments(&self, item_id: String) -> Vec<MediaSegment> {
        match &self.backend {
            Backend::Jellyfin(client) => client.segments(&item_id).await,
            Backend::Plex(client) => client.segments(&item_id).await,
        }
    }

    pub async fn set_played(&self, played: bool, item_id: String) -> Result<(), ApiError> {
        match &self.backend {
            Backend::Jellyfin(client) => client.set_played(played, &item_id).await,
            Backend::Plex(client) => client.set_played(played, &item_id).await,
        }
    }

    pub async fn set_favorite(&self, favorite: bool, item_id: String) -> Result<(), ApiError> {
        match &self.backend {
            Backend::Jellyfin(client) => client.set_favorite(favorite, &item_id).await,
            Backend::Plex(client) => client.set_favorite(favorite, &item_id).await,
        }
    }

    /// 服务器端转封装 / 转码后的 HLS 地址
    pub fn hls_url(&self, item_id: String, source_id: String, play_session_id: String) -> Option<String> {
        match &self.backend {
            Backend::Jellyfin(client) => client.hls_url(&item_id, &source_id, &play_session_id),
            Backend::Plex(client) => client.hls_url(&item_id, &source_id, &play_session_id),
        }
    }

    /// 上报失败不影响播放，所以不返回错误
    pub async fn report_start(&self, report: PlaybackReport) {
        match &self.backend {
            Backend::Jellyfin(client) => client.report_start(&report).await,
            Backend::Plex(client) => client.timeline(&report, "playing").await,
        }
    }

    pub async fn report_progress(&self, report: PlaybackReport) {
        match &self.backend {
            Backend::Jellyfin(client) => client.report_progress(&report).await,
            Backend::Plex(client) => client.timeline(&report, if report.is_paused { "paused" } else { "playing" }).await,
        }
    }

    pub async fn report_stop(&self, report: PlaybackReport) {
        match &self.backend {
            Backend::Jellyfin(client) => client.report_stop(&report).await,
            Backend::Plex(client) => client.timeline(&report, "stopped").await,
        }
    }

    /// 服务器公布的公网地址。只有 Jellyfin 和 Emby 有
    pub async fn wan_address(&self) -> Option<String> {
        match &self.backend {
            Backend::Jellyfin(client) => client.wan_address().await,
            Backend::Plex(_) => None,
        }
    }
}

impl MediaClient {
    fn is_fnos(&self) -> bool {
        matches!(&self.backend, Backend::Jellyfin(client) if client.config.kind == ServerKind::Fnos)
    }
}
