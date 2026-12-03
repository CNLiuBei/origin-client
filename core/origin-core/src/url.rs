//! 只做拆分和拼回，不做规范化。
//!
//! 没有用 `url` 这个库：它按浏览器标准解析，会拒绝带网卡后缀的链路本地地址
//! （`http://[fe80::1%25en0]:8096`），而局域网发现给出的正是这种地址。

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParsedUrl {
    pub scheme: String,
    pub userinfo: Option<String>,
    /// 原样保留，不含方括号
    pub host: String,
    pub port: Option<u16>,
    /// 仍是百分号编码的形式
    pub path: String,
    pub query: Option<String>,
    pub fragment: Option<String>,
}

impl ParsedUrl {
    pub fn parse(text: &str) -> Option<Self> {
        let (scheme, rest) = text.split_once("://")?;
        let mut letters = scheme.chars();
        if !letters.next()?.is_ascii_alphabetic()
            || !letters.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        {
            return None;
        }
        let (rest, fragment) = match rest.split_once('#') {
            Some((head, tail)) => (head, Some(tail.to_string())),
            None => (rest, None),
        };
        let (rest, query) = match rest.split_once('?') {
            Some((head, tail)) => (head, Some(tail.to_string())),
            None => (rest, None),
        };
        let (authority, path) = match rest.find('/') {
            Some(index) => rest.split_at(index),
            None => (rest, ""),
        };
        let (userinfo, host_port) = match authority.rsplit_once('@') {
            Some((user, host)) => (Some(user.to_string()), host),
            None => (None, authority),
        };
        let (host, port_text) = if let Some(inner) = host_port.strip_prefix('[') {
            let (host, after) = inner.split_once(']')?;
            match after.strip_prefix(':') {
                Some(port) => (host, port),
                None if after.is_empty() => (host, ""),
                None => return None,
            }
        } else {
            match host_port.rsplit_once(':') {
                Some((host, port)) => (host, port),
                None => (host_port, ""),
            }
        };
        if host.is_empty() {
            return None;
        }
        let port = if port_text.is_empty() {
            None
        } else {
            Some(port_text.parse::<u16>().ok()?)
        };
        Some(Self {
            scheme: scheme.to_string(),
            userinfo,
            host: host.to_string(),
            port,
            path: path.to_string(),
            query,
            fragment,
        })
    }

    /// 比较用的主机名：解码并转成小写
    pub fn host_key(&self) -> String {
        percent_decode(&self.host).to_lowercase()
    }

    pub fn effective_port(&self) -> u16 {
        self.port.unwrap_or(if self.scheme == "https" { 443 } else { 80 })
    }
}

impl std::fmt::Display for ParsedUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}://", self.scheme)?;
        if let Some(userinfo) = &self.userinfo {
            write!(f, "{userinfo}@")?;
        }
        if self.host.contains(':') {
            write!(f, "[{}]", self.host)?;
        } else {
            f.write_str(&self.host)?;
        }
        if let Some(port) = self.port {
            write!(f, ":{port}")?;
        }
        f.write_str(&self.path)?;
        if let Some(query) = &self.query {
            write!(f, "?{query}")?;
        }
        if let Some(fragment) = &self.fragment {
            write!(f, "#{fragment}")?;
        }
        Ok(())
    }
}

/// 解码百分号编码。不成对或不是十六进制的 `%` 原样保留，解出来不是 UTF-8 的字节换成替换字符。
pub(crate) fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2])) {
                out.push(high << 4 | low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(byte: u8) -> Option<u8> {
    (byte as char).to_digit(16).map(|digit| digit as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_and_reassembles_without_changing_text() {
        for text in [
            "http://example.invalid",
            "https://example.invalid/",
            "https://user:pw@example.invalid:8920/a%20b/c?x=1&y=%2F#frag",
            "http://[fe80::1%25en0]:8096/web/index.html",
            "http://[::1]/",
            "http://10.0.0.2:8096/Videos/1/stream?static=true",
        ] {
            let parsed = ParsedUrl::parse(text).expect(text);
            assert_eq!(parsed.to_string(), text);
        }
    }

    #[test]
    fn reads_each_part() {
        let parsed = ParsedUrl::parse("https://user@Example.Invalid:8920/a/b?x=1#frag").unwrap();
        assert_eq!(parsed.scheme, "https");
        assert_eq!(parsed.userinfo.as_deref(), Some("user"));
        assert_eq!(parsed.host_key(), "example.invalid");
        assert_eq!(parsed.port, Some(8920));
        assert_eq!(parsed.path, "/a/b");
        assert_eq!(parsed.query.as_deref(), Some("x=1"));
        assert_eq!(parsed.fragment.as_deref(), Some("frag"));

        let v6 = ParsedUrl::parse("http://[fe80::1%25en0]:8096").unwrap();
        assert_eq!(v6.host, "fe80::1%25en0");
        assert_eq!(v6.host_key(), "fe80::1%en0");
        assert_eq!(v6.port, Some(8096));
        assert_eq!(v6.path, "");
    }

    #[test]
    fn rejects_what_is_not_an_absolute_url() {
        for text in ["", "example.invalid/path", "http://", "http://:80/", "http://host:port/", "http://[::1/x", "1http://x"] {
            assert!(ParsedUrl::parse(text).is_none(), "{text}");
        }
    }

    #[test]
    fn decodes_percent_escapes() {
        assert_eq!(percent_decode("a%20b"), "a b");
        assert_eq!(percent_decode("%2e%2E"), "..");
        assert_eq!(percent_decode("%E4%B8%AD"), "中");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz%4"), "%zz%4");
        assert_eq!(percent_decode("%41"), "A");
    }
}
