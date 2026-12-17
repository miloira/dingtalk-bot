//! `aitable ask`：自然语言问数（服务端 `otable_ask` 生成并执行只读 SQL、做数据体检）。
//!
//! 移植自 dws `internal/helpers/aitable_ask.go`（`runAitableAsk`、`callAitableAsk`、`renderAitableAsk`）
//! 与 `aitable_psql.go` 的 `callAitableEnvelopeToolOnServer`（统一 `{status,data,error}` 信封）。

use serde_json::{json, Value};

use super::common::*;
use crate::bot::ApiResult;
use crate::dingtalk::{DtError, DtResult};
use crate::products::oa::common::verr;

const TOOL: &str = "otable_ask";
const MAX_QUESTION: usize = 500;
const MAX_TABLES: usize = 6;

/// `ask_question` 的参数（dws `aitable ask`）。
#[derive(Debug, Clone, Default)]
pub struct AitableAskOptions {
    /// AI 表格 Base ID（必填，dws `--database` / `-d`）
    pub base_id: String,
    /// 用户原始问题，原样传入，不要改写或拆解（与 `ask_id` 二选一，不超过 500 字）
    pub question: Option<String>,
    /// 限定参与问数的数据表 ID，最多 6 个；Base 内超过 6 张表时必填（与 `ask_id` 互斥）
    pub table_ids: Vec<String>,
    /// 上次返回 `status=pending` 时的 askId：传入后继续等待该次问数（与 `question`、`table_ids` 互斥）
    pub ask_id: Option<String>,
}

/// dws `runAitableAsk` 的参数校验：返回 MCP 参数。
fn build_args(o: &AitableAskOptions) -> DtResult<Value> {
    // cobra 的 flag 组约束：至少一个、两两互斥（按“是否传入”判断）。
    if o.ask_id.is_none() && o.question.is_none() {
        return Err(verr(
            "at least one of the flags in the group [ask-id question] is required",
        ));
    }
    if o.ask_id.is_some() && o.question.is_some() {
        return Err(verr(
            "if any flags in the group [ask-id question] are set none of the others can be; [ask-id question] were all set",
        ));
    }
    if o.ask_id.is_some() && !o.table_ids.is_empty() {
        return Err(verr(
            "if any flags in the group [ask-id table-id] are set none of the others can be; [ask-id table-id] were all set",
        ));
    }
    let base = o.base_id.trim();
    if base.is_empty() {
        return Err(verr("missing required flag: --database"));
    }
    let ask_id = o.ask_id.as_deref().unwrap_or_default().trim();
    if !ask_id.is_empty() {
        return Ok(json!({ "baseId": base, "askId": ask_id }));
    }
    let question = o.question.as_deref().unwrap_or_default().trim();
    if question.is_empty() {
        return Err(verr("missing required flag: --question"));
    }
    if question.chars().count() > MAX_QUESTION {
        return Err(verr(format!(
            "--question must not exceed {MAX_QUESTION} characters"
        )));
    }
    let tables: Vec<String> = o
        .table_ids
        .iter()
        .flat_map(|s| s.split(','))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    if tables.len() > MAX_TABLES {
        return Err(verr(format!(
            "--table-id accepts at most {MAX_TABLES} tables"
        )));
    }
    let mut args = json!({ "baseId": base, "question": question });
    if !tables.is_empty() {
        args["tableIds"] = json!(tables);
    }
    Ok(args)
}

/// dws `callAitableEnvelopeToolOnServer`：status=error 转为错误，成功时只取 data。
fn envelope_data(raw: Value) -> DtResult<Value> {
    let Value::Object(env) = raw else {
        return Err(DtError::api(format!(
            "{TOOL} returned invalid JSON: response is not an object"
        )));
    };
    if env.is_empty() {
        return Err(DtError::api(format!("{TOOL} returned no text content")));
    }
    if env
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("error"))
    {
        let msg = env
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("MCP tool returned an error");
        return Err(DtError::api(format!("{TOOL}: {msg}")));
    }
    match env.get("data") {
        Some(d) if !d.is_null() => Ok(d.clone()),
        _ => Err(DtError::api(format!("{TOOL} returned no data"))),
    }
}

/// dws `renderAitableAsk` 的结构校验：markdown 非空、claims 是数组；pending 时 askId 非空。
fn validate(data: &Value) -> Result<(), String> {
    let Some(m) = data.as_object() else {
        return Err(format!(
            "ask response must be an object, got {}",
            type_name(data)
        ));
    };
    if !m
        .get("markdown")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return Err("ask response is missing markdown".into());
    }
    if !m.get("claims").is_some_and(Value::is_array) {
        return Err("ask response is missing claims".into());
    }
    if m.get("status").and_then(Value::as_str) == Some("pending")
        && m.get("askId")
            .and_then(Value::as_str)
            .is_none_or(|s| s.trim().is_empty())
    {
        return Err("pending ask response is missing askId".into());
    }
    Ok(())
}

impl crate::products::AitableApi<'_> {
    /// 用自然语言向 AI 表格提问统计类问题（dws `aitable ask`）。
    ///
    /// 服务端生成并执行只读 SQL、做数据体检，返回 `{status, askId, understanding, assumptions, claims,
    /// droppedClaimCount, queries, findings, markdown}`（MCP 信封里的 `data`）。附加语义核对失败时服务端可能
    /// 保留已有结论，不能声称所有结论均已通过语义核验；回复用户时原样引用 markdown 里的数字和判断。
    /// `status=pending` 表示仍在计算：用同一 `base_id` 和 `ask_id` 再次调用继续等待，不要重新提问。
    ///
    /// 工具 `otable_ask` 先调主服务 `aitable`，报“工具不存在”时改调 `aitable-helper`（dws 由能力发现选路）。
    /// 计数、去重、占比、排名、按周/月汇总等需要算出数字的问题用它；逐条记录用 record query，已有 SQL 用 psql。
    pub async fn ask_question(&self, o: AitableAskOptions) -> ApiResult {
        let args = match build_args(&o) {
            Ok(a) => a,
            Err(e) => return fail_at(MAIN, TOOL, &e),
        };
        let (product, raw) = match call(self, MAIN, TOOL, args.clone()).await {
            Err(e) if tool_missing(&e) => (HELPER, call(self, HELPER, TOOL, args).await),
            r => (MAIN, r),
        };
        let data = match raw.and_then(envelope_data) {
            Ok(d) => d,
            Err(e) => return fail_at(product, TOOL, &e),
        };
        if let Err(e) = validate(&data) {
            return fail_at(
                product,
                TOOL,
                &DtError::api(format!("{TOOL} returned invalid data: {e}")),
            );
        }
        ok_at(product, TOOL, data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args() {
        let o = AitableAskOptions {
            base_id: " b ".into(),
            question: Some(" 多少家 ".into()),
            table_ids: vec!["t1, t2".into(), " ".into()],
            ..Default::default()
        };
        assert_eq!(
            build_args(&o).unwrap(),
            json!({"baseId":"b","question":"多少家","tableIds":["t1","t2"]})
        );
        let cont = AitableAskOptions {
            base_id: "b".into(),
            ask_id: Some("a1".into()),
            ..Default::default()
        };
        assert_eq!(
            build_args(&cont).unwrap(),
            json!({"baseId":"b","askId":"a1"})
        );
        assert!(build_args(&AitableAskOptions {
            base_id: "b".into(),
            ..Default::default()
        })
        .is_err());
        assert!(build_args(&AitableAskOptions {
            base_id: "b".into(),
            question: Some("x".repeat(501)),
            ..Default::default()
        })
        .is_err());
        assert!(validate(&json!({"markdown":"m","claims":[],"status":"pending"})).is_err());
    }
}
