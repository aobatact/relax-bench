//! Webhook の署名検証と、API トークンのハッシュ化。

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

const BLOCK: usize = 64;

/// HMAC-SHA256。
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k = Zeroizing::new([0u8; BLOCK]);
    if key.len() > BLOCK {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = Zeroizing::new([0x36u8; BLOCK]);
    let mut opad = Zeroizing::new([0x5cu8; BLOCK]);
    for i in 0..BLOCK {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let inner = Sha256::new().chain_update(&*ipad).chain_update(data).finalize();
    Sha256::new()
        .chain_update(&*opad)
        .chain_update(inner)
        .finalize()
        .into()
}

/// Webhook の署名ヘッダの値（`sha256=<base64>`）を作る。
pub fn sign(secret: &[u8], body: &[u8]) -> String {
    format!("sha256={}", STANDARD.encode(hmac_sha256(secret, body)))
}

#[derive(Debug, PartialEq, Eq)]
pub enum SignatureError {
    MissingPrefix,
    BadEncoding,
    Mismatch,
}

/// 署名ヘッダを定数時間で検証する。
pub fn verify(secret: &[u8], body: &[u8], header: &str) -> Result<(), SignatureError> {
    let encoded = header
        .strip_prefix("sha256=")
        .ok_or(SignatureError::MissingPrefix)?;
    let given = STANDARD
        .decode(encoded)
        .map_err(|_| SignatureError::BadEncoding)?;
    let expected = hmac_sha256(secret, body);
    if given.len() == expected.len() && bool::from(given.ct_eq(&expected)) {
        Ok(())
    } else {
        Err(SignatureError::Mismatch)
    }
}

/// 保存用に API トークンをハッシュ化する。送信者 ID をソルトに使う。
pub fn hash_token(sender: &relay_domain::UserId, token: &str) -> String {
    let digest = Sha256::new()
        .chain_update(sender.as_str())
        .chain_update([0u8])
        .chain_update(token)
        .finalize();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use relay_domain::UserId;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|b| format!("{b:02x}")).collect()
    }

    // RFC 4231 test case 2
    #[test]
    fn hmac_rfc4231_case2() {
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    // RFC 4231 test case 6（ブロック長より長い鍵）
    #[test]
    fn hmac_rfc4231_case6_long_key() {
        let key = [0xaau8; 131];
        assert_eq!(
            hex(&hmac_sha256(
                &key,
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn sign_then_verify() {
        let h = sign(b"secret", b"{\"a\":1}");
        assert!(h.starts_with("sha256="));
        assert_eq!(verify(b"secret", b"{\"a\":1}", &h), Ok(()));
    }

    #[test]
    fn verify_rejects_tampered_body() {
        let h = sign(b"secret", b"body");
        assert_eq!(verify(b"secret", b"body!", &h), Err(SignatureError::Mismatch));
    }

    #[test]
    fn verify_rejects_wrong_secret() {
        let h = sign(b"secret", b"body");
        assert_eq!(verify(b"other", b"body", &h), Err(SignatureError::Mismatch));
    }

    #[test]
    fn verify_rejects_missing_prefix() {
        assert_eq!(
            verify(b"s", b"b", "abcd"),
            Err(SignatureError::MissingPrefix)
        );
    }

    #[test]
    fn verify_rejects_bad_base64() {
        assert_eq!(
            verify(b"s", b"b", "sha256=!!!"),
            Err(SignatureError::BadEncoding)
        );
    }

    #[test]
    fn verify_rejects_short_signature() {
        assert_eq!(
            verify(b"s", b"b", "sha256=AAAA"),
            Err(SignatureError::Mismatch)
        );
    }

    #[test]
    fn token_hash_depends_on_sender() {
        let a = UserId::new("u_a").unwrap();
        let b = UserId::new("u_b").unwrap();
        assert_ne!(hash_token(&a, "t"), hash_token(&b, "t"));
        assert_eq!(hash_token(&a, "t"), hash_token(&a, "t"));
        assert_eq!(hash_token(&a, "t").len(), 64);
    }
}
