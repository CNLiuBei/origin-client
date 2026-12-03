//! 服务器返回的日期。统一成 1970 年起的秒数，各平台自己转成日期类型。

/// 认 ISO 8601（小数秒位数不限，Jellyfin 给 7 位）和纯日期。
/// 有日期但时间或时区认不出来时，按当天 UTC 零点算。
pub fn parse_date(text: Option<String>) -> Option<f64> {
    let text = text?;
    let bytes = text.as_bytes();
    if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year = digits(&bytes[0..4])?;
    let month = digits(&bytes[5..7])?;
    let day = digits(&bytes[8..10])?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let midnight = days_from_civil(year, month, day) as f64 * 86_400.0;
    Some(time_of_day(&bytes[10..]).map_or(midnight, |seconds| midnight + seconds))
}

/// `T12:34:56.789+08:00` 这一段相对当天 UTC 零点的秒数
fn time_of_day(rest: &[u8]) -> Option<f64> {
    if rest.len() < 9 || !matches!(rest[0], b'T' | b't' | b' ') || rest[3] != b':' || rest[6] != b':' {
        return None;
    }
    let hour = digits(&rest[1..3])?;
    let minute = digits(&rest[4..6])?;
    let second = digits(&rest[7..9])?;
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let mut rest = &rest[9..];
    let mut fraction = 0.0;
    if rest.first() == Some(&b'.') {
        let count = rest[1..].iter().take_while(|byte| byte.is_ascii_digit()).count();
        if count == 0 {
            return None;
        }
        // 只留到毫秒，和苹果平台上原来的行为一致
        let kept = &rest[1..1 + count.min(3)];
        fraction = digits(kept)? as f64 / 10f64.powi(kept.len() as i32);
        rest = &rest[1 + count..];
    }
    let offset = match rest {
        [b'Z'] | [b'z'] => 0,
        [sign @ (b'+' | b'-'), zone @ ..] => {
            let (hours, minutes) = match zone.len() {
                5 if zone[2] == b':' => (digits(&zone[0..2])?, digits(&zone[3..5])?),
                4 => (digits(&zone[0..2])?, digits(&zone[2..4])?),
                2 => (digits(zone)?, 0),
                _ => return None,
            };
            let seconds = hours * 3600 + minutes * 60;
            if *sign == b'+' { seconds } else { -seconds }
        }
        _ => return None,
    };
    Some((hour * 3600 + minute * 60 + second - offset) as f64 + fraction)
}

fn digits(bytes: &[u8]) -> Option<i64> {
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(bytes.iter().fold(0, |total, byte| total * 10 + i64::from(byte - b'0')))
}

/// 公历日期到 1970-01-01 的天数
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Option<f64> {
        parse_date(Some(text.to_string()))
    }

    #[test]
    fn parses_what_servers_send() {
        assert_eq!(parse("1970-01-01T00:00:00Z"), Some(0.0));
        assert_eq!(parse("2024-02-29T12:00:00Z"), Some(1_709_208_000.0));
        assert_eq!(parse("2024-02-29T12:00:00.1234567Z"), Some(1_709_208_000.123));
        assert_eq!(parse("2024-02-29T20:00:00+08:00"), Some(1_709_208_000.0));
        assert_eq!(parse("2024-02-29T07:00:00.5-0500"), Some(1_709_208_000.5));
        assert_eq!(parse("2024-02-29"), Some(1_709_164_800.0));
        assert_eq!(parse("1969-12-31T23:59:59Z"), Some(-1.0));
    }

    #[test]
    fn falls_back_to_the_day_when_time_is_unusable() {
        assert_eq!(parse("2024-02-29T12:00:00"), Some(1_709_164_800.0));
        assert_eq!(parse("2024-02-29 garbage"), Some(1_709_164_800.0));
    }

    #[test]
    fn rejects_non_dates() {
        for text in ["", "2024", "2024-13-01", "abcd-ef-gh", "20240229T120000Z"] {
            assert_eq!(parse(text), None, "{text}");
        }
        assert_eq!(parse_date(None), None);
    }
}
