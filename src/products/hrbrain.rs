//! dws `hrbrain` 产品（组织大脑）：人才池、员工档案、人才搜索。
//!
//! 移植自 dws `internal/shortcut/hrbrain/hrbrain.go`（`hrbrain +list-pools` 等快捷命令）与
//! `internal/helpers/hrbrain.go`（`hrbrain talent-pool|profile|search ...` 原子命令）。
//! 两边都有的读命令合并成一个方法，按快捷命令的严格校验实现（分页证据、稳定身份、去重）；
//! 只有原子命令的写操作（`talent-pool save` / `talent-pool move-members`）按原子命令实现。
//!
//! 注意：dws 把这些快捷命令都标成了 unavailable（下游业务服务或安全 fixture 尚未就绪），但执行逻辑完整；
//! 这里照执行逻辑移植，响应不满足校验时返回失败而不是空结果。
use std::collections::HashSet;

use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, WriteMeta};
use crate::dingtalk::DtResult;
use crate::products::devdoc::rc::{self, Obj};
use crate::products::oa::common::{done, fail, verr};

const P: &str = "hrbrain";

/* ------------------------------------------------------------------ */
/* 选项                                                                */
/* ------------------------------------------------------------------ */

/// `list_pools` 选项（`hrbrain +list-pools` / `hrbrain talent-pool list`）。
#[derive(Debug, Clone, Default)]
pub struct HrbrainListPoolsOptions {
    /// 人才池名称关键词
    pub keyword: Option<String>,
    /// 人才池类型
    pub pool_type: Option<String>,
    /// 创建人稳定身份
    pub creator: Option<String>,
    /// 标签列表（`Some` 时总会发送 `labels`，空白项会被丢弃）
    pub labels: Option<Vec<String>>,
    /// 页码，必须大于 0（默认 1）
    pub page: Option<i64>,
    /// 每页数量 1-100（默认 20）
    pub page_size: Option<i64>,
}

/// `search_employees` 选项（`hrbrain +search-employees` / `hrbrain search employees`）。
/// keyword / dept_name / position_name / job_level / pool_code 至少提供一个。
#[derive(Debug, Clone, Default)]
pub struct HrbrainSearchEmployeesOptions {
    /// 姓名或工号关键词
    pub keyword: Option<String>,
    /// 部门名称
    pub dept_name: Option<String>,
    /// 职务名称
    pub position_name: Option<String>,
    /// 职级
    pub job_level: Option<String>,
    /// 限定人才池 poolCode
    pub pool_code: Option<String>,
    /// 页码，必须大于 0（默认 1）
    pub page: Option<i64>,
    /// 每页数量 1-100（默认 20）
    pub page_size: Option<i64>,
}

/// `search_employees_structured` 选项
/// （`hrbrain +search-employees-structured` / `hrbrain search employees-structured`）。
#[derive(Debug, Clone, Default)]
pub struct HrbrainSearchStructuredOptions {
    /// 搜索表达式：非空 JSON 对象字符串，如 `{"rules":[...],"combinator":"and"}`（必填）
    pub origin_json: String,
    /// 返回列定义：非空 JSON 对象数组字符串，如 `[{"label":"姓名","value":"name"}]`（必填）
    pub fields: String,
    /// 排序字段列表（`Some` 时发送 `orderByClauses`）
    pub order_by: Option<Vec<String>>,
    /// 页码，必须大于 0（默认 1）
    pub page: Option<i64>,
    /// 每页数量 1-100（默认 20）
    pub page_size: Option<i64>,
}

/// `save_pool` 选项（`hrbrain talent-pool save`）。
#[derive(Debug, Clone, Default)]
pub struct HrbrainPoolSaveOptions {
    /// 人才池名称（必填）
    pub pool_name: String,
    /// 人才池编码；更新时传入，新建时留空
    pub pool_code: Option<String>,
    /// 人才池描述
    pub pool_desc: Option<String>,
    /// 自动出入池规则：JSON 对象字符串（原样作为字符串发送）
    pub rule_json: Option<String>,
    /// 人才池标识：非空 JSON 数组字符串，每项含 label 与 setting{color,backgroundColor}
    pub pool_tags: Option<String>,
}

/// `move_pool_members` 选项（`hrbrain talent-pool move-members`）。
#[derive(Debug, Clone, Default)]
pub struct HrbrainPoolMoveMembersOptions {
    /// 人才池编码（必填）
    pub pool_code: String,
    /// 操作类型：`ENTERING` 入池 / `LEAVING` 出池（必填）
    pub opt_type: String,
    /// 出入池人员工号列表（必填，元素可含逗号分隔的多个工号）
    pub staff_ids: Vec<String>,
    /// 操作备注
    pub remark: Option<String>,
}

/* ------------------------------------------------------------------ */
/* 校验与投影                                                          */
/* ------------------------------------------------------------------ */

struct Page {
    current_page: i64,
    page_size: i64,
    total_count: i64,
    has_more: bool,
}

fn validate_page(page: Option<i64>, size: Option<i64>) -> DtResult<(i64, i64)> {
    let page = page.unwrap_or(1);
    if page < 1 {
        return Err(verr("--page 必须大于 0"));
    }
    let size = size.unwrap_or(20);
    if !(1..=100).contains(&size) {
        return Err(verr("--page-size 必须在 1 到 100 之间"));
    }
    Ok((page, size))
}

fn clean_values(v: &[String]) -> Vec<String> {
    v.iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn add_optional(m: &mut Map<String, Value>, v: &Option<String>, key: &str) {
    if let Some(s) = v.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        m.insert(key.into(), json!(s));
    }
}

/// dws `hrbrainIdentity`：第一个非空字符串或整数值的身份字段。
fn identity(o: &Obj, keys: &[&str]) -> String {
    for k in keys {
        match o.get(*k) {
            Some(Value::String(s)) if !s.trim().is_empty() => return s.trim().to_string(),
            Some(v @ Value::Number(_)) => {
                if let Some(n) = rc::integer(Some(v)) {
                    return n.to_string();
                }
            }
            _ => {}
        }
    }
    String::new()
}

fn validate_items(raw: &[Value], op: &str, keys: &[&str]) -> DtResult<Vec<Value>> {
    let mut out = Vec::with_capacity(raw.len());
    let mut seen = HashSet::new();
    for (i, it) in raw.iter().enumerate() {
        let o = match it {
            Value::Object(m) if !m.is_empty() => m,
            _ => {
                return Err(rc::error(
                    op,
                    "malformed_item",
                    format!("结果第 {i} 项不是非空对象"),
                ))
            }
        };
        let id = identity(o, keys);
        if id.is_empty() {
            return Err(rc::error(
                op,
                "missing_item_identity",
                format!("结果第 {i} 项缺少稳定身份"),
            ));
        }
        if !seen.insert(id) {
            return Err(rc::error(
                op,
                "duplicate_item_identity",
                format!("结果第 {i} 项稳定身份重复"),
            ));
        }
        out.push(it.clone());
    }
    Ok(out)
}

fn parse_page(r: &Obj, op: &str, page: i64, size: i64, count: usize) -> DtResult<Page> {
    let count = count as i64;
    let current_page = rc::integer(r.get("currentPage"))
        .filter(|p| *p == page && *p >= 1)
        .ok_or_else(|| {
            rc::error(
                op,
                "pagination_page_mismatch",
                "currentPage 缺失、错型或与请求页码不一致",
            )
        })?;
    let page_size = rc::integer(r.get("pageSize"))
        .filter(|s| *s == size && *s >= 1 && count <= *s)
        .ok_or_else(|| {
            rc::error(
                op,
                "pagination_size_mismatch",
                "pageSize 缺失、错型、与请求不一致或小于结果条数",
            )
        })?;
    let total_count = rc::integer(r.get("totalCount"))
        .filter(|t| *t >= 0 && *t >= count)
        .ok_or_else(|| {
            rc::error(
                op,
                "invalid_total_count",
                "totalCount 缺失、错型、为负数或小于当前页条数",
            )
        })?;
    let has_more = r
        .get("hasMore")
        .and_then(Value::as_bool)
        .ok_or_else(|| rc::error(op, "malformed_pagination", "hasMore 缺失或不是布尔值"))?;
    let end = current_page * page_size;
    if (has_more && end >= total_count) || (!has_more && end < total_count) {
        return Err(rc::error(
            op,
            "conflicting_pagination",
            "hasMore 与 currentPage/pageSize/totalCount 相互矛盾",
        ));
    }
    Ok(Page {
        current_page,
        page_size,
        total_count,
        has_more,
    })
}

fn project_page(
    data: &Value,
    op: &str,
    page: i64,
    size: i64,
    keys: &[&str],
) -> DtResult<(Vec<Value>, Page)> {
    let r = rc::require_object_result(data, op)?;
    let raw = match r.get("items") {
        Some(Value::Array(a)) => a,
        None => {
            return Err(rc::error(
                op,
                "missing_collection",
                "成功响应缺少 result.items 数组",
            ))
        }
        Some(v) => {
            return Err(rc::error(
                op,
                "malformed_collection",
                format!("响应 result.items 应为数组，实际为 {}", rc::type_name(v)),
            ))
        }
    };
    let items = validate_items(raw, op, keys)?;
    let ev = parse_page(r, op, page, size, items.len())?;
    Ok((items, ev))
}

/// dws `hrbrainProjectPoolsPage`：优先 `result.items`；否则接受 `content.pools` 业务页。
fn project_pools_page(
    data: &Value,
    op: &str,
    page: i64,
    size: i64,
) -> DtResult<(Vec<Value>, Page)> {
    if data.get("result").is_some_and(|r| !r.is_null()) {
        return project_page(data, op, page, size, &["poolCode"]);
    }
    match data.get("success") {
        Some(Value::Bool(true)) => {}
        Some(Value::Bool(false)) => {
            return Err(rc::error(
                op,
                "remote_failure",
                "服务明确返回 success=false",
            ))
        }
        _ => {
            return Err(rc::error(
                op,
                "missing_success",
                "响应缺少布尔型 success 业务状态",
            ))
        }
    }
    let content = data
        .get("content")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            rc::error(
                op,
                "missing_result",
                "成功响应既没有非空 result，也没有 content 业务页",
            )
        })?;
    let raw = match content.get("pools") {
        Some(Value::Array(a)) => a,
        None => {
            return Err(rc::error(
                op,
                "missing_collection",
                "成功响应缺少 content.pools 数组",
            ))
        }
        Some(v) => {
            return Err(rc::error(
                op,
                "malformed_collection",
                format!("响应 content.pools 应为数组，实际为 {}", rc::type_name(v)),
            ))
        }
    };
    let items = validate_items(raw, op, &["poolCode"])?;
    let total = rc::integer(content.get("totalCount"))
        .filter(|t| *t >= 0)
        .ok_or_else(|| {
            rc::error(
                op,
                "invalid_total_count",
                "content.totalCount 缺失、错型或为负数",
            )
        })?;
    let mut canonical = Map::new();
    for k in ["currentPage", "pageSize", "totalCount"] {
        if let Some(v) = content.get(k) {
            canonical.insert(k.into(), v.clone());
        }
    }
    canonical.insert("hasMore".into(), json!(page * size < total));
    let ev = parse_page(&canonical, op, page, size, items.len())?;
    Ok((items, ev))
}

fn page_output(items: Vec<Value>, ev: Page) -> Value {
    json!({
        "count": items.len(),
        "items": items,
        "currentPage": ev.current_page,
        "pageSize": ev.page_size,
        "totalCount": ev.total_count,
        "complete": !ev.has_more,
        "nextCursor": if ev.has_more { json!((ev.current_page + 1).to_string()) } else { Value::Null },
    })
}

fn require_collection_result(data: &Value, op: &str, keys: &[&str]) -> DtResult<Vec<Value>> {
    let r = rc::require_result(data, op)?;
    let Value::Array(a) = r else {
        return Err(rc::error(
            op,
            "malformed_collection",
            format!("响应 result 应为数组，实际为 {}", rc::type_name(r)),
        ));
    };
    validate_items(a, op, keys)
}

/// dws `hrbrainJSONArray`：非空对象数组。
fn json_array(raw: &str, flag: &str) -> DtResult<Vec<Value>> {
    let v: Vec<Value> =
        serde_json::from_str(raw).map_err(|e| verr(format!("{flag} 必须是有效 JSON 数组: {e}")))?;
    if v.is_empty() {
        return Err(verr(format!("{flag} 必须是非空 JSON 数组")));
    }
    for (i, it) in v.iter().enumerate() {
        if !it.as_object().is_some_and(|m| !m.is_empty()) {
            return Err(verr(format!("{flag} 第 {i} 项必须是非空对象")));
        }
    }
    Ok(v)
}

/// dws `hrbrainJSONObject`：非空对象。
fn json_object(raw: &str, flag: &str) -> DtResult<Map<String, Value>> {
    let v: Map<String, Value> =
        serde_json::from_str(raw).map_err(|e| verr(format!("{flag} 必须是有效 JSON 对象: {e}")))?;
    if v.is_empty() {
        return Err(verr(format!("{flag} 必须是非空 JSON 对象")));
    }
    Ok(v)
}

/// 递归按键名排序（与 Go `json.Marshal(map)` 的输出一致）。
fn sort_keys(v: Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut kv: Vec<(String, Value)> = m.into_iter().collect();
            kv.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(kv.into_iter().map(|(k, v)| (k, sort_keys(v))).collect())
        }
        Value::Array(a) => Value::Array(a.into_iter().map(sort_keys).collect()),
        other => other,
    }
}

/// dws `parseCSVValues`：逗号拆分、去空白、丢空项。
fn csv_values(v: &[String]) -> Vec<String> {
    v.iter()
        .flat_map(|s| s.split(','))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

impl crate::products::HrbrainApi<'_> {
    async fn hrbrain_object(
        &self,
        tool: &str,
        args: Value,
        expected: &str,
        keys: &[&str],
    ) -> ApiResult {
        let op = format!("{P}/{tool}");
        let r = self.read(P, tool, args).await;
        if !r.ok {
            return r;
        }
        let data = r.data.unwrap_or(Value::Null);
        let res = (|| {
            let v = rc::require_single_object_result(&data, &op)?;
            let id = identity(v, keys);
            if id.is_empty() {
                return Err(rc::error(
                    &op,
                    "missing_stable_id",
                    "HRbrain 详情对象缺少稳定身份",
                ));
            }
            if !expected.trim().is_empty() && id != expected.trim() {
                return Err(rc::error(
                    &op,
                    "identity_mismatch",
                    "HRbrain 详情对象身份与请求目标不一致",
                ));
            }
            Ok(json!({ "value": v }))
        })();
        match res {
            Ok(v) => done(P, tool, v),
            Err(e) => fail(P, tool, e),
        }
    }

    async fn hrbrain_collection(&self, tool: &str, args: Value, keys: &[&str]) -> ApiResult {
        let op = format!("{P}/{tool}");
        let r = self.read(P, tool, args).await;
        if !r.ok {
            return r;
        }
        match require_collection_result(r.data.as_ref().unwrap_or(&Value::Null), &op, keys) {
            Ok(items) => done(P, tool, json!({ "count": items.len(), "items": items })),
            Err(e) => fail(P, tool, e),
        }
    }

    async fn hrbrain_page(
        &self,
        tool: &str,
        args: Value,
        page: i64,
        size: i64,
        keys: &[&str],
    ) -> ApiResult {
        let op = format!("{P}/{tool}");
        let r = self.read(P, tool, args).await;
        if !r.ok {
            return r;
        }
        match project_page(
            r.data.as_ref().unwrap_or(&Value::Null),
            &op,
            page,
            size,
            keys,
        ) {
            Ok((items, ev)) => done(P, tool, page_output(items, ev)),
            Err(e) => fail(P, tool, e),
        }
    }

    /// 查询人才池列表（dws `hrbrain +list-pools` / `hrbrain talent-pool list`）。
    ///
    /// 参数 `{currentPage, pageSize, keyword?, poolType?, creator?, labels?}`；接受 `result.items` 或
    /// `content.pools` 两种业务页，严格校验分页与 poolCode 唯一。
    /// 返回 `{count, items, currentPage, pageSize, totalCount, complete, nextCursor}`。
    pub async fn list_pools(&self, o: HrbrainListPoolsOptions) -> ApiResult {
        let (page, size) = match validate_page(o.page, o.page_size) {
            Ok(v) => v,
            Err(e) => return ApiResult::err(&e),
        };
        let mut a = Map::new();
        a.insert("currentPage".into(), json!(page));
        a.insert("pageSize".into(), json!(size));
        add_optional(&mut a, &o.keyword, "keyword");
        add_optional(&mut a, &o.pool_type, "poolType");
        add_optional(&mut a, &o.creator, "creator");
        if let Some(l) = &o.labels {
            a.insert("labels".into(), json!(csv_values(l)));
        }
        let tool = "list_talent_pools";
        let r = self.read(P, tool, Value::Object(a)).await;
        if !r.ok {
            return r;
        }
        match project_pools_page(
            r.data.as_ref().unwrap_or(&Value::Null),
            "hrbrain/list_talent_pools",
            page,
            size,
        ) {
            Ok((items, ev)) => done(P, tool, page_output(items, ev)),
            Err(e) => fail(P, tool, e),
        }
    }

    /// 根据 poolCode 查询人才池详情（dws `hrbrain +get-pool` / `hrbrain talent-pool detail`）。
    ///
    /// 返回 `{value}`；详情对象的 poolCode 必须与请求一致。
    pub async fn get_pool(&self, pool_code: &str) -> ApiResult {
        if pool_code.trim().is_empty() {
            return ApiResult::err(&verr("--pool-code 不能为空"));
        }
        self.hrbrain_object(
            "get_talent_pool_detail",
            json!({ "poolCode": pool_code }),
            pool_code,
            &["poolCode"],
        )
        .await
    }

    /// 查询人才池内员工列表（dws `hrbrain +list-pool-employees` / `hrbrain talent-pool employees`）。
    ///
    /// 参数 `{poolCode, currentPage, pageSize}`；每项需有唯一 workNo / staffId / userId。
    pub async fn list_pool_employees(
        &self,
        pool_code: &str,
        page: Option<i64>,
        page_size: Option<i64>,
    ) -> ApiResult {
        if pool_code.trim().is_empty() {
            return ApiResult::err(&verr("--pool-code 不能为空"));
        }
        let (page, size) = match validate_page(page, page_size) {
            Ok(v) => v,
            Err(e) => return ApiResult::err(&e),
        };
        self.hrbrain_page(
            "list_pool_employees",
            json!({ "poolCode": pool_code, "currentPage": page, "pageSize": size }),
            page,
            size,
            &["workNo", "staffId", "userId"],
        )
        .await
    }

    /// 创建或更新人才池（dws `hrbrain talent-pool save`）。写操作。
    ///
    /// 参数 `{poolName, poolCode?, poolDesc?, ruleJson?（字符串）, poolTags?（数组）}`。
    pub async fn save_pool(&self, o: HrbrainPoolSaveOptions) -> ApiResult {
        let args = (|| {
            if o.pool_name.trim().is_empty() {
                return Err(verr("--pool-name 不能为空"));
            }
            let mut a = Map::new();
            a.insert("poolName".into(), json!(o.pool_name));
            if let Some(v) = o.pool_code.as_deref().filter(|s| !s.is_empty()) {
                a.insert("poolCode".into(), json!(v));
            }
            if let Some(v) = o.pool_desc.as_deref().filter(|s| !s.is_empty()) {
                a.insert("poolDesc".into(), json!(v));
            }
            if let Some(v) = o.rule_json.as_deref().filter(|s| !s.is_empty()) {
                serde_json::from_str::<Map<String, Value>>(v)
                    .map_err(|e| verr(format!("--rule-json must be a valid JSON object: {e}")))?;
                a.insert("ruleJson".into(), json!(v));
            }
            if let Some(v) = o.pool_tags.as_deref().filter(|s| !s.is_empty()) {
                let tags: Vec<Value> = serde_json::from_str(v)
                    .map_err(|e| verr(format!("--pool-tags must be a valid JSON array: {e}")))?;
                if tags.is_empty() {
                    return Err(verr("--pool-tags must be a non-empty JSON array"));
                }
                a.insert("poolTags".into(), Value::Array(tags));
            }
            Ok(Value::Object(a))
        })();
        self.write(
            WriteMeta::new("hrbrain.pool_save")
                .to(json!({ "poolCode": o.pool_code, "poolName": o.pool_name })),
            P,
            "create_or_update_pool",
            args,
        )
        .await
    }

    /// 人才池人员出入池（dws `hrbrain talent-pool move-members`）。写操作。
    ///
    /// 参数 `{poolCode, optType: ENTERING|LEAVING, staffIds, remark?}`。
    pub async fn move_pool_members(&self, o: HrbrainPoolMoveMembersOptions) -> ApiResult {
        let staff = csv_values(&o.staff_ids);
        let args = (|| {
            if o.pool_code.trim().is_empty() {
                return Err(verr("--pool-code 不能为空"));
            }
            if o.opt_type.trim().is_empty() {
                return Err(verr("--opt-type 不能为空"));
            }
            if !matches!(o.opt_type.as_str(), "ENTERING" | "LEAVING") {
                return Err(verr(format!(
                    "--opt-type 仅支持 ENTERING（入池）或 LEAVING（出池），当前值 {:?}",
                    o.opt_type
                )));
            }
            if staff.is_empty() {
                return Err(verr("--staff-ids 至少需要一个人员工号"));
            }
            let mut a = Map::new();
            a.insert("poolCode".into(), json!(o.pool_code));
            a.insert("optType".into(), json!(o.opt_type));
            a.insert("staffIds".into(), json!(staff));
            if let Some(v) = o.remark.as_deref().filter(|s| !s.is_empty()) {
                a.insert("remark".into(), json!(v));
            }
            Ok(Value::Object(a))
        })();
        self.write(
            WriteMeta::new("hrbrain.pool_move_members")
                .to(json!({ "poolCode": o.pool_code, "optType": o.opt_type, "staffIds": staff })),
            P,
            "entering_or_leaving_pool",
            args,
        )
        .await
    }

    /// 查询员工档案元数据结构（dws `hrbrain +profile-metadata` / `hrbrain profile metadata`）。
    ///
    /// 参数 `{workNo}`；`result` 必须是数组，每项有唯一 modelCode / fieldCode / code。返回 `{count, items}`。
    pub async fn get_profile_metadata(&self, work_no: &str) -> ApiResult {
        if work_no.trim().is_empty() {
            return ApiResult::err(&verr("--work-no 不能为空"));
        }
        self.hrbrain_collection(
            "get_profile_metadata",
            json!({ "workNo": work_no }),
            &["modelCode", "fieldCode", "code"],
        )
        .await
    }

    /// 按模块批量查询员工档案数据（dws `hrbrain +query-profile` / `hrbrain profile query`）。
    ///
    /// `data_queries` 为非空 JSON 对象数组字符串（如 `[{"modelCode":"basic","fields":["name"]}]`）。
    /// 参数 `{workNo, dataQueries}`；每项需有唯一 modelCode / moduleCode。返回 `{count, items}`。
    pub async fn query_profiles(&self, work_no: &str, data_queries: &str) -> ApiResult {
        if work_no.trim().is_empty() {
            return ApiResult::err(&verr("--work-no 不能为空"));
        }
        let queries = match json_array(data_queries, "--data-queries") {
            Ok(v) => v,
            Err(e) => return ApiResult::err(&e),
        };
        self.hrbrain_collection(
            "query_profile_data",
            json!({ "workNo": work_no, "dataQueries": queries }),
            &["modelCode", "moduleCode"],
        )
        .await
    }

    /// 批量查询员工档案标签（dws `hrbrain +profile-labels` / `hrbrain profile labels`）。
    ///
    /// 参数 `{staffIds, allLabel?}`（`all_label` 为 `Some` 时发送）；每项需有唯一 workNo / staffId / userId。
    pub async fn list_profile_labels(
        &self,
        staff_ids: &[String],
        all_label: Option<bool>,
    ) -> ApiResult {
        let ids = clean_values(&csv_values(staff_ids));
        if ids.is_empty() {
            return ApiResult::err(&verr("--staff-ids 必须包含一个或多个非空员工工号"));
        }
        let mut a = json!({ "staffIds": ids });
        if let Some(b) = all_label {
            a["allLabel"] = json!(b);
        }
        self.hrbrain_collection("get_profile_label", a, &["workNo", "staffId", "userId"])
            .await
    }

    /// 查询员工公司内职业历程（dws `hrbrain +profile-career` / `hrbrain profile career`）。
    ///
    /// 参数 `{workNo}`；每项需有唯一 careerId / id / workNo。返回 `{count, items}`。
    pub async fn get_profile_career(&self, work_no: &str) -> ApiResult {
        if work_no.trim().is_empty() {
            return ApiResult::err(&verr("--work-no 不能为空"));
        }
        self.hrbrain_collection(
            "get_employee_career",
            json!({ "workNo": work_no }),
            &["careerId", "id", "workNo"],
        )
        .await
    }

    /// 查询员工历史绩效记录（dws `hrbrain +profile-performance` / `hrbrain profile performance`）。
    ///
    /// 参数 `{workNo}`；每项需有唯一 performanceId / id / workNo。返回 `{count, items}`。
    pub async fn list_profile_performance(&self, work_no: &str) -> ApiResult {
        if work_no.trim().is_empty() {
            return ApiResult::err(&verr("--work-no 不能为空"));
        }
        self.hrbrain_collection(
            "get_employee_performance",
            json!({ "workNo": work_no }),
            &["performanceId", "id", "workNo"],
        )
        .await
    }

    /// 按关键词、部门、职务、职级或人才池搜索员工（dws `hrbrain +search-employees` / `hrbrain search employees`）。
    ///
    /// 至少提供一个过滤条件（禁止无条件枚举组织人员）。参数
    /// `{currentPage, pageSize, keyword?, deptName?, positionName?, jobLevel?, poolCode?}`。
    pub async fn search_employees(&self, o: HrbrainSearchEmployeesOptions) -> ApiResult {
        let any = [
            &o.keyword,
            &o.dept_name,
            &o.position_name,
            &o.job_level,
            &o.pool_code,
        ]
        .iter()
        .any(|v| v.as_deref().is_some_and(|s| !s.trim().is_empty()));
        if !any {
            return ApiResult::err(&verr(
                "至少提供一个员工搜索过滤条件（keyword、dept-name、position-name、job-level、pool-code），禁止无条件枚举组织人员",
            ));
        }
        let (page, size) = match validate_page(o.page, o.page_size) {
            Ok(v) => v,
            Err(e) => return ApiResult::err(&e),
        };
        let mut a = Map::new();
        a.insert("currentPage".into(), json!(page));
        a.insert("pageSize".into(), json!(size));
        add_optional(&mut a, &o.keyword, "keyword");
        add_optional(&mut a, &o.dept_name, "deptName");
        add_optional(&mut a, &o.position_name, "positionName");
        add_optional(&mut a, &o.job_level, "jobLevel");
        add_optional(&mut a, &o.pool_code, "poolCode");
        self.hrbrain_page(
            "search_employees",
            Value::Object(a),
            page,
            size,
            &["workNo", "staffId", "userId"],
        )
        .await
    }

    /// 使用高级条件表达式搜索员工
    /// （dws `hrbrain +search-employees-structured` / `hrbrain search employees-structured`）。
    ///
    /// 参数 `{originJson（规范化后的 JSON 字符串）, fields, currentPage, pageSize, orderByClauses?}`。
    pub async fn search_employees_structured(
        &self,
        o: HrbrainSearchStructuredOptions,
    ) -> ApiResult {
        let (page, size) = match validate_page(o.page, o.page_size) {
            Ok(v) => v,
            Err(e) => return ApiResult::err(&e),
        };
        let origin = match json_object(&o.origin_json, "--origin-json") {
            Ok(v) => v,
            Err(e) => return ApiResult::err(&e),
        };
        let fields = match json_array(&o.fields, "--fields") {
            Ok(v) => v,
            Err(e) => return ApiResult::err(&e),
        };
        let mut a = Map::new();
        a.insert(
            "originJson".into(),
            json!(serde_json::to_string(&sort_keys(Value::Object(origin))).unwrap_or_default()),
        );
        a.insert("fields".into(), Value::Array(fields));
        a.insert("currentPage".into(), json!(page));
        a.insert("pageSize".into(), json!(size));
        if let Some(ob) = &o.order_by {
            a.insert("orderByClauses".into(), json!(csv_values(ob)));
        }
        self.hrbrain_page(
            "search_employees_structured",
            Value::Object(a),
            page,
            size,
            &["workNo", "staffId", "userId"],
        )
        .await
    }

    /// 获取当前身份可用的高级人才搜索字段（dws `hrbrain +search-fields` / `hrbrain search fields`）。
    ///
    /// 参数 `{}`；每项需有唯一 fieldCode / code / value。返回 `{count, items}`。
    pub async fn search_fields(&self) -> ApiResult {
        self.hrbrain_collection(
            "get_search_fields",
            json!({}),
            &["fieldCode", "code", "value"],
        )
        .await
    }
}
