//! 离线任务报告（dws `aitable +task-report`）：汇总 build-plan 或 AI 等待检查点里已记录的调用、等待与客户端模型统计。
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::ai_wait::{
    go_json, read_task_file, restore, sha256_hex, terminal_failure, AiWaitCheckpoint, Metrics,
};
use super::util::*;
use crate::bot::ApiResult;
use crate::dingtalk::files;

/// `summarize_task_report` 的参数（文件路径都相对工作目录）。
#[derive(Debug, Clone, Default)]
pub struct AitableTaskReportOptions {
    /// 本地 build-plan 或 AI 等待检查点（必填）
    pub checkpoint: String,
    /// 可选基线检查点，只读对照
    pub baseline: Option<String>,
    /// 可选客户端指标 JSON 文件：model / environment / inputDigest 必填，elapsedMs / outputBytes / interactions / reworkCount 可选非负整数
    pub model_metrics: Option<String>,
    /// 基线对应的客户端指标 JSON 文件（需同时提供 `baseline`）
    pub baseline_model_metrics: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct ModelMetrics {
    model: String,
    environment: String,
    input_digest: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    elapsed_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_bytes: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    interactions: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rework_count: Option<i64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct PlanCall {
    phase: String,
    elapsed_ms: i64,
    response_bytes: i64,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct PlanStep {
    status: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct BuildPlanState {
    version: i64,
    #[serde(rename = "planDigest")]
    digest: String,
    identity: String,
    base_id: String,
    run_id: String,
    status: String,
    steps: Vec<PlanStep>,
    calls: Vec<PlanCall>,
    elapsed_ms: i64,
    metrics: Metrics,
    metrics_partial: bool,
    invocation_complete: bool,
}

struct Report {
    kind: String,
    run_id: String,
    base_id: String,
    input_digest: String,
    status: String,
    elapsed_ms: i64,
    metrics: Metrics,
    metrics_complete: bool,
    model: Option<ModelMetrics>,
    identity: String,
}

impl Report {
    fn to_value(&self, comparison: Option<Value>) -> Value {
        let mut m = Map::new();
        m.insert("kind".into(), json!(self.kind));
        m.insert("runId".into(), json!(self.run_id));
        m.insert("baseId".into(), json!(self.base_id));
        m.insert("inputDigest".into(), json!(self.input_digest));
        m.insert("status".into(), json!(self.status));
        m.insert("elapsedMs".into(), json!(self.elapsed_ms));
        m.insert(
            "metrics".into(),
            serde_json::to_value(&self.metrics).unwrap_or(Value::Null),
        );
        m.insert("metricsComplete".into(), json!(self.metrics_complete));
        if let Some(mm) = &self.model {
            m.insert(
                "modelMetrics".into(),
                serde_json::to_value(mm).unwrap_or(Value::Null),
            );
        }
        if let Some(c) = comparison {
            m.insert("comparison".into(), c);
        }
        Value::Object(m)
    }
}

fn load_report(
    cwd: &std::path::Path,
    path: &str,
    model_path: Option<&str>,
) -> Result<Report, String> {
    let abs = files::safe_input_path(cwd, path).map_err(|e| e.message)?;
    let raw = read_task_file(&abs)?;
    let kind = raw.get("kind").cloned();
    if let Some(k) = &kind {
        if k != "ai_wait" && k != "build_plan" {
            return Err("不支持的任务检查点类型".into());
        }
    }
    let has_metrics = raw.get("metrics").is_some_and(|m| !m.is_null());
    let mut report = if kind.as_ref().and_then(Value::as_str) == Some("ai_wait") {
        let state: AiWaitCheckpoint = serde_json::from_value(raw).map_err(|e| e.to_string())?;
        if state.version != 1
            || state.identity.is_empty()
            || state.base_id.is_empty()
            || state.table_id.is_empty()
            || state.targets.is_empty()
        {
            return Err("AI 等待检查点身份或目标无效".into());
        }
        restore(
            &state.base_id,
            &state.table_id,
            &state.targets,
            &state.progress,
        )?;
        let digest = sha256_hex(&go_json(
            &json!({"baseId": state.base_id, "tableId": state.table_id, "tasks": state.targets}),
        ));
        let status = if terminal_failure(&state.progress.body) {
            "failed"
        } else if state.progress.body.get("terminalVerified") == Some(&json!(true)) {
            "terminal_results_unverified"
        } else {
            "pending"
        };
        Report {
            kind: "ai_wait".into(),
            run_id: sv(&state.targets[0], &["taskId"]),
            base_id: state.base_id.clone(),
            input_digest: digest,
            status: status.into(),
            elapsed_ms: state.elapsed_ms,
            metrics: state.metrics.clone(),
            metrics_complete: has_metrics && !state.metrics_partial && state.invocation_complete,
            model: None,
            identity: state.identity.clone(),
        }
    } else {
        let state: BuildPlanState = serde_json::from_value(raw).map_err(|e| e.to_string())?;
        if state.version != 1
            || state.run_id.is_empty()
            || state.identity.is_empty()
            || state.digest.is_empty()
            || state.base_id.is_empty()
        {
            return Err("搭建检查点身份或计划无效".into());
        }
        if state.steps.is_empty() {
            return Err("搭建检查点缺少步骤".into());
        }
        let mut complete = has_metrics && !state.metrics_partial && state.invocation_complete;
        for s in &state.steps {
            if s.status == "started"
                || s.status == "unknown"
                || (state.status == "verified" && s.status != "verified")
            {
                complete = false;
            }
        }
        let metrics = if has_metrics {
            state.metrics.clone()
        } else {
            let mut m = Metrics::default();
            for c in &state.calls {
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
        };
        Report {
            kind: "build_plan".into(),
            run_id: state.run_id,
            base_id: state.base_id,
            input_digest: state.digest,
            status: state.status,
            elapsed_ms: state.elapsed_ms,
            metrics,
            metrics_complete: complete,
            model: None,
            identity: state.identity,
        }
    };
    let m = &report.metrics;
    if report.elapsed_ms < 0
        || [
            m.invocations,
            m.remote_calls,
            m.read_calls,
            m.write_calls,
            m.request_ms,
            m.backoff_ms,
            m.response_bytes,
        ]
        .iter()
        .any(|v| *v < 0)
        || m.remote_calls != m.read_calls + m.write_calls
    {
        return Err("检查点统计无效".into());
    }
    if let Some(mp) = model_path {
        let abs = files::safe_input_path(cwd, mp).map_err(|e| e.message)?;
        let model: ModelMetrics =
            serde_json::from_value(read_task_file(&abs)?).map_err(|e| e.to_string())?;
        if model.model.is_empty()
            || model.environment.is_empty()
            || model.input_digest != report.input_digest
        {
            return Err(
                "客户端模型指标必须绑定同一输入，包含 model/environment/inputDigest".into(),
            );
        }
        if [
            model.elapsed_ms,
            model.output_bytes,
            model.interactions,
            model.rework_count,
        ]
        .iter()
        .any(|v| v.is_some_and(|x| x < 0))
        {
            return Err("客户端模型指标必须为非负整数".into());
        }
        report.model = Some(model);
    }
    Ok(report)
}

impl crate::products::AitableApi<'_> {
    /// 离线汇总 build-plan / AI 等待检查点的调用、等待和客户端模型统计（dws `aitable +task-report`）。
    ///
    /// 不调用 MCP。给了 `baseline` 时输出 `comparison`：只有同输入、身份、模型与环境且两次都 verified、
    /// 统计完整时才给出差值。
    pub async fn summarize_task_report(&self, o: AitableTaskReportOptions) -> ApiResult {
        if o.baseline_model_metrics.is_some() && o.baseline.is_none() {
            return ApiResult::invalid("baseline-model-metrics 需要 baseline");
        }
        if o.checkpoint.trim().is_empty() {
            return ApiResult::invalid("--checkpoint 不能为空");
        }
        let cwd = self.options().cwd.clone();
        let report = match load_report(&cwd, &o.checkpoint, o.model_metrics.as_deref()) {
            Ok(r) => r,
            Err(e) => return ApiResult::invalid(&e),
        };
        let mut comparison = None;
        if let Some(path) = &o.baseline {
            let base = match load_report(&cwd, path, o.baseline_model_metrics.as_deref()) {
                Ok(r) => r,
                Err(e) => return ApiResult::invalid(&e),
            };
            let models = match (&report.model, &base.model) {
                (Some(a), Some(b)) => Some((a, b)),
                _ => None,
            };
            let comparable = report.kind == base.kind
                && report.input_digest == base.input_digest
                && report.base_id == base.base_id
                && report.identity == base.identity
                && report.status == "verified"
                && base.status == "verified"
                && report.metrics_complete
                && base.metrics_complete
                && models
                    .is_some_and(|(a, b)| a.model == b.model && a.environment == b.environment);
            let mut c = json!({
                "comparable": comparable,
                "baselineRunId": base.run_id,
                "reason": "仅同输入/身份/模型/环境且双方结果与统计完整时比较；模型与 CLI 时间不直接相加",
            });
            if comparable {
                c["elapsedDeltaMs"] = json!(report.elapsed_ms - base.elapsed_ms);
                c["remoteCallsDelta"] =
                    json!(report.metrics.remote_calls - base.metrics.remote_calls);
                c["backoffDeltaMs"] = json!(report.metrics.backoff_ms - base.metrics.backoff_ms);
                if let Some((a, b)) = models {
                    for (k, x, y) in [
                        ("modelElapsedDeltaMs", a.elapsed_ms, b.elapsed_ms),
                        ("modelOutputBytesDelta", a.output_bytes, b.output_bytes),
                        ("reworkCountDelta", a.rework_count, b.rework_count),
                        ("interactionsDelta", a.interactions, b.interactions),
                    ] {
                        if let (Some(x), Some(y)) = (x, y) {
                            c[k] = json!(x - y);
                        }
                    }
                }
            }
            comparison = Some(c);
        }
        ApiResult {
            ok: true,
            data: Some(report.to_value(comparison)),
            ..Default::default()
        }
    }
}
