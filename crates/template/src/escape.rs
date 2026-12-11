//! 出力の種類ごとのエスケープ。`{{ ... }}` で出す値に当てる。テンプレートの地の文には当てない。

use serde::{Deserialize, Serialize};

/// 出力の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Escape {
    /// プレーンテキスト。改行とタブ以外の制御文字を落とす。
    Plain,
    /// HTML（メールの本文）。
    Html,
    /// JSON の文字列リテラルの中身（Webhook）。前後の `"` は付けない。
    JsonString,
    /// チャットのマークダウン。書式に使われる記号をバックスラッシュで打ち消す。
    Markdown,
}

/// チャットのマークダウンで意味を持つ記号。
const MARKDOWN_SPECIAL: &[char] = &[
    '\\', '*', '_', '~', '`', '|', '>', '#', '[', ']', '(', ')', '!', '<',
];

impl Escape {
    /// `s` をエスケープして `out` に足す。
    pub fn escape_into(self, s: &str, out: &mut String) {
        match self {
            Self::Plain => {
                out.extend(s.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')));
            }
            Self::Html => {
                for c in s.chars() {
                    match c {
                        '&' => out.push_str("&amp;"),
                        '<' => out.push_str("&lt;"),
                        '>' => out.push_str("&gt;"),
                        '"' => out.push_str("&quot;"),
                        '\'' => out.push_str("&#39;"),
                        _ => out.push(c),
                    }
                }
            }
            Self::JsonString => {
                for c in s.chars() {
                    match c {
                        '"' => out.push_str("\\\""),
                        '\\' => out.push_str("\\\\"),
                        '\n' => out.push_str("\\n"),
                        '\r' => out.push_str("\\r"),
                        '\t' => out.push_str("\\t"),
                        '\u{08}' => out.push_str("\\b"),
                        '\u{0c}' => out.push_str("\\f"),
                        // 行区切りと段落区切りは、JSON を JavaScript に埋め込むときに壊れるので打ち消す
                        c if c.is_control() || c == '\u{2028}' || c == '\u{2029}' => {
                            out.push_str(&format!("\\u{:04x}", c as u32));
                        }
                        _ => out.push(c),
                    }
                }
            }
            Self::Markdown => {
                for c in s.chars() {
                    if MARKDOWN_SPECIAL.contains(&c) {
                        out.push('\\');
                    }
                    out.push(c);
                    // メンションで全員に通知が飛ばないよう、`@` の直後に幅のない空白を入れる
                    if c == '@' {
                        out.push('\u{200b}');
                    }
                }
            }
        }
    }

    pub fn escape(self, s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        self.escape_into(s, &mut out);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_drops_control_chars() {
        assert_eq!(Escape::Plain.escape("a\u{07}b\r\nc\td"), "ab\nc\td");
        assert_eq!(Escape::Plain.escape("<b>&"), "<b>&");
    }

    #[test]
    fn html_escapes_markup() {
        assert_eq!(
            Escape::Html.escape(r#"<a href="x">Tom & 'Jerry'</a>"#),
            "&lt;a href=&quot;x&quot;&gt;Tom &amp; &#39;Jerry&#39;&lt;/a&gt;"
        );
        assert_eq!(Escape::Html.escape("日本語"), "日本語");
    }

    #[test]
    fn json_string_escapes_and_roundtrips() {
        let raw = "quote \" back \\ nl \n tab \t bell \u{07} ls \u{2028} 日本";
        let escaped = Escape::JsonString.escape(raw);
        assert!(escaped.contains("\\u0007"));
        assert!(escaped.contains("\\u2028"));
        let back: String = serde_json::from_str(&format!("\"{escaped}\"")).unwrap();
        assert_eq!(back, raw);
    }

    #[test]
    fn markdown_escapes_formatting() {
        assert_eq!(Escape::Markdown.escape("*bold* _it_ `code`"), r"\*bold\* \_it\_ \`code\`");
        assert_eq!(Escape::Markdown.escape("[x](y)"), r"\[x\]\(y\)");
        assert_eq!(Escape::Markdown.escape("> quote"), r"\> quote");
    }

    #[test]
    fn markdown_breaks_mentions() {
        assert_eq!(Escape::Markdown.escape("@here"), "@\u{200b}here");
    }

    #[test]
    fn escape_into_appends() {
        let mut out = String::from("x=");
        Escape::Html.escape_into("<", &mut out);
        assert_eq!(out, "x=&lt;");
    }

    #[test]
    fn serde_names() {
        assert_eq!(serde_json::to_value(Escape::JsonString).unwrap(), "json_string");
    }
}
