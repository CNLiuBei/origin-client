//! 读服务器返回的 JSON。
//!
//! 字段类型不对或缺失时当作没有，而不是让整条响应解析失败：
//! 各家服务器和兼容层返回的字段并不整齐，一个多余的字符串不该让整页列表打不开。

use serde_json::Value;

/// Jellyfin 和 Emby 的键是 PascalCase，飞牛的兼容层有些是 camelCase，首字母两种写法都认
pub(crate) fn field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    let object = value.as_object()?;
    let found = object.get(key).or_else(|| {
        let mut letters = key.chars();
        let first = letters.next()?;
        let other: String = if first.is_uppercase() {
            first.to_lowercase().chain(letters).collect()
        } else {
            first.to_uppercase().chain(letters).collect()
        };
        object.get(&other)
    })?;
    (!found.is_null()).then_some(found)
}

pub(crate) fn text(value: &Value, key: &str) -> Option<String> {
    field(value, key)?.as_str().map(str::to_string)
}

pub(crate) fn as_int(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_f64().filter(|number| number.fract() == 0.0).map(|number| number as i64))
}

pub(crate) fn int(value: &Value, key: &str) -> Option<i64> {
    as_int(field(value, key)?)
}

pub(crate) fn number(value: &Value, key: &str) -> Option<f64> {
    field(value, key)?.as_f64()
}

pub(crate) fn flag(value: &Value, key: &str) -> Option<bool> {
    field(value, key)?.as_bool()
}

pub(crate) fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    field(value, key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

pub(crate) fn has_list(value: &Value, key: &str) -> bool {
    field(value, key).is_some_and(Value::is_array)
}

pub(crate) fn strings(value: &Value, key: &str) -> Vec<String> {
    list(value, key).iter().filter_map(|item| item.as_str().map(str::to_string)).collect()
}

/// 对象里不分大小写地找一个键
pub(crate) fn text_ignoring_case(value: &Value, key: &str) -> Option<String> {
    value
        .as_object()?
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(key))
        .and_then(|(_, found)| found.as_str().map(str::to_string))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_either_case_and_tolerates_wrong_types() {
        let value = json!({"Id": "1", "name": "n", "Count": 3.0, "Half": 1.5, "Tags": ["a", 1, "b"], "Null": null, "Map": {"Primary": "t"}});
        assert_eq!(text(&value, "id").as_deref(), Some("1"));
        assert_eq!(text(&value, "Name").as_deref(), Some("n"));
        assert_eq!(int(&value, "count"), Some(3));
        assert_eq!(int(&value, "half"), None);
        assert_eq!(number(&value, "half"), Some(1.5));
        assert_eq!(text(&value, "count"), None);
        assert_eq!(strings(&value, "tags"), ["a", "b"]);
        assert!(field(&value, "null").is_none());
        assert!(list(&value, "missing").is_empty());
        assert_eq!(text_ignoring_case(field(&value, "map").unwrap(), "primary").as_deref(), Some("t"));
    }
}
