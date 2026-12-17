//! AI 字段本轮任务状态：一次查询（`field task-status`）与有预算的只读等待（`+field-wait-ai`，含持久检查点）。
//!
//! 移植自 dws `internal/shortcut/aitable/ai_task_{wait,poll,wait_runner,wait_checkpoint}.go`、`task_metrics.go`
//! 与 `internal/helpers/aitable_improvements.go`（`field task-status`）。
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use super::util::*;
use crate::bot::{ApiResult, DingTalkBot};
use crate::dingtalk::{files, DtError, DtResult};

/// `wait_field_ai_task` 的参数。
#[derive(Debug, Clone, Default)]
pub struct AitableFieldWaitAiOptions {
    /// 本轮任务所属 Base ID（必填）
    pub base_id: String,
    /// 本轮任务所属 Table ID（必填）
    pub table_id: String,
    /// 本轮已受理的 1～10 项任务数组（或其 JSON 字符串）：
    /// `[{"taskId":"T","fieldId":"F","recordIds":["R1"]}]`，字段不同，每项 1～500 个不同记录 ID
    pub tasks: Value,
    /// 状态请求与退避共同的总时限（0～30 分钟，默认 2 分钟）；0 只查询一批（最多 50 条）
    pub timeout: Option<Duration>,
    /// 可选私有检查点文件（相对工作目录）；新等待拒绝覆盖已有文件
    pub checkpoint: Option<String>,
    /// 从 `checkpoint` 恢复同一固定任务证据，只读续查未确认行
    pub resume: bool,
}

/* ------------------------------------------------------------------ */
/* 统计与检查点                                                        */
/* ------------------------------------------------------------------ */

/// dws `aitableTaskMetrics`。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct Metrics {
    pub invocations: i64,
    pub remote_calls: i64,
    pub read_calls: i64,
    pub write_calls: i64,
    pub request_ms: i64,
    pub backoff_ms: i64,
    pub response_bytes: i64,
}

impl Metrics {
    fn record_read(&mut self, started: Instant, raw: &Value) {
        self.remote_calls += 1;
        self.read_calls += 1;
        self.request_ms += started.elapsed().as_millis() as i64;
        self.response_bytes += serde_json::to_string(raw).map(|s| s.len()).unwrap_or(0) as i64;
    }
}

type Flags = BTreeMap<String, BTreeMap<String, bool>>;

/// dws `aiTaskEvidence`。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Evidence {
    pub body: Value,
    pub read: Flags,
    pub exact: Flags,
    pub queried: Flags,
}

/// dws `aiWaitCheckpoint`。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct AiWaitCheckpoint {
    pub version: i64,
    pub kind: String,
    pub identity: String,
    pub base_id: String,
    pub table_id: String,
    pub targets: Vec<Value>,
    pub progress: Evidence,
    pub metrics: Metrics,
    pub metrics_partial: bool,
    pub invocation_complete: bool,
    pub elapsed_ms: i64,
}

/// Go `encoding/json` 风格的规范序列化（对象键排序、转义 `<>&` 与 U+2028/2029），用于摘要与身份。
pub(super) fn go_json(v: &Value) -> String {
    fn esc(s: &str, out: &mut String) {
        out.push('"');
        for c in s.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                '<' | '>' | '&' | '\u{2028}' | '\u{2029}' => {
                    out.push_str(&format!("\\u{:04x}", c as u32))
                }
                c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                c => out.push(c),
            }
        }
        out.push('"');
    }
    fn walk(v: &Value, out: &mut String) {
        match v {
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                out.push('{');
                for (i, k) in keys.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    esc(k, out);
                    out.push(':');
                    walk(&m[*k], out);
                }
                out.push('}');
            }
            Value::Array(a) => {
                out.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    walk(x, out);
                }
                out.push(']');
            }
            Value::String(s) => esc(s, out),
            other => out.push_str(&other.to_string()),
        }
    }
    let mut s = String::new();
    walk(v, &mut s);
    s
}

pub(super) fn sha256_hex(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

/// dws `buildPlanIdentity`：绑定执行账号与组织（无 token 覆盖 / 网关覆盖时与 dws 计算一致）。
pub(super) fn identity(bot: &DingTalkBot) -> DtResult<String> {
    let u = bot.user();
    let corp = u
        .as_ref()
        .and_then(|u| u.corp_id.clone())
        .unwrap_or_default();
    let user = u
        .as_ref()
        .and_then(|u| u.user_id.clone())
        .unwrap_or_default();
    if corp.is_empty() || user.is_empty() {
        return Err(verr(
            "无法绑定实际执行账号与组织，请先登录（start）后再使用 checkpoint",
        ));
    }
    Ok(sha256_hex(&go_json(&json!([corp, user, "", "", ""]))))
}

/// 读取 ≤16 MiB 的 JSON 证据文件。
pub(super) fn read_task_file(path: &std::path::Path) -> Result<Value, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if meta.len() > 16 << 20 {
        return Err("任务证据文件超过 16 MiB".into());
    }
    let raw = std::fs::read(path).map_err(|e| e.to_string())?;
    serde_json::from_slice(&raw).map_err(|e| e.to_string())
}

/// 原子写 JSON（临时文件 + rename）。
pub(super) fn write_json_atomic(path: &std::path::Path, v: &impl Serialize) -> Result<(), String> {
    let mut raw = serde_json::to_vec_pretty(v).map_err(|e| e.to_string())?;
    raw.push(b'\n');
    let tmp = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
    std::fs::write(&tmp, &raw).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

/* ------------------------------------------------------------------ */
/* 任务目标与回执校验                                                  */
/* ------------------------------------------------------------------ */

/// dws `parseAITaskTargets`（`+field-wait-ai`）。
pub(super) fn parse_task_targets(v: &Value) -> DtResult<Vec<Value>> {
    let bad = || verr("tasks 必须为 1～10 项 JSON 数组");
    let tasks = match json_arg(v, "tasks").map_err(|_| bad())? {
        Value::Array(a) if !a.is_empty() && a.len() <= 10 => a,
        _ => return Err(bad()),
    };
    if tasks.iter().any(|t| !t.is_object() && !t.is_null()) {
        return Err(bad());
    }
    let mut fields = HashSet::new();
    for t in &tasks {
        let (id, field) = (sv(t, &["taskId"]), sv(t, &["fieldId"]));
        let ids = t.get("recordIds").and_then(Value::as_array);
        let ok_ids = ids.is_some_and(|a| !a.is_empty() && a.len() <= 500);
        if id.is_empty() || field.is_empty() || fields.contains(&field) || !ok_ids {
            return Err(verr(
                "每任务 taskId/fieldId 非空且字段不同，recordIds 为 1～500 个不同 ID",
            ));
        }
        fields.insert(field);
        let mut seen = HashSet::new();
        for r in ids.into_iter().flatten() {
            match r.as_str() {
                Some(s) if !s.is_empty() && seen.insert(s) => {}
                _ => return Err(verr("recordIds 必须为不同的非空字符串")),
            }
        }
    }
    Ok(tasks)
}

/// dws `aitableImprovementArrayFlag` + `validateAitableTaskTargets`（`field task-status`）。
fn parse_status_targets(v: &Value) -> DtResult<Vec<Value>> {
    let bad = || verr("--tasks 必须为 1～10 项对象数组");
    let items = match json_arg(v, "tasks").map_err(|_| bad())? {
        Value::Array(a) if !a.is_empty() && a.len() <= 10 => a,
        _ => return Err(bad()),
    };
    if items.iter().any(Value::is_null) {
        return Err(verr("数组项不能为 null"));
    }
    if items.iter().any(|i| !i.is_object()) {
        return Err(bad());
    }
    let mut fields = HashSet::new();
    for item in &items {
        let task = item.get("taskId").and_then(Value::as_str).unwrap_or("");
        let field = item.get("fieldId").and_then(Value::as_str).unwrap_or("");
        let ids = item.get("recordIds").and_then(Value::as_array);
        let n = ids.map(Vec::len).unwrap_or(0);
        if task.trim().is_empty()
            || field.trim().is_empty()
            || fields.contains(field)
            || n == 0
            || n > 500
        {
            return Err(verr(
                "taskId/fieldId 必须非空、字段不同，recordIds 为 1～500 个不同 ID",
            ));
        }
        fields.insert(field.to_string());
        let mut seen = HashSet::new();
        for raw in ids.into_iter().flatten() {
            let id = raw.as_str().unwrap_or("");
            if id.trim().is_empty() || !seen.insert(id) {
                return Err(verr("recordIds 必须为不同的非空字符串"));
            }
        }
    }
    Ok(items)
}

fn target_record_ids(t: &Value) -> Vec<String> {
    t.get("recordIds")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// dws `validateAITaskStatusReceipt`：回执必须精确绑定本轮固定目标。
pub(super) fn validate_status_receipt(body: &Value, targets: &[Value]) -> Result<(), String> {
    if let Some(v) = body.get("successTerminalVerifiable") {
        if !v.is_boolean() {
            return Err("AI 成功终态能力标记必须为布尔值".into());
        }
    }
    for k in ["queryComplete", "queryRetryable", "queryBudgetExhausted"] {
        if body.get(k).is_some_and(|v| !v.is_boolean()) {
            return Err("AI 查询完整性标记必须为布尔值".into());
        }
    }
    let t = |k: &str| body.get(k) == Some(&json!(true));
    if t("queryComplete") && (t("queryRetryable") || t("queryBudgetExhausted")) {
        return Err("AI 查询完整性与续查标记矛盾".into());
    }
    let returned = match find_named_list(body, &["tasks"]) {
        Some(r) if r.len() == targets.len() => r,
        _ => return Err("AI 状态回执缺少完整任务集合".into()),
    };
    if body.get("resultReadableVerified") != Some(&json!(false)) {
        return Err("AI 状态查询尚未核验记录可读性，不接受结果可读声明".into());
    }
    let Some(version_available) = body.get("resultVersionAvailable").and_then(Value::as_bool)
    else {
        return Err("AI 写回版本能力标记必须为布尔值".into());
    };
    let mut any_version = false;
    let mut all_terminal = true;
    for (i, target) in targets.iter().enumerate() {
        let task = &returned[i];
        let same = |k: &str| task.get(k).is_some() && task.get(k) == target.get(k);
        if !same("taskId")
            || !same("fieldId")
            || !declared_matches(
                task.get("recordIds").unwrap_or(&Value::Null),
                target.get("recordIds").unwrap_or(&Value::Null),
            )
        {
            return Err("AI 状态回执不是本轮固定目标".into());
        }
        let ids = target_record_ids(target);
        let rows = match find_named_list(task, &["rows"]) {
            Some(r) if r.len() == ids.len() => r,
            _ => return Err("AI 状态回执缺少本轮完整行集合".into()),
        };
        let allowed: HashSet<&String> = ids.iter().collect();
        let mut seen = HashSet::new();
        let mut terminal = true;
        for row in &rows {
            let id = sv(row, &["recordId"]);
            if !allowed.contains(&id)
                || !seen.insert(id.clone())
                || row.get("taskId") != target.get("taskId")
                || row.get("fieldId") != target.get("fieldId")
            {
                return Err("AI 行状态身份缺失、重复或不属于本轮任务".into());
            }
            let state = row.get("state").and_then(Value::as_str).unwrap_or("");
            let finished = match state {
                "succeeded" | "failed" | "timed_out" | "cancelled" => true,
                "queued" | "running" | "writing" | "unknown" => false,
                _ => return Err("AI 行状态不属于已核准协议".into()),
            };
            match row.get("resultVersion") {
                Some(Value::Null) | None => {
                    if state == "succeeded" {
                        return Err("AI 成功行缺少本轮写回版本证据".into());
                    }
                }
                Some(v) => {
                    let ok = v
                        .as_f64()
                        .is_some_and(|f| f >= 0.0 && f.is_finite() && f.trunc() == f);
                    if !ok || state != "succeeded" {
                        return Err("AI 行写回版本缺少有效成功行证据".into());
                    }
                    any_version = true;
                }
            }
            if row.get("terminal") != Some(&json!(finished)) {
                return Err("AI 行状态与终态标识不一致".into());
            }
            terminal = terminal && finished;
        }
        if task.get("terminalVerified") != Some(&json!(terminal)) {
            return Err("AI 字段终态标识与完整行状态不一致".into());
        }
        all_terminal = all_terminal && terminal;
    }
    if version_available != any_version {
        return Err("AI 写回版本标记与本轮行证据不一致".into());
    }
    if body.get("terminalVerified") != Some(&json!(all_terminal)) {
        return Err("AI 聚合终态标识与本轮完整行状态不一致".into());
    }
    Ok(())
}

/// dws `aiTaskTerminalFailure`：存在失败 / 超时 / 取消行。
pub(super) fn terminal_failure(body: &Value) -> bool {
    find_named_list(body, &["tasks"])
        .unwrap_or_default()
        .iter()
        .any(|t| {
            find_named_list(t, &["rows"])
                .unwrap_or_default()
                .iter()
                .any(|r| {
                    matches!(
                        r.get("state").and_then(Value::as_str),
                        Some("failed" | "timed_out" | "cancelled")
                    )
                })
        })
}

/* ------------------------------------------------------------------ */
/* 进度（dws aiTaskPoll）                                              */
/* ------------------------------------------------------------------ */

pub(super) struct Poll {
    base: String,
    table: String,
    targets: Vec<Value>,
    flags: Map<String, Value>,
    rows: HashMap<String, HashMap<String, Value>>,
    read: Flags,
    exact: Flags,
    queried: Flags,
}

fn flag(m: &Flags, f: &str, id: &str) -> bool {
    m.get(f).and_then(|x| x.get(id)).copied().unwrap_or(false)
}

impl Poll {
    pub fn new(base: &str, table: &str, targets: &[Value]) -> Self {
        let mut p = Poll {
            base: base.into(),
            table: table.into(),
            targets: targets.to_vec(),
            flags: Map::new(),
            rows: HashMap::new(),
            read: Flags::new(),
            exact: Flags::new(),
            queried: Flags::new(),
        };
        for t in targets {
            let field = sv(t, &["fieldId"]);
            let rows = p.rows.entry(field.clone()).or_default();
            for id in target_record_ids(t) {
                rows.insert(
                    id.clone(),
                    json!({"taskId": t.get("taskId"), "fieldId": field, "recordId": id, "state": "unknown", "terminal": false}),
                );
            }
            p.read.entry(field.clone()).or_default();
            p.exact.entry(field.clone()).or_default();
            p.queried.entry(field).or_default();
        }
        p.refresh();
        p
    }

    fn task_rows(&self, t: &Value) -> Vec<Value> {
        let field = sv(t, &["fieldId"]);
        target_record_ids(t)
            .iter()
            .filter_map(|id| self.rows.get(&field).and_then(|r| r.get(id)).cloned())
            .collect()
    }

    fn task_terminal(&self, t: &Value) -> bool {
        self.task_rows(t)
            .iter()
            .all(|r| r.get("terminal") == Some(&json!(true)))
    }

    /// 完整进度回执（含逐行状态）。
    pub fn body(&self) -> Value {
        let mut m = Map::new();
        m.insert("baseId".into(), json!(self.base));
        m.insert("tableId".into(), json!(self.table));
        m.insert("resultReadableVerified".into(), json!(false));
        let tasks: Vec<Value> = self
            .targets
            .iter()
            .map(|t| {
                json!({
                    "taskId": t.get("taskId"), "fieldId": t.get("fieldId"), "recordIds": t.get("recordIds"),
                    "rows": self.task_rows(t), "terminalVerified": self.task_terminal(t),
                })
            })
            .collect();
        m.insert("tasks".into(), Value::Array(tasks));
        for (k, v) in &self.flags {
            m.insert(k.clone(), v.clone());
        }
        Value::Object(m)
    }

    pub fn set_extra(&mut self, k: &str, v: Value) {
        self.flags.insert(k.into(), v);
    }

    pub fn evidence(&self) -> Evidence {
        Evidence {
            body: self.body(),
            read: self.read.clone(),
            exact: self.exact.clone(),
            queried: self.queried.clone(),
        }
    }

    pub(super) fn is_true(&self, k: &str) -> bool {
        self.flags.get(k) == Some(&json!(true))
    }

    /// 本轮剩余批次：先未查询过的行，再已查询的行；每批最多 50 条。
    pub(super) fn batches(&mut self) -> Vec<Value> {
        let unread = self.targets.iter().any(|t| {
            let field = sv(t, &["fieldId"]);
            target_record_ids(t).iter().any(|id| {
                self.rows[&field][id].get("terminal") != Some(&json!(true))
                    && !flag(&self.queried, &field, id)
            })
        });
        if !unread {
            for q in self.queried.values_mut() {
                q.clear();
            }
        }
        let mut out = Vec::new();
        for read in [false, true] {
            for t in &self.targets {
                let field = sv(t, &["fieldId"]);
                let ids: Vec<String> = target_record_ids(t)
                    .into_iter()
                    .filter(|id| {
                        self.rows[&field][id].get("terminal") != Some(&json!(true))
                            && flag(&self.queried, &field, id) == read
                    })
                    .collect();
                for chunk in ids.chunks(50) {
                    out.push(
                        json!({"taskId": t.get("taskId"), "fieldId": field, "recordIds": chunk}),
                    );
                }
            }
        }
        out
    }

    fn queried_field(&self, field: &str) -> bool {
        self.queried
            .get(field)
            .is_some_and(|m| m.values().any(|b| *b))
    }

    pub(super) fn merge(&mut self, body: &Value) {
        let complete = body.get("queryComplete") != Some(&json!(false));
        let exact = body.get("successTerminalVerifiable") == Some(&json!(true));
        for task in find_named_list(body, &["tasks"]).unwrap_or_default() {
            let field = sv(&task, &["fieldId"]);
            for row in find_named_list(&task, &["rows"]).unwrap_or_default() {
                let id = sv(&row, &["recordId"]);
                self.queried
                    .entry(field.clone())
                    .or_default()
                    .insert(id.clone(), true);
                self.read
                    .entry(field.clone())
                    .or_default()
                    .insert(id.clone(), complete);
                self.exact
                    .entry(field.clone())
                    .or_default()
                    .insert(id.clone(), exact);
                if let Some(old) = self.rows.get_mut(&field).and_then(|r| r.get_mut(&id)) {
                    let new_known = row.get("state").and_then(Value::as_str) != Some("unknown");
                    let old_unknown = old.get("state").and_then(Value::as_str) == Some("unknown");
                    if new_known || old_unknown {
                        *old = row.clone();
                    }
                }
            }
        }
        let exhausted = self.is_true("queryBudgetExhausted")
            || body.get("queryBudgetExhausted") == Some(&json!(true));
        self.flags
            .insert("queryBudgetExhausted".into(), json!(exhausted));
        self.refresh();
    }

    fn refresh(&mut self) {
        let (mut terminal, mut complete, mut exact, mut version) = (true, true, true, false);
        for t in &self.targets {
            let field = sv(t, &["fieldId"]);
            for id in target_record_ids(t) {
                let row = &self.rows[&field][&id];
                terminal = terminal && row.get("terminal") == Some(&json!(true));
                complete = complete && flag(&self.read, &field, &id);
                exact = exact && flag(&self.exact, &field, &id);
                version = version || row.get("resultVersion").is_some_and(|v| !v.is_null());
            }
        }
        self.flags
            .insert("terminalVerified".into(), json!(terminal));
        self.flags
            .insert("successTerminalVerifiable".into(), json!(exact));
        self.flags.insert("queryComplete".into(), json!(complete));
        self.flags.insert("queryRetryable".into(), json!(!complete));
        self.flags
            .insert("resultVersionAvailable".into(), json!(version));
        if complete || !self.flags.contains_key("queryBudgetExhausted") {
            self.flags
                .insert("queryBudgetExhausted".into(), json!(false));
        }
    }
}

/// dws `restoreAITaskPoll`：校验保存的证据并恢复。
pub(super) fn restore(
    base: &str,
    table: &str,
    targets: &[Value],
    saved: &Evidence,
) -> Result<Poll, String> {
    parse_task_targets(&Value::Array(targets.to_vec())).map_err(|e| e.message)?;
    if sv(&saved.body, &["baseId"]) != base || sv(&saved.body, &["tableId"]) != table {
        return Err("AI 检查点目标不匹配".into());
    }
    validate_status_receipt(&saved.body, targets)
        .map_err(|e| format!("AI 检查点行证据无效: {e}"))?;
    let mut p = Poll::new(base, table, targets);
    for task in find_named_list(&saved.body, &["tasks"]).unwrap_or_default() {
        let field = sv(&task, &["fieldId"]);
        for row in find_named_list(&task, &["rows"]).unwrap_or_default() {
            let id = sv(&row, &["recordId"]);
            if let (Some(dst), Some(src)) = (
                p.rows.get_mut(&field).and_then(|r| r.get_mut(&id)),
                row.as_object(),
            ) {
                if let Some(d) = dst.as_object_mut() {
                    for (k, v) in src {
                        d.insert(k.clone(), v.clone());
                    }
                }
            }
            for (dst, src) in [
                (&mut p.read, &saved.read),
                (&mut p.exact, &saved.exact),
                (&mut p.queried, &saved.queried),
            ] {
                dst.entry(field.clone())
                    .or_default()
                    .insert(id.clone(), flag(src, &field, &id));
            }
        }
    }
    let exhausted = saved.body.get("queryBudgetExhausted") == Some(&json!(true));
    p.flags
        .insert("queryBudgetExhausted".into(), json!(exhausted));
    p.refresh();
    Ok(p)
}

/* ------------------------------------------------------------------ */
/* 方法                                                                */
/* ------------------------------------------------------------------ */

struct CheckpointFile {
    path: Option<PathBuf>,
    state: AiWaitCheckpoint,
}

impl CheckpointFile {
    fn save(&self) -> Result<(), String> {
        match &self.path {
            Some(p) => write_json_atomic(p, &self.state),
            None => Ok(()),
        }
    }
}

enum Outcome {
    Done,
    TimedOut,
    Failed(Box<ApiResult>),
}

impl crate::products::AitableApi<'_> {
    /// 一次只读查询本轮 AI 固定目标的逐行状态，不重新触发 AI（dws `aitable field task-status`）。返回 MCP `data`。
    pub async fn get_field_task_status(
        &self,
        base_id: &str,
        table_id: &str,
        tasks: &Value,
    ) -> ApiResult {
        let tool = "get_ai_field_task_status";
        let args = (|| -> DtResult<Value> {
            Ok(json!({
                "baseId": req(base_id, "base-id")?,
                "tableId": req(table_id, "table-id")?,
                "tasks": parse_status_targets(tasks)?,
            }))
        })();
        match args {
            Ok(a) => read_data(self, MAIN, tool, a).await,
            Err(e) => err_result(MAIN, tool, &e),
        }
    }

    /// 按本轮 taskId 和固定记录集合只读等待终态（dws `aitable +field-wait-ai`）。
    ///
    /// 每次查询最多 50 条，累计已获状态；`terminalVerified` 与 `resultReadableVerified`（恒为 false）是独立证据。
    /// 结束时 `ok=true`，data 为累计进度并附 `operation = {id, state: pending | terminal_results_unverified,
    /// timedOut, remainingTasks}`；存在失败 / 超时 / 取消行时 `ok=false`（`aitable_ai_task_terminal_failure`）。
    /// dry_run 下直接报错（等待需要真实只读查询）。
    pub async fn wait_field_ai_task(&self, o: AitableFieldWaitAiOptions) -> ApiResult {
        let tool = "get_ai_field_task_status";
        if self.options().dry_run {
            return ApiResult::invalid("任务状态等待需要真实只读查询；dry-run 不能确认本轮终态");
        }
        let prepared = (|| -> DtResult<(String, String, Vec<Value>, Duration)> {
            let base = req(&o.base_id, "base-id")?;
            let table = req(&o.table_id, "table-id")?;
            let tasks = parse_task_targets(&o.tasks)?;
            let budget = o.timeout.unwrap_or(Duration::from_secs(120));
            if budget > Duration::from_secs(30 * 60) {
                return Err(verr("timeout 必须为 0s～30m 的时长"));
            }
            Ok((base, table, tasks, budget))
        })();
        let (base, table, tasks, budget) = match prepared {
            Ok(p) => p,
            Err(e) => return err_result(MAIN, tool, &e),
        };
        let mut cp = match open_checkpoint(self, &o, &base, &table, &tasks) {
            Ok(c) => c,
            Err(e) => return err_result(MAIN, tool, &e),
        };
        let mut progress = if o.resume {
            match restore(&base, &table, &tasks, &cp.state.progress) {
                Ok(p) => p,
                Err(e) => return err_result(MAIN, tool, &verr(e)),
            }
        } else {
            Poll::new(&base, &table, &tasks)
        };
        cp.state.metrics.invocations += 1;
        cp.state.invocation_complete = false;
        let started = Instant::now();
        let previous_elapsed = cp.state.elapsed_ms;
        let persist = |cp: &mut CheckpointFile, p: &Poll| -> Result<(), String> {
            cp.state.progress = p.evidence();
            cp.state.elapsed_ms = previous_elapsed + started.elapsed().as_millis() as i64;
            cp.save()
        };
        if let Err(e) = persist(&mut cp, &progress) {
            return err_result(MAIN, tool, &aerr("checkpoint_write_failed", e));
        }
        let deadline = (!budget.is_zero()).then(|| started + budget);
        let once = budget.is_zero();
        let left = |d: Option<Instant>| d.map(|d| d.saturating_duration_since(Instant::now()));
        let mut polls: u64 = 0;
        let mut persist_err: Option<String> = None;
        let outcome = 'outer: loop {
            if terminal_failure(&progress.body()) {
                break Outcome::Failed(Box::new(terminal_failure_result(tool, &progress)));
            }
            if progress.is_true("terminalVerified") {
                break Outcome::Done;
            }
            for batch in progress.batches() {
                if left(deadline).is_some_and(|l| l.is_zero()) {
                    break 'outer Outcome::TimedOut;
                }
                polls += 1;
                let call_started = Instant::now();
                let args = json!({"baseId": base, "tableId": table, "tasks": [batch.clone()]});
                let call = match left(deadline) {
                    Some(l) => tokio::time::timeout(l, rd(self, MAIN, tool, args))
                        .await
                        .ok(),

                    None => Some(rd(self, MAIN, tool, args).await),
                };
                let call_err: Option<DtError> = match &call {
                    None => None,
                    Some(Err(e)) => Some(e.clone()),
                    Some(Ok(raw)) => {
                        cp.state.metrics.record_read(call_started, raw);
                        let body = response_object(raw);
                        if sv(body, &["baseId"]) != base || sv(body, &["tableId"]) != table {
                            Some(aerr("invalid_response", "AI 状态查询目标不一致"))
                        } else if let Err(e) =
                            validate_status_receipt(body, std::slice::from_ref(&batch))
                        {
                            Some(aerr("invalid_response", e))
                        } else {
                            progress.merge(body);
                            None
                        }
                    }
                };
                if matches!(call, Some(Err(_)) | None) {
                    cp.state.metrics.record_read(call_started, &Value::Null);
                }
                if let Err(e) = persist(&mut cp, &progress) {
                    persist_err = Some(e);
                    break 'outer Outcome::Done;
                }
                if call.is_none() {
                    break 'outer Outcome::TimedOut;
                }
                if let Some(e) = call_err {
                    let r = err_with_data(MAIN, tool, &e, json!({"result": progress.body()}));
                    break 'outer Outcome::Failed(Box::new(r));
                }
                if terminal_failure(&progress.body()) {
                    break 'outer Outcome::Failed(Box::new(terminal_failure_result(
                        tool, &progress,
                    )));
                }
                if progress.is_true("terminalVerified") || once {
                    break 'outer Outcome::Done;
                }
            }
            let backoff =
                Duration::from_millis(polls.saturating_mul(250)).min(Duration::from_secs(2));
            let wait_started = Instant::now();
            let timed_out = match left(deadline) {
                Some(l) if l < backoff => {
                    sleep(l).await;
                    true
                }
                _ => {
                    sleep(backoff).await;
                    false
                }
            };
            cp.state.metrics.backoff_ms += wait_started.elapsed().as_millis() as i64;
            if let Err(e) = persist(&mut cp, &progress) {
                persist_err = Some(e);
                break Outcome::Done;
            }
            if timed_out {
                break Outcome::TimedOut;
            }
        };
        let timed_out = matches!(outcome, Outcome::TimedOut);
        let result = match outcome {
            Outcome::Failed(r) => *r,
            _ => {
                // 剩余目标（按字段合并；未查询过的字段在前）
                let mut remaining: Vec<Value> = Vec::new();
                for b in progress.batches() {
                    let field = sv(&b, &["fieldId"]);
                    if let Some(prev) = remaining.iter_mut().find(|r| sv(r, &["fieldId"]) == field)
                    {
                        if let (Some(dst), Some(src)) =
                            (prev["recordIds"].as_array_mut(), b["recordIds"].as_array())
                        {
                            dst.extend(src.iter().cloned());
                        }
                    } else {
                        remaining.push(b);
                    }
                }
                remaining.sort_by_key(|r| progress.queried_field(&sv(r, &["fieldId"])));
                progress.set_extra("polls", json!(polls));
                progress.set_extra("elapsedMs", json!(started.elapsed().as_millis() as i64));
                progress.set_extra(
                    "metrics",
                    serde_json::to_value(&cp.state.metrics).unwrap_or(Value::Null),
                );
                let state = if progress.is_true("terminalVerified") {
                    "terminal_results_unverified"
                } else {
                    "pending"
                };
                let mut data = progress.body();
                data["operation"] = json!({
                    "id": sv(&tasks[0], &["taskId"]), "state": state, "timedOut": timed_out,
                    "remainingTasks": remaining, "checkpoint": o.checkpoint,
                });
                ok_result(MAIN, tool, data)
            }
        };
        cp.state.invocation_complete = true;
        if let Err(e) = persist(&mut cp, &progress) {
            persist_err.get_or_insert(e);
        }
        if let Some(e) = persist_err {
            let mut r = result;
            r.ok = false;
            r.error = Some(format!("写入检查点失败: {e}"));
            r.error_code = Some("checkpoint_write_failed".into());
            return r;
        }
        result
    }
}

fn terminal_failure_result(tool: &str, p: &Poll) -> ApiResult {
    let e = aerr(
        "aitable_ai_task_terminal_failure",
        "本轮 AI 任务存在失败、超时或取消项，保留任务 ID 与原始行状态",
    );
    err_with_data(MAIN, tool, &e, json!({"result": p.body()}))
}

/// dws `openAIWaitCheckpoint`。
fn open_checkpoint(
    bot: &DingTalkBot,
    o: &AitableFieldWaitAiOptions,
    base: &str,
    table: &str,
    tasks: &[Value],
) -> DtResult<CheckpointFile> {
    let state = AiWaitCheckpoint {
        version: 1,
        kind: "ai_wait".into(),
        base_id: base.into(),
        table_id: table.into(),
        targets: tasks.to_vec(),
        ..Default::default()
    };
    let Some(raw) = o.checkpoint.as_deref().filter(|s| !s.is_empty()) else {
        if o.resume {
            return Err(verr("resume 需要 checkpoint"));
        }
        return Ok(CheckpointFile { path: None, state });
    };
    let ident = identity(bot)?;
    let path = files::safe_input_path(&bot.options().cwd, raw)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| verr(format!("创建检查点目录失败: {e}")))?;
    }
    let mut state = AiWaitCheckpoint {
        identity: ident.clone(),
        ..state
    };
    if o.resume {
        let loaded: Option<AiWaitCheckpoint> = read_task_file(&path)
            .ok()
            .and_then(|v| serde_json::from_value(v).ok());
        let Some(mut loaded) = loaded.filter(|l| {
            l.version == 1
                && l.kind == "ai_wait"
                && l.identity == ident
                && l.base_id == base
                && l.table_id == table
                && json_eq(
                    &Value::Array(l.targets.clone()),
                    &Value::Array(tasks.to_vec()),
                )
        }) else {
            return Err(verr("AI 检查点不可读或计划、身份、目标不匹配"));
        };
        loaded.metrics_partial = loaded.metrics_partial || !loaded.invocation_complete;
        state = loaded;
    } else {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| verr(format!("新等待拒绝覆盖已有检查点: {e}")))?;
    }
    Ok(CheckpointFile {
        path: Some(path),
        state,
    })
}
