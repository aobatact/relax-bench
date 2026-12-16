//! フィルタ。`{{ value | name(args) }}` の `name` の部分。
//!
//! フィルタの名前と引数の数は解析のときに確かめる。値の型は評価のときに確かめる。

use serde_json::Value;

use crate::error::{RenderErrorKind, SyntaxErrorKind, type_name};
use crate::value::display;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Filter {
    Upper,
    Lower,
    Capitalize,
    Trim,
    /// 改行を空白にして 1 行にまとめる
    Oneline,
    Truncate,
    Default,
    Length,
    Join,
    First,
    Last,
    Replace,
    Date,
    /// 値を JSON として出す。エスケープはしない。
    Json,
    /// エスケープせずに出す。
    Safe,
}

impl Filter {
    /// 名前と引数の数から、フィルタを決める。
    pub(crate) fn resolve(name: &str, argc: usize) -> Result<Self, SyntaxErrorKind> {
        let (filter, min, max) = match name {
            "upper" => (Self::Upper, 0, 0),
            "lower" => (Self::Lower, 0, 0),
            "capitalize" => (Self::Capitalize, 0, 0),
            "trim" => (Self::Trim, 0, 0),
            "oneline" => (Self::Oneline, 0, 0),
            "truncate" => (Self::Truncate, 1, 2),
            "default" => (Self::Default, 1, 1),
            "length" => (Self::Length, 0, 0),
            "join" => (Self::Join, 0, 1),
            "first" => (Self::First, 0, 0),
            "last" => (Self::Last, 0, 0),
            "replace" => (Self::Replace, 2, 2),
            "date" => (Self::Date, 1, 2),
            "json" => (Self::Json, 0, 0),
            "safe" => (Self::Safe, 0, 0),
            _ => return Err(SyntaxErrorKind::UnknownFilter(name.to_string())),
        };
        if argc < min || argc > max {
            let expected = match (min, max) {
                (0, 0) => "no",
                (1, 1) => "1",
                (2, 2) => "2",
                (0, 1) => "0 or 1",
                (1, 2) => "1 or 2",
                _ => unreachable!("arity table covers every filter"),
            };
            return Err(SyntaxErrorKind::FilterArity {
                filter: filter.name(),
                expected,
                found: argc,
            });
        }
        Ok(filter)
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Upper => "upper",
            Self::Lower => "lower",
            Self::Capitalize => "capitalize",
            Self::Trim => "trim",
            Self::Oneline => "oneline",
            Self::Truncate => "truncate",
            Self::Default => "default",
            Self::Length => "length",
            Self::Join => "join",
            Self::First => "first",
            Self::Last => "last",
            Self::Replace => "replace",
            Self::Date => "date",
            Self::Json => "json",
            Self::Safe => "safe",
        }
    }

    /// フィルタを値に当てる。`default` と `safe` は評価器が扱うので、ここには来ない。
    pub(crate) fn apply(self, input: Value, args: &[Value]) -> Result<Value, RenderErrorKind> {
        let bad_input = |v: &Value| RenderErrorKind::InvalidFilterInput {
            filter: self.name(),
            found: type_name(v),
        };
        let bad_arg = |reason: &str| RenderErrorKind::InvalidFilterArgument {
            filter: self.name(),
            reason: reason.to_string(),
        };
        let text = |v: &Value| match v {
            Value::Array(_) | Value::Object(_) => Err(bad_input(v)),
            _ => Ok(display(v)),
        };
        let out = match self {
            Self::Upper => Value::String(text(&input)?.to_uppercase()),
            Self::Lower => Value::String(text(&input)?.to_lowercase()),
            Self::Capitalize => {
                let s = text(&input)?;
                let mut chars = s.chars();
                let out = match chars.next() {
                    Some(c) => c.to_uppercase().chain(chars).collect(),
                    None => String::new(),
                };
                Value::String(out)
            }
            Self::Trim => Value::String(text(&input)?.trim().to_string()),
            Self::Oneline => {
                let s = text(&input)?;
                Value::String(s.split_whitespace().collect::<Vec<_>>().join(" "))
            }
            Self::Truncate => {
                let max = arg_usize(&args[0]).ok_or_else(|| bad_arg("length must be a non-negative integer"))?;
                let suffix = match args.get(1) {
                    Some(Value::String(s)) => s.as_str(),
                    Some(_) => return Err(bad_arg("suffix must be a string")),
                    None => "…",
                };
                Value::String(truncate(&text(&input)?, max, suffix))
            }
            Self::Length => {
                let len = match &input {
                    Value::String(s) => s.chars().count(),
                    Value::Array(a) => a.len(),
                    Value::Object(o) => o.len(),
                    Value::Null => 0,
                    other => return Err(bad_input(other)),
                };
                Value::from(len)
            }
            Self::Join => {
                let sep = match args.first() {
                    Some(Value::String(s)) => s.as_str(),
                    Some(_) => return Err(bad_arg("separator must be a string")),
                    None => ", ",
                };
                let Value::Array(items) = &input else { return Err(bad_input(&input)) };
                Value::String(items.iter().map(display).collect::<Vec<_>>().join(sep))
            }
            Self::First | Self::Last => {
                let first = self == Self::First;
                match input {
                    Value::Array(mut items) => {
                        let item = if first { items.into_iter().next() } else { items.pop() };
                        item.unwrap_or(Value::Null)
                    }
                    Value::String(s) => {
                        let c = if first { s.chars().next() } else { s.chars().next_back() };
                        c.map_or(Value::Null, |c| Value::String(c.to_string()))
                    }
                    other => return Err(bad_input(&other)),
                }
            }
            Self::Replace => {
                let (Value::String(from), Value::String(to)) = (&args[0], &args[1]) else {
                    return Err(bad_arg("arguments must be strings"));
                };
                if from.is_empty() {
                    return Err(bad_arg("pattern must not be empty"));
                }
                Value::String(text(&input)?.replace(from.as_str(), to))
            }
            Self::Date => {
                let millis = input.as_i64().ok_or_else(|| bad_input(&input))?;
                let Value::String(format) = &args[0] else {
                    return Err(bad_arg("format must be a string"));
                };
                let offset = match args.get(1) {
                    Some(v) => parse_offset(v).map_err(|r| bad_arg(&r))?,
                    None => 0,
                };
                Value::String(format_date(millis, offset, format).map_err(|r| bad_arg(&r))?)
            }
            Self::Json => Value::String(input.to_string()),
            Self::Default | Self::Safe => unreachable!("handled by the evaluator"),
        };
        Ok(out)
    }
}

fn arg_usize(v: &Value) -> Option<usize> {
    v.as_u64().and_then(|n| usize::try_from(n).ok())
}

/// 文字数で切り詰める。切ったときは `suffix` を含めて `max` 文字に収める。
///
/// 空白で区切られた文は、語の途中で切らないように、切る位置を直前の空白まで戻す。
pub(crate) fn truncate(s: &str, max: usize, suffix: &str) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let suffix_len = suffix.chars().count();
    if suffix_len >= max {
        return suffix.chars().take(max).collect();
    }
    let keep = max - suffix_len;
    let mut out: String = s.chars().take(keep).collect();
    let cut_inside_word = !s.chars().nth(keep).is_some_and(char::is_whitespace);
    if s.contains(char::is_whitespace) && cut_inside_word {
        while !out.ends_with(char::is_whitespace) {
            out.pop();
        }
    }
    out.truncate(out.trim_end().len());
    out.push_str(suffix);
    out
}

/// UTC からのずれ（分）を読む。整数（分）か、`"+09:00"`、`"-0530"`、`"Z"` の形を受ける。
fn parse_offset(v: &Value) -> Result<i64, String> {
    const MAX_MINUTES: i64 = 18 * 60;
    let minutes = match v {
        Value::Number(n) => n.as_i64().ok_or("offset must be an integer")?,
        Value::String(s) if s == "Z" || s == "UTC" => 0,
        Value::String(s) => {
            let (sign, rest) = match s.as_bytes().first() {
                Some(b'+') => (1, &s[1..]),
                Some(b'-') => (-1, &s[1..]),
                _ => return Err(format!("invalid offset {s:?}")),
            };
            let digits: String = rest.chars().filter(|c| *c != ':').collect();
            if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return Err(format!("invalid offset {s:?}"));
            }
            let hours: i64 = digits[..2].parse().expect("checked digits");
            let mins: i64 = digits[2..].parse().expect("checked digits");
            if mins >= 60 {
                return Err(format!("invalid offset {s:?}"));
            }
            sign * (hours * 60 + mins)
        }
        Value::Null => 0,
        _ => return Err("offset must be a number or string".into()),
    };
    if minutes.abs() > MAX_MINUTES {
        return Err(format!("offset {minutes} minutes is out of range"));
    }
    Ok(minutes)
}

/// 暦の上の日時。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CivilTime {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub millis: u32,
    /// 0 が日曜日
    pub weekday: u32,
}

impl CivilTime {
    /// UNIX 時刻（ミリ秒）を、UTC から `offset_minutes` ずれた地域の日時にする。
    pub(crate) fn from_unix_millis(millis: i64, offset_minutes: i64) -> Self {
        let local = millis + offset_minutes * 60_000;
        let days = local.div_euclid(86_400_000);
        let in_day = local.rem_euclid(86_400_000);
        let (year, month, day) = civil_from_days(days);
        Self {
            year,
            month,
            day,
            hour: (in_day / 3_600_000) as u32,
            minute: (in_day / 60_000 % 60) as u32,
            second: (in_day / 1000 % 60) as u32,
            millis: (in_day % 1000) as u32,
            // 1970-01-01 は木曜日
            weekday: (days + 4).rem_euclid(7) as u32,
        }
    }
}

/// 1970-01-01 からの日数を、年月日にする（先発グレゴリオ暦）。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// strftime の一部の指定子で日時を書式化する。
///
/// `%Y` `%m` `%d` `%H` `%M` `%S` `%L`（ミリ秒）`%y` `%b` `%a` `%z` `%%` を使える。
pub(crate) fn format_date(millis: i64, offset_minutes: i64, format: &str) -> Result<String, String> {
    let t = CivilTime::from_unix_millis(millis, offset_minutes);
    let mut out = String::with_capacity(format.len() + 8);
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('Y') => out.push_str(&format!("{:04}", t.year)),
            Some('y') => out.push_str(&format!("{:02}", t.year.rem_euclid(100))),
            Some('m') => out.push_str(&format!("{:02}", t.month)),
            Some('d') => out.push_str(&format!("{:02}", t.day)),
            Some('H') => out.push_str(&format!("{:02}", t.hour)),
            Some('M') => out.push_str(&format!("{:02}", t.minute)),
            Some('S') => out.push_str(&format!("{:02}", t.second)),
            Some('L') => out.push_str(&format!("{:03}", t.millis)),
            Some('b') => out.push_str(MONTHS[t.month as usize - 1]),
            Some('a') => out.push_str(WEEKDAYS[t.weekday as usize]),
            Some('z') => {
                let sign = if offset_minutes < 0 { '-' } else { '+' };
                let abs = offset_minutes.abs();
                out.push_str(&format!("{sign}{:02}:{:02}", abs / 60, abs % 60));
            }
            Some('%') => out.push('%'),
            Some(other) => return Err(format!("unknown format specifier %{other}")),
            None => return Err("format ends with %".into()),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn apply(name: &str, input: Value, args: &[Value]) -> Result<Value, RenderErrorKind> {
        Filter::resolve(name, args.len()).unwrap().apply(input, args)
    }

    #[test]
    fn resolve_checks_arity() {
        assert_eq!(Filter::resolve("upper", 0), Ok(Filter::Upper));
        assert_eq!(
            Filter::resolve("upper", 1),
            Err(SyntaxErrorKind::FilterArity { filter: "upper", expected: "no", found: 1 })
        );
        assert_eq!(
            Filter::resolve("date", 3),
            Err(SyntaxErrorKind::FilterArity { filter: "date", expected: "1 or 2", found: 3 })
        );
        assert!(Filter::resolve("join", 0).is_ok());
    }

    #[test]
    fn string_case_filters() {
        assert_eq!(apply("upper", json!("abc"), &[]), Ok(json!("ABC")));
        assert_eq!(apply("lower", json!("ÄB"), &[]), Ok(json!("äb")));
        assert_eq!(apply("capitalize", json!("élan vital"), &[]), Ok(json!("Élan vital")));
        assert_eq!(apply("capitalize", json!(""), &[]), Ok(json!("")));
        assert_eq!(apply("upper", json!(12), &[]), Ok(json!("12")));
    }

    #[test]
    fn string_filters_reject_collections() {
        assert_eq!(
            apply("upper", json!([1]), &[]),
            Err(RenderErrorKind::InvalidFilterInput { filter: "upper", found: "array" })
        );
    }

    #[test]
    fn trim_and_oneline() {
        assert_eq!(apply("trim", json!("  a b \n"), &[]), Ok(json!("a b")));
        assert_eq!(apply("oneline", json!("a\n\n  b\tc "), &[]), Ok(json!("a b c")));
    }

    #[test]
    fn truncate_counts_chars() {
        assert_eq!(apply("truncate", json!("こんにちは世界"), &[json!(5)]), Ok(json!("こんにち…")));
        assert_eq!(apply("truncate", json!("short"), &[json!(5)]), Ok(json!("short")));
        assert_eq!(apply("truncate", json!("abcdef"), &[json!(5), json!("...")]), Ok(json!("ab...")));
        assert_eq!(apply("truncate", json!("abcdef"), &[json!(2), json!("...")]), Ok(json!("..")));
    }

    #[test]
    fn truncate_keeps_words_whole() {
        assert_eq!(apply("truncate", json!("disk usage is high"), &[json!(12)]), Ok(json!("disk usage…")));
        assert_eq!(apply("truncate", json!("disk usage is high"), &[json!(11)]), Ok(json!("disk usage…")));
        assert_eq!(apply("truncate", json!("disk usage is high"), &[json!(14), json!("...")]), Ok(json!("disk usage...")));
    }

    #[test]
    fn truncate_rejects_bad_length() {
        assert!(matches!(
            apply("truncate", json!("abc"), &[json!(-1)]),
            Err(RenderErrorKind::InvalidFilterArgument { filter: "truncate", .. })
        ));
        assert!(apply("truncate", json!("abc"), &[json!(3), json!(1)]).is_err());
    }

    #[test]
    fn length_of_values() {
        assert_eq!(apply("length", json!("日本"), &[]), Ok(json!(2)));
        assert_eq!(apply("length", json!([1, 2, 3]), &[]), Ok(json!(3)));
        assert_eq!(apply("length", json!({"a": 1}), &[]), Ok(json!(1)));
        assert_eq!(apply("length", Value::Null, &[]), Ok(json!(0)));
        assert!(apply("length", json!(true), &[]).is_err());
    }

    #[test]
    fn join_items() {
        assert_eq!(apply("join", json!(["a", 1, true]), &[]), Ok(json!("a, 1, true")));
        assert_eq!(apply("join", json!(["a", "b"]), &[json!("/")]), Ok(json!("a/b")));
        assert!(apply("join", json!("ab"), &[]).is_err());
    }

    #[test]
    fn first_and_last() {
        assert_eq!(apply("first", json!([1, 2]), &[]), Ok(json!(1)));
        assert_eq!(apply("last", json!([1, 2]), &[]), Ok(json!(2)));
        assert_eq!(apply("last", json!([]), &[]), Ok(Value::Null));
        assert_eq!(apply("first", json!("あい"), &[]), Ok(json!("あ")));
        assert_eq!(apply("last", json!("あい"), &[]), Ok(json!("い")));
    }

    #[test]
    fn replace_text() {
        assert_eq!(apply("replace", json!("a-b-c"), &[json!("-"), json!("+")]), Ok(json!("a+b+c")));
        assert!(apply("replace", json!("abc"), &[json!(""), json!("x")]).is_err());
    }

    #[test]
    fn json_filter_serializes() {
        assert_eq!(apply("json", json!({"a": "\"x\""}), &[]), Ok(json!(r#"{"a":"\"x\""}"#)));
    }

    #[test]
    fn civil_time_epoch() {
        let t = CivilTime::from_unix_millis(0, 0);
        assert_eq!((t.year, t.month, t.day, t.weekday), (1970, 1, 1, 4));
    }

    #[test]
    fn civil_time_leap_day_and_negative() {
        // 2024-02-29T12:34:56.789Z
        let t = CivilTime::from_unix_millis(1_709_210_096_789, 0);
        assert_eq!((t.year, t.month, t.day), (2024, 2, 29));
        assert_eq!((t.hour, t.minute, t.second, t.millis), (12, 34, 56, 789));
        assert_eq!(t.weekday, 4);
        // 1969-12-31T23:59:59.999Z
        let t = CivilTime::from_unix_millis(-1, 0);
        assert_eq!((t.year, t.month, t.day, t.hour, t.millis), (1969, 12, 31, 23, 999));
    }

    #[test]
    fn format_date_specifiers() {
        let ms = 1_709_210_096_789;
        assert_eq!(
            format_date(ms, 0, "%Y-%m-%dT%H:%M:%S.%L%z").unwrap(),
            "2024-02-29T12:34:56.789+00:00"
        );
        assert_eq!(format_date(ms, 0, "%a %d %b %y, 100%%").unwrap(), "Thu 29 Feb 24, 100%");
    }

    #[test]
    fn format_date_with_offset_crosses_day() {
        let ms = 1_709_210_096_789;
        assert_eq!(format_date(ms, 12 * 60, "%m/%d %H:%M %z").unwrap(), "03/01 00:34 +12:00");
        assert_eq!(format_date(ms, -330, "%H:%M %z").unwrap(), "07:04 -05:30");
    }

    #[test]
    fn format_date_rejects_unknown_specifier() {
        assert_eq!(format_date(0, 0, "%Q"), Err("unknown format specifier %Q".into()));
        assert_eq!(format_date(0, 0, "abc%"), Err("format ends with %".into()));
    }

    #[test]
    fn date_filter_parses_offsets() {
        let ms = json!(0);
        let fmt = json!("%H:%M");
        assert_eq!(apply("date", ms.clone(), &[fmt.clone(), json!("+09:00")]), Ok(json!("09:00")));
        assert_eq!(apply("date", ms.clone(), &[fmt.clone(), json!("-0130")]), Ok(json!("22:30")));
        assert_eq!(apply("date", ms.clone(), &[fmt.clone(), json!(540)]), Ok(json!("09:00")));
        assert_eq!(apply("date", ms.clone(), &[fmt.clone(), json!("Z")]), Ok(json!("00:00")));
        for bad in [json!("09:00"), json!("+9"), json!("+09:75"), json!(2000), json!(true)] {
            assert!(apply("date", ms.clone(), &[fmt.clone(), bad.clone()]).is_err(), "{bad}");
        }
    }

    #[test]
    fn date_filter_requires_integer_input() {
        assert_eq!(
            apply("date", json!("yesterday"), &[json!("%Y")]),
            Err(RenderErrorKind::InvalidFilterInput { filter: "date", found: "string" })
        );
    }
}
