//! テンプレートのリポジトリ。版ごとに 1 件のアイテムにし、古い版も残す。

use relay_model::{Page, PageRequest, Template, TemplateContent, TemplateId, TenantId};

use crate::attr::{AttributeError, FromItem, Item, ItemBuilder, ItemReader, ToItem};
use crate::error::RepoError;
use crate::keys::{self, Key};
use crate::table::{Condition, PageQuery, SortCondition, Table};

impl ToItem for Template {
    fn to_item(&self) -> Item {
        ItemBuilder::new(&Key::template_version(
            &self.tenant_id,
            &self.id,
            self.version,
        ))
        .s("id", self.id.as_str())
        .s("tenant_id", self.tenant_id.as_str())
        .s("name", self.name.as_str())
        .s("destination_kind", self.destination_kind.as_ref())
        .n("version", self.version)
        .opt_s("subject", self.content.subject.as_deref())
        .s("body", self.content.body.as_str())
        .s("created_by", self.created_by.as_str())
        .n("created_at", self.created_at)
        .build()
    }
}

impl FromItem for Template {
    const ENTITY: &'static str = "template";

    fn from_item(item: &Item) -> Result<Self, AttributeError> {
        let r = ItemReader::new(item);
        Ok(Self {
            id: r.parse("id")?,
            tenant_id: r.parse("tenant_id")?,
            name: r.string("name")?.to_string(),
            destination_kind: r.parse("destination_kind")?,
            version: r.number("version")?,
            content: TemplateContent {
                subject: r.opt_string("subject")?.map(str::to_string),
                body: r.string("body")?.to_string(),
            },
            created_by: r.parse("created_by")?,
            created_at: r.number("created_at")?,
        })
    }
}

#[derive(Debug, Clone)]
pub struct TemplateRepo {
    table: Table,
}

impl TemplateRepo {
    pub fn new(table: Table) -> Self {
        Self { table }
    }

    /// 版を 1 つ書く。最初の版がすでにあれば `AlreadyExists`、2 版目以降で同じ版があれば
    /// （同時に改訂された）`Conflict`。
    pub async fn insert(&self, template: &Template) -> Result<(), RepoError> {
        self.table
            .put_if(template.to_item(), Condition::not_exists(), |_| {
                let (entity, id, v) = (Template::ENTITY, &template.id, template.version);
                match v {
                    1 => RepoError::already_exists(entity, id),
                    _ => {
                        RepoError::conflict(entity, id, format!("version {v} was already written"))
                    }
                }
            })
            .await
    }

    /// 最新の版。
    pub async fn latest(&self, tenant: &TenantId, id: &TemplateId) -> Result<Template, RepoError> {
        let page = self
            .list_versions(tenant, id, &PageRequest::first(1))
            .await?;
        page.items
            .into_iter()
            .next()
            .ok_or_else(|| RepoError::not_found(Template::ENTITY, id))
    }

    /// 版を新しい順に。
    pub async fn list_versions(
        &self,
        tenant: &TenantId,
        id: &TemplateId,
        page: &PageRequest,
    ) -> Result<Page<Template>, RepoError> {
        let q = PageQuery::table(
            keys::tenant_partition(tenant),
            SortCondition::BeginsWith(keys::template_prefix(id)),
        )
        .newest_first();
        self.table.query_page(&q, page).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::testing::*;
    use aws_sdk_dynamodb::Client;
    use aws_sdk_dynamodb::operation::put_item::PutItemError;
    use aws_smithy_mocks::{mock, mock_client};
    use relay_model::{DestinationKind, NewTemplate, UserId};

    fn template() -> Template {
        Template::create(
            TemplateId::new("tp_welcome").unwrap(),
            TenantId::new("t_acme").unwrap(),
            NewTemplate {
                name: "welcome".into(),
                destination_kind: DestinationKind::Email,
                content: TemplateContent {
                    subject: Some("[{{ channel.name }}]".into()),
                    body: "{{ notice.text }}".into(),
                },
            },
            UserId::new("u_alice").unwrap(),
            1_000,
        )
    }

    #[tokio::test]
    async fn latest_reads_newest_version() {
        let rule = mock!(Client::query)
            .match_requests(|r| {
                r.scan_index_forward() == Some(false)
                    && r.limit() == Some(1)
                    && r.expression_attribute_values().unwrap()[":sk"]
                        == attr_s("TEMPLATE#tp_welcome#V#")
            })
            .then_output(|| query_output([template().to_item()]));
        let empty = mock!(Client::query).then_output(|| query_output([]));
        let repo = TemplateRepo::new(table(mock_client!(aws_sdk_dynamodb, [&rule, &empty])));
        let t = template();
        assert_eq!(repo.latest(&t.tenant_id, &t.id).await.unwrap(), t);
        let err = repo.latest(&t.tenant_id, &t.id).await.unwrap_err();
        assert_eq!(err.to_string(), "template tp_welcome was not found");
    }

    #[tokio::test]
    async fn concurrent_revision_is_conflict() {
        let rule = mock!(Client::put_item)
            .then_error(|| PutItemError::ConditionalCheckFailedException(ccf(None)));
        let repo = TemplateRepo::new(table(mock_client!(aws_sdk_dynamodb, [&rule])));
        let v2 = template().revise(template().content, UserId::new("u_bob").unwrap(), 2_000);
        let err = repo.insert(&v2).await.unwrap_err();
        let expected = "template tp_welcome was not written: version 2 was already written";
        assert_eq!(err.to_string(), expected);
    }
}
