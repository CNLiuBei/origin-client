//! 设备之间同步服务器列表和设置的规则，以及同步数据的 JSON 写法。
//! 时间一律是 1970 年起的秒数。各平台只负责把数据存到哪里、怎么送到另一台设备。

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::account::{normalized_uuid, uuid, uuids, ServerAccount};

/// 时间戳相差不到这么多秒算同一时刻，免得浮点误差让两边来回覆盖
const TOLERANCE: f64 = 0.001;

/// 对方的记录是否比本机的新。本机没有时间戳时视为最旧
pub fn stamp_is_newer(remote: f64, local: Option<f64>) -> bool {
    remote - local.unwrap_or(f64::NEG_INFINITY) > TOLERANCE
}

/// 一台服务器在同步数据里的记录。删除也是一条记录，这样别的设备才知道要删
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, uniffi::Record)]
pub struct AccountEnvelope {
    #[serde(deserialize_with = "uuid")]
    pub id: String,
    #[serde(rename = "updatedAt")]
    pub updated_at: f64,
    #[serde(rename = "isDeleted")]
    pub is_deleted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<ServerAccount>,
}

/// 服务器的排列顺序
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, uniffi::Record)]
pub struct OrderEnvelope {
    #[serde(rename = "updatedAt")]
    pub updated_at: f64,
    #[serde(deserialize_with = "uuids")]
    pub ids: Vec<String>,
}

/// 一项设置的值。四种类型里只会有一个有值
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, uniffi::Record)]
pub struct SyncSetting {
    #[serde(rename = "updatedAt")]
    pub updated_at: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integer: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flag: Option<bool>,
}

/// 参与同步的一台设备
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, uniffi::Record)]
pub struct SyncDevice {
    pub id: String,
    pub name: String,
    /// iphone、ipad、mac 等
    pub kind: String,
    /// 最近一次出现的时间
    pub seen: f64,
}

/// 一台设备的全部同步数据
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, uniffi::Record)]
pub struct SyncBlob {
    pub accounts: Vec<AccountEnvelope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<OrderEnvelope>,
    pub settings: HashMap<String, SyncSetting>,
    pub devices: Vec<SyncDevice>,
}

/// 局域网里直接发给另一台设备的整包，比 `SyncBlob` 多了登录令牌
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, uniffi::Record)]
pub struct PeerPayload {
    pub blob: SyncBlob,
    /// 服务器标识到登录令牌
    #[serde(serialize_with = "write_tokens", deserialize_with = "read_tokens")]
    pub tokens: HashMap<String, String>,
    #[serde(rename = "tmdbToken", default, skip_serializing_if = "Option::is_none")]
    pub tmdb_token: Option<String>,
}

/// 苹果平台早先把这张表写成「键、值、键、值」的数组，沿用这个写法，旧版本才读得懂
fn write_tokens<S: Serializer>(tokens: &HashMap<String, String>, serializer: S) -> Result<S::Ok, S::Error> {
    let sorted: BTreeMap<&String, &String> = tokens.iter().collect();
    serializer.collect_seq(sorted.into_iter().flat_map(|(id, token)| [id, token]))
}

fn read_tokens<'de, D: Deserializer<'de>>(deserializer: D) -> Result<HashMap<String, String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Tokens {
        Pairs(Vec<String>),
        Table(HashMap<String, String>),
    }
    let pairs: Vec<(String, String)> = match Tokens::deserialize(deserializer)? {
        Tokens::Table(table) => table.into_iter().collect(),
        Tokens::Pairs(flat) => {
            if flat.len() % 2 != 0 {
                return Err(serde::de::Error::custom("令牌表不成对"));
            }
            flat.chunks(2).map(|pair| (pair[0].clone(), pair[1].clone())).collect()
        }
    };
    pairs
        .into_iter()
        .map(|(id, token)| match normalized_uuid(&id) {
            Some(id) => Ok((id, token)),
            None => Err(serde::de::Error::custom(format!("不是 UUID：{id}"))),
        })
        .collect()
}

/// 旧版本把整份服务器列表和令牌放在云端的同一个键里
#[derive(Clone, Debug, PartialEq, Deserialize, uniffi::Record)]
pub struct LegacyServerPayload {
    pub accounts: Vec<ServerAccount>,
    #[serde(deserialize_with = "read_tokens")]
    pub tokens: HashMap<String, String>,
}

pub fn decode_legacy_server_payload(data: Vec<u8>) -> Option<LegacyServerPayload> {
    serde_json::from_slice(&data).ok()
}

macro_rules! codec {
    ($encode:ident, $decode:ident, $kind:ty) => {
        #[uniffi::export]
        pub fn $encode(value: $kind) -> Vec<u8> {
            serde_json::to_vec(&value).unwrap_or_default()
        }

        /// 读不出来时返回 None
        #[uniffi::export]
        pub fn $decode(data: Vec<u8>) -> Option<$kind> {
            serde_json::from_slice(&data).ok()
        }
    };
}

codec!(encode_account_envelope, decode_account_envelope, AccountEnvelope);
codec!(encode_order_envelope, decode_order_envelope, OrderEnvelope);
codec!(encode_sync_device, decode_sync_device, SyncDevice);
codec!(encode_sync_blob, decode_sync_blob, SyncBlob);
codec!(encode_peer_payload, decode_peer_payload, PeerPayload);

/// 本机当前的服务器列表
#[derive(Clone, Debug, uniffi::Record)]
pub struct LocalAccounts {
    pub accounts: Vec<ServerAccount>,
    /// 每台服务器最后改动的时间。删掉的服务器也留着，用来告诉别的设备
    pub stamps: HashMap<String, f64>,
    pub order_updated_at: Option<f64>,
}

/// 同一台服务器登录了两次，合并成一条。`loser` 的令牌在 `winner` 没有令牌时要挪过去
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct AccountMerge {
    pub winner: String,
    pub loser: String,
    /// 挪令牌时给它记的时间
    pub token_stamp: Option<f64>,
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct AccountSyncPlan {
    /// 合并后的列表，已排好顺序
    pub accounts: Vec<ServerAccount>,
    pub stamps: HashMap<String, f64>,
    pub order_updated_at: Option<f64>,
    /// 本机更新、要送给对方的记录
    pub uploads: Vec<AccountEnvelope>,
    pub upload_order: bool,
    pub merges: Vec<AccountMerge>,
}

/// 按时间戳合并服务器。没有时间戳的本机记录视为更旧，这样另一台设备已有的资料不会被出厂空列表盖掉。
pub fn plan_account_sync(local: LocalAccounts, remote: Vec<AccountEnvelope>, remote_order: Option<OrderEnvelope>, now: f64) -> AccountSyncPlan {
    let mut by_id: BTreeMap<String, ServerAccount> = local.accounts.iter().map(|account| (account.id.clone(), account.clone())).collect();
    let mut stamps = local.stamps.clone();
    let mut uploads = Vec::new();
    let remote_ids: HashSet<&String> = remote.iter().map(|item| &item.id).collect();

    for item in &remote {
        let local_date = stamps.get(&item.id).copied();
        if stamp_is_newer(item.updated_at, local_date) {
            stamps.insert(item.id.clone(), item.updated_at);
            match &item.account {
                Some(account) if !item.is_deleted => {
                    if account.id == item.id {
                        by_id.insert(item.id.clone(), account.clone());
                    }
                }
                _ => {
                    by_id.remove(&item.id);
                }
            }
        } else if let Some(local_date) = local_date.filter(|date| date - item.updated_at > TOLERANCE) {
            let account = by_id.get(&item.id).cloned();
            uploads.push(AccountEnvelope { id: item.id.clone(), updated_at: local_date, is_deleted: account.is_none(), account });
        }
    }

    for account in by_id.values().filter(|account| !remote_ids.contains(&account.id)) {
        let stamp = *stamps.entry(account.id.clone()).or_insert(now);
        uploads.push(AccountEnvelope { id: account.id.clone(), updated_at: stamp, is_deleted: false, account: Some(account.clone()) });
    }

    // 关闭同步期间的删除也要上传；远端可能保留旧账号，或尚未收到过这条记录。
    let deleted: BTreeMap<&String, f64> = stamps.iter().filter(|(id, _)| !by_id.contains_key(*id) && !remote_ids.contains(id)).map(|(id, stamp)| (id, *stamp)).collect();
    for (id, stamp) in deleted {
        uploads.push(AccountEnvelope { id: id.clone(), updated_at: stamp, is_deleted: true, account: None });
    }

    let merges = dedupe(&mut by_id, &mut stamps, &mut uploads, now);

    let remote_order_wins = remote_order.as_ref().is_some_and(|order| stamp_is_newer(order.updated_at, local.order_updated_at));
    let order_ids: Vec<String> = match &remote_order {
        Some(order) if remote_order_wins => order.ids.clone(),
        _ => local.accounts.iter().map(|account| account.id.clone()).collect(),
    };
    let mut ordered = Vec::new();
    let mut seen = HashSet::new();
    for id in order_ids.iter().chain(by_id.keys()) {
        if let Some(account) = by_id.get(id) {
            if seen.insert(id.clone()) {
                ordered.push(account.clone());
            }
        }
    }

    let remote_order_date = remote_order.as_ref().map(|order| order.updated_at);
    let (order_updated_at, upload_order) = if remote_order_wins {
        (remote_order_date, false)
    } else {
        match local.order_updated_at {
            None if remote_order.is_none() && !ordered.is_empty() => (Some(now), true),
            Some(date) if stamp_is_newer(date, remote_order_date) => (Some(date), true),
            other => (other, false),
        }
    };

    AccountSyncPlan { accounts: ordered, stamps, order_updated_at, uploads, upload_order, merges }
}

/// 类型、地址和用户名都一样的是同一个登录，留下最近改动的那条
fn dedupe(by_id: &mut BTreeMap<String, ServerAccount>, stamps: &mut HashMap<String, f64>, uploads: &mut Vec<AccountEnvelope>, now: f64) -> Vec<AccountMerge> {
    let mut groups: BTreeMap<(String, String, String), Vec<String>> = BTreeMap::new();
    for account in by_id.values() {
        let key = (account.kind.display_name().to_string(), account.base_url.clone(), account.username.clone());
        groups.entry(key).or_default().push(account.id.clone());
    }
    let mut merges = Vec::new();
    for ids in groups.into_values().filter(|ids| ids.len() > 1) {
        let stamp_of = |id: &String, stamps: &HashMap<String, f64>| stamps.get(id).copied().unwrap_or(f64::NEG_INFINITY);
        // 时间一样时留标识最小的，各台设备才会选中同一条
        let mut winner = ids[0].clone();
        for id in &ids[1..] {
            if stamp_of(id, stamps) > stamp_of(&winner, stamps) {
                winner = id.clone();
            }
        }
        for loser in ids.into_iter().filter(|id| *id != winner) {
            by_id.remove(&loser);
            let loser_stamp = stamps.insert(loser.clone(), now);
            uploads.retain(|envelope| envelope.id != loser);
            uploads.push(AccountEnvelope { id: loser.clone(), updated_at: now, is_deleted: true, account: None });
            merges.push(AccountMerge { winner: winner.clone(), loser, token_stamp: stamps.get(&winner).copied().or(loser_stamp) });
        }
    }
    merges
}

/// 当前线路是每台设备按自己的网络测出来的，留用本机的。否则一台在家一台在外，两边会来回改写对方。
pub fn keep_local_lines(local: Vec<ServerAccount>, merged: Vec<ServerAccount>) -> Vec<ServerAccount> {
    let mut merged = merged;
    for account in &mut merged {
        let Some(mine) = local.iter().find(|candidate| candidate.id == account.id) else { continue };
        if mine.active_line_id == account.active_line_id {
            continue;
        }
        let still_exists = match &mine.active_line_id {
            None => true,
            Some(id) => account.backup_lines.iter().any(|line| &line.id == id),
        };
        if still_exists {
            account.active_line_id = mine.active_line_id.clone();
        }
    }
    merged
}

/// 把本机的状态打成一份同步数据。`remote` 是刚合并过的对方记录，对方的删除记录要原样带上。
pub fn make_sync_blob(
    local: LocalAccounts,
    remote: Vec<AccountEnvelope>,
    settings: HashMap<String, SyncSetting>,
    devices: Vec<SyncDevice>,
    now: f64,
) -> SyncBlob {
    let mut accounts: Vec<AccountEnvelope> = local
        .accounts
        .iter()
        .map(|account| AccountEnvelope {
            id: account.id.clone(),
            updated_at: local.stamps.get(&account.id).copied().unwrap_or(now),
            is_deleted: false,
            account: Some(account.clone()),
        })
        .collect();
    let mut known: HashSet<String> = accounts.iter().map(|envelope| envelope.id.clone()).collect();
    let deleted: BTreeMap<&String, f64> = local.stamps.iter().map(|(id, stamp)| (id, *stamp)).collect();
    let tombstones = deleted.into_iter().map(|(id, stamp)| (id.clone(), stamp)).chain(remote.iter().filter(|item| item.is_deleted).map(|item| (item.id.clone(), item.updated_at)));
    for (id, stamp) in tombstones {
        if known.insert(id.clone()) {
            accounts.push(AccountEnvelope { id, updated_at: stamp, is_deleted: true, account: None });
        }
    }
    let order = OrderEnvelope {
        updated_at: local.order_updated_at.unwrap_or(now),
        ids: local.accounts.iter().map(|account| account.id.clone()).collect(),
    };
    SyncBlob { accounts, order: Some(order), settings, devices }
}

/// 把刚看到的本机记进设备列表，去掉太久没出现的，最近出现的排前面
pub fn merge_sync_devices(known: Vec<SyncDevice>, this_device: SyncDevice, now: f64) -> Vec<SyncDevice> {
    const RETENTION: f64 = 90.0 * 24.0 * 60.0 * 60.0;
    let mut by_id: BTreeMap<String, SyncDevice> = known.into_iter().map(|device| (device.id.clone(), device)).collect();
    by_id.insert(this_device.id.clone(), this_device);
    let mut devices: Vec<SyncDevice> = by_id.into_values().filter(|device| device.seen > now - RETENTION).collect();
    devices.sort_by(|left, right| right.seen.total_cmp(&left.seen));
    devices
}

/// 云端保存的登录令牌
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct SyncToken {
    /// 旧版本写的纯令牌没有时间，视为最旧
    pub stamp: Option<f64>,
    pub value: String,
}

/// `v1` 开头带时间戳；旧版本写进去的纯令牌没有时间戳。
#[uniffi::export]
pub fn decode_sync_token(raw: String) -> SyncToken {
    let mut parts = raw.splitn(3, '\n');
    if let (Some("v1"), Some(stamp), Some(value)) = (parts.next(), parts.next(), parts.next()) {
        if let Ok(stamp) = stamp.parse::<f64>() {
            return SyncToken { stamp: Some(stamp), value: value.to_string() };
        }
    }
    SyncToken { stamp: None, value: raw }
}

#[uniffi::export]
pub fn encode_sync_token(value: String, stamp: f64) -> String {
    format!("v1\n{stamp}\n{value}")
}

/// 该用哪边的登录令牌
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum TokenDecision {
    /// 两边一致，或本机的更新
    KeepLocal,
    /// 令牌一样，只把本机的时间改成对方的
    AdoptStamp,
    /// 换成对方的令牌
    AdoptRemote,
}

/// 收到对方的令牌时怎么办。对方没有更新的时间戳时，保留本机刚写入的令牌。
pub fn decide_token(local: Option<String>, local_stamp: Option<f64>, remote: String, remote_stamp: Option<f64>) -> TokenDecision {
    let newer = remote_stamp.is_some_and(|stamp| stamp_is_newer(stamp, local_stamp));
    match local {
        Some(local) if local == remote => {
            if newer {
                TokenDecision::AdoptStamp
            } else {
                TokenDecision::KeepLocal
            }
        }
        Some(_) if !newer => TokenDecision::KeepLocal,
        _ => TokenDecision::AdoptRemote,
    }
}

/// 本机的令牌要不要写到云端。云端更新时不写；两边令牌和时间都一样时也不用写。
pub fn should_upload_token(local: String, local_stamp: Option<f64>, remote: Option<SyncToken>) -> bool {
    let Some(remote) = remote else { return true };
    let local_date = local_stamp.unwrap_or(f64::NEG_INFINITY);
    let remote_date = remote.stamp.unwrap_or(f64::NEG_INFINITY);
    if remote_date - local_date > TOLERANCE {
        return false;
    }
    let same_moment = remote_date == local_date || (remote_date - local_date).abs() <= TOLERANCE;
    !(remote.value == local && same_moment)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::tests::{account, id};

    fn local(accounts: &[ServerAccount], stamps: &[(u32, f64)], order: Option<f64>) -> LocalAccounts {
        LocalAccounts { accounts: accounts.to_vec(), stamps: stamps.iter().map(|(n, stamp)| (id(*n), *stamp)).collect(), order_updated_at: order }
    }

    fn present(account: &ServerAccount, at: f64) -> AccountEnvelope {
        AccountEnvelope { id: account.id.clone(), updated_at: at, is_deleted: false, account: Some(account.clone()) }
    }

    fn deleted(n: u32, at: f64) -> AccountEnvelope {
        AccountEnvelope { id: id(n), updated_at: at, is_deleted: true, account: None }
    }

    fn ids(accounts: &[ServerAccount]) -> Vec<String> {
        accounts.iter().map(|account| account.id.clone()).collect()
    }

    #[test]
    fn newer_remote_record_replaces_or_deletes_local() {
        let mine = account(1, "me");
        let mut theirs = mine.clone();
        theirs.name = "改过名".into();
        let plan = plan_account_sync(local(&[mine.clone(), account(2, "b")], &[(1, 10.0), (2, 10.0)], Some(5.0)), vec![present(&theirs, 20.0), deleted(2, 20.0)], None, 100.0);
        assert_eq!(plan.accounts, [theirs]);
        assert_eq!(plan.stamps[&id(1)], 20.0);
        assert_eq!(plan.stamps[&id(2)], 20.0);
        assert!(plan.uploads.is_empty());

        // 本机没有时间戳的记录视为更旧
        let plan = plan_account_sync(local(&[mine], &[], None), vec![deleted(1, 1.0)], None, 100.0);
        assert!(plan.accounts.is_empty() && plan.uploads.is_empty());
    }

    #[test]
    fn newer_local_record_is_uploaded() {
        let mine = account(1, "me");
        let plan = plan_account_sync(local(&[mine.clone()], &[(1, 30.0), (2, 40.0)], Some(5.0)), vec![deleted(1, 20.0), present(&account(2, "b"), 20.0)], None, 100.0);
        assert_eq!(plan.accounts, [mine.clone()]);
        assert_eq!(plan.uploads, [present(&mine, 30.0), deleted(2, 40.0)]);

        // 相差不到一毫秒算同一时刻，两边都不动
        let plan = plan_account_sync(local(&[mine.clone()], &[(1, 20.0005)], Some(5.0)), vec![deleted(1, 20.0)], None, 100.0);
        assert_eq!(plan.accounts, [mine]);
        assert!(plan.uploads.is_empty());
    }

    #[test]
    fn records_the_other_side_never_saw_are_uploaded() {
        let fresh = account(1, "me");
        let plan = plan_account_sync(local(&[fresh.clone()], &[(3, 7.0)], None), vec![], None, 100.0);
        assert_eq!(plan.uploads, [present(&fresh, 100.0), deleted(3, 7.0)]);
        assert_eq!(plan.stamps[&id(1)], 100.0);
        assert_eq!((plan.order_updated_at, plan.upload_order), (Some(100.0), true));
    }

    #[test]
    fn a_record_whose_account_belongs_to_another_id_is_ignored() {
        let envelope = AccountEnvelope { id: id(1), updated_at: 20.0, is_deleted: false, account: Some(account(2, "x")) };
        let plan = plan_account_sync(local(&[], &[], None), vec![envelope], None, 100.0);
        assert!(plan.accounts.is_empty());
    }

    #[test]
    fn order_follows_whichever_side_changed_it_last() {
        let all = [account(1, "a"), account(2, "b"), account(3, "c")];
        let remote: Vec<_> = all.iter().map(|account| present(account, 1.0)).collect();
        let stamps = [(1, 1.0), (2, 1.0), (3, 1.0)];
        let theirs = OrderEnvelope { updated_at: 50.0, ids: vec![id(3), id(9), id(1), id(3)] };

        let plan = plan_account_sync(local(&all, &stamps, Some(10.0)), remote.clone(), Some(theirs.clone()), 100.0);
        // 对方的顺序里没提到的排在最后，已经不存在的和重复的跳过
        assert_eq!(ids(&plan.accounts), [id(3), id(1), id(2)]);
        assert_eq!((plan.order_updated_at, plan.upload_order), (Some(50.0), false));

        let plan = plan_account_sync(local(&all, &stamps, Some(60.0)), remote.clone(), Some(theirs.clone()), 100.0);
        assert_eq!(ids(&plan.accounts), [id(1), id(2), id(3)]);
        assert_eq!((plan.order_updated_at, plan.upload_order), (Some(60.0), true));

        let plan = plan_account_sync(local(&all, &stamps, None), remote.clone(), Some(theirs), 100.0);
        assert_eq!(ids(&plan.accounts), [id(3), id(1), id(2)]);

        let plan = plan_account_sync(local(&[], &[], None), vec![], None, 100.0);
        assert_eq!((plan.order_updated_at, plan.upload_order), (None, false));
    }

    #[test]
    fn the_same_login_added_on_two_devices_becomes_one() {
        let mine = account(1, "me");
        let theirs = account(2, "me");
        let plan = plan_account_sync(local(&[mine.clone()], &[(1, 10.0)], Some(1.0)), vec![present(&theirs, 20.0)], None, 100.0);
        assert_eq!(plan.accounts, [theirs]);
        assert_eq!(plan.merges, [AccountMerge { winner: id(2), loser: id(1), token_stamp: Some(20.0) }]);
        // 被合并掉的那条只上传删除记录
        assert_eq!(plan.uploads, [deleted(1, 100.0)]);
        assert_eq!(plan.stamps[&id(1)], 100.0);

        // 用户名不同是两个登录
        let plan = plan_account_sync(local(&[mine], &[(1, 10.0)], Some(1.0)), vec![present(&account(2, "you"), 20.0)], None, 100.0);
        assert_eq!(plan.accounts.len(), 2);
        assert!(plan.merges.is_empty());

        // 时间一样时各台设备都留标识最小的
        let plan = plan_account_sync(local(&[account(2, "me"), account(1, "me")], &[(1, 5.0), (2, 5.0)], Some(1.0)), vec![], None, 100.0);
        assert_eq!(ids(&plan.accounts), [id(1)]);
    }

    #[test]
    fn each_device_keeps_its_own_line() {
        use crate::account::ServerLine;
        let line = ServerLine { id: id(7), name: String::new(), url: "https://out.invalid".into() };
        let mut mine = account(1, "me");
        mine.backup_lines = vec![line.clone()];
        mine.active_line_id = Some(id(7));
        let mut theirs = mine.clone();
        theirs.active_line_id = None;
        assert_eq!(keep_local_lines(vec![mine.clone()], vec![theirs.clone()]), [mine.clone()]);

        // 对方把这条线路删了，本机就不能再指着它
        theirs.backup_lines.clear();
        assert_eq!(keep_local_lines(vec![mine.clone()], vec![theirs.clone()]), [theirs.clone()]);

        // 本机在主线路，对方在备用线路：留在主线路
        let mut on_main = mine.clone();
        on_main.active_line_id = None;
        assert_eq!(keep_local_lines(vec![on_main.clone()], vec![mine.clone()]), [on_main]);
        // 本机没有的服务器原样接收
        assert_eq!(keep_local_lines(vec![], vec![mine.clone()]), [mine]);
    }

    #[test]
    fn blob_carries_deletions_from_both_sides() {
        let mine = account(1, "me");
        let blob = make_sync_blob(local(&[mine.clone()], &[(2, 5.0)], None), vec![deleted(3, 6.0), deleted(2, 9.0), present(&account(4, "x"), 1.0)], HashMap::new(), vec![], 100.0);
        assert_eq!(blob.accounts, [present(&mine, 100.0), deleted(2, 5.0), deleted(3, 6.0)]);
        assert_eq!(blob.order, Some(OrderEnvelope { updated_at: 100.0, ids: vec![id(1)] }));
    }

    #[test]
    fn devices_are_listed_newest_first() {
        let device = |name: &str, seen: f64| SyncDevice { id: name.into(), name: name.into(), kind: "mac".into(), seen };
        let day = 86_400.0;
        let now = 1000.0 * day;
        let devices = merge_sync_devices(vec![device("old", now - 91.0 * day), device("b", now - day), device("me", now - 5.0 * day)], device("me", now), now);
        assert_eq!(devices, [device("me", now), device("b", now - day)]);
    }

    #[test]
    fn reads_what_apple_devices_write() {
        let json = format!(
            r#"{{"blob":{{"accounts":[{{"id":"{a}","updatedAt":1700000000.5,"isDeleted":false,"account":{{"id":"{a}","kind":"plex","name":"家",
            "baseURL":"https:\/\/plex.invalid:32400","userID":"1","username":"me","machineID":"abc","note":"","backupLines":[],"aggregationDisabled":false,
            "isEncrypted":false,"advanced":{{"timeout":20,"allowsInsecureTLS":false}}}}}},{{"id":"{b}","updatedAt":3,"isDeleted":true}}],
            "order":{{"updatedAt":2,"ids":["{a}"]}},
            "settings":{{"autoPlay":{{"updatedAt":5,"flag":true}},"rate":{{"updatedAt":6,"number":1.5}},"lang":{{"updatedAt":7,"text":"zh"}},"skip":{{"updatedAt":8,"integer":10}}}},
            "devices":[{{"id":"d","name":"Mac","kind":"mac","seen":9}}]}},
            "tokens":["{lower}","tok"],"tmdbToken":"t"}}"#,
            a = id(1),
            b = id(2),
            lower = id(1).to_lowercase()
        );
        let payload = decode_peer_payload(json.into_bytes()).unwrap();
        assert_eq!(payload.blob.accounts.len(), 2);
        assert_eq!(payload.blob.accounts[0].account.as_ref().unwrap().base_url, "https://plex.invalid:32400");
        assert_eq!(payload.blob.accounts[1], deleted(2, 3.0));
        assert_eq!(payload.blob.settings["autoPlay"].flag, Some(true));
        assert_eq!(payload.blob.settings["rate"].number, Some(1.5));
        assert_eq!(payload.blob.settings["skip"].integer, Some(10));
        assert_eq!(payload.tokens, HashMap::from([(id(1), "tok".to_string())]));
        assert_eq!(payload.tmdb_token.as_deref(), Some("t"));

        let again = decode_peer_payload(encode_peer_payload(payload.clone())).unwrap();
        assert_eq!(again, payload);
        let text = String::from_utf8(encode_peer_payload(payload)).unwrap();
        assert!(text.contains(&format!(r#""tokens":["{}","tok"]"#, id(1))), "{text}");
        assert!(!text.contains("null"), "{text}");
    }

    #[test]
    fn broken_payloads_are_rejected_whole() {
        assert_eq!(decode_peer_payload(b"{}".to_vec()), None);
        let odd = r#"{"blob":{"accounts":[],"settings":{},"devices":[]},"tokens":["only-one"]}"#;
        assert_eq!(decode_peer_payload(odd.as_bytes().to_vec()), None);
        let table = format!(r#"{{"blob":{{"accounts":[],"settings":{{}},"devices":[]}},"tokens":{{"{}":"tok"}}}}"#, id(4));
        assert_eq!(decode_peer_payload(table.into_bytes()).unwrap().tokens[&id(4)], "tok");
        assert_eq!(decode_account_envelope(br#"{"id":"nope","updatedAt":1,"isDeleted":true}"#.to_vec()), None);
    }

    #[test]
    fn reads_the_old_single_key_payload() {
        let json = format!(
            r#"{{"accounts":[{{"id":"{a}","kind":"jellyfin","name":"家","baseURL":"http:\/\/10.0.0.2:8096","userID":"u","username":"me"}}],"tokens":["{a}","tok"]}}"#,
            a = id(1)
        );
        let payload = decode_legacy_server_payload(json.into_bytes()).unwrap();
        assert_eq!(payload.accounts[0].base_url, "http://10.0.0.2:8096");
        assert_eq!(payload.tokens[&id(1)], "tok");
        assert_eq!(decode_legacy_server_payload(b"[]".to_vec()), None);
    }

    #[test]
    fn cloud_tokens_carry_their_time() {
        assert_eq!(decode_sync_token(encode_sync_token("abc\ndef".into(), 1700000000.25)), SyncToken { stamp: Some(1700000000.25), value: "abc\ndef".into() });
        assert_eq!(decode_sync_token("v1\n1700000000.0\ntok".into()), SyncToken { stamp: Some(1700000000.0), value: "tok".into() });
        assert_eq!(decode_sync_token("plain-token".into()), SyncToken { stamp: None, value: "plain-token".into() });
        assert_eq!(decode_sync_token("v1\nsoon\ntok".into()).stamp, None);
    }

    #[test]
    fn a_token_just_written_locally_is_not_overwritten() {
        use TokenDecision::*;
        let token = |text: &str| Some(text.to_string());
        assert_eq!(decide_token(None, None, "r".into(), None), AdoptRemote);
        assert_eq!(decide_token(token("l"), Some(10.0), "r".into(), Some(20.0)), AdoptRemote);
        assert_eq!(decide_token(token("l"), Some(20.0), "r".into(), Some(10.0)), KeepLocal);
        assert_eq!(decide_token(token("l"), None, "r".into(), None), KeepLocal);
        assert_eq!(decide_token(token("l"), None, "r".into(), Some(1.0)), AdoptRemote);
        assert_eq!(decide_token(token("r"), Some(10.0), "r".into(), Some(20.0)), AdoptStamp);
        assert_eq!(decide_token(token("r"), Some(20.0), "r".into(), Some(20.0)), KeepLocal);

        let remote = |value: &str, stamp| Some(SyncToken { stamp, value: value.to_string() });
        assert!(should_upload_token("l".into(), Some(5.0), None));
        assert!(!should_upload_token("l".into(), Some(5.0), remote("r", Some(9.0))));
        assert!(should_upload_token("l".into(), Some(9.0), remote("r", Some(5.0))));
        assert!(!should_upload_token("l".into(), Some(5.0), remote("l", Some(5.0))));
        assert!(should_upload_token("l".into(), Some(5.0), remote("r", Some(5.0))));
        assert!(!should_upload_token("l".into(), None, remote("l", None)));
        assert!(should_upload_token("l".into(), None, remote("r", None)));
    }
}
