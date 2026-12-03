//! 按服务器和 URL 路径登记鉴权，避免反代在同域名下的其他服务收到令牌。

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use crate::url::{percent_decode, ParsedUrl};

const SCOPE_PREFIX: &str = "origin-server:";

#[derive(Clone)]
struct Registration {
    headers: HashMap<String, String>,
    allows_insecure: bool,
}

#[derive(Default)]
struct State {
    registrations: HashMap<String, HashMap<String, Registration>>,
    revoked: HashSet<String>,
    expected: HashMap<String, HashMap<String, String>>,
}

/// 发请求前要用的地址和请求头
#[derive(Debug, PartialEq, Eq, uniffi::Record)]
pub struct AuthorizedRequest {
    /// 去掉了本机用的账号标记
    pub url: String,
    pub headers: HashMap<String, String>,
}

/// 服务器用 UUID 文本标识，大小写不敏感。
#[derive(Default, uniffi::Object)]
pub struct RequestAuthRegistry {
    state: Mutex<State>,
}

#[uniffi::export]
impl RequestAuthRegistry {
    #[uniffi::constructor]
    pub fn new() -> Self {
        Self::default()
    }

    /// 登记一条线路上要带的请求头。服务器已被注销，或请求头和 `activate` 时给的不一致，就不登记。
    pub fn register(&self, base_url: String, server_id: String, headers: HashMap<String, String>, allows_insecure: bool) {
        let server = server_id.to_lowercase();
        let mut state = self.state.lock().unwrap();
        if state.revoked.contains(&server) {
            return;
        }
        let Some(key) = prefix_of(&base_url) else { return };
        let credentials = without_accept(headers);
        if state.expected.get(&server).is_some_and(|expected| *expected != credentials) {
            return;
        }
        state
            .registrations
            .entry(server)
            .or_default()
            .insert(key, Registration { headers: credentials, allows_insecure });
    }

    /// 删掉这个服务器的全部登记，之后的 `register` 不再生效，直到重新 `activate`。
    pub fn unregister(&self, server_id: String) {
        let server = server_id.to_lowercase();
        let mut state = self.state.lock().unwrap();
        state.registrations.remove(&server);
        state.expected.remove(&server);
        state.revoked.insert(server);
    }

    /// 声明这个服务器当前有效的请求头。旧令牌的登记请求之后会被忽略。
    pub fn activate(&self, server_id: String, headers: HashMap<String, String>) {
        let server = server_id.to_lowercase();
        let mut state = self.state.lock().unwrap();
        state.revoked.remove(&server);
        state.expected.insert(server, without_accept(headers));
    }

    pub fn allows_insecure(&self, url: String, server_id: Option<String>) -> bool {
        self.registration(&url, server_id).is_some_and(|found| found.allows_insecure)
    }

    /// 去掉账号标记，并给出这个地址该带的请求头。没有匹配的登记时请求头为空。
    pub fn request(&self, url: String, server_id: Option<String>) -> AuthorizedRequest {
        let headers = self.registration(&url, server_id).map(|found| found.headers).unwrap_or_default();
        let url = match ParsedUrl::parse(&url) {
            Some(mut parsed) if scoped_server_id(&parsed).is_some() => {
                parsed.fragment = None;
                parsed.to_string()
            }
            _ => url,
        };
        AuthorizedRequest { url, headers }
    }
}

impl RequestAuthRegistry {
    /// 只接受路径边界内的最长匹配。同址多账号无法由 URL 区分时不猜测令牌。
    fn registration(&self, url: &str, server_id: Option<String>) -> Option<Registration> {
        let target = prefix_of(url)?;
        let owner = server_id
            .map(|id| id.to_lowercase())
            .or_else(|| ParsedUrl::parse(url).and_then(|parsed| scoped_server_id(&parsed)));
        let state = self.state.lock().unwrap();
        let mut longest = 0;
        let mut best: Vec<&Registration> = Vec::new();
        for (id, entries) in &state.registrations {
            if owner.as_ref().is_some_and(|owner| owner != id) {
                continue;
            }
            for (key, value) in entries {
                if target != *key && !target.starts_with(&format!("{key}/")) {
                    continue;
                }
                let length = key.chars().count();
                if best.is_empty() || length > longest {
                    longest = length;
                    best = vec![value];
                } else if length == longest {
                    best.push(value);
                }
            }
        }
        let first = *best.first()?;
        if !best.iter().all(|item| item.headers == first.headers) {
            return None;
        }
        Some(Registration {
            headers: first.headers.clone(),
            allows_insecure: best.iter().all(|item| item.allows_insecure),
        })
    }
}

/// 在地址上标出它属于哪个账号。标记放在 fragment 里，只用于本机账号识别与图片缓存隔离，
/// `RequestAuthRegistry::request` 会在发请求前去掉。
#[uniffi::export]
pub fn scoped_url(url: String, server_id: String) -> String {
    let Some(mut parsed) = ParsedUrl::parse(&url) else { return url };
    parsed.fragment = Some(format!("{SCOPE_PREFIX}{server_id}"));
    parsed.to_string()
}

fn without_accept(headers: HashMap<String, String>) -> HashMap<String, String> {
    headers.into_iter().filter(|(name, _)| !name.eq_ignore_ascii_case("accept")).collect()
}

fn scoped_server_id(url: &ParsedUrl) -> Option<String> {
    let id = percent_decode(url.fragment.as_deref()?).strip_prefix(SCOPE_PREFIX)?.to_lowercase();
    is_uuid(&id).then_some(id)
}

fn is_uuid(text: &str) -> bool {
    let groups: Vec<&str> = text.split('-').collect();
    groups.len() == 5
        && groups.iter().zip([8, 4, 4, 4, 12]).all(|(group, length)| {
            group.len() == length && group.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
}

fn prefix_of(url: &str) -> Option<String> {
    let parsed = ParsedUrl::parse(url)?;
    let scheme = parsed.scheme.to_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let port = parsed.port.unwrap_or(if scheme == "https" { 443 } else { 80 });
    // 路径区分大小写，并规范化 ..，防止跳出登记路径后仍附上令牌。
    let decoded = percent_decode(&parsed.path);
    let mut segments: Vec<&str> = Vec::new();
    for segment in decoded.split('/').filter(|segment| !segment.is_empty()) {
        match segment {
            "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    let path = if segments.is_empty() { String::new() } else { format!("/{}", segments.join("/")) };
    Some(format!("{scheme}://{}:{port}{path}", parsed.host.to_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "11111111-1111-1111-1111-111111111111";
    const B: &str = "22222222-2222-2222-2222-222222222222";

    fn headers(token: &str) -> HashMap<String, String> {
        HashMap::from([("X-Emby-Token".to_string(), token.to_string())])
    }

    fn registry_with(base: &str, server: &str, token: &str) -> RequestAuthRegistry {
        let registry = RequestAuthRegistry::new();
        registry.activate(server.into(), headers(token));
        registry.register(base.into(), server.into(), headers(token), false);
        registry
    }

    fn token(registry: &RequestAuthRegistry, url: &str, server: Option<&str>) -> Option<String> {
        registry.request(url.into(), server.map(str::to_string)).headers.get("X-Emby-Token").cloned()
    }

    #[test]
    fn headers_stay_inside_the_registered_path() {
        let registry = registry_with("https://media.invalid/jellyfin", A, "t");
        assert_eq!(token(&registry, "https://media.invalid/jellyfin/Items/1", None).as_deref(), Some("t"));
        assert_eq!(token(&registry, "https://MEDIA.invalid:443/jellyfin", None).as_deref(), Some("t"));
        assert_eq!(token(&registry, "https://media.invalid/jellyfin2/Items/1", None), None);
        assert_eq!(token(&registry, "https://media.invalid/other", None), None);
        assert_eq!(token(&registry, "https://media.invalid/Jellyfin/Items/1", None), None);
        assert_eq!(token(&registry, "http://media.invalid/jellyfin/Items/1", None), None);
        assert_eq!(token(&registry, "https://media.invalid:8443/jellyfin/Items/1", None), None);
    }

    #[test]
    fn dot_segments_cannot_escape_the_registered_path() {
        let registry = registry_with("https://media.invalid/jellyfin", A, "t");
        assert_eq!(token(&registry, "https://media.invalid/jellyfin/../admin", None), None);
        assert_eq!(token(&registry, "https://media.invalid/jellyfin/%2e%2e/admin", None), None);
        assert_eq!(token(&registry, "https://media.invalid/jellyfin/./Items/../Items/1", None).as_deref(), Some("t"));
    }

    #[test]
    fn same_address_with_two_accounts_needs_a_scope() {
        let registry = registry_with("https://media.invalid", A, "a");
        registry.activate(B.into(), headers("b"));
        registry.register("https://media.invalid".into(), B.into(), headers("b"), true);

        let url = "https://media.invalid/Items/1/Images/Primary";
        assert_eq!(token(&registry, url, None), None);
        assert_eq!(token(&registry, url, Some(A)).as_deref(), Some("a"));
        assert_eq!(token(&registry, url, Some(&B.to_uppercase())).as_deref(), Some("b"));

        let scoped = scoped_url(url.into(), B.to_uppercase());
        assert_eq!(scoped, format!("{url}#origin-server:{}", B.to_uppercase()));
        let request = registry.request(scoped.clone(), None);
        assert_eq!(request.url, url);
        assert_eq!(request.headers, headers("b"));
        assert!(registry.allows_insecure(scoped, None));
        assert!(!registry.allows_insecure(url.into(), Some(A.into())));
        assert!(!registry.allows_insecure(url.into(), None));
    }

    #[test]
    fn longest_prefix_wins() {
        let registry = registry_with("https://media.invalid", A, "root");
        registry.activate(B.into(), headers("nested"));
        registry.register("https://media.invalid/emby".into(), B.into(), headers("nested"), false);
        assert_eq!(token(&registry, "https://media.invalid/emby/Items/1", None).as_deref(), Some("nested"));
        assert_eq!(token(&registry, "https://media.invalid/Items/1", None).as_deref(), Some("root"));
    }

    #[test]
    fn unregister_blocks_late_registrations_until_reactivated() {
        let registry = registry_with("https://media.invalid", A, "t");
        registry.unregister(A.into());
        assert_eq!(token(&registry, "https://media.invalid/Items/1", None), None);

        registry.register("https://media.invalid".into(), A.into(), headers("t"), false);
        assert_eq!(token(&registry, "https://media.invalid/Items/1", None), None);

        registry.activate(A.into(), headers("new"));
        registry.register("https://media.invalid".into(), A.into(), headers("t"), false);
        assert_eq!(token(&registry, "https://media.invalid/Items/1", None), None);
        registry.register("https://media.invalid".into(), A.into(), headers("new"), false);
        assert_eq!(token(&registry, "https://media.invalid/Items/1", None).as_deref(), Some("new"));
    }

    #[test]
    fn accept_is_not_a_credential() {
        let registry = RequestAuthRegistry::new();
        let mut sent = headers("t");
        sent.insert("accept".into(), "application/json".into());
        registry.activate(A.into(), headers("t"));
        registry.register("http://10.0.0.2:8096".into(), A.into(), sent, false);
        assert_eq!(registry.request("http://10.0.0.2:8096/Items".into(), None).headers, headers("t"));
    }

    #[test]
    fn foreign_fragments_and_schemes_are_left_alone() {
        let registry = registry_with("https://media.invalid", A, "t");
        let request = registry.request("https://media.invalid/a#section".into(), None);
        assert_eq!(request.url, "https://media.invalid/a#section");
        assert_eq!(request.headers, headers("t"));
        let other = registry.request("file:///tmp/a.mp4".into(), None);
        assert_eq!(other.url, "file:///tmp/a.mp4");
        assert!(other.headers.is_empty());
    }
}
