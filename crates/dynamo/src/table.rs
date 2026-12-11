//! テーブルへの共通の操作（1 件の読み取り、ページング、トランザクション）。

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use aws_sdk_dynamodb::Client;
use aws_sdk_dynamodb::types::{
    AttributeValue, Delete, Put, ReturnValue, ReturnValuesOnConditionCheckFailure,
    TransactWriteItem,
};
use relay_model::{ErrorCode, Invalid, Page, PageCursor, PageRequest, ValidationErrors};

use crate::attr::{FromItem, Item};
use crate::error::{Cancellation, RepoError, canceled, conditional, sdk};
use crate::keys::{Index, Key, PK, SK};

/// 1 つのテーブルとクライアント。リポジトリはこれを共有する。
#[derive(Debug, Clone)]
pub struct Table {
    client: Client,
    name: Arc<str>,
}

/// クエリのソートキーの条件。
#[derive(Debug, Clone)]
pub(crate) enum SortCondition {
    Any,
    BeginsWith(String),
    /// この値以下（時刻順のキーで「この時刻まで」を表す）。
    AtMost(String),
}

/// 一覧のクエリ。
#[derive(Debug, Clone)]
pub(crate) struct PageQuery {
    pub index: Option<Index>,
    pub partition: String,
    pub sort: SortCondition,
    pub newest_first: bool,
}

impl PageQuery {
    pub fn table(partition: String, sort: SortCondition) -> Self {
        Self {
            index: None,
            partition,
            sort,
            newest_first: false,
        }
    }

    pub fn index(index: Index, partition: String, sort: SortCondition) -> Self {
        Self {
            index: Some(index),
            ..Self::table(partition, sort)
        }
    }

    pub fn newest_first(self) -> Self {
        Self {
            newest_first: true,
            ..self
        }
    }

    fn key_attrs(&self) -> (&'static str, &'static str) {
        match self.index {
            Some(i) => (i.pk_attr, i.sk_attr),
            None => (PK, SK),
        }
    }
}

/// 条件式と、そこで使う名前と値。
#[derive(Debug, Clone, Default)]
pub(crate) struct Condition {
    pub expr: String,
    // 空の表は SDK が受け付けないので、使うまでは `None` にしておく。
    names: Option<HashMap<String, String>>,
    values: Option<HashMap<String, AttributeValue>>,
}

impl Condition {
    pub fn new(expr: impl Into<String>) -> Self {
        Self {
            expr: expr.into(),
            ..Self::default()
        }
    }

    /// まだないこと（新しく作る書き込み）。
    pub fn not_exists() -> Self {
        Self::new("attribute_not_exists(pk)")
    }

    /// 楽観的ロックの条件。読んだときから `updated_at` が変わっていないこと。
    pub fn unchanged_since(updated_at: u64) -> Self {
        Self::new("attribute_exists(pk) AND #updated_at = :expected_updated_at")
            .name("#updated_at", "updated_at")
            .value(
                ":expected_updated_at",
                AttributeValue::N(updated_at.to_string()),
            )
    }

    pub fn name(mut self, placeholder: &str, attr: &str) -> Self {
        let names = self.names.get_or_insert_default();
        names.insert(placeholder.into(), attr.into());
        self
    }

    pub fn value(mut self, placeholder: &str, v: AttributeValue) -> Self {
        let values = self.values.get_or_insert_default();
        values.insert(placeholder.into(), v);
        self
    }
}

/// 条件式と名前・値の表を書き込みの要求に設定する。条件が偽なら、そのときのアイテムを返させる。
macro_rules! with_condition {
    ($req:expr, $table:expr, $c:expr) => {
        $req.table_name($table.name())
            .condition_expression(&$c.expr)
            .set_expression_attribute_names($c.names)
            .set_expression_attribute_values($c.values)
            .return_values_on_condition_check_failure(ReturnValuesOnConditionCheckFailure::AllOld)
    };
}

/// カーソルの中身。`LastEvaluatedKey` の文字列の属性をそのまま持つ。
type CursorKey = BTreeMap<String, String>;

impl Table {
    pub fn new(client: Client, name: impl Into<String>) -> Self {
        Self {
            client,
            name: Arc::from(name.into()),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// 強い整合性で 1 件読む。なければ `NotFound`。
    pub(crate) async fn fetch<T: FromItem>(
        &self,
        key: &Key,
        id: impl std::fmt::Display,
    ) -> Result<T, RepoError> {
        let out = self
            .client
            .get_item()
            .table_name(self.name())
            .set_key(Some(key.to_item()))
            .consistent_read(true)
            .send()
            .await
            .map_err(sdk)?;
        let item = out
            .item()
            .ok_or_else(|| RepoError::not_found(T::ENTITY, id))?;
        T::from_item(item).map_err(RepoError::corrupt(T::ENTITY))
    }

    /// 1 ページ分を読む。カーソルは `LastEvaluatedKey` から作り、別のパーティションのカーソルは拒む。
    pub(crate) async fn query_page<T: FromItem>(
        &self,
        q: &PageQuery,
        page: &PageRequest,
    ) -> Result<Page<T>, RepoError> {
        let start: Option<CursorKey> = page.validate()?;
        let (pk_attr, sk_attr) = q.key_attrs();
        let mut req = self
            .client
            .query()
            .table_name(self.name())
            .expression_attribute_names("#pk", pk_attr)
            .expression_attribute_values(":pk", AttributeValue::S(q.partition.clone()))
            .scan_index_forward(!q.newest_first)
            .limit(page.limit() as i32);
        req = match &q.sort {
            SortCondition::Any => req.key_condition_expression("#pk = :pk"),
            SortCondition::BeginsWith(prefix) => req
                .key_condition_expression("#pk = :pk AND begins_with(#sk, :sk)")
                .expression_attribute_names("#sk", sk_attr)
                .expression_attribute_values(":sk", AttributeValue::S(prefix.clone())),
            SortCondition::AtMost(max) => req
                .key_condition_expression("#pk = :pk AND #sk <= :sk")
                .expression_attribute_names("#sk", sk_attr)
                .expression_attribute_values(":sk", AttributeValue::S(max.clone())),
        };
        if let Some(i) = q.index {
            req = req.index_name(i.name);
        }
        if let Some(start) = start {
            if start.get(pk_attr) != Some(&q.partition) {
                let invalid =
                    Invalid::new(ErrorCode::InvalidFormat, "cursor belongs to another list");
                return Err(ValidationErrors::single("cursor", invalid).into());
            }
            let key = start
                .into_iter()
                .map(|(k, v)| (k, AttributeValue::S(v)))
                .collect();
            req = req.set_exclusive_start_key(Some(key));
        }
        let out = req.send().await.map_err(sdk)?;
        let items = out
            .items()
            .iter()
            .map(T::from_item)
            .collect::<Result<Vec<_>, _>>()
            .map_err(RepoError::corrupt(T::ENTITY))?;
        let next_cursor = out.last_evaluated_key().map(|key| {
            let key: CursorKey = key
                .iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_s().ok()?.clone())))
                .collect();
            PageCursor::encode(&key)
        });
        Ok(Page { items, next_cursor })
    }

    /// 1 件を条件つきで書く。条件が偽なら、そのときのアイテム（なければ `None`）を
    /// `on_condition` に渡してエラーにする。
    pub(crate) async fn put_if(
        &self,
        item: Item,
        condition: Condition,
        on_condition: impl FnOnce(Option<Item>) -> RepoError,
    ) -> Result<(), RepoError> {
        with_condition!(self.client.put_item().set_item(Some(item)), self, condition)
            .send()
            .await
            .map_err(|e| conditional(e, on_condition))?;
        Ok(())
    }

    /// 1 件を条件つきで更新し、更新後のアイテムを返す。`update` の式で使う名前と値も
    /// `condition` に入れる。条件が偽なら `put_if` と同じ。
    pub(crate) async fn update_if(
        &self,
        key: &Key,
        update: &str,
        condition: Condition,
        on_condition: impl FnOnce(Option<Item>) -> RepoError,
    ) -> Result<Item, RepoError> {
        let req = self.client.update_item().set_key(Some(key.to_item()));
        let out = with_condition!(req, self, condition)
            .update_expression(update)
            .return_values(ReturnValue::AllNew)
            .send()
            .await
            .map_err(|e| conditional(e, on_condition))?;
        Ok(out.attributes.unwrap_or_default())
    }

    /// 1 件を条件つきで消す。
    pub(crate) async fn delete_if(
        &self,
        key: &Key,
        condition: Condition,
        on_condition: impl FnOnce(Option<Item>) -> RepoError,
    ) -> Result<(), RepoError> {
        let req = self.client.delete_item().set_key(Some(key.to_item()));
        with_condition!(req, self, condition)
            .send()
            .await
            .map_err(|e| conditional(e, on_condition))?;
        Ok(())
    }

    /// トランザクションに入れる、条件つきの Put。
    pub(crate) fn put(&self, item: Item, condition: Condition) -> TransactWriteItem {
        let put = with_condition!(Put::builder().set_item(Some(item)), self, condition)
            .build()
            .expect("table name and item are set");
        TransactWriteItem::builder().put(put).build()
    }

    /// トランザクションに入れる、条件つきの Delete。
    pub(crate) fn delete(&self, key: &Key, condition: Condition) -> TransactWriteItem {
        let req = Delete::builder().set_key(Some(key.to_item()));
        let delete = with_condition!(req, self, condition)
            .build()
            .expect("table name and key are set");
        TransactWriteItem::builder().delete(delete).build()
    }

    /// まとめて書く。条件が偽で取り消されたら、理由を `on_cancel` でエラーにする。
    pub(crate) async fn transact(
        &self,
        items: Vec<TransactWriteItem>,
        on_cancel: impl FnOnce(Cancellation) -> RepoError,
    ) -> Result<(), RepoError> {
        match self
            .client
            .transact_write_items()
            .set_transact_items(Some(items))
            .send()
            .await
        {
            Ok(_) => Ok(()),
            Err(e) => Err(canceled(e).map_or_else(|e| e, on_cancel)),
        }
    }
}

#[cfg(test)]
pub(crate) mod testing {
    //! リポジトリのテストで共通に使うもの。

    use aws_sdk_dynamodb::Client;
    use aws_sdk_dynamodb::operation::query::QueryOutput;
    use aws_sdk_dynamodb::types::AttributeValue;
    use aws_sdk_dynamodb::types::error::ConditionalCheckFailedException;

    use super::Table;
    use crate::attr::Item;

    pub const TABLE: &str = "relay";

    pub fn table(client: Client) -> Table {
        Table::new(client, TABLE)
    }

    /// 属性の文字列の値。
    pub fn s<'a>(item: &'a Item, name: &str) -> Option<&'a str> {
        item.get(name)
            .and_then(|v| v.as_s().ok())
            .map(String::as_str)
    }

    pub fn attr_s(v: &str) -> AttributeValue {
        AttributeValue::S(v.into())
    }

    pub fn attr_n(v: u64) -> AttributeValue {
        AttributeValue::N(v.to_string())
    }

    /// `items` を返すクエリの応答。
    pub fn query_output<const N: usize>(items: [Item; N]) -> QueryOutput {
        QueryOutput::builder().set_items(Some(items.into())).build()
    }

    /// 条件つき書き込みの失敗。`old` は失敗時のアイテム。
    pub fn ccf(old: Option<Item>) -> ConditionalCheckFailedException {
        ConditionalCheckFailedException::builder()
            .set_item(old)
            .build()
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use crate::attr::{AttributeError, ItemBuilder};
    use aws_sdk_dynamodb::operation::query::QueryOutput;
    use aws_smithy_mocks::{mock, mock_client};

    #[derive(Debug, PartialEq)]
    struct Row(String);

    impl FromItem for Row {
        const ENTITY: &'static str = "row";
        fn from_item(item: &Item) -> Result<Self, AttributeError> {
            let v = crate::attr::ItemReader::new(item).string("v")?;
            Ok(Row(v.to_string()))
        }
    }

    fn row(sk: &str) -> Item {
        ItemBuilder::new(&Key::new("P", sk)).s("v", sk).build()
    }

    #[tokio::test]
    async fn query_page_builds_request_and_cursor() {
        let rule = mock!(Client::query)
            .match_requests(|r| {
                r.table_name() == Some(TABLE)
                    && r.index_name() == Some("gsi1")
                    && r.key_condition_expression() == Some("#pk = :pk AND begins_with(#sk, :sk)")
                    && r.expression_attribute_names().unwrap()["#pk"] == "gsi1pk"
                    && r.expression_attribute_values().unwrap()[":sk"] == attr_s("X#")
                    && r.scan_index_forward() == Some(false)
                    && r.limit() == Some(2)
            })
            .then_output(|| {
                QueryOutput::builder()
                    .items(row("b"))
                    .items(row("a"))
                    .last_evaluated_key("gsi1pk", attr_s("P"))
                    .last_evaluated_key("gsi1sk", attr_s("a"))
                    .build()
            });
        let t = table(mock_client!(aws_sdk_dynamodb, [&rule]));
        let q = PageQuery::index(
            Index::GSI1,
            "P".into(),
            SortCondition::BeginsWith("X#".into()),
        )
        .newest_first();
        let page: Page<Row> = t.query_page(&q, &PageRequest::first(2)).await.unwrap();
        assert_eq!(page.items, [Row("b".into()), Row("a".into())]);
        let key: CursorKey = page.next_cursor.unwrap().decode().unwrap();
        assert_eq!(key["gsi1sk"], "a");
    }

    #[tokio::test]
    async fn query_page_passes_cursor_of_same_list_as_start_key() {
        let rule = mock!(Client::query)
            .match_requests(|r| {
                r.exclusive_start_key().unwrap().get(SK) == Some(&attr_s("a"))
                    && r.key_condition_expression() == Some("#pk = :pk")
            })
            .then_output(|| query_output([]));
        let t = table(mock_client!(aws_sdk_dynamodb, [&rule]));
        let cursor = PageCursor::encode(&CursorKey::from([
            (PK.into(), "P".into()),
            (SK.into(), "a".into()),
        ]));
        let req = PageRequest::default().next(cursor);
        let q = PageQuery::table("P".into(), SortCondition::Any);
        let page: Page<Row> = t.query_page(&q, &req).await.unwrap();
        assert!(page.items.is_empty() && !page.has_more());
        assert_eq!(rule.num_calls(), 1);
        // 別の一覧（ほかのテナントなど）のカーソルは、リクエストを送らずに拒む。
        let q = PageQuery::table("Q".into(), SortCondition::Any);
        let err = t.query_page::<Row>(&q, &req).await.unwrap_err();
        assert!(matches!(err, RepoError::Invalid(e) if e.has("cursor", ErrorCode::InvalidFormat)));
    }
}
