//! テンプレートの中での値の扱い。文字列への変換、真偽の判定、比較。

use std::cmp::Ordering;

use serde_json::Value;

use crate::error::{RenderErrorKind, type_name};
use crate::parser::CompareOp;

/// 値を出力用の文字列にする。`null` は空文字列、配列とオブジェクトは JSON にする。
pub(crate) fn display(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Array(_) | Value::Object(_) => v.to_string(),
    }
}

/// `if` での真偽。`null`、`false`、0、空の文字列・配列・オブジェクトが偽。
pub(crate) fn is_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// 2 つの値を比べる。数どうしは数値として比べるので、`1 == 1.0` は真。
pub(crate) fn compare(op: CompareOp, left: &Value, right: &Value) -> Result<bool, RenderErrorKind> {
    let incomparable = || RenderErrorKind::IncomparableTypes {
        left: type_name(left),
        right: type_name(right),
    };
    let ordering = match (left, right) {
        (Value::Number(a), Value::Number(b)) => {
            let (a, b) = (a.as_f64(), b.as_f64());
            a.zip(b).and_then(|(a, b)| a.partial_cmp(&b))
        }
        (Value::String(a), Value::String(b)) => Some(a.cmp(b)),
        (Value::Bool(a), Value::Bool(b)) => Some(a.cmp(b)),
        _ => None,
    };
    match op {
        CompareOp::Eq => Ok(ordering.map_or_else(|| left == right, Ordering::is_eq)),
        CompareOp::Ne => Ok(ordering.map_or_else(|| left != right, Ordering::is_ne)),
        _ => {
            // 大小の比較は、数どうしと文字列どうしだけ
            if matches!((left, right), (Value::Bool(_), Value::Bool(_))) {
                return Err(incomparable());
            }
            let ordering = ordering.ok_or_else(incomparable)?;
            Ok(match op {
                CompareOp::Lt => ordering.is_lt(),
                CompareOp::Le => ordering.is_le(),
                CompareOp::Gt => ordering.is_gt(),
                CompareOp::Ge => ordering.is_ge(),
                CompareOp::Eq | CompareOp::Ne => unreachable!(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn display_values() {
        assert_eq!(display(&Value::Null), "");
        assert_eq!(display(&json!("a")), "a");
        assert_eq!(display(&json!(1.5)), "1.5");
        assert_eq!(display(&json!(false)), "false");
        assert_eq!(display(&json!({"k": [1]})), r#"{"k":[1]}"#);
    }

    #[test]
    fn truthiness() {
        for v in [json!(null), json!(false), json!(0), json!(0.0), json!(""), json!([]), json!({})] {
            assert!(!is_truthy(&v), "{v}");
        }
        for v in [json!(true), json!(-1), json!("0"), json!([0]), json!({"a": null})] {
            assert!(is_truthy(&v), "{v}");
        }
    }

    #[test]
    fn numbers_compare_numerically() {
        assert_eq!(compare(CompareOp::Eq, &json!(1), &json!(1.0)), Ok(true));
        assert_eq!(compare(CompareOp::Lt, &json!(2), &json!(10)), Ok(true));
        assert_eq!(compare(CompareOp::Ge, &json!(-1), &json!(0)), Ok(false));
    }

    #[test]
    fn strings_compare_lexically() {
        assert_eq!(compare(CompareOp::Lt, &json!("abc"), &json!("abd")), Ok(true));
        assert_eq!(compare(CompareOp::Ne, &json!("a"), &json!("a")), Ok(false));
    }

    #[test]
    fn mixed_types_are_unequal_but_not_ordered() {
        assert_eq!(compare(CompareOp::Eq, &json!("1"), &json!(1)), Ok(false));
        assert_eq!(compare(CompareOp::Ne, &json!(null), &json!(0)), Ok(true));
        assert_eq!(compare(CompareOp::Eq, &json!([1]), &json!([1])), Ok(true));
        assert_eq!(
            compare(CompareOp::Lt, &json!("1"), &json!(1)),
            Err(RenderErrorKind::IncomparableTypes { left: "string", right: "number" })
        );
        assert!(compare(CompareOp::Gt, &json!(true), &json!(false)).is_err());
    }
}
