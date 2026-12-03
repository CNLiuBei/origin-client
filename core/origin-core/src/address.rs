//! 添加服务器时，把用户填的主机、端口、路径拼成要尝试的地址。

use std::net::Ipv6Addr;

use crate::http::encode_component;
use crate::url::{percent_decode, ParsedUrl};

/// 手动填写地址时的协议。自动会在连接时按端口和主机决定试 HTTP、HTTPS，或两种都试。
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum ServerScheme {
    Automatic,
    Http,
    Https,
}

/// 地址表单里的四栏
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct AddressParts {
    pub host: String,
    /// 不带开头的斜杠
    pub path: String,
    /// 没填时为空
    pub port: String,
    pub scheme: ServerScheme,
}

/// 连接时按顺序尝试的地址。指定 HTTP 或 HTTPS 时只生成该协议。
/// 自动且写了端口：443、8443、8920 只用 HTTPS，80 只用 HTTP，其余先 HTTP 再 HTTPS。
/// 自动且没写端口：域名先试 HTTPS，IP、localhost 和局域网主机名先试 HTTP 与默认端口。
#[uniffi::export]
pub fn probe_urls(parts: AddressParts, alternate_ports: Vec<u16>) -> Vec<String> {
    let AddressParts { host, path, port, scheme } = &parts;
    let on_port = |port: &str, https: bool| make_url(host, path, port, https);
    let alternates = |https: bool| -> Vec<String> {
        if !normalized_path(path).is_empty() {
            return Vec::new();
        }
        alternate_ports.iter().filter_map(|port| on_port(&port.to_string(), https)).collect()
    };
    let urls: Vec<String> = match scheme {
        ServerScheme::Http => {
            let Some(primary) = on_port(port, false) else { return Vec::new() };
            let extras = if port_number(port).is_none() { alternates(false) } else { Vec::new() };
            std::iter::once(primary).chain(extras).collect()
        }
        ServerScheme::Https => on_port(port, true).into_iter().collect(),
        ServerScheme::Automatic => match port_number(port) {
            Some(443 | 8443 | 8920) => on_port(port, true).into_iter().collect(),
            Some(80) => on_port(port, false).into_iter().collect(),
            Some(_) => [false, true].into_iter().filter_map(|https| on_port(port, https)).collect(),
            None => {
                let secure = on_port("", true);
                let plain = on_port("", false);
                if prefers_secure_first(host) {
                    secure.into_iter().chain(alternates(false)).chain(plain).collect()
                } else {
                    alternates(false).into_iter().chain(plain).chain(secure).collect()
                }
            }
        },
    };
    let mut unique: Vec<String> = Vec::new();
    for url in urls {
        if !unique.contains(&url) {
            unique.push(url);
        }
    }
    unique
}

/// 把粘进「主机」的完整地址拆开。普通主机名原样保留。
/// 只有原文带 `http://` 或 `https://` 时才改协议，否则保持原来的选择。
#[uniffi::export]
pub fn absorb_address(parts: AddressParts) -> AddressParts {
    let Some(parsed) = parse_pasted(&parts.host) else { return parts };
    let had_scheme = parts.host.contains("://");
    let mut result = parts;
    result.host = parsed.host;
    if !parsed.path.is_empty() {
        result.path = parsed.path;
    }
    if had_scheme {
        result.port = parsed.port;
        result.scheme = parsed.scheme;
    } else if !parsed.port.is_empty() {
        result.port = parsed.port;
    }
    result
}

/// 把已保存的地址拆回表单的四栏。不是合法地址时各栏为空
#[uniffi::export]
pub fn address_parts(url: String) -> AddressParts {
    let Some(parsed) = ParsedUrl::parse(&url) else {
        return AddressParts { host: String::new(), path: String::new(), port: String::new(), scheme: ServerScheme::Http };
    };
    AddressParts {
        host: percent_decode(&parsed.host),
        path: percent_decode(parsed.path.trim_start_matches('/')),
        port: parsed.port.map(|port| port.to_string()).unwrap_or_default(),
        scheme: if parsed.scheme.eq_ignore_ascii_case("https") { ServerScheme::Https } else { ServerScheme::Http },
    }
}

/// 两个地址填进表单后是否一样
#[uniffi::export]
pub fn same_address(left: String, right: String) -> bool {
    address_parts(left) == address_parts(right)
}

fn make_url(host: &str, path: &str, port: &str, https: bool) -> Option<String> {
    let host = url_host(host.trim())?;
    let scheme = if https { "https" } else { "http" };
    let port = port_number(port).map(|port| format!(":{port}")).unwrap_or_default();
    let path = normalized_path(path);
    let path = if path.is_empty() { String::new() } else { format!("/{}", encode_component(path, "/:@!$&'()*+,;=")) };
    Some(format!("{scheme}://{host}{port}{path}"))
}

/// 主机名在地址里的写法：IPv6 加方括号，中文域名转成 Punycode。不像主机名的返回 None
fn url_host(host: &str) -> Option<String> {
    if host.is_empty() || host.contains('/') {
        return None;
    }
    let bare = host.strip_prefix('[').and_then(|inner| inner.strip_suffix(']')).unwrap_or(host);
    if bare.contains(':') {
        let (address, zone) = match bare.split_once('%') {
            Some((address, zone)) => (address, Some(zone.strip_prefix("25").unwrap_or(zone))),
            None => (bare, None),
        };
        address.parse::<Ipv6Addr>().ok()?;
        return Some(match zone {
            Some(zone) => format!("[{address}%25{zone}]"),
            None => format!("[{address}]"),
        });
    }
    if host != bare {
        return None;
    }
    let ascii = if host.is_ascii() { host.to_string() } else { idna::domain_to_ascii(host).ok()? };
    let valid = !ascii.is_empty() && ascii.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"-._".contains(&byte));
    valid.then_some(ascii)
}

fn normalized_path(path: &str) -> &str {
    path.trim().trim_matches('/')
}

fn port_number(port: &str) -> Option<u16> {
    port.trim().parse::<u16>().ok().filter(|port| *port > 0)
}

/// 域名先试 443。IP、无点主机名和 `.local` 多半在局域网，先试明文端口。
fn prefers_secure_first(host: &str) -> bool {
    let name = host.trim().to_lowercase();
    if name.is_empty() || name == "localhost" || name.ends_with(".local") || !name.contains('.') {
        return false;
    }
    !is_address_literal(&name)
}

fn is_address_literal(host: &str) -> bool {
    let bare = host.trim_matches(['[', ']']);
    if bare.contains(':') {
        return true;
    }
    let parts: Vec<&str> = bare.split('.').collect();
    parts.len() == 4 && parts.iter().all(|part| part.parse::<u8>().is_ok())
}

fn parse_pasted(raw: &str) -> Option<AddressParts> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("://") || trimmed.contains('/') {
        let candidate = if trimmed.contains("://") { trimmed.to_string() } else { format!("http://{trimmed}") };
        ParsedUrl::parse(&candidate)?;
        return Some(address_parts(candidate));
    }
    let http = |host: &str, port: &str| AddressParts { host: host.to_string(), path: String::new(), port: port.to_string(), scheme: ServerScheme::Http };
    if trimmed.starts_with('[') {
        let end = trimmed.find(']')?;
        let (host, rest) = trimmed.split_at(end + 1);
        let port = port_number(rest.strip_prefix(':')?)?;
        return Some(http(host, &port.to_string()));
    }
    let (host, port) = trimmed.rsplit_once(':')?;
    if host.is_empty() || host.contains(':') {
        return None;
    }
    port_number(port)?;
    Some(http(host, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(host: &str, path: &str, port: &str, scheme: ServerScheme) -> AddressParts {
        AddressParts { host: host.into(), path: path.into(), port: port.into(), scheme }
    }

    fn probe(host: &str, path: &str, port: &str, scheme: ServerScheme, alternates: &[u16]) -> Vec<String> {
        probe_urls(parts(host, path, port, scheme), alternates.to_vec())
    }

    #[test]
    fn automatic_without_port() {
        use ServerScheme::Automatic;
        assert_eq!(
            probe("media.example.invalid", "", "", Automatic, &[8096]),
            ["https://media.example.invalid", "http://media.example.invalid:8096", "http://media.example.invalid"]
        );
        for host in ["192.168.1.5", "nas", "nas.local", "localhost"] {
            assert_eq!(
                probe(host, "", "", Automatic, &[8096]),
                [format!("http://{host}:8096"), format!("http://{host}"), format!("https://{host}")]
            );
        }
        // 写了路径多半是反向代理，不再猜默认端口
        assert_eq!(
            probe("media.example.invalid", "/jellyfin/", "", Automatic, &[8096]),
            ["https://media.example.invalid/jellyfin", "http://media.example.invalid/jellyfin"]
        );
    }

    #[test]
    fn automatic_with_port() {
        use ServerScheme::Automatic;
        assert_eq!(probe("a.invalid", "", "443", Automatic, &[8096]), ["https://a.invalid:443"]);
        assert_eq!(probe("a.invalid", "", "8920", Automatic, &[]), ["https://a.invalid:8920"]);
        assert_eq!(probe("a.invalid", "", " 80 ", Automatic, &[]), ["http://a.invalid:80"]);
        assert_eq!(probe("a.invalid", "x", "8096", Automatic, &[]), ["http://a.invalid:8096/x", "https://a.invalid:8096/x"]);
        // 端口不合法时当作没填
        assert_eq!(probe("nas", "", "99999", Automatic, &[]), ["http://nas", "https://nas"]);
    }

    #[test]
    fn explicit_scheme() {
        assert_eq!(probe("nas", "", "", ServerScheme::Http, &[8096, 8005]), ["http://nas", "http://nas:8096", "http://nas:8005"]);
        assert_eq!(probe("nas", "", "8096", ServerScheme::Http, &[8096]), ["http://nas:8096"]);
        assert_eq!(probe("nas", "emby", "", ServerScheme::Http, &[8096]), ["http://nas/emby"]);
        assert_eq!(probe("nas", "", "", ServerScheme::Https, &[8096]), ["https://nas"]);
    }

    #[test]
    fn hosts_are_written_the_way_urls_need() {
        use ServerScheme::Http;
        assert_eq!(probe("fe80::1%en0", "", "8096", Http, &[]), ["http://[fe80::1%25en0]:8096"]);
        assert_eq!(probe("[::1]", "", "", Http, &[]), ["http://[::1]"]);
        assert_eq!(probe("例子.invalid", "影 视", "", Http, &[]), ["http://xn--fsqu00a.invalid/%E5%BD%B1%20%E8%A7%86"]);
        for host in ["", "  ", "a/b", "my nas", "a:b", "[nas]"] {
            assert!(probe(host, "", "", Http, &[]).is_empty(), "{host:?}");
        }
    }

    #[test]
    fn absorbs_pasted_addresses() {
        use ServerScheme::*;
        let absorb = |host: &str, scheme| absorb_address(parts(host, "old", "1", scheme));
        assert_eq!(absorb("https://a.invalid:8920/emby/", Automatic), parts("a.invalid", "emby/", "8920", Https));
        // 带协议但没写端口：端口清空，按协议的默认端口连
        assert_eq!(absorb("http://a.invalid", Https), parts("a.invalid", "old", "", Http));
        assert_eq!(absorb("a.invalid/jellyfin", Automatic), parts("a.invalid", "jellyfin", "1", Automatic));
        assert_eq!(absorb("a.invalid:8096/jellyfin", Https), parts("a.invalid", "jellyfin", "8096", Https));
        assert_eq!(absorb(" 10.0.0.2:8096 ", Automatic), parts("10.0.0.2", "old", "8096", Automatic));
        assert_eq!(absorb("[fe80::1]:8096", Automatic), parts("[fe80::1]", "old", "8096", Automatic));
        // 不是完整地址的保持原样
        for host in ["nas.local", "fe80::1", "nas:port", "[::1]", ""] {
            assert_eq!(absorb(host, Automatic), parts(host, "old", "1", Automatic), "{host:?}");
        }
    }

    #[test]
    fn splits_stored_addresses_back_into_fields() {
        assert_eq!(address_parts("https://a.invalid:8920/emby/web".into()), parts("a.invalid", "emby/web", "8920", ServerScheme::Https));
        assert_eq!(address_parts("http://[::1]:8096".into()), parts("::1", "", "8096", ServerScheme::Http));
        assert_eq!(address_parts("http://a.invalid/%E5%BD%B1".into()), parts("a.invalid", "影", "", ServerScheme::Http));
        assert!(same_address("http://a.invalid/".into(), "http://a.invalid".into()));
        assert!(!same_address("http://a.invalid".into(), "https://a.invalid".into()));
        assert!(!same_address("http://a.invalid".into(), "http://a.invalid:80".into()));
    }

    #[test]
    fn fields_survive_a_round_trip() {
        for url in ["https://a.invalid:8920/emby", "http://[fe80::1%25en0]:8096", "http://a.invalid/%E5%BD%B1%20%E8%A7%86"] {
            let fields = address_parts(url.to_string());
            assert_eq!(probe_urls(fields, vec![]), [url]);
        }
    }
}
