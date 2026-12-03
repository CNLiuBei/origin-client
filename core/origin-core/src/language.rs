//! 首选音轨和字幕语言的识别。

use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Language {
    /// 跟随系统语言
    Auto,
    Chinese,
    English,
    Japanese,
    Korean,
    French,
    German,
    Spanish,
    Portuguese,
    Italian,
    Russian,
    Thai,
    /// 不选任何语言
    Off,
}

const NAMED: [Language; 11] = [
    Language::Chinese,
    Language::English,
    Language::Japanese,
    Language::Korean,
    Language::French,
    Language::German,
    Language::Spanish,
    Language::Portuguese,
    Language::Italian,
    Language::Russian,
    Language::Thai,
];

impl Language {
    fn fixed_codes(self) -> &'static [&'static str] {
        match self {
            Language::Chinese => &["zh", "chi", "zho", "chs", "cht", "cmn", "yue"],
            Language::English => &["en", "eng"],
            Language::Japanese => &["ja", "jpn"],
            Language::Korean => &["ko", "kor"],
            Language::French => &["fr", "fra", "fre"],
            Language::German => &["de", "deu", "ger"],
            Language::Spanish => &["es", "spa"],
            Language::Portuguese => &["pt", "por"],
            Language::Italian => &["it", "ita"],
            Language::Russian => &["ru", "rus"],
            Language::Thai => &["th", "tha"],
            Language::Auto | Language::Off => &[],
        }
    }

    /// 轨道标题里常见的语言写法，小写。服务器或文件没给语言代码时靠它认。
    fn fixed_names(self) -> &'static [&'static str] {
        match self {
            Language::Chinese => &[
                "chinese", "mandarin", "cantonese", "中文", "简体", "繁体", "繁體", "简中", "繁中", "国语", "國語", "粤语", "粵語", "汉语", "漢語",
            ],
            Language::English => &["english", "英语", "英語", "英文"],
            Language::Japanese => &["japanese", "日本語", "日语", "日語", "日文"],
            Language::Korean => &["korean", "한국어", "韩语", "韓語", "韩文"],
            Language::French => &["french", "français", "法语", "法語"],
            Language::German => &["german", "deutsch", "德语", "德語"],
            Language::Spanish => &["spanish", "español", "castellano", "西班牙语", "西班牙語"],
            Language::Portuguese => &["portuguese", "português", "葡萄牙语", "葡萄牙語"],
            Language::Italian => &["italian", "italiano", "意大利语", "義大利語"],
            Language::Russian => &["russian", "русский", "俄语", "俄語"],
            Language::Thai => &["thai", "ไทย", "泰语", "泰語"],
            Language::Auto | Language::Off => &[],
        }
    }

    fn codes(self, system_languages: &[String]) -> Vec<String> {
        match self {
            Language::Auto => system_languages.iter().map(|tag| tag.chars().take(2).collect()).collect(),
            other => other.fixed_codes().iter().map(|code| code.to_string()).collect(),
        }
    }

    fn names(self, system_languages: &[String]) -> Vec<&'static str> {
        match self {
            Language::Auto => {
                let wanted = self.codes(system_languages);
                NAMED
                    .iter()
                    .filter(|language| language.fixed_codes().iter().any(|code| wanted.iter().any(|item| item == code)))
                    .flat_map(|language| language.fixed_names().iter().copied())
                    .collect()
            }
            other => other.fixed_names().to_vec(),
        }
    }
}

/// 传入的可以是语言代码（zh、chi、zh-Hans），也可以是轨道标题（English (SDH)、简体中文）。
/// 代码只看开头那一段，名称按整词比较，避免 en 命中 French、de 命中 Español de España。
#[uniffi::export]
pub fn language_matches(language: Language, text: Option<String>, system_languages: Vec<String>) -> bool {
    let Some(text) = text else { return false };
    let text: String = text.nfc().collect::<String>().to_lowercase();
    if text.is_empty() {
        return false;
    }
    let words: Vec<&str> = text.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty()).collect();
    if let Some(first) = words.first() {
        if language.codes(&system_languages).iter().any(|code| code == first) {
            return true;
        }
    }
    language.names(&system_languages).iter().any(|name| {
        if name.is_ascii() {
            words.contains(name)
        } else {
            text.contains(name)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(language: Language, text: &str) -> bool {
        language_matches(language, Some(text.into()), vec!["zh-Hans-CN".into(), "en-US".into()])
    }

    #[test]
    fn codes_match_only_as_the_leading_word() {
        assert!(matches(Language::Chinese, "zh"));
        assert!(matches(Language::Chinese, "zh-Hans"));
        assert!(matches(Language::Chinese, "CHI"));
        assert!(matches(Language::English, "eng"));
        assert!(matches(Language::German, "ger"));
        assert!(!matches(Language::English, "French"));
        assert!(!matches(Language::German, "Español de España"));
        assert!(!matches(Language::Italian, "Commentary (it)"));
    }

    #[test]
    fn titles_match_by_whole_word_or_native_name() {
        assert!(matches(Language::English, "English (SDH)"));
        assert!(matches(Language::Chinese, "简体中文"));
        assert!(matches(Language::Chinese, "Mandarin 5.1"));
        assert!(matches(Language::Japanese, "日本語 (強制)"));
        assert!(matches(Language::French, "Français (Canada)"));
        assert!(matches(Language::Russian, "Русский"));
        assert!(matches(Language::Thai, "ไทย"));
        assert!(!matches(Language::English, "Englishman"));
        assert!(!matches(Language::Korean, "日本語"));
    }

    #[test]
    fn decomposed_accents_still_match() {
        assert!(matches(Language::French, "franc\u{0327}ais"));
        assert!(matches(Language::Spanish, "Espan\u{0303}ol"));
    }

    #[test]
    fn auto_follows_system_languages() {
        assert_eq!(Language::Auto.codes(&["zh-Hans-CN".to_string(), "en-US".to_string()]), ["zh", "en"]);
        assert!(matches(Language::Auto, "zh-Hant"));
        assert!(matches(Language::Auto, "English"));
        assert!(matches(Language::Auto, "国语"));
        assert!(!matches(Language::Auto, "jpn"));
        assert!(!matches(Language::Auto, "日本語"));
        assert!(!language_matches(Language::Auto, Some("English".into()), vec![]));
    }

    #[test]
    fn off_and_empty_never_match() {
        assert!(Language::Off.codes(&["en".to_string()]).is_empty());
        assert!(!matches(Language::Off, "eng"));
        assert!(!matches(Language::English, ""));
        assert!(!language_matches(Language::English, None, vec![]));
    }
}
