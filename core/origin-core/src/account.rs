//! 已保存的服务器账号。JSON 写法和各平台本地保存、设备间同步用的是同一份。

use serde::{Deserialize, Deserializer, Serialize};

use crate::models::ServerKind;

impl Serialize for ServerKind {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(match self {
            ServerKind::Jellyfin => "jellyfin",
            ServerKind::Emby => "emby",
            ServerKind::Plex => "plex",
            ServerKind::Fnos => "fnos",
        })
    }
}

impl<'de> Deserialize<'de> for ServerKind {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match String::deserialize(deserializer)?.as_str() {
            "jellyfin" => Ok(ServerKind::Jellyfin),
            "emby" => Ok(ServerKind::Emby),
            "plex" => Ok(ServerKind::Plex),
            "fnos" => Ok(ServerKind::Fnos),
            other => Err(serde::de::Error::custom(format!("不认识的服务器类型：{other}"))),
        }
    }
}

/// UUID 一律用大写，和苹果平台写出来的一致，比较时不用再管大小写。不是 UUID 的返回 None
pub(crate) fn normalized_uuid(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let valid = bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => *byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        });
    valid.then(|| text.to_ascii_uppercase())
}

pub(crate) fn uuid<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let text = String::deserialize(deserializer)?;
    normalized_uuid(&text).ok_or_else(|| serde::de::Error::custom(format!("不是 UUID：{text}")))
}

pub(crate) fn uuids<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    Vec::<String>::deserialize(deserializer)?
        .iter()
        .map(|text| normalized_uuid(text).ok_or_else(|| serde::de::Error::custom(format!("不是 UUID：{text}"))))
        .collect()
}

pub(crate) fn optional_uuid<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    match Option::<String>::deserialize(deserializer)? {
        None => Ok(None),
        Some(text) => normalized_uuid(&text).map(Some).ok_or_else(|| serde::de::Error::custom(format!("不是 UUID：{text}"))),
    }
}

/// 备用线路：主地址连不上时按顺序尝试
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, uniffi::Record)]
pub struct ServerLine {
    #[serde(deserialize_with = "uuid")]
    pub id: String,
    pub name: String,
    pub url: String,
}

/// 单台服务器的连接参数
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, uniffi::Record)]
pub struct ServerAdvanced {
    #[serde(default = "default_timeout")]
    pub timeout: f64,
    /// 允许自签名或主机名不匹配的 HTTPS 证书
    #[serde(rename = "allowsInsecureTLS", default)]
    pub allows_insecure_tls: bool,
}

fn default_timeout() -> f64 {
    20.0
}

impl Default for ServerAdvanced {
    fn default() -> Self {
        Self { timeout: default_timeout(), allows_insecure_tls: false }
    }
}

/// 已保存的媒体服务器账号。访问令牌不在这里，各平台单独放在自己的安全存储里。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, uniffi::Record)]
#[serde(from = "StoredAccount")]
pub struct ServerAccount {
    pub id: String,
    pub kind: ServerKind,
    pub name: String,
    #[serde(rename = "baseURL")]
    pub base_url: String,
    #[serde(rename = "userID")]
    pub user_id: String,
    pub username: String,
    /// Plex 服务器的 machineIdentifier
    #[serde(rename = "machineID", skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    pub note: String,
    #[serde(rename = "backupLines")]
    pub backup_lines: Vec<ServerLine>,
    /// 当前线路；None 表示主线路
    #[serde(rename = "activeLineID", skip_serializing_if = "Option::is_none")]
    pub active_line_id: Option<String>,
    /// 为 true 时，这台服务器不出现在首页、媒体库和搜索里
    #[serde(rename = "aggregationDisabled")]
    pub aggregation_disabled: bool,
    /// 自定义图标；None 使用服务器类型的默认图标
    #[serde(rename = "customSymbol", skip_serializing_if = "Option::is_none")]
    pub custom_symbol: Option<String>,
    /// 打开前需要本机认证
    #[serde(rename = "isEncrypted")]
    pub is_encrypted: bool,
    pub advanced: ServerAdvanced,
}

/// 读的时候比写的时候宽松：旧版本没有的字段给默认值
#[derive(Deserialize)]
struct StoredAccount {
    #[serde(deserialize_with = "uuid")]
    id: String,
    kind: ServerKind,
    name: String,
    #[serde(rename = "baseURL")]
    base_url: String,
    #[serde(rename = "userID")]
    user_id: String,
    username: String,
    #[serde(rename = "machineID", default)]
    machine_id: Option<String>,
    #[serde(default)]
    note: Option<String>,
    #[serde(rename = "backupLines", default)]
    backup_lines: Option<Vec<ServerLine>>,
    #[serde(rename = "activeLineID", default, deserialize_with = "optional_uuid")]
    active_line_id: Option<String>,
    #[serde(rename = "aggregationDisabled", default)]
    aggregation_disabled: Option<bool>,
    /// 早先单独的“在媒体库显示”开关，已并入 aggregationDisabled
    #[serde(rename = "hiddenFromLibraries", default)]
    hidden_from_libraries: Option<bool>,
    #[serde(rename = "customSymbol", default)]
    custom_symbol: Option<String>,
    #[serde(rename = "isEncrypted", default)]
    is_encrypted: Option<bool>,
    #[serde(default)]
    advanced: Option<ServerAdvanced>,
}

impl From<StoredAccount> for ServerAccount {
    fn from(stored: StoredAccount) -> Self {
        Self {
            id: stored.id,
            kind: stored.kind,
            name: stored.name,
            base_url: stored.base_url,
            user_id: stored.user_id,
            username: stored.username,
            machine_id: stored.machine_id,
            note: stored.note.unwrap_or_default(),
            backup_lines: stored.backup_lines.unwrap_or_default(),
            active_line_id: stored.active_line_id,
            aggregation_disabled: stored.aggregation_disabled.unwrap_or(false) || stored.hidden_from_libraries == Some(true),
            custom_symbol: stored.custom_symbol,
            is_encrypted: stored.is_encrypted.unwrap_or(false),
            advanced: stored.advanced.unwrap_or_default(),
        }
    }
}

impl ServerAccount {
    /// 当前真正用来连接的地址
    pub(crate) fn connection_url(&self) -> &str {
        self.active_line().map_or(&self.base_url, |line| &line.url)
    }

    fn active_line(&self) -> Option<&ServerLine> {
        let id = self.active_line_id.as_ref()?;
        self.backup_lines.iter().find(|line| &line.id == id)
    }
}

/// 一条可以尝试的线路。`line_id` 为 None 表示主线路
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct LineCandidate {
    pub line_id: Option<String>,
    pub url: String,
}

/// 先试当前线路，再试主线路和其余备用线路
pub fn account_line_candidates(account: ServerAccount) -> Vec<LineCandidate> {
    let mut result = Vec::new();
    if let Some(line) = account.active_line() {
        result.push(LineCandidate { line_id: Some(line.id.clone()), url: line.url.clone() });
    }
    result.push(LineCandidate { line_id: None, url: account.base_url.clone() });
    result.extend(account.backup_lines.iter().map(|line| LineCandidate { line_id: Some(line.id.clone()), url: line.url.clone() }));
    result
}

/// 本机保存的账号列表
#[uniffi::export]
pub fn encode_accounts(accounts: Vec<ServerAccount>) -> Vec<u8> {
    serde_json::to_vec(&accounts).unwrap_or_default()
}

/// 读不出来时返回 None，调用方不要用空列表盖掉原来的数据
#[uniffi::export]
pub fn decode_accounts(data: Vec<u8>) -> Option<Vec<ServerAccount>> {
    serde_json::from_slice(&data).ok()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn id(number: u32) -> String {
        format!("00000000-0000-0000-0000-{number:012}")
    }

    pub fn account(number: u32, username: &str) -> ServerAccount {
        ServerAccount {
            id: id(number),
            kind: ServerKind::Jellyfin,
            name: format!("服务器 {number}"),
            base_url: "https://media.invalid".into(),
            user_id: "u".into(),
            username: username.into(),
            machine_id: None,
            note: String::new(),
            backup_lines: Vec::new(),
            active_line_id: None,
            aggregation_disabled: false,
            custom_symbol: None,
            is_encrypted: false,
            advanced: ServerAdvanced::default(),
        }
    }

    fn line(number: u32, url: &str) -> ServerLine {
        ServerLine { id: id(number), name: String::new(), url: url.into() }
    }

    #[test]
    fn reads_what_older_versions_saved() {
        let json = r#"[{"id":"a1b2c3d4-0000-0000-0000-000000000001","kind":"emby","name":"家","baseURL":"http:\/\/10.0.0.2:8096",
            "userID":"u1","username":"me","hiddenFromLibraries":true}]"#;
        let accounts = decode_accounts(json.as_bytes().to_vec()).unwrap();
        assert_eq!(accounts.len(), 1);
        let account = &accounts[0];
        assert_eq!(account.id, "A1B2C3D4-0000-0000-0000-000000000001");
        assert_eq!(account.kind, ServerKind::Emby);
        assert_eq!(account.base_url, "http://10.0.0.2:8096");
        assert!(account.aggregation_disabled);
        assert_eq!(account.advanced, ServerAdvanced { timeout: 20.0, allows_insecure_tls: false });
        assert!(account.backup_lines.is_empty() && account.note.is_empty());
    }

    #[test]
    fn round_trips_every_field() {
        let mut full = account(1, "me");
        full.kind = ServerKind::Fnos;
        full.machine_id = Some("m".into());
        full.note = "备注".into();
        full.backup_lines = vec![ServerLine { id: id(7), name: "外网".into(), url: "https://out.invalid".into() }];
        full.active_line_id = Some(id(7));
        full.aggregation_disabled = true;
        full.custom_symbol = Some("tv".into());
        full.is_encrypted = true;
        full.advanced = ServerAdvanced { timeout: 8.0, allows_insecure_tls: true };
        let data = encode_accounts(vec![full.clone(), account(2, "you")]);
        assert_eq!(decode_accounts(data.clone()), Some(vec![full, account(2, "you")]));

        let text = String::from_utf8(data).unwrap();
        for key in ["\"baseURL\"", "\"userID\"", "\"machineID\"", "\"backupLines\"", "\"activeLineID\"", "\"allowsInsecureTLS\"", "\"kind\":\"fnos\""] {
            assert!(text.contains(key), "{key}");
        }
        // 没有值的可选字段不写出来
        assert_eq!(text.matches("machineID").count(), 1);
    }

    #[test]
    fn unreadable_data_is_not_an_empty_list() {
        assert_eq!(decode_accounts(b"not json".to_vec()), None);
        let unknown_kind = format!(r#"[{{"id":"{}","kind":"kodi","name":"","baseURL":"","userID":"","username":""}}]"#, id(1));
        assert_eq!(decode_accounts(unknown_kind.into_bytes()), None);
        assert_eq!(decode_accounts(br#"[{"id":"x","kind":"emby","name":"","baseURL":"","userID":"","username":""}]"#.to_vec()), None);
        assert_eq!(decode_accounts(b"[]".to_vec()), Some(vec![]));
    }

    #[test]
    fn lines_are_tried_in_order() {
        let mut item = account(1, "me");
        item.backup_lines = vec![line(1, "https://one.invalid"), line(2, "https://two.invalid")];
        assert_eq!(item.connection_url().to_string(), "https://media.invalid");
        item.active_line_id = Some(id(2));
        assert_eq!(item.connection_url().to_string(), "https://two.invalid");
        let order: Vec<_> = account_line_candidates(item.clone()).into_iter().map(|line| line.line_id).collect();
        assert_eq!(order, [Some(id(2)), None, Some(id(1)), Some(id(2))]);
        // 指向已经删掉的线路时退回主线路
        item.active_line_id = Some(id(9));
        assert_eq!(item.connection_url().to_string(), "https://media.invalid");
        assert_eq!(account_line_candidates(item).len(), 3);
    }
}
