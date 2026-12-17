//! dws `aitable +workflow-deploy` 复合命令，以及 `aitable workflow create` / `aitable workflow update`
//! 原子命令（发布 workflow-dsl/v1 并严格检查 valid / flowId）。
//!
//! 移植自 dws `internal/shortcut/aitable/workflow_deploy.go` 与 `internal/helpers/aitable.go` 里的
//! `workflow create|update`、`resolveWorkflowDSL`、`executeAitableWorkflowPublish`、
//! `strictAitableWorkflowPublishResult`。
//!
//! 发布（`create_workflow` / `update_workflow`）走 `aitable` 主服务，且非幂等，不重试；
//! `get_workflow` / `list_workflows` / `enable_workflow` / `disable_workflow` 走 `aitable-helper`。
use serde_json::{json, Map, Value};

use super::common::{
    dry_preview, fail_at, find_named_object_list, need, ok_at, opt_str, parse_json_object,
    string_value, type_name, write, HELPER, MAIN,
};
use super::view_preset::{
    api_err, obj, preserve_navigation, read_obj, response_object, step, write_strict, Comp,
};
use crate::bot::{ApiResult, DingTalkBot};
use crate::dingtalk::files::safe_input_path;
use crate::dingtalk::DtResult;
use crate::products::oa::common::verr;

/// `deploy_workflow` 选项（dws `aitable +workflow-deploy`）。
#[derive(Debug, Clone, Default)]
pub struct AitableWorkflowDeployOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// 已有 Workflow ID；为空表示创建
    pub workflow_id: Option<String>,
    /// 完整 workflow-dsl/v1 JSON 对象（必填，`version` 必须是 `workflow-dsl/v1`）
    pub dsl: String,
    /// 发布 locale，默认 zh-CN
    pub locale: Option<String>,
    /// 发布后启用并从 workflow list 验证 RUNNING
    pub enable: bool,
}

/// `create_workflow` 选项（dws `aitable workflow create`）。
#[derive(Debug, Clone, Default)]
pub struct AitableWorkflowCreateOptions {
    /// 目标 Base ID（必填）
    pub base_id: String,
    /// workflow-dsl/v1 JSON 对象（必填）：内联 JSON，或 `@文件路径`（相对 `BotOptions.cwd`）
    pub dsl: String,
    /// 请求语言，例如 zh-CN 或 zh_CN（可选，空则不传）
    pub locale: Option<String>,
}

/// `update_workflow` 选项（dws `aitable workflow update`）。
#[derive(Debug, Clone, Default)]
pub struct AitableWorkflowUpdateOptions {
    /// 目标 Base ID（必填）
    pub base_id: String,
    /// 目标工作流 ID（必填）
    pub workflow_id: String,
    /// 完整 workflow-dsl/v1 JSON 对象（必填，不是局部 patch）：内联 JSON 或 `@文件路径`
    pub dsl: String,
    /// 请求语言（可选，空则不传）
    pub locale: Option<String>,
}

/* ------------------------------------------------------------------ */
/* 纯逻辑                                                               */
/* ------------------------------------------------------------------ */

/// 发布回包里的 (valid, valid 是否出现, flowId)。
type PublishResult = (bool, bool, String);

/// dws `workflowPublishResult`（`deploy=true`）与 `strictAitableWorkflowPublishResult`（`deploy=false`）：
/// 只在 data / result / response 信封里找 valid 与 flowId / workflowId，冲突即协议错误。
fn publish_result(data: &Value, deploy: bool) -> Result<PublishResult, String> {
    fn visit(o: &Map<String, Value>, deploy: bool, acc: &mut PublishResult) -> Result<(), String> {
        if let Some(raw) = o.get("valid") {
            let Some(v) = raw.as_bool() else {
                return Err(if deploy {
                    format!(
                        "workflow publish valid must be boolean, got {}",
                        type_name(raw)
                    )
                } else {
                    format!("valid must be boolean, got {}", type_name(raw))
                });
            };
            if acc.1 && acc.0 != v {
                return Err(if deploy {
                    "workflow publish response contains conflicting valid values".into()
                } else {
                    "conflicting valid values".into()
                });
            }
            acc.0 = v;
            acc.1 = true;
        }
        for key in ["flowId", "workflowId"] {
            let Some(raw) = o.get(key) else { continue };
            let v = raw.as_str().unwrap_or_default().trim();
            if v.is_empty() {
                return Err(if deploy {
                    format!("workflow publish {key} must be a non-empty string")
                } else {
                    format!("{key} must be a non-empty string")
                });
            }
            if !acc.2.is_empty() && acc.2 != v {
                return Err(if deploy {
                    "workflow publish response contains conflicting workflow IDs".into()
                } else {
                    "conflicting workflow IDs".into()
                });
            }
            acc.2 = v.to_string();
        }
        for env in ["data", "result", "response"] {
            if let Some(Value::Object(n)) = o.get(env) {
                visit(n, deploy, acc)?;
            }
        }
        Ok(())
    }
    let Some(o) = data.as_object() else {
        return Err(if deploy {
            "workflow publish response is empty".into()
        } else {
            "empty response".into()
        });
    };
    let mut acc: PublishResult = (false, false, String::new());
    visit(o, deploy, &mut acc)?;
    Ok(acc)
}

/// dws `workflowDetail`：get_workflow 回包里要么有匹配的 flowId / workflowId，要么有对象型 flowSchema。
fn workflow_detail(data: &Value, requested: &str) -> Result<Map<String, Value>, String> {
    let mut objects: Vec<&Map<String, Value>> = data.as_object().into_iter().collect();
    let mut i = 0;
    while i < objects.len() {
        let cur = objects[i];
        for env in ["data", "result", "response"] {
            if let Some(Value::Object(n)) = cur.get(env) {
                objects.push(n);
            }
        }
        i += 1;
    }
    let mut id_detail: Option<&Map<String, Value>> = None;
    let mut schema_detail: Option<&Map<String, Value>> = None;
    for o in &objects {
        for key in ["flowId", "workflowId"] {
            let Some(raw) = o.get(key) else { continue };
            let id = raw.as_str().unwrap_or_default().trim();
            if id.is_empty() {
                return Err(format!("get_workflow {key} must be a non-empty string"));
            }
            if !requested.is_empty() && id != requested {
                return Err(format!(
                    "get_workflow returned workflow ID {id}, want {requested}"
                ));
            }
            id_detail.get_or_insert(o);
        }
        if let Some(raw) = o.get("flowSchema") {
            if !raw.is_object() {
                return Err(format!(
                    "get_workflow flowSchema must be an object, got {}",
                    type_name(raw)
                ));
            }
            schema_detail.get_or_insert(o);
        }
    }
    schema_detail.or(id_detail).cloned().ok_or_else(|| {
        "get_workflow response is missing both a matching workflow ID and flowSchema".into()
    })
}

/// dws `findBoolByKeys`：递归找第一个布尔值（键名不区分大小写）。
fn find_bool_by_keys(value: &Value, keys: &[&str]) -> Option<bool> {
    match value {
        Value::Object(m) => {
            for (k, child) in m {
                if keys.iter().any(|x| x.eq_ignore_ascii_case(k)) {
                    if let Some(b) = child.as_bool() {
                        return Some(b);
                    }
                }
            }
            m.values().find_map(|c| find_bool_by_keys(c, keys))
        }
        Value::Array(a) => a.iter().find_map(|c| find_bool_by_keys(c, keys)),
        _ => None,
    }
}

const RUNNING: [&str; 3] = ["RUNNING", "ENABLED", "ACTIVE"];
const STOPPED: [&str; 4] = ["STOP", "STOPPED", "DISABLED", "INACTIVE"];

fn workflow_status(w: &Map<String, Value>) -> String {
    string_value(w, &["status", "state"]).to_uppercase()
}

/// dws `workflowRunningState`：(running, 是否可判定)。
fn workflow_running_state(w: &Map<String, Value>) -> (bool, bool) {
    let s = workflow_status(w);
    if RUNNING.contains(&s.as_str()) {
        return (true, true);
    }
    if STOPPED.contains(&s.as_str()) {
        return (false, true);
    }
    match find_bool_by_keys(&Value::Object(w.clone()), &["enabled", "isEnabled"]) {
        Some(b) => (b, true),
        None => (false, false),
    }
}

/// dws `workflowIsStopped`。
fn workflow_is_stopped(w: &Map<String, Value>) -> bool {
    if STOPPED.contains(&workflow_status(w).as_str()) {
        return true;
    }
    find_bool_by_keys(&Value::Object(w.clone()), &["enabled", "isEnabled"]) == Some(false)
}

/// dws `workflowVerification`。
fn workflow_verification(id: &str, w: &Map<String, Value>, valid: bool) -> Map<String, Value> {
    let mut v = obj(json!({"status": "verified", "valid": valid, "workflowId": id}));
    let (running, known) = workflow_running_state(w);
    if known {
        v.insert("running".into(), json!(running));
    }
    let s = workflow_status(w);
    if !s.is_empty() {
        v.insert("workflowStatus".into(), json!(s));
    }
    v
}

/// dws `readWorkflowFromList`：按 100 条一页翻 list_workflows 找目标流程（最多 10000 条）。
async fn read_workflow_from_list(
    bot: &DingTalkBot,
    base_id: &str,
    workflow_id: &str,
) -> DtResult<Map<String, Value>> {
    for offset in (0..10000).step_by(100) {
        let data = read_obj(
            bot,
            HELPER,
            "list_workflows",
            json!({"baseId": base_id, "limit": 100, "offset": offset}),
        )
        .await?;
        let Some(list) = find_named_object_list(&data, &["workflows", "list", "items"]) else {
            return Err(api_err(
                "list_workflows response is missing the workflow list",
            ));
        };
        if let Some(w) = list
            .iter()
            .find(|w| string_value(w, &["flowId", "workflowId", "id"]) == workflow_id)
        {
            return Ok(w.clone());
        }
        if list.len() < 100 {
            return Err(api_err(format!(
                "workflow {workflow_id} is not present in list_workflows"
            )));
        }
    }
    Err(api_err("workflow list exceeded 10000 entries"))
}

/// dws `resolveWorkflowDSL`：内联 JSON 或 `@文件`（相对 `cwd`，经 `safe_input_path`）。
/// `-`（stdin）在库调用里不可用，直接报错。
fn resolve_workflow_dsl(bot: &DingTalkBot, raw: &str) -> DtResult<Value> {
    let raw = raw.trim();
    let text = if raw == "-" {
        return Err(verr(
            "--dsl - (stdin) 在库调用中不可用\n  hint: pass inline JSON or @workflow.json",
        ));
    } else if let Some(p) = raw.strip_prefix('@') {
        let p = p.trim();
        if p.is_empty() {
            return Err(verr(
                "--dsl file path must not be empty\n  hint: use --dsl @workflow.json",
            ));
        }
        let read_fail = |m: String| {
            verr(format!(
                "--dsl file read failed: {m}\n  hint: ensure the file exists and contains a workflow-dsl/v1 JSON object"
            ))
        };
        let path = safe_input_path(&bot.options().cwd, p).map_err(|e| read_fail(e.message))?;
        std::fs::read_to_string(&path).map_err(|e| read_fail(e.to_string()))?
    } else {
        raw.to_string()
    };
    if text.trim().is_empty() {
        return Err(verr(
            "--dsl must not be empty\n  hint: pass inline JSON, @workflow.json, or - for stdin",
        ));
    }
    let hint = "\n  hint: --dsl must be a workflow-dsl/v1 JSON object";
    match serde_json::from_str::<Value>(&text) {
        Err(e) => Err(verr(format!("--dsl JSON parse failed: {e}{hint}"))),
        Ok(Value::Null) => Err(verr("--dsl must be a JSON object, got null")),
        Ok(v @ Value::Object(_)) => Ok(v),
        Ok(other) => {
            let t = match other {
                Value::Array(_) => "array",
                Value::String(_) => "string",
                Value::Bool(_) => "bool",
                _ => "number",
            };
            Err(verr(format!(
                "--dsl JSON parse failed: json: cannot unmarshal {t} into Go value of type map[string]interface {{}}{hint}"
            )))
        }
    }
}

/// dws `executeAitableWorkflowPublish`：调一次（不重试），回包必须是 JSON 对象且 valid=true、flowId 非空。
/// 校验失败时 `ok=false`，`data` 仍保留原始回包（便于读取 issues）。
async fn publish(bot: &DingTalkBot, tool: &str, args: DtResult<Value>) -> ApiResult {
    let args = match args {
        Ok(a) => a,
        Err(e) => return fail_at(MAIN, tool, &e),
    };
    let mut r = write(bot, "aitable 发布工作流", MAIN, tool, Ok(args)).await;
    if !r.ok || r.dry_run || r.already_sent {
        return r;
    }
    let raw = r.data.clone().unwrap_or(Value::Null);
    let check = || -> Result<(), String> {
        if !matches!(&raw, Value::Object(m) if !m.is_empty()) {
            return Err(format!("{tool} response is not a JSON object"));
        }
        let (valid, found, flow_id) = publish_result(&raw, false)
            .map_err(|e| format!("{tool} response validation failed: {e}"))?;
        if !found {
            return Err(format!("{tool} response is missing valid"));
        }
        if !valid {
            return Err(format!(
                "{tool} returned valid=false; inspect issues and correct the workflow DSL"
            ));
        }
        if flow_id.is_empty() {
            return Err(format!("{tool} response is missing a non-empty flowId"));
        }
        Ok(())
    };
    if let Err(msg) = check() {
        r.ok = false;
        r.error = Some(msg);
    }
    r
}

/// 写在 Comp 上的 composite 失败（产品固定 aitable，与 dws operation 对齐）。
fn comp_fail(c: &Comp, tool: &str, msg: impl Into<String>, retryable: bool) -> ApiResult {
    c.fail(MAIN, tool, &api_err(msg), retryable)
}

impl crate::products::AitableApi<'_> {
    /// 创建并发布自动化工作流（dws `aitable workflow create`）。
    ///
    /// 调 `aitable/create_workflow`（非幂等，不重试）。回包必须含 `valid=true` 与非空 `flowId`，
    /// 否则 `ok=false`（`valid=false` 时请读 `data` 里的 issues 修正 DSL）。
    pub async fn create_workflow(&self, o: AitableWorkflowCreateOptions) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            if o.dsl.trim().is_empty() {
                return Err(verr("missing required flag(s): --dsl"));
            }
            if o.base_id.trim().is_empty() {
                return Err(verr("flag --base-id is required"));
            }
            let dsl = resolve_workflow_dsl(self, &o.dsl)?;
            let mut a = json!({"baseId": o.base_id.trim(), "dsl": dsl});
            if let Some(l) = opt_str(&o.locale) {
                a["locale"] = json!(l);
            }
            Ok(a)
        })();
        publish(self, "create_workflow", args).await
    }

    /// 用完整 DSL 更新并发布已有自动化工作流（dws `aitable workflow update`）。
    ///
    /// 调 `aitable/update_workflow`，回包校验同 [`Self::create_workflow`]。
    pub async fn update_workflow(&self, o: AitableWorkflowUpdateOptions) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let mut missing = Vec::new();
            if o.workflow_id.trim().is_empty() {
                missing.push("--workflow-id");
            }
            if o.dsl.trim().is_empty() {
                missing.push("--dsl");
            }
            if !missing.is_empty() {
                return Err(verr(format!(
                    "missing required flag(s): {}",
                    missing.join(", ")
                )));
            }
            if o.base_id.trim().is_empty() {
                return Err(verr("flag --base-id is required"));
            }
            let dsl = resolve_workflow_dsl(self, &o.dsl)?;
            let mut a = json!({
                "baseId": o.base_id.trim(),
                "workflowId": o.workflow_id.trim(),
                "dsl": dsl,
            });
            if let Some(l) = opt_str(&o.locale) {
                a["locale"] = json!(l);
            }
            Ok(a)
        })();
        publish(self, "update_workflow", args).await
    }

    /// 创建或更新完整 workflow-dsl/v1 并验证（dws `aitable +workflow-deploy`）。
    ///
    /// `workflow_id` 为空则 `create_workflow`，并从 `list_workflows` 验证 STOP（意外 RUNNING 时调
    /// `disable_workflow`）；提供则先 `get_workflow` 预检再 `update_workflow`，不改变已有启停状态。
    /// 发布回包必须 `valid=true` 且 flowId 与目标一致，随后 `get_workflow` 读回。`enable=true` 时调
    /// `enable_workflow` 并验证 RUNNING。成功时 `data` 是 dws `aitable.composite.v1` 结果；
    /// 中途失败 `ok=false`，`data` 保留复合结果。dry_run：只做预检读，返回 `status=planned` 的计划。
    pub async fn deploy_workflow(&self, o: AitableWorkflowDeployOptions) -> ApiResult {
        let prepared = (|| -> DtResult<(String, Map<String, Value>)> {
            let base_id = need(&o.base_id, "base-id")?;
            need(&o.dsl, "dsl")?;
            let dsl = parse_json_object("dsl", &o.dsl)?;
            if string_value(&dsl, &["version"]) != "workflow-dsl/v1" {
                return Err(verr("--dsl.version 必须是 workflow-dsl/v1"));
            }
            Ok((base_id, dsl))
        })();
        let (base_id, dsl) = match prepared {
            Ok(p) => p,
            Err(e) => return fail_at(MAIN, "create_workflow", &e),
        };
        let mut workflow_id = o
            .workflow_id
            .as_deref()
            .unwrap_or_default()
            .trim()
            .to_string();
        let locale = o.locale.clone().unwrap_or_else(|| "zh-CN".into());
        let (mut action, mut tool) = ("create", "create_workflow");
        let mut params = json!({"baseId": base_id, "dsl": dsl, "locale": locale});
        if !workflow_id.is_empty() {
            (action, tool) = ("update", "update_workflow");
            params["workflowId"] = json!(workflow_id);
            let pre = match read_obj(
                self,
                HELPER,
                "get_workflow",
                json!({"baseId": base_id, "workflowId": workflow_id}),
            )
            .await
            {
                Ok(v) => v,
                Err(e) => return fail_at(HELPER, "get_workflow", &e),
            };
            if let Err(e) = workflow_detail(&pre, &workflow_id) {
                return fail_at(
                    HELPER,
                    "get_workflow",
                    &verr(format!("get_workflow preflight response is invalid: {e}"))
                        .with_code("target_not_found"),
                );
            }
        }

        let mut result = Comp::new("workflow_deploy");
        let enable = o.enable;
        result.resolved = obj(json!({
            "action": action, "baseId": base_id, "workflowId": workflow_id, "enableRequested": enable,
        }));
        let step1_name = format!("{action} workflow");
        result
            .plan
            .push(step(1, &step1_name, tool, "planned", None, None));
        if enable {
            result.plan.push(step(
                2,
                "enable and verify workflow",
                "enable_workflow",
                "planned",
                None,
                None,
            ));
        } else if action == "create" {
            result.plan.push(step(
                2,
                "verify STOP; disable only if unexpectedly running",
                "list_workflows/disable_workflow",
                "planned",
                None,
                None,
            ));
        }
        if self.options().dry_run {
            result.status = "planned".into();
            result.executed = false;
            return dry_preview(MAIN, tool, params, Value::Object(result.to_map()));
        }

        let write_data = match write_strict(self, "aitable 发布工作流", MAIN, tool, params).await
        {
            Ok(v) => v,
            Err(e) => {
                result.status = "unknown".into();
                result.checkpoint = obj(json!({
                    "nextStep": "resolve workflow existence and definition before retrying",
                    "workflowId": workflow_id,
                }));
                return result.fail(MAIN, tool, &e, false);
            }
        };
        let write_obj = write_data.as_object().cloned().unwrap_or_default();
        let (valid, found, response_id) = match publish_result(&write_data, true) {
            Ok(p) => p,
            Err(e) => {
                result.status = "rejected".into();
                result.result = write_obj;
                return comp_fail(&result, tool, e, false);
            }
        };
        if !found
            || !valid
            || response_id.is_empty()
            || (!workflow_id.is_empty() && response_id != workflow_id)
        {
            result.status = "rejected".into();
            result.result = write_obj;
            return comp_fail(
                &result,
                tool,
                format!("{tool} response must contain valid=true and the expected flowId"),
                false,
            );
        }
        workflow_id = response_id;
        result
            .resolved
            .insert("workflowId".into(), json!(workflow_id));
        result
            .known_effects
            .push(json!({"tool": tool, "workflowId": workflow_id}));

        let verify = match read_obj(
            self,
            HELPER,
            "get_workflow",
            json!({"baseId": base_id, "workflowId": workflow_id}),
        )
        .await
        {
            Ok(v) => workflow_detail(&v, &workflow_id)
                .map(|_| ())
                .map_err(api_err),
            Err(e) => Err(e),
        };
        if let Err(e) = verify {
            result.status = "partial_success".into();
            result.checkpoint =
                obj(json!({"workflowId": workflow_id, "nextStep": "verify published workflow"}));
            return result.fail(MAIN, tool, &e, action == "update");
        }

        let mut verification =
            obj(json!({"status": "verified", "valid": true, "workflowId": workflow_id}));
        let ids = json!({"baseId": base_id, "workflowId": workflow_id});
        if enable {
            let enable_res = write_strict(
                self,
                "aitable 启用工作流",
                HELPER,
                "enable_workflow",
                ids.clone(),
            )
            .await;
            let enable_data = match enable_res {
                Ok(v) => v,
                Err(e) => {
                    result
                        .warnings
                        .push(format!("enable response error: {}", e.message));
                    Value::Null
                }
            };
            let listed = read_workflow_from_list(self, &base_id, &workflow_id).await;
            let wf = listed.as_ref().cloned().unwrap_or_default();
            let (running, known) = workflow_running_state(&wf);
            if listed.is_err() || !known || !running {
                let err = match listed {
                    Err(e) => e,
                    Ok(_) => api_err(format!(
                        "workflow list does not show {workflow_id} as RUNNING"
                    )),
                };
                result.status = "partial_success".into();
                result.known_effects.push(json!({
                    "tool": "enable_workflow", "workflowId": workflow_id, "response": enable_data,
                }));
                result.checkpoint = obj(json!({
                    "workflowId": workflow_id, "nextStep": "inspect and enable workflow",
                }));
                return result.fail(MAIN, tool, &err, action == "update");
            }
            result.completed_steps.push(step(
                2,
                "enable and verify workflow",
                "enable_workflow",
                "completed",
                None,
                Some(&wf),
            ));
            verification = workflow_verification(&workflow_id, &wf, true);
            verification.insert("deliveryStatus".into(), json!("RUNNING"));
        } else if action == "create" {
            let mut wf = match read_workflow_from_list(self, &base_id, &workflow_id).await {
                Ok(w) => w,
                Err(e) => {
                    result.status = "partial_success".into();
                    result.checkpoint = obj(json!({
                        "workflowId": workflow_id,
                        "nextStep": "inspect workflow status and disable it if running",
                    }));
                    return result.fail(MAIN, tool, &e, false);
                }
            };
            let (running, known) = workflow_running_state(&wf);
            if known && running {
                let disable_res = write_strict(
                    self,
                    "aitable 停用工作流",
                    HELPER,
                    "disable_workflow",
                    ids.clone(),
                )
                .await;
                let (disable_data, disable_err) = match disable_res {
                    Ok(v) => (v, None),
                    Err(e) => (Value::Null, Some(e)),
                };
                result.known_effects.push(json!({
                    "tool": "disable_workflow", "workflowId": workflow_id, "response": disable_data,
                }));
                if let Some(e) = &disable_err {
                    result
                        .warnings
                        .push(format!("disable response error: {}", e.message));
                }
                let listed = read_workflow_from_list(self, &base_id, &workflow_id).await;
                let ok_stop = matches!(&listed, Ok(w) if workflow_is_stopped(w));
                if !ok_stop {
                    let err = match listed {
                        Err(e) => e,
                        Ok(_) => api_err(format!(
                            "workflow list does not show {workflow_id} as STOP after disable"
                        )),
                    };
                    result.status = "partial_success".into();
                    result.checkpoint = obj(json!({
                        "workflowId": workflow_id, "nextStep": "inspect and disable workflow",
                    }));
                    return result.fail(MAIN, tool, &err, false);
                }
                wf = listed.unwrap_or_default();
                if disable_err.is_some() {
                    result.status = "recovered".into();
                }
            } else if !known || !workflow_is_stopped(&wf) {
                result.status = "partial_success".into();
                result.checkpoint = obj(json!({
                    "workflowId": workflow_id,
                    "nextStep": "inspect workflow status and disable it if running",
                }));
                return comp_fail(
                    &result,
                    tool,
                    format!(
                        "workflow list does not expose a verifiable RUNNING or STOP state for {workflow_id}"
                    ),
                    false,
                );
            }
            result.completed_steps.push(step(
                2,
                "verify workflow STOP",
                "list_workflows/disable_workflow",
                "completed",
                None,
                Some(&wf),
            ));
            verification.insert("running".into(), json!(false));
            verification.insert("deliveryStatus".into(), json!("STOP"));
        } else {
            match read_workflow_from_list(self, &base_id, &workflow_id).await {
                Err(e) => result.warnings.push(format!(
                    "workflow status could not be read from list: {}",
                    e.message
                )),
                Ok(wf) => {
                    if workflow_running_state(&wf).1 {
                        verification = workflow_verification(&workflow_id, &wf, true);
                    }
                }
            }
        }

        result.completed_steps.insert(
            0,
            step(1, &step1_name, tool, "completed", None, Some(&write_obj)),
        );
        result.completed_count = result.completed_steps.len();
        let running = verification.get("running").cloned();
        result.verification = verification;
        let mut out = obj(json!({
            "action": action, "workflowId": workflow_id, "valid": true, "enableRequested": enable,
        }));
        preserve_navigation(&mut out, &response_object(&write_data));
        if let Some(r) = running {
            out.insert("running".into(), r);
        }
        result.result = out;
        ok_at(MAIN, tool, Value::Object(result.to_map()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publish_result_strictness() {
        let ok = json!({"success": true, "data": {"valid": true, "flowId": "F1"}});
        assert_eq!(
            publish_result(&ok, true).unwrap(),
            (true, true, "F1".into())
        );
        let conflict = json!({"valid": true, "data": {"valid": false}});
        assert!(publish_result(&conflict, false)
            .unwrap_err()
            .contains("conflicting valid"));
        let bad = json!({"data": {"valid": "true"}});
        assert_eq!(
            publish_result(&bad, false).unwrap_err(),
            "valid must be boolean, got string"
        );
        // 只认信封，不递归无关字段
        let nested = json!({"data": {"issues": [{"valid": true, "flowId": "X"}]}});
        assert_eq!(
            publish_result(&nested, true).unwrap(),
            (false, false, String::new())
        );
        let ids = json!({"flowId": "A", "result": {"workflowId": "B"}});
        assert!(publish_result(&ids, true).is_err());
    }

    #[test]
    fn detail_rules() {
        assert!(workflow_detail(&json!({"data": {"flowSchema": {}}}), "W").is_ok());
        assert!(workflow_detail(&json!({"data": {"flowId": "W"}}), "W").is_ok());
        assert!(workflow_detail(&json!({"data": {"flowId": "X"}}), "W").is_err());
        assert!(workflow_detail(&json!({"data": {"flowSchema": "s"}}), "W").is_err());
        assert!(workflow_detail(&json!({"data": {}}), "W").is_err());
    }

    #[test]
    fn running_state() {
        let m = |v: Value| obj(v);
        assert_eq!(
            workflow_running_state(&m(json!({"status": "running"}))),
            (true, true)
        );
        assert_eq!(
            workflow_running_state(&m(json!({"state": "STOP"}))),
            (false, true)
        );
        assert_eq!(
            workflow_running_state(&m(json!({"meta": {"isEnabled": true}}))),
            (true, true)
        );
        assert_eq!(workflow_running_state(&m(json!({}))), (false, false));
        assert!(workflow_is_stopped(&m(json!({"enabled": false}))));
        assert!(!workflow_is_stopped(&m(json!({}))));
    }
}
