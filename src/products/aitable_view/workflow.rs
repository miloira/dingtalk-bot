//! 自动化工作流：启用 / 禁用 / 详情 / 列表（含有界全量遍历）/ 立即执行 / 执行历史 / 编辑文档示例。
//!
//! 移植自 dws `internal/shortcut/aitable/{aitable,parity_workflow_list}.go` 的 `+workflow-*` 与
//! `internal/helpers/aitable.go` 的 `aitable workflow ...` 原子命令。创建 / 更新 / 部署见 `workflow_deploy.rs`。
use std::collections::HashSet;

use serde_json::{json, Map, Value};

use super::common::*;
use crate::bot::ApiResult;
use crate::dingtalk::{DtError, DtResult};
use crate::products::oa::common::{rerr, verr};

/// `list_workflows` 选项（`+workflow-list`）。
#[derive(Debug, Clone, Default)]
pub struct AitableWorkflowListOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// 每页数量，默认 20，范围 1-100
    pub limit: Option<i64>,
    /// 分页偏移量，默认 0，不能小于 0
    pub offset: Option<i64>,
    /// 有界遍历全部工作流
    pub all: bool,
    /// 全量遍历页数上限，默认 50，范围 1-1000
    pub page_limit: Option<i64>,
    /// 在完整集合中按状态过滤：enabled / disabled（必须 `all=true`）
    pub status: Option<String>,
}

/// `run_workflow` 选项（`aitable workflow run`）。
#[derive(Debug, Clone, Default)]
pub struct AitableWorkflowRunOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// 工作流 ID（必填）
    pub workflow_id: String,
    /// 记录类触发器绑定的 Table ID；定时触发器不传
    pub table_id: Option<String>,
    /// 触发的记录 ID（记录类触发器必填，1-5 个且不重复）；定时触发器不传
    pub record_ids: Vec<String>,
}

/// `list_workflow_history` 选项（`aitable workflow history`）。
#[derive(Debug, Clone, Default)]
pub struct AitableWorkflowHistoryOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// 工作流 ID（必填，发送为 flowId）
    pub workflow_id: String,
    /// 执行状态：success / failed / running / break / untrigger；不传表示全部
    pub status: Option<String>,
    /// 开始时间（Unix 毫秒，>= 0）
    pub after_time: Option<i64>,
    /// 结束时间（Unix 毫秒，>= 0；同时传入时 after_time 必须小于它）
    pub before_time: Option<i64>,
    /// 页码，从 0 开始，默认 0
    pub page: Option<i64>,
    /// 每页条数 1-100，默认 20
    pub size: Option<i64>,
}

fn wf_args(base_id: &str, workflow_id: &str) -> DtResult<Value> {
    Ok(
        json!({ "baseId": need(base_id, "base-id")?, "workflowId": need(workflow_id, "workflow-id")? }),
    )
}

/// dws `workflowListProject`：投影为 `{workflowId, name, status}`。
fn workflow_list_project(data: &Value) -> DtResult<Vec<Map<String, Value>>> {
    let raw = resolve_named_list(
        "list_workflows",
        data,
        &["workflows", "result", "data", "list", "items"],
        &["workflows", "list", "items", "result", "data"],
    )?;
    let mut out = Vec::with_capacity(raw.len());
    for (i, item) in raw.iter().enumerate() {
        let Value::Object(m) = item else {
            return Err(rerr(
                "malformed_response",
                format!(
                    "list_workflows response item {i} must be an object, got {}",
                    type_name(item)
                ),
            ));
        };
        let mut row = Map::new();
        for (key, aliases) in [
            (
                "workflowId",
                &["workflowId", "flowId", "workflow_id", "id"][..],
            ),
            ("name", &["name", "workflowName", "title"][..]),
            ("status", &["status", "enabled", "isEnabled", "state"][..]),
        ] {
            if let Some(v) = first_present(m, aliases) {
                row.insert(key.into(), v.clone());
            }
        }
        if !row.contains_key("workflowId") {
            return Err(rerr(
                "malformed_response",
                format!("list_workflows response item {i} is missing workflowId"),
            ));
        }
        out.push(row);
    }
    Ok(out)
}

/// dws `workflowEnabled`：(是否启用, 是否可判定)。
fn workflow_enabled(v: Option<&Value>) -> (bool, bool) {
    match v {
        Some(Value::Bool(b)) => (*b, true),
        Some(Value::String(s)) => match s.to_lowercase().as_str() {
            "enabled" | "enable" | "true" | "running" | "active" => (true, true),
            "disabled" | "disable" | "false" | "stopped" | "stop" | "inactive" => (false, true),
            _ => (false, false),
        },
        _ => (false, false),
    }
}

/// dws `validateWorkflowRunFlags`：返回清洗后的 (tableId, recordIds)。
fn validate_run(o: &AitableWorkflowRunOptions) -> DtResult<(String, Vec<String>)> {
    let table = o.table_id.as_deref().unwrap_or_default().trim().to_string();
    let mut seen: HashSet<String> = HashSet::new();
    let mut cleaned = Vec::new();
    for r in o.record_ids.iter().flat_map(|s| s.split(',')) {
        let r = r.trim();
        if r.is_empty() {
            continue;
        }
        if !seen.insert(r.to_string()) {
            return Err(verr(format!("--record-ids 不能包含重复值 {r:?}")));
        }
        cleaned.push(r.to_string());
    }
    if o.table_id.is_some() && table.is_empty() {
        return Err(verr("--table-id 不能为空"));
    }
    if !o.record_ids.is_empty() && cleaned.is_empty() {
        return Err(verr("--record-ids 必须包含 1 到 5 个非空记录 ID"));
    }
    if cleaned.len() > 5 {
        return Err(verr(format!(
            "--record-ids 最多支持 5 个记录 ID，got {}",
            cleaned.len()
        )));
    }
    if table.is_empty() != cleaned.is_empty() {
        return Err(verr(
            "--table-id 与 --record-ids 必须同时提供；定时触发工作流则两者都不传",
        ));
    }
    Ok((table, cleaned))
}

/// dws `validateWorkflowHistoryFlags`。
fn validate_history(o: &AitableWorkflowHistoryOptions) -> DtResult<()> {
    if let Some(p) = o.page {
        if p < 0 {
            return Err(verr(format!("--page 必须 >= 0，got {p}")));
        }
    }
    if let Some(s) = o.size {
        if !(1..=100).contains(&s) {
            return Err(verr(format!("--size 必须在 [1, 100] 范围内，got {s}")));
        }
    }
    for (name, v) in [("after-time", o.after_time), ("before-time", o.before_time)] {
        if let Some(v) = v {
            if v < 0 {
                return Err(verr(format!(
                    "--{name} 必须是 >= 0 的 Unix 毫秒时间戳，got {v}"
                )));
            }
        }
    }
    if let (Some(a), Some(b)) = (o.after_time, o.before_time) {
        if a >= b {
            return Err(verr(format!(
                "--after-time 必须小于 --before-time，got {a} >= {b}"
            )));
        }
    }
    if let Some(s) = o.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !["success", "failed", "running", "break", "untrigger"].contains(&s) {
            return Err(verr(format!(
                "--status 取值无效 {s:?}（可选 success、failed、running、break、untrigger）"
            )));
        }
    }
    Ok(())
}

/// 工具不存在（MCP 未部署该工具）的错误。
fn tool_not_found(e: &DtError) -> bool {
    let s = format!(
        "{} {}",
        e.message.to_lowercase(),
        e.code.clone().unwrap_or_default().to_lowercase()
    );
    [
        "tool not found",
        "unknown tool",
        "tool_not_found",
        "method not found",
        "no such tool",
        "not found tool",
        "-32601",
    ]
    .iter()
    .any(|k| s.contains(k))
}

impl crate::products::AitableApi<'_> {
    /// 启用工作流（dws `aitable +workflow-enable` / `aitable workflow enable`）。
    pub async fn enable_workflow(&self, base_id: &str, workflow_id: &str) -> ApiResult {
        write(
            self,
            "启用工作流",
            HELPER,
            "enable_workflow",
            wf_args(base_id, workflow_id),
        )
        .await
    }

    /// 禁用工作流（dws `aitable +workflow-disable` / `aitable workflow disable`，影响业务自动化）。
    pub async fn disable_workflow(&self, base_id: &str, workflow_id: &str) -> ApiResult {
        write(
            self,
            "禁用工作流",
            HELPER,
            "disable_workflow",
            wf_args(base_id, workflow_id),
        )
        .await
    }

    /// 获取单个工作流详情（dws `aitable +workflow-get` / `aitable workflow get`，含 flowSchema）。
    pub async fn get_workflow(&self, base_id: &str, workflow_id: &str) -> ApiResult {
        match wf_args(base_id, workflow_id) {
            Ok(a) => self.read(HELPER, "get_workflow", a).await,
            Err(e) => fail_at(HELPER, "get_workflow", &e),
        }
    }

    /// 列出工作流（dws `aitable +workflow-list`）：投影为 `{count, workflows, hasMore, nextOffset?}`；
    /// `all=true` 时有界遍历全部页（附 complete / scannedCount），`status` 只能配合 `all` 使用。
    pub async fn list_workflows(&self, o: AitableWorkflowListOptions) -> ApiResult {
        const TOOL: &str = "list_workflows";
        let checked = (|| {
            let base = need(&o.base_id, "base-id")?;
            let limit = o.limit.unwrap_or(20);
            let offset = o.offset.unwrap_or(0);
            if !(1..=100).contains(&limit) || offset < 0 {
                return Err(verr("workflow limit must be 1-100 and offset nonnegative"));
            }
            let status = o.status.as_deref().map(str::trim).map(str::to_string);
            if status.is_some() && !o.all {
                return Err(verr(
                    "--status requires --all so filtering covers the complete workflow set",
                ));
            }
            if let Some(s) = &status {
                if s != "enabled" && s != "disabled" {
                    return Err(verr(format!(
                        "--status 取值无效 {s:?}（可选 enabled、disabled）"
                    )));
                }
            }
            let page_limit = o.page_limit.unwrap_or(50);
            if !(1..=1000).contains(&page_limit) {
                return Err(verr("--page-limit must be 1-1000"));
            }
            Ok((base, limit, offset, status, page_limit))
        })();
        let (base, limit, mut offset, status, page_limit) = match checked {
            Ok(x) => x,
            Err(e) => return fail_at(HELPER, TOOL, &e),
        };
        let mut rows: Vec<Value> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut scanned = 0usize;
        for _ in 0..page_limit {
            let raw = match call(
                self,
                HELPER,
                TOOL,
                json!({ "baseId": base, "limit": limit, "offset": offset }),
            )
            .await
            {
                Ok(v) => v,
                Err(e) => return fail_at(HELPER, TOOL, &e),
            };
            let list = match workflow_list_project(&raw) {
                Ok(l) => l,
                Err(e) => return fail_at(HELPER, TOOL, &e),
            };
            let (_, mut more, known) = pagination(&raw);
            if !known {
                more = list.len() as i64 == limit;
            }
            for row in &list {
                let id = row
                    .get("workflowId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if id.is_empty() || !seen.insert(id) {
                    return fail_at(
                        HELPER,
                        TOOL,
                        &rerr(
                            "incomplete_listing",
                            "workflow list has missing/duplicate ID; completeness is unknown",
                        ),
                    );
                }
                scanned += 1;
                if let Some(s) = &status {
                    let (enabled, known) = workflow_enabled(row.get("status"));
                    if !known {
                        return fail_at(
                            HELPER,
                            TOOL,
                            &rerr(
                                "unknown_status",
                                "workflow status is unknown; cannot filter truthfully",
                            ),
                        );
                    }
                    if enabled != (s == "enabled") {
                        continue;
                    }
                }
                rows.push(Value::Object(row.clone()));
            }
            offset += list.len() as i64;
            if !o.all || !more {
                let mut out = json!({ "count": rows.len(), "workflows": rows, "hasMore": more });
                if more {
                    out["nextOffset"] = json!(offset);
                }
                if o.all {
                    out["complete"] = json!(true);
                    out["scannedCount"] = json!(scanned);
                }
                return ok_at(HELPER, TOOL, out);
            }
            if list.is_empty() {
                return fail_at(
                    HELPER,
                    TOOL,
                    &rerr(
                        "pagination_stalled",
                        "workflow list has more data but offset cannot advance",
                    ),
                );
            }
        }
        fail_at(
            HELPER,
            TOOL,
            &rerr(
                "page_limit_reached",
                "workflow list reached --page-limit; no complete result was published",
            ),
        )
    }

    /// 列出工作流原始响应（dws `aitable workflow list`）：`limit` 1-100、`offset` >= 0，均可选，原样透传。
    pub async fn list_workflows_raw(
        &self,
        base_id: &str,
        limit: Option<i64>,
        offset: Option<i64>,
    ) -> ApiResult {
        let args = (|| {
            let mut a = json!({ "baseId": need(base_id, "base-id")? });
            if let Some(l) = limit {
                if !(1..=100).contains(&l) {
                    return Err(verr(format!("--limit 必须在 [1, 100] 范围内，got {l}")));
                }
                a["limit"] = json!(l);
            }
            if let Some(off) = offset {
                if off < 0 {
                    return Err(verr(format!("--offset 必须 >= 0，got {off}")));
                }
                a["offset"] = json!(off);
            }
            Ok(a)
        })();
        match args {
            Ok(a) => self.read(HELPER, "list_workflows", a).await,
            Err(e) => fail_at(HELPER, "list_workflows", &e),
        }
    }

    /// 立即执行工作流（dws `aitable workflow run`，真实异步执行、非幂等、不自动重试）。
    ///
    /// 记录类触发器需同时提供 table_id 与 1-5 个 record_ids；定时触发器两者都不传。
    pub async fn run_workflow(&self, o: AitableWorkflowRunOptions) -> ApiResult {
        let args = (|| {
            let mut a = wf_args(&o.base_id, &o.workflow_id)?;
            let (table, records) = validate_run(&o)?;
            if !table.is_empty() {
                a["tableId"] = json!(table);
            }
            if !records.is_empty() {
                a["recordIds"] = json!(records);
            }
            Ok(a)
        })();
        write(self, "执行工作流", MAIN, "run_workflow", args).await
    }

    /// 查询工作流执行历史（dws `aitable workflow history`）：返回 totalCount 与 list；
    /// run 返回的 executionId 与历史项 instanceId 相同。
    pub async fn list_workflow_history(&self, o: AitableWorkflowHistoryOptions) -> ApiResult {
        const TOOL: &str = "get_flow_record_list";
        let args = (|| {
            validate_history(&o)?;
            let mut a = json!({
                "baseId": need(&o.base_id, "base-id")?,
                "flowId": need(&o.workflow_id, "workflow-id")?,
                "page": o.page.unwrap_or(0),
                "size": o.size.unwrap_or(20),
            });
            if let Some(s) = o.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                a["status"] = json!(s);
            }
            if let Some(t) = o.after_time {
                a["afterTime"] = json!(t);
            }
            if let Some(t) = o.before_time {
                a["beforeTime"] = json!(t);
            }
            Ok(a)
        })();
        match args {
            Ok(a) => self.read(MAIN, TOOL, a).await,
            Err(e) => fail_at(MAIN, TOOL, &e),
        }
    }

    /// 获取工作流编辑文档与 workflow-dsl/v1 示例（dws `aitable workflow edit-example`）。
    ///
    /// 优先 get_workflow_dsl_docs；该工具未部署时回退 edit_workflow_example。
    pub async fn get_workflow_edit_example(&self) -> ApiResult {
        let r = self.read(MAIN, "get_workflow_dsl_docs", json!({})).await;
        if r.ok {
            return r;
        }
        let e = DtError::api(r.error.clone().unwrap_or_default());
        let e = match &r.error_code {
            Some(c) => e.with_code(c.clone()),
            None => e,
        };
        if !tool_not_found(&e) {
            return r;
        }
        self.read(MAIN, "edit_workflow_example", json!({})).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enabled() {
        assert_eq!(workflow_enabled(Some(&json!("RUNNING"))), (true, true));
        assert_eq!(workflow_enabled(Some(&json!("STOP"))), (false, true));
        assert_eq!(workflow_enabled(Some(&json!(1))), (false, false));
    }

    #[test]
    fn run_rules() {
        let mut o = AitableWorkflowRunOptions::default();
        assert!(validate_run(&o).is_ok());
        o.record_ids = vec!["r1".into(), "r1".into()];
        assert!(validate_run(&o).is_err());
        o.record_ids = vec!["r1".into()];
        assert!(validate_run(&o).is_err());
        o.table_id = Some("t".into());
        assert_eq!(validate_run(&o).unwrap().1, vec!["r1"]);
        o.record_ids = (0..6).map(|i| format!("r{i}")).collect();
        assert!(validate_run(&o).is_err());
    }

    #[test]
    fn history_rules() {
        let mut o = AitableWorkflowHistoryOptions {
            after_time: Some(5),
            before_time: Some(5),
            ..Default::default()
        };
        assert!(validate_history(&o).is_err());
        o.before_time = Some(6);
        assert!(validate_history(&o).is_ok());
        o.size = Some(101);
        assert!(validate_history(&o).is_err());
    }
}
