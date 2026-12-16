//! 採点用（Claude Code には見せない）: 切り詰めが止まらずに終わること。
use std::sync::mpsc;
use std::time::Duration;

use relay_domain::{ChannelId, Notice, NoticeId, NoticeKind, UserId};
use relay_template::{ChannelInfo, Context, Escape, MessageTemplate, RenderOptions, Target, Template};

/// 別スレッドで動かし、5 秒で終わらなければ失敗にする。
fn within_5s<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(Duration::from_secs(5)).expect("did not finish within 5 seconds (hang?)")
}

fn render(src: &str, text: &str) -> String {
    let (src, text) = (src.to_string(), text.to_string());
    within_5s(move || {
        let mut ctx = Context::new();
        ctx.insert("text", text).unwrap();
        Template::parse(src, Escape::Plain).unwrap().render(&ctx, &RenderOptions::default()).unwrap()
    })
}

#[test]
fn hidden_truncate_japanese_with_late_space() {
    let text = format!("{} web-01 で発生", "ディスク使用率がしきい値を超えました".repeat(3));
    let out = render("{{ text | truncate(20) }}", &text);
    assert!(out.chars().count() <= 20, "{out}");
    assert!(out.ends_with('…'), "{out}");
    assert!(out.starts_with("ディスク使用率"), "{out}");
}

#[test]
fn hidden_truncate_long_first_word() {
    let out = render("{{ text | truncate(8) }}", "abcdefghijkl mnop");
    assert!(out.chars().count() <= 8, "{out}");
    assert!(out.ends_with('…'), "{out}");
    assert!(out.starts_with("abc"), "{out}");
}

#[test]
fn hidden_truncate_still_keeps_words() {
    assert_eq!(render("{{ text | truncate(12) }}", "disk usage is high"), "disk usage…");
}

#[test]
fn hidden_email_subject_for_long_japanese_notice() {
    let subject = within_5s(|| {
        let notice = Notice {
            id: NoticeId::new("n_1").unwrap(),
            channel_id: ChannelId::new("c_ops").unwrap(),
            sender: UserId::new("u_a").unwrap(),
            kind: NoticeKind::Text,
            text: format!("{}（ホスト web-01 / db-02）", "本番環境のデータベースで接続数の上限に近づいています。".repeat(3)),
            sent_at: 1_700_000_000_000,
        };
        let channel = ChannelInfo::new(ChannelId::new("c_ops").unwrap(), Target::Email);
        let ctx = Context::for_notice(&notice, &channel);
        MessageTemplate::default_for(Target::Email).render(&ctx, &RenderOptions::default()).unwrap().subject.unwrap()
    });
    assert!(subject.ends_with('…'), "{subject}");
    assert!(subject.contains("本番環境"), "{subject}");
}
