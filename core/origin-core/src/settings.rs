//! 用户偏好：有哪些项、默认值、哪些值合法、哪些参与同步。
//!
//! 值存在平台的偏好存储里，键名和同步时用的键名是同一套。每项设置另存一个改动时间，
//! 同步时两台设备按时间取新。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use crate::language::Language;
use crate::platform::KeyValueStore;

/// 遇到服务器标记的片头或片尾时怎么处理
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum SegmentSkip {
    Ask,
    Automatic,
    Off,
}

impl SegmentSkip {
    fn raw(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Automatic => "automatic",
            Self::Off => "off",
        }
    }

    fn from_raw(raw: &str) -> Option<Self> {
        [Self::Ask, Self::Automatic, Self::Off].into_iter().find(|value| value.raw() == raw)
    }
}

const LANGUAGES: [(Language, &str); 13] = [
    (Language::Auto, "auto"),
    (Language::Chinese, "chinese"),
    (Language::English, "english"),
    (Language::Japanese, "japanese"),
    (Language::Korean, "korean"),
    (Language::French, "french"),
    (Language::German, "german"),
    (Language::Spanish, "spanish"),
    (Language::Portuguese, "portuguese"),
    (Language::Italian, "italian"),
    (Language::Russian, "russian"),
    (Language::Thai, "thai"),
    (Language::Off, "none"),
];

fn language_raw(language: Language) -> &'static str {
    LANGUAGES.iter().find(|(value, _)| *value == language).map_or("auto", |(_, raw)| raw)
}

fn language_from_raw(raw: &str) -> Option<Language> {
    LANGUAGES.iter().find(|(_, name)| *name == raw).map(|(value, _)| *value)
}

/// 全部偏好的当前值
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct SettingsValues {
    pub hardware_decode: bool,
    pub default_rate: f64,
    pub skip_forward: i64,
    pub skip_backward: i64,
    pub auto_play_next: bool,
    pub auto_resume: bool,
    pub skip_intro: SegmentSkip,
    pub skip_credits: SegmentSkip,
    pub audio_language: Language,
    pub subtitle_language: Language,
    pub subtitle_size: f64,
    pub subtitle_bottom_padding: f64,
    pub subtitle_background: bool,
    pub subtitle_color_hex: String,
    pub tmdb_enabled: bool,
    pub long_press_rate: f64,
    /// 只管这台设备，不同步：手机想省流量，不该连带改掉别的设备
    pub cellular_downloads: bool,
}

/// 一项设置的值，同步时原样送给别的设备
#[derive(Clone, Debug, PartialEq, uniffi::Enum)]
pub enum SettingValue {
    Text { value: String },
    Integer { value: i64 },
    Number { value: f64 },
    Flag { value: bool },
}

/// 参与同步的一项设置
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct SyncedSetting {
    pub key: String,
    pub value: SettingValue,
    /// 最后一次改动的时间。从没改过的没有
    pub stamp: Option<f64>,
    /// 还是出厂时的值
    pub is_factory: bool,
}

/// 一次改动的结果
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct SettingsChange {
    /// 改完之后的全部值。不合法的改动不生效，连带调整的项也在里面
    pub values: SettingsValues,
    /// 这次改了、需要送给别的设备的项
    pub changed: Vec<SyncedSetting>,
}

const DEFAULT_RATES: [f64; 5] = [0.75, 1.0, 1.25, 1.5, 2.0];
const LONG_PRESS_RATES: [f64; 3] = [1.5, 2.0, 3.0];
const UNSYNCED: [&str; 1] = ["cellularDownloads"];

/// 可选的默认倍速
#[uniffi::export]
pub fn default_rates() -> Vec<f64> {
    DEFAULT_RATES.to_vec()
}

/// 可选的长按倍速
#[uniffi::export]
pub fn long_press_rates() -> Vec<f64> {
    LONG_PRESS_RATES.to_vec()
}

/// 长按时实际用的倍速。播放中把倍速调到不低于长按倍速时，改用更快的一档
#[uniffi::export]
pub fn effective_long_press_rate(setting: f64, current: f64) -> f64 {
    if setting > current + 0.01 {
        return setting;
    }
    [2.0, 3.0, 4.0].into_iter().find(|rate| *rate > current + 0.01).unwrap_or(current)
}

pub fn factory_settings() -> SettingsValues {
    SettingsValues {
        hardware_decode: true,
        default_rate: 1.0,
        skip_forward: 15,
        skip_backward: 10,
        auto_play_next: true,
        auto_resume: true,
        skip_intro: SegmentSkip::Ask,
        skip_credits: SegmentSkip::Ask,
        audio_language: Language::Auto,
        subtitle_language: Language::Chinese,
        subtitle_size: 22.0,
        subtitle_bottom_padding: 24.0,
        subtitle_background: false,
        subtitle_color_hex: "#FFFFFF".to_string(),
        tmdb_enabled: true,
        long_press_rate: 2.0,
        cellular_downloads: true,
    }
}

type Map = BTreeMap<&'static str, SettingValue>;

fn text(value: &str) -> SettingValue {
    SettingValue::Text { value: value.to_string() }
}

fn to_map(values: &SettingsValues) -> Map {
    use SettingValue::{Flag, Integer, Number};
    Map::from([
        ("hardwareDecode", Flag { value: values.hardware_decode }),
        ("defaultRate", Number { value: values.default_rate }),
        ("skipForward", Integer { value: values.skip_forward }),
        ("skipBackward", Integer { value: values.skip_backward }),
        ("autoPlayNext", Flag { value: values.auto_play_next }),
        ("autoResume", Flag { value: values.auto_resume }),
        ("skipIntro", text(values.skip_intro.raw())),
        ("skipCredits", text(values.skip_credits.raw())),
        ("audioLanguage", text(language_raw(values.audio_language))),
        ("subtitleLanguage", text(language_raw(values.subtitle_language))),
        ("subtitleSize", Number { value: values.subtitle_size }),
        ("subtitleBottomPadding", Number { value: values.subtitle_bottom_padding }),
        ("subtitleBackground", Flag { value: values.subtitle_background }),
        ("subtitleColorHex", text(&values.subtitle_color_hex)),
        ("tmdbEnabled", Flag { value: values.tmdb_enabled }),
        ("longPressRate", Number { value: values.long_press_rate }),
        ("cellularDownloads", Flag { value: values.cellular_downloads }),
    ])
}

fn from_map(map: &Map) -> SettingsValues {
    let factory = factory_settings();
    let string = |key: &str| match map.get(key) {
        Some(SettingValue::Text { value }) => value.clone(),
        _ => String::new(),
    };
    let flag = |key: &str, fallback: bool| match map.get(key) {
        Some(SettingValue::Flag { value }) => *value,
        _ => fallback,
    };
    let number = |key: &str, fallback: f64| match map.get(key) {
        Some(SettingValue::Number { value }) => *value,
        _ => fallback,
    };
    let integer = |key: &str, fallback: i64| match map.get(key) {
        Some(SettingValue::Integer { value }) => *value,
        _ => fallback,
    };
    SettingsValues {
        hardware_decode: flag("hardwareDecode", factory.hardware_decode),
        default_rate: number("defaultRate", factory.default_rate),
        skip_forward: integer("skipForward", factory.skip_forward),
        skip_backward: integer("skipBackward", factory.skip_backward),
        auto_play_next: flag("autoPlayNext", factory.auto_play_next),
        auto_resume: flag("autoResume", factory.auto_resume),
        skip_intro: SegmentSkip::from_raw(&string("skipIntro")).unwrap_or(factory.skip_intro),
        skip_credits: SegmentSkip::from_raw(&string("skipCredits")).unwrap_or(factory.skip_credits),
        audio_language: language_from_raw(&string("audioLanguage")).unwrap_or(factory.audio_language),
        subtitle_language: language_from_raw(&string("subtitleLanguage")).unwrap_or(factory.subtitle_language),
        subtitle_size: number("subtitleSize", factory.subtitle_size),
        subtitle_bottom_padding: number("subtitleBottomPadding", factory.subtitle_bottom_padding),
        subtitle_background: flag("subtitleBackground", factory.subtitle_background),
        subtitle_color_hex: string("subtitleColorHex"),
        tmdb_enabled: flag("tmdbEnabled", factory.tmdb_enabled),
        long_press_rate: number("longPressRate", factory.long_press_rate),
        cellular_downloads: flag("cellularDownloads", factory.cellular_downloads),
    }
}

/// 把送来的值换成这一项该有的类型。类型对不上，或不在可选范围内时返回 None。
/// 别的平台送来的数字可能整数、小数不分，这里都认。
fn accept(key: &str, value: &SettingValue, factory: &Map) -> Option<SettingValue> {
    use SettingValue::{Flag, Integer, Number, Text};
    let expected = factory.get(key)?;
    let converted = match (expected, value) {
        (Text { .. }, Text { value }) => Text { value: value.clone() },
        (Flag { .. }, Flag { value }) => Flag { value: *value },
        (Flag { .. }, Integer { value }) => Flag { value: *value != 0 },
        (Flag { .. }, Number { value }) => Flag { value: *value != 0.0 },
        (Number { .. }, Number { value }) if value.is_finite() => Number { value: *value },
        (Number { .. }, Integer { value }) => Number { value: *value as f64 },
        (Integer { .. }, Integer { value }) => Integer { value: *value },
        (Integer { .. }, Number { value }) if value.is_finite() => Integer { value: *value as i64 },
        _ => return None,
    };
    let valid = match (key, &converted) {
        ("skipIntro" | "skipCredits", Text { value }) => SegmentSkip::from_raw(value).is_some(),
        // 音轨不能选“关闭”
        ("audioLanguage", Text { value }) => language_from_raw(value).is_some_and(|language| language != Language::Off),
        ("subtitleLanguage", Text { value }) => language_from_raw(value).is_some(),
        _ => true,
    };
    valid.then_some(converted)
}

fn stamp_key(key: &str) -> String {
    format!("sync.stamp.{key}")
}

fn is_synced(key: &str) -> bool {
    !UNSYNCED.contains(&key)
}

/// 用户偏好。改动先落在本机，要同步的项连同改动时间一起交回给调用方
#[derive(uniffi::Object)]
pub struct SettingsStore {
    store: Arc<dyn KeyValueStore>,
    factory: Map,
    current: Mutex<Map>,
}

impl SettingsStore {
    fn read(&self, key: &'static str) -> Option<SettingValue> {
        let stored = match self.factory.get(key)? {
            SettingValue::Text { .. } => SettingValue::Text { value: self.store.text(key.to_string())? },
            SettingValue::Flag { .. } => SettingValue::Flag { value: self.store.flag(key.to_string())? },
            SettingValue::Number { .. } => SettingValue::Number { value: self.store.number(key.to_string())? },
            SettingValue::Integer { .. } => SettingValue::Number { value: self.store.number(key.to_string())? },
        };
        accept(key, &stored, &self.factory)
    }

    fn write(&self, key: &str, value: &SettingValue) {
        let key = key.to_string();
        match value {
            SettingValue::Text { value } => self.store.set_text(key, Some(value.clone())),
            SettingValue::Flag { value } => self.store.set_flag(key, Some(*value)),
            SettingValue::Number { value } => self.store.set_number(key, Some(*value)),
            SettingValue::Integer { value } => self.store.set_number(key, Some(*value as f64)),
        }
    }

    fn synced_entry(&self, key: &str, value: &SettingValue) -> SyncedSetting {
        SyncedSetting {
            key: key.to_string(),
            value: value.clone(),
            stamp: self.store.number(stamp_key(key)),
            is_factory: self.factory.get(key) == Some(value),
        }
    }

    /// 长按倍速要比默认倍速快，否则长按没有效果。返回调整后的长按倍速
    fn faster_long_press(map: &Map) -> Option<SettingValue> {
        let (Some(SettingValue::Number { value: rate }), Some(SettingValue::Number { value: long })) =
            (map.get("defaultRate"), map.get("longPressRate"))
        else {
            return None;
        };
        if long > rate {
            return None;
        }
        LONG_PRESS_RATES.into_iter().find(|candidate| candidate > rate).map(|value| SettingValue::Number { value })
    }

    /// 把 `wanted` 里和当前不同的项写进去。`stamp` 有值时记下改动时间，并把改动的项列出来
    fn assign(&self, wanted: &Map, stamp: Option<f64>, force: bool) -> SettingsChange {
        let mut current = self.current.lock().unwrap();
        let mut touched: Vec<&'static str> = Vec::new();
        for (key, value) in wanted {
            let Some(value) = accept(key, value, &self.factory) else { continue };
            if !force && current.get(key) == Some(&value) {
                continue;
            }
            current.insert(*key, value);
            touched.push(*key);
        }
        if touched.contains(&"defaultRate") {
            if let Some(faster) = Self::faster_long_press(&current) {
                current.insert("longPressRate", faster);
                if !touched.contains(&"longPressRate") {
                    touched.push("longPressRate");
                }
            }
        }
        let mut changed = Vec::new();
        for key in touched {
            let value = &current[key];
            self.write(key, value);
            if let Some(stamp) = stamp.filter(|_| is_synced(key)) {
                self.store.set_number(stamp_key(key), Some(stamp));
                changed.push(self.synced_entry(key, value));
            }
        }
        SettingsChange { values: from_map(&current), changed }
    }
}

#[uniffi::export]
impl SettingsStore {
    #[uniffi::constructor]
    pub fn new(store: Arc<dyn KeyValueStore>) -> Self {
        let factory = to_map(&factory_settings());
        let this = Self { store, factory: factory.clone(), current: Mutex::new(Map::new()) };
        let loaded: Map = factory.iter().map(|(key, fallback)| (*key, this.read(key).unwrap_or_else(|| fallback.clone()))).collect();
        *this.current.lock().unwrap() = loaded;
        this
    }

    pub fn values(&self) -> SettingsValues {
        from_map(&self.current.lock().unwrap())
    }

    /// 用户在界面上改了设置。把整份新值交进来，和当前不同的项会保存并记下改动时间
    pub fn update(&self, values: SettingsValues, now: f64) -> SettingsChange {
        self.assign(&to_map(&values), Some(now), false)
    }

    /// 播放、语言、字幕样式和元数据开关回到默认值，并像手动改动一样同步到其他设备
    pub fn reset(&self, now: f64) -> SettingsChange {
        self.assign(&self.factory, Some(now), true)
    }

    /// 参与同步的各项，连同改动时间
    pub fn synced(&self) -> Vec<SyncedSetting> {
        let current = self.current.lock().unwrap();
        current.iter().filter(|(key, _)| is_synced(key)).map(|(key, value)| self.synced_entry(key, value)).collect()
    }

    /// 这一项的值没动，只是认定它是在这个时间改的
    pub fn adopt_stamp(&self, key: String, stamp: f64) {
        if self.factory.contains_key(key.as_str()) && is_synced(&key) {
            self.store.set_number(stamp_key(&key), Some(stamp));
        }
    }

    /// 用另一台设备上更新的值覆盖本机。值不合法或这一项不参与同步时不改，返回 None
    pub fn apply_remote(&self, key: String, value: SettingValue, updated_at: f64) -> Option<SettingsValues> {
        let (name, _) = self.factory.get_key_value(key.as_str()).filter(|_| is_synced(&key))?;
        let value = accept(name, &value, &self.factory)?;
        let values = self.assign(&Map::from([(*name, value)]), None, true).values;
        self.store.set_number(stamp_key(name), Some(updated_at));
        Some(values)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::testing::{MemoryStore, Stored};

    fn keys(change: &SettingsChange) -> Vec<&str> {
        change.changed.iter().map(|entry| entry.key.as_str()).collect()
    }

    #[test]
    fn starts_from_factory_and_reads_saved_values() {
        let store = MemoryStore::new();
        assert_eq!(SettingsStore::new(store.clone()).values(), factory_settings());

        // 旧版本留下的播放引擎设置已经不用，读到了也不影响别的项
        store.set_text("engine".into(), Some("ffmpeg".into()));
        store.set_text("skipCredits".into(), Some("automatic".into()));
        store.set_number("skipForward".into(), Some(30.0));
        store.set_flag("autoResume".into(), Some(false));
        store.set_text("skipIntro".into(), Some("乱写的".into()));
        let values = SettingsStore::new(store).values();
        assert_eq!(values.skip_credits, SegmentSkip::Automatic);
        assert_eq!(values.skip_forward, 30);
        assert!(!values.auto_resume);
        assert_eq!(values.skip_intro, SegmentSkip::Ask);
    }

    #[test]
    fn update_saves_only_what_changed() {
        let store = MemoryStore::new();
        let settings = SettingsStore::new(store.clone());
        let mut values = settings.values();
        values.subtitle_size = 30.0;
        values.subtitle_language = Language::Off;
        let change = settings.update(values.clone(), 100.0);
        assert_eq!(keys(&change), ["subtitleLanguage", "subtitleSize"]);
        assert_eq!(change.changed[1].value, SettingValue::Number { value: 30.0 });
        assert_eq!(change.changed[1].stamp, Some(100.0));
        assert_eq!(change.values, values);

        let items = store.items.lock().unwrap().clone();
        assert_eq!(items.get("subtitleSize"), Some(&Stored::Number(30.0)));
        assert_eq!(items.get("subtitleLanguage"), Some(&Stored::Text("none".into())));
        assert_eq!(items.get("sync.stamp.subtitleSize"), Some(&Stored::Number(100.0)));
        assert!(!items.contains_key("hardwareDecode"));
        drop(items);

        assert!(settings.update(values, 200.0).changed.is_empty());
        assert_eq!(SettingsStore::new(store).values().subtitle_size, 30.0);
    }

    #[test]
    fn invalid_values_are_ignored() {
        let settings = SettingsStore::new(MemoryStore::new());
        let mut values = settings.values();
        values.audio_language = Language::Off;
        values.subtitle_size = f64::NAN;
        let change = settings.update(values, 1.0);
        assert!(change.changed.is_empty());
        assert_eq!(change.values, factory_settings());
    }

    #[test]
    fn long_press_stays_faster_than_the_default_rate() {
        let settings = SettingsStore::new(MemoryStore::new());
        let mut values = settings.values();
        values.default_rate = 2.0;
        let change = settings.update(values, 5.0);
        assert_eq!(change.values.long_press_rate, 3.0);
        assert_eq!(keys(&change), ["defaultRate", "longPressRate"]);

        assert_eq!(effective_long_press_rate(2.0, 1.0), 2.0);
        assert_eq!(effective_long_press_rate(2.0, 2.0), 3.0);
        assert_eq!(effective_long_press_rate(2.0, 3.5), 4.0);
        assert_eq!(effective_long_press_rate(2.0, 4.0), 4.0);
    }

    #[test]
    fn cellular_switch_stays_on_this_device() {
        let store = MemoryStore::new();
        let settings = SettingsStore::new(store.clone());
        let mut values = settings.values();
        values.cellular_downloads = false;
        let change = settings.update(values, 9.0);
        assert!(change.changed.is_empty());
        assert!(!change.values.cellular_downloads);
        assert!(!store.items.lock().unwrap().contains_key("sync.stamp.cellularDownloads"));
        assert!(settings.synced().iter().all(|entry| entry.key != "cellularDownloads"));
        assert_eq!(settings.apply_remote("cellularDownloads".into(), SettingValue::Flag { value: true }, 10.0), None);
        assert!(!settings.values().cellular_downloads);
    }

    #[test]
    fn remote_values_apply_without_asking_to_upload() {
        let store = MemoryStore::new();
        let settings = SettingsStore::new(store.clone());
        let applied = settings.apply_remote("skipForward".into(), SettingValue::Number { value: 30.0 }, 50.0).unwrap();
        assert_eq!(applied.skip_forward, 30);
        assert_eq!(store.number("sync.stamp.skipForward".into()), Some(50.0));
        assert_eq!(settings.apply_remote("skipIntro".into(), SettingValue::Text { value: "乱写的".into() }, 60.0), None);
        assert_eq!(settings.apply_remote("skipIntro".into(), SettingValue::Flag { value: true }, 60.0), None);
        assert_eq!(settings.apply_remote("没有这一项".into(), SettingValue::Flag { value: true }, 60.0), None);
        // 旧版本还会同步播放引擎，这一项已经没有了
        assert_eq!(settings.apply_remote("engine".into(), SettingValue::Text { value: "ffmpeg".into() }, 60.0), None);

        let entry = settings.synced().into_iter().find(|entry| entry.key == "skipForward").unwrap();
        assert_eq!(entry, SyncedSetting { key: "skipForward".into(), value: SettingValue::Integer { value: 30 }, stamp: Some(50.0), is_factory: false });
        assert!(settings.synced().iter().all(|entry| entry.key != "engine"));
        let untouched = settings.synced().into_iter().find(|entry| entry.key == "skipIntro").unwrap();
        assert!(untouched.is_factory && untouched.stamp.is_none());
        settings.adopt_stamp("skipIntro".into(), 70.0);
        assert_eq!(store.number("sync.stamp.skipIntro".into()), Some(70.0));
    }

    #[test]
    fn reset_restores_everything_and_announces_it() {
        let settings = SettingsStore::new(MemoryStore::new());
        let mut values = settings.values();
        values.skip_intro = SegmentSkip::Off;
        values.cellular_downloads = false;
        settings.update(values, 1.0);
        let change = settings.reset(2.0);
        assert_eq!(change.values, factory_settings());
        assert_eq!(change.changed.len(), 16);
        assert!(change.changed.iter().all(|entry| entry.stamp == Some(2.0) && entry.is_factory));
    }
}
