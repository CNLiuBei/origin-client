//! 局域网配对和同步用到的密码学，以及设备之间传的消息格式。
//!
//! 配对用临时密钥交换：发起方先提交公钥的哈希再公开公钥，中间人没法凑出两边相同的数字。
//! 密钥交换只建立临时加密通道；两边确认核对数字后，通道才允许携带同步组密钥。
//! 发现设备、建立连接由各平台自己做。

use std::sync::Mutex;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, Nonce};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};

use crate::account::uuid;
use crate::sync::SyncDevice;

const KEY_LENGTH: usize = 32;
const NONCE_LENGTH: usize = 12;

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    OsRng.fill_bytes(&mut bytes);
    bytes
}

fn cipher(key: &[u8]) -> Option<ChaCha20Poly1305> {
    ChaCha20Poly1305::new_from_slice(key).ok()
}

/// ChaCha20-Poly1305，输出是随机数、密文、校验码依次拼起来
fn seal(key: &[u8], data: &[u8], context: &[u8]) -> Option<Vec<u8>> {
    let nonce = random_bytes::<NONCE_LENGTH>();
    let sealed = cipher(key)?.encrypt(Nonce::from_slice(&nonce), Payload { msg: data, aad: context }).ok()?;
    Some([nonce.as_slice(), &sealed].concat())
}

fn open(key: &[u8], sealed: &[u8], context: &[u8]) -> Option<Vec<u8>> {
    if sealed.len() < NONCE_LENGTH {
        return None;
    }
    let (nonce, body) = sealed.split_at(NONCE_LENGTH);
    cipher(key)?.decrypt(Nonce::from_slice(nonce), Payload { msg: body, aad: context }).ok()
}

/// 用会话密钥加密，不绑定用途。配对时发起方公开公钥的那条消息用它证明自己算出了同一把密钥
#[uniffi::export]
pub fn pairing_seal(session: Vec<u8>, data: Vec<u8>) -> Option<Vec<u8>> {
    seal(&session, &data, &[])
}

#[uniffi::export]
pub fn pairing_open(session: Vec<u8>, sealed: Vec<u8>) -> Option<Vec<u8>> {
    open(&session, &sealed, &[])
}

/// 配对用的会话密钥和两边显示的 6 位数字
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct PairingSecrets {
    pub session: Vec<u8>,
    pub code: String,
}

/// 一次配对用的临时密钥，用完就丢
#[derive(uniffi::Object)]
pub struct PairingKey {
    secret: StaticSecret,
}

#[uniffi::export]
impl PairingKey {
    #[uniffi::constructor]
    pub fn new() -> Self {
        Self { secret: StaticSecret::from(random_bytes::<KEY_LENGTH>()) }
    }

    pub fn public_key(&self) -> Vec<u8> {
        PublicKey::from(&self.secret).as_bytes().to_vec()
    }

    /// 公钥的哈希。发起方先发它，对方亮出公钥之后才公开自己的公钥
    pub fn commitment(&self) -> Vec<u8> {
        pairing_commitment(self.public_key())
    }

    /// 和对方的公钥算出会话密钥与核对数字。`requester`、`target` 是两边的公钥，两台设备传入的顺序相同
    pub fn secrets(&self, peer: Vec<u8>, requester: Vec<u8>, target: Vec<u8>) -> Option<PairingSecrets> {
        let peer: [u8; KEY_LENGTH] = peer.try_into().ok()?;
        let shared = self.secret.diffie_hellman(&PublicKey::from(peer));
        if !shared.was_contributory() {
            return None;
        }
        let salt = [requester, target].concat();
        let derive = Hkdf::<Sha256>::new(Some(&salt), shared.as_bytes());
        let mut session = [0u8; KEY_LENGTH];
        let mut check = [0u8; 4];
        derive.expand(b"origin-pair", &mut session).ok()?;
        derive.expand(b"origin-pair-code", &mut check).ok()?;
        let code = format!("{:06}", u32::from_be_bytes(check) % 1_000_000);
        Some(PairingSecrets { session: session.to_vec(), code })
    }
}

impl Default for PairingKey {
    fn default() -> Self {
        Self::new()
    }
}

pub fn pairing_commitment(public_key: Vec<u8>) -> Vec<u8> {
    Sha256::digest(public_key).to_vec()
}

#[derive(Default)]
struct Confirmations {
    local: bool,
    remote: bool,
}

/// 配对双方各自确认数字之后，才能收发同步组密钥
#[derive(uniffi::Object)]
pub struct PairingAuthorization {
    session: Vec<u8>,
    is_requester: bool,
    confirmed: Mutex<Confirmations>,
}

const CONFIRMATION: &[u8] = b"origin-pair-confirm-v2";

#[uniffi::export]
impl PairingAuthorization {
    #[uniffi::constructor]
    pub fn new(session: Vec<u8>, is_requester: bool) -> Self {
        Self { session, is_requester, confirmed: Mutex::default() }
    }

    pub fn is_locally_confirmed(&self) -> bool {
        self.state().local
    }

    pub fn is_remotely_confirmed(&self) -> bool {
        self.state().remote
    }

    pub fn is_confirmed(&self) -> bool {
        let state = self.state();
        state.local && state.remote
    }

    /// 本机用户点了允许。返回发给对方的确认
    pub fn confirm_locally(&self) -> Option<Vec<u8>> {
        let proof = seal(&self.session, CONFIRMATION, &self.context("confirm", true))?;
        self.state().local = true;
        Some(proof)
    }

    /// 收到对方的确认。不是对方用同一把会话密钥发出的就不算
    pub fn confirm_remotely(&self, proof: Vec<u8>) -> bool {
        if open(&self.session, &proof, &self.context("confirm", false)).as_deref() != Some(CONFIRMATION) {
            return false;
        }
        self.state().remote = true;
        true
    }

    /// 组密钥是 32 字节；还没有组时传空数据
    pub fn seal_group_key(&self, key: Vec<u8>) -> Option<Vec<u8>> {
        if !self.is_confirmed() || !(key.is_empty() || key.len() == KEY_LENGTH) {
            return None;
        }
        seal(&self.session, &key, &self.context("group", true))
    }

    pub fn open_group_key(&self, sealed: Vec<u8>) -> Option<Vec<u8>> {
        if !self.is_confirmed() {
            return None;
        }
        open(&self.session, &sealed, &self.context("group", false)).filter(|key| key.is_empty() || key.len() == KEY_LENGTH)
    }
}

impl PairingAuthorization {
    fn state(&self) -> std::sync::MutexGuard<'_, Confirmations> {
        self.confirmed.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 每条消息绑定用途和发送方，发给对方的消息不能被原样弹回来冒充对方
    fn context(&self, purpose: &str, is_local: bool) -> Vec<u8> {
        let sender_is_requester = if is_local { self.is_requester } else { !self.is_requester };
        format!("origin-pair-v2/{purpose}/{}", if sender_is_requester { "requester" } else { "target" }).into_bytes()
    }
}

pub fn new_group_key() -> Vec<u8> {
    random_bytes::<KEY_LENGTH>().to_vec()
}

/// 组密钥的指纹，放在广播里用来认出同组设备。只取哈希的一部分，看不出密钥本身。
#[uniffi::export]
pub fn group_fingerprint(key: Vec<u8>) -> String {
    let digest = Sha256::new().chain_update(&key).chain_update(b"origin-group").finalize();
    digest[..8].iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 同组设备之间 TLS 连接的预共享密钥
#[uniffi::export]
pub fn group_psk(key: Vec<u8>, label: String) -> Vec<u8> {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&key).expect("HMAC 接受任意长度的密钥");
    mac.update(label.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, uniffi::Enum)]
#[serde(rename_all = "lowercase")]
pub enum LanMessageKind {
    /// 同步连接建立后报上自己是谁
    Hello,
    /// 整包同步数据
    State,
    /// 配对：发起方报上自己，附带临时公钥的哈希
    Request,
    /// 配对：被请求方的临时公钥
    Pair,
    /// 配对：发起方公开临时公钥
    Reveal,
    /// 双方核对数字后分别发送确认，此前不得发送组密钥
    Confirm,
    /// 配对：发起方已有的组密钥（没有时为空）
    Offer,
    /// 配对：被请求方回复最终使用的组密钥
    Done,
    /// 配对：被请求方拒绝
    Reject,
    /// 同组设备让对方接着播放
    Play,
}

/// 设备之间传的一条消息
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, uniffi::Record)]
pub struct LanMessage {
    pub kind: LanMessageKind,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "wire_device")]
    pub device: Option<SyncDevice>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "wire_bytes")]
    pub data: Option<Vec<u8>>,
    #[serde(rename = "publicKey", default, skip_serializing_if = "Option::is_none", with = "wire_bytes")]
    pub public_key: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<i64>,
}

mod wire_bytes {
    use super::*;

    pub fn serialize<S: Serializer>(bytes: &Option<Vec<u8>>, serializer: S) -> Result<S::Ok, S::Error> {
        match bytes {
            Some(bytes) => serializer.serialize_str(&STANDARD.encode(bytes)),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Vec<u8>>, D::Error> {
        match Option::<String>::deserialize(deserializer)? {
            Some(text) => STANDARD.decode(text).map(Some).map_err(serde::de::Error::custom),
            None => Ok(None),
        }
    }
}

/// 消息里的设备时间从 2001 年算起，这是最早的苹果版本定下的写法
mod wire_device {
    use super::*;

    const REFERENCE: f64 = 978_307_200.0;

    #[derive(Serialize, Deserialize)]
    struct Wire {
        id: String,
        name: String,
        kind: String,
        seen: f64,
    }

    pub fn serialize<S: Serializer>(device: &Option<SyncDevice>, serializer: S) -> Result<S::Ok, S::Error> {
        device
            .as_ref()
            .map(|device| Wire { id: device.id.clone(), name: device.name.clone(), kind: device.kind.clone(), seen: device.seen - REFERENCE })
            .serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<SyncDevice>, D::Error> {
        Ok(Option::<Wire>::deserialize(deserializer)?.map(|wire| SyncDevice { id: wire.id, name: wire.name, kind: wire.kind, seen: wire.seen + REFERENCE }))
    }
}

/// 一条消息最长这么多字节
const MAX_FRAME: usize = 8 << 20;

/// 连接上实际发送的字节：4 字节长度加 JSON。太长时返回 None
#[uniffi::export]
pub fn encode_lan_frame(message: LanMessage) -> Option<Vec<u8>> {
    let body = serde_json::to_vec(&message).ok()?;
    if body.len() > MAX_FRAME {
        return None;
    }
    let mut frame = (body.len() as u32).to_be_bytes().to_vec();
    frame.extend(body);
    Some(frame)
}

/// 从开头的 4 字节读出后面消息的长度。长度不合理时返回 None，应当断开连接
#[uniffi::export]
pub fn lan_frame_length(header: Vec<u8>) -> Option<u32> {
    let header: [u8; 4] = header.try_into().ok()?;
    let length = u32::from_be_bytes(header);
    (length > 0 && length as usize <= MAX_FRAME).then_some(length)
}

#[uniffi::export]
pub fn decode_lan_message(body: Vec<u8>) -> Option<LanMessage> {
    serde_json::from_slice(&body).ok()
}

/// 交给另一台设备接着播放的内容。服务器在各设备上标识相同，对方直接向同一台服务器请求。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, uniffi::Record)]
pub struct LanPlayback {
    #[serde(rename = "serverID", deserialize_with = "uuid")]
    pub server_id: String,
    #[serde(rename = "itemID")]
    pub item_id: String,
    #[serde(rename = "sourceID", default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    /// 秒
    pub position: f64,
}

pub fn encode_lan_playback(playback: LanPlayback) -> Vec<u8> {
    serde_json::to_vec(&playback).unwrap_or_default()
}

pub fn decode_lan_playback(data: Vec<u8>) -> Option<LanPlayback> {
    serde_json::from_slice(&data).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len()).step_by(2).map(|index| u8::from_str_radix(&text[index..index + 2], 16).unwrap()).collect()
    }

    fn pair() -> (PairingAuthorization, PairingAuthorization) {
        let session = random_bytes::<KEY_LENGTH>().to_vec();
        (PairingAuthorization::new(session.clone(), true), PairingAuthorization::new(session, false))
    }

    fn confirmed() -> (PairingAuthorization, PairingAuthorization) {
        let (requester, target) = pair();
        assert!(target.confirm_remotely(requester.confirm_locally().unwrap()));
        assert!(requester.confirm_remotely(target.confirm_locally().unwrap()));
        (requester, target)
    }

    #[test]
    fn both_sides_derive_the_same_secrets() {
        let requester = PairingKey::new();
        let target = PairingKey::new();
        assert_eq!(pairing_commitment(requester.public_key()), requester.commitment());
        let mine = requester.secrets(target.public_key(), requester.public_key(), target.public_key()).unwrap();
        let theirs = target.secrets(requester.public_key(), requester.public_key(), target.public_key()).unwrap();
        assert_eq!(mine, theirs);
        assert_eq!(mine.session.len(), 32);
        assert!(mine.code.len() == 6 && mine.code.bytes().all(|byte| byte.is_ascii_digit()));

        // 中间人换掉任何一把公钥，两边的数字就对不上
        let intruder = PairingKey::new();
        let hijacked = target.secrets(intruder.public_key(), intruder.public_key(), target.public_key()).unwrap();
        assert_ne!(hijacked.session, mine.session);
    }

    #[test]
    fn rejects_keys_that_contribute_nothing() {
        let key = PairingKey::new();
        assert_eq!(key.secrets(vec![0; 32], key.public_key(), vec![0; 32]), None);
        assert_eq!(key.secrets(vec![1, 2, 3], key.public_key(), vec![1, 2, 3]), None);
    }

    /// RFC 7748 6.1 的密钥交换，再按 RFC 5869 手算出来的会话密钥
    #[test]
    fn matches_the_published_key_exchange() {
        let alice = PairingKey { secret: StaticSecret::from(<[u8; 32]>::try_from(hex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a")).unwrap()) };
        let bob_public = hex("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f");
        assert_eq!(alice.public_key(), hex("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a"));
        let secrets = alice.secrets(bob_public.clone(), alice.public_key(), bob_public.clone()).unwrap();

        let shared = hex("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742");
        let salt = [alice.public_key(), bob_public].concat();
        let mut extract = <Hmac<Sha256> as Mac>::new_from_slice(&salt).unwrap();
        extract.update(&shared);
        let key = extract.finalize().into_bytes();
        let mut expand = <Hmac<Sha256> as Mac>::new_from_slice(&key).unwrap();
        expand.update(b"origin-pair\x01");
        assert_eq!(secrets.session, expand.finalize().into_bytes().to_vec());
    }

    #[test]
    fn group_key_needs_both_confirmations() {
        let (requester, target) = pair();
        let key = new_group_key();
        assert_eq!(requester.seal_group_key(key.clone()), None);
        let proof = requester.confirm_locally().unwrap();
        assert!(requester.is_locally_confirmed() && !requester.is_confirmed());
        assert_eq!(requester.seal_group_key(key.clone()), None);
        assert!(target.confirm_remotely(proof));
        assert!(requester.confirm_remotely(target.confirm_locally().unwrap()));
        assert!(requester.is_confirmed() && target.is_confirmed());

        let sealed = requester.seal_group_key(key.clone()).unwrap();
        assert_eq!(target.open_group_key(sealed), Some(key));
        assert_eq!(target.open_group_key(requester.seal_group_key(vec![]).unwrap()), Some(vec![]));
        assert_eq!(requester.seal_group_key(vec![1; 16]), None);
    }

    #[test]
    fn messages_cannot_be_replayed_or_repurposed() {
        let (requester, target) = pair();
        let proof = requester.confirm_locally().unwrap();
        // 自己发出的确认弹回来不算对方的确认
        assert!(!requester.confirm_remotely(proof.clone()));
        assert!(!requester.is_remotely_confirmed());
        assert!(!target.confirm_remotely(vec![0; 40]));
        assert!(!target.confirm_remotely(vec![]));

        let (requester, target) = confirmed();
        let sealed = requester.seal_group_key(new_group_key()).unwrap();
        assert_eq!(requester.open_group_key(sealed), None);
        // 确认消息不能当成组密钥，没绑定用途的密文也不行
        assert_eq!(target.open_group_key(requester.confirm_locally().unwrap()), None);
        assert_eq!(target.open_group_key(pairing_seal(target.session.clone(), vec![]).unwrap()), None);

        let (stranger, _) = confirmed();
        assert_eq!(target.open_group_key(stranger.seal_group_key(new_group_key()).unwrap()), None);
    }

    #[test]
    fn plain_sealing_round_trips() {
        let session = new_group_key();
        let sealed = pairing_seal(session.clone(), vec![]).unwrap();
        assert_eq!(sealed.len(), 12 + 16);
        assert_eq!(pairing_open(session.clone(), sealed.clone()), Some(vec![]));
        assert_eq!(pairing_open(new_group_key(), sealed), None);
        assert_eq!(pairing_seal(vec![1, 2], vec![]), None);
    }

    /// RFC 4231 第 2 个用例；指纹对照 `printf 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaorigin-group' | shasum -a 256`
    #[test]
    fn group_identifiers_are_stable() {
        assert_eq!(group_psk(b"Jefe".to_vec(), "what do ya want for nothing?".into()), hex("5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"));
        assert_eq!(group_fingerprint(vec![b'a'; 32]), "b7565e0fa8b4526c");
    }

    #[test]
    fn frames_what_apple_devices_send() {
        let json = r#"{"kind":"request","device":{"id":"D1","name":"我的 iPhone","kind":"iphone","seen":700000000.5},"data":"AAEC\/w==","version":2}"#;
        let message = decode_lan_message(json.as_bytes().to_vec()).unwrap();
        assert_eq!(message.kind, LanMessageKind::Request);
        assert_eq!(message.data, Some(vec![0, 1, 2, 255]));
        assert_eq!(message.public_key, None);
        assert_eq!(message.version, Some(2));
        let device = message.device.clone().unwrap();
        assert_eq!((device.id.as_str(), device.seen), ("D1", 1_678_307_200.5));

        let frame = encode_lan_frame(message.clone()).unwrap();
        let length = lan_frame_length(frame[..4].to_vec()).unwrap() as usize;
        assert_eq!(length, frame.len() - 4);
        assert_eq!(decode_lan_message(frame[4..].to_vec()), Some(message));
        let text = String::from_utf8(frame[4..].to_vec()).unwrap();
        assert!(text.contains(r#""seen":700000000.5"#) && text.contains(r#""data":"AAEC/w==""#), "{text}");

        let bare = encode_lan_frame(LanMessage { kind: LanMessageKind::Reject, device: None, data: None, public_key: None, version: None }).unwrap();
        assert_eq!(&bare[4..], br#"{"kind":"reject"}"#);
    }

    #[test]
    fn refuses_frames_it_cannot_trust() {
        assert_eq!(lan_frame_length(vec![0, 0, 0, 0]), None);
        assert_eq!(lan_frame_length(vec![0, 0x80, 0, 1]), None);
        assert_eq!(lan_frame_length(vec![0, 0x80, 0, 0]), Some(8 << 20));
        assert_eq!(lan_frame_length(vec![0, 0, 1]), None);
        assert_eq!(decode_lan_message(br#"{"kind":"shutdown"}"#.to_vec()), None);
        assert_eq!(decode_lan_message(br#"{"kind":"state","data":"***"}"#.to_vec()), None);
        let big = LanMessage { kind: LanMessageKind::State, device: None, data: Some(vec![0; 7 << 20]), public_key: None, version: None };
        assert_eq!(encode_lan_frame(big), None);
    }

    #[test]
    fn playback_handoff_round_trips() {
        let json = r#"{"serverID":"a1b2c3d4-0000-0000-0000-000000000001","itemID":"42","position":93.5}"#;
        let playback = decode_lan_playback(json.as_bytes().to_vec()).unwrap();
        assert_eq!(playback, LanPlayback { server_id: "A1B2C3D4-0000-0000-0000-000000000001".into(), item_id: "42".into(), source_id: None, position: 93.5 });
        assert_eq!(decode_lan_playback(encode_lan_playback(playback.clone())), Some(playback));
        assert_eq!(decode_lan_playback(br#"{"serverID":"x","itemID":"42","position":1}"#.to_vec()), None);
    }
}
