//! 网络请求的抽象。
//!
//! 核心自己不发请求：证书校验、代理、换线路这些都跟系统有关，由各平台实现下面两个接口。
//! 核心只负责拼地址、带请求头和解析结果。

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use serde_json::Value;

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct HttpRequest {
    /// `HttpTransport` 收到的是完整地址；`ServerConnection` 收到的是以 `/` 开头的路径和查询串
    pub url: String,
    pub method: String,
    pub headers: HashMap<String, String>,
    pub body: Option<Vec<u8>>,
    /// 秒。None 用平台自己的默认值
    pub timeout: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

/// 请求没有拿到 HTTP 响应
#[derive(Clone, Debug, PartialEq, thiserror::Error, uniffi::Error)]
pub enum TransportError {
    /// 这条线路没连上：超时、找不到主机、证书不对等。服务器有多条线路时可以换一条再试。
    /// `code` 是平台自己的错误码，核心不解释，原样带回给平台
    #[error("{message}")]
    Unreachable { code: i32, message: String },
    /// 其余的网络错误，换线路也没用
    #[error("{message}")]
    Network { code: i32, message: String },
    #[error("请求已取消")]
    Cancelled,
    #[error("{message}")]
    Other { message: String },
}

impl From<uniffi::UnexpectedUniFFICallbackError> for TransportError {
    fn from(error: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::Other { message: error.reason }
    }
}

/// 向任意地址发请求。用于 plex.tv、TMDB，以及还没有保存成账号的服务器
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait HttpTransport: Send + Sync {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError>;
}

/// 到一台已保存服务器的连接。平台在这里选线路，连不上时换一条再试
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait ServerConnection: Send + Sync {
    /// 当前线路的地址。图片和播放地址用它来拼
    fn base_url(&self) -> String;
    /// `request.url` 是路径加查询串，用 `join_url` 接到所选线路上
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError>;
}

#[derive(Clone, Debug, PartialEq, thiserror::Error, uniffi::Error)]
pub enum ApiError {
    #[error("认证失败，请检查用户名、密码或重新登录")]
    Unauthorized,
    #[error("未找到内容")]
    NotFound,
    #[error("服务器返回错误 {status}")]
    Http { status: u16, body: Option<String> },
    #[error("数据解析失败：{message}")]
    Decoding { message: String },
    #[error("{message}")]
    Network { code: i32, message: String },
    #[error("请求已取消")]
    Cancelled,
    #[error("{message}")]
    Message { message: String },
}

impl From<TransportError> for ApiError {
    fn from(error: TransportError) -> Self {
        match error {
            TransportError::Unreachable { code, message } | TransportError::Network { code, message } => Self::Network { code, message },
            TransportError::Cancelled => Self::Cancelled,
            TransportError::Other { message } => Self::Message { message },
        }
    }
}

pub(crate) type Query = BTreeMap<String, String>;

pub(crate) fn query<const N: usize>(items: [(&str, &str); N]) -> Query {
    items.into_iter().map(|(name, value)| (name.to_string(), value.to_string())).collect()
}

/// 把 `extra` 里 `base` 没有的参数并进去
pub(crate) fn merged(mut base: Query, extra: Query) -> Query {
    for (name, value) in extra {
        base.entry(name).or_insert(value);
    }
    base
}

pub(crate) fn encode_component(text: &str, keep: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        let plain = byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) || keep.as_bytes().contains(&byte);
        if plain {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub(crate) fn encode_query(query: &Query) -> String {
    query
        .iter()
        .map(|(name, value)| format!("{}={}", encode_component(name, ",/:@()"), encode_component(value, ",/:@()")))
        .collect::<Vec<_>>()
        .join("&")
}

/// 路径加查询串。参数按名字排序，同一个请求每次拼出来都一样，方便缓存
pub(crate) fn relative(path: &str, query: &Query) -> String {
    let mut text = if path.starts_with('/') { String::new() } else { "/".to_string() };
    text.push_str(&encode_component(path, "/:@!$&'()*+,;="));
    if !query.is_empty() {
        text.push('?');
        text.push_str(&encode_query(query));
    }
    text
}

/// 把 `relative` 拼出来的路径接到服务器地址后面
pub fn join_url(base: String, relative: String) -> String {
    let (base, _) = base.split_once(['?', '#']).unwrap_or((&base, ""));
    format!("{}{}", base.trim_end_matches('/'), relative)
}

pub(crate) fn absolute(base: &str, path: &str, query: &Query) -> String {
    join_url(base.to_string(), relative(path, query))
}

pub(crate) fn request(method: &str, url: String, headers: HashMap<String, String>, body: Option<&Value>) -> HttpRequest {
    let mut headers = headers;
    let body = body.map(|value| {
        headers.entry("Content-Type".to_string()).or_insert_with(|| "application/json".to_string());
        value.to_string().into_bytes()
    });
    HttpRequest { url, method: method.to_string(), headers, body, timeout: None }
}

/// 2xx 以外的状态码转成错误
pub(crate) fn checked(response: HttpResponse) -> Result<Vec<u8>, ApiError> {
    match response.status {
        200..=299 => Ok(response.body),
        401 | 403 => Err(ApiError::Unauthorized),
        404 => Err(ApiError::NotFound),
        status => Err(ApiError::Http { status, body: String::from_utf8(response.body).ok() }),
    }
}

pub(crate) fn parse_json(body: &[u8]) -> Result<Value, ApiError> {
    serde_json::from_slice(body).map_err(|error| ApiError::Decoding { message: error.to_string() })
}

pub(crate) async fn fetch_json(transport: &Arc<dyn HttpTransport>, request: HttpRequest) -> Result<Value, ApiError> {
    parse_json(&checked(transport.send(request).await?)?)
}

pub(crate) fn missing(what: &str) -> ApiError {
    ApiError::Decoding { message: format!("响应里没有 {what}") }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use std::sync::Mutex;

    /// 按地址里的关键字回放事先准备好的响应，并记下收到的请求
    #[derive(Default)]
    pub struct Replay {
        pub base: String,
        routes: Mutex<Vec<(String, u16, String)>>,
        pub seen: Mutex<Vec<HttpRequest>>,
    }

    impl Replay {
        pub fn new(base: &str) -> Arc<Self> {
            Arc::new(Self { base: base.to_string(), ..Default::default() })
        }

        /// 先登记的优先
        pub fn on(&self, fragment: &str, status: u16, body: &str) {
            self.routes.lock().unwrap().push((fragment.to_string(), status, body.to_string()));
        }

        pub fn urls(&self) -> Vec<String> {
            self.seen.lock().unwrap().iter().map(|request| request.url.clone()).collect()
        }

        fn answer(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
            let found = self.routes.lock().unwrap().iter().find(|(fragment, _, _)| request.url.contains(fragment)).cloned();
            self.seen.lock().unwrap().push(request);
            match found {
                Some((_, 0, message)) => Err(TransportError::Unreachable { code: -1004, message }),
                Some((_, status, body)) => Ok(HttpResponse { status, body: body.into_bytes() }),
                None => Ok(HttpResponse { status: 404, body: Vec::new() }),
            }
        }
    }

    #[async_trait::async_trait]
    impl HttpTransport for Replay {
        async fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
            self.answer(request)
        }
    }

    #[async_trait::async_trait]
    impl ServerConnection for Replay {
        fn base_url(&self) -> String {
            self.base.clone()
        }

        async fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
            self.answer(request)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_sorted_encoded_urls() {
        let items = query([("b", "x y"), ("a", "1&2"), ("url", "/library/a:b")]);
        assert_eq!(relative("/Items/1", &items), "/Items/1?a=1%262&b=x%20y&url=/library/a:b");
        assert_eq!(relative("/:/timeline", &Query::new()), "/:/timeline");
        assert_eq!(relative("/名字", &Query::new()), "/%E5%90%8D%E5%AD%97");
        assert_eq!(join_url("https://a.invalid/jf/".into(), "/Items?x=1".into()), "https://a.invalid/jf/Items?x=1");
        assert_eq!(join_url("http://10.0.0.2:8096".into(), "/Items".into()), "http://10.0.0.2:8096/Items");
    }

    #[test]
    fn merging_keeps_existing_values() {
        let result = merged(query([("a", "1")]), query([("a", "2"), ("b", "3")]));
        assert_eq!(result, query([("a", "1"), ("b", "3")]));
    }

    #[test]
    fn status_codes_become_errors() {
        let response = |status| HttpResponse { status, body: b"oops".to_vec() };
        assert_eq!(checked(response(204)), Ok(b"oops".to_vec()));
        assert_eq!(checked(response(401)), Err(ApiError::Unauthorized));
        assert_eq!(checked(response(403)), Err(ApiError::Unauthorized));
        assert_eq!(checked(response(404)), Err(ApiError::NotFound));
        assert_eq!(checked(response(500)), Err(ApiError::Http { status: 500, body: Some("oops".into()) }));
    }
}
