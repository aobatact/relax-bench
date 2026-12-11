//! テスト用のモデル。
//!
//! どれも少ない引数で、検証済みの正しいモデルを返す。細かく変えたいときは構造体の更新構文
//! （`Notice { text: "x".into(), ..notice() }`）か、フィールドへの代入で変える。
//!
//! 主役の ID は [`fresh_id`] で新しく振り、参照先の ID は決まった値（[`TENANT`]、[`CHANNEL`]、
//! [`USER`]）にする。だから、別々に作ったフィクスチャどうしが同じテナントとチャンネルでつながる。
//! 時刻はすべて [`FIXED_NOW`]。

use std::collections::BTreeSet;

use relay_auth::{KEY_RANDOM_BYTES, KeyHasher};
use relay_domain::{Notice, NoticeKind};
use relay_model::{
    ApiKey, AttemptOutcome, Channel, ChannelName, ChatRoom, Delivery, Destination, DestinationKind,
    EmailAddress, NewApiKey, NewChannel, NewSubscription, NewTemplate, NewTenant, Plan,
    RetryPolicy, Scope, SigningSecret, Subscription, Template, TemplateContent, Tenant,
    WebhookUrl,
};

use crate::clock::FIXED_NOW;
use crate::ids::{fresh_id, id, next_seq};

/// 参照先の既定のテナント。
pub const TENANT: &str = "t_main";
/// 参照先の既定のチャンネル。
pub const CHANNEL: &str = "c_ops";
/// 参照先の既定のユーザー（送信者、作成者、購読者）。
pub const USER: &str = "u_alice";
/// API キーのハッシュに使う、テストのペッパー。`relay_auth::KeyHasher::new` に渡す。
pub const TEST_KEY_PEPPER: &[u8] = b"test-key-pepper";
/// Webhook の配信先の既定の共有シークレット（32 文字以上）。
pub const TEST_SIGNING_SECRET: &str = "whsec-test-0123456789abcdefghijklmnop";

/// [`CHANNEL`] への、[`USER`] からのテキストの通知。
pub fn notice() -> Notice {
    notice_with(NoticeKind::Text, "hello")
}

pub fn notice_with(kind: NoticeKind, text: &str) -> Notice {
    Notice {
        id: fresh_id(),
        channel_id: id(CHANNEL),
        sender: id(USER),
        kind,
        text: text.into(),
        sent_at: FIXED_NOW,
    }
}

/// 有効な Standard のテナント。
pub fn tenant() -> Tenant {
    let input = NewTenant {
        name: "Test Tenant".into(),
        plan: Plan::Standard,
    };
    Tenant::new(fresh_id(), input, FIXED_NOW)
}

/// [`TENANT`] の API キーの記録と、キーそのもの（`rk_<接頭辞>_<秘密>`）。
///
/// ハッシュは [`TEST_KEY_PEPPER`] の `relay_auth::KeyHasher` で計算する。乱数の代わりに連番から
/// キーを作るので、呼ぶたびに接頭辞もハッシュも変わる。
pub fn api_key(scopes: &[Scope]) -> (ApiKey, String) {
    let seq = next_seq();
    let mut random = [0u8; KEY_RANDOM_BYTES];
    random[..4].copy_from_slice(&(seq as u32).to_be_bytes());
    random[4..12].copy_from_slice(&seq.to_le_bytes());
    let generated = KeyHasher::new(TEST_KEY_PEPPER).generate(&random);
    let input = NewApiKey {
        name: "test key".into(),
        scopes: scopes.iter().copied().collect::<BTreeSet<_>>(),
        expires_at: None,
    };
    let key = ApiKey::issue(
        fresh_id(),
        id(TENANT),
        input,
        generated.hash,
        generated.key.display_prefix(),
        id(USER),
        FIXED_NOW,
    );
    (key, generated.key.expose().to_string())
}

/// [`TENANT`] の公開チャンネル。名前は `ops-<連番>`。
pub fn channel() -> Channel {
    let input = NewChannel {
        name: ChannelName::new(format!("ops-{}", next_seq())).expect("valid test channel name"),
        description: None,
        kind: Default::default(),
        settings: Default::default(),
    };
    Channel::new(fresh_id(), id(TENANT), input, id(USER), FIXED_NOW)
}

/// 配信先を決めて、[`CHANNEL`] を [`USER`] が購読する。フィルタはなし。
pub fn subscription(destination: Destination) -> Subscription {
    let input = NewSubscription {
        channel_id: id(CHANNEL),
        subscriber: id(USER),
        destination,
        filter: Default::default(),
    };
    Subscription::new(fresh_id(), id(TENANT), input, FIXED_NOW)
}

/// `url` へ [`TEST_SIGNING_SECRET`] で署名して送る購読。
pub fn webhook_subscription(url: &str) -> Subscription {
    subscription(Destination::Webhook {
        url: WebhookUrl::new(url).expect("valid test webhook url"),
        secret: SigningSecret::new(TEST_SIGNING_SECRET).expect("valid test secret"),
    })
}

pub fn email_subscription() -> Subscription {
    let address = EmailAddress::new("alice@example.com").expect("valid test address");
    subscription(Destination::Email { address })
}

pub fn chat_subscription() -> Subscription {
    let room = ChatRoom::new("team/ops").expect("valid test room");
    subscription(Destination::Chat { room })
}

/// `kind` の配信先向けの、最初の版のテンプレート。メールなら件名もつける。
pub fn template(kind: DestinationKind) -> Template {
    let subject = (kind == DestinationKind::Email).then(|| "[{{channel.name}}] new notice".into());
    let input = NewTemplate {
        name: format!("default-{}", next_seq()),
        destination_kind: kind,
        content: TemplateContent {
            subject,
            body: "{{sender}}: {{notice.text}}".into(),
        },
    };
    Template::create(fresh_id(), id(TENANT), input, id(USER), FIXED_NOW)
}

/// `subscription` へ `notice` を届ける、送る前の配信。
pub fn delivery(subscription: &Subscription, notice: &Notice) -> Delivery {
    Delivery::for_notice(fresh_id(), subscription, notice, None, FIXED_NOW)
}

/// 配信の試行を 1 回、送ってよい時刻に始めて 100 ミリ秒で終えたことにする。
///
/// モデルのメソッドで状態を進めるので、遷移の規則に合った配信になる。
pub fn record_attempt(d: &mut Delivery, outcome: AttemptOutcome) {
    let start = d.next_attempt_at.unwrap_or(d.updated_at);
    d.begin_attempt(start).expect("delivery is sendable");
    let policy = RetryPolicy::default();
    let result = d.finish_attempt(start, 100, outcome, &policy, start + 100);
    result.expect("attempt is in progress");
}

/// 503 で失敗した試行を `n` 回記録する。既定の再試行の方針の上限に達すればデッドレターになる。
pub fn fail_attempts(d: &mut Delivery, n: usize) {
    let unavailable = AttemptOutcome::HttpError {
        status: 503,
        retry_after_ms: None,
    };
    for _ in 0..n {
        record_attempt(d, unavailable.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use relay_model::{ApiKeyStatus, DeliveryStatus, FilterDecision, TemplateVariable};

    #[test]
    fn fixtures_link_by_default_ids() {
        let n = notice();
        let s = chat_subscription();
        let d = delivery(&s, &n);
        assert_eq!(s.channel_id, n.channel_id);
        assert_eq!(d.tenant_id.as_str(), TENANT);
        assert_eq!(channel().tenant_id, s.tenant_id);
        assert_eq!(s.evaluate(&n, FIXED_NOW), FilterDecision::Deliver);
        assert_ne!(notice().id, n.id);
        assert_ne!(channel().name, channel().name);
    }

    #[test]
    fn api_key_hash_matches_token() {
        let (key, token) = api_key(&[Scope::Admin]);
        let parsed = relay_auth::ParsedKey::parse(&token).unwrap();
        assert!(KeyHasher::new(TEST_KEY_PEPPER).verify(&parsed, &key.key_hash));
        assert_eq!(parsed.display_prefix(), key.display_prefix);
        assert_ne!(api_key(&[]).0.display_prefix, key.display_prefix);
        assert!(key.allows(Scope::AuditRead));
        assert_eq!(key.status(FIXED_NOW), ApiKeyStatus::Active);
    }

    #[test]
    fn subscriptions_for_each_destination() {
        let s = webhook_subscription("https://hooks.example.com/x");
        assert_eq!(s.destination.kind(), DestinationKind::Webhook);
        assert_eq!(
            email_subscription().destination.kind(),
            DestinationKind::Email
        );
        assert_eq!(
            chat_subscription().destination.kind(),
            DestinationKind::Chat
        );
    }

    #[test]
    fn templates_are_valid_per_kind() {
        let email = template(DestinationKind::Email);
        assert!(email.variables().contains(&TemplateVariable::ChannelName));
        let webhook = template(DestinationKind::Webhook);
        assert_eq!(webhook.content.subject, None);
        assert_eq!(
            webhook.variables(),
            [TemplateVariable::Sender, TemplateVariable::NoticeText]
        );
    }

    #[test]
    fn delivery_attempts_move_the_state() {
        let mut d = delivery(&email_subscription(), &notice());
        assert!(d.is_due(FIXED_NOW));
        fail_attempts(&mut d, 2);
        assert_eq!(
            (d.status, d.attempts.len()),
            (DeliveryStatus::RetryWaiting, 2)
        );
        record_attempt(&mut d, AttemptOutcome::Success { status: 200 });
        assert_eq!(d.status, DeliveryStatus::Succeeded);

        let mut d = delivery(&email_subscription(), &notice());
        fail_attempts(&mut d, RetryPolicy::default().max_attempts as usize);
        assert_eq!(d.status, DeliveryStatus::DeadLetter);
    }
}
