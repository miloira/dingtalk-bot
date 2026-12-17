//! dws `pat` 产品（行为授权 PAT）：本地浏览器策略、批量授予行为 scope。
//!
//! 移植自 dws `internal/shortcut/pat/pat.go`（`pat +browser-policy`、`pat +authorize`）与
//! `internal/pat/{browser_policy,chmod}.go`（`pat browser-policy`、`pat chmod`）。
//! `internal/helpers/pat.go` 只是自动生成的空壳，没有命令。
//!
//! - [`crate::products::PatApi::set_browser_policy`]：`pat +browser-policy` 与 `pat browser-policy` 合并，按快捷命令实现
//!   （dry_run 预览、写入后对同一策略项读回验证、结果不含 agentCode）。只写本地 `<config_dir>/pat_policy.json`。
//! - [`crate::products::PatApi::grant_scopes`]：`pat chmod`，含 batch plan → batch grant 及对旧服务端的兼容回退。
//! - `pat +authorize` 在 dws 里是 unavailable 的路由占位（只返回“请使用 pat chmod”的校验错误），没有移植。
//!
//! 与 dws 的差异：dws 在调用 PAT 工具时会临时设置 `DINGTALK_DWS_AGENTCODE` / `DINGTALK_SESSION_ID` /
//! `DWS_SESSION_ID` 环境变量，让网关请求头带上身份；dingtalk-bot 的 MCP 客户端不读这些环境变量（也不应在进程里
//! 改全局环境），所以 agentCode / sessionId 只通过工具参数传递。
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::bot::ApiResult;
use crate::dingtalk::{DtError, DtResult};
use crate::products::oa::common::verr;

const P: &str = "pat";
const POLICY_FILE: &str = "pat_policy.json";
const AGENT_CODE_ENV: &str = "DINGTALK_DWS_AGENTCODE";
const GRANT_TOOL: &str = "pat.grant";
const BATCH_GRANT_TOOL: &str = "pat.batch_grant";
const BATCH_PLAN_TOOL: &str = "pat.batch_plan";
const GRANT_TOOL_LEGACY: &str = "个人授权";
const BATCH_UNSUPPORTED: &str = "PAT_BATCH_AUTH_UNSUPPORTED";
const FORGED_IDENTITY: &str = "PAT_FORGED_IDENTITY_FIELD";
const METADATA_CODES: &[&str] = &[
    "pat_batch_auth_metadata_required",
    "pat_batch_scope_not_declared",
    "pat_batch_product_not_declared",
];
const IDENTITY_KEYS: &[&str] = &["agentCode", "sessionId", "orgId", "uid", "source", "caller"];

/// `grant_scopes` 选项（`pat chmod`）。
#[derive(Debug, Clone, Default)]
pub struct PatChmodOptions {
    /// 要授予的 scope，格式 `<product>.<entity>:<permission>`（如 `aitable.record:query`）
    pub scopes: Vec<String>,
    /// 按产品编码批量展开 scope 模板（`--product` / `--products` / `--domain` / `--domains` 合并去重，元素可逗号分隔）
    pub products: Vec<String>,
    /// 使用服务端推荐 scope 集合
    pub recommend: bool,
    /// 授权策略：`once` / `session` / `permanent`（默认 permanent）
    pub grant_type: Option<String>,
    /// 会话标识；session 模式必填。不传时读 `DINGTALK_SESSION_ID` → `DWS_SESSION_ID` → `REWIND_SESSION_ID`
    pub session_id: Option<String>,
    /// Agent 唯一标识；不传时读 `DINGTALK_DWS_AGENTCODE`；都没有则由服务端默认兜底
    pub agent_code: Option<String>,
}

/* ------------------------------------------------------------------ */
/* agentCode / sessionId                                               */
/* ------------------------------------------------------------------ */

fn agent_code_ok(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= 64
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// dws `validateAgentCode`。
fn validate_agent_code(code: &str) -> Result<(), String> {
    if code.is_empty() {
        return Err("--agentCode must not be empty".into());
    }
    if !agent_code_ok(code) {
        return Err(format!(
            "invalid agentCode {code:?}: must match ^[A-Za-z0-9_-]{{1,64}}$ (A-Z, a-z, 0-9, _, -; 1..64 chars)"
        ));
    }
    Ok(())
}

/// dws `resolveAgentCode`：显式值 → `DINGTALK_DWS_AGENTCODE` → 空。
fn resolve_agent_code(explicit: Option<&str>) -> DtResult<String> {
    let mut code = explicit.unwrap_or_default().trim().to_string();
    let mut from_env = false;
    if code.is_empty() {
        code = std::env::var(AGENT_CODE_ENV)
            .unwrap_or_default()
            .trim()
            .to_string();
        from_env = !code.is_empty();
    }
    if code.is_empty() {
        return Ok(String::new());
    }
    validate_agent_code(&code).map_err(|e| {
        let msg = if from_env {
            format!("{AGENT_CODE_ENV} env: {e}")
        } else {
            e
        };
        verr(msg).with_code("invalid_agent_code")
    })?;
    Ok(code)
}

fn session_id_from_env() -> String {
    for k in ["DINGTALK_SESSION_ID", "DWS_SESSION_ID", "REWIND_SESSION_ID"] {
        if let Ok(v) = std::env::var(k) {
            if !v.is_empty() {
                return v;
            }
        }
    }
    String::new()
}

/* ------------------------------------------------------------------ */
/* 浏览器策略文件                                                       */
/* ------------------------------------------------------------------ */

#[derive(Default)]
struct Policy {
    default: Option<bool>,
    agents: Vec<(String, bool)>,
}

fn policy_path(dir: &Path) -> PathBuf {
    dir.join(POLICY_FILE)
}

fn load_policy(dir: &Path) -> DtResult<Policy> {
    let raw = match std::fs::read_to_string(policy_path(dir)) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Policy::default()),
        Err(e) => return Err(DtError::api(format!("reading PAT browser policy: {e}"))),
    };
    let v: Value = serde_json::from_str(&raw)
        .map_err(|e| DtError::api(format!("parsing PAT browser policy: {e}")))?;
    let bad = || DtError::api("parsing PAT browser policy: unexpected JSON shape");
    let Value::Object(m) = v else {
        return Err(bad());
    };
    let open = |x: &Value| -> DtResult<bool> {
        match x.get("openBrowser") {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            _ => Err(bad()),
        }
    };
    let mut p = Policy::default();
    match m.get("default") {
        None | Some(Value::Null) => {}
        Some(d @ Value::Object(_)) => p.default = Some(open(d)?),
        _ => return Err(bad()),
    }
    match m.get("agents") {
        None | Some(Value::Null) => {}
        Some(Value::Object(a)) => {
            for (k, v) in a {
                if !v.is_object() {
                    return Err(bad());
                }
                p.agents.push((k.clone(), open(v)?));
            }
        }
        _ => return Err(bad()),
    }
    Ok(p)
}

/// dws `saveBrowserPolicy`：MarshalIndent（2 空格）+ 换行，原子写入。
fn save_policy(dir: &Path, p: &Policy) -> DtResult<()> {
    let mut m = Map::new();
    if let Some(d) = p.default {
        m.insert("default".into(), json!({ "openBrowser": d }));
    }
    if !p.agents.is_empty() {
        let mut agents: Vec<&(String, bool)> = p.agents.iter().collect();
        agents.sort_by(|a, b| a.0.cmp(&b.0));
        let mut am = Map::new();
        for (k, v) in agents {
            am.insert(k.clone(), json!({ "openBrowser": v }));
        }
        m.insert("agents".into(), Value::Object(am));
    }
    let mut text = serde_json::to_string_pretty(&Value::Object(m))
        .map_err(|e| DtError::api(format!("marshaling PAT browser policy: {e}")))?;
    text.push('\n');
    let path = policy_path(dir);
    let werr = |e: std::io::Error| DtError::api(format!("writing PAT browser policy: {e}"));
    std::fs::create_dir_all(dir).map_err(werr)?;
    let tmp = dir.join(format!(".{POLICY_FILE}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, text.as_bytes()).map_err(werr)?;
    if let Err(e) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(werr(e));
    }
    Ok(())
}

/// dws `ReadStoredBrowserPolicy`：读回 (scope, agentCode, openBrowser)，不读环境变量。
fn read_stored(dir: &Path, agent: &str) -> DtResult<(String, String, bool)> {
    let p = load_policy(dir)?;
    if !agent.is_empty() {
        let v = p
            .agents
            .iter()
            .find(|(k, _)| k == agent)
            .map(|(_, v)| *v)
            .ok_or_else(|| DtError::api("PAT browser policy agent entry was not persisted"))?;
        return Ok(("agent".into(), agent.into(), v));
    }
    let d = p
        .default
        .ok_or_else(|| DtError::api("PAT browser policy default entry was not persisted"))?;
    Ok(("default".into(), String::new(), d))
}

/* ------------------------------------------------------------------ */
/* chmod 结果判定                                                       */
/* ------------------------------------------------------------------ */

fn err_text(e: &DtError) -> String {
    format!("{} {}", e.message, e.code.clone().unwrap_or_default()).to_lowercase()
}

fn result_has_code(v: &Value, f: impl Fn(&str) -> bool) -> bool {
    ["code", "errorCode", "error_code"].iter().any(|k| {
        v.get(*k)
            .and_then(Value::as_str)
            .is_some_and(|c| f(c.trim()))
    })
}

fn is_batch_fallback_code(c: &str) -> bool {
    c.eq_ignore_ascii_case(BATCH_UNSUPPORTED) || METADATA_CODES.contains(&c.to_lowercase().as_str())
}

fn is_batch_fallback_error(e: &DtError) -> bool {
    let t = err_text(e);
    t.contains(&BATCH_UNSUPPORTED.to_lowercase()) || METADATA_CODES.iter().any(|c| t.contains(c))
}

fn is_tool_not_registered(e: &DtError) -> bool {
    let t = err_text(e);
    [
        "tool_not_found",
        "mcp_tool_not_found",
        "tool not found",
        "tool not registered",
        "tool not exist",
        "tool does not exist",
        "unknown tool",
        "no such tool",
        "未找到指定工具",
        "未找到工具",
        "工具不存在",
    ]
    .iter()
    .any(|n| t.contains(n))
}

fn contains_any(t: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| t.contains(n))
}

/// dws `isLegacyGrantSchemaMismatchError`（调用方保证 canonical 用 scopes、legacy 用 scope）。
fn is_legacy_schema_mismatch(e: &DtError) -> bool {
    let t = err_text(e);
    if t.contains("pat_") && t.contains("no_permission") {
        return false;
    }
    if contains_any(
        &t,
        &[
            "pat_scope_auth_required",
            "agent_code_not_exists",
            "requiredscopes",
            "missingscope",
            "missing_scope",
            "insufficient_scope",
        ],
    ) {
        return false;
    }
    if !t.contains("scope") {
        return false;
    }
    if !contains_any(
        &t,
        &[
            "param_error",
            "参数错误",
            "parameter",
            "validation",
            "required",
            "missing",
            "unknown",
            "unexpected",
            "invalid",
            "unmarshal",
        ],
    ) {
        return false;
    }
    !contains_any(
        &t,
        &[
            "permission denied",
            "no permission",
            "forbidden",
            "unauthorized",
            "auth required",
            "无权限",
            "未授权",
        ],
    )
}

fn str_field(v: Option<&Value>, k: &str) -> String {
    v.and_then(|o| o.get(k))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// dws `patResultAgentCode`：`agentCode` / `data.agentCode` / `result.agentCode` / `result.data.agentCode`。
fn result_agent_code(v: &Value) -> String {
    for c in [
        str_field(Some(v), "agentCode"),
        str_field(v.get("data"), "agentCode"),
        str_field(v.get("result"), "agentCode"),
        str_field(v.get("result").and_then(|r| r.get("data")), "agentCode"),
    ] {
        if !c.is_empty() {
            return c;
        }
    }
    String::new()
}

/// dws `ensurePATResultAgentCode`。
fn ensure_agent_code(v: &Value, expected: &str) -> DtResult<()> {
    let actual = result_agent_code(v);
    if expected.is_empty() || actual.is_empty() || actual == expected {
        return Ok(());
    }
    Err(DtError::api(format!(
        "pat chmod returned agentCode {actual:?}, want {expected:?} from --agentCode/{AGENT_CODE_ENV}; authorization was not applied to the requested agent"
    )))
}

/// dws `ensurePATIdentityFallbackAgentCode`。
fn ensure_fallback_agent_code(v: &Value, expected: &str) -> DtResult<()> {
    if expected.is_empty() {
        return Ok(());
    }
    let actual = result_agent_code(v);
    if actual == expected {
        return Ok(());
    }
    if actual.is_empty() {
        return Err(DtError::api(format!(
            "pat chmod identity fallback did not return agentCode {expected:?}; authorization target cannot be verified"
        )));
    }
    Err(DtError::api(format!(
        "pat chmod identity fallback returned agentCode {actual:?}, want {expected:?} from --agentCode/{AGENT_CODE_ENV}; authorization was not applied to the requested agent"
    )))
}

/// dws `extractSelectedScopes`：`data.selectedScopes`；为空时只有 `data.allGranted=true` 才算合法。
fn selected_scopes(v: &Value) -> DtResult<Vec<String>> {
    let data = v
        .get("data")
        .filter(|d| d.is_object())
        .ok_or_else(|| DtError::api("PAT batch plan result missing data.selectedScopes"))?;
    let scopes: Vec<String> = data
        .get("selectedScopes")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if scopes.is_empty() {
        if data.get("allGranted").and_then(Value::as_bool) == Some(true) {
            return Ok(vec![]);
        }
        return Err(DtError::api("PAT batch plan selectedScopes is empty"));
    }
    Ok(scopes)
}

fn collect_codes(groups: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in groups {
        for part in raw.split(',') {
            let c = part.trim();
            if !c.is_empty() && !out.iter().any(|x| x == c) {
                out.push(c.to_string());
            }
        }
    }
    out
}

impl crate::products::PatApi<'_> {
    /// 配置 PAT 授权时是否允许打开本地浏览器（dws `pat +browser-policy` / `pat browser-policy`）。
    ///
    /// `agent_code` 为空写全局默认策略（scope=default），否则写该 Agent 的策略（scope=agent；必须是 1-64 位
    /// 字母、数字、下划线或连字符；不从环境变量回退）。只改本地 `<config_dir>/pat_policy.json`，不调用 MCP。
    /// dry_run 时返回预览 `{scope, openBrowser, executed:false, verified:false}`；否则写入后对同一策略项读回，
    /// 一致才返回 `{scope, openBrowser, executed:true, verified:true}`。结果不包含 agentCode。
    pub async fn set_browser_policy(&self, enabled: bool, agent_code: Option<&str>) -> ApiResult {
        let agent = agent_code.unwrap_or_default().trim().to_string();
        if !agent.is_empty() && !agent_code_ok(&agent) {
            return ApiResult::err(&verr(
                "--agent-code 格式无效；只允许 1 到 64 位字母、数字、下划线或连字符",
            ));
        }
        let scope = if agent.is_empty() { "default" } else { "agent" };
        let tool = Some("pat/browser_policy".to_string());
        if self.options().dry_run {
            self.log(
                json!({ "dir": "out", "dryRun": true, "action": "pat.browser_policy",
                "to": { "scope": scope }, "tool": "pat/browser_policy" }),
            );
            return ApiResult {
                ok: true,
                dry_run: true,
                data: Some(
                    json!({ "scope": scope, "openBrowser": enabled, "executed": false, "verified": false }),
                ),
                tool,
                ..Default::default()
            };
        }
        let dir = self
            .options()
            .config_dir
            .clone()
            .unwrap_or_else(crate::dingtalk::config::default_config_dir);
        let res = (|| -> DtResult<()> {
            let mut p = load_policy(&dir)?;
            if agent.is_empty() {
                p.default = Some(enabled);
            } else if let Some(e) = p.agents.iter_mut().find(|(k, _)| *k == agent) {
                e.1 = enabled;
            } else {
                p.agents.push((agent.clone(), enabled));
            }
            save_policy(&dir, &p)?;
            let (s, a, v) = read_stored(&dir, &agent)?;
            if s != scope || v != enabled || a != agent {
                return Err(DtError::api("PAT 浏览器策略写后读回不一致；结果未验证"));
            }
            Ok(())
        })();
        match res {
            Ok(()) => {
                self.log(json!({ "dir": "out", "action": "pat.browser_policy", "to": { "scope": scope } }));
                ApiResult {
                    ok: true,
                    data: Some(
                        json!({ "scope": scope, "openBrowser": enabled, "executed": true, "verified": true }),
                    ),
                    tool,
                    ..Default::default()
                }
            }
            Err(e) => {
                self.log(
                    json!({ "dir": "fail", "action": "pat.browser_policy", "to": { "scope": scope },
                    "error": e.message }),
                );
                ApiResult {
                    tool,
                    ..ApiResult::err(&e)
                }
            }
        }
    }

    /// dws `callPATBatchToolWithIdentityFallback`：带身份参数被判定为伪造身份时，去掉身份参数重试一次。
    async fn pat_batch_call(&self, tool: &str, args: &Value, agent: &str) -> DtResult<Value> {
        let has_identity = args
            .as_object()
            .is_some_and(|m| m.keys().any(|k| IDENTITY_KEYS.contains(&k.as_str())));
        let r = self.caller().call(P, tool, args.clone()).await;
        let retry = has_identity
            && match &r {
                Err(e) => err_text(e).contains(&FORGED_IDENTITY.to_lowercase()),
                Ok(v) => result_has_code(v, |c| c.eq_ignore_ascii_case(FORGED_IDENTITY)),
            };
        if !retry {
            return r;
        }
        let compat: Map<String, Value> = args
            .as_object()
            .map(|m| {
                m.iter()
                    .filter(|(k, _)| !IDENTITY_KEYS.contains(&k.as_str()))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let v = self.caller().call(P, tool, Value::Object(compat)).await?;
        ensure_fallback_agent_code(&v, agent)?;
        Ok(v)
    }

    /// 授予 PAT 行为 scope（dws `pat chmod`）。写操作。
    ///
    /// - 直接传 scope：调用 `pat/pat.batch_grant` `{scopes, grantType, agentCode?, sessionId?}`；服务端不支持批量
    ///   （`PAT_BATCH_AUTH_UNSUPPORTED` / 元数据缺失 / 工具未注册）时回退 `pat/pat.grant`，再不行回退旧工具
    ///   `pat/个人授权`（参数键 `scope`）。
    /// - 传 `products` / `recommend`：先调用 `pat/pat.batch_plan`
    ///   `{scopes, productCodes, recommend, grantType, dryRun:true, agentCode?, sessionId?}`，再对 `data.selectedScopes`
    ///   执行批量授予；没有可授予的 scope（allGranted）时直接返回计划。
    ///
    /// dry_run：用计划时只执行 batch_plan（不写入）并返回计划；否则返回将要调用的 batch_grant 参数。
    /// 服务端返回的 agentCode 与请求不一致时报错。dws 的 `--yes` 交互确认未移植，调用即视为已确认。
    pub async fn grant_scopes(&self, o: PatChmodOptions) -> ApiResult {
        let label = "pat.chmod";
        let fail = |e: DtError, tool: &str, args: Option<Value>| {
            self.log(json!({ "dir": "fail", "action": label, "to": { "scopes": o.scopes }, "error": e.message }));
            ApiResult {
                tool: Some(format!("{P}/{tool}")),
                arguments: args,
                ..ApiResult::err(&e)
            }
        };
        let agent = match resolve_agent_code(o.agent_code.as_deref()) {
            Ok(a) => a,
            Err(e) => return fail(e, BATCH_GRANT_TOOL, None),
        };
        let mut scopes: Vec<String> = o.scopes.clone();
        let codes = collect_codes(&o.products);
        let uses_plan = o.recommend || !codes.is_empty();
        if scopes.is_empty() && !uses_plan {
            return fail(verr("accepts 1 arg(s), received 0"), BATCH_GRANT_TOOL, None);
        }
        let grant_type = o.grant_type.clone().unwrap_or_else(|| "permanent".into());
        if !matches!(grant_type.as_str(), "once" | "session" | "permanent") {
            return fail(
                verr(format!(
                    "invalid --grant-type {grant_type:?}, must be one of: once, session, permanent"
                )),
                BATCH_GRANT_TOOL,
                None,
            );
        }
        let mut session = o.session_id.clone().unwrap_or_default();
        if session.is_empty() {
            session = session_id_from_env();
        }
        if grant_type == "session" && session.is_empty() {
            return fail(
                verr("--session-id is required when --grant-type is session"),
                BATCH_GRANT_TOOL,
                None,
            );
        }
        let with_identity = |mut m: Map<String, Value>| {
            if !agent.is_empty() {
                m.insert("agentCode".into(), json!(agent));
            }
            if !session.is_empty() {
                m.insert("sessionId".into(), json!(session));
            }
            m
        };

        if uses_plan {
            let mut m = Map::new();
            m.insert("scopes".into(), json!(scopes));
            m.insert("productCodes".into(), json!(codes));
            m.insert("recommend".into(), json!(o.recommend));
            m.insert("grantType".into(), json!(grant_type));
            m.insert("dryRun".into(), json!(true));
            let plan_args = Value::Object(with_identity(m));
            let plan = match self
                .pat_batch_call(BATCH_PLAN_TOOL, &plan_args, &agent)
                .await
            {
                Ok(v) => v,
                Err(e) => {
                    let e = DtError {
                        message: format!("pat chmod plan failed: {}", e.message),
                        ..e
                    };
                    return fail(e, BATCH_PLAN_TOOL, Some(plan_args));
                }
            };
            if let Err(e) = ensure_agent_code(&plan, &agent) {
                return fail(e, BATCH_PLAN_TOOL, Some(plan_args));
            }
            let plan_result = ApiResult {
                ok: true,
                dry_run: self.options().dry_run,
                data: Some(plan.clone()),
                tool: Some(format!("{P}/{BATCH_PLAN_TOOL}")),
                arguments: Some(plan_args.clone()),
                ..Default::default()
            };
            if self.options().dry_run {
                return plan_result;
            }
            scopes = match selected_scopes(&plan) {
                Ok(s) => s,
                Err(e) => return fail(e, BATCH_PLAN_TOOL, Some(plan_args)),
            };
            if scopes.is_empty() {
                return plan_result;
            }
        }

        let mut m = Map::new();
        m.insert("scopes".into(), json!(scopes));
        m.insert("grantType".into(), json!(grant_type));
        let batch_args = Value::Object(with_identity(m));
        if self.options().dry_run {
            self.log(
                json!({ "dir": "out", "dryRun": true, "action": label, "to": { "scopes": scopes },
                "tool": format!("{P}/{BATCH_GRANT_TOOL}") }),
            );
            return ApiResult {
                ok: true,
                dry_run: true,
                tool: Some(format!("{P}/{BATCH_GRANT_TOOL}")),
                arguments: Some(batch_args),
                ..Default::default()
            };
        }

        let mut tool_used = BATCH_GRANT_TOOL;
        let mut args_used = batch_args.clone();
        let first = self
            .pat_batch_call(BATCH_GRANT_TOOL, &batch_args, &agent)
            .await;
        let result = match first {
            Ok(v) if !result_has_code(&v, is_batch_fallback_code) => Ok(v),
            Err(e) if !is_batch_fallback_error(&e) && !is_tool_not_registered(&e) => Err(e),
            _ => {
                // 回退单个授权工具：先英文名 pat.grant，再旧中文名（参数键 scope）。
                tool_used = GRANT_TOOL;
                let r = self.caller().call(P, GRANT_TOOL, batch_args.clone()).await;
                match r {
                    Err(e) if is_tool_not_registered(&e) || is_legacy_schema_mismatch(&e) => {
                        let mut legacy = Map::new();
                        for (k, v) in batch_args.as_object().into_iter().flatten() {
                            legacy.insert(
                                if k == "scopes" {
                                    "scope".into()
                                } else {
                                    k.clone()
                                },
                                v.clone(),
                            );
                        }
                        tool_used = GRANT_TOOL_LEGACY;
                        args_used = Value::Object(legacy);
                        self.caller()
                            .call(P, GRANT_TOOL_LEGACY, args_used.clone())
                            .await
                    }
                    other => other,
                }
            }
        };
        let v = match result {
            Ok(v) => v,
            Err(e) => {
                let e = DtError {
                    message: format!("pat chmod failed: {}", e.message),
                    ..e
                };
                return fail(e, tool_used, Some(args_used));
            }
        };
        if let Err(e) = ensure_agent_code(&v, &agent) {
            return fail(e, tool_used, Some(args_used));
        }
        self.log(json!({ "dir": "out", "action": label, "to": { "scopes": scopes } }));
        ApiResult {
            ok: true,
            data: Some(v),
            tool: Some(format!("{P}/{tool_used}")),
            arguments: Some(args_used),
            ..Default::default()
        }
    }
}
