//! アイテム（`AttributeValue` のマップ）とモデルの相互変換。
//!
//! キーや条件式に使う値は最上位の属性にし、入れ子の値（設定、配信先、試行の履歴など）は
//! serde で JSON にしてから `M` や `L` の属性にする。

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;

use aws_sdk_dynamodb::types::AttributeValue;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Number, Value};

use crate::keys::{Index, Key};

pub type Item = HashMap<String, AttributeValue>;

/// アイテムに変換できるモデル。キーと GSI の属性も含めて作る。
pub trait ToItem {
    fn to_item(&self) -> Item;
}

/// アイテムから読めるモデル。
pub trait FromItem: Sized {
    /// エラーメッセージに使う、モデルの種類の名前。
    const ENTITY: &'static str;

    fn from_item(item: &Item) -> Result<Self, AttributeError>;
}

/// 属性の何が駄目だったか。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    Missing,
    WrongType {
        expected: &'static str,
        found: &'static str,
    },
    /// 型は合っているが値として読めない（ID の形式、列挙の値、JSON の形など）。
    Invalid(String),
}

/// 保存されたアイテムを読めなかった。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributeError {
    pub attribute: &'static str,
    pub problem: Problem,
}

impl AttributeError {
    pub fn missing(attribute: &'static str) -> Self {
        Self {
            attribute,
            problem: Problem::Missing,
        }
    }

    pub fn invalid(attribute: &'static str, why: impl fmt::Display) -> Self {
        Self {
            attribute,
            problem: Problem::Invalid(why.to_string()),
        }
    }
}

impl fmt::Display for AttributeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let a = self.attribute;
        match &self.problem {
            Problem::Missing => write!(f, "attribute {a} is missing"),
            Problem::WrongType { expected, found } => {
                write!(f, "attribute {a} must be {expected} but was {found}")
            }
            Problem::Invalid(why) => write!(f, "attribute {a} is invalid: {why}"),
        }
    }
}

impl std::error::Error for AttributeError {}

/// 属性の型の名前（DynamoDB の表記）。
pub fn type_name(v: &AttributeValue) -> &'static str {
    match v {
        AttributeValue::S(_) => "S",
        AttributeValue::N(_) => "N",
        AttributeValue::Bool(_) => "BOOL",
        AttributeValue::Null(_) => "NULL",
        AttributeValue::M(_) => "M",
        AttributeValue::L(_) => "L",
        AttributeValue::Ss(_) => "SS",
        _ => "unknown",
    }
}

/// アイテムを属性ごとに読むヘルパー。`opt_` のついたものは、属性がないか `NULL` なら `None`。
#[derive(Clone, Copy)]
pub struct ItemReader<'a> {
    item: &'a Item,
}

impl<'a> ItemReader<'a> {
    pub fn new(item: &'a Item) -> Self {
        Self { item }
    }

    fn get(&self, name: &'static str) -> Option<&'a AttributeValue> {
        self.item
            .get(name)
            .filter(|v| !matches!(v, AttributeValue::Null(_)))
    }

    fn wrong(name: &'static str, expected: &'static str, v: &AttributeValue) -> AttributeError {
        AttributeError {
            attribute: name,
            problem: Problem::WrongType {
                expected,
                found: type_name(v),
            },
        }
    }

    pub fn opt_string(&self, name: &'static str) -> Result<Option<&'a str>, AttributeError> {
        match self.get(name) {
            None => Ok(None),
            Some(AttributeValue::S(s)) => Ok(Some(s)),
            Some(v) => Err(Self::wrong(name, "S", v)),
        }
    }

    pub fn string(&self, name: &'static str) -> Result<&'a str, AttributeError> {
        self.opt_string(name)?
            .ok_or_else(|| AttributeError::missing(name))
    }

    pub fn opt_number<T: FromStr>(&self, name: &'static str) -> Result<Option<T>, AttributeError> {
        match self.get(name) {
            None => Ok(None),
            Some(AttributeValue::N(n)) => n
                .parse()
                .map(Some)
                .map_err(|_| AttributeError::invalid(name, format!("{n} is out of range"))),
            Some(v) => Err(Self::wrong(name, "N", v)),
        }
    }

    pub fn number<T: FromStr>(&self, name: &'static str) -> Result<T, AttributeError> {
        self.opt_number(name)?
            .ok_or_else(|| AttributeError::missing(name))
    }

    /// 文字列の属性を `FromStr` で読む。ID や列挙に使う。
    pub fn parse<T>(&self, name: &'static str) -> Result<T, AttributeError>
    where
        T: FromStr,
        T::Err: fmt::Display,
    {
        self.string(name)?
            .parse()
            .map_err(|e| AttributeError::invalid(name, e))
    }

    pub fn opt_json<T: DeserializeOwned>(
        &self,
        name: &'static str,
    ) -> Result<Option<T>, AttributeError> {
        let Some(v) = self.get(name) else {
            return Ok(None);
        };
        let json = to_json(v).map_err(|why| AttributeError::invalid(name, why))?;
        serde_json::from_value(json)
            .map(Some)
            .map_err(|e| AttributeError::invalid(name, e))
    }

    /// 入れ子の値を JSON を経由して読む。
    pub fn json<T: DeserializeOwned>(&self, name: &'static str) -> Result<T, AttributeError> {
        self.opt_json(name)?
            .ok_or_else(|| AttributeError::missing(name))
    }
}

/// アイテムを組み立てるヘルパー。`None` の属性は書かない。
#[derive(Debug, Default)]
pub struct ItemBuilder {
    item: Item,
}

impl ItemBuilder {
    pub fn new(key: &Key) -> Self {
        Self {
            item: key.to_item(),
        }
    }

    pub fn s(mut self, name: &str, value: impl Into<String>) -> Self {
        self.item
            .insert(name.into(), AttributeValue::S(value.into()));
        self
    }

    pub fn opt_s(self, name: &str, value: Option<impl Into<String>>) -> Self {
        match value {
            Some(v) => self.s(name, v),
            None => self,
        }
    }

    pub fn n(mut self, name: &str, value: impl fmt::Display) -> Self {
        self.item
            .insert(name.into(), AttributeValue::N(value.to_string()));
        self
    }

    pub fn opt_n(self, name: &str, value: Option<impl fmt::Display>) -> Self {
        match value {
            Some(v) => self.n(name, v),
            None => self,
        }
    }

    /// 入れ子の値を JSON を経由して書く。
    pub fn json<T: Serialize>(mut self, name: &str, value: &T) -> Self {
        let json = serde_json::to_value(value).expect("model must serialize to JSON");
        self.item.insert(name.into(), from_json(&json));
        self
    }

    /// GSI のキーを書く。
    pub fn index(self, index: Index, pk: impl Into<String>, sk: impl Into<String>) -> Self {
        self.s(index.pk_attr, pk).s(index.sk_attr, sk)
    }

    pub fn build(self) -> Item {
        self.item
    }
}

/// JSON を属性値にする。数値は `N`、`null` は `NULL` になる。
pub fn from_json(v: &Value) -> AttributeValue {
    match v {
        Value::Null => AttributeValue::Null(true),
        Value::Bool(b) => AttributeValue::Bool(*b),
        Value::Number(n) => AttributeValue::N(n.to_string()),
        Value::String(s) => AttributeValue::S(s.clone()),
        Value::Array(a) => AttributeValue::L(a.iter().map(from_json).collect()),
        Value::Object(o) => {
            AttributeValue::M(o.iter().map(|(k, v)| (k.clone(), from_json(v))).collect())
        }
    }
}

/// 属性値を JSON に戻す。バイナリと集合は入れ子の値には使わないので、エラーにする。
pub fn to_json(v: &AttributeValue) -> Result<Value, String> {
    Ok(match v {
        AttributeValue::Null(_) => Value::Null,
        AttributeValue::Bool(b) => Value::Bool(*b),
        AttributeValue::N(n) => Value::Number(
            n.parse::<Number>()
                .map_err(|_| format!("{n} is not a JSON number"))?,
        ),
        AttributeValue::S(s) => Value::String(s.clone()),
        AttributeValue::L(l) => Value::Array(l.iter().map(to_json).collect::<Result<_, _>>()?),
        AttributeValue::M(m) => Value::Object(
            m.iter()
                .map(|(k, v)| Ok((k.clone(), to_json(v)?)))
                .collect::<Result<Map<_, _>, String>>()?,
        ),
        other => return Err(format!("{} cannot be read as JSON", type_name(other))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use serde_json::json;

    fn item() -> Item {
        ItemBuilder::new(&Key::new("p", "s"))
            .s("name", "ops")
            .n("count", 42u64)
            .opt_n("missing", None::<u64>)
            .json(
                "nested",
                &json!({ "a": [1, "x", null], "b": { "c": true } }),
            )
            .build()
    }

    #[test]
    fn builder_and_reader_roundtrip() {
        let item = item();
        assert_eq!(item.get("pk"), Some(&AttributeValue::S("p".into())));
        assert!(!item.contains_key("missing"));
        let r = ItemReader::new(&item);
        assert_eq!(r.string("name").unwrap(), "ops");
        assert_eq!(r.number::<u32>("count").unwrap(), 42);
        assert_eq!(r.opt_number::<u64>("missing").unwrap(), None);
    }

    #[test]
    fn reader_reports_missing_and_wrong_type() {
        let item = item();
        let r = ItemReader::new(&item);
        assert_eq!(r.string("nope"), Err(AttributeError::missing("nope")));
        let e = r.number::<u64>("name").unwrap_err();
        assert_eq!(e.to_string(), "attribute name must be N but was S");
        let wrong = Problem::WrongType {
            expected: "S",
            found: "N",
        };
        assert_eq!(r.string("count").unwrap_err().problem, wrong);
    }

    #[test]
    fn json_roundtrip_through_attributes() {
        #[derive(Debug, PartialEq, Serialize, Deserialize)]
        struct Nested {
            a: Vec<Value>,
            b: Map<String, Value>,
        }
        let item = item();
        let nested: Nested = ItemReader::new(&item).json("nested").unwrap();
        assert_eq!(nested.a, vec![json!(1), json!("x"), Value::Null]);
        assert_eq!(nested.b.get("c"), Some(&json!(true)));
        let v = json!({ "x": 1.5, "y": [], "z": -3 });
        assert_eq!(to_json(&from_json(&v)).unwrap(), v);
    }

    #[test]
    fn json_errors_name_the_attribute() {
        let mut item = item();
        item.insert("nested".into(), AttributeValue::Ss(vec!["a".into()]));
        let e = ItemReader::new(&item).json::<Value>("nested").unwrap_err();
        assert_eq!(e.attribute, "nested");
        assert!(e.to_string().contains("SS cannot be read as JSON"));
        let e = ItemReader::new(&item).json::<u32>("name").unwrap_err();
        assert!(matches!(e.problem, Problem::Invalid(_)));
    }
}
