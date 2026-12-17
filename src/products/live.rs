//! dws `live` 产品：查看当前用户发起的直播列表。
//!
//! 移植自 dws `internal/shortcut/live/live.go`（`live +list-my-lives`）与 `internal/helpers/live.go`
//! （`live stream list`）。两者调用同一个 MCP 工具 `live/get_my_lives`，合并成
//! [`crate::products::LiveApi::list_my_lives`]，按快捷命令保留的严格校验门（`projectLiveList`）实现。
//!
//! 说明：dws 的 `+list-my-lives` 当前声明为 unavailable（下游曾返回 total>0、hasFinish=true 但列表为空的
//! 自相矛盾响应），执行时直接报 `capability_unavailable`；这里改为真正调用接口并用同一套严格校验，
//! 响应自相矛盾时同样失败（`inconsistent_total` 等），不会把空数组当作“没有直播”。
use std::collections::HashSet;

use serde_json::{json, Value};

use crate::bot::ApiResult;
use crate::dingtalk::DtResult;
use crate::products::devdoc::rc;
use crate::products::oa::common::{done, fail};

const P: &str = "live";
const TOOL: &str = "get_my_lives";
const OP: &str = "live/get_my_lives";

fn non_negative_int(v: Option<&Value>) -> Option<i64> {
    rc::integer(v).filter(|n| *n >= 0)
}

/// dws `projectLiveList`。
fn project_live_list(data: &Value) -> DtResult<Value> {
    let env = rc::require_success(data, OP)?;
    for k in ["errorCode", "errorMsg", "errorMessage", "error"] {
        if env.get(k).map(rc::failure_value).unwrap_or(false) {
            return Err(rc::error(
                OP,
                "conflicting_failure_evidence",
                format!("success=true 响应同时携带失败字段 {k}"),
            ));
        }
    }
    let env_v = Value::Object(env.clone());
    let result = rc::require_object_result(&env_v, OP)?;
    let total = non_negative_int(result.get("total"))
        .ok_or_else(|| rc::error(OP, "malformed_total", "响应 result.total 必须是非负整数"))?;
    let complete = result
        .get("hasFinish")
        .and_then(Value::as_bool)
        .ok_or_else(|| {
            rc::error(
                OP,
                "malformed_completion",
                "响应 result.hasFinish 必须是布尔值",
            )
        })?;
    if !complete {
        return Err(rc::error(
            OP,
            "unpageable_incomplete_result",
            "响应未完结但接口没有 cursor 或下一页参数，不能声称列表成功",
        ));
    }
    let items = rc::require_object_collection(&env_v, OP, &["result.liveDetailModelList"])?;
    if total != items.len() as i64 {
        return Err(rc::error(
            OP,
            "inconsistent_total",
            format!(
                "响应 total={total}、项目数={} 且 hasFinish=true，不能证明完整列表",
                items.len()
            ),
        ));
    }
    let mut seen = HashSet::new();
    for (i, it) in items.iter().enumerate() {
        let id = rc::first_string(it, &["liveId", "liveUuid", "uuid", "id"]);
        if id.is_empty() {
            return Err(rc::error(
                OP,
                "missing_stable_identity",
                format!("直播结果第 {i} 项缺少稳定直播 ID"),
            ));
        }
        if !seen.insert(id) {
            return Err(rc::error(
                OP,
                "duplicate_stable_identity",
                format!("直播结果第 {i} 项重复稳定直播 ID"),
            ));
        }
    }
    let lives: Vec<Value> = items
        .into_iter()
        .map(|m| Value::Object(m.clone()))
        .collect();
    Ok(json!({ "count": total, "lives": lives, "complete": true }))
}

impl crate::products::LiveApi<'_> {
    /// 查看当前用户发起的直播列表与基础统计（dws `live +list-my-lives` / `live stream list`）。
    ///
    /// 调用 `live/get_my_lives`（参数 `{}`），严格校验：success=true 且无失败字段、`result.total` 为非负整数、
    /// `result.hasFinish=true`、`result.liveDetailModelList` 为对象数组且条数等于 total、每项有唯一的
    /// liveId / liveUuid / uuid / id。返回 `{count, lives, complete:true}`。
    pub async fn list_my_lives(&self) -> ApiResult {
        let r = self.read(P, TOOL, json!({})).await;
        if !r.ok {
            return r;
        }
        match project_live_list(r.data.as_ref().unwrap_or(&Value::Null)) {
            Ok(v) => done(P, TOOL, v),
            Err(e) => fail(P, TOOL, e),
        }
    }
}
