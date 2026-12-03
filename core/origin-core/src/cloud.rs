//! 在同一个用户账号的设备之间同步服务器和播放设置。
//!
//! 偏好和服务器列表走云端键值存储，登录令牌走跟着账号同步的密钥存储。两边都先写本机，离线时不会丢。
//! 同一项以较新的时间戳为准；服务器按标识合并，删除用墓碑传递。
//! 安装包用不了云端键值存储时，整份同步数据改放进同步的密钥存储里。
//! 局域网同步用的整包也在这里打包和合并。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::account::normalized_uuid;
use crate::platform::{secret_text, set_secret_text, CloudSetting, CloudStore, KeyValueStore, SecretStore};
use crate::settings::{SettingValue, SettingsStore, SyncedSetting};
use crate::store::{AccountStore, LocalChange};
use crate::sync::{
    decide_token, decode_account_envelope, decode_legacy_server_payload, decode_order_envelope, decode_peer_payload, decode_sync_blob,
    decode_sync_device, decode_sync_token, encode_account_envelope, encode_order_envelope, encode_peer_payload, encode_sync_blob,
    encode_sync_device, encode_sync_token, keep_local_lines, make_sync_blob, merge_sync_devices, plan_account_sync, should_upload_token,
    stamp_is_newer, AccountEnvelope, AccountSyncPlan, LocalAccounts, OrderEnvelope, PeerPayload, SyncBlob, SyncDevice, SyncSetting,
    TokenDecision,
};

const ENABLED_KEY: &str = "serverSyncEnabled";
const BLOB_KEY: &str = "origin.sync-blob";
const TMDB_KEY: &str = "tmdb-token";
const LEGACY_KEY: &str = "origin.servers";
const ACCOUNT_PREFIX: &str = "account.item.";
const ORDER_KEY: &str = "account.order";
const DEVICE_PREFIX: &str = "device.";
const RETENTION: f64 = 90.0 * 24.0 * 60.0 * 60.0;
/// 以前没开同步时加的服务器没有时间戳。按最旧算，免得每次发包都像刚改过、盖掉对方更新的版本
const OLDEST: f64 = 1.0;
/// 没有时间戳的旧令牌记成这个时间，任何带时间戳的令牌都比它新
const DISTANT_PAST: f64 = -62_135_769_600.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum SyncStatus {
    Off,
    /// 没有登录云端账号
    NoAccount,
    Synced,
    /// 云端的同步空间满了
    Quota,
    /// 没能写进同步的密钥存储
    Failed,
}

/// 界面要显示的同步状态
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct SyncSnapshot {
    pub enabled: bool,
    pub status: SyncStatus,
    /// 这个账号下出现过的设备，最近出现的在前
    pub devices: Vec<SyncDevice>,
    pub last_synced: Option<f64>,
    /// 同步数据走的是云端键值存储，否则走同步的密钥存储
    pub uses_cloud_store: bool,
}

struct State {
    enabled: bool,
    status: SyncStatus,
    devices: Vec<SyncDevice>,
    last_synced: Option<f64>,
    pending_settings: HashMap<String, (SettingValue, f64)>,
    secret_write_ok: bool,
}

fn to_sync_setting(value: &SettingValue, updated_at: f64) -> SyncSetting {
    let mut setting = SyncSetting { updated_at, text: None, integer: None, number: None, flag: None };
    match value {
        SettingValue::Text { value } => setting.text = Some(value.clone()),
        SettingValue::Integer { value } => setting.integer = Some(*value),
        SettingValue::Number { value } => setting.number = Some(*value),
        SettingValue::Flag { value } => setting.flag = Some(*value),
    }
    setting
}

fn from_sync_setting(setting: &SyncSetting) -> Option<SettingValue> {
    if let Some(value) = setting.flag {
        return Some(SettingValue::Flag { value });
    }
    if let Some(value) = setting.integer {
        return Some(SettingValue::Integer { value });
    }
    if let Some(value) = setting.number {
        return Some(SettingValue::Number { value });
    }
    setting.text.clone().map(|value| SettingValue::Text { value })
}

/// 同步引擎。平台在合适的时机调用它（启动、回到前台、云端有变化、本机有改动），它负责读写和合并
#[derive(uniffi::Object)]
pub struct SyncEngine {
    prefs: Arc<dyn KeyValueStore>,
    secrets: Arc<dyn SecretStore>,
    cloud: Arc<dyn CloudStore>,
    accounts: Arc<AccountStore>,
    settings: Arc<SettingsStore>,
    device: SyncDevice,
    state: Mutex<State>,
}

impl SyncEngine {
    fn is_enabled(&self) -> bool {
        self.state.lock().unwrap().enabled
    }

    fn this_device(&self, now: f64) -> SyncDevice {
        SyncDevice { seen: now, ..self.device.clone() }
    }

    fn bootstrap(&self, now: f64) {
        if self.is_enabled() {
            if self.cloud.is_available() {
                self.import_legacy();
                self.pull(false, now);
                self.push_local_settings(now);
            } else {
                self.reconcile_secrets(now);
            }
            self.push_secrets();
        }
        self.refresh_status(now);
    }

    /// 旧版本把整份服务器列表和令牌放在同一个键里。拆成本机令牌和按服务器合并的记录后再删掉
    fn import_legacy(&self) {
        let Some(payload) = self.cloud.data(LEGACY_KEY.to_string()).and_then(decode_legacy_server_payload) else { return };
        let mut merged = self.accounts.accounts();
        for account in payload.accounts {
            if !merged.iter().any(|known| known.id == account.id) {
                merged.push(account);
            }
        }
        for (id, token) in payload.tokens {
            if self.accounts.token(id.clone()).is_none() {
                self.accounts.set_token(&id, Some(&token));
                if self.accounts.token_stamp(&id).is_none() {
                    self.accounts.set_token_stamp(&id, Some(DISTANT_PAST));
                }
            }
        }
        self.accounts.replace_from_sync(merged);
        self.cloud.set_data(LEGACY_KEY.to_string(), None);
        self.cloud.flush();
    }

    fn pull(&self, quota: bool, now: f64) {
        if !self.is_enabled() {
            return;
        }
        if quota {
            self.state.lock().unwrap().status = SyncStatus::Quota;
            return;
        }
        self.pull_settings();
        self.pull_accounts(now);
        self.pull_secrets();
        self.cloud.set_data(format!("{DEVICE_PREFIX}{}", self.device.id), Some(encode_sync_device(self.this_device(now))));
        self.pull_devices(now);
        self.refresh_status(now);
    }

    fn pull_settings(&self) {
        for entry in self.settings.synced() {
            let Some(remote) = self.cloud.setting(setting_key(&entry.key)) else { continue };
            if stamp_is_newer(remote.updated_at, entry.stamp) {
                self.settings.apply_remote(entry.key, remote.value, remote.updated_at);
            }
        }
    }

    fn push_local_settings(&self, now: f64) {
        for entry in self.settings.synced() {
            let remote = self.cloud.setting(setting_key(&entry.key)).map(|setting| setting.updated_at);
            let stamp = match (entry.stamp, remote) {
                (Some(local), remote) if stamp_is_newer(local, remote) => local,
                (None, None) if !entry.is_factory => {
                    self.settings.adopt_stamp(entry.key.clone(), now);
                    now
                }
                _ => continue,
            };
            self.state.lock().unwrap().pending_settings.insert(entry.key, (entry.value, stamp));
        }
        self.flush_settings(now);
    }

    fn local_accounts(&self) -> LocalAccounts {
        LocalAccounts { accounts: self.accounts.accounts(), stamps: self.accounts.account_stamps(), order_updated_at: self.accounts.order_stamp() }
    }

    fn pull_accounts(&self, now: f64) {
        let remote: Vec<AccountEnvelope> = self
            .cloud
            .keys(ACCOUNT_PREFIX.to_string())
            .into_iter()
            .filter_map(|key| {
                // 以键里的标识为准
                let id = normalized_uuid(&key[ACCOUNT_PREFIX.len()..])?;
                let mut envelope = decode_account_envelope(self.cloud.data(key)?)?;
                envelope.id = id;
                Some(envelope)
            })
            .collect();
        let order = self.cloud.data(ORDER_KEY.to_string()).and_then(decode_order_envelope);
        let plan = plan_account_sync(self.local_accounts(), remote, order, now);
        self.apply(&plan);
        for envelope in &plan.uploads {
            self.write_envelope(envelope.clone());
        }
        if plan.upload_order {
            self.write_order(plan.accounts.iter().map(|account| account.id.clone()).collect(), plan.order_updated_at.unwrap_or(now));
        }
        if !plan.uploads.is_empty() || plan.upload_order {
            self.cloud.flush();
        }
    }

    /// 把合并结果落到本机：令牌、时间戳和服务器列表
    fn apply(&self, plan: &AccountSyncPlan) {
        for merge in &plan.merges {
            if self.accounts.token(merge.winner.clone()).is_some() {
                continue;
            }
            if let Some(token) = self.accounts.token(merge.loser.clone()) {
                self.accounts.set_token(&merge.winner, Some(&token));
                self.accounts.set_token_stamp(&merge.winner, Some(merge.token_stamp.unwrap_or(DISTANT_PAST)));
            }
        }
        self.accounts.save_account_stamps(&plan.stamps);
        if let Some(stamp) = plan.order_updated_at {
            self.accounts.set_order_stamp(stamp);
        }
        // 当前线路是每台设备按自己的网络测出来的，留用本机的
        self.accounts.replace_from_sync(keep_local_lines(self.accounts.accounts(), plan.accounts.clone()));
    }

    fn pull_secrets(&self) {
        if let Some(token) = secret_text(&self.secrets, TMDB_KEY, true) {
            if Some(&token) != secret_text(&self.secrets, TMDB_KEY, false).as_ref() {
                set_secret_text(&self.secrets, TMDB_KEY, Some(&token), false);
            }
        }
        for account in self.accounts.accounts() {
            let Some(raw) = secret_text(&self.secrets, &account.id, true) else { continue };
            let remote = decode_sync_token(raw);
            let stamp = remote.stamp.unwrap_or(DISTANT_PAST);
            match decide_token(self.accounts.token(account.id.clone()), self.accounts.token_stamp(&account.id), remote.value.clone(), remote.stamp) {
                TokenDecision::KeepLocal => {}
                TokenDecision::AdoptStamp => self.accounts.set_token_stamp(&account.id, Some(stamp)),
                TokenDecision::AdoptRemote => {
                    self.accounts.set_token(&account.id, Some(&remote.value));
                    self.accounts.set_token_stamp(&account.id, Some(stamp));
                    self.accounts.refresh(&account.id);
                }
            }
        }
    }

    fn push_secrets(&self) {
        if !self.is_enabled() {
            return;
        }
        if let Some(token) = secret_text(&self.secrets, TMDB_KEY, false).filter(|token| !token.is_empty()) {
            set_secret_text(&self.secrets, TMDB_KEY, Some(&token), true);
        }
        for account in self.accounts.accounts() {
            let Some(token) = self.accounts.token(account.id.clone()) else { continue };
            let stamp = self.accounts.token_stamp(&account.id);
            let remote = secret_text(&self.secrets, &account.id, true).map(decode_sync_token);
            if should_upload_token(token.clone(), stamp, remote) {
                self.write_cloud_token(&account.id, token, stamp.unwrap_or(DISTANT_PAST));
            }
        }
    }

    fn write_cloud_token(&self, id: &str, token: String, stamp: f64) {
        set_secret_text(&self.secrets, id, Some(&encode_sync_token(token, stamp)), true);
    }

    fn refresh_status(&self, now: f64) {
        let uses_cloud = self.cloud.is_available();
        let has_account = self.cloud.has_account();
        let mut state = self.state.lock().unwrap();
        if !state.enabled {
            state.status = SyncStatus::Off;
        } else if state.status == SyncStatus::Quota {
        } else if !uses_cloud && !state.secret_write_ok {
            state.status = SyncStatus::Failed;
        } else if has_account {
            state.status = SyncStatus::Synced;
            state.last_synced = Some(now);
        } else {
            state.status = SyncStatus::NoAccount;
        }
    }

    /// 把另一台设备通过同步的密钥存储送来的记录和本机合并，再写回去
    fn reconcile_secrets(&self, now: f64) {
        if !self.is_enabled() {
            return;
        }
        let blob = self.secrets.data(BLOB_KEY.to_string(), true).or_else(|| self.secrets.data(BLOB_KEY.to_string(), false)).and_then(decode_sync_blob);
        let known = blob.as_ref().map(|blob| blob.devices.clone()).unwrap_or_default();
        let remote = self.merge(blob, now);
        let devices = merge_sync_devices(known, self.this_device(now), now);
        let data = encode_sync_blob(self.make_blob(remote, devices.clone(), now));
        let local_ok = self.secrets.set_data(BLOB_KEY.to_string(), Some(data.clone()), false);
        let shared_ok = self.secrets.set_data(BLOB_KEY.to_string(), Some(data), true);
        {
            let mut state = self.state.lock().unwrap();
            state.devices = devices;
            state.secret_write_ok = local_ok && shared_ok;
        }
        // 服务器资料在同步包里，登录令牌是另一条。合并账号后要把令牌取回本机，否则请求不带令牌
        self.pull_secrets();
    }

    /// 设置按各自的时间戳取新，服务器交给合并规则。返回对方的服务器记录，打包时要带上对方的删除记录
    fn merge(&self, blob: Option<SyncBlob>, now: f64) -> Vec<AccountEnvelope> {
        let local: HashMap<String, SyncedSetting> = self.settings.synced().into_iter().map(|entry| (entry.key.clone(), entry)).collect();
        if let Some(blob) = &blob {
            for (key, record) in &blob.settings {
                let Some(entry) = local.get(key) else { continue };
                if let Some(value) = from_sync_setting(record).filter(|_| stamp_is_newer(record.updated_at, entry.stamp)) {
                    self.settings.apply_remote(key.clone(), value, record.updated_at);
                }
            }
        }
        for entry in local.values() {
            let remote = blob.as_ref().is_some_and(|blob| blob.settings.contains_key(&entry.key));
            if entry.stamp.is_none() && !remote && !entry.is_factory {
                self.settings.adopt_stamp(entry.key.clone(), now);
            }
        }
        let (remote, order) = blob.map(|blob| (blob.accounts, blob.order)).unwrap_or_default();
        self.apply(&plan_account_sync(self.local_accounts(), remote.clone(), order, now));
        remote
    }

    fn make_blob(&self, remote: Vec<AccountEnvelope>, devices: Vec<SyncDevice>, now: f64) -> SyncBlob {
        let settings = self
            .settings
            .synced()
            .into_iter()
            .filter_map(|entry| entry.stamp.map(|stamp| (entry.key, to_sync_setting(&entry.value, stamp))))
            .collect();
        make_sync_blob(self.local_accounts(), remote, settings, devices, now)
    }

    fn write_envelope(&self, envelope: AccountEnvelope) {
        self.cloud.set_data(format!("{ACCOUNT_PREFIX}{}", envelope.id), Some(encode_account_envelope(envelope)));
    }

    fn write_order(&self, ids: Vec<String>, updated_at: f64) {
        self.accounts.set_order_stamp(updated_at);
        self.cloud.set_data(ORDER_KEY.to_string(), Some(encode_order_envelope(OrderEnvelope { updated_at, ids })));
    }

    fn pull_devices(&self, now: f64) {
        let mut devices: Vec<SyncDevice> = self
            .cloud
            .keys(DEVICE_PREFIX.to_string())
            .into_iter()
            .filter_map(|key| decode_sync_device(self.cloud.data(key)?))
            .filter(|device| device.seen > now - RETENTION)
            .collect();
        devices.sort_by(|left, right| right.seen.total_cmp(&left.seen));
        self.state.lock().unwrap().devices = devices;
    }
}

fn setting_key(key: &str) -> String {
    format!("setting.{key}")
}

#[uniffi::export]
impl SyncEngine {
    /// `device` 是本机在设备列表里的样子，`seen` 不用填
    #[uniffi::constructor]
    pub fn new(
        prefs: Arc<dyn KeyValueStore>,
        secrets: Arc<dyn SecretStore>,
        cloud: Arc<dyn CloudStore>,
        accounts: Arc<AccountStore>,
        settings: Arc<SettingsStore>,
        device: SyncDevice,
    ) -> Self {
        let enabled = prefs.flag(ENABLED_KEY.to_string()).unwrap_or(false);
        let state = State { enabled, status: SyncStatus::Off, devices: Vec::new(), last_synced: None, pending_settings: HashMap::new(), secret_write_ok: true };
        Self { prefs, secrets, cloud, accounts, settings, device, state: Mutex::new(state) }
    }

    pub fn snapshot(&self) -> SyncSnapshot {
        let state = self.state.lock().unwrap();
        SyncSnapshot {
            enabled: state.enabled,
            status: state.status,
            devices: state.devices.clone(),
            last_synced: state.last_synced,
            uses_cloud_store: self.cloud.is_available(),
        }
    }

    /// 用户打开或关掉同步
    pub fn set_enabled(&self, enabled: bool, now: f64) {
        {
            let mut state = self.state.lock().unwrap();
            if state.enabled == enabled {
                return;
            }
            state.enabled = enabled;
            if !enabled {
                state.status = SyncStatus::Off;
            }
        }
        self.prefs.set_flag(ENABLED_KEY.to_string(), Some(enabled));
        if enabled {
            self.refresh(now);
        }
    }

    /// 启动时、用户手动刷新时、云端账号变了时调用：两边对一遍
    pub fn refresh(&self, now: f64) {
        if self.is_enabled() && self.cloud.is_available() {
            self.cloud.flush();
        }
        self.bootstrap(now);
    }

    /// 云端的数据被别的设备改了。`quota` 表示云端说空间满了
    pub fn remote_changed(&self, quota: bool, now: f64) {
        self.pull(quota, now);
    }

    /// 软件回到前台
    pub fn became_active(&self, now: f64) {
        if !self.is_enabled() {
            return;
        }
        if self.cloud.is_available() {
            self.cloud.flush();
            self.pull(false, now);
        } else {
            self.reconcile_secrets(now);
        }
        self.push_secrets();
    }

    /// 用户改了设置。先攒着，平台稍等片刻（半秒）再调 `flush_settings`，连续拖动滑块时不用每一下都上传
    pub fn settings_changed(&self, changed: Vec<SyncedSetting>, now: f64) {
        let mut state = self.state.lock().unwrap();
        if !state.enabled {
            return;
        }
        for entry in changed {
            state.pending_settings.insert(entry.key, (entry.value, entry.stamp.unwrap_or(now)));
        }
    }

    pub fn flush_settings(&self, now: f64) {
        if !self.is_enabled() {
            return;
        }
        let batch = std::mem::take(&mut self.state.lock().unwrap().pending_settings);
        if !self.cloud.is_available() {
            self.reconcile_secrets(now);
            return;
        }
        if batch.is_empty() {
            return;
        }
        for (key, (value, updated_at)) in batch {
            self.cloud.set_setting(setting_key(&key), CloudSetting { updated_at, value });
        }
        self.cloud.flush();
        self.refresh_status(now);
    }

    /// 本机增删改了服务器之后调用，把改动送出去
    pub fn push_local(&self, now: f64) {
        let pending = self.accounts.take_pending();
        let enabled = self.is_enabled();
        let mut records = false;
        for change in &pending {
            match change {
                LocalChange::Token(id, stamp) if enabled => {
                    if let Some(token) = self.accounts.token(id.clone()) {
                        self.write_cloud_token(id, token, *stamp);
                    }
                }
                // 删掉这台服务器时，同步开着才清掉云端的令牌
                LocalChange::TokenForgotten(id) if enabled => {
                    self.secrets.set_data(id.clone(), None, true);
                }
                LocalChange::Token(..) | LocalChange::TokenForgotten(_) => {}
                _ => records = true,
            }
        }
        if !enabled || !records {
            return;
        }
        if !self.cloud.is_available() {
            self.reconcile_secrets(now);
            return;
        }
        let accounts = self.accounts.accounts();
        for change in pending {
            match change {
                LocalChange::Upsert(id, updated_at) => {
                    if let Some(account) = accounts.iter().find(|account| account.id == id) {
                        self.write_envelope(AccountEnvelope { id, updated_at, is_deleted: false, account: Some(account.clone()) });
                    }
                }
                LocalChange::Delete(id, updated_at) => self.write_envelope(AccountEnvelope { id, updated_at, is_deleted: true, account: None }),
                LocalChange::Order(updated_at) => self.write_order(accounts.iter().map(|account| account.id.clone()).collect(), updated_at),
                LocalChange::Token(..) | LocalChange::TokenForgotten(_) => {}
            }
        }
        self.cloud.flush();
    }

    /// 用户自己填的 TMDB 访问令牌。没填时是空的
    pub fn tmdb_token(&self) -> String {
        secret_text(&self.secrets, TMDB_KEY, false).unwrap_or_default()
    }

    pub fn set_tmdb_token(&self, token: String) {
        let value = (!token.is_empty()).then_some(token.as_str());
        set_secret_text(&self.secrets, TMDB_KEY, value, false);
        if self.is_enabled() {
            set_secret_text(&self.secrets, TMDB_KEY, value, true);
        }
    }

    /// 发给局域网里另一台设备的整包：服务器、顺序、设置，以及各服务器的登录令牌
    pub fn peer_payload(&self, now: f64) -> Vec<u8> {
        let accounts = self.accounts.accounts();
        let mut stamps = self.accounts.account_stamps();
        if accounts.iter().any(|account| !stamps.contains_key(&account.id)) {
            for account in &accounts {
                stamps.entry(account.id.clone()).or_insert(OLDEST);
            }
            self.accounts.save_account_stamps(&stamps);
        }
        if self.accounts.order_stamp().is_none() {
            self.accounts.set_order_stamp(OLDEST);
        }
        let tokens = accounts.iter().filter_map(|account| self.accounts.token(account.id.clone()).map(|token| (account.id.clone(), token))).collect();
        let tmdb = self.tmdb_token();
        encode_peer_payload(PeerPayload { blob: self.make_blob(Vec::new(), Vec::new(), now), tokens, tmdb_token: (!tmdb.is_empty()).then_some(tmdb) })
    }

    /// 合并另一台设备送来的整包。令牌跟着服务器记录走：本机没有，或对方那条记录更新时才换。
    /// 包读不懂时返回 false
    pub fn apply_peer_payload(&self, data: Vec<u8>, now: f64) -> bool {
        let Some(payload) = decode_peer_payload(data) else { return false };
        let before = self.accounts.account_stamps();
        let envelopes = self.merge(Some(payload.blob), now);
        let known = self.accounts.accounts();
        let enabled = self.is_enabled();
        for envelope in envelopes.iter().filter(|envelope| !envelope.is_deleted) {
            let Some(token) = payload.tokens.get(&envelope.id) else { continue };
            if !known.iter().any(|account| account.id == envelope.id) {
                continue;
            }
            let decision = decide_token(self.accounts.token(envelope.id.clone()), before.get(&envelope.id).copied(), token.clone(), Some(envelope.updated_at));
            if decision != TokenDecision::AdoptRemote {
                continue;
            }
            self.accounts.set_token(&envelope.id, Some(token));
            self.accounts.set_token_stamp(&envelope.id, Some(envelope.updated_at));
            if enabled {
                self.write_cloud_token(&envelope.id, token.clone(), envelope.updated_at);
            }
            self.accounts.refresh(&envelope.id);
        }
        if let Some(tmdb) = payload.tmdb_token.filter(|_| self.tmdb_token().is_empty()) {
            self.set_tmdb_token(tmdb);
        }
        if enabled && !self.cloud.is_available() {
            self.reconcile_secrets(now);
        }
        true
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::account::tests::{account, id};
    use crate::platform::testing::{MemoryCloud, MemorySecrets, MemoryStore};
    use crate::request_auth::RequestAuthRegistry;

    pub struct Device {
        pub accounts: Arc<AccountStore>,
        pub settings: Arc<SettingsStore>,
        pub sync: Arc<SyncEngine>,
    }

    type Shared = Arc<Mutex<HashMap<String, Vec<u8>>>>;

    pub fn device(name: &str, cloud: &Arc<MemoryCloud>, shared: &Shared) -> Device {
        let prefs = MemoryStore::new();
        let secrets = MemorySecrets::new(shared);
        let accounts = Arc::new(AccountStore::new(prefs.clone(), secrets.clone(), Arc::new(RequestAuthRegistry::new())));
        let settings = Arc::new(SettingsStore::new(prefs.clone()));
        let this = SyncDevice { id: name.to_string(), name: name.to_string(), kind: "mac".to_string(), seen: 0.0 };
        let sync = Arc::new(SyncEngine::new(prefs, secrets, cloud.clone(), accounts.clone(), settings.clone(), this));
        Device { accounts, settings, sync }
    }

    fn ids(device: &Device) -> Vec<String> {
        device.accounts.state().accounts.into_iter().map(|account| account.id).collect()
    }

    #[test]
    fn servers_and_tokens_travel_through_the_cloud() {
        let (cloud, shared) = (MemoryCloud::new(true), Shared::default());
        let (mac, phone) = (device("mac", &cloud, &shared), device("phone", &cloud, &shared));
        mac.sync.set_enabled(true, 100.0);
        phone.sync.set_enabled(true, 100.0);

        mac.accounts.add(account(1, "a"), "token-1".into(), 110.0);
        mac.sync.push_local(110.0);
        phone.sync.remote_changed(false, 120.0);
        assert_eq!(ids(&phone), vec![id(1)]);
        assert_eq!(phone.accounts.token(id(1)).as_deref(), Some("token-1"));
        assert_eq!(phone.accounts.take_stale(), vec![id(1)]);
        assert_eq!(phone.sync.snapshot().status, SyncStatus::Synced);
        assert_eq!(phone.sync.snapshot().devices.len(), 2);

        // 手机上删掉，Mac 收到墓碑后也删掉，令牌一起清
        phone.accounts.remove(id(1), 130.0);
        phone.sync.push_local(130.0);
        mac.sync.remote_changed(false, 140.0);
        assert!(ids(&mac).is_empty());
        assert_eq!(mac.accounts.token(id(1)), None);
    }

    #[test]
    fn newer_login_replaces_the_token_everywhere() {
        let (cloud, shared) = (MemoryCloud::new(true), Shared::default());
        let (mac, phone) = (device("mac", &cloud, &shared), device("phone", &cloud, &shared));
        mac.sync.set_enabled(true, 100.0);
        phone.sync.set_enabled(true, 100.0);
        mac.accounts.add(account(1, "a"), "old".into(), 110.0);
        mac.sync.push_local(110.0);
        phone.sync.remote_changed(false, 120.0);

        phone.accounts.update(account(1, "a"), Some("new".into()), 130.0);
        phone.sync.push_local(130.0);
        mac.accounts.take_stale();
        mac.sync.became_active(140.0);
        assert_eq!(mac.accounts.token(id(1)).as_deref(), Some("new"));
        assert_eq!(mac.accounts.take_stale(), vec![id(1)]);
    }

    #[test]
    fn settings_follow_the_newest_change() {
        let (cloud, shared) = (MemoryCloud::new(true), Shared::default());
        let (mac, phone) = (device("mac", &cloud, &shared), device("phone", &cloud, &shared));
        mac.sync.set_enabled(true, 100.0);
        phone.sync.set_enabled(true, 100.0);

        let mut values = mac.settings.values();
        values.auto_play_next = !values.auto_play_next;
        let change = mac.settings.update(values.clone(), 110.0);
        mac.sync.settings_changed(change.changed, 110.0);
        mac.sync.flush_settings(110.0);
        phone.sync.remote_changed(false, 120.0);
        assert_eq!(phone.settings.values().auto_play_next, values.auto_play_next);

        // 关着同步时改的不上传
        phone.sync.set_enabled(false, 130.0);
        assert_eq!(phone.sync.snapshot().status, SyncStatus::Off);
        let mut later = phone.settings.values();
        later.auto_resume = !later.auto_resume;
        let change = phone.settings.update(later.clone(), 140.0);
        phone.sync.settings_changed(change.changed, 140.0);
        phone.sync.flush_settings(140.0);
        mac.sync.remote_changed(false, 150.0);
        assert_ne!(mac.settings.values().auto_resume, later.auto_resume);

        // 重新打开后把关着时的改动补传上去
        phone.sync.set_enabled(true, 160.0);
        mac.sync.remote_changed(false, 170.0);
        assert_eq!(mac.settings.values().auto_resume, later.auto_resume);
    }

    #[test]
    fn falls_back_to_the_shared_secret_store() {
        let (cloud, shared) = (MemoryCloud::new(false), Shared::default());
        let (mac, phone) = (device("mac", &cloud, &shared), device("phone", &cloud, &shared));
        mac.sync.set_enabled(true, 100.0);
        phone.sync.set_enabled(true, 100.0);
        mac.accounts.add(account(1, "a"), "token-1".into(), 110.0);
        mac.sync.push_local(110.0);
        assert!(cloud.items.lock().unwrap().is_empty());

        phone.sync.became_active(120.0);
        assert_eq!(ids(&phone), vec![id(1)]);
        assert_eq!(phone.accounts.token(id(1)).as_deref(), Some("token-1"));
        assert!(!phone.sync.snapshot().uses_cloud_store);
        assert_eq!(phone.sync.snapshot().devices.len(), 2);
    }

    #[test]
    fn peers_exchange_everything_without_the_cloud() {
        let cloud = MemoryCloud::new(true);
        let (mac, phone) = (device("mac", &cloud, &Shared::default()), device("phone", &cloud, &Shared::default()));
        mac.accounts.add(account(1, "a"), "token-1".into(), 110.0);
        mac.sync.set_tmdb_token("tmdb".into());
        let mut values = mac.settings.values();
        values.auto_play_next = !values.auto_play_next;
        mac.settings.update(values.clone(), 111.0);

        assert!(phone.sync.apply_peer_payload(mac.sync.peer_payload(120.0), 120.0));
        assert_eq!(ids(&phone), vec![id(1)]);
        assert_eq!(phone.accounts.token(id(1)).as_deref(), Some("token-1"));
        assert_eq!(phone.sync.tmdb_token(), "tmdb");
        assert_eq!(phone.settings.values().auto_play_next, values.auto_play_next);
        assert!(!phone.sync.apply_peer_payload(b"not json".to_vec(), 121.0));

        // 手机删掉后发回去，Mac 也删掉
        phone.accounts.remove(id(1), 130.0);
        assert!(mac.sync.apply_peer_payload(phone.sync.peer_payload(131.0), 131.0));
        assert!(ids(&mac).is_empty());
    }
}
