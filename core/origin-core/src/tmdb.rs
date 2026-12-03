//! TMDB 补充信息：Logo、预告片、标语、演员头像等。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::http::{absolute, fetch_json, query, request, HttpRequest, HttpTransport, Query};
use crate::json::{as_int, list};
use crate::models::{MediaKind, MediaPerson};

const BASE: &str = "https://api.themoviedb.org/3";

#[derive(Clone, Debug, Default, PartialEq, uniffi::Record)]
pub struct TmdbEnrichment {
    pub logo_url: Option<String>,
    pub backdrop_url: Option<String>,
    pub trailer_url: Option<String>,
    pub tagline: Option<String>,
    pub overview: Option<String>,
    pub vote_average: Option<f64>,
    pub cast: Vec<MediaPerson>,
    pub tmdb_url: Option<String>,
}

/// 要查的条目
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct TmdbSubject {
    pub kind: MediaKind,
    /// 同一部作品的标识：单集和季用剧集的，再加上服务器，免得不同服务器的同号条目串了
    pub cache_key: String,
    /// 服务器已经给出的 TMDB 编号
    pub tmdb_id: Option<String>,
    pub name: String,
    pub series_name: Option<String>,
    pub year: Option<i64>,
}

#[derive(uniffi::Object)]
pub struct TmdbClient {
    transport: Arc<dyn HttpTransport>,
    token: Mutex<String>,
    cache: Mutex<HashMap<String, TmdbEnrichment>>,
}

#[uniffi::export]
impl TmdbClient {
    #[uniffi::constructor]
    pub fn new(transport: Arc<dyn HttpTransport>, token: String) -> Self {
        Self { transport, token: Mutex::new(token), cache: Mutex::default() }
    }

    pub fn set_token(&self, token: String) {
        *self.token.lock().unwrap() = token;
    }

    pub fn is_configured(&self) -> bool {
        !self.token.lock().unwrap().is_empty()
    }

    pub async fn validate(&self) -> bool {
        let call = self.get("/authentication", Query::new());
        self.transport.send(call).await.is_ok_and(|response| (200..300).contains(&response.status))
    }

    /// `system_language` 是系统的首选语言（如 `zh-Hans-CN`），决定标题和简介的语言
    pub async fn enrichment(&self, subject: TmdbSubject, system_language: Option<String>) -> Option<TmdbEnrichment> {
        if !self.is_configured() {
            return None;
        }
        let is_tv = matches!(subject.kind, MediaKind::Series | MediaKind::Season | MediaKind::Episode);
        let cache_key = format!("{is_tv}-{}", subject.cache_key);
        if let Some(cached) = self.cache.lock().unwrap().get(&cache_key) {
            return Some(cached.clone());
        }
        let language = match system_language {
            Some(code) if !code.starts_with("zh") => code,
            _ => "zh-CN".to_string(),
        };

        let owns_id = matches!(subject.kind, MediaKind::Movie | MediaKind::Series);
        let tmdb_id = match subject.tmdb_id.filter(|_| owns_id) {
            Some(id) => id,
            None => {
                let title = match subject.kind {
                    MediaKind::Episode | MediaKind::Season => subject.series_name.as_deref().unwrap_or(&subject.name),
                    _ => &subject.name,
                };
                self.search_id(title, subject.year.filter(|_| owns_id), is_tv, &language).await?
            }
        };

        let section = if is_tv { "tv" } else { "movie" };
        let params = query([
            ("language", language.as_str()),
            ("append_to_response", "videos,images,credits"),
            ("include_image_language", "zh,en,null"),
            ("include_video_language", "zh,en"),
        ]);
        let details = fetch_json(&self.transport, self.get(&format!("/{section}/{tmdb_id}"), params)).await.ok()?;
        let read = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        let present = |key: &str| read(&details, key).filter(|text| !text.is_empty());

        let logos = details.get("images").map(|images| list(images, "logos")).unwrap_or(&[]);
        let logo_in = |language: &str| logos.iter().find(|logo| logo.get("iso_639_1").and_then(Value::as_str) == Some(language));
        let logo = logo_in("zh").or_else(|| logo_in("en")).or(logos.first());

        let videos: Vec<&Value> = details
            .get("videos")
            .map(|videos| list(videos, "results"))
            .unwrap_or(&[])
            .iter()
            .filter(|video| video.get("site").and_then(Value::as_str) == Some("YouTube"))
            .collect();
        let video_of = |kind: &str| videos.iter().find(|video| video.get("type").and_then(Value::as_str) == Some(kind));
        let trailer = video_of("Trailer").or_else(|| video_of("Teaser")).or(videos.first());

        let cast = details
            .get("credits")
            .map(|credits| list(credits, "cast"))
            .unwrap_or(&[])
            .iter()
            .filter_map(|person| {
                Some(MediaPerson {
                    id: format!("tmdb-{}", person.get("id").and_then(as_int)?),
                    name: read(person, "name")?,
                    role: read(person, "character"),
                    image_url: read(person, "profile_path").map(|path| image_url(&path, "w185")),
                })
            })
            .take(20)
            .collect();

        let result = TmdbEnrichment {
            logo_url: logo.and_then(|logo| read(logo, "file_path")).map(|path| image_url(&path, "w500")),
            backdrop_url: read(&details, "backdrop_path").map(|path| image_url(&path, "w1280")),
            trailer_url: trailer.and_then(|video| read(video, "key")).map(|key| format!("https://www.youtube.com/watch?v={key}")),
            tagline: present("tagline"),
            overview: present("overview"),
            vote_average: details.get("vote_average").and_then(Value::as_f64),
            cast,
            tmdb_url: Some(format!("https://www.themoviedb.org/{section}/{tmdb_id}")),
        };
        self.cache.lock().unwrap().insert(cache_key, result.clone());
        Some(result)
    }
}

impl TmdbClient {
    fn get(&self, path: &str, query: Query) -> HttpRequest {
        let headers = HashMap::from([
            ("Authorization".to_string(), format!("Bearer {}", self.token.lock().unwrap())),
            ("Accept".to_string(), "application/json".to_string()),
        ]);
        let mut call = request("GET", absolute(BASE, path, &query), headers, None);
        call.timeout = Some(15.0);
        call
    }

    async fn search_id(&self, title: &str, year: Option<i64>, is_tv: bool, language: &str) -> Option<String> {
        let mut params = query([("query", title), ("language", language)]);
        if let Some(year) = year {
            params.insert(if is_tv { "first_air_date_year" } else { "year" }.to_string(), year.to_string());
        }
        let path = if is_tv { "/search/tv" } else { "/search/movie" };
        let found = fetch_json(&self.transport, self.get(path, params)).await.ok()?;
        list(&found, "results").first()?.get("id").and_then(as_int).map(|id| id.to_string())
    }
}

fn image_url(path: &str, size: &str) -> String {
    format!("https://image.tmdb.org/t/p/{size}{path}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::testing::Replay;
    use futures_executor::block_on;

    const DETAILS: &str = r#"{
        "tagline": "", "overview": "简介", "vote_average": 7.5, "backdrop_path": "/b.jpg",
        "images": {"logos": [{"file_path": "/ja.png", "iso_639_1": "ja"}, {"file_path": "/en.png", "iso_639_1": "en"}]},
        "videos": {"results": [{"key": "v", "site": "Vimeo", "type": "Trailer"}, {"key": "t", "site": "YouTube", "type": "Teaser"}]},
        "credits": {"cast": [{"id": 9, "name": "演员", "character": "角色", "profile_path": "/p.jpg"}, {"name": "没有编号"}]}
    }"#;

    fn subject(kind: MediaKind, tmdb_id: Option<&str>) -> TmdbSubject {
        TmdbSubject { kind, cache_key: "s1-server".into(), tmdb_id: tmdb_id.map(str::to_string), name: "第一集".into(), series_name: Some("某剧".into()), year: Some(2020) }
    }

    #[test]
    fn uses_the_known_id_and_caches() {
        let replay = Replay::new("");
        replay.on("/movie/42", 200, DETAILS);
        let tmdb = TmdbClient::new(replay.clone(), "key".into());
        let result = block_on(tmdb.enrichment(subject(MediaKind::Movie, Some("42")), Some("en-US".into()))).unwrap();
        assert_eq!(result.logo_url.as_deref(), Some("https://image.tmdb.org/t/p/w500/en.png"));
        assert_eq!(result.backdrop_url.as_deref(), Some("https://image.tmdb.org/t/p/w1280/b.jpg"));
        assert_eq!(result.trailer_url.as_deref(), Some("https://www.youtube.com/watch?v=t"));
        assert_eq!((result.tagline.as_deref(), result.overview.as_deref()), (None, Some("简介")));
        assert_eq!(result.cast.len(), 1);
        assert_eq!(result.cast[0].id, "tmdb-9");
        assert_eq!(result.tmdb_url.as_deref(), Some("https://www.themoviedb.org/movie/42"));

        block_on(tmdb.enrichment(subject(MediaKind::Movie, Some("42")), None)).unwrap();
        let seen = replay.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].url.starts_with("https://api.themoviedb.org/3/movie/42?append_to_response=videos,images,credits&"), "{}", seen[0].url);
        assert!(seen[0].url.contains("language=en-US"));
        assert_eq!(seen[0].headers["Authorization"], "Bearer key");
    }

    #[test]
    fn episodes_search_by_series_name() {
        let replay = Replay::new("");
        replay.on("/search/tv", 200, r#"{"results": [{"id": 77}, {"id": 78}]}"#);
        replay.on("/tv/77", 200, "{}");
        let tmdb = TmdbClient::new(replay.clone(), "key".into());
        // 单集自己的 TMDB 编号不是剧集的，不能直接用
        let result = block_on(tmdb.enrichment(subject(MediaKind::Episode, Some("999")), Some("zh-Hans-CN".into()))).unwrap();
        assert_eq!(result.tmdb_url.as_deref(), Some("https://www.themoviedb.org/tv/77"));
        let urls = replay.urls();
        assert_eq!(urls[0], "https://api.themoviedb.org/3/search/tv?language=zh-CN&query=%E6%9F%90%E5%89%A7");
    }

    #[test]
    fn does_nothing_without_a_token_or_a_match() {
        let replay = Replay::new("");
        replay.on("/search/movie", 200, r#"{"results": []}"#);
        let tmdb = TmdbClient::new(replay.clone(), String::new());
        assert_eq!(block_on(tmdb.enrichment(subject(MediaKind::Movie, None), None)), None);
        assert!(replay.urls().is_empty());
        assert!(!block_on(tmdb.validate()));

        tmdb.set_token("key".into());
        assert_eq!(block_on(tmdb.enrichment(subject(MediaKind::Movie, None), None)), None);
        assert!(replay.urls().last().unwrap().contains("year=2020"));
    }
}
