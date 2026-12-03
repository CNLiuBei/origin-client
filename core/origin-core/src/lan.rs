//! 同一局域网的设备之间直接同步，不经过云端。
//!
//! 打开的设备会互相发现。向附近的设备发起配对，对方核对两边显示的 6 位数字后允许，双方就拿到同一把组密钥；
//! 之后的连接都用它做预共享密钥，组外的设备连不上也看不到内容。
//!
//! 这里是整套流程的状态机：谁先发什么、收到之后怎么走、什么时候超时、和谁建立连接。
//! 平台只做三件事：发现设备、建立连接并收发数据、按这里给出的动作去执行。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::cloud::SyncEngine;
use crate::pairing::{
    decode_lan_message, decode_lan_playback, encode_lan_frame, encode_lan_playback, group_fingerprint, group_psk, new_group_key, pairing_commitment,
    pairing_open, pairing_seal, LanMessage, LanMessageKind, LanPlayback, PairingAuthorization, PairingKey,
};
use crate::platform::{KeyValueStore, SecretStore};
use crate::sync::SyncDevice;

const ENABLED_KEY: &str = "lanSyncEnabled";
const GROUP_KEY: &str = "origin.lan-group-key";
const SYNC_LABEL: &str = "origin-sync";

/// 平台在局域网里发现的一台设备
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct FoundDevice {
    /// 平台自己认得的编号，连接时原样交回
    pub handle: u64,
    pub id: String,
    pub name: String,
    pub kind: String,
    /// 对方广播的组指纹。没配对过的设备没有
    pub group: Option<String>,
    /// 同一台设备在几块网卡上都被发现时，数字小的优先（无线和有线网在前）
    pub rank: u32,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct LanPeer {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub is_connected: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum PairingFailure {
    /// 要配对的设备已经不在附近
    Gone,
    /// 对方一直没有回应
    NoResponse,
    Rejected,
    /// 连接断了或对方发来的内容不对
    Failed,
}

#[derive(Clone, Debug, PartialEq, uniffi::Enum)]
pub enum PairingState {
    Idle,
    /// 本机发起了配对，等对方确认。数字算出来之前 code 为空
    Waiting { name: String, code: Option<String> },
    Paired { name: String },
    Failed { name: String, reason: PairingFailure },
}

/// 等本机用户确认的配对：核对两边显示的数字
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct PairRequest {
    pub name: String,
    pub code: String,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct LanSnapshot {
    pub enabled: bool,
    pub is_paired: bool,
    /// 本机所在组的指纹，放进广播里
    pub group: Option<String>,
    /// 同组、在这个网络里出现过的设备
    pub peers: Vec<LanPeer>,
    /// 附近打开了软件、还没和本机配对的设备
    pub nearby: Vec<LanPeer>,
    pub pairing: PairingState,
    pub request: Option<PairRequest>,
    pub last_synced: Option<f64>,
}

/// 要平台去做的事
#[derive(Clone, Debug, PartialEq, uniffi::Enum)]
pub enum LanAction {
    /// 向发现的设备建立连接，编号记为 `link`。`secure` 为真时用组密钥做预共享密钥，否则是不加密的配对连接
    Connect { link: u64, handle: u64, secure: bool },
    Send { link: u64, frame: Vec<u8> },
    Close { link: u64 },
    /// 先让对方收到最后一条消息，过几秒再断开
    CloseLater { link: u64, seconds: f64 },
    /// 过这么久之后调用 `timer_fired`
    Timer { link: u64, timer: u64, seconds: f64 },
    /// 过这么久之后调用 `connect_discovered`
    RetryConnect { seconds: f64 },
    /// 组密钥变了，重建广播和连接。正在进行的配对连接不动
    Restart,
    /// 同组设备让本机接着播放
    Playback { playback: LanPlayback },
    /// 收到了别的设备的数据，本机的服务器和设置可能变了
    Synced,
}

#[derive(Clone, Copy, PartialEq)]
enum Deadline {
    /// 发起方等对方回应
    Response,
    /// 连上后迟迟不发请求的连接会一直占着配对位置
    Request,
    /// 等本机用户确认
    Confirmation,
}

struct PairLink {
    id: u64,
    outgoing: bool,
    /// 对方的名字。发起方一开始就知道，被请求方从请求里读到
    name: String,
    device: Option<SyncDevice>,
    key: Option<PairingKey>,
    commitment: Option<Vec<u8>>,
    authorization: Option<PairingAuthorization>,
    sent_offer: bool,
    succeeded: bool,
    timer: u64,
    deadline: Deadline,
}

struct SyncLink {
    outgoing: bool,
    peer: Option<String>,
    device: Option<SyncDevice>,
}

struct Inner {
    enabled: bool,
    group: Option<Vec<u8>>,
    next_link: u64,
    next_timer: u64,
    pair: Option<PairLink>,
    request: Option<PairRequest>,
    pairing: PairingState,
    rejected_until: HashMap<String, f64>,
    links: HashMap<u64, SyncLink>,
    discovered: HashMap<String, FoundDevice>,
    pairable: HashMap<String, FoundDevice>,
    last_synced: Option<f64>,
}

fn message(kind: LanMessageKind) -> LanMessage {
    LanMessage { kind, device: None, data: None, public_key: None, version: None }
}

fn send(actions: &mut Vec<LanAction>, link: u64, message: LanMessage) {
    if let Some(frame) = encode_lan_frame(message) {
        actions.push(LanAction::Send { link, frame });
    }
}

/// 同一台设备在几块网卡上都被发现时留下最好的那条
fn best(devices: Vec<FoundDevice>, own_id: &str) -> HashMap<String, FoundDevice> {
    let mut found: HashMap<String, FoundDevice> = HashMap::new();
    for device in devices.into_iter().filter(|device| device.id != own_id) {
        if found.get(&device.id).is_none_or(|existing| device.rank < existing.rank) {
            found.insert(device.id.clone(), device);
        }
    }
    found
}

fn sorted(mut peers: Vec<LanPeer>) -> Vec<LanPeer> {
    peers.sort_by(|left, right| left.name.to_lowercase().cmp(&right.name.to_lowercase()).then_with(|| left.id.cmp(&right.id)));
    peers
}

impl Inner {
    fn fingerprint(&self) -> Option<String> {
        self.group.clone().map(group_fingerprint)
    }

    fn peers(&self) -> Vec<LanPeer> {
        let mut list: HashMap<String, LanPeer> = self
            .discovered
            .values()
            .map(|device| (device.id.clone(), LanPeer { id: device.id.clone(), name: device.name.clone(), kind: device.kind.clone(), is_connected: false }))
            .collect();
        for link in self.links.values() {
            let (Some(id), Some(device)) = (&link.peer, &link.device) else { continue };
            let peer = list.entry(id.clone()).or_insert_with(|| LanPeer { id: id.clone(), name: device.name.clone(), kind: device.kind.clone(), is_connected: false });
            peer.is_connected = true;
        }
        sorted(list.into_values().collect())
    }

    /// 附近的设备里去掉已经同组的，剩下的可以配对
    fn nearby(&self) -> Vec<LanPeer> {
        let group = self.fingerprint();
        let list = self
            .pairable
            .values()
            .filter(|device| group.is_none() || device.group != group)
            .map(|device| LanPeer { id: device.id.clone(), name: device.name.clone(), kind: device.kind.clone(), is_connected: false })
            .collect();
        sorted(list)
    }

    fn arm(&mut self, deadline: Deadline, seconds: f64, actions: &mut Vec<LanAction>) {
        self.next_timer += 1;
        let timer = self.next_timer;
        if let Some(link) = self.pair.as_mut() {
            link.timer = timer;
            link.deadline = deadline;
            actions.push(LanAction::Timer { link: link.id, timer, seconds });
        }
    }

    fn disarm(&mut self) {
        if let Some(link) = self.pair.as_mut() {
            link.timer = 0;
        }
    }

    /// 配对连接没了：对方取消、断开，或本机主动断开
    fn drop_pair(&mut self) {
        let Some(link) = self.pair.take() else { return };
        self.request = None;
        if link.outgoing && !link.succeeded {
            if let PairingState::Waiting { name, .. } = &self.pairing {
                self.pairing = PairingState::Failed { name: name.clone(), reason: PairingFailure::Failed };
            }
        }
    }

    fn close_pair(&mut self, actions: &mut Vec<LanAction>) {
        if let Some(link) = &self.pair {
            actions.push(LanAction::Close { link: link.id });
        }
        self.drop_pair();
    }

    fn send_offer_if_confirmed(&mut self, actions: &mut Vec<LanAction>) {
        let group = self.group.clone().unwrap_or_default();
        let Some(link) = self.pair.as_mut().filter(|link| link.outgoing && !link.sent_offer) else { return };
        let Some(sealed) = link.authorization.as_ref().and_then(|authorization| authorization.seal_group_key(group)) else { return };
        link.sent_offer = true;
        send(actions, link.id, LanMessage { data: Some(sealed), ..message(LanMessageKind::Offer) });
    }

    fn receive_confirmation(&mut self, proof: Option<Vec<u8>>, actions: &mut Vec<LanAction>) {
        let accepted = match (self.pair.as_ref().and_then(|link| link.authorization.as_ref()), proof) {
            (Some(authorization), Some(proof)) => authorization.confirm_remotely(proof),
            _ => false,
        };
        if accepted {
            self.send_offer_if_confirmed(actions);
        } else {
            self.close_pair(actions);
        }
    }

    /// 两台设备之间只由标识较小的一方发起连接，免得同时连对方、出现两条连接
    fn connect_discovered(&mut self, own_id: &str, actions: &mut Vec<LanAction>) {
        if !self.enabled || self.group.is_none() {
            return;
        }
        let mut wanted: Vec<FoundDevice> =
            self.discovered.values().filter(|device| own_id < device.id.as_str() && !self.links.values().any(|link| link.peer.as_ref() == Some(&device.id))).cloned().collect();
        wanted.sort_by(|left, right| left.id.cmp(&right.id));
        for device in wanted {
            self.next_link += 1;
            self.links.insert(self.next_link, SyncLink { outgoing: true, peer: Some(device.id), device: None });
            actions.push(LanAction::Connect { link: self.next_link, handle: device.handle, secure: true });
        }
    }
}

/// 局域网同步
#[derive(uniffi::Object)]
pub struct LanHub {
    prefs: Arc<dyn KeyValueStore>,
    secrets: Arc<dyn SecretStore>,
    sync: Arc<SyncEngine>,
    device: SyncDevice,
    inner: Mutex<Inner>,
}

impl LanHub {
    fn this_device(&self, now: f64) -> SyncDevice {
        SyncDevice { seen: now, ..self.device.clone() }
    }

    fn adopt(&self, inner: &mut Inner, key: Vec<u8>, actions: &mut Vec<LanAction>) {
        if inner.group.as_ref() == Some(&key) {
            return;
        }
        self.secrets.set_data(GROUP_KEY.to_string(), Some(key.clone()), false);
        inner.group = Some(key);
        actions.push(LanAction::Restart);
    }

    fn requester_received(&self, inner: &mut Inner, received: LanMessage, actions: &mut Vec<LanAction>) {
        match received.kind {
            LanMessageKind::Pair => {
                let prepared = inner.pair.as_ref().filter(|link| received.version == Some(2) && link.authorization.is_none()).and_then(|link| {
                    let key = link.key.as_ref()?;
                    let target = received.public_key.clone()?;
                    let secrets = key.secrets(target.clone(), key.public_key(), target)?;
                    let sealed = pairing_seal(secrets.session.clone(), Vec::new())?;
                    Some((secrets, sealed, key.public_key()))
                });
                let Some((secrets, sealed, public_key)) = prepared else { return inner.close_pair(actions) };
                let Some(link) = inner.pair.as_mut() else { return };
                link.authorization = Some(PairingAuthorization::new(secrets.session, true));
                send(actions, link.id, LanMessage { data: Some(sealed), public_key: Some(public_key), ..message(LanMessageKind::Reveal) });
                inner.pairing = PairingState::Waiting { name: link.name.clone(), code: Some(secrets.code.clone()) };
                inner.request = Some(PairRequest { name: link.name.clone(), code: secrets.code });
            }
            LanMessageKind::Confirm => inner.receive_confirmation(received.data, actions),
            LanMessageKind::Done => {
                let key = inner
                    .pair
                    .as_ref()
                    .filter(|link| link.sent_offer)
                    .and_then(|link| link.authorization.as_ref()?.open_group_key(received.data.clone()?))
                    .filter(|key| key.len() == 32);
                let Some(key) = key else { return inner.close_pair(actions) };
                let Some(link) = inner.pair.as_mut() else { return };
                link.succeeded = true;
                inner.pairing = PairingState::Paired { name: link.name.clone() };
                self.adopt(inner, key, actions);
                inner.close_pair(actions);
            }
            LanMessageKind::Reject => {
                if let Some(link) = &inner.pair {
                    inner.pairing = PairingState::Failed { name: link.name.clone(), reason: PairingFailure::Rejected };
                }
                inner.close_pair(actions);
            }
            _ => {}
        }
    }

    fn target_received(&self, inner: &mut Inner, received: LanMessage, now: f64, actions: &mut Vec<LanAction>) {
        match received.kind {
            LanMessageKind::Request => {
                let fresh = inner.pair.as_ref().is_some_and(|link| link.key.is_none());
                let device = received.device.clone().filter(|device| device.id != self.device.id);
                let commitment = received.data.clone().filter(|data| data.len() == 32);
                let (true, Some(2), Some(device), Some(commitment)) = (fresh, received.version, device, commitment) else {
                    return inner.close_pair(actions);
                };
                let rejected = inner.rejected_until.get(&device.id).is_some_and(|until| *until > now);
                let Some(link) = inner.pair.as_mut() else { return };
                if rejected {
                    send(actions, link.id, message(LanMessageKind::Reject));
                    actions.push(LanAction::CloseLater { link: link.id, seconds: 2.0 });
                    return;
                }
                let key = PairingKey::new();
                send(actions, link.id, LanMessage { public_key: Some(key.public_key()), version: Some(2), ..message(LanMessageKind::Pair) });
                link.name = device.name.clone();
                link.device = Some(device);
                link.commitment = Some(commitment);
                link.key = Some(key);
            }
            LanMessageKind::Reveal => {
                let secrets = inner.pair.as_ref().filter(|link| link.authorization.is_none() && link.device.is_some()).and_then(|link| {
                    let key = link.key.as_ref()?;
                    let requester = received.public_key.clone()?;
                    if pairing_commitment(requester.clone()) != *link.commitment.as_ref()? {
                        return None;
                    }
                    let secrets = key.secrets(requester.clone(), requester, key.public_key())?;
                    // 发起方用会话密钥封了一段空内容，能解开说明两边算出的是同一把密钥
                    pairing_open(secrets.session.clone(), received.data.clone()?).filter(|offered| offered.is_empty())?;
                    Some(secrets)
                });
                let Some(secrets) = secrets else { return inner.close_pair(actions) };
                let Some(link) = inner.pair.as_mut() else { return };
                link.authorization = Some(PairingAuthorization::new(secrets.session, false));
                inner.request = Some(PairRequest { name: link.name.clone(), code: secrets.code });
                inner.arm(Deadline::Confirmation, 60.0, actions);
            }
            LanMessageKind::Confirm => inner.receive_confirmation(received.data, actions),
            LanMessageKind::Offer => {
                let offered = inner
                    .pair
                    .as_ref()
                    .filter(|link| !link.succeeded)
                    .and_then(|link| link.authorization.as_ref()?.open_group_key(received.data.clone()?));
                let Some(offered) = offered else { return inner.close_pair(actions) };
                // 被请求方已有的组优先；否则沿用发起方的组，或新建一组
                let key = inner.group.clone().or_else(|| (offered.len() == 32).then_some(offered)).unwrap_or_else(new_group_key);
                let response = inner.pair.as_ref().and_then(|link| link.authorization.as_ref()?.seal_group_key(key.clone()));
                let Some(response) = response else { return inner.close_pair(actions) };
                inner.disarm();
                let Some(link) = inner.pair.as_mut() else { return };
                link.succeeded = true;
                send(actions, link.id, LanMessage { device: Some(self.this_device(now)), data: Some(response), ..message(LanMessageKind::Done) });
                inner.pairing = PairingState::Paired { name: link.name.clone() };
                self.adopt(inner, key, actions);
            }
            LanMessageKind::Reject => inner.close_pair(actions),
            _ => {}
        }
    }

    fn sync_received(&self, inner: &mut Inner, link: u64, received: LanMessage, now: f64, actions: &mut Vec<LanAction>) {
        match received.kind {
            LanMessageKind::Hello => {
                let Some(device) = received.device.filter(|device| device.id != self.device.id) else {
                    inner.links.remove(&link);
                    actions.push(LanAction::Close { link });
                    return;
                };
                // 对方重连时旧连接可能还没断，以新的为准
                let stale: Vec<u64> = inner.links.iter().filter(|(id, other)| **id != link && other.peer.as_ref() == Some(&device.id)).map(|(id, _)| *id).collect();
                for id in stale {
                    inner.links.remove(&id);
                    actions.push(LanAction::Close { link: id });
                }
                if let Some(entry) = inner.links.get_mut(&link) {
                    entry.peer = Some(device.id.clone());
                    entry.device = Some(device);
                }
            }
            LanMessageKind::State => {
                if let Some(data) = received.data {
                    self.sync.apply_peer_payload(data, now);
                    inner.last_synced = Some(now);
                    actions.push(LanAction::Synced);
                }
            }
            LanMessageKind::Play => {
                let known = inner.links.get(&link).is_some_and(|entry| entry.device.is_some());
                if let Some(playback) = received.data.filter(|_| known).and_then(decode_lan_playback) {
                    actions.push(LanAction::Playback { playback });
                }
            }
            _ => {}
        }
    }
}

#[uniffi::export]
impl LanHub {
    /// `device` 是本机在别的设备上显示的样子，`seen` 不用填
    #[uniffi::constructor]
    pub fn new(prefs: Arc<dyn KeyValueStore>, secrets: Arc<dyn SecretStore>, sync: Arc<SyncEngine>, device: SyncDevice) -> Self {
        let inner = Inner {
            enabled: prefs.flag(ENABLED_KEY.to_string()).unwrap_or(true),
            group: secrets.data(GROUP_KEY.to_string(), false),
            next_link: 0,
            next_timer: 0,
            pair: None,
            request: None,
            pairing: PairingState::Idle,
            rejected_until: HashMap::new(),
            links: HashMap::new(),
            discovered: HashMap::new(),
            pairable: HashMap::new(),
            last_synced: None,
        };
        Self { prefs, secrets, sync, device, inner: Mutex::new(inner) }
    }

    pub fn snapshot(&self) -> LanSnapshot {
        let inner = self.inner.lock().unwrap();
        LanSnapshot {
            enabled: inner.enabled,
            is_paired: inner.group.is_some(),
            group: inner.fingerprint(),
            peers: inner.peers(),
            nearby: inner.nearby(),
            pairing: inner.pairing.clone(),
            request: inner.request.clone(),
            last_synced: inner.last_synced,
        }
    }

    /// 用户打开或关掉局域网同步。平台随后启动或停掉发现和连接
    pub fn set_enabled(&self, enabled: bool) {
        self.inner.lock().unwrap().enabled = enabled;
        self.prefs.set_flag(ENABLED_KEY.to_string(), Some(enabled));
    }

    /// 同组连接用的预共享密钥。还没配对时没有
    pub fn sync_secret(&self) -> Option<Vec<u8>> {
        self.inner.lock().unwrap().group.clone().map(|key| group_psk(key, SYNC_LABEL.to_string()))
    }

    /// 给平台自己接进来的连接取一个编号
    pub fn next_link(&self) -> u64 {
        let mut inner = self.inner.lock().unwrap();
        inner.next_link += 1;
        inner.next_link
    }

    /// 平台停掉了发现和同步连接（关掉开关，或准备重建）。正在进行的配对不受影响
    pub fn services_stopped(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.links.clear();
        inner.discovered.clear();
        inner.pairable.clear();
    }

    /// 平台发现的、可以配对的设备列表变了
    pub fn pairable_found(&self, devices: Vec<FoundDevice>) {
        self.inner.lock().unwrap().pairable = best(devices, &self.device.id);
    }

    /// 平台发现的、广播着同步服务的设备列表变了
    pub fn sync_found(&self, devices: Vec<FoundDevice>) -> Vec<LanAction> {
        let mut inner = self.inner.lock().unwrap();
        let mut actions = Vec::new();
        let Some(group) = inner.fingerprint() else { return actions };
        inner.discovered = best(devices.into_iter().filter(|device| device.group.as_ref() == Some(&group)).collect(), &self.device.id);
        inner.connect_discovered(&self.device.id, &mut actions);
        actions
    }

    pub fn connect_discovered(&self) -> Vec<LanAction> {
        let mut actions = Vec::new();
        self.inner.lock().unwrap().connect_discovered(&self.device.id, &mut actions);
        actions
    }

    // MARK: 配对

    /// 向附近的设备发起配对，对方确认后两边加入同一个同步组
    pub fn request_pairing(&self, peer_id: String) -> Vec<LanAction> {
        let mut inner = self.inner.lock().unwrap();
        let mut actions = Vec::new();
        if !inner.enabled {
            return actions;
        }
        // 上一次没做完的配对先放下
        inner.pairing = PairingState::Idle;
        inner.close_pair(&mut actions);
        let Some(target) = inner.pairable.get(&peer_id).cloned() else {
            inner.pairing = PairingState::Failed { name: peer_id, reason: PairingFailure::Gone };
            return actions;
        };
        inner.next_link += 1;
        let link = inner.next_link;
        inner.pair = Some(PairLink {
            id: link,
            outgoing: true,
            name: target.name.clone(),
            device: None,
            key: Some(PairingKey::new()),
            commitment: None,
            authorization: None,
            sent_offer: false,
            succeeded: false,
            timer: 0,
            deadline: Deadline::Response,
        });
        inner.pairing = PairingState::Waiting { name: target.name, code: None };
        actions.push(LanAction::Connect { link, handle: target.handle, secure: false });
        inner.arm(Deadline::Response, 90.0, &mut actions);
        actions
    }

    /// 别的设备连了进来要配对。同一时间只处理一个，忙的时候让平台直接断开
    pub fn accept_pairing(&self, link: u64) -> Vec<LanAction> {
        let mut inner = self.inner.lock().unwrap();
        let mut actions = Vec::new();
        if inner.pair.is_some() || inner.request.is_some() {
            actions.push(LanAction::Close { link });
            return actions;
        }
        inner.pair = Some(PairLink {
            id: link,
            outgoing: false,
            name: String::new(),
            device: None,
            key: None,
            commitment: None,
            authorization: None,
            sent_offer: false,
            succeeded: false,
            timer: 0,
            deadline: Deadline::Request,
        });
        inner.arm(Deadline::Request, 15.0, &mut actions);
        actions
    }

    /// 用户看过数字后允许或拒绝
    pub fn respond(&self, allow: bool, now: f64) -> Vec<LanAction> {
        let mut inner = self.inner.lock().unwrap();
        let mut actions = Vec::new();
        if inner.request.take().is_none() {
            return actions;
        }
        if !allow {
            inner.disarm();
            let Some(link) = &inner.pair else { return actions };
            let (id, peer) = (link.id, link.device.as_ref().map(|device| device.id.clone()));
            // 拒绝后短时间内不再接受同一台设备的请求，免得被反复弹窗
            if let Some(peer) = peer {
                inner.rejected_until.insert(peer, now + 60.0);
            }
            send(&mut actions, id, message(LanMessageKind::Reject));
            actions.push(LanAction::CloseLater { link: id, seconds: 2.0 });
            return actions;
        }
        let proof = inner.pair.as_ref().and_then(|link| Some((link.id, link.authorization.as_ref()?.confirm_locally()?)));
        let Some((link, proof)) = proof else {
            inner.close_pair(&mut actions);
            return actions;
        };
        send(&mut actions, link, LanMessage { data: Some(proof), ..message(LanMessageKind::Confirm) });
        inner.send_offer_if_confirmed(&mut actions);
        actions
    }

    pub fn cancel_pairing(&self) -> Vec<LanAction> {
        let mut inner = self.inner.lock().unwrap();
        let mut actions = Vec::new();
        if matches!(inner.pairing, PairingState::Waiting { .. }) {
            inner.pairing = PairingState::Idle;
        }
        inner.close_pair(&mut actions);
        actions
    }

    /// 用户看过配对成功或失败的提示
    pub fn dismiss_pairing_result(&self) {
        let mut inner = self.inner.lock().unwrap();
        if matches!(inner.pairing, PairingState::Paired { .. } | PairingState::Failed { .. }) {
            inner.pairing = PairingState::Idle;
        }
    }

    /// 退出同步组。其他设备之间照常同步，这台以后要重新配对
    pub fn leave_group(&self) -> Vec<LanAction> {
        let mut inner = self.inner.lock().unwrap();
        self.secrets.set_data(GROUP_KEY.to_string(), None, false);
        inner.group = None;
        inner.last_synced = None;
        vec![LanAction::Restart]
    }

    // MARK: 连接上的事件

    /// 对方连进了同步服务
    pub fn accept_sync(&self, link: u64) {
        self.inner.lock().unwrap().links.insert(link, SyncLink { outgoing: false, peer: None, device: None });
    }

    /// 连接建好了，可以发数据
    pub fn link_ready(&self, link: u64, now: f64) -> Vec<LanAction> {
        let inner = self.inner.lock().unwrap();
        let mut actions = Vec::new();
        if let Some(pair) = inner.pair.as_ref().filter(|pair| pair.id == link) {
            if let Some(key) = pair.key.as_ref().filter(|_| pair.outgoing) {
                let request = LanMessage { device: Some(self.this_device(now)), data: Some(key.commitment()), version: Some(2), ..message(LanMessageKind::Request) };
                send(&mut actions, link, request);
            }
        } else if inner.links.contains_key(&link) {
            send(&mut actions, link, LanMessage { device: Some(self.this_device(now)), ..message(LanMessageKind::Hello) });
            send(&mut actions, link, LanMessage { data: Some(self.sync.peer_payload(now)), ..message(LanMessageKind::State) });
        }
        actions
    }

    /// 收到一条完整的消息（不含前面 4 个字节的长度）
    pub fn received(&self, link: u64, body: Vec<u8>, now: f64) -> Vec<LanAction> {
        let mut inner = self.inner.lock().unwrap();
        let mut actions = Vec::new();
        let outgoing = inner.pair.as_ref().filter(|pair| pair.id == link).map(|pair| pair.outgoing);
        let Some(received) = decode_lan_message(body) else {
            // 读不懂的内容：这条连接不能再用
            if outgoing.is_some() {
                inner.close_pair(&mut actions);
            } else if inner.links.remove(&link).is_some() {
                actions.push(LanAction::Close { link });
            }
            return actions;
        };
        match outgoing {
            Some(true) => self.requester_received(&mut inner, received, &mut actions),
            Some(false) => self.target_received(&mut inner, received, now, &mut actions),
            None if inner.links.contains_key(&link) => self.sync_received(&mut inner, link, received, now, &mut actions),
            None => {}
        }
        actions
    }

    /// 连接断了。本机主动断开的连接再报一次也没关系
    pub fn link_closed(&self, link: u64) -> Vec<LanAction> {
        let mut inner = self.inner.lock().unwrap();
        let mut actions = Vec::new();
        if inner.pair.as_ref().is_some_and(|pair| pair.id == link) {
            inner.drop_pair();
        } else if inner.links.remove(&link).is_some_and(|entry| entry.outgoing) {
            actions.push(LanAction::RetryConnect { seconds: 3.0 });
        }
        actions
    }

    pub fn timer_fired(&self, link: u64, timer: u64) -> Vec<LanAction> {
        let mut inner = self.inner.lock().unwrap();
        let mut actions = Vec::new();
        let Some(pair) = inner.pair.as_ref().filter(|pair| pair.id == link && pair.timer == timer && !pair.succeeded) else { return actions };
        match pair.deadline {
            Deadline::Response => inner.pairing = PairingState::Failed { name: pair.name.clone(), reason: PairingFailure::NoResponse },
            Deadline::Request if inner.request.is_some() => return actions,
            Deadline::Request | Deadline::Confirmation => {}
        }
        inner.close_pair(&mut actions);
        actions
    }

    // MARK: 同步

    /// 本机的服务器、设置或顺序改动后调用，把最新状态推给已连上的设备。
    /// 平台可以稍等片刻（0.3 秒）再调，连续改动只发一次
    pub fn broadcast(&self, now: f64) -> Vec<LanAction> {
        let mut inner = self.inner.lock().unwrap();
        let mut actions = Vec::new();
        let targets: Vec<u64> = inner.links.iter().filter(|(_, link)| link.device.is_some()).map(|(id, _)| *id).collect();
        if !inner.enabled || targets.is_empty() {
            return actions;
        }
        let data = self.sync.peer_payload(now);
        for link in targets {
            send(&mut actions, link, LanMessage { data: Some(data.clone()), ..message(LanMessageKind::State) });
        }
        inner.last_synced = Some(now);
        actions
    }

    /// 让已连接的同组设备从这个位置接着播放。那台设备没连上时返回空
    pub fn hand_off(&self, peer_id: String, playback: LanPlayback) -> Vec<LanAction> {
        let inner = self.inner.lock().unwrap();
        let mut actions = Vec::new();
        let target = inner.links.iter().find(|(_, link)| link.peer.as_ref() == Some(&peer_id) && link.device.is_some()).map(|(id, _)| *id);
        if let Some(link) = target.filter(|_| inner.enabled) {
            send(&mut actions, link, LanMessage { data: Some(encode_lan_playback(playback)), ..message(LanMessageKind::Play) });
        }
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::tests::{account, id};
    use crate::cloud::tests::{device, Device};
    use crate::platform::testing::{MemoryCloud, MemorySecrets, MemoryStore};

    struct Node {
        device: Device,
        hub: LanHub,
        restarts: usize,
        synced: usize,
        playback: Option<LanPlayback>,
    }

    fn node(name: &str) -> Node {
        let device = device(name, &MemoryCloud::new(true), &Arc::default());
        let this = SyncDevice { id: name.to_string(), name: format!("{name} 的设备"), kind: "mac".to_string(), seen: 0.0 };
        let hub = LanHub::new(MemoryStore::new(), MemorySecrets::new(&Arc::default()), device.sync.clone(), this);
        Node { device, hub, restarts: 0, synced: 0, playback: None }
    }

    fn found(node: &Node, handle: u64) -> FoundDevice {
        let snapshot = node.hub.snapshot();
        FoundDevice { handle, id: node.hub.device.id.clone(), name: node.hub.device.name.clone(), kind: "mac".to_string(), group: snapshot.group, rank: 0 }
    }

    /// 在两台设备之间的一条连接上来回送消息，直到两边都没话说。返回被断开的那一端
    fn pump(nodes: &mut [Node; 2], links: [u64; 2], mut queue: Vec<(usize, Vec<LanAction>)>) -> Vec<usize> {
        let mut closed = Vec::new();
        while let Some((side, actions)) = queue.pop() {
            for action in actions {
                match action {
                    LanAction::Send { link, frame } if link == links[side] => {
                        let other = 1 - side;
                        let reply = nodes[other].hub.received(links[other], frame[4..].to_vec(), 500.0);
                        queue.insert(0, (other, reply));
                    }
                    LanAction::Close { link } | LanAction::CloseLater { link, .. } if link == links[side] => closed.push(side),
                    LanAction::Restart => nodes[side].restarts += 1,
                    LanAction::Synced => nodes[side].synced += 1,
                    LanAction::Playback { playback } => nodes[side].playback = Some(playback),
                    _ => {}
                }
            }
        }
        closed
    }

    /// 让两台设备走完配对，返回两端的连接编号
    fn pair(nodes: &mut [Node; 2], allow: bool) -> [u64; 2] {
        let target = found(&nodes[1], 7);
        nodes[0].hub.pairable_found(vec![target.clone()]);
        let start = nodes[0].hub.request_pairing(target.id);
        let Some(LanAction::Connect { link, handle: 7, secure: false }) = start.first().cloned() else { panic!("没有发起连接：{start:?}") };
        let incoming = nodes[1].hub.next_link();
        assert!(matches!(nodes[1].hub.accept_pairing(incoming)[..], [LanAction::Timer { seconds, .. }] if seconds == 15.0));
        let links = [link, incoming];
        let hello = nodes[0].hub.link_ready(link, 500.0);
        assert!(pump(nodes, links, vec![(0, hello)]).is_empty());

        // 两边显示同一组数字
        let shown = [nodes[0].hub.snapshot().request.unwrap(), nodes[1].hub.snapshot().request.unwrap()];
        assert_eq!(shown[0].code, shown[1].code);
        assert_eq!(shown[0].code.len(), 6);
        assert_eq!(shown[1].name, "a 的设备");
        let answer = nodes[1].hub.respond(allow, 500.0);
        pump(nodes, links, vec![(1, answer)]);
        links
    }

    #[test]
    fn both_sides_confirm_and_share_one_group() {
        let mut nodes = [node("a"), node("b")];
        let links = pair(&mut nodes, true);
        // 对方允许了，本机还没点，组密钥还不能给
        assert!(!nodes[0].hub.snapshot().is_paired && !nodes[1].hub.snapshot().is_paired);
        let confirm = nodes[0].hub.respond(true, 501.0);
        assert_eq!(pump(&mut nodes, links, vec![(0, confirm)]), vec![0]);

        let (first, second) = (nodes[0].hub.snapshot(), nodes[1].hub.snapshot());
        assert_eq!(first.pairing, PairingState::Paired { name: "b 的设备".into() });
        assert_eq!(second.pairing, PairingState::Paired { name: "a 的设备".into() });
        assert!(first.group.is_some() && first.group == second.group);
        assert_eq!(nodes[0].hub.sync_secret(), nodes[1].hub.sync_secret());
        assert_eq!((nodes[0].restarts, nodes[1].restarts), (1, 1));
        assert!(first.request.is_none() && second.request.is_none());
        // 同组之后不再出现在“附近的设备”里
        nodes[0].hub.pairable_found(vec![found(&nodes[1], 7)]);
        assert!(nodes[0].hub.snapshot().nearby.is_empty());
    }

    #[test]
    fn refusal_ends_the_pairing_and_mutes_the_requester() {
        let mut nodes = [node("a"), node("b")];
        let links = pair(&mut nodes, false);
        assert_eq!(nodes[0].hub.snapshot().pairing, PairingState::Failed { name: "b 的设备".into(), reason: PairingFailure::Rejected });
        assert!(!nodes[0].hub.snapshot().is_paired);
        nodes[1].hub.link_closed(links[1]);

        // 一分钟内同一台设备再来请求，直接拒绝，不再弹窗
        let again = nodes[0].hub.request_pairing("b".into());
        let Some(LanAction::Connect { link, .. }) = again.first().cloned() else { panic!() };
        let incoming = nodes[1].hub.next_link();
        nodes[1].hub.accept_pairing(incoming);
        let hello = nodes[0].hub.link_ready(link, 510.0);
        pump(&mut nodes, [link, incoming], vec![(0, hello)]);
        assert!(nodes[1].hub.snapshot().request.is_none());
        assert_eq!(nodes[0].hub.snapshot().pairing, PairingState::Failed { name: "b 的设备".into(), reason: PairingFailure::Rejected });
    }

    #[test]
    fn silence_and_disconnects_fail_the_pairing() {
        let nodes = [node("a"), node("b")];
        nodes[0].hub.pairable_found(vec![found(&nodes[1], 1)]);
        let start = nodes[0].hub.request_pairing("b".into());
        let [LanAction::Connect { link, .. }, LanAction::Timer { timer, seconds, .. }] = start[..] else { panic!("{start:?}") };
        assert_eq!(seconds, 90.0);
        // 过期的计时器不算数
        assert!(nodes[0].hub.timer_fired(link, timer + 1).is_empty());
        assert_eq!(nodes[0].hub.timer_fired(link, timer), vec![LanAction::Close { link }]);
        assert_eq!(nodes[0].hub.snapshot().pairing, PairingState::Failed { name: "b 的设备".into(), reason: PairingFailure::NoResponse });

        let start = nodes[0].hub.request_pairing("b".into());
        let Some(LanAction::Connect { link, .. }) = start.first().cloned() else { panic!() };
        nodes[0].hub.link_closed(link);
        assert_eq!(nodes[0].hub.snapshot().pairing, PairingState::Failed { name: "b 的设备".into(), reason: PairingFailure::Failed });

        assert_eq!(nodes[0].hub.request_pairing("nobody".into()), vec![]);
        assert!(matches!(nodes[0].hub.snapshot().pairing, PairingState::Failed { reason: PairingFailure::Gone, .. }));

        // 占着配对位置不说话的连接会被断开；已经有一个在配对时，新来的直接断开
        let idle = nodes[1].hub.next_link();
        let [LanAction::Timer { timer, .. }] = nodes[1].hub.accept_pairing(idle)[..] else { panic!() };
        assert_eq!(nodes[1].hub.accept_pairing(99), vec![LanAction::Close { link: 99 }]);
        assert_eq!(nodes[1].hub.timer_fired(idle, timer), vec![LanAction::Close { link: idle }]);
        assert_eq!(nodes[1].hub.received(idle, b"{}".to_vec(), 1.0), vec![]);
    }

    #[test]
    fn paired_devices_sync_and_hand_off_playback() {
        let mut nodes = [node("a"), node("b")];
        let links = pair(&mut nodes, true);
        let confirm = nodes[0].hub.respond(true, 501.0);
        pump(&mut nodes, links, vec![(0, confirm)]);
        nodes[0].device.accounts.add(account(1, "a"), "token-1".into(), 400.0);

        // 只有标识较小的一方发起连接
        let me = found(&nodes[0], 3);
        assert!(nodes[1].hub.sync_found(vec![me]).is_empty());
        let other = found(&nodes[1], 4);
        let connect = nodes[0].hub.sync_found(vec![other.clone()]);
        let [LanAction::Connect { link, handle: 4, secure: true }] = connect[..] else { panic!("{connect:?}") };
        assert!(nodes[0].hub.sync_found(vec![other]).is_empty());
        let incoming = nodes[1].hub.next_link();
        nodes[1].hub.accept_sync(incoming);
        let links = [link, incoming];
        let ready = vec![(0, nodes[0].hub.link_ready(link, 600.0)), (1, nodes[1].hub.link_ready(incoming, 600.0))];
        pump(&mut nodes, links, ready);

        assert_eq!(nodes[1].device.accounts.state().accounts, vec![account(1, "a")]);
        assert_eq!(nodes[1].device.accounts.token(id(1)).as_deref(), Some("token-1"));
        assert_eq!((nodes[0].synced, nodes[1].synced), (1, 1));
        assert!(nodes[0].hub.snapshot().peers.iter().all(|peer| peer.is_connected));
        assert_eq!(nodes[1].hub.snapshot().peers.len(), 1);

        // 之后的改动直接推过去
        nodes[1].device.accounts.rename(id(1), "客厅".into(), 700.0);
        let update = nodes[1].hub.broadcast(700.0);
        pump(&mut nodes, links, vec![(1, update)]);
        assert_eq!(nodes[0].device.accounts.state().accounts[0].name, "客厅");

        let playback = LanPlayback { server_id: id(1), item_id: "42".into(), source_id: None, position: 12.5 };
        let play = nodes[0].hub.hand_off("b".into(), playback.clone());
        pump(&mut nodes, links, vec![(0, play)]);
        assert_eq!(nodes[1].playback, Some(playback.clone()));
        assert!(nodes[0].hub.hand_off("nobody".into(), playback).is_empty());

        // 断开后由发起方过一会儿重连
        assert_eq!(nodes[0].hub.link_closed(link), vec![LanAction::RetryConnect { seconds: 3.0 }]);
        assert!(matches!(nodes[0].hub.connect_discovered()[..], [LanAction::Connect { secure: true, .. }]));
        assert!(nodes[1].hub.link_closed(incoming).is_empty());

        // 退出同步组后要重新配对
        assert_eq!(nodes[1].hub.leave_group(), vec![LanAction::Restart]);
        assert!(!nodes[1].hub.snapshot().is_paired && nodes[1].hub.sync_secret().is_none());
    }
}
