//! 核心向平台要的东西。
//!
//! 核心自己不碰磁盘、钥匙串和网络，只通过这里的接口去存取。换一个平台，实现这些接口再写界面就行。

use std::sync::Arc;

/// 本机的偏好存储。苹果平台是 UserDefaults，安卓是 SharedPreferences。
/// 值只有文本、数字、开关三种；成组的数据由核心写成 JSON 文本。
#[uniffi::export(with_foreign)]
pub trait KeyValueStore: Send + Sync {
    fn text(&self, key: String) -> Option<String>;
    fn number(&self, key: String) -> Option<f64>;
    fn flag(&self, key: String) -> Option<bool>;
    /// 传 None 表示删掉这一项
    fn set_text(&self, key: String, value: Option<String>);
    fn set_number(&self, key: String, value: Option<f64>);
    fn set_flag(&self, key: String, value: Option<bool>);
}

/// 存密钥和登录令牌的地方。苹果平台是钥匙串，安卓是 Keystore 加密的存储。
/// `shared` 为真时读写的是跟着用户账号在设备之间同步的那一份；平台没有这种存储就一律返回空、写入失败。
#[uniffi::export(with_foreign)]
pub trait SecretStore: Send + Sync {
    fn data(&self, key: String, shared: bool) -> Option<Vec<u8>>;
    /// 传 None 表示删掉。返回有没有写成功
    fn set_data(&self, key: String, value: Option<Vec<u8>>, shared: bool) -> bool;
}

/// 云端一项设置：值和最后改动的时间
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct CloudSetting {
    pub updated_at: f64,
    pub value: crate::settings::SettingValue,
}

/// 跟着用户账号在设备之间同步的键值存储。苹果平台是 iCloud 键值存储。
#[uniffi::export(with_foreign)]
pub trait CloudStore: Send + Sync {
    /// 这个安装包能不能用云端键值存储。不能时同步数据改放进 `SecretStore` 里同步的那一份
    fn is_available(&self) -> bool;
    /// 用户有没有登录云端账号
    fn has_account(&self) -> bool;
    fn data(&self, key: String) -> Option<Vec<u8>>;
    fn set_data(&self, key: String, value: Option<Vec<u8>>);
    /// 以 `prefix` 开头的所有键
    fn keys(&self, prefix: String) -> Vec<String>;
    fn setting(&self, key: String) -> Option<CloudSetting>;
    fn set_setting(&self, key: String, setting: CloudSetting);
    /// 请系统尽快把改动送出去、把别的设备的改动取回来
    fn flush(&self);
}

pub(crate) fn secret_text(secrets: &Arc<dyn SecretStore>, key: &str, shared: bool) -> Option<String> {
    secrets.data(key.to_string(), shared).and_then(|data| String::from_utf8(data).ok())
}

pub(crate) fn set_secret_text(secrets: &Arc<dyn SecretStore>, key: &str, value: Option<&str>, shared: bool) -> bool {
    secrets.set_data(key.to_string(), value.map(|text| text.as_bytes().to_vec()), shared)
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// 本机一份、几台设备共用一份的密钥存储
    #[derive(Default)]
    pub struct MemorySecrets {
        pub local: Mutex<HashMap<String, Vec<u8>>>,
        pub shared: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    }

    impl MemorySecrets {
        pub fn new(shared: &Arc<Mutex<HashMap<String, Vec<u8>>>>) -> Arc<Self> {
            Arc::new(Self { local: Mutex::default(), shared: shared.clone() })
        }
    }

    impl SecretStore for MemorySecrets {
        fn data(&self, key: String, shared: bool) -> Option<Vec<u8>> {
            let map = if shared { self.shared.lock().unwrap() } else { self.local.lock().unwrap() };
            map.get(&key).cloned()
        }

        fn set_data(&self, key: String, value: Option<Vec<u8>>, shared: bool) -> bool {
            let mut map = if shared { self.shared.lock().unwrap() } else { self.local.lock().unwrap() };
            match value {
                Some(value) => map.insert(key, value),
                None => map.remove(&key),
            };
            true
        }
    }

    /// 几台设备共用的云端键值存储
    #[derive(Default)]
    pub struct MemoryCloud {
        pub items: Mutex<HashMap<String, Vec<u8>>>,
        pub settings: Mutex<HashMap<String, CloudSetting>>,
        pub available: bool,
    }

    impl MemoryCloud {
        pub fn new(available: bool) -> Arc<Self> {
            Arc::new(Self { available, ..Self::default() })
        }
    }

    impl CloudStore for MemoryCloud {
        fn is_available(&self) -> bool {
            self.available
        }

        fn has_account(&self) -> bool {
            true
        }

        fn data(&self, key: String) -> Option<Vec<u8>> {
            self.items.lock().unwrap().get(&key).cloned()
        }

        fn set_data(&self, key: String, value: Option<Vec<u8>>) {
            let mut items = self.items.lock().unwrap();
            match value {
                Some(value) => items.insert(key, value),
                None => items.remove(&key),
            };
        }

        fn keys(&self, prefix: String) -> Vec<String> {
            self.items.lock().unwrap().keys().filter(|key| key.starts_with(&prefix)).cloned().collect()
        }

        fn setting(&self, key: String) -> Option<CloudSetting> {
            self.settings.lock().unwrap().get(&key).cloned()
        }

        fn set_setting(&self, key: String, setting: CloudSetting) {
            self.settings.lock().unwrap().insert(key, setting);
        }

        fn flush(&self) {}
    }

    #[derive(Clone, Debug, PartialEq)]
    pub enum Stored {
        Text(String),
        Number(f64),
        Flag(bool),
    }

    /// 放在内存里的偏好存储
    #[derive(Default)]
    pub struct MemoryStore {
        pub items: Mutex<HashMap<String, Stored>>,
    }

    impl MemoryStore {
        pub fn new() -> Arc<Self> {
            Arc::new(Self::default())
        }

        fn put(&self, key: String, value: Option<Stored>) {
            let mut items = self.items.lock().unwrap();
            match value {
                Some(value) => items.insert(key, value),
                None => items.remove(&key),
            };
        }
    }

    impl KeyValueStore for MemoryStore {
        fn text(&self, key: String) -> Option<String> {
            match self.items.lock().unwrap().get(&key) {
                Some(Stored::Text(value)) => Some(value.clone()),
                _ => None,
            }
        }

        fn number(&self, key: String) -> Option<f64> {
            match self.items.lock().unwrap().get(&key) {
                Some(Stored::Number(value)) => Some(*value),
                _ => None,
            }
        }

        fn flag(&self, key: String) -> Option<bool> {
            match self.items.lock().unwrap().get(&key) {
                Some(Stored::Flag(value)) => Some(*value),
                _ => None,
            }
        }

        fn set_text(&self, key: String, value: Option<String>) {
            self.put(key, value.map(Stored::Text));
        }

        fn set_number(&self, key: String, value: Option<f64>) {
            self.put(key, value.map(Stored::Number));
        }

        fn set_flag(&self, key: String, value: Option<bool>) {
            self.put(key, value.map(Stored::Flag));
        }
    }
}
