//! 一台服务器有几条线路时，当前走哪一条。
//!
//! 选中的线路记在内存里，网络一变就作废重选。请求像是网络不通时换下一条再试一次。
//! 探测某个地址有没有应答、真正发请求都交给平台。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::account::{account_line_candidates, ServerAccount};
use crate::client::{stream_headers, ClientConfig};
use crate::endpoint::{is_private_host, redirect_url};
use crate::http::{join_url, HttpRequest, HttpResponse, HttpTransport, ServerConnection, TransportError};
use crate::models::{DeviceInfo, ServerKind};
use crate::platform::KeyValueStore;
use crate::plex::plex_servers;
use crate::request_auth::RequestAuthRegistry;
use crate::url::ParsedUrl;

/// 探测一个地址上有没有服务器在应答
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait RouteProber: Send + Sync {
    async fn responds(&self, url: String, timeout: f64, allows_insecure_tls: bool) -> bool;
}

const REMEMBERED_KEY: &str = "origin.remoteEndpoints";

#[derive(Default)]
struct Routes {
    generation: u64,
    /// 保存的地址 → 这一轮选中的线路
    chosen: HashMap<String, String>,
    /// 这一轮里试过、连不上的线路
    excluded: HashMap<String, HashSet<String>>,
    network: Option<String>,
}

/// 各服务器当前选用的线路
#[derive(uniffi::Object)]
pub struct RouteTable {
    store: Arc<dyn KeyValueStore>,
    prober: Arc<dyn RouteProber>,
    state: Mutex<Routes>,
}

impl RouteTable {
    fn remembered_map(&self) -> HashMap<String, Vec<String>> {
        self.store.text(REMEMBERED_KEY.to_string()).and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
    }
}

#[uniffi::export]
impl RouteTable {
    #[uniffi::constructor]
    pub fn new(store: Arc<dyn KeyValueStore>, prober: Arc<dyn RouteProber>) -> Self {
        Self { store, prober, state: Mutex::default() }
    }

    /// 已经选好的线路。还没选过，或网络变过之后返回 None
    pub fn cached(&self, url: String) -> Option<String> {
        self.state.lock().unwrap().chosen.get(&url).cloned()
    }

    /// 按顺序试：保存的地址、备用线路、以前记下的公网地址。第一个有应答的胜出，都不通时仍用保存的地址
    pub async fn resolve(&self, url: String, timeout: f64, allows_insecure_tls: bool, alternates: Vec<String>) -> String {
        let (seen, excluded) = {
            let state = self.state.lock().unwrap();
            if let Some(chosen) = state.chosen.get(&url) {
                return chosen.clone();
            }
            (state.generation, state.excluded.get(&url).cloned().unwrap_or_default())
        };
        let mut ordered: Vec<String> = Vec::new();
        for candidate in std::iter::once(url.clone()).chain(alternates).chain(self.remembered(url.clone())) {
            if !ordered.contains(&candidate) && !excluded.contains(&candidate) {
                ordered.push(candidate);
            }
        }
        let budget = timeout.clamp(4.0, 8.0);
        let mut chosen = url.clone();
        for candidate in ordered {
            if self.prober.responds(candidate.clone(), budget, allows_insecure_tls).await {
                chosen = candidate;
                break;
            }
        }
        let mut state = self.state.lock().unwrap();
        // 探测期间网络变了，这次的结果不能留
        if state.generation == seen {
            state.chosen.insert(url, chosen.clone());
        }
        chosen
    }

    /// 丢掉已经选中的线路。上次连不上时记下的结果，服务器恢复后不能再沿用
    pub fn invalidate_all(&self) {
        let mut state = self.state.lock().unwrap();
        state.generation += 1;
        state.chosen.clear();
        state.excluded.clear();
    }

    /// 这台服务器重新选线路。`excluding` 是刚才连不上的那条，这一轮不再试它
    pub fn invalidate(&self, url: String, excluding: Option<String>) {
        let mut state = self.state.lock().unwrap();
        state.chosen.remove(&url);
        if let Some(failed) = excluding {
            state.excluded.entry(url).or_default().insert(failed);
        }
    }

    /// 在局域网连上后记下公网地址，换到蜂窝网络时还能再试
    pub fn remember(&self, remote: String, stored: String) {
        let (Some(remote_url), Some(stored_url)) = (ParsedUrl::parse(&remote), ParsedUrl::parse(&stored)) else { return };
        if is_private_host(remote_url.host_key()) {
            return;
        }
        if remote_url.host_key() == stored_url.host_key() && remote_url.port == stored_url.port && remote_url.scheme == stored_url.scheme {
            return;
        }
        let mut map = self.remembered_map();
        let list = map.entry(stored).or_default();
        if list.contains(&remote) {
            return;
        }
        list.push(remote);
        self.store.set_text(REMEMBERED_KEY.to_string(), serde_json::to_string(&map).ok());
    }

    pub fn remembered(&self, stored: String) -> Vec<String> {
        self.remembered_map().remove(&stored).unwrap_or_default()
    }

    /// 平台在网络变化时调用。`signature` 概括当前的网络：通不通、有哪些网卡。
    /// 和上次不一样就全部重选，返回 true。
    pub fn network_changed(&self, signature: String) -> bool {
        let mut state = self.state.lock().unwrap();
        let previous = state.network.replace(signature.clone());
        if previous.is_none() || previous.as_deref() == Some(signature.as_str()) {
            return false;
        }
        state.generation += 1;
        state.chosen.clear();
        state.excluded.clear();
        true
    }
}

/// 到一台已保存服务器的连接：选线路、登记登录头、连不上时换一条再试
#[derive(uniffi::Object)]
pub struct ServerLink {
    account: ServerAccount,
    config: ClientConfig,
    stored: String,
    headers: HashMap<String, String>,
    routes: Arc<RouteTable>,
    auth: Arc<RequestAuthRegistry>,
    transport: Arc<dyn HttpTransport>,
    directory: Arc<dyn HttpTransport>,
    fetched_remotes: AtomicBool,
    learned_remote: AtomicBool,
}

impl ServerLink {
    pub(crate) fn config(&self) -> ClientConfig {
        self.config.clone()
    }

    fn backups(&self) -> Vec<String> {
        self.account.backup_lines.iter().map(|line| line.url.clone()).collect()
    }

    fn register(&self, route: &str) {
        self.auth.register(route.to_string(), self.account.id.clone(), self.headers.clone(), self.account.advanced.allows_insecure_tls);
    }

    async fn pick(&self, alternates: Vec<String>) -> String {
        let advanced = &self.account.advanced;
        let route = self.routes.resolve(self.stored.clone(), advanced.timeout, advanced.allows_insecure_tls, alternates).await;
        self.register(&route);
        route
    }

    /// Plex 云端保存了远程和中继地址，要用账号令牌去取。每次打开只取一回
    async fn alternates(&self) -> Vec<String> {
        if self.config.kind == ServerKind::Plex && !self.fetched_remotes.swap(true, Ordering::SeqCst) {
            if let (Some(token), Some(machine)) = (self.config.token.clone(), self.config.machine_id.clone()) {
                let had = self.routes.remembered(self.stored.clone()).len();
                if let Ok(servers) = plex_servers(self.directory.clone(), self.config.device.clone(), token).await {
                    for server in servers.into_iter().filter(|server| server.client_identifier == machine) {
                        for connection in server.connections {
                            self.routes.remember(connection.uri, self.stored.clone());
                        }
                    }
                }
                if self.routes.remembered(self.stored.clone()).len() != had {
                    self.routes.invalidate(self.stored.clone(), None);
                }
            }
        }
        let mut list = self.backups();
        list.extend(self.routes.remembered(self.stored.clone()));
        list
    }

    async fn attempt(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError> {
        let mut absolute = request.clone();
        absolute.url = join_url(self.current(), request.url.clone());
        self.transport.send(absolute).await
    }

    fn current(&self) -> String {
        self.routes.cached(self.stored.clone()).unwrap_or_else(|| self.stored.clone())
    }

    /// 局域网连上后记下服务器公布的公网地址，蜂窝网络下可以改走它。只记一回
    pub(crate) fn claim_remote_learning(&self) -> bool {
        self.config.kind != ServerKind::Plex && !self.learned_remote.swap(true, Ordering::SeqCst)
    }

    pub(crate) fn remember_remote(&self, remote: String) {
        self.routes.remember(remote.clone(), self.stored.clone());
        self.routes.remember(remote, self.account.base_url.clone());
    }
}

#[uniffi::export]
impl ServerLink {
    /// `transport` 向这台服务器发请求，按账号的设置决定要不要放过证书；`directory` 用来问 plex.tv
    #[uniffi::constructor]
    pub fn new(
        account: ServerAccount,
        token: Option<String>,
        device: DeviceInfo,
        routes: Arc<RouteTable>,
        auth: Arc<RequestAuthRegistry>,
        transport: Arc<dyn HttpTransport>,
        directory: Arc<dyn HttpTransport>,
    ) -> Self {
        let config = ClientConfig {
            kind: account.kind,
            server_id: account.id.clone(),
            user_id: account.user_id.clone(),
            token,
            machine_id: account.machine_id.clone(),
            device,
        };
        Self {
            stored: account.connection_url().to_string(),
            headers: stream_headers(config.clone()),
            account,
            config,
            routes,
            auth,
            transport,
            directory,
            fetched_remotes: AtomicBool::new(false),
            learned_remote: AtomicBool::new(false),
        }
    }

    /// 播放器请求媒体文件、图片时要带的请求头
    pub fn stream_headers(&self) -> HashMap<String, String> {
        self.headers.clone()
    }

    /// 当前线路的地址
    pub fn base_url(&self) -> String {
        self.current()
    }

    /// 给这台服务器的每条线路登记登录头。图片可能在任何请求之前就开始加载
    pub fn activate(&self) {
        self.auth.activate(self.account.id.clone(), self.headers.clone());
        for line in account_line_candidates(self.account.clone()) {
            self.register(&line.url);
        }
    }

    /// 按当前网络选一条能连上的线路，后面的请求和播放地址都走它
    pub async fn prepare(&self) -> String {
        self.pick(self.backups()).await
    }

    /// 把服务器给的播放、字幕或下载地址改到当前线路上
    pub async fn redirect(&self, url: String) -> String {
        let route = self.prepare().await;
        let mut bases: Vec<String> = account_line_candidates(self.account.clone()).into_iter().map(|line| line.url).collect();
        bases.extend(self.routes.remembered(self.stored.clone()));
        redirect_url(url, route, bases)
    }
}

#[async_trait::async_trait]
impl ServerConnection for ServerLink {
    fn base_url(&self) -> String {
        self.current()
    }

    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
        let alternates = self.alternates().await;
        let first = self.pick(alternates.clone()).await;
        let error = match self.attempt(&request).await {
            Err(error @ TransportError::Unreachable { .. }) => error,
            other => return other,
        };
        self.routes.invalidate(self.stored.clone(), Some(first.clone()));
        let second = self.pick(alternates).await;
        if second == first {
            return Err(error);
        }
        self.attempt(&request).await
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// 只有登记过的地址有应答，并记下探测过哪些
    #[derive(Default)]
    pub struct FakeNetwork {
        pub reachable: Mutex<HashSet<String>>,
        pub probed: Mutex<Vec<String>>,
        pub requested: Mutex<Vec<String>>,
    }

    impl FakeNetwork {
        pub fn new(reachable: &[&str]) -> Arc<Self> {
            let network = Self::default();
            network.set(reachable);
            Arc::new(network)
        }

        pub fn set(&self, reachable: &[&str]) {
            *self.reachable.lock().unwrap() = reachable.iter().map(|url| url.to_string()).collect();
        }

        fn up(&self, url: &str) -> bool {
            self.reachable.lock().unwrap().iter().any(|base| url.starts_with(base.as_str()))
        }
    }

    #[async_trait::async_trait]
    impl RouteProber for FakeNetwork {
        async fn responds(&self, url: String, _timeout: f64, _allows_insecure_tls: bool) -> bool {
            self.probed.lock().unwrap().push(url.clone());
            self.up(&url)
        }
    }

    #[async_trait::async_trait]
    impl HttpTransport for FakeNetwork {
        async fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
            self.requested.lock().unwrap().push(request.url.clone());
            if request.url.contains("plex.tv") {
                let body = r#"[{"name":"家","provides":"server","clientIdentifier":"machine-1","connections":[{"uri":"https://relay.plex.invalid:8443","local":false,"relay":true}]}]"#;
                return Ok(HttpResponse { status: 200, body: body.as_bytes().to_vec() });
            }
            if self.up(&request.url) {
                Ok(HttpResponse { status: 200, body: b"{}".to_vec() })
            } else {
                Err(TransportError::Unreachable { code: -1004, message: "连不上".into() })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::FakeNetwork;
    use super::*;
    use crate::account::tests::account;
    use crate::account::ServerLine;
    use crate::platform::testing::MemoryStore;
    use futures_executor::block_on;

    const HOME: &str = "http://192.168.1.5:8096";
    const AWAY: &str = "https://nas.example.invalid";

    fn table(network: &Arc<FakeNetwork>) -> Arc<RouteTable> {
        Arc::new(RouteTable::new(MemoryStore::new(), network.clone()))
    }

    fn device() -> DeviceInfo {
        DeviceInfo {
            client_name: "Origin".into(),
            device_name: "测试".into(),
            device_id: "device".into(),
            version: "1".into(),
            model: "Mac".into(),
            platform: "macOS".into(),
            system_version: "26".into(),
        }
    }

    fn link(network: &Arc<FakeNetwork>, routes: &Arc<RouteTable>, kind: ServerKind) -> (ServerLink, Arc<RequestAuthRegistry>) {
        let mut saved = account(1, "me");
        saved.kind = kind;
        saved.base_url = HOME.into();
        saved.machine_id = Some("machine-1".into());
        saved.backup_lines = vec![ServerLine { id: crate::account::tests::id(9), name: "外网".into(), url: AWAY.into() }];
        let auth = Arc::new(RequestAuthRegistry::new());
        let link = ServerLink::new(saved, Some("token".into()), device(), routes.clone(), auth.clone(), network.clone(), network.clone());
        (link, auth)
    }

    fn get(path: &str) -> HttpRequest {
        HttpRequest { url: path.into(), method: "GET".into(), headers: HashMap::new(), body: None, timeout: None }
    }

    #[test]
    fn first_answering_line_wins_and_is_kept() {
        let network = FakeNetwork::new(&[AWAY]);
        let routes = table(&network);
        let chosen = block_on(routes.resolve(HOME.into(), 20.0, false, vec![AWAY.into()]));
        assert_eq!(chosen, AWAY);
        assert_eq!(*network.probed.lock().unwrap(), [HOME, AWAY]);
        assert_eq!(routes.cached(HOME.into()).as_deref(), Some(AWAY));
        // 选好之后不再探测
        block_on(routes.resolve(HOME.into(), 20.0, false, vec![AWAY.into()]));
        assert_eq!(network.probed.lock().unwrap().len(), 2);
    }

    #[test]
    fn nothing_answering_falls_back_to_the_saved_address() {
        let network = FakeNetwork::new(&[]);
        let routes = table(&network);
        assert_eq!(block_on(routes.resolve(HOME.into(), 4.0, false, vec![AWAY.into()])), HOME);
    }

    #[test]
    fn network_change_drops_every_choice() {
        let network = FakeNetwork::new(&[HOME]);
        let routes = table(&network);
        block_on(routes.resolve(HOME.into(), 4.0, false, vec![]));
        assert!(!routes.network_changed("wifi".into()));
        assert!(routes.cached(HOME.into()).is_some());
        assert!(!routes.network_changed("wifi".into()));
        assert!(routes.network_changed("cellular".into()));
        assert_eq!(routes.cached(HOME.into()), None);

        routes.invalidate(HOME.into(), Some(HOME.into()));
        network.set(&[HOME, AWAY]);
        // 刚才连不上的那条这一轮跳过
        assert_eq!(block_on(routes.resolve(HOME.into(), 4.0, false, vec![AWAY.into()])), AWAY);
        routes.invalidate_all();
        assert_eq!(block_on(routes.resolve(HOME.into(), 4.0, false, vec![AWAY.into()])), HOME);
    }

    #[test]
    fn remembers_only_public_addresses_that_differ() {
        let network = FakeNetwork::new(&[]);
        let routes = table(&network);
        routes.remember("http://10.0.0.2:8096".into(), HOME.into());
        routes.remember(HOME.into(), HOME.into());
        routes.remember("乱写".into(), HOME.into());
        assert!(routes.remembered(HOME.into()).is_empty());
        routes.remember(AWAY.into(), HOME.into());
        routes.remember(AWAY.into(), HOME.into());
        assert_eq!(routes.remembered(HOME.into()), [AWAY]);
        assert!(routes.remembered(AWAY.into()).is_empty());

        network.set(&[AWAY]);
        assert_eq!(block_on(routes.resolve(HOME.into(), 4.0, false, vec![])), AWAY);
    }

    #[test]
    fn request_moves_to_the_backup_line_when_the_first_drops() {
        let network = FakeNetwork::new(&[HOME, AWAY]);
        let routes = table(&network);
        let (link, auth) = link(&network, &routes, ServerKind::Jellyfin);
        assert_eq!(block_on(link.send(get("/Items"))).unwrap().status, 200);
        assert_eq!(ServerConnection::base_url(&link), HOME);

        // 出门了：探测时还通，发请求时已经断了
        network.set(&[AWAY]);
        assert_eq!(block_on(link.send(get("/Items"))).unwrap().status, 200);
        assert_eq!(ServerConnection::base_url(&link), AWAY);
        assert_eq!(network.requested.lock().unwrap().last().unwrap(), "https://nas.example.invalid/Items");
        // 新线路上也带登录头
        let authorized = auth.request(format!("{AWAY}/Videos/1/stream"), None);
        assert!(!authorized.headers.is_empty());

        network.set(&[]);
        assert!(matches!(block_on(link.send(get("/Items"))), Err(TransportError::Unreachable { .. })));
    }

    #[test]
    fn playback_urls_follow_the_current_line() {
        let network = FakeNetwork::new(&[AWAY]);
        let routes = table(&network);
        let (link, auth) = link(&network, &routes, ServerKind::Emby);
        link.activate();
        assert!(!auth.request(format!("{HOME}/Items/1/Images/Primary"), None).headers.is_empty());
        let moved = block_on(link.redirect(format!("{HOME}/Videos/1/stream?static=true")));
        assert_eq!(moved, format!("{AWAY}/Videos/1/stream?static=true"));
    }

    #[test]
    fn plex_asks_the_cloud_for_remote_addresses_once() {
        let network = FakeNetwork::new(&["https://relay.plex.invalid:8443"]);
        let routes = table(&network);
        let (link, _) = link(&network, &routes, ServerKind::Plex);
        assert_eq!(block_on(link.send(get("/library/sections"))).unwrap().status, 200);
        assert_eq!(ServerConnection::base_url(&link), "https://relay.plex.invalid:8443");
        block_on(link.send(get("/library/sections"))).unwrap();
        let asked = network.requested.lock().unwrap().iter().filter(|url| url.contains("plex.tv")).count();
        assert_eq!(asked, 1);
    }
}
