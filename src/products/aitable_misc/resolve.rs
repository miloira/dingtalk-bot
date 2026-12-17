//! `+resolve-field` / `+resolve-view`（按精确名称唯一定位字段 / 视图）与 `aitable record get`。
//!
//! 移植自 dws `internal/shortcut/aitable/parity_resolve.go`、`internal/shortcut/aitabletarget/resolver.go`
//! （`ResolveChildName`、`selectCandidate`、`validID`）以及 `internal/helpers/aitable.go` 的 `recordGetCmd`。

use serde_json::{json, Value};

use super::common::*;
use crate::bot::{ApiResult, DingTalkBot};
use crate::dingtalk::{DtError, DtResult};
use crate::products::aitable_record::AitableRecordQueryOptions;
use crate::products::oa::common::{rerr, verr};

/// `get_record` 的参数（dws `aitable record get`）。
#[derive(Debug, Clone, Default)]
pub struct AitableRecordGetOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Table ID（必填）
    pub table_id: String,
    /// 记录 ID 列表（必填，可逗号分隔），单次最多 100 个
    pub record_ids: Vec<String>,
    /// 限制返回字段（可逗号分隔，最多 100 个）；公式 / 查找引用 / 关联引用字段需在这里显式指定才返回值
    pub field_ids: Vec<String>,
}

/// dws `aitabletarget.validID`。
fn valid_id(v: &str) -> bool {
    let v = v.trim();
    !v.is_empty()
        && v.len() <= 512
        && !v.contains(['/', '?', '#'])
        && !v.chars().any(|c| c <= ' ' || c == '\u{7f}')
}

fn candidates_text(c: &[(String, String)]) -> String {
    if c.is_empty() {
        return "无".into();
    }
    c.iter()
        .map(|(id, name)| format!("{name}({id})"))
        .collect::<Vec<_>>()
        .join("、")
}

/// dws `ResolveChildName`：读取完整 get_fields / get_views 目录，零命中或多命中都失败。
async fn resolve_child(
    bot: &DingTalkBot,
    base: &str,
    table: &str,
    kind: &str,
    name: &str,
) -> DtResult<Value> {
    let query = name.trim();
    if !valid_id(base) || !valid_id(table) || query.is_empty() {
        return Err(verr("需要有效 Base/Table ID 和非空名称"));
    }
    let (tool, collection, id_key, name_key) = if kind == "view" {
        ("get_views", "views", "viewId", "viewName")
    } else {
        ("get_fields", "fields", "fieldId", "fieldName")
    };
    let invalid = |cause: &str| {
        rerr(
            "target_invalid_response",
            format!("目标解析接口返回未知结构，不能把它当作未找到（{cause}）；entityType={kind} query={query:?}"),
        )
    };
    let data = call(
        bot,
        MAIN,
        tool,
        json!({ "baseId": base.trim(), "tableId": table.trim() }),
    )
    .await?;
    let empty = Obj::new();
    let items = match find_object_list(data.as_object().unwrap_or(&empty), &[collection]) {
        Ok(Some(items)) => items,
        _ => return Err(invalid("缺少有效完整目录")),
    };
    let (next, more, known) = pagination(&data);
    if (!next.is_empty() && (!known || more)) || (known && more) {
        return Err(rerr(
            "target_incomplete",
            format!("目标解析候选集不完整，不能安全选择（目录仍有续页，不能证明名称唯一）；entityType={kind} query={query:?}"),
        ));
    }
    let mut cands: Vec<(String, String)> = Vec::new();
    for it in &items {
        let id = first_string(it, &[id_key, "id"]);
        let n = first_string(it, &[name_key, "name"]);
        if id.is_empty() || n.is_empty() || cands.iter().any(|(x, _)| *x == id) {
            return Err(invalid("目录缺少 ID/名称或重复 ID"));
        }
        cands.push((id, n));
    }
    let q = query.to_lowercase();
    let exact: Vec<(String, String)> = cands
        .iter()
        .filter(|(_, n)| n.trim().to_lowercase() == q)
        .cloned()
        .collect();
    let fail = |status: &str, list: &[(String, String)]| {
        verr(format!(
            "{kind} target {status}: {query:?}；候选：{}",
            candidates_text(list)
        ))
        .with_code(format!("target_{status}"))
    };
    match exact.len() {
        0 => Err(fail("not_found", &cands)),
        1 => Ok(json!({
            "status": "resolved",
            "entityType": kind,
            "query": query,
            "matchType": "exact",
            "selected": { "id": exact[0].0, "name": exact[0].1 },
        })),
        _ => Err(fail("ambiguous", &exact)),
    }
}

fn split_list(v: &[String]) -> Vec<String> {
    v.iter()
        .flat_map(|s| s.split(','))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

impl crate::products::AitableApi<'_> {
    /// 按精确名称唯一定位字段（dws `aitable +resolve-field`）。
    ///
    /// 读取完整 `get_fields` 目录，名称大小写不敏感地精确匹配；零命中（`target_not_found`）、多命中
    /// （`target_ambiguous`）、目录有续页（`target_incomplete`）或结构异常（`target_invalid_response`）都失败，
    /// 不做模糊选择。成功 `data = {status:"resolved", entityType:"field", query, matchType:"exact", selected:{id, name}}`。
    pub async fn resolve_field(
        &self,
        base_id: &str,
        table_id: &str,
        name: &str,
    ) -> ApiResult {
        match resolve_child(self, base_id, table_id, "field", name).await {
            Ok(v) => ok_at(MAIN, "get_fields", v),
            Err(e) => fail_at(MAIN, "get_fields", &e),
        }
    }

    /// 按精确名称唯一定位视图（dws `aitable +resolve-view`）。规则同 [`Self::resolve_field`]，读取 `get_views`。
    pub async fn resolve_view(
        &self,
        base_id: &str,
        table_id: &str,
        name: &str,
    ) -> ApiResult {
        match resolve_child(self, base_id, table_id, "view", name).await {
            Ok(v) => ok_at(MAIN, "get_views", v),
            Err(e) => fail_at(MAIN, "get_views", &e),
        }
    }

    /// 按 recordId 精确获取记录（dws `aitable record get`，`record query --record-ids` 的窄别名，单次最多 100 条）。
    ///
    /// `table_id` 与 `record_ids` 必填；不提供筛选 / 排序 / 关键词 / 翻页参数（需要时用 `query_records`）。
    /// 实际调用与 [`Self::query_records`] 相同（`aitable/query_records`）。
    pub async fn get_record(&self, o: AitableRecordGetOptions) -> ApiResult {
        let ids = split_list(&o.record_ids);
        let missing = if o.table_id.trim().is_empty() {
            Some("table-id")
        } else if ids.is_empty() {
            Some("record-ids")
        } else {
            None
        };
        if let Some(flag) = missing {
            let e: DtError = verr(format!("缺少必填参数 --{flag}"));
            return fail_at(MAIN, "query_records", &e);
        }
        let fields = split_list(&o.field_ids);
        self.query_records(AitableRecordQueryOptions {
            base_id: o.base_id,
            table_id: o.table_id,
            record_ids: Some(ids),
            field_ids: (!fields.is_empty()).then_some(fields),
            ..Default::default()
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        assert!(valid_id(" bse1 "));
        assert!(!valid_id("a/b"));
        assert!(!valid_id("a b"));
        assert!(!valid_id(""));
        assert_eq!(split_list(&["a, b".into(), " ".into()]), vec!["a", "b"]);
    }
}
