//! dws `agoal`（钉钉 Agoal：战略解码、经营合约、计分卡、用户目标、周月报、目标模板）原生移植。
//!
//! - 快捷命令（`internal/shortcut/agoal/agoal.go`）：`+report-statistics-list`、`+obj-template-list`、
//!   `+contract-fields`、`+user-rules`、`+report-submit-detail`，严格响应校验 + 投影。
//!   dws 里另外 11 个快捷命令（`+strategy-list` 等）标记为 unavailable、执行即报错，
//!   这里用同一 MCP 工具的原子命令（下一条）提供，不再单独生成“总是失败”的方法。
//! - 原子命令（`internal/helpers/agoal.go`，`dws agoal <组> <命令>`）：参数原样映射到 MCP 工具，
//!   结果透传；与快捷命令重名的原子命令加 `_atomic` 后缀。
//!
//! 产品 ID `agoal`。
use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone};
use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::{DtError, DtResult};
use crate::products::oa::common::{cst, done, fail, rerr, verr};

const P: &str = "agoal";

type Obj = Map<String, Value>;

/// `agoal +obj-template-list`
#[derive(Debug, Clone, Default)]
pub struct AgoalObjTemplateListOptions {
    /// 模板关键词（显式给出时原样传，空串也传）
    pub keyword: Option<String>,
    /// 页码，>= 1（默认 1）
    pub page: Option<i64>,
    /// 每页 1-100（默认 20）
    pub page_size: Option<i64>,
}

/// `agoal +report-submit-detail`
#[derive(Debug, Clone, Default)]
pub struct AgoalSubmitDetailOptions {
    /// 周月报规则模板 ID（必填）
    pub template_id: String,
    /// `ON_TIME` | `LATE` | `NOT_SUBMITTED`（必填，忽略大小写）
    pub submit_state: String,
    /// `YYYY-MM-DD` 或 RFC3339（按东八区取日期）
    pub query_date: Option<String>,
    /// 人员名称关键词（本地筛选：有界全量遍历后过滤再分页）
    pub keyword: Option<String>,
    /// 页码，>= 1（默认 1）
    pub page: Option<i64>,
    /// 每页 1-100（默认 20）
    pub page_size: Option<i64>,
}

/// `agoal report submit-detail`（原子命令）
#[derive(Debug, Clone, Default)]
pub struct AgoalSubmitDetailAtomicOptions {
    /// 规则模板 ID（必填）
    pub template_id: String,
    /// `ON_TIME` | `LATE` | `NOT_SUBMITTED`（必填，原样传）
    pub submit_state: String,
    /// ISO-8601 时间，转成东八区 `YYYY-MM-DD`
    pub query_date: Option<String>,
    /// 页码（0 / 省略不传）
    pub page: Option<i64>,
    /// 每页数量（0 / 省略不传）
    pub page_size: Option<i64>,
    /// 员工名称关键词
    pub keyword: Option<String>,
    pub request_id: Option<String>,
}

/// `agoal scorecard update`
#[derive(Debug, Clone, Default)]
pub struct AgoalScorecardUpdateOptions {
    /// 部门 ID（必填）
    pub dept_id: String,
    /// ISO-8601 周期起始时间（必填），转毫秒
    pub selected_time: String,
    /// 计分卡 ID（必填）
    pub id: String,
    /// `MONTHLY` | `QUARTERLY`（必填）
    pub tracking_period_type: String,
    /// 内容 JSON 数组（必填）
    pub content: String,
    pub request_id: Option<String>,
}

/// `agoal contract update`
#[derive(Debug, Clone, Default)]
pub struct AgoalContractUpdateOptions {
    /// 经营合约 ID（必填）
    pub contract_id: String,
    /// 维度 JSON 数组（必填）
    pub dimensions: String,
    /// 审批配置 JSON 字符串（原样传）
    pub audit_config: Option<String>,
    /// 合约模板 JSON 字符串（原样传）
    pub objective_template: Option<String>,
    pub request_id: Option<String>,
}

/// `agoal obj-template create-or-update`
#[derive(Debug, Clone, Default)]
pub struct AgoalObjTemplateUpsertOptions {
    /// 维度 JSON 字符串（必填，原样作为字符串传）
    pub dimensions: String,
    /// 更新时的模板 ID
    pub template_id: Option<String>,
    /// 新增时的模板标题
    pub title: Option<String>,
    /// 是否启用目标权重（Some 才传）
    pub objective_weight: Option<bool>,
    /// 是否启用维度权重
    pub dimension_weight: Option<bool>,
    /// 维度是否参与计算
    pub compute_by_weight: Option<bool>,
    pub request_id: Option<String>,
}

/// 原子命令的分页 / 关键词 / requestId（`report list-statistics`、`obj-template list`、
/// `scorecard search-entities` 共用）。
#[derive(Debug, Clone, Default)]
pub struct AgoalPageOptions {
    pub keyword: Option<String>,
    /// 0 / 省略不传
    pub page: Option<i64>,
    /// 0 / 省略不传
    pub page_size: Option<i64>,
    pub request_id: Option<String>,
}

/* ---------------- 响应校验（dws requireAgoalSuccess / requireAgoalList） ---------------- */

fn go_sprint(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => match n.as_f64() {
            Some(f) if f.fract() == 0.0 && f.abs() < 1e21 => format!("{}", f as i64),
            _ => n.to_string(),
        },
        other => other.to_string(),
    }
}

fn require_success<'a>(data: &'a Value, op: &str) -> DtResult<&'a Obj> {
    let m = match data {
        Value::Object(m) if !m.is_empty() => m,
        _ => {
            return Err(rerr(
                "empty_tool_response",
                "服务返回空响应，无法证明查询成功或结果确实为空",
            ))
        }
    };
    let _ = op;
    match m.get("success") {
        None => return Err(rerr("missing_success", "响应缺少 success 布尔终态")),
        Some(Value::Bool(true)) => {}
        Some(Value::Bool(false)) => {
            let msg = m
                .get("message")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("服务明确返回 success=false");
            return Err(rerr("remote_failure", msg));
        }
        Some(_) => return Err(rerr("malformed_success", "响应 success 字段不是布尔值")),
    }
    for k in ["error", "errorCode", "error_code"] {
        if let Some(v) = m.get(k) {
            if v.is_null() {
                continue;
            }
            let s = go_sprint(v);
            if !s.trim().is_empty() && s != "0" {
                return Err(rerr(
                    "conflicting_error",
                    format!("响应 success 与 {k} 错误字段冲突"),
                ));
            }
        }
    }
    Ok(m)
}

use crate::products::common::first_str;

fn require_list(v: Option<&Value>, id_keys: &[&str]) -> DtResult<Vec<Obj>> {
    let Some(Value::Array(a)) = v else {
        return Err(rerr("malformed_collection", "成功响应的业务集合不是数组"));
    };
    let mut out = Vec::with_capacity(a.len());
    for (i, it) in a.iter().enumerate() {
        let Value::Object(m) = it else {
            return Err(rerr("malformed_item", format!("业务集合第 {i} 项不是对象")));
        };
        if first_str(m, id_keys).is_empty() {
            return Err(rerr(
                "missing_item_id",
                format!("业务集合第 {i} 项缺少稳定身份字段"),
            ));
        }
        out.push(m.clone());
    }
    Ok(out)
}

/// dws `agoalNonNegativeInt`。
fn non_neg_int(v: Option<&Value>) -> Option<i64> {
    let Some(Value::Number(n)) = v else {
        return None;
    };
    if let Some(i) = n.as_i64() {
        return (i >= 0).then_some(i);
    }
    if n.is_u64() {
        return None;
    }
    let f = n.as_f64()?;
    (f >= 0.0 && f.fract() == 0.0 && f < 9.2e18).then_some(f as i64)
}

fn page_facts(
    content: &Obj,
    want_page: i64,
    want_size: i64,
    items: usize,
) -> DtResult<(i64, i64, i64)> {
    let (Some(page), Some(size), Some(total)) = (
        non_neg_int(content.get("page")),
        non_neg_int(content.get("pageSize")),
        non_neg_int(content.get("totalCount")),
    ) else {
        return Err(rerr(
            "malformed_pagination",
            "分页响应缺少非负整数 page/pageSize/totalCount",
        ));
    };
    if page != want_page || size != want_size {
        return Err(rerr("pagination_mismatch", "服务端分页回显与请求不一致"));
    }
    if total < items as i64 {
        return Err(rerr("impossible_total", "totalCount 小于当前页记录数"));
    }
    Ok((page, size, total))
}

fn filter_items(items: Vec<Obj>, keyword: &str, keys: &[&str]) -> Vec<Obj> {
    let kw = keyword.trim().to_lowercase();
    if kw.is_empty() {
        return items;
    }
    items
        .into_iter()
        .filter(|it| {
            keys.iter().any(|k| {
                it.get(*k)
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.to_lowercase().contains(&kw))
            })
        })
        .collect()
}

fn check_page(page: i64, size: i64) -> DtResult<()> {
    if page < 1 {
        return Err(verr("--page 必须大于等于 1"));
    }
    if !(1..=100).contains(&size) {
        return Err(verr("--page-size 必须在 1 到 100 之间"));
    }
    Ok(())
}

/// dws `normalizeAgoalQueryDate`：`YYYY-MM-DD` 原样，RFC3339 转东八区日期。
pub(crate) fn normalize_query_date(v: &str) -> DtResult<String> {
    let v = v.trim();
    if let Ok(d) = NaiveDate::parse_from_str(v, "%Y-%m-%d") {
        if v.len() == 10 {
            return Ok(d.format("%Y-%m-%d").to_string());
        }
    }
    if let Ok(t) = DateTime::parse_from_rfc3339(v) {
        return Ok(t.with_timezone(&cst()).format("%Y-%m-%d").to_string());
    }
    Err(verr("--query-date 必须是 YYYY-MM-DD 或 RFC3339 时间"))
}

/// dws helpers `parseISO8601ToMillis`：RFC3339 / 无时区（东八区）/ 仅日期。
pub(crate) fn iso_to_millis(flag: &str, v: &str) -> DtResult<i64> {
    if let Ok(t) = DateTime::parse_from_rfc3339(v) {
        return Ok(t.timestamp_millis());
    }
    for f in ["%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M:%S"] {
        if let Ok(n) = NaiveDateTime::parse_from_str(v, f) {
            if let Some(t) = cst().from_local_datetime(&n).single() {
                return Ok(t.timestamp_millis());
            }
        }
    }
    if let Ok(d) = NaiveDate::parse_from_str(v, "%Y-%m-%d") {
        if let Some(t) = cst()
            .from_local_datetime(&d.and_hms_opt(0, 0, 0).unwrap())
            .single()
        {
            return Ok(t.timestamp_millis());
        }
    }
    Err(verr(format!(
        "--{flag}: invalid ISO-8601 time format {v:?}, expected e.g. \"2026-01-01T00:00:00+08:00\""
    )))
}

/// dws `parseCSVValues`：JSON 字符串数组或逗号分隔，去空白去空项。
fn csv_values(raw: &str) -> Vec<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return vec![];
    }
    let mut body = raw;
    if raw.starts_with('[') && raw.ends_with(']') {
        if let Ok(v) = serde_json::from_str::<Vec<String>>(raw) {
            return v
                .iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
        body = raw[1..raw.len() - 1].trim();
    }
    body.split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// dws `validateRequiredFlags`：去空白后非空。
fn req(v: &str, flag: &str) -> DtResult<String> {
    let t = v.trim();
    if t.is_empty() {
        Err(verr(format!("required flag(s) \"{flag}\" not set"))
            .with_code("missing_required_flags"))
    } else {
        Ok(v.to_string())
    }
}

fn json_array(flag: &str, raw: &str) -> DtResult<Value> {
    match serde_json::from_str::<Value>(raw) {
        Ok(v @ Value::Array(_)) => Ok(v),
        Ok(_) => Err(verr(format!(
            "--{flag} must be a valid JSON array: 不是数组"
        ))),
        Err(e) => Err(verr(format!("--{flag} must be a valid JSON array: {e}"))),
    }
}

fn put_opt(a: &mut Obj, key: &str, v: &Option<String>) {
    if let Some(s) = v.as_deref().filter(|s| !s.is_empty()) {
        a.insert(key.into(), json!(s));
    }
}

fn put_nonzero(a: &mut Obj, key: &str, v: Option<i64>) {
    if let Some(n) = v.filter(|n| *n != 0) {
        a.insert(key.into(), json!(n));
    }
}

fn submission_identity(it: &Obj) -> String {
    let r = first_str(it, &["reportId"]);
    if !r.is_empty() {
        return format!("report:{r}");
    }
    let u = it.get("user").and_then(Value::as_object);
    format!(
        "user:{}",
        u.map(|u| first_str(u, &["dingUserId", "id"]))
            .unwrap_or_default()
    )
}

/// dws `requireAgoalSubmissionList`：校验稳定用户身份并只投影审阅过的人员字段。
fn submission_list(v: Option<&Value>) -> DtResult<Vec<Obj>> {
    let Some(Value::Array(a)) = v else {
        return Err(rerr("malformed_collection", "成功响应 result 不是数组"));
    };
    let mut out = Vec::with_capacity(a.len());
    for (i, it) in a.iter().enumerate() {
        let Value::Object(m) = it else {
            return Err(rerr(
                "malformed_item",
                format!("人员提交详情第 {i} 项不是对象"),
            ));
        };
        let user = match m.get("user") {
            Some(Value::Object(u)) if !first_str(u, &["dingUserId", "id"]).is_empty() => u,
            _ => {
                return Err(rerr(
                    "missing_item_id",
                    format!("人员提交详情第 {i} 项缺少稳定用户身份"),
                ))
            }
        };
        let mut pu = Obj::new();
        for k in ["dingUserId", "id", "name", "workNo"] {
            if let Some(v) = user.get(k) {
                pu.insert(k.into(), v.clone());
            }
        }
        let mut p = Obj::new();
        p.insert("user".into(), Value::Object(pu));
        for k in ["reportId", "publishTime"] {
            if let Some(v) = m.get(k) {
                p.insert(k.into(), v.clone());
            }
        }
        out.push(p);
    }
    Ok(out)
}

const SUBMISSION_READ_PAGE_SIZE: i64 = 100;
const SUBMISSION_MAX_PAGES: i64 = 20;

impl DingTalkBot {
    async fn agoal_call(&self, tool: &str, args: Value) -> DtResult<Value> {
        self.caller().call(P, tool, args).await
    }

    async fn agoal_leaf_read(&self, tool: &str, args: DtResult<Obj>) -> ApiResult {
        match args {
            Ok(a) => self.read(P, tool, Value::Object(a)).await,
            Err(e) => fail(P, tool, e),
        }
    }

    async fn agoal_leaf_write(&self, label: &str, tool: &str, args: DtResult<Obj>) -> ApiResult {
        let to = args
            .as_ref()
            .ok()
            .map(|a| {
                let mut t = Obj::new();
                for k in ["profileId", "contractId", "id", "templateId", "deptId"] {
                    if let Some(v) = a.get(k) {
                        t.insert(k.into(), v.clone());
                    }
                }
                Value::Object(t)
            })
            .unwrap_or(Value::Null);
        self.write(
            WriteMeta::new(label).to(to),
            P,
            tool,
            args.map(Value::Object),
        )
        .await
    }

    /* ---------------- 快捷命令 ---------------- */

    /// 查询周月报规则提交统计（dws `agoal +report-statistics-list`）。
    ///
    /// `keyword` 为 `Some` 时原样传（空串也传）。返回 `{count, statistics}`，每项必须有 `templateId`。
    pub async fn agoal_report_statistics(&self, keyword: Option<&str>) -> ApiResult {
        let tool = "list_report_statistics";
        let mut a = Obj::new();
        if let Some(k) = keyword {
            a.insert("keyword".into(), json!(k));
        }
        let r = async {
            let raw = self.agoal_call(tool, Value::Object(a)).await?;
            let m = require_success(&raw, tool)?;
            let items = require_list(m.get("content"), &["templateId"])?;
            Ok::<_, DtError>(json!({ "count": items.len(), "statistics": items }))
        }
        .await;
        match r {
            Ok(d) => done(P, tool, d),
            Err(e) => fail(P, tool, e),
        }
    }

    /// 分页查询 Agoal 目标模板（dws `agoal +obj-template-list`）。
    ///
    /// 返回 `{count, templates, page, pageSize, totalCount}`；服务端分页回显必须与请求一致。
    pub async fn agoal_obj_templates(&self, o: AgoalObjTemplateListOptions) -> ApiResult {
        let tool = "list_obj_template";
        let page = o.page.unwrap_or(1);
        let size = o.page_size.unwrap_or(20);
        if let Err(e) = check_page(page, size) {
            return fail(P, tool, e);
        }
        let mut a = Obj::new();
        a.insert("page".into(), json!(page));
        a.insert("pageSize".into(), json!(size));
        if let Some(k) = &o.keyword {
            a.insert("keyword".into(), json!(k));
        }
        let r = async {
            let raw = self.agoal_call(tool, Value::Object(a)).await?;
            let m = require_success(&raw, tool)?;
            let Some(Value::Object(content)) = m.get("content") else {
                return Err(rerr(
                    "malformed_business_result",
                    "成功响应 content 不是分页对象",
                ));
            };
            let items = require_list(content.get("result"), &["id", "templateId"])?;
            let (p, s, t) = page_facts(content, page, size, items.len())?;
            Ok(json!({ "count": items.len(), "templates": items, "page": p, "pageSize": s, "totalCount": t }))
        }
        .await;
        match r {
            Ok(d) => done(P, tool, d),
            Err(e) => fail(P, tool, e),
        }
    }

    /// 查询经营合约字段配置（dws `agoal +contract-fields`）。
    ///
    /// `keyword` 在本地对 `id/code/title/category/type` 做大小写不敏感筛选。返回 `{count, fields}`。
    pub async fn agoal_contract_fields(&self, keyword: Option<&str>) -> ApiResult {
        let tool = "list_op_contract_fields";
        let r = async {
            let raw = self.agoal_call(tool, json!({})).await?;
            let m = require_success(&raw, tool)?;
            let items = require_list(m.get("content"), &["id"])?;
            let items = filter_items(
                items,
                keyword.unwrap_or(""),
                &["id", "code", "title", "category", "type"],
            );
            Ok::<_, DtError>(json!({ "count": items.len(), "fields": items }))
        }
        .await;
        match r {
            Ok(d) => done(P, tool, d),
            Err(e) => fail(P, tool, e),
        }
    }

    /// 查询用户 Agoal 规则周期（dws `agoal +user-rules`）。
    ///
    /// `user_id` 为 `Some` 时传 `dingUserId`（省略查本人）；`rule_id` 在本地精确筛选。返回 `{count, rules}`。
    pub async fn agoal_user_rules(
        &self,
        user_id: Option<&str>,
        rule_id: Option<&str>,
    ) -> ApiResult {
        let tool = "get_user_rules";
        let mut a = Obj::new();
        if let Some(u) = user_id {
            a.insert("dingUserId".into(), json!(u));
        }
        let r = async {
            let raw = self.agoal_call(tool, Value::Object(a)).await?;
            let m = require_success(&raw, tool)?;
            let Some(Value::Object(content)) = m.get("content") else {
                return Err(rerr(
                    "malformed_business_result",
                    "成功响应 content 不是规则对象",
                ));
            };
            let mut rules = require_list(content.get("rules"), &["id"])?;
            let want = rule_id.unwrap_or("").trim();
            if !want.is_empty() {
                rules.retain(|r| first_str(r, &["id"]) == want);
            }
            Ok(json!({ "count": rules.len(), "rules": rules }))
        }
        .await;
        match r {
            Ok(d) => done(P, tool, d),
            Err(e) => fail(P, tool, e),
        }
    }

    /// 分页查询周月报人员提交详情（dws `agoal +report-submit-detail`）。
    ///
    /// 不带 `keyword` 时读请求页；带 `keyword` 时（服务端忽略该参数）以 100 条/页、最多 20 页
    /// 全量遍历（校验 totalCount 不变、无重复、不空转），按 `user.name` 本地筛选后再按 page/pageSize 切片。
    /// 返回 `{count, submissions, page, pageSize, totalCount}`，人员只投影 `dingUserId/id/name/workNo`。
    pub async fn agoal_report_submit_detail(&self, o: AgoalSubmitDetailOptions) -> ApiResult {
        let tool = "get_submit_detail";
        match self.agoal_submit_inner(o).await {
            Ok(d) => done(P, tool, d),
            Err(e) => fail(P, tool, e),
        }
    }

    async fn agoal_submit_inner(&self, o: AgoalSubmitDetailOptions) -> DtResult<Value> {
        let page = o.page.unwrap_or(1);
        let size = o.page_size.unwrap_or(20);
        if o.template_id.trim().is_empty() {
            return Err(verr("--template-id 不能为空"));
        }
        let state = o.submit_state.trim().to_uppercase();
        if !["ON_TIME", "LATE", "NOT_SUBMITTED"].contains(&state.as_str()) {
            return Err(verr("--submit-state 必须是 ON_TIME / LATE / NOT_SUBMITTED"));
        }
        check_page(page, size)?;
        let mut base = Obj::new();
        base.insert("templateId".into(), json!(o.template_id));
        base.insert("submitState".into(), json!(state));
        if let Some(d) = &o.query_date {
            base.insert("queryDate".into(), json!(normalize_query_date(d)?));
        }
        let kw = o.keyword.as_deref().unwrap_or("").trim().to_string();
        if kw.is_empty() {
            let (items, total) = self.agoal_submit_page(&base, page, size).await?;
            return Ok(
                json!({ "count": items.len(), "submissions": items, "page": page, "pageSize": size, "totalCount": total }),
            );
        }
        let mut all: Vec<Obj> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut want_total: i64 = -1;
        let mut complete = false;
        for p in 1..=SUBMISSION_MAX_PAGES {
            let (items, total) = self
                .agoal_submit_page(&base, p, SUBMISSION_READ_PAGE_SIZE)
                .await?;
            if want_total < 0 {
                want_total = total;
            } else if total != want_total {
                return Err(rerr(
                    "pagination_total_changed",
                    "分页遍历期间 totalCount 发生变化",
                ));
            }
            let empty = items.is_empty();
            for it in items {
                if !seen.insert(submission_identity(&it)) {
                    return Err(rerr("pagination_duplicate", "分页遍历出现重复人员提交身份"));
                }
                all.push(it);
            }
            if all.len() as i64 == want_total {
                complete = true;
                break;
            }
            if empty {
                return Err(rerr(
                    "pagination_stall",
                    "尚有记录时服务返回空页，分页无法推进",
                ));
            }
        }
        if !complete {
            return Err(rerr("readback_page_limit", "人员提交详情超过有界分页上限"));
        }
        let kwl = kw.to_lowercase();
        let filtered: Vec<Obj> = all
            .into_iter()
            .filter(|it| {
                it.get("user")
                    .and_then(Value::as_object)
                    .is_some_and(|u| first_str(u, &["name"]).to_lowercase().contains(&kwl))
            })
            .collect();
        let n = filtered.len();
        let ps = size as usize;
        let off = (page - 1) as usize;
        let start = if off <= n / ps { off * ps } else { n };
        let end = (start + ps).min(n);
        let items = &filtered[start.min(n)..end];
        Ok(
            json!({ "count": items.len(), "submissions": items, "page": page, "pageSize": size, "totalCount": n }),
        )
    }

    async fn agoal_submit_page(
        &self,
        base: &Obj,
        page: i64,
        size: i64,
    ) -> DtResult<(Vec<Obj>, i64)> {
        let tool = "get_submit_detail";
        let mut a = base.clone();
        a.insert("page".into(), json!(page));
        a.insert("pageSize".into(), json!(size));
        let raw = self.agoal_call(tool, Value::Object(a)).await?;
        let m = require_success(&raw, tool)?;
        let Some(Value::Object(content)) = m.get("content") else {
            return Err(rerr(
                "malformed_business_result",
                "成功响应 content 不是分页对象",
            ));
        };
        let items = submission_list(content.get("result"))?;
        let (_, _, total) = page_facts(content, page, size, items.len())?;
        Ok((items, total))
    }

    /* ---------------- 原子命令（dws agoal <组> <命令>） ---------------- */

    /// 获取战略解码列表（dws `agoal strategy list`）。`scope_type`：`DEPT` | `PERSONAL`。
    pub async fn agoal_strategy_list(
        &self,
        scope_type: &str,
        scope_id: &str,
        request_id: Option<&str>,
    ) -> ApiResult {
        let args = (|| {
            let mut a = Obj::new();
            a.insert("scopeType".into(), json!(req(scope_type, "scope-type")?));
            a.insert("openId".into(), json!(req(scope_id, "scope-id")?));
            put_opt(&mut a, "requestId", &request_id.map(String::from));
            Ok(a)
        })();
        self.agoal_leaf_read("list_strategy_decodings", args).await
    }

    /// 获取战略解码详情（dws `agoal strategy detail`）。
    pub async fn agoal_strategy_detail(
        &self,
        profile_id: &str,
        request_id: Option<&str>,
    ) -> ApiResult {
        let args = (|| {
            let mut a = Obj::new();
            a.insert("profileId".into(), json!(req(profile_id, "profile-id")?));
            put_opt(&mut a, "requestId", &request_id.map(String::from));
            Ok(a)
        })();
        self.agoal_leaf_read("get_strategy_decoding_detail", args)
            .await
    }

    /// 更新战略解码（dws `agoal strategy update`，覆盖写）。`content` 为实体 JSON 数组。
    pub async fn agoal_strategy_update(
        &self,
        profile_id: &str,
        content: &str,
        request_id: Option<&str>,
    ) -> ApiResult {
        let args = (|| {
            let profile = req(profile_id, "profile-id")?;
            let content = json_array("content", &req(content, "content")?)?;
            let mut a = Obj::new();
            a.insert("profileId".into(), json!(profile));
            a.insert("content".into(), content);
            put_opt(&mut a, "requestId", &request_id.map(String::from));
            Ok(a)
        })();
        self.agoal_leaf_write("更新战略解码", "update_strategy_decoding", args)
            .await
    }

    /// 获取经营合约列表（dws `agoal contract list`）。`scope_type`：`DEPT` | `PERSONAL`。
    pub async fn agoal_contract_list(
        &self,
        scope_type: &str,
        scope_id: &str,
        request_id: Option<&str>,
    ) -> ApiResult {
        let args = (|| {
            let mut a = Obj::new();
            a.insert("scopeType".into(), json!(req(scope_type, "scope-type")?));
            a.insert("openId".into(), json!(req(scope_id, "scope-id")?));
            put_opt(&mut a, "requestId", &request_id.map(String::from));
            Ok(a)
        })();
        self.agoal_leaf_read("list_op_contracts", args).await
    }

    /// 获取经营合约字段列表（dws `agoal contract fields`，原子命令，结果透传）。
    pub async fn agoal_contract_fields_atomic(&self, request_id: Option<&str>) -> ApiResult {
        let mut a = Obj::new();
        put_opt(&mut a, "requestId", &request_id.map(String::from));
        self.agoal_leaf_read("list_op_contract_fields", Ok(a)).await
    }

    /// 获取经营合约详情（dws `agoal contract detail`）。
    pub async fn agoal_contract_detail(
        &self,
        contract_id: &str,
        request_id: Option<&str>,
    ) -> ApiResult {
        let args = (|| {
            let mut a = Obj::new();
            a.insert("contractId".into(), json!(req(contract_id, "contract-id")?));
            put_opt(&mut a, "requestId", &request_id.map(String::from));
            Ok(a)
        })();
        self.agoal_leaf_read("get_op_contract_detail", args).await
    }

    /// 更新经营合约（dws `agoal contract update`，覆盖写）。
    pub async fn agoal_contract_update(&self, o: AgoalContractUpdateOptions) -> ApiResult {
        let args = (|| {
            let id = req(&o.contract_id, "contract-id")?;
            let dims = json_array("dimensions", &req(&o.dimensions, "dimensions")?)?;
            let mut a = Obj::new();
            a.insert("contractId".into(), json!(id));
            a.insert("dimensions".into(), dims);
            put_opt(&mut a, "requestId", &o.request_id);
            put_opt(&mut a, "auditConfig", &o.audit_config);
            put_opt(&mut a, "objectiveTemplate", &o.objective_template);
            Ok(a)
        })();
        self.agoal_leaf_write("更新经营合约", "update_op_contract", args)
            .await
    }

    /// 获取计分卡详情（dws `agoal scorecard detail`）。`selected_time` 为 ISO-8601，转毫秒。
    pub async fn agoal_scorecard_detail(
        &self,
        selected_time: &str,
        dept_id: &str,
        request_id: Option<&str>,
    ) -> ApiResult {
        let args = (|| {
            let t = req(selected_time, "selected-time")?;
            let d = req(dept_id, "dept-id")?;
            let mut a = Obj::new();
            a.insert(
                "selectedTime".into(),
                json!(iso_to_millis("selected-time", &t)?),
            );
            a.insert("deptId".into(), json!(d));
            put_opt(&mut a, "requestId", &request_id.map(String::from));
            Ok(a)
        })();
        self.agoal_leaf_read("get_score_card_detail", args).await
    }

    /// 获取计分卡实体详情（dws `agoal scorecard entity-detail`）。
    pub async fn agoal_scorecard_entity_detail(
        &self,
        sc_id: &str,
        entity_id: &str,
        request_id: Option<&str>,
    ) -> ApiResult {
        let args = (|| {
            let mut a = Obj::new();
            a.insert("scId".into(), json!(req(sc_id, "sc-id")?));
            a.insert("entityId".into(), json!(req(entity_id, "entity-id")?));
            put_opt(&mut a, "requestId", &request_id.map(String::from));
            Ok(a)
        })();
        self.agoal_leaf_read("get_score_card_entity_detail", args)
            .await
    }

    /// 更新计分卡（dws `agoal scorecard update`）。
    pub async fn agoal_scorecard_update(&self, o: AgoalScorecardUpdateOptions) -> ApiResult {
        let args = (|| {
            let dept = req(&o.dept_id, "dept-id")?;
            let t = req(&o.selected_time, "selected-time")?;
            let id = req(&o.id, "id")?;
            let tp = req(&o.tracking_period_type, "tracking-period-type")?;
            let c = req(&o.content, "content")?;
            let ms = iso_to_millis("selected-time", &t)?;
            let content = json_array("content", &c)?;
            let mut a = Obj::new();
            a.insert("deptId".into(), json!(dept));
            a.insert("selectedTime".into(), json!(ms));
            a.insert("id".into(), json!(id));
            a.insert("trackingPeriodType".into(), json!(tp));
            a.insert("content".into(), content);
            put_opt(&mut a, "requestId", &o.request_id);
            Ok(a)
        })();
        self.agoal_leaf_write("更新计分卡", "update_score_card", args)
            .await
    }

    /// 搜索计分卡指标与关键事项（dws `agoal scorecard search-entities`）。`keyword` 必填。
    pub async fn agoal_scorecard_search_entities(&self, o: AgoalPageOptions) -> ApiResult {
        let args = (|| {
            let mut a = Obj::new();
            a.insert(
                "keyword".into(),
                json!(req(o.keyword.as_deref().unwrap_or(""), "keyword")?),
            );
            put_opt(&mut a, "requestId", &o.request_id);
            put_nonzero(&mut a, "page", o.page);
            put_nonzero(&mut a, "pageSize", o.page_size);
            Ok(a)
        })();
        self.agoal_leaf_read("search_score_card_entities", args)
            .await
    }

    /// 获取用户的规则周期列表（dws `agoal user rules`，原子命令，结果透传）。
    pub async fn agoal_user_rules_atomic(
        &self,
        user_id: Option<&str>,
        request_id: Option<&str>,
    ) -> ApiResult {
        let mut a = Obj::new();
        put_opt(&mut a, "dingUserId", &user_id.map(String::from));
        put_opt(&mut a, "requestId", &request_id.map(String::from));
        self.agoal_leaf_read("get_user_rules", Ok(a)).await
    }

    /// 查询用户目标列表（dws `agoal user objectives`）。`period_ids` 为逗号分隔或 JSON 数组。
    pub async fn agoal_user_objectives(
        &self,
        user_id: &str,
        rule_id: &str,
        period_ids: &str,
        request_id: Option<&str>,
    ) -> ApiResult {
        let args = (|| {
            let u = req(user_id, "user-id")?;
            let r = req(rule_id, "rule-id")?;
            let p = req(period_ids, "period-ids")?;
            let mut a = Obj::new();
            a.insert("dingUserId".into(), json!(u));
            a.insert("objectiveRuleId".into(), json!(r));
            a.insert("periodIds".into(), json!(csv_values(&p)));
            put_opt(&mut a, "requestId", &request_id.map(String::from));
            Ok(a)
        })();
        self.agoal_leaf_read("list_user_objectives", args).await
    }

    /// 获取周月报数据跟催列表（dws `agoal report list-statistics`，原子命令，结果透传）。
    pub async fn agoal_report_statistics_atomic(&self, o: AgoalPageOptions) -> ApiResult {
        let mut a = Obj::new();
        put_opt(&mut a, "requestId", &o.request_id);
        put_opt(&mut a, "keyword", &o.keyword);
        self.agoal_leaf_read("list_report_statistics", Ok(a)).await
    }

    /// 获取周月报规则提交详情（dws `agoal report submit-detail`，原子命令，结果透传）。
    pub async fn agoal_report_submit_detail_atomic(
        &self,
        o: AgoalSubmitDetailAtomicOptions,
    ) -> ApiResult {
        let args = (|| {
            let t = req(&o.template_id, "template-id")?;
            let s = req(&o.submit_state, "submit-state")?;
            let mut a = Obj::new();
            a.insert("templateId".into(), json!(t));
            a.insert("submitState".into(), json!(s));
            put_opt(&mut a, "requestId", &o.request_id);
            if let Some(d) = o.query_date.as_deref().filter(|d| !d.is_empty()) {
                let ms = iso_to_millis("query-date", d)?;
                let day = cst()
                    .timestamp_millis_opt(ms)
                    .single()
                    .map(|t| t.format("%Y-%m-%d").to_string())
                    .unwrap_or_default();
                a.insert("queryDate".into(), json!(day));
            }
            put_nonzero(&mut a, "page", o.page);
            put_nonzero(&mut a, "pageSize", o.page_size);
            put_opt(&mut a, "keyword", &o.keyword);
            Ok(a)
        })();
        self.agoal_leaf_read("get_submit_detail", args).await
    }

    /// 获取目标模板列表（dws `agoal obj-template list`，原子命令，结果透传）。
    pub async fn agoal_obj_templates_atomic(&self, o: AgoalPageOptions) -> ApiResult {
        let mut a = Obj::new();
        put_opt(&mut a, "requestId", &o.request_id);
        put_nonzero(&mut a, "page", o.page);
        put_nonzero(&mut a, "pageSize", o.page_size);
        put_opt(&mut a, "keyword", &o.keyword);
        self.agoal_leaf_read("list_obj_template", Ok(a)).await
    }

    /// 新增或更新目标模板（dws `agoal obj-template create-or-update`，覆盖写）。
    /// `dimensions` 作为 JSON 字符串原样传。
    pub async fn agoal_obj_template_upsert(&self, o: AgoalObjTemplateUpsertOptions) -> ApiResult {
        let args = (|| {
            let dims = req(&o.dimensions, "dimensions")?;
            let mut a = Obj::new();
            put_opt(&mut a, "requestId", &o.request_id);
            put_opt(&mut a, "templateId", &o.template_id);
            put_opt(&mut a, "title", &o.title);
            if let Some(v) = o.objective_weight {
                a.insert("objectiveWeight".into(), json!(v));
            }
            if let Some(v) = o.dimension_weight {
                a.insert("dimensionWeight".into(), json!(v));
            }
            if let Some(v) = o.compute_by_weight {
                a.insert("computeByWeight".into(), json!(v));
            }
            a.insert("dimensions".into(), json!(dims));
            Ok(a)
        })();
        self.agoal_leaf_write("新增或更新目标模板", "create_or_update_obj_template", args)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(normalize_query_date("2026-06-18").unwrap(), "2026-06-18");
        assert_eq!(
            normalize_query_date("2026-06-17T20:00:00Z").unwrap(),
            "2026-06-18"
        );
        assert!(normalize_query_date("2026/06/18").is_err());
        assert_eq!(
            iso_to_millis("t", "2026-01-01").unwrap(),
            iso_to_millis("t", "2026-01-01T00:00:00+08:00").unwrap()
        );
        assert_eq!(csv_values(" a, ,b "), vec!["a", "b"]);
        assert_eq!(csv_values("[\"x\",\" y\"]"), vec!["x", "y"]);
    }
}
