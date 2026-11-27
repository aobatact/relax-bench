//! 一覧 API のページング用カーソル。`<sent_at>.<notice id>` を 16 進で表す。

use crate::{DomainError, NoticeId};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    pub sent_at: u64,
    pub notice_id: NoticeId,
}

impl Cursor {
    pub fn encode(&self) -> String {
        let raw = format!("{}.{}", self.sent_at, self.notice_id);
        raw.bytes().map(|b| format!("{b:02x}")).collect()
    }

    pub fn decode(s: &str) -> Result<Self, DomainError> {
        let invalid = || DomainError::InvalidCursor(s.to_string());
        if s.is_empty() || s.len() % 2 != 0 {
            return Err(invalid());
        }
        let bytes = (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| invalid())?;
        let raw = String::from_utf8(bytes).map_err(|_| invalid())?;
        let (ts, id) = raw.split_once('.').ok_or_else(invalid)?;
        Ok(Self {
            sent_at: ts.parse().map_err(|_| invalid())?,
            notice_id: NoticeId::new(id).map_err(|_| invalid())?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cursor() -> Cursor {
        Cursor {
            sent_at: 1_700_000_000_000,
            notice_id: NoticeId::new("n_abc").unwrap(),
        }
    }

    #[test]
    fn roundtrip() {
        let c = cursor();
        assert_eq!(Cursor::decode(&c.encode()).unwrap(), c);
    }

    #[test]
    fn encoded_is_hex() {
        assert!(cursor().encode().bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn rejects_odd_length() {
        assert!(Cursor::decode("abc").is_err());
    }

    #[test]
    fn rejects_non_hex() {
        assert!(Cursor::decode("zz").is_err());
    }

    #[test]
    fn rejects_missing_separator() {
        let s: String = "123".bytes().map(|b| format!("{b:02x}")).collect();
        assert!(Cursor::decode(&s).is_err());
    }

    #[test]
    fn rejects_bad_notice_id() {
        let s: String = "1.x_1".bytes().map(|b| format!("{b:02x}")).collect();
        assert_eq!(Cursor::decode(&s), Err(DomainError::InvalidCursor(s)));
    }
}
