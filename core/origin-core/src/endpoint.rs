//! 服务器地址的判断和改写。
//!
//! 传进来和传出去的都是完整的 URL 字符串。解析不了的地址原样返回，由调用方照旧处理。

use std::net::{Ipv4Addr, Ipv6Addr};

use crate::url::{percent_decode, ParsedUrl};

/// 主机名本身就是 IPv4 或 IPv6 地址，而不是域名。带网卡后缀的 IPv6 不算。
#[uniffi::export]
pub fn is_literal_ip(host: String) -> bool {
    host.parse::<Ipv4Addr>().is_ok() || host.parse::<Ipv6Addr>().is_ok()
}

/// 出了局域网就连不上的地址：私有网段、链路本地、唯一本地和环回。域名一律返回 false。
#[uniffi::export]
pub fn is_private_host(host: String) -> bool {
    if let Ok(v4) = host.parse::<Ipv4Addr>() {
        let [a, b, _, _] = v4.octets();
        return a == 10 || a == 127 || (a == 169 && b == 254) || (a == 192 && b == 168) || (a == 172 && (16..=31).contains(&b));
    }
    if let Ok(v6) = host.parse::<Ipv6Addr>() {
        let bytes = v6.octets();
        return (bytes[0] == 0xfe && bytes[1] & 0xc0 == 0x80)
            || bytes[0] & 0xfe == 0xfc
            || v6.is_unspecified()
            || v6.is_loopback();
    }
    false
}

/// 用户输入的服务器地址：去掉首尾空白，没写协议时补 `http://`，去掉末尾的斜杠。
/// 空输入返回 None。结果是否是合法 URL 由调用方用平台的解析器判断。
#[uniffi::export]
pub fn normalize_server_address(input: String) -> Option<String> {
    let mut text = input.trim().to_string();
    if text.is_empty() {
        return None;
    }
    let lower = text.to_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        text = format!("http://{text}");
    }
    while text.ends_with('/') {
        text.pop();
    }
    Some(text)
}

/// 去掉查询串里的登录令牌（`api_key`、`apikey`、`X-Plex-Token`）。播放和下载改走请求头。
/// 其余参数的写法保持原样。
#[uniffi::export]
pub fn strip_credentials(url: String) -> String {
    const SECRETS: [&str; 3] = ["api_key", "apikey", "x-plex-token"];
    let Some(mut parsed) = ParsedUrl::parse(&url) else { return url };
    let Some(query) = parsed.query.as_deref().filter(|query| !query.is_empty()) else { return url };
    let items: Vec<&str> = query.split('&').collect();
    let kept: Vec<&str> = items
        .iter()
        .copied()
        .filter(|item| {
            let name = percent_decode(item.split('=').next().unwrap_or("")).to_lowercase();
            !SECRETS.contains(&name.as_str())
        })
        .collect();
    if kept.len() == items.len() {
        return url;
    }
    parsed.query = if kept.is_empty() { None } else { Some(kept.join("&")) };
    parsed.to_string()
}

/// 保存用户填写的域名。只有对方本来就是 IP 时，才记下实际连上的地址。
/// 端口、协议和路径取实际连上的那个。
#[uniffi::export]
pub fn address_to_store(entered: String, reached: String) -> String {
    let Some(entered_url) = ParsedUrl::parse(&entered) else { return reached };
    if is_literal_ip(entered_url.host_key()) {
        return reached;
    }
    let Some(mut result) = ParsedUrl::parse(&reached) else { return entered };
    result.host = entered_url.host;
    result.to_string()
}

/// 把已经生成的播放地址改到当前选中的线路上。
///
/// 协议、主机和端口换成线路的。`source_bases` 是这个地址可能出自的各条线路；
/// 地址落在其中某条的路径之下时，把那段路径前缀也换成线路的路径，查询串和片段不动。
#[uniffi::export]
pub fn redirect_url(url: String, route: String, source_bases: Vec<String>) -> String {
    let (Some(original), Some(target)) = (ParsedUrl::parse(&url), ParsedUrl::parse(&route)) else {
        return url;
    };
    let mut result = original.clone();
    result.scheme = target.scheme.clone();
    result.host = target.host.clone();
    result.port = target.port;

    let mut candidates = vec![target.clone()];
    candidates.extend(source_bases.iter().filter_map(|base| ParsedUrl::parse(base)));
    // 取路径最长的那条；一样长时用排在前面的
    let mut source: Option<&ParsedUrl> = None;
    for base in &candidates {
        if original.host_key() != base.host_key()
            || original.scheme != base.scheme
            || original.effective_port() != base.effective_port()
        {
            continue;
        }
        let prefix = base.path.trim_matches('/');
        let inside = prefix.is_empty()
            || original.path == format!("/{prefix}")
            || original.path.starts_with(&format!("/{prefix}/"));
        if !inside {
            continue;
        }
        if source.map_or(true, |best| best.path.chars().count() < base.path.chars().count()) {
            source = Some(base);
        }
    }
    if let Some(source) = source {
        let prefix = source.path.trim_end_matches('/');
        let destination = target.path.trim_end_matches('/');
        let rest: String = original.path.chars().skip(prefix.chars().count()).collect();
        result.path = format!("{destination}{rest}");
    }
    result.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn redirect(url: &str, route: &str, bases: &[&str]) -> String {
        redirect_url(url.into(), route.into(), bases.iter().map(|base| base.to_string()).collect())
    }

    #[test]
    fn backup_route_replaces_prefix_and_preserves_query() {
        let original = "https://primary.invalid/jellyfin/Videos/123/stream?static=true";
        for route in ["https://backup.invalid/media", "https://primary.invalid/media"] {
            let host = ParsedUrl::parse(route).unwrap().host;
            assert_eq!(
                redirect(original, route, &["https://primary.invalid/jellyfin"]),
                format!("https://{host}/media/Videos/123/stream?static=true")
            );
        }
    }

    #[test]
    fn redirect_switches_scheme_and_port_with_the_route() {
        assert_eq!(
            redirect("http://192.168.1.5:8096/Videos/1/stream?static=true", "https://nas.example.invalid", &["http://192.168.1.5:8096"]),
            "https://nas.example.invalid/Videos/1/stream?static=true"
        );
        assert_eq!(
            redirect("https://nas.example.invalid/Videos/1/stream", "http://192.168.1.5:8096", &["https://nas.example.invalid"]),
            "http://192.168.1.5:8096/Videos/1/stream"
        );
    }

    #[test]
    fn redirect_keeps_path_when_url_is_outside_every_base() {
        assert_eq!(
            redirect("https://cdn.invalid/art/1.jpg", "https://backup.invalid/media", &["https://primary.invalid/jellyfin"]),
            "https://backup.invalid/art/1.jpg"
        );
        // 路径只是字面上有相同开头，不算在这条线路之下
        assert_eq!(
            redirect("https://primary.invalid/jellyfin2/x", "https://backup.invalid/media", &["https://primary.invalid/jellyfin"]),
            "https://backup.invalid/jellyfin2/x"
        );
    }

    #[test]
    fn redirect_prefers_the_longest_matching_base() {
        assert_eq!(
            redirect(
                "https://primary.invalid/a/b/Items/1",
                "https://backup.invalid/m",
                &["https://primary.invalid/a", "https://primary.invalid/a/b"]
            ),
            "https://backup.invalid/m/Items/1"
        );
    }

    #[test]
    fn redirect_handles_ipv6_routes_and_unparseable_input() {
        assert_eq!(
            redirect("http://nas.invalid:8096/Items/1?x=1", "http://[fe80::1%25en0]:8096", &["http://nas.invalid:8096"]),
            "http://[fe80::1%25en0]:8096/Items/1?x=1"
        );
        assert_eq!(redirect("not a url", "https://backup.invalid", &[]), "not a url");
        assert_eq!(redirect("https://a.invalid/x", "nonsense", &[]), "https://a.invalid/x");
    }

    #[test]
    fn literal_and_private_hosts() {
        for host in ["192.168.1.1", "10.0.0.1", "172.16.0.1", "172.31.255.1", "127.0.0.1", "169.254.1.1", "::1", "fe80::1", "fd00::1", "fc00::1"] {
            assert!(is_literal_ip(host.into()), "{host}");
            assert!(is_private_host(host.into()), "{host}");
        }
        for host in ["8.8.8.8", "172.32.0.1", "192.169.0.1", "2001:db8::1"] {
            assert!(is_literal_ip(host.into()), "{host}");
            assert!(!is_private_host(host.into()), "{host}");
        }
        for host in ["nas.local", "example.invalid", "", "1.2.3", "fe80::1%en0", "192.168.1.1:8096"] {
            assert!(!is_literal_ip(host.into()), "{host}");
            assert!(!is_private_host(host.into()), "{host}");
        }
    }

    #[test]
    fn normalizes_typed_addresses() {
        let cases = [
            ("  nas.local:8096/ ", Some("http://nas.local:8096")),
            ("HTTPS://Example.invalid///", Some("HTTPS://Example.invalid")),
            ("http://10.0.0.2", Some("http://10.0.0.2")),
            ("   ", None),
        ];
        for (input, expected) in cases {
            assert_eq!(normalize_server_address(input.into()).as_deref(), expected, "{input:?}");
        }
    }

    #[test]
    fn strips_only_credentials() {
        let cases = [
            ("https://a.invalid/v?static=true&api_key=abc", "https://a.invalid/v?static=true"),
            ("https://a.invalid/v?X-Plex-Token=abc", "https://a.invalid/v"),
            ("https://a.invalid/v?ApiKey=abc&x=%2F&y", "https://a.invalid/v?x=%2F&y"),
            ("https://a.invalid/v?x=1#frag", "https://a.invalid/v?x=1#frag"),
            ("https://a.invalid/v", "https://a.invalid/v"),
            ("file:///tmp/a.mp4", "file:///tmp/a.mp4"),
        ];
        for (input, expected) in cases {
            assert_eq!(strip_credentials(input.into()), expected, "{input}");
        }
    }

    #[test]
    fn stores_the_typed_domain_but_the_reached_ip() {
        assert_eq!(
            address_to_store("http://nas.example.invalid".into(), "https://nas.example.invalid:8920".into()),
            "https://nas.example.invalid:8920"
        );
        assert_eq!(
            address_to_store("http://nas.example.invalid".into(), "http://203.0.113.5:8096".into()),
            "http://nas.example.invalid:8096"
        );
        assert_eq!(
            address_to_store("http://192.168.1.5".into(), "http://192.168.1.5:8096".into()),
            "http://192.168.1.5:8096"
        );
    }
}
