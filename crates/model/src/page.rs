//! 一覧 API のページング。
//!
//! カーソルはクライアントから見て不透明な文字列で、中身はリポジトリが決めたキー（たとえば
//! DynamoDB の `LastEvaluatedKey` を文字列にしたもの）を JSON にして base64url で包んだもの。

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::validation::{ErrorCode, Invalid, ValidationErrors, Validator, in_range};

/// カーソルの長さの上限。これより長いものは読まずに捨てる。
const MAX_CURSOR_LEN: usize = 2048;

/// 次のページを取るための不透明なカーソル。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PageCursor(String);

impl PageCursor {
    /// キーをカーソルにする。
    pub fn encode<K: Serialize>(key: &K) -> Self {
        let json = serde_json::to_vec(key).expect("page key must serialize to JSON");
        Self(URL_SAFE_NO_PAD.encode(json))
    }

    /// カーソルからキーを読む。形が合わなければ検証エラー（フィールドは `cursor`）。
    pub fn decode<K: DeserializeOwned>(&self) -> Result<K, Invalid> {
        let invalid = || Invalid::new(ErrorCode::InvalidFormat, "cursor is malformed");
        if self.0.is_empty() || self.0.len() > MAX_CURSOR_LEN {
            return Err(invalid());
        }
        let bytes = URL_SAFE_NO_PAD.decode(&self.0).map_err(|_| invalid())?;
        serde_json::from_slice(&bytes).map_err(|_| invalid())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for PageCursor {
    fn from(s: String) -> Self {
        Self(s)
    }
}

/// 一覧の要求。クエリ文字列の `cursor` と `limit` をそのまま受ける。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<PageCursor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

impl PageRequest {
    pub const DEFAULT_LIMIT: u32 = 50;
    pub const MAX_LIMIT: u32 = 200;

    /// 最初のページ。
    pub fn first(limit: u32) -> Self {
        Self {
            cursor: None,
            limit: Some(limit),
        }
    }

    /// 次のページの要求。
    pub fn next(&self, cursor: PageCursor) -> Self {
        Self {
            cursor: Some(cursor),
            limit: self.limit,
        }
    }

    /// 実際に使う件数。指定がなければ既定値、上限を超えていれば上限に丸める。
    pub fn limit(&self) -> u32 {
        self.limit
            .unwrap_or(Self::DEFAULT_LIMIT)
            .clamp(1, Self::MAX_LIMIT)
    }

    /// 件数とカーソルを検証し、カーソルをキーとして読む。
    pub fn validate<K: DeserializeOwned>(&self) -> Result<Option<K>, ValidationErrors> {
        let mut v = Validator::new();
        if let Some(limit) = self.limit {
            v.check("limit", in_range(limit, 1, Self::MAX_LIMIT));
        }
        let key = match &self.cursor {
            Some(c) => v.check("cursor", c.decode::<K>()),
            None => None,
        };
        v.finish()?;
        Ok(key)
    }
}

/// 一覧の 1 ページ。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<PageCursor>,
}

impl<T> Page<T> {
    /// 最後のページ。
    pub fn last(items: Vec<T>) -> Self {
        Self {
            items,
            next_cursor: None,
        }
    }

    /// `limit + 1` 件まで読んだ結果からページを作る。
    ///
    /// `limit` を超えた分があれば切り捨て、残した最後の要素のキーから次のカーソルを作る。
    pub fn from_overfetch<K: Serialize>(
        mut items: Vec<T>,
        limit: u32,
        key_of: impl Fn(&T) -> K,
    ) -> Self {
        let limit = limit as usize;
        if items.len() <= limit {
            return Self::last(items);
        }
        items.truncate(limit);
        let next_cursor = items.last().map(|last| PageCursor::encode(&key_of(last)));
        Self { items, next_cursor }
    }

    pub fn has_more(&self) -> bool {
        self.next_cursor.is_some()
    }

    pub fn map<U>(self, f: impl FnMut(T) -> U) -> Page<U> {
        Page {
            items: self.items.into_iter().map(f).collect(),
            next_cursor: self.next_cursor,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Key {
        pk: String,
        sk: String,
    }

    fn key() -> Key {
        Key {
            pk: "tenant#t_1".into(),
            sk: "chan#c_ops".into(),
        }
    }

    #[test]
    fn cursor_roundtrip() {
        let c = PageCursor::encode(&key());
        assert!(!c.as_str().contains('{'));
        assert_eq!(c.decode::<Key>().unwrap(), key());
    }

    #[test]
    fn cursor_rejects_garbage() {
        assert!(PageCursor::from("!!!".to_string()).decode::<Key>().is_err());
        assert!(PageCursor::from(String::new()).decode::<Key>().is_err());
        let other = PageCursor::encode(&BTreeMap::from([("x", 1)]));
        assert!(other.decode::<Key>().is_err());
    }

    #[test]
    fn limit_defaults_and_clamps() {
        assert_eq!(PageRequest::default().limit(), PageRequest::DEFAULT_LIMIT);
        assert_eq!(PageRequest::first(0).limit(), 1);
        assert_eq!(PageRequest::first(1000).limit(), PageRequest::MAX_LIMIT);
        assert_eq!(PageRequest::first(20).limit(), 20);
    }

    #[test]
    fn validate_reports_limit_and_cursor() {
        let req = PageRequest {
            cursor: Some(PageCursor::from("%%".to_string())),
            limit: Some(0),
        };
        let errs = req.validate::<Key>().unwrap_err();
        assert!(errs.has("limit", ErrorCode::OutOfRange));
        assert!(errs.has("cursor", ErrorCode::InvalidFormat));
    }

    #[test]
    fn validate_returns_key() {
        let req = PageRequest::first(10).next(PageCursor::encode(&key()));
        assert_eq!(req.validate::<Key>().unwrap(), Some(key()));
        assert_eq!(PageRequest::default().validate::<Key>().unwrap(), None);
    }

    #[test]
    fn request_from_query_json() {
        let req: PageRequest = serde_json::from_str(r#"{"limit":5}"#).unwrap();
        assert_eq!(req, PageRequest::first(5));
    }

    #[test]
    fn page_from_overfetch() {
        let page = Page::from_overfetch(vec![1, 2, 3], 2, |n| *n);
        assert_eq!(page.items, [1, 2]);
        assert!(page.has_more());
        assert_eq!(page.next_cursor.unwrap().decode::<i32>().unwrap(), 2);

        let page = Page::from_overfetch(vec![1, 2], 2, |n| *n);
        assert!(!page.has_more());
    }

    #[test]
    fn page_map_keeps_cursor() {
        let page = Page::from_overfetch(vec![1, 2, 3], 1, |n| *n).map(|n| n.to_string());
        assert_eq!(page.items, ["1"]);
        assert!(page.has_more());
        let json = serde_json::to_value(Page::last(vec![1])).unwrap();
        assert_eq!(json, serde_json::json!({ "items": [1] }));
    }
}
