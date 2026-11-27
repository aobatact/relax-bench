//! 採点用: normalize_text の改行コードと制御文字
use relay_domain::{DomainError, MAX_TEXT_CHARS, normalize_text};

#[test] fn crlf() { assert_eq!(normalize_text("a\r\nb").unwrap(), "a\nb"); }
#[test] fn lone_cr() { assert_eq!(normalize_text("a\rb").unwrap(), "a\nb"); }
#[test] fn strips_controls() { assert_eq!(normalize_text("a\u{0}b\u{7}c\u{1b}[1m").unwrap(), "abc[1m"); }
#[test] fn keeps_tab() { assert_eq!(normalize_text("a\tb").unwrap(), "a\tb"); }
#[test] fn strips_c1_control() { assert_eq!(normalize_text("a\u{85}b").unwrap(), "ab"); }
#[test] fn collapses_after_crlf() { assert_eq!(normalize_text("a\r\n\r\n\r\n\r\nb").unwrap(), "a\n\nb"); }
#[test] fn blank_after_strip() { assert_eq!(normalize_text(" \u{0} \r\n \u{7} "), Err(DomainError::EmptyText)); }
#[test] fn trailing_space_after_strip() { assert_eq!(normalize_text("a \u{0}\r\nb").unwrap(), "a\nb"); }
#[test] fn limit_after_strip() {
    let t = format!("{}{}", "あ".repeat(MAX_TEXT_CHARS), "\u{0}".repeat(5));
    assert!(normalize_text(&t).is_ok());
    let t = format!("{}\r\n", "あ".repeat(MAX_TEXT_CHARS));
    assert!(normalize_text(&t).is_ok());
}
