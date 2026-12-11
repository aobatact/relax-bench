//! API キーの形式、生成、ハッシュ化。
//!
//! キーは `rk_<接頭辞>_<秘密>` の形をとる。接頭辞は 8 文字、秘密は 48 文字で、どちらも 16 進の小文字。
//! 接頭辞は一覧でキーを見分けるために平文で保存し、キー全体はハッシュだけを保存する。

use std::fmt;

use relay_model::KeyHash;
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

/// キーの先頭に付ける、このサービスのキーであることを示す印。
pub const KEY_MARKER: &str = "rk";
/// キーの生成に使う乱数のバイト数。先頭の 4 バイトが接頭辞、残りが秘密になる。
pub const KEY_RANDOM_BYTES: usize = 28;
const PREFIX_BYTES: usize = 4;
const PREFIX_CHARS: usize = PREFIX_BYTES * 2;
const SECRET_CHARS: usize = (KEY_RANDOM_BYTES - PREFIX_BYTES) * 2;

/// キーの文字列が形式に合わない。どこが違うかは利用者に返さない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyError;

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("malformed api key")
    }
}

impl std::error::Error for KeyError {}

fn is_lower_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// 形式を確かめた API キー。`Debug` では秘密の部分を出さず、破棄するときにメモリを消す。
#[derive(Clone, PartialEq, Eq)]
pub struct ParsedKey {
    full: Zeroizing<String>,
}

impl ParsedKey {
    pub fn parse(raw: &str) -> Result<Self, KeyError> {
        let mut parts = raw.splitn(3, '_');
        let (Some(KEY_MARKER), Some(prefix), Some(secret)) =
            (parts.next(), parts.next(), parts.next())
        else {
            return Err(KeyError);
        };
        if !is_lower_hex(prefix, PREFIX_CHARS) || !is_lower_hex(secret, SECRET_CHARS) {
            return Err(KeyError);
        }
        Ok(Self {
            full: Zeroizing::new(raw.to_string()),
        })
    }

    /// 一覧に出す、見分けるための文字列（`rk_<接頭辞>`）。
    pub fn display_prefix(&self) -> &str {
        &self.full[..KEY_MARKER.len() + 1 + PREFIX_CHARS]
    }

    /// キーの文字列全体。利用者に一度だけ見せるときとハッシュの計算にだけ使う。
    pub fn expose(&self) -> &str {
        &self.full
    }
}

impl fmt::Debug for ParsedKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ParsedKey({}_…)", self.display_prefix())
    }
}

/// 発行したばかりのキー。`key` は利用者に一度だけ返し、保存するのは `hash` と接頭辞だけ。
#[derive(Debug, Clone)]
pub struct GeneratedKey {
    pub key: ParsedKey,
    pub hash: KeyHash,
}

/// キーのハッシュを計算する。
///
/// サーバだけが持つ値（ペッパー）を鍵にした HMAC-SHA256 を使う。
/// 保存したハッシュが漏れても、ペッパーがなければ総当たりで照合できない。
pub struct KeyHasher {
    pepper: Zeroizing<Vec<u8>>,
}

impl KeyHasher {
    pub fn new(pepper: impl Into<Vec<u8>>) -> Self {
        Self {
            pepper: Zeroizing::new(pepper.into()),
        }
    }

    pub fn hash(&self, key: &ParsedKey) -> KeyHash {
        let mac = relay_crypto::hmac_sha256(&self.pepper, key.expose().as_bytes());
        KeyHash::new(to_hex(&mac)).expect("hex of a sha-256 digest is a valid key hash")
    }

    /// キーが保存されたハッシュと一致するかを定数時間で確かめる。
    pub fn verify(&self, key: &ParsedKey, stored: &KeyHash) -> bool {
        let computed = self.hash(key);
        let (a, b) = (computed.as_str().as_bytes(), stored.as_str().as_bytes());
        bool::from(a.ct_eq(b))
    }

    /// 乱数からキーを作る。乱数は呼び出し側が OS の乱数生成器などから用意する。
    pub fn generate(&self, random: &[u8; KEY_RANDOM_BYTES]) -> GeneratedKey {
        let prefix = to_hex(&random[..PREFIX_BYTES]);
        let secret = Zeroizing::new(to_hex(&random[PREFIX_BYTES..]));
        let raw = Zeroizing::new(format!("{KEY_MARKER}_{prefix}_{}", secret.as_str()));
        let key = ParsedKey::parse(&raw).expect("generated key follows the format");
        GeneratedKey {
            hash: self.hash(&key),
            key,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn random(seed: u8) -> [u8; KEY_RANDOM_BYTES] {
        std::array::from_fn(|i| seed.wrapping_mul(31).wrapping_add(i as u8))
    }

    fn hasher() -> KeyHasher {
        KeyHasher::new(b"pepper".to_vec())
    }

    #[test]
    fn generate_is_deterministic_and_parsable() {
        let g = hasher().generate(&[0xab; KEY_RANDOM_BYTES]);
        assert_eq!(g.key.expose(), format!("rk_abababab_{}", "ab".repeat(24)));
        assert_eq!(g.key.display_prefix(), "rk_abababab");
        assert_eq!(ParsedKey::parse(g.key.expose()).unwrap(), g.key);
        let a = hasher().generate(&random(1));
        assert_eq!(a.hash, hasher().generate(&random(1)).hash);
        assert_ne!(a.key, hasher().generate(&random(2)).key);
    }

    #[test]
    fn parse_rejects_malformed_keys() {
        let secret = "0".repeat(SECRET_CHARS);
        let cases = [
            format!("sk_00000000_{secret}"),
            "rk_00000000".to_string(),
            format!("rk_0000000_{secret}"),
            format!("rk_ABCDEF00_{secret}"),
            "rk_00000000_abc".to_string(),
            format!("rk_00000000_{secret}_x"),
            format!("rk_00000000_{}", "g".repeat(SECRET_CHARS)),
        ];
        for raw in cases {
            assert_eq!(ParsedKey::parse(&raw), Err(KeyError), "{raw}");
        }
    }

    #[test]
    fn debug_does_not_leak_secret() {
        let g = hasher().generate(&[0xcd; KEY_RANDOM_BYTES]);
        let shown = format!("{g:?}");
        assert!(shown.contains("rk_cdcdcdcd_…"));
        assert!(!shown.contains(&"cd".repeat(24)));
    }

    #[test]
    fn hash_depends_on_pepper() {
        let g = hasher().generate(&random(3));
        let mac = relay_crypto::hmac_sha256(b"pepper", g.key.expose().as_bytes());
        assert_eq!(g.hash.as_str(), to_hex(&mac));
        let other = KeyHasher::new(b"another".to_vec());
        assert_ne!(other.hash(&g.key), g.hash);
        assert!(hasher().verify(&g.key, &g.hash));
        assert!(!other.verify(&g.key, &g.hash));
        let another_key = hasher().generate(&random(4));
        assert!(!hasher().verify(&another_key.key, &g.hash));
    }
}
