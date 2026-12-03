//! 本机保存的服务器：增删改、排序、当前用哪一台、哪些显示在首页。
//!
//! 每次改动都记下时间，并留一条待同步的记录，由 `cloud` 里的同步引擎送给别的设备。
//! 登录令牌放在平台的密钥存储里，不和服务器资料存在一起。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use crate::account::{decode_accounts, encode_accounts, normalized_uuid, ServerAccount};
use crate::platform::{secret_text, set_secret_text, KeyValueStore, SecretStore};
use crate::request_auth::RequestAuthRegistry;

const ACCOUNTS_KEY: &str = "accounts";
const ACTIVE_KEY: &str = "activeAccount";
const HOME_KEY: &str = "defaultHome";
const ACCOUNT_STAMPS_KEY: &str = "sync.accountStamps";
const ORDER_STAMP_KEY: &str = "sync.accountOrderStamp";
const TOKEN_STAMPS_KEY: &str = "sync.tokenStamps";

/// 界面要显示的服务器状态
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct AccountsState {
    pub accounts: Vec<ServerAccount>,
    /// 当前服务器
    pub active_id: Option<String>,
    /// 下次打开软件时首页使用的服务器
    pub default_home_id: Option<String>,
    /// 本次打开后已经通过认证的加密服务器
    pub unlocked: Vec<String>,
    /// 首页、媒体库和搜索使用的服务器，按列表顺序
    pub home: Vec<String>,
}

/// 本机的一次改动，等着送给别的设备
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum LocalChange {
    Upsert(String, f64),
    Delete(String, f64),
    Order(f64),
    Token(String, f64),
    TokenForgotten(String),
}

#[derive(Default)]
struct Inner {
    accounts: Vec<ServerAccount>,
    active: Option<String>,
    default_home: Option<String>,
    unlocked: HashSet<String>,
    /// 资料或令牌变了、要重新建立连接的服务器
    stale: Vec<String>,
    pending: Vec<LocalChange>,
}

impl Inner {
    fn index(&self, id: &str) -> Option<usize> {
        self.accounts.iter().position(|account| account.id == id)
    }

    fn is_locked(&self, account: &ServerAccount) -> bool {
        account.is_encrypted && !self.unlocked.contains(&account.id)
    }

    /// 开着“在首页和媒体库显示”且已解锁的第一台
    fn first_shown(&self, excluding: Option<&str>) -> Option<String> {
        self.accounts
            .iter()
            .find(|account| Some(account.id.as_str()) != excluding && !account.aggregation_disabled && !self.is_locked(account))
            .map(|account| account.id.clone())
    }

    fn home(&self) -> Vec<String> {
        let shown: Vec<String> =
            self.accounts.iter().filter(|account| !account.aggregation_disabled && !self.is_locked(account)).map(|account| account.id.clone()).collect();
        if !shown.is_empty() {
            return shown;
        }
        // 全部关掉时退回当前服务器，首页不会空着
        self.active
            .as_ref()
            .and_then(|id| self.index(id))
            .map(|index| &self.accounts[index])
            .filter(|account| !self.is_locked(account))
            .map(|account| vec![account.id.clone()])
            .unwrap_or_default()
    }

    fn mark_stale(&mut self, id: &str) {
        if !self.stale.iter().any(|known| known == id) {
            self.stale.push(id.to_string());
        }
    }
}

/// 本机保存的服务器
#[derive(uniffi::Object)]
pub struct AccountStore {
    prefs: Arc<dyn KeyValueStore>,
    secrets: Arc<dyn SecretStore>,
    auth: Arc<RequestAuthRegistry>,
    inner: Mutex<Inner>,
}

impl AccountStore {
    fn stamps(&self, key: &str) -> HashMap<String, f64> {
        let raw: HashMap<String, f64> = self.prefs.text(key.to_string()).and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default();
        raw.into_iter().filter_map(|(id, stamp)| normalized_uuid(&id).map(|id| (id, stamp))).collect()
    }

    fn save_stamps(&self, key: &str, stamps: &HashMap<String, f64>) {
        self.prefs.set_text(key.to_string(), serde_json::to_string(stamps).ok());
    }

    /// 每台服务器最后改动的时间。删掉的服务器也留着，用来告诉别的设备
    pub(crate) fn account_stamps(&self) -> HashMap<String, f64> {
        self.stamps(ACCOUNT_STAMPS_KEY)
    }

    pub(crate) fn save_account_stamps(&self, stamps: &HashMap<String, f64>) {
        self.save_stamps(ACCOUNT_STAMPS_KEY, stamps);
    }

    pub(crate) fn order_stamp(&self) -> Option<f64> {
        self.prefs.number(ORDER_STAMP_KEY.to_string())
    }

    pub(crate) fn set_order_stamp(&self, stamp: f64) {
        self.prefs.set_number(ORDER_STAMP_KEY.to_string(), Some(stamp));
    }

    /// 登录令牌在本机最后换过的时间。没有记录的旧令牌视为最旧
    pub(crate) fn token_stamp(&self, id: &str) -> Option<f64> {
        self.stamps(TOKEN_STAMPS_KEY).get(id).copied()
    }

    pub(crate) fn set_token_stamp(&self, id: &str, stamp: Option<f64>) {
        let mut stamps = self.stamps(TOKEN_STAMPS_KEY);
        match stamp {
            Some(stamp) => stamps.insert(id.to_string(), stamp),
            None => stamps.remove(id),
        };
        self.save_stamps(TOKEN_STAMPS_KEY, &stamps);
    }

    pub(crate) fn set_token(&self, id: &str, token: Option<&str>) {
        set_secret_text(&self.secrets, id, token, false);
    }

    pub(crate) fn accounts(&self) -> Vec<ServerAccount> {
        self.inner.lock().unwrap().accounts.clone()
    }

    pub(crate) fn take_pending(&self) -> Vec<LocalChange> {
        std::mem::take(&mut self.inner.lock().unwrap().pending)
    }

    /// 令牌换了，这台服务器要重新建立连接
    pub(crate) fn refresh(&self, id: &str) {
        self.auth.unregister(id.to_string());
        self.inner.lock().unwrap().mark_stale(id);
    }

    fn persist(&self, inner: &Inner) {
        self.prefs.set_text(ACCOUNTS_KEY.to_string(), String::from_utf8(encode_accounts(inner.accounts.clone())).ok());
    }

    fn touch(&self, inner: &mut Inner, id: &str, now: f64) {
        let mut stamps = self.account_stamps();
        stamps.insert(id.to_string(), now);
        self.save_account_stamps(&stamps);
        inner.pending.push(LocalChange::Upsert(id.to_string(), now));
    }

    fn set_default_home_inner(&self, inner: &mut Inner, id: Option<String>) {
        inner.default_home = id;
        self.prefs.set_text(HOME_KEY.to_string(), inner.default_home.clone());
    }

    /// `by_user` 为假时是启动或合并同步数据时定的，不算用户主动切换，不改显示开关
    fn set_active_inner(&self, inner: &mut Inner, id: Option<String>, by_user: bool, now: f64) {
        let changed = inner.active != id;
        inner.active = id;
        self.prefs.set_text(ACTIVE_KEY.to_string(), inner.active.clone());
        if by_user && changed {
            self.show_active_if_hidden(inner, now);
        }
    }

    /// 当前服务器要是显示中的那台：主动切到一台关掉显示的服务器，就把它的显示打开。
    /// 加密服务器还锁着时开关保持原样。
    fn show_active_if_hidden(&self, inner: &mut Inner, now: f64) {
        let Some(index) = inner.active.clone().and_then(|id| inner.index(&id)) else { return };
        if !inner.accounts[index].aggregation_disabled || inner.is_locked(&inner.accounts[index]) {
            return;
        }
        inner.accounts[index].aggregation_disabled = false;
        self.persist(inner);
        let id = inner.accounts[index].id.clone();
        self.touch(inner, &id, now);
    }

    fn note_token(&self, inner: &mut Inner, id: &str, token: &str, now: f64) {
        self.set_token(id, Some(token));
        self.set_token_stamp(id, Some(now));
        inner.pending.push(LocalChange::Token(id.to_string(), now));
    }

    fn update_inner(&self, inner: &mut Inner, account: ServerAccount, token: Option<String>, now: f64) {
        let Some(index) = inner.index(&account.id) else { return };
        let id = account.id.clone();
        if let Some(token) = token {
            self.note_token(inner, &id, &token, now);
        }
        let hidden = account.aggregation_disabled;
        inner.accounts[index] = account;
        self.auth.unregister(id.clone());
        inner.mark_stale(&id);
        self.persist(inner);
        self.touch(inner, &id, now);
        if inner.active.as_deref() == Some(id.as_str()) && hidden {
            if let Some(other) = inner.first_shown(Some(&id)) {
                self.set_active_inner(inner, Some(other), true, now);
            }
        }
    }

    /// 另一台设备合并过来的服务器列表。只更新本机，不再上传
    pub(crate) fn replace_from_sync(&self, incoming: Vec<ServerAccount>) {
        let mut inner = self.inner.lock().unwrap();
        if incoming == inner.accounts {
            return;
        }
        let ids: HashSet<String> = incoming.iter().map(|account| account.id.clone()).collect();
        let previous: HashMap<String, ServerAccount> = inner.accounts.iter().map(|account| (account.id.clone(), account.clone())).collect();
        for account in incoming.iter().filter(|account| previous.get(&account.id) != Some(*account)) {
            self.auth.unregister(account.id.clone());
            inner.mark_stale(&account.id);
        }
        for id in previous.keys().filter(|id| !ids.contains(*id)) {
            // 另一台设备已经删了这台服务器，本机和云端的令牌一起去掉
            self.auth.unregister(id.clone());
            inner.mark_stale(id);
            self.set_token_stamp(id, None);
            self.set_token(id, None);
            self.secrets.set_data(id.clone(), None, true);
        }
        inner.accounts = incoming;
        self.persist(&inner);
        inner.unlocked.retain(|id| ids.contains(id));
        if inner.default_home.as_ref().is_some_and(|id| !ids.contains(id)) {
            let first = inner.accounts.first().map(|account| account.id.clone());
            self.set_default_home_inner(&mut inner, first);
        }
        match inner.active.clone() {
            Some(active) if ids.contains(&active) => inner.mark_stale(&active),
            _ => {
                let fallback = inner.default_home.clone().or_else(|| inner.accounts.first().map(|account| account.id.clone()));
                self.set_active_inner(&mut inner, fallback, false, 0.0);
            }
        }
    }
}

#[uniffi::export]
impl AccountStore {
    #[uniffi::constructor]
    pub fn new(prefs: Arc<dyn KeyValueStore>, secrets: Arc<dyn SecretStore>, auth: Arc<RequestAuthRegistry>) -> Self {
        let accounts = prefs.text(ACCOUNTS_KEY.to_string()).and_then(|text| decode_accounts(text.into_bytes())).unwrap_or_default();
        let saved = |key: &str| prefs.text(key.to_string()).and_then(|id| normalized_uuid(&id)).filter(|id| accounts.iter().any(|account| &account.id == id));
        let default_home = saved(HOME_KEY);
        let preferred = default_home.clone().or_else(|| saved(ACTIVE_KEY)).or_else(|| accounts.first().map(|account| account.id.clone()));
        let mut inner = Inner { accounts, default_home, ..Inner::default() };
        // 上次用的那台关掉了显示时，换一台显示中的
        let hidden = preferred.as_ref().and_then(|id| inner.index(id)).is_some_and(|index| inner.accounts[index].aggregation_disabled);
        inner.active = if hidden { inner.first_shown(None).or(preferred) } else { preferred };
        prefs.set_text(ACTIVE_KEY.to_string(), inner.active.clone());
        Self { prefs, secrets, auth, inner: Mutex::new(inner) }
    }

    pub fn state(&self) -> AccountsState {
        let inner = self.inner.lock().unwrap();
        let mut unlocked: Vec<String> = inner.unlocked.iter().cloned().collect();
        unlocked.sort();
        AccountsState {
            accounts: inner.accounts.clone(),
            active_id: inner.active.clone(),
            default_home_id: inner.default_home.clone(),
            unlocked,
            home: inner.home(),
        }
    }

    /// 资料或令牌变过、要重新建立连接的服务器。取走之后清空
    pub fn take_stale(&self) -> Vec<String> {
        std::mem::take(&mut self.inner.lock().unwrap().stale)
    }

    pub fn token(&self, id: String) -> Option<String> {
        secret_text(&self.secrets, &id, false)
    }

    /// 新登录的服务器。已经有同一个标识时覆盖，并切到这一台
    pub fn add(&self, account: ServerAccount, token: String, now: f64) {
        let mut inner = self.inner.lock().unwrap();
        let id = account.id.clone();
        self.auth.unregister(id.clone());
        self.note_token(&mut inner, &id, &token, now);
        match inner.index(&id) {
            Some(index) => inner.accounts[index] = account,
            None => inner.accounts.push(account),
        }
        inner.mark_stale(&id);
        self.persist(&inner);
        self.touch(&mut inner, &id, now);
        self.set_active_inner(&mut inner, Some(id), true, now);
    }

    /// 修改名称、地址或登录用户；令牌不变时传 None
    pub fn update(&self, account: ServerAccount, token: Option<String>, now: f64) {
        self.update_inner(&mut self.inner.lock().unwrap(), account, token, now);
    }

    pub fn remove(&self, id: String, now: f64) {
        let mut inner = self.inner.lock().unwrap();
        let Some(index) = inner.index(&id) else { return };
        self.auth.unregister(id.clone());
        self.set_token(&id, None);
        self.set_token_stamp(&id, None);
        inner.pending.push(LocalChange::TokenForgotten(id.clone()));
        inner.accounts.remove(index);
        inner.mark_stale(&id);
        self.persist(&inner);
        let mut stamps = self.account_stamps();
        stamps.insert(id.clone(), now);
        self.save_account_stamps(&stamps);
        inner.pending.push(LocalChange::Delete(id.clone(), now));
        inner.unlocked.remove(&id);
        let fallback = |inner: &Inner| inner.first_shown(None).or_else(|| inner.accounts.first().map(|account| account.id.clone()));
        if inner.default_home.as_deref() == Some(id.as_str()) {
            let next = fallback(&inner);
            self.set_default_home_inner(&mut inner, next);
        }
        if inner.active.as_deref() == Some(id.as_str()) {
            let next = fallback(&inner);
            self.set_active_inner(&mut inner, next, true, now);
        }
    }

    pub fn rename(&self, id: String, name: String, now: f64) {
        let mut inner = self.inner.lock().unwrap();
        let Some(index) = inner.index(&id) else { return };
        inner.accounts[index].name = name;
        self.persist(&inner);
        self.touch(&mut inner, &id, now);
    }

    /// 用户拖动排序后的新顺序。没列出来的排在后面
    pub fn reorder(&self, ids: Vec<String>, now: f64) {
        let mut inner = self.inner.lock().unwrap();
        let position = |id: &str| ids.iter().position(|known| known == id).unwrap_or(usize::MAX);
        inner.accounts.sort_by_key(|account| position(&account.id));
        self.persist(&inner);
        self.set_order_stamp(now);
        inner.pending.push(LocalChange::Order(now));
    }

    /// 用户切换当前服务器
    pub fn set_active(&self, id: Option<String>, now: f64) {
        self.set_active_inner(&mut self.inner.lock().unwrap(), id, true, now);
    }

    /// 设为下次打开时首页用的服务器，并切过去。加密服务器要先解锁
    pub fn set_default_home(&self, id: String, now: f64) {
        let mut inner = self.inner.lock().unwrap();
        if inner.index(&id).is_none() {
            return;
        }
        self.set_default_home_inner(&mut inner, Some(id.clone()));
        self.set_active_inner(&mut inner, Some(id), true, now);
    }

    pub fn set_encrypted(&self, id: String, encrypted: bool, now: f64) {
        let mut inner = self.inner.lock().unwrap();
        let Some(index) = inner.index(&id) else { return };
        let mut account = inner.accounts[index].clone();
        account.is_encrypted = encrypted;
        if encrypted {
            inner.unlocked.remove(&id);
        }
        self.update_inner(&mut inner, account, None, now);
    }

    /// 平台完成了本机认证（面容、指纹或密码）。这次打开里不再询问
    pub fn mark_unlocked(&self, id: String) {
        self.inner.lock().unwrap().unlocked.insert(id);
    }

    /// 记下这台服务器现在走的是哪条线路
    pub fn apply_resolved_line(&self, id: String, line_id: Option<String>, now: f64) {
        let mut inner = self.inner.lock().unwrap();
        let Some(index) = inner.index(&id) else { return };
        if inner.accounts[index].active_line_id == line_id {
            return;
        }
        let mut account = inner.accounts[index].clone();
        account.active_line_id = line_id;
        self.update_inner(&mut inner, account, None, now);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::account::tests::{account, id};
    use crate::platform::testing::{MemorySecrets, MemoryStore};

    pub fn store() -> (Arc<AccountStore>, Arc<MemoryStore>, Arc<MemorySecrets>) {
        let prefs = MemoryStore::new();
        let secrets = MemorySecrets::new(&Arc::default());
        (Arc::new(AccountStore::new(prefs.clone(), secrets.clone(), Arc::new(RequestAuthRegistry::new()))), prefs, secrets)
    }

    #[test]
    fn added_server_becomes_current_and_survives_restart() {
        let (store, prefs, secrets) = store();
        store.add(account(1, "a"), "t1".into(), 10.0);
        store.add(account(2, "b"), "t2".into(), 11.0);
        let state = store.state();
        assert_eq!(state.active_id, Some(id(2)));
        assert_eq!(state.home, vec![id(1), id(2)]);
        assert_eq!(store.token(id(1)).as_deref(), Some("t1"));
        assert_eq!(store.take_stale(), vec![id(1), id(2)]);
        assert_eq!(store.account_stamps().get(&id(2)), Some(&11.0));
        assert_eq!(store.token_stamp(&id(1)), Some(10.0));

        let reopened = AccountStore::new(prefs, secrets, Arc::new(RequestAuthRegistry::new()));
        assert_eq!(reopened.state().accounts, state.accounts);
        assert_eq!(reopened.state().active_id, Some(id(2)));
    }

    #[test]
    fn changes_wait_to_be_synced() {
        let (store, _, _) = store();
        store.add(account(1, "a"), "t".into(), 10.0);
        store.rename(id(1), "新名字".into(), 12.0);
        store.reorder(vec![id(1)], 13.0);
        store.remove(id(1), 14.0);
        assert_eq!(
            store.take_pending(),
            vec![
                LocalChange::Token(id(1), 10.0),
                LocalChange::Upsert(id(1), 10.0),
                LocalChange::Upsert(id(1), 12.0),
                LocalChange::Order(13.0),
                LocalChange::TokenForgotten(id(1)),
                LocalChange::Delete(id(1), 14.0),
            ]
        );
        assert!(store.take_pending().is_empty());
        assert_eq!(store.token(id(1)), None);
        assert_eq!(store.state().active_id, None);
    }

    #[test]
    fn hidden_server_is_shown_again_when_chosen() {
        let (store, _, _) = store();
        store.add(account(1, "a"), "t".into(), 1.0);
        let mut hidden = account(2, "b");
        hidden.aggregation_disabled = true;
        store.add(hidden.clone(), "t".into(), 2.0);
        // 刚添加就切过去了，显示随之打开
        assert_eq!(store.state().home, vec![id(1), id(2)]);

        // 把当前这台的显示关掉，当前服务器让给另一台
        store.update(hidden, None, 3.0);
        let state = store.state();
        assert_eq!(state.active_id, Some(id(1)));
        assert_eq!(state.home, vec![id(1)]);
    }

    #[test]
    fn locked_server_stays_off_the_home_page() {
        let (store, _, _) = store();
        store.add(account(1, "a"), "t".into(), 1.0);
        store.add(account(2, "b"), "t".into(), 2.0);
        store.set_encrypted(id(2), true, 3.0);
        assert_eq!(store.state().home, vec![id(1)]);
        store.mark_unlocked(id(2));
        assert_eq!(store.state().home, vec![id(1), id(2)]);
        // 重新加密后要再解锁
        store.set_encrypted(id(2), true, 4.0);
        assert_eq!(store.state().unlocked, Vec::<String>::new());
    }

    #[test]
    fn synced_list_replaces_local_without_uploading() {
        let (store, _, secrets) = store();
        store.add(account(1, "a"), "t1".into(), 1.0);
        store.add(account(2, "b"), "t2".into(), 2.0);
        store.set_default_home(id(2), 3.0);
        store.take_pending();
        store.take_stale();

        store.replace_from_sync(vec![account(1, "a"), account(3, "c")]);
        let state = store.state();
        assert_eq!(state.accounts.iter().map(|account| account.id.clone()).collect::<Vec<_>>(), vec![id(1), id(3)]);
        assert_eq!(state.default_home_id, Some(id(1)));
        assert_eq!(state.active_id, Some(id(1)));
        assert!(store.take_pending().is_empty());
        assert!(secrets.local.lock().unwrap().get(&id(2)).is_none());
        let stale = store.take_stale();
        assert!(stale.contains(&id(2)) && stale.contains(&id(3)));
    }
}
