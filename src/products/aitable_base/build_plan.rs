//! 按依赖计划串行搭建 AI 表格并逐步独立回读断言（dws `aitable +build-plan`），以及按原计划和检查点
//! 只读续验（dws `aitable +build-plan-verify`）。
//!
//! 移植自 dws `internal/shortcut/aitable/build_plan{,_ai,_candidate,_chart,_records}.go` 与
//! `internal/aitableprotocol/chart_templates.go`（`BindReferences` / `ExpandChartTemplate`）。
//!
//! 计划是版本 1 的 JSON 文件：固定 `baseId`，1～100 个按依赖排序的步骤；每步一个构建工具
//! （create_table / create_fields / create_view / update_view / create_records / update_records /
//! create_dashboard / create_chart / run_ai_field）和一条对应的完整数据回读断言（`verify`）。
//! 后续步骤用 `{"$ref": "步骤ID.属性"}` 引用前面步骤回执里的真实 ID。
//!
//! 检查点（私有 JSON 文件）在每次写入**之前**先记为 `started`，所以中断后恢复不会把已发出的写入当成
//! 未执行；恢复会先只读核验已有步骤。检查点绑定计划摘要、执行账号与组织、Base。
//!
//! 与 dws 的差异：
//! - 计划和检查点路径都限制在 [`BotOptions::cwd`](crate::BotOptions::cwd) 内。
//! - 检查点锁用 `<检查点>.lock` 文件记录进程号（进程退出后可接管），dws 用操作系统文件锁。
//! - dingtalk-bot 的错误不带“是否已发出”的标记：写入返回参数校验或鉴权错误时视为未发出（dws 的
//!   pre-dispatch refusal），其余错误都按“结果未知”处理；dws 从结构化错误详情里恢复仪表盘 / 图表候选 ID
//!   的逻辑没有移植。
use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::ai_wait::{
    go_json, identity, parse_task_targets, read_task_file, restore, sha256_hex, terminal_failure,
    validate_status_receipt, write_json_atomic, Evidence, Metrics, Poll,
};
use super::util::*;
use crate::bot::{ApiResult, DingTalkBot};
use crate::dingtalk::{files, DtError, DtResult, ErrorKind};

type Obj = Map<String, Value>;

const TOOL: &str = "build_plan";

/// `run_build_plan` / `verify_build_plan` 的参数（路径相对工作目录）。
#[derive(Debug, Clone, Default)]
pub struct AitableBuildPlanOptions {
    /// 版本 1 的计划 JSON 文件（必填）
    pub plan: String,
    /// 私有检查点文件（必填）；新任务拒绝覆盖已有文件，恢复时必须匹配原计划、账号组织和 Base
    pub checkpoint: String,
    /// 仅 `run_build_plan`：先只读核验已有步骤，再继续未执行的步骤
    pub resume: bool,
    /// 本次请求与核验共同的总时限，默认 2 分钟，最长 30 分钟
    pub timeout: Option<Duration>,
}

/* ------------------------------------------------------------------ */
/* 计划与检查点结构                                                    */
/* ------------------------------------------------------------------ */

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    #[serde(default)]
    version: i64,
    #[serde(rename = "baseId", default)]
    base_id: String,
    #[serde(default)]
    steps: Vec<Step>,
    #[serde(default)]
    templates: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    #[serde(default)]
    id: String,
    #[serde(rename = "dependsOn", default)]
    depends_on: Vec<String>,
    #[serde(default)]
    tool: String,
    #[serde(default)]
    arguments: Obj,
    #[serde(default)]
    verify: Readback,
    #[serde(default)]
    template: String,
    #[serde(rename = "fieldBindings", default)]
    field_bindings: Obj,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Readback {
    #[serde(default)]
    tool: String,
    #[serde(default)]
    arguments: Obj,
    #[serde(default)]
    expected: Obj,
}

fn opt_empty(v: &Option<Obj>) -> bool {
    v.as_ref().is_none_or(Map::is_empty)
}

/// 检查点里的一步（dws `buildPlanStepState`；空对象与 Go `omitempty` 一样不写出）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct StepState {
    id: String,
    status: String,
    #[serde(skip_serializing_if = "opt_empty")]
    resources: Option<Obj>,
    #[serde(skip_serializing_if = "opt_empty")]
    receipt: Option<Obj>,
    #[serde(skip_serializing_if = "opt_empty")]
    arguments: Option<Obj>,
    #[serde(rename = "reconciliationReceipt", skip_serializing_if = "opt_empty")]
    reconciliation: Option<Obj>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ai_progress: Option<Evidence>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Call {
    step: String,
    tool: String,
    phase: String,
    elapsed_ms: i64,
    response_bytes: i64,
    succeeded: bool,
}

/// 检查点（dws `buildPlanState`，字段与 dws 一致，`summarize_task_report` 可读）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct State {
    version: i64,
    #[serde(rename = "planDigest")]
    digest: String,
    identity: String,
    base_id: String,
    run_id: String,
    status: String,
    steps: Vec<StepState>,
    calls: Vec<Call>,
    elapsed_ms: i64,
    metrics: Metrics,
    metrics_partial: bool,
    invocation_complete: bool,
}

/// 写入工具 → 对应的回读工具（dws `buildPlanWriters`）。
fn reader_of(tool: &str) -> Option<&'static str> {
    Some(match tool {
        "create_table" => "get_tables",
        "create_fields" => "get_fields",
        "create_view" | "update_view" => "get_views",
        "create_records" | "update_records" => "query_records",
        "create_dashboard" => "get_dashboard",
        "create_chart" => "get_chart",
        "run_ai_field" => "get_ai_field_task_status",
        _ => return None,
    })
}

/* ------------------------------------------------------------------ */
/* 通用小工具                                                          */
/* ------------------------------------------------------------------ */

/// dws `stringValue`：第一个去空白后非空的字符串。
fn s(m: &Obj, keys: &[&str]) -> String {
    keys.iter()
        .filter_map(|k| m.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .find(|v| !v.is_empty())
        .unwrap_or_default()
        .to_string()
}

fn sv_of(v: &Value, keys: &[&str]) -> String {
    v.as_object().map(|m| s(m, keys)).unwrap_or_default()
}

fn is_str(v: Option<&Value>, want: &str) -> bool {
    matches!(v, Some(Value::String(x)) if x == want)
}

/// dws `mapContains`：对象递归包含，其余值相等（数字按数值）。
fn map_contains(actual: &Obj, expected: &Obj) -> bool {
    expected.iter().all(|(k, want)| match (actual.get(k), want) {
        (None, _) => false,
        (Some(Value::Object(g)), Value::Object(w)) => map_contains(g, w),
        (Some(_), Value::Object(_)) => false,
        (Some(g), w) => json_eq(g, w),
    })
}

fn resp_obj(v: &Value) -> Obj {
    response_object(v).as_object().cloned().unwrap_or_default()
}

/// dws `validUniqueRecordIDs`。
fn valid_unique_ids(ids: &[String], expected: usize) -> bool {
    let mut seen = HashSet::new();
    ids.iter().all(|id| !id.trim().is_empty() && id == id.trim() && seen.insert(id.as_str()))
        && expected > 0
        && ids.len() == expected
}

/// dws `reconciledRecordIDs`：`get_record_write_result` 必须绑定原请求且 `state=applied`。
fn reconciled_ids(body: &Obj, base: &str, table: &str, token: &str) -> Result<Vec<String>, String> {
    if !is_str(body.get("baseId"), base) || !is_str(body.get("tableId"), table) || !is_str(body.get("clientToken"), token) {
        return Err("write reconciliation identifies a different request".into());
    }
    match body.get("state").and_then(Value::as_str) {
        Some("applied") => {}
        Some("unknown") => return Err("记录写入结果仍未知".into()),
        _ => return Err("write reconciliation has an unsupported state".into()),
    }
    let Some(values) = body.get("recordIds").and_then(Value::as_array).filter(|a| !a.is_empty() && a.len() <= 100) else {
        return Err("write reconciliation lacks a bounded recordIds collection".into());
    };
    let ids: Vec<String> = values
        .iter()
        .map(|v| v.as_str().map(str::to_string).ok_or("write reconciliation has a non-string record ID"))
        .collect::<Result<_, _>>()?;
    if !valid_unique_ids(&ids, ids.len()) {
        return Err("write reconciliation has missing or duplicate IDs".into());
    }
    Ok(ids)
}

/// dws `recordIDs`：声明记录里的 recordId，去重保序。
fn declared_record_ids(records: &[Obj]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for r in records {
        let id = record_id(&Value::Object(r.clone()));
        if !id.is_empty() && !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

fn record_call(m: &mut Metrics, write: bool, started: Instant, raw: &Value) {
    m.remote_calls += 1;
    if write {
        m.write_calls += 1;
    } else {
        m.read_calls += 1;
    }
    m.request_ms += started.elapsed().as_millis() as i64;
    m.response_bytes += serde_json::to_string(raw).map(|x| x.len()).unwrap_or(0) as i64;
}

/// dws `metricsFromPlanCalls`：旧检查点缺 metrics 时由调用记录推算。
fn metrics_from_calls(calls: &[Call]) -> Metrics {
    let mut m = Metrics::default();
    for c in calls {
        m.remote_calls += 1;
        if c.phase == "write" {
            m.write_calls += 1;
        } else {
            m.read_calls += 1;
        }
        m.request_ms += c.elapsed_ms;
        m.response_bytes += c.response_bytes;
    }
    m
}

/* ------------------------------------------------------------------ */
/* 引用绑定与图表模板（dws aitableprotocol）                           */
/* ------------------------------------------------------------------ */

/// dws `BindReferences`：把 `{"$ref": "步骤.属性.子属性"}` 替换成已绑定资源里的值。
fn bind_refs(v: &Value, resources: &HashMap<String, Obj>) -> Result<Value, String> {
    match v {
        Value::Object(m) => {
            if let Some(r) = m.get("$ref") {
                let name = r.as_str().filter(|_| m.len() == 1);
                let parts: Vec<&str> = name.unwrap_or_default().split('.').collect();
                let Some(name) = name.filter(|_| parts.len() >= 2) else {
                    return Err("资源引用必须为独立对象 {$ref:逻辑名.属性}".into());
                };
                let mut cur = match resources.get(parts[0]) {
                    Some(o) => Value::Object(o.clone()),
                    None => Value::Null,
                };
                for key in &parts[1..] {
                    let Some(o) = cur.as_object() else {
                        return Err(format!("资源引用 {name:?} 路径不是对象"));
                    };
                    match o.get(*key).filter(|c| !c.is_null()) {
                        Some(c) => cur = c.clone(),
                        None => return Err(format!("资源引用 {name:?} 未绑定")),
                    }
                }
                if cur.as_str() == Some("") {
                    return Err(format!("资源引用 {name:?} 为空"));
                }
                return Ok(cur);
            }
            m.iter()
                .map(|(k, c)| Ok((k.clone(), bind_refs(c, resources)?)))
                .collect::<Result<Obj, String>>()
                .map(Value::Object)
        }
        Value::Array(a) => a.iter().map(|c| bind_refs(c, resources)).collect::<Result<Vec<_>, _>>().map(Value::Array),
        other => Ok(other.clone()),
    }
}

/// dws `validatePlanReferences`：引用只能指向显式 dependsOn（或回读时的本步）。
fn validate_refs(v: &Value, allowed: &HashSet<String>) -> Result<(), String> {
    match v {
        Value::Object(m) => {
            if let Some(r) = m.get("$ref") {
                let name = r.as_str().unwrap_or_default();
                let parts: Vec<&str> = name.split('.').collect();
                if r.as_str().is_none() || m.len() != 1 || parts.len() < 2 || !allowed.contains(parts[0]) {
                    return Err(format!("引用必须对应显式 dependsOn 或本步回执: {r}"));
                }
                return Ok(());
            }
            m.values().try_for_each(|c| validate_refs(c, allowed))
        }
        Value::Array(a) => a.iter().try_for_each(|c| validate_refs(c, allowed)),
        _ => Ok(()),
    }
}

/// dws `ExpandChartTemplate`：模板深拷贝后与参数深合并，参数不能改 chartType。
fn expand_chart_template(template: Option<&Value>, params: &Obj) -> Result<Obj, String> {
    let Some(mut cfg) = template.and_then(Value::as_object).cloned() else {
        return Err("图表模板缺失".into());
    };
    let kind = s(&cfg, &["chartType"]);
    if cfg.get("chartType").and_then(Value::as_str).is_none_or(str::is_empty) {
        return Err("模板缺少 chartType".into());
    }
    if params.get("chartType").is_some_and(|d| !is_str(Some(d), &kind)) {
        return Err("参数不能更改模板 chartType".into());
    }
    fn merge(target: &mut Obj, patch: &Obj) {
        for (k, v) in patch {
            match (target.get_mut(k), v) {
                (Some(Value::Object(t)), Value::Object(p)) => merge(t, p),
                _ => {
                    target.insert(k.clone(), v.clone());
                }
            }
        }
    }
    merge(&mut cfg, params);
    crate::products::aitable_dash::common::check_metadata("config", &cfg).map_err(|e| e.message)?;
    Ok(cfg)
}

/// 计划摘要：与 dws `json.Marshal(plan)` 相同的字段顺序（结构体字段按声明顺序、对象键排序）。
fn plan_digest(p: &Plan) -> String {
    let mut out = format!("{{\"version\":{},\"baseId\":{},\"steps\":[", p.version, go_json(&json!(p.base_id)));
    for (i, st) in p.steps.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&format!("{{\"id\":{}", go_json(&json!(st.id))));
        if !st.depends_on.is_empty() {
            out.push_str(&format!(",\"dependsOn\":{}", go_json(&json!(st.depends_on))));
        }
        out.push_str(&format!(
            ",\"tool\":{},\"arguments\":{},\"verify\":{{\"tool\":{},\"arguments\":{},\"expected\":{}}}",
            go_json(&json!(st.tool)),
            go_json(&Value::Object(st.arguments.clone())),
            go_json(&json!(st.verify.tool)),
            go_json(&Value::Object(st.verify.arguments.clone())),
            go_json(&Value::Object(st.verify.expected.clone())),
        ));
        if !st.template.is_empty() {
            out.push_str(&format!(",\"template\":{}", go_json(&json!(st.template))));
        }
        if !st.field_bindings.is_empty() {
            out.push_str(&format!(",\"fieldBindings\":{}", go_json(&Value::Object(st.field_bindings.clone()))));
        }
        out.push('}');
    }
    out.push(']');
    if let Some(t) = p.templates.as_ref().filter(|t| !t.is_empty()) {
        out.push_str(&format!(",\"templates\":{}", go_json(&Value::Object(t.clone()))));
    }
    out.push('}');
    sha256_hex(&out)
}

/* ------------------------------------------------------------------ */
/* 计划校验（dws readBuildPlan / preflightPlanStep）                   */
/* ------------------------------------------------------------------ */

fn valid_step_id(id: &str) -> bool {
    let mut c = id.chars();
    c.next().is_some_and(|f| f.is_ascii_alphabetic())
        && id.len() <= 64
        && c.all(|x| x.is_ascii_alphanumeric() || x == '_' || x == '-')
}

fn is_ref(v: Option<&Value>) -> bool {
    v.and_then(Value::as_object).is_some_and(|o| o.get("$ref").is_some_and(|r| !r.is_null()))
}

/// dws `validateAIPlanArguments`：AI 步骤必须固定 tableId、1～10 个 fieldIds、1～500 个 recordIds。
fn validate_ai_args(args: &Obj, allow_refs: bool) -> Result<(), String> {
    if !(allow_refs && is_ref(args.get("tableId"))) && args.get("tableId").and_then(Value::as_str).is_none_or(str::is_empty) {
        return Err("AI 计划 tableId 必须绑定真实 ID".into());
    }
    for (key, limit) in [("fieldIds", 10usize), ("recordIds", 500)] {
        if allow_refs && is_ref(args.get(key)) {
            continue;
        }
        let Some(values) = args.get(key).and_then(Value::as_array).filter(|a| !a.is_empty() && a.len() <= limit) else {
            return Err(format!("AI 计划 {key} 必须为 1～{limit} 个固定 ID"));
        };
        let mut seen = HashSet::new();
        for v in values {
            if allow_refs && is_ref(Some(v)) {
                continue;
            }
            match v.as_str() {
                Some(id) if !id.is_empty() && seen.insert(id) => {}
                _ => return Err(format!("AI 计划 {key} 必须为不同的非空 ID")),
            }
        }
    }
    Ok(())
}

/// dws `preflightPlanStep`：按工具检查必填参数和结构，不访问远端。
fn preflight(st: &Step) -> Result<(), String> {
    let args = &st.arguments;
    let required: &[&str] = match st.tool.as_str() {
        "create_table" => &["tableName", "fields"],
        "create_fields" => &["tableId", "fields"],
        "create_view" => &["tableId", "viewType"],
        "update_view" => &["tableId", "viewId"],
        "create_records" | "update_records" => &["tableId", "records"],
        "create_dashboard" => &["config"],
        "create_chart" => &["dashboardId", "config", "layout"],
        "run_ai_field" => &["tableId", "fieldIds", "recordIds"],
        _ => &[],
    };
    for k in required {
        if args.get(*k).is_none_or(Value::is_null) {
            return Err(format!("步骤 {} 缺少 {k}", st.id));
        }
    }
    match st.tool.as_str() {
        "create_table" | "create_fields" => {
            let fields = args.get("fields").and_then(Value::as_array);
            let Some(fields) = fields.filter(|f| f.len() <= 15 && !(st.tool == "create_fields" && f.is_empty())) else {
                return Err(format!("步骤 {} fields 最多 15 项；大结构优先 bootstrap", st.id));
            };
            for (i, f) in fields.iter().enumerate() {
                validate_bootstrap_field(f, &format!("{}.fields[{i}]", st.id))?;
            }
            if st.tool == "create_table" {
                validate_create_table_capabilities(fields, &format!("{}.fields", st.id))?;
            }
        }
        "run_ai_field" => {
            validate_ai_args(args, true)?;
            let data = st.verify.expected.get("data");
            let flag = |k: &str| data.and_then(|d| d.get(k)) == Some(&Value::Bool(true));
            if !flag("terminalVerified") || !flag("resultReadableVerified") {
                return Err("AI 计划 verify.expected.data 必须要求终态和本轮结果可读，不能绕过证据".into());
            }
        }
        "create_chart" => {
            let batch = json!([{ "config": args.get("config"), "layout": args.get("layout") }]);
            crate::products::aitable_dash::chart::parse_chart_batch(&batch.to_string()).map_err(|e| e.message)?;
        }
        "create_records" | "update_records" => {
            let Some(records) = args.get("records").and_then(Value::as_array).filter(|r| !r.is_empty() && r.len() <= 100) else {
                return Err("计划记录步骤需 1～100 项，请显式分片".into());
            };
            for r in records {
                let Some(row) = r.as_object() else {
                    return Err("records 必须包含对象".into());
                };
                if !row.get("cells").is_some_and(Value::is_object) {
                    return Err("record.cells 必须是对象".into());
                }
                if st.tool == "update_records" && s(row, &["recordId"]).is_empty() {
                    return Err("更新记录必须提供真实 recordId".into());
                }
            }
        }
        "create_dashboard" => {
            let name = args.get("config").and_then(Value::as_object).map(|c| s(c, &["name"])).unwrap_or_default();
            if name.is_empty() {
                return Err(format!("步骤 {} 的 dashboard config.name 必填", st.id));
            }
        }
        _ => {}
    }
    Ok(())
}

/// dws `readBuildPlan`：解析、展开图表模板、逐步校验，返回 (计划, 摘要)。
fn read_plan(path: &Path) -> Result<(Plan, String), String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if meta.len() > 8 << 20 {
        return Err("计划超过 8 MiB".into());
    }
    let raw = std::fs::read(path).map_err(|e| e.to_string())?;
    let mut plan: Plan = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
    if plan.version != 1 || plan.base_id.is_empty() || plan.steps.is_empty() || plan.steps.len() > 100 {
        return Err("计划 version 必须为 1，baseId 非空，steps 为 1～100 项".into());
    }
    let templates = plan.templates.clone().unwrap_or_default();
    let mut seen: HashSet<String> = HashSet::new();
    for st in plan.steps.iter_mut() {
        if !st.template.is_empty() {
            if st.tool != "create_chart" {
                return Err("template 仅用于 create_chart".into());
            }
            let Some(params) = st.arguments.get("config").and_then(Value::as_object).cloned() else {
                return Err("template 参数必须是 config 对象".into());
            };
            let cfg = expand_chart_template(templates.get(&st.template), &params)?;
            st.arguments.insert("config".into(), Value::Object(cfg));
        }
        if !valid_step_id(&st.id) || seen.contains(&st.id) {
            return Err(format!("步骤 ID 无效或重复: {:?}", st.id));
        }
        if reader_of(&st.tool) != Some(st.verify.tool.as_str())
            || st.arguments.is_empty()
            || st.verify.arguments.is_empty()
            || st.verify.expected.is_empty()
        {
            return Err(format!("步骤 {} 必须使用受支持的构建工具和对应完整数据回读断言", st.id));
        }
        if let Some(d) = st.depends_on.iter().find(|d| !seen.contains(*d)) {
            return Err(format!("步骤 {} 依赖 {d:?} 必须在此前声明", st.id));
        }
        if !is_str(st.arguments.get("baseId"), &plan.base_id) || !is_str(st.verify.arguments.get("baseId"), &plan.base_id) {
            return Err(format!("步骤 {} 的写入及回读必须显式绑定同一 baseId", st.id));
        }
        if !st.verify.expected.get("data").and_then(Value::as_object).is_some_and(|d| !d.is_empty()) {
            return Err(format!("步骤 {} 必须断言完整业务 data，不能只比较 success 信封", st.id));
        }
        let mut allowed: HashSet<String> = st.depends_on.iter().cloned().collect();
        validate_refs(&Value::Object(st.arguments.clone()), &allowed)?;
        if !st.field_bindings.is_empty() {
            if st.tool != "create_records" && st.tool != "update_records" {
                return Err("fieldBindings 只用于记录步骤".into());
            }
            validate_refs(&Value::Object(st.field_bindings.clone()), &allowed)?;
        }
        allowed.insert(st.id.clone());
        validate_refs(&Value::Object(st.verify.arguments.clone()), &allowed)?;
        validate_refs(&Value::Object(st.verify.expected.clone()), &allowed)?;
        preflight(st)?;
        seen.insert(st.id.clone());
    }
    let digest = plan_digest(&plan);
    Ok((plan, digest))
}

/// dws `resolvePlanFieldBindings`：逻辑名 → 不同的真实字段 ID。
fn field_bindings(declared: &Obj, resources: &HashMap<String, Obj>) -> Result<HashMap<String, String>, String> {
    let bound = bind_refs(&Value::Object(declared.clone()), resources)?;
    let Some(o) = bound.as_object() else {
        return Err("fieldBindings 引用解析后必须是对象".into());
    };
    let mut out = HashMap::new();
    let mut seen = HashSet::new();
    for (alias, v) in o {
        match v.as_str() {
            Some(id) if !alias.trim().is_empty() && !id.trim().is_empty() && id == id.trim() && seen.insert(id.to_string()) => {
                out.insert(alias.clone(), id.to_string());
            }
            _ => return Err("fieldBindings 必须为非空逻辑名到不同真实字段 ID 的映射".into()),
        }
    }
    Ok(out)
}

/// dws `bindPlanRecordCells`：把 cells 里的逻辑字段名换成真实字段 ID。
fn bind_cells(v: &Value, bindings: &HashMap<String, String>) -> Result<Value, String> {
    let Some(rows) = v.as_array() else {
        return Err("records 必须是数组".into());
    };
    rows.iter()
        .map(|r| {
            let Some(row) = r.as_object() else {
                return Err("records 项必须是对象".to_string());
            };
            let Some(cells) = row.get("cells").and_then(Value::as_object) else {
                return Err("record.cells 必须是对象".into());
            };
            let mut actual = Obj::new();
            for (alias, val) in cells {
                let Some(id) = bindings.get(alias) else {
                    return Err(format!("记录字段逻辑名 {alias:?} 未声明 fieldBindings"));
                };
                actual.insert(id.clone(), val.clone());
            }
            let mut copy = row.clone();
            copy.insert("cells".into(), Value::Object(actual));
            Ok(Value::Object(copy))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Value::Array)
}

/// dws `verifyPlanRecordCandidates`：每个候选 ID 恰好回读一次，再按单元格值做一一匹配（允许重排）。
fn verify_record_candidates(actual: &[Value], declared: &[Obj], ids: &[String]) -> Result<(), String> {
    let allowed: HashSet<&str> = ids.iter().map(String::as_str).collect();
    let mut by_id: HashMap<String, Obj> = HashMap::new();
    for row in actual.iter().filter_map(Value::as_object) {
        let id = s(row, &["recordId"]);
        if !allowed.contains(id.as_str()) {
            continue;
        }
        if by_id.insert(id, row.clone()).is_some() {
            return Err("候选记录 ID 回读重复，不能标记 verified".into());
        }
    }
    if by_id.len() != ids.len() {
        return Err("候选记录 ID 尚未完整回读，不能凭同值旧记录确认创建".into());
    }
    let empty = Obj::new();
    let fits = |input: usize, i: usize| -> bool {
        let want = &declared[input];
        let rid = s(want, &["recordId"]);
        if !rid.is_empty() && rid != ids[i] {
            return false;
        }
        let cells = want.get("cells").and_then(Value::as_object).unwrap_or(&empty);
        let values = by_id[&ids[i]].get("cells").and_then(Value::as_object).unwrap_or(&empty);
        map_contains(values, cells)
    };
    fn try_match(input: usize, seen: &mut [bool], owner: &mut [Option<usize>], n: usize, fits: &dyn Fn(usize, usize) -> bool) -> bool {
        for i in 0..n {
            if seen[i] || !fits(input, i) {
                continue;
            }
            seen[i] = true;
            if owner[i].is_none_or(|o| try_match(o, seen, owner, n, fits)) {
                owner[i] = Some(input);
                return true;
            }
        }
        false
    }
    let mut owner = vec![None; ids.len()];
    for (i, r) in declared.iter().enumerate() {
        if r.get("cells").and_then(Value::as_object).is_none_or(Map::is_empty) {
            return Err("空记录没有可验证业务键，请单独通过记录对账核验".into());
        }
        if !try_match(i, &mut vec![false; ids.len()], &mut owner, ids.len(), &fits) {
            return Err("记录值或真实 ID 无法一一匹配，不能标记 verified".into());
        }
    }
    Ok(())
}

/* ------------------------------------------------------------------ */
/* 检查点：加载与锁                                                    */
/* ------------------------------------------------------------------ */

/// dws `loadBuildPlanState`：版本、计划摘要、身份、Base、步骤都要与本次一致。
fn load_state(path: &Path, plan: &Plan, digest: &str, ident: &str) -> Result<State, String> {
    let raw = read_task_file(path)?;
    let has_metrics = raw.get("metrics").is_some_and(|m| !m.is_null());
    let mut st: State = serde_json::from_value(raw).map_err(|e| e.to_string())?;
    if st.version != 1 || st.digest != digest || st.identity != ident || st.base_id != plan.base_id || st.run_id.is_empty() || st.steps.len() != plan.steps.len() {
        return Err("检查点计划、身份或目标不匹配，不能复用".into());
    }
    if !has_metrics {
        st.metrics = metrics_from_calls(&st.calls);
    }
    st.metrics_partial = st.metrics_partial || !st.invocation_complete || !has_metrics;
    for (i, step) in plan.steps.iter().enumerate() {
        if st.steps[i].id != step.id {
            return Err("检查点步骤不匹配".into());
        }
        if !["planned", "started", "unknown", "accepted", "verified", "pending"].contains(&st.steps[i].status.as_str()) {
            return Err("未知检查点状态".into());
        }
    }
    Ok(st)
}

/// `<检查点>.lock`：记录本进程号；锁文件属于已退出的进程时可以接管。
struct CheckpointLock(PathBuf);

impl CheckpointLock {
    fn acquire(checkpoint: &Path) -> Result<Self, String> {
        let name = checkpoint.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let path = checkpoint.with_file_name(format!("{name}.lock"));
        let me = std::process::id();
        let write = |p: &Path| -> std::io::Result<()> {
            let mut f = std::fs::File::create(p)?;
            f.write_all(me.to_string().as_bytes())
        };
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => f.write_all(me.to_string().as_bytes()).map_err(|e| e.to_string())?,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let owner = std::fs::read_to_string(&path).ok().and_then(|s| s.trim().parse::<u32>().ok());
                if owner.is_some_and(|p| p != me && crate::util::pid_alive(p)) {
                    return Err(format!("检查点正在被进程 {} 使用", owner.unwrap_or(0)));
                }
                write(&path).map_err(|e| e.to_string())?;
            }
            Err(e) => return Err(e.to_string()),
        }
        Ok(CheckpointLock(path))
    }
}

impl Drop for CheckpointLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/* ------------------------------------------------------------------ */
/* 执行（dws executeBuildPlan）                                        */
/* ------------------------------------------------------------------ */

fn deadline_err() -> DtError {
    DtError::network("任务时限已到").with_code("deadline_exceeded")
}

/// 写入前就被拒绝（参数校验 / 鉴权）：远端没有执行，dws 的 pre-dispatch refusal。
fn refused(e: &DtError) -> bool {
    matches!(e.kind, ErrorKind::Validation | ErrorKind::Auth | ErrorKind::NotLoggedIn)
}

struct Runner<'a> {
    bot: &'a DingTalkBot,
    state: State,
    path: PathBuf,
    checkpoint_arg: String,
    started: Instant,
    prev_elapsed: i64,
    deadline: Instant,
}

impl Runner<'_> {
    fn persist(&mut self) -> DtResult<()> {
        self.state.elapsed_ms = self.prev_elapsed + self.started.elapsed().as_millis() as i64;
        write_json_atomic(&self.path, &self.state).map_err(|e| aerr("checkpoint_write_failed", e))
    }

    /// 一次远端调用（写入 / 回读），记录耗时与响应量；超过总时限返回 `deadline_exceeded`。
    async fn call(&mut self, step: &str, tool: &str, phase: &str, args: Value, write: bool) -> (Value, Option<DtError>) {
        let started = Instant::now();
        let left = self.deadline.saturating_duration_since(started);
        let bot = self.bot;
        let r = match tokio::time::timeout(left, bot.caller().call(MAIN, tool, args)).await {
            Ok(r) => r,
            Err(_) => Err(deadline_err()),
        };
        if write {
            bot.log(json!({ "dir": if r.is_ok() { "out" } else { "fail" }, "action": "aitableBuildPlan",
                "to": { "step": step, "tool": tool }, "error": r.as_ref().err().map(|e| e.message.clone()) }));
        }
        let raw = r.as_ref().cloned().unwrap_or(Value::Null);
        record_call(&mut self.state.metrics, write, started, &raw);
        self.state.calls.push(Call {
            step: step.into(),
            tool: tool.into(),
            phase: phase.into(),
            elapsed_ms: started.elapsed().as_millis() as i64,
            response_bytes: serde_json::to_string(&raw).map(|x| x.len()).unwrap_or(0) as i64,
            succeeded: r.is_ok(),
        });
        (raw, r.err())
    }

    /// dws `finish`：写检查点后返回；失败时 `data = {result: 检查点, checkpoint}`。
    fn finish(&mut self, cause: Option<DtError>) -> ApiResult {
        self.state.invocation_complete = true;
        if let Err(e) = self.persist() {
            return err_result(MAIN, TOOL, &e);
        }
        let state = serde_json::to_value(&self.state).unwrap_or(Value::Null);
        let details = json!({ "result": state, "checkpoint": self.checkpoint_arg });
        match cause {
            Some(e) if e.code.as_deref() == Some("deadline_exceeded") => {
                let e = DtError::api(format!("任务中断（超过总时限）；检查点 {}，先用 aitable().verify_build_plan 只读续验", self.checkpoint_arg))
                    .with_code("build_plan_interrupted");
                err_with_data(MAIN, TOOL, &e, details)
            }
            Some(e) => err_with_data(MAIN, TOOL, &e, details),
            None if self.state.status == "pending" => {
                let mut data = state;
                data["operation"] = json!({
                    "id": self.state.run_id, "state": "pending",
                    "next": format!("aitable().verify_build_plan(plan, checkpoint={:?})", self.checkpoint_arg),
                });
                ok_result(MAIN, TOOL, data)
            }
            None => ok_result(MAIN, TOOL, state),
        }
    }

    fn step_args(&self, i: usize) -> Obj {
        self.state.steps[i].arguments.clone().unwrap_or_default()
    }

    async fn run(&mut self, plan: &Plan, verify_only: bool) -> ApiResult {
        let mut resources: HashMap<String, Obj> = HashMap::new();
        for (i, step) in plan.steps.iter().enumerate() {
            if Instant::now() >= self.deadline {
                self.state.status = "pending".into();
                return self.finish(Some(deadline_err()));
            }
            if let Some(r) = &self.state.steps[i].resources {
                resources.insert(step.id.clone(), r.clone());
            }
            if self.state.steps[i].status == "planned" {
                if verify_only {
                    continue;
                }
                if let Some(r) = self.write_step(i, step, &mut resources).await {
                    return r;
                }
            }
            if step.tool == "create_records" {
                if let Err(e) = self.reconcile(i).await {
                    self.state.status = "unknown".into();
                    return self.finish(Some(e));
                }
                if let Some(r) = &self.state.steps[i].resources {
                    resources.insert(step.id.clone(), r.clone());
                }
            }
            if self.state.steps[i].resources.is_none() {
                self.state.status = "unknown".into();
                return self.finish(Some(aerr("build_plan_unknown", format!("步骤 {} 无可靠回执；先按原目标 / 记录 token 对账，不重发写入", step.id))));
            }
            if step.tool == "run_ai_field" {
                return self.ai_step(i, step, &mut resources).await;
            }
            if let Some(r) = self.verify_step(i, step, &mut resources).await {
                return r;
            }
        }
        self.state.status = if self.state.steps.iter().all(|s| s.status == "verified") { "verified" } else { "pending" }.into();
        self.finish(None)
    }

    /// 写入一个 planned 步骤；需要提前结束时返回结果。
    async fn write_step(&mut self, i: usize, step: &Step, resources: &mut HashMap<String, Obj>) -> Option<ApiResult> {
        let mut args = match bind_refs(&Value::Object(step.arguments.clone()), resources) {
            Ok(Value::Object(a)) => a,
            Ok(_) => Obj::new(),
            Err(e) => return Some(self.finish(Some(verr(e)))),
        };
        if !step.field_bindings.is_empty() {
            let bound = field_bindings(&step.field_bindings, resources)
                .and_then(|b| bind_cells(args.get("records").unwrap_or(&Value::Null), &b));
            match bound {
                Ok(r) => {
                    args.insert("records".into(), r);
                }
                Err(e) => return Some(self.finish(Some(verr(e)))),
            }
        }
        if step.tool == "run_ai_field" {
            if let Err(e) = validate_ai_args(&args, false) {
                return Some(self.finish(Some(verr(e))));
            }
        }
        if step.tool == "create_chart" {
            if let Err(e) = self.preflight_chart(&step.id, &mut args).await {
                return Some(self.finish(Some(e)));
            }
        }
        // 写入前先持久化 started：远端受理后崩溃，恢复时也不会被当成未执行重新写入
        if step.tool == "create_records" && !args.contains_key("clientToken") {
            args.insert("clientToken".into(), json!(uuid::Uuid::new_v4().to_string()));
        }
        self.state.steps[i].arguments = Some(args.clone());
        self.state.steps[i].status = "started".into();
        self.state.status = "pending".into();
        if let Err(e) = self.persist() {
            return Some(err_result(MAIN, TOOL, &e));
        }
        let (raw, err) = self.call(&step.id, &step.tool, "write", Value::Object(args.clone()), true).await;
        self.state.steps[i].receipt = raw.as_object().cloned();
        if err.as_ref().is_some_and(refused) {
            self.state.steps[i].status = "unknown".into();
            self.state.status = "unknown".into();
            self.state.steps[i].resources = None;
            return Some(self.finish(err));
        }
        let mut res = (!raw.is_null()).then(|| resp_obj(&raw));
        if res.as_ref().is_none_or(Map::is_empty) {
            if step.tool == "update_view" {
                res = Some(Obj::from_iter([("viewId".to_string(), args.get("viewId").cloned().unwrap_or(Value::Null))]));
            } else if step.tool == "update_records" {
                res = Some(Obj::from_iter([("tableId".to_string(), args.get("tableId").cloned().unwrap_or(Value::Null))]));
            }
        }
        self.state.steps[i].resources = res.clone();
        resources.insert(step.id.clone(), res.clone().unwrap_or_default());
        self.state.steps[i].status = if err.is_some() { "unknown" } else { "accepted" }.into();
        if let Err(e) = self.persist() {
            return Some(err_result(MAIN, TOOL, &e));
        }
        if err.is_some() && res.as_ref().is_none_or(Map::is_empty) {
            self.state.status = "unknown".into();
            return Some(self.finish(err));
        }
        None
    }

    /// dws `preflightBoundPlanChart`：绑定依赖后、写入前核对目标仪表盘的根网格。
    async fn preflight_chart(&mut self, step: &str, args: &mut Obj) -> DtResult<()> {
        let dashboard = s(args, &["dashboardId"]);
        if args.get("dashboardId").and_then(Value::as_str).is_none_or(str::is_empty) {
            return Err(verr("计划图表 dashboardId 必须绑定真实 ID"));
        }
        let app = match args.get("isAppMode") {
            None => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err(verr("isAppMode 必须为布尔值")),
        };
        let base = self.state.base_id.clone();
        let (raw, err) = self.call(step, "get_dashboard", "prepare", json!({ "baseId": base, "dashboardId": dashboard }), false).await;
        if let Some(e) = err {
            return Err(e);
        }
        let cols = crate::products::aitable_dash::protocol::resolve_root_columns(&raw, &base, &dashboard, app)
            .map_err(|e| aerr("invalid_response", e))?;
        let Some(layout) = args.get("layout").and_then(Value::as_object) else {
            return Err(verr("计划图表缺少完整布局"));
        };
        crate::products::aitable_dash::protocol::validate_root_layout(layout, cols).map_err(verr)?;
        args.insert("isAppMode".into(), json!(app));
        Ok(())
    }

    /// dws `reconcileBuildPlanRecords`：创建回执缺 ID 时，只能按原 clientToken 查写入结果补齐。
    async fn reconcile(&mut self, i: usize) -> DtResult<()> {
        let args = self.step_args(i);
        let n = args.get("records").and_then(Value::as_array).map_or(0, Vec::len);
        let receipt = Value::Object(self.state.steps[i].receipt.clone().unwrap_or_default());
        if valid_unique_ids(&crate::products::aitable_record::common::created_record_ids(&receipt), n) {
            return Ok(());
        }
        let (table, token) = (s(&args, &["tableId"]), s(&args, &["clientToken"]));
        if table.is_empty() || token.is_empty() {
            return Err(aerr("build_plan_unknown", "创建记录缺少原表或 clientToken，不能推断已创建 ID"));
        }
        let base = self.state.base_id.clone();
        if let Some(rc) = &self.state.steps[i].reconciliation {
            if reconciled_ids(&resp_obj(&Value::Object(rc.clone())), &base, &table, &token).is_ok_and(|ids| valid_unique_ids(&ids, n)) {
                return Ok(());
            }
        }
        let id = self.state.steps[i].id.clone();
        let (raw, err) = self
            .call(&id, "get_record_write_result", "reconcile", json!({ "baseId": base, "tableId": table, "clientToken": token }), false)
            .await;
        self.state.steps[i].reconciliation = raw.as_object().cloned();
        if let Some(e) = err {
            return Err(e);
        }
        let ids = reconciled_ids(&resp_obj(&raw), &base, &table, &token)
            .ok()
            .filter(|ids| valid_unique_ids(ids, n))
            .ok_or_else(|| aerr("build_plan_unknown", "原 token 的创建记录 ID 集合未完整确认；保留原任务，不按数量补写"))?;
        self.state.steps[i].resources = Some(Obj::from_iter([
            ("newRecordIds".to_string(), json!(ids)),
            ("recordIds".to_string(), json!(ids)),
            ("clientToken".to_string(), json!(token)),
            ("reconciled".to_string(), json!(true)),
        ]));
        self.persist()
    }

    /// 回读并断言一个非 AI 步骤；需要提前结束时返回结果。
    async fn verify_step(&mut self, i: usize, step: &Step, resources: &mut HashMap<String, Obj>) -> Option<ApiResult> {
        let bound_args = bind_refs(&Value::Object(step.verify.arguments.clone()), resources);
        let bound_exp = bind_refs(&Value::Object(step.verify.expected.clone()), resources);
        let (args, mut expected) = match (bound_args, bound_exp) {
            (Ok(a), Ok(e)) => (a.as_object().cloned().unwrap_or_default(), e),
            (Err(e), _) | (_, Err(e)) => {
                self.state.status = "unknown".into();
                return Some(self.finish(Some(verr(e))));
            }
        };
        if !step.field_bindings.is_empty() {
            let b = match field_bindings(&step.field_bindings, resources) {
                Ok(b) => b,
                Err(e) => return Some(self.finish(Some(verr(e)))),
            };
            let Some(data) = expected.get_mut("data").and_then(Value::as_object_mut) else {
                self.state.status = "unknown".into();
                return Some(self.finish(Some(verr("verify.expected.data 引用解析后必须是对象"))));
            };
            if let Some(records) = data.get("records").cloned() {
                match bind_cells(&records, &b) {
                    Ok(r) => {
                        data.insert("records".into(), r);
                    }
                    Err(e) => return Some(self.finish(Some(verr(e)))),
                }
            }
        }
        if let Some(t) = self.step_args(i).get("tableId") {
            if !declared_matches(args.get("tableId").unwrap_or(&Value::Null), t) {
                return Some(self.finish(Some(verr(format!("步骤 {} 回读目标跨 Table", step.id)))));
            }
        }
        let (raw, mut err) = self.call(&step.id, &step.verify.tool, "verify", Value::Object(args), false).await;
        let matches = err.is_none() && declared_matches(&raw, &expected);
        if matches {
            if let Err(e) = self.verify_intent(i, step, &raw).await {
                err = Some(e);
            }
            if let Some(r) = &self.state.steps[i].resources {
                resources.insert(step.id.clone(), r.clone());
            }
        }
        if err.is_some() || !matches {
            self.state.steps[i].status = "unknown".into();
            self.state.status = "unknown".into();
            let e = err.unwrap_or_else(|| aerr("build_plan_verification_mismatch", format!("步骤 {} 的完整读回断言不匹配", step.id)));
            return Some(self.finish(Some(e)));
        }
        self.state.steps[i].status = "verified".into();
        if let Err(e) = self.persist() {
            return Some(err_result(MAIN, TOOL, &e));
        }
        None
    }
}

impl Runner<'_> {
    /// dws `verifyBuildPlanIntent`：独立核对写入声明的配置（用户写的断言不能代替这些检查）。
    async fn verify_intent(&mut self, i: usize, step: &Step, raw: &Value) -> DtResult<()> {
        let mismatch = |m: &str| aerr("build_plan_verification_mismatch", m.to_string());
        let args = self.step_args(i);
        if args.is_empty() {
            return Err(mismatch("检查点缺少实际写入参数，不能核验完整配置"));
        }
        let base = self.state.base_id.clone();
        let body = resp_obj(raw);
        if body.get("baseId").is_some_and(|b| !is_str(Some(b), &base)) {
            return Err(mismatch("独立回读的 Base 不匹配"));
        }
        if let (Some(t), Some(want)) = (body.get("tableId"), args.get("tableId")) {
            if !json_eq(t, want) {
                return Err(mismatch("独立回读的数据表不匹配"));
            }
        }
        let res = self.state.steps[i].resources.clone().unwrap_or_default();
        let empty = Obj::new();
        match step.tool.as_str() {
            "create_chart" => {
                let cfg = args.get("config").and_then(Value::as_object).unwrap_or(&empty);
                let layout = args.get("layout").and_then(Value::as_object).unwrap_or(&empty);
                let id = s(&res, &["chartId"]);
                let ok = !id.is_empty()
                    && is_str(body.get("baseId"), &base)
                    && s(&body, &["chartId"]) == id
                    && body.get("dashboardId").zip(args.get("dashboardId")).is_some_and(|(a, b)| json_eq(a, b))
                    && crate::products::aitable_dash::chart::verify_chart_configuration(&body, cfg, layout);
                if !ok {
                    return Err(mismatch("图表完整配置、布局或所属目标未匹配"));
                }
            }
            "create_dashboard" => {
                let cfg = args.get("config").and_then(Value::as_object).unwrap_or(&empty);
                let id = s(&res, &["dashboardId"]);
                if id.is_empty() || s(&body, &["dashboardId"]) != id {
                    return Err(mismatch("仪表盘身份未匹配"));
                }
                for (k, v) in cfg {
                    if k == "name" {
                        if !is_str(Some(v), &s(&body, &["dashboardName", "name"])) {
                            return Err(mismatch("仪表盘名称不匹配"));
                        }
                    } else if !declared_matches(body.get(k).unwrap_or(&Value::Null), v) {
                        return Err(mismatch(&format!("仪表盘配置 {k} 不匹配")));
                    }
                }
            }
            "create_table" | "create_fields" => self.verify_fields(i, step, raw, &args, &res).await?,
            "create_view" | "update_view" => {
                let id = if step.tool == "create_view" { s(&res, &["viewId"]) } else { s(&args, &["viewId"]) };
                let views = find_named_list(raw, &["views"]);
                let (Some(views), false) = (views, id.is_empty()) else {
                    return Err(mismatch("视图缺少完整回读或真实 ID"));
                };
                let hits: Vec<&Obj> = views.iter().filter_map(Value::as_object).filter(|v| s(v, &["viewId"]) == id).collect();
                let target = match hits.as_slice() {
                    [one] => *one,
                    [] => return Err(mismatch("视图身份未匹配")),
                    _ => return Err(mismatch("视图身份重复")),
                };
                for (k, want) in [("baseId", json!(base)), ("tableId", args.get("tableId").cloned().unwrap_or(Value::Null))] {
                    if target.get(k).is_some_and(|a| !json_eq(a, &want)) {
                        return Err(mismatch(&format!("视图 {k} 不匹配")));
                    }
                }
                for (k, v) in &args {
                    if ["baseId", "tableId", "viewId"].contains(&k.as_str()) {
                        continue;
                    }
                    let actual = match k.as_str() {
                        "newViewName" | "viewName" => json!(s(target, &["viewName", "name"])),
                        "viewDescription" => target.get("description").cloned().unwrap_or(Value::Null),
                        "config" => {
                            let ok = v.as_object().is_some_and(|c| {
                                crate::products::aitable_view::view_preset::preset_view_matches(target, &s(target, &["viewType", "type"]), c)
                            });
                            if !ok {
                                return Err(mismatch("视图完整配置的公开投影不匹配"));
                            }
                            continue;
                        }
                        _ => target.get(k).cloned().unwrap_or(Value::Null),
                    };
                    if !declared_matches(&actual, v) {
                        return Err(mismatch(&format!("视图配置 {k} 不匹配")));
                    }
                }
            }
            "create_records" | "update_records" => {
                let actual = find_named_list(raw, &["records"]);
                let declared: Vec<Value> = args.get("records").and_then(Value::as_array).cloned().unwrap_or_default();
                let (Some(actual), false) = (actual, declared.is_empty()) else {
                    return Err(mismatch("记录缺少完整回读"));
                };
                let declared: Vec<Obj> = declared
                    .iter()
                    .map(|r| r.as_object().cloned().ok_or_else(|| mismatch("记录输入必须是对象")))
                    .collect::<DtResult<_>>()?;
                let mut ids = declared_record_ids(&declared);
                if step.tool == "create_records" {
                    let receipt = Value::Object(self.state.steps[i].receipt.clone().unwrap_or_default());
                    ids = crate::products::aitable_record::common::created_record_ids(&receipt);
                    if let Some(rc) = &self.state.steps[i].reconciliation {
                        ids = reconciled_ids(&resp_obj(&Value::Object(rc.clone())), &base, &s(&args, &["tableId"]), &s(&args, &["clientToken"]))
                            .unwrap_or_default();
                    }
                }
                if !valid_unique_ids(&ids, declared.len()) {
                    return Err(mismatch("记录回执 ID 集合不完整；按原 token 对账，不能凭旧值确认创建"));
                }
                verify_record_candidates(&actual, &declared, &ids).map_err(|e| mismatch(&e))?;
            }
            _ => {}
        }
        Ok(())
    }

    /// create_table / create_fields 的字段结构核对，并把 `fieldsByName` 写进本步资源供后续 `$ref`。
    async fn verify_fields(&mut self, i: usize, step: &Step, raw: &Value, args: &Obj, res: &Obj) -> DtResult<()> {
        let mismatch = |m: &str| aerr("build_plan_verification_mismatch", m.to_string());
        let base = self.state.base_id.clone();
        let table = if step.tool == "create_table" { s(res, &["tableId", "sheetId"]) } else { s(args, &["tableId"]) };
        if table.is_empty() {
            return Err(mismatch("字段回读缺少已创建表 ID"));
        }
        let mut fields_raw = raw.clone();
        if step.tool == "create_table" {
            let tables = find_named_list(raw, &["tables"]);
            let want_name = args.get("tableName").cloned().unwrap_or(Value::Null);
            let matched = tables.as_ref().is_some_and(|ts| {
                ts.iter().filter_map(Value::as_object).any(|t| s(t, &["tableId"]) == table && is_str(Some(&want_name), &s(t, &["tableName", "name"])))
            });
            if !matched {
                return Err(mismatch("已创建表的 ID 或名称未匹配"));
            }
            let (fr, err) = self.call(&step.id, "get_fields", "verify_fields", json!({ "baseId": base, "tableId": table }), false).await;
            if let Some(e) = err {
                return Err(e);
            }
            let fb = resp_obj(&fr);
            if fb.get("baseId").is_some_and(|b| !is_str(Some(b), &base)) {
                return Err(mismatch("创建表的字段回读 Base 不匹配"));
            }
            if fb.get("tableId").is_some_and(|t| !is_str(Some(t), &table)) {
                return Err(mismatch("创建表的字段回读 Table 不匹配"));
            }
            fields_raw = fr;
        }
        let Some(mut actual) = find_named_list(&fields_raw, &["fields"]) else {
            return Err(mismatch("字段回读缺少完整 fields"));
        };
        let declared: Vec<Value> = args.get("fields").and_then(Value::as_array).cloned().unwrap_or_default();
        if step.tool == "create_fields" {
            // 名称和已有结构不能证明本批创建了什么：逐项把回执 ID 绑定到独立回读的字段
            let receipt = Value::Object(self.state.steps[i].receipt.clone().unwrap_or_default());
            let entries = find_named_list(&receipt, &["results"]).filter(|e| e.len() == declared.len());
            let Some(entries) = entries else {
                return Err(mismatch("创建字段缺少完整逐项回执，不凭同名旧字段确认创建"));
            };
            let mut created = Vec::new();
            let mut seen = HashSet::new();
            for e in &entries {
                let id = sv_of(e, &["fieldId"]);
                if id.is_empty() || !seen.insert(id.clone()) || e.get("success") != Some(&Value::Bool(true)) {
                    return Err(mismatch("创建字段的受理 ID 缺失或重复，先只读对账，不重建"));
                }
                let want = sv_of(e, &["fieldName"]);
                let hits: Vec<&Value> = actual.iter().filter(|f| sv_of(f, &["fieldId"]) == id && sv_of(f, &["fieldName", "name"]) == want).collect();
                if hits.len() != 1 {
                    return Err(mismatch("创建字段的真实 ID 尚未完整独立回读"));
                }
                created.push(hits[0].clone());
            }
            actual = created;
        }
        verify_declared_fields(&actual, &declared).map_err(|e| mismatch(&e))?;
        let mut by_name = Obj::new();
        for f in &actual {
            let (name, id) = (sv_of(f, &["fieldName", "name"]), sv_of(f, &["fieldId"]));
            if name.is_empty() || id.is_empty() {
                continue;
            }
            if by_name.insert(name, json!(id)).is_some() {
                return Err(mismatch("字段名称重复，不能自动绑定"));
            }
        }
        self.state.steps[i].resources.get_or_insert_with(Obj::new).insert("fieldsByName".into(), Value::Object(by_name));
        Ok(())
    }

    /// dws `aiPlanTargets`：只用本轮已受理的逐字段回执；缺失 / 冲突 / 投递未知都停下，不重新提交。
    fn ai_targets(&self, i: usize) -> DtResult<Vec<Value>> {
        let args = self.step_args(i);
        validate_ai_args(&args, false).map_err(verr)?;
        let res = Value::Object(self.state.steps[i].resources.clone().unwrap_or_default());
        let fields: Vec<Value> = args.get("fieldIds").and_then(Value::as_array).cloned().unwrap_or_default();
        let tasks = find_named_list(&res, &["tasks"]).filter(|t| t.len() == fields.len() && !fields.is_empty());
        let Some(tasks) = tasks else {
            return Err(aerr("build_plan_unknown", "AI 提交缺少完整逐字段回执；保留原提交，不重发"));
        };
        let mut by_field: HashMap<String, Value> = HashMap::new();
        for t in tasks {
            let f = sv_of(&t, &["fieldId"]);
            if f.is_empty() || by_field.insert(f, t).is_some() {
                return Err(aerr("build_plan_unknown", "AI 提交字段身份缺失或重复"));
            }
        }
        let want_ids = args.get("recordIds").cloned().unwrap_or(Value::Null);
        let mut bound = Vec::new();
        for f in &fields {
            let task = by_field.get(f.as_str().unwrap_or_default());
            let ok = task.is_some_and(|t| {
                t.get("status") == Some(&json!("submitted"))
                    && !sv_of(t, &["taskId"]).is_empty()
                    && declared_matches(t.get("recordIds").unwrap_or(&Value::Null), &want_ids)
                    && declared_matches(&want_ids, t.get("recordIds").unwrap_or(&Value::Null))
            });
            let Some(t) = task.filter(|_| ok) else {
                return Err(aerr("build_plan_unknown", "AI 字段没有本轮已受理的固定任务证据；不重新触发"));
            };
            bound.push(json!({ "taskId": t["taskId"], "fieldId": f, "recordIds": t["recordIds"] }));
        }
        parse_task_targets(&Value::Array(bound))
    }

    /// run_ai_field 步骤：绑定本轮 taskTargets 后只读等待（与 `wait_field_ai_task` 同一套证据），
    /// 结果可读性无法证实，所以本步和整份计划都停在 pending。
    async fn ai_step(&mut self, i: usize, step: &Step, resources: &mut HashMap<String, Obj>) -> ApiResult {
        let targets = match self.ai_targets(i) {
            Ok(t) => t,
            Err(e) => {
                self.state.status = "unknown".into();
                return self.finish(Some(e));
            }
        };
        self.state.steps[i].resources.get_or_insert_with(Obj::new).insert("taskTargets".into(), json!(targets));
        if let Some(r) = &self.state.steps[i].resources {
            resources.insert(step.id.clone(), r.clone());
        }
        let query = match bind_refs(&Value::Object(step.verify.arguments.clone()), resources) {
            Ok(q) => q,
            Err(e) => return self.finish(Some(verr(e))),
        };
        let args = self.step_args(i);
        let same = is_str(query.get("baseId"), &self.state.base_id)
            && query.get("tableId").zip(args.get("tableId")).is_some_and(|(a, b)| json_eq(a, b))
            && go_json(&json!(targets)) == go_json(query.get("tasks").unwrap_or(&Value::Null));
        if !same {
            return self.finish(Some(verr("AI 回读必须绑定原 Base/Table 和本轮 taskTargets")));
        }
        match self.wait_ai(i, &targets, &s(&args, &["tableId"])).await {
            Ok(()) => self.finish(None),
            Err(e) => self.finish(Some(e)),
        }
    }

    /// dws `waitAIPlanStep` + `pollAITasks`：每批最多 50 条，退避 250ms 递增到 2s，进度随时写检查点。
    async fn wait_ai(&mut self, i: usize, targets: &[Value], table: &str) -> DtResult<()> {
        let base = self.state.base_id.clone();
        let mut progress = match &self.state.steps[i].ai_progress {
            Some(ev) => restore(&base, table, targets, ev).map_err(verr)?,
            None => Poll::new(&base, table, targets),
        };
        self.state.steps[i].status = "pending".into();
        self.state.status = "pending".into();
        self.state.steps[i].ai_progress = Some(progress.evidence());
        self.persist()?;
        let terminal_err = || aerr("aitable_ai_task_terminal_failure", "本轮 AI 任务存在失败、超时或取消项，保留任务 ID 与原始行状态");
        let mut polls: u64 = 0;
        loop {
            if terminal_failure(&progress.body()) {
                return Err(terminal_err());
            }
            if progress.is_true("terminalVerified") {
                return Ok(());
            }
            for batch in progress.batches() {
                if Instant::now() >= self.deadline {
                    return Ok(());
                }
                polls += 1;
                let id = self.state.steps[i].id.clone();
                let (raw, err) = self
                    .call(&id, "get_ai_field_task_status", "wait", json!({ "baseId": base, "tableId": table, "tasks": [batch.clone()] }), false)
                    .await;
                // AI 等待调用计入 metrics，不进逐次 calls（与 dws 一致）
                self.state.calls.pop();
                let err = match err {
                    Some(e) => Some(e),
                    None => {
                        let body = response_object(&raw);
                        if sv(body, &["baseId"]) != base || sv(body, &["tableId"]) != table {
                            Some(aerr("invalid_response", "AI 状态查询目标不一致"))
                        } else if let Err(e) = validate_status_receipt(body, std::slice::from_ref(&batch)) {
                            Some(aerr("invalid_response", e))
                        } else {
                            progress.merge(body);
                            None
                        }
                    }
                };
                self.state.steps[i].ai_progress = Some(progress.evidence());
                self.persist()?;
                match err {
                    Some(e) if e.code.as_deref() == Some("deadline_exceeded") => return Ok(()),
                    Some(e) => return Err(e),
                    None => {}
                }
                if terminal_failure(&progress.body()) {
                    return Err(terminal_err());
                }
                if progress.is_true("terminalVerified") {
                    return Ok(());
                }
            }
            let backoff = Duration::from_millis(polls.saturating_mul(250)).min(Duration::from_secs(2));
            let left = self.deadline.saturating_duration_since(Instant::now());
            let waited = Instant::now();
            sleep(backoff.min(left)).await;
            self.state.metrics.backoff_ms += waited.elapsed().as_millis() as i64;
            self.state.steps[i].ai_progress = Some(progress.evidence());
            self.persist()?;
            if left <= backoff {
                return Ok(());
            }
        }
    }
}

/* ------------------------------------------------------------------ */
/* 入口                                                                */
/* ------------------------------------------------------------------ */

async fn run_plan(bot: &DingTalkBot, o: AitableBuildPlanOptions, verify_only: bool) -> ApiResult {
    let cwd = bot.options().cwd.clone();
    let plan_path = match files::safe_input_path(&cwd, &o.plan) {
        Ok(p) => p,
        Err(e) => return err_result(MAIN, TOOL, &e),
    };
    let (plan, digest) = match read_plan(&plan_path) {
        Ok(p) => p,
        Err(e) => return err_result(MAIN, TOOL, &verr(e)),
    };
    let budget = o.timeout.unwrap_or(Duration::from_secs(120));
    if budget.is_zero() || budget > Duration::from_secs(30 * 60) {
        return err_result(MAIN, TOOL, &verr("timeout 必须为正时长且不超过 30m"));
    }
    let mut state = State {
        version: 1,
        digest: digest.clone(),
        base_id: plan.base_id.clone(),
        status: "planned".into(),
        run_id: uuid::Uuid::new_v4().to_string(),
        steps: plan.steps.iter().map(|s| StepState { id: s.id.clone(), status: "planned".into(), ..Default::default() }).collect(),
        ..Default::default()
    };
    if bot.options().dry_run {
        return ApiResult {
            ok: true,
            dry_run: true,
            data: serde_json::to_value(&state).ok(),
            tool: Some(format!("{MAIN}/{TOOL}")),
            ..Default::default()
        };
    }
    let prepared = (|| -> DtResult<(PathBuf, CheckpointLock, String)> {
        let ident = identity(bot)?;
        if o.checkpoint.trim().is_empty() {
            return Err(verr("checkpoint 不能为空"));
        }
        let path = files::safe_input_path(&cwd, &o.checkpoint)?;
        if path == plan_path {
            return Err(verr("检查点不能覆盖计划文件"));
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| verr(format!("创建检查点目录失败: {e}")))?;
        }
        let lock = CheckpointLock::acquire(&path).map_err(|e| verr(format!("检查点正在使用或无法加锁: {e}")))?;
        Ok((path, lock, ident))
    })();
    let (path, _lock, ident) = match prepared {
        Ok(p) => p,
        Err(e) => return err_result(MAIN, TOOL, &e),
    };
    state.identity = ident.clone();
    if verify_only || o.resume {
        match load_state(&path, &plan, &digest, &ident) {
            Ok(s) => state = s,
            Err(e) => return err_result(MAIN, TOOL, &verr(e)),
        }
    } else {
        if let Err(e) = std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            return err_result(MAIN, TOOL, &verr(format!("新任务拒绝覆盖已有检查点: {e}")));
        }
        if let Err(e) = write_json_atomic(&path, &state) {
            return err_result(MAIN, TOOL, &aerr("checkpoint_write_failed", e));
        }
    }
    let started = Instant::now();
    state.metrics.invocations += 1;
    state.invocation_complete = false;
    let mut runner = Runner {
        bot,
        prev_elapsed: state.elapsed_ms,
        state,
        path,
        checkpoint_arg: o.checkpoint.clone(),
        started,
        deadline: started + budget,
    };
    runner.run(&plan, verify_only).await
}

impl crate::products::AitableApi<'_> {
    /// 按依赖计划串行搭建 AI 表格，逐步独立回读断言并保存检查点（dws `aitable +build-plan`）。写操作。
    ///
    /// 新任务拒绝覆盖已有检查点；`resume=true` 时先只读核验已有步骤，再继续未执行步骤。
    /// 全部步骤核验通过 `ok=true` 且 `data.status=verified`；还有步骤未执行或 AI 结果未证实可读时
    /// `data.status=pending`（附 `operation`）；效果未知或断言不匹配时 `ok=false`，
    /// `data = {result: 检查点, checkpoint}`，**不要重放写入**，先用 [`Self::verify_build_plan`] 只读续验。
    /// dry_run 时只校验计划并返回 `status=planned` 的检查点，不访问远端、不写文件。
    pub async fn run_build_plan(&self, o: AitableBuildPlanOptions) -> ApiResult {
        run_plan(self, o, false).await
    }

    /// 按原计划和检查点只读续验已执行的步骤（dws `aitable +build-plan-verify`）。只读，不会执行尚未执行的步骤。
    pub async fn verify_build_plan(&self, o: AitableBuildPlanOptions) -> ApiResult {
        run_plan(self, o, true).await
    }
}
