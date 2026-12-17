//! MCP 工具调用客户端。
//!
//! 移植自 dws `internal/transport/client.go`（请求 / 响应解析）、`internal/app/runner.go`
//! （isError、success=false 检测）、`internal/helpers/helpers.go`（业务错误判定）。
//!
//! 每次调用是一次 `POST <endpoint>`，JSON-RPC 2.0 `tools/call`，不做 initialize / session。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Map, Value};

use super::auth::Session;
use super::config;
use super::error::{DtError, DtResult, ErrorKind};

/// 单次工具调用的默认超时（dws `client.go:68`）。
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// 响应体上限 10 MiB。
const MAX_BODY: usize = 10 << 20;
/// 默认的 AI 角标 clawType。
pub const DEFAULT_CLAW_TYPE: &str = "openClaw";

/// `clawType`：环境变量 `DWS_AGENT_PRODUCT`，否则 `openClaw`。
pub fn claw_type() -> String {
    std::env::var("DWS_AGENT_PRODUCT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
        .unwrap_or_else(|| DEFAULT_CLAW_TYPE.into())
}

/// MCP 客户端。克隆开销小。
#[derive(Clone)]
pub struct McpClient {
    session: Arc<Session>,
    http: reqwest::Client,
    cfg: PathBuf,
    machine_id: Option<String>,
}

impl McpClient {
    pub fn new(session: Arc<Session>, timeout: Duration) -> McpClient {
        let cfg = session.config_dir().to_path_buf();
        let machine_id = std::fs::read_to_string(cfg.join("identity.json"))
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| {
                v.get("machineId")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .filter(|s| !s.trim().is_empty());
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .connect_timeout(Duration::from_secs(5))
            // 请求头带 x-user-access-token；reqwest 跨主机重定向不会剥掉自定义头。
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("reqwest client");
        McpClient {
            session,
            http,
            cfg,
            machine_id,
        }
    }

    pub fn session(&self) -> &Arc<Session> {
        &self.session
    }

    /// 调用 `product` 服务上的 `tool`，返回解析后的业务 JSON（通常是对象）。
    /// 401 时强制刷新 token 后重试一次。
    pub async fn call_tool(&self, product: &str, tool: &str, args: Value) -> DtResult<Value> {
        validate_tool_input(tool, &args)?;
        let token = self.session.token().await?;
        let url = config::endpoint(product, &self.cfg, token.is_intl()).ok_or_else(|| {
            DtError::validation(format!(
                "未知 MCP 产品 {product:?}（可用 DINGTALK_<PRODUCT>_MCP_URL 指定端点）"
            ))
        })?;
        match self.post(&url, tool, &args, &token.access_token).await {
            Err(e) if e.http_status == Some(401) => {
                let t2 = self.session.force_refresh(&token.access_token).await?;
                self.post(&url, tool, &args, &t2.access_token).await
            }
            r => r,
        }
    }

    async fn post(&self, url: &str, tool: &str, args: &Value, token: &str) -> DtResult<Value> {
        let body = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": tool, "arguments": args },
        });
        let mut req = self
            .http
            .post(url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .header("X-Cli-Source", "dws-cli")
            .header("x-dws-source", "dws")
            .header("x-dingtalk-scenario-code", "com.dingtalk.cli")
            .header("x-dingtalk-source", "github")
            .header("claw-type", claw_type());
        if is_trusted(url) {
            req = req
                .header("Authorization", format!("Bearer {token}"))
                .header("x-user-access-token", token);
        }
        if let Some(m) = &self.machine_id {
            req = req.header("x-dws-agent-id", m);
        }
        let resp = req.json(&body).send().await?;
        let status = resp.status().as_u16();
        let bytes = read_limited(resp, MAX_BODY).await?;
        let text = String::from_utf8_lossy(&bytes);
        if !(200..300).contains(&status) {
            let snippet: String = text.chars().take(300).collect();
            let kind = if status == 401 || status == 403 {
                ErrorKind::Auth
            } else {
                ErrorKind::Api
            };
            return Err(
                DtError::new(kind, format!("{tool}: HTTP {status} {snippet}")).with_status(status),
            );
        }
        parse_response(tool, &text)
    }
}

/// 边读边累计，超过 `max` 立即中止，不会先把超大响应整个读进内存。
async fn read_limited(mut resp: reqwest::Response, max: usize) -> DtResult<Vec<u8>> {
    let too_big = || DtError::api(format!("MCP 响应超过 {} MiB", max >> 20));
    if resp.content_length().is_some_and(|n| n > max as u64) {
        return Err(too_big());
    }
    let mut buf = Vec::with_capacity(resp.content_length().unwrap_or(0) as usize);
    while let Some(chunk) = resp.chunk().await? {
        if buf.len() + chunk.len() > max {
            return Err(too_big());
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// https 且主机属于 `*.dingtalk.com` / `*.dingtalk.io`（或 `DWS_TRUSTED_DOMAINS`）才带 token。
pub fn is_trusted(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else {
        return false;
    };
    let host = u.host_str().unwrap_or_default().to_ascii_lowercase();
    let loopback = host == "127.0.0.1" || host == "localhost" || host == "[::1]";
    if u.scheme() != "https"
        && !(loopback && std::env::var("DWS_ALLOW_HTTP_ENDPOINTS").as_deref() == Ok("1"))
    {
        return false;
    }
    let domains = std::env::var("DWS_TRUSTED_DOMAINS")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "*.dingtalk.com,*.dingtalk.io".into());
    domains.split(',').map(str::trim).any(|d| {
        if let Some(suffix) = d.strip_prefix("*.") {
            host == suffix || host.ends_with(&format!(".{suffix}"))
        } else {
            !d.is_empty() && host == d.to_ascii_lowercase()
        }
    }) || (loopback && std::env::var("DWS_ALLOW_HTTP_ENDPOINTS").as_deref() == Ok("1"))
}

fn dangerous_char(c: char) -> bool {
    (c < ' ' && c != '\t' && c != '\n')
        || c == '\u{7f}'
        || ('\u{202a}'..='\u{202e}').contains(&c)
        || ('\u{2066}'..='\u{2069}').contains(&c)
}

/// 工具名和所有字符串参数不允许包含控制字符 / 双向控制符（dws `client.go:1500`）。
pub fn validate_tool_input(tool: &str, args: &Value) -> DtResult<()> {
    if tool.is_empty() || tool.chars().any(dangerous_char) {
        return Err(DtError::validation(format!("非法工具名 {tool:?}")));
    }
    fn walk(v: &Value, path: &str) -> DtResult<()> {
        match v {
            Value::String(s) => {
                if s.chars().any(dangerous_char) {
                    return Err(DtError::validation(format!("参数 {path} 含有控制字符")));
                }
            }
            Value::Array(a) => {
                for (i, x) in a.iter().enumerate() {
                    walk(x, &format!("{path}[{i}]"))?;
                }
            }
            Value::Object(m) => {
                for (k, x) in m {
                    walk(x, &format!("{path}.{k}"))?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    walk(args, "arguments")
}

/// 去掉发送正文里会被拒绝的控制字符（`\r\n` → `\n`，其余丢弃）。
pub fn sanitize_text(s: &str) -> String {
    s.replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|c| !dangerous_char(*c))
        .collect()
}

/* ------------------------------------------------------------------ */
/* 响应解析                                                            */
/* ------------------------------------------------------------------ */

/// SSE 兜底：取最后一个 `data:` 行里的 JSON-RPC 消息。
fn unwrap_sse(body: &str) -> Option<String> {
    let t = body.trim_start();
    if !(t.starts_with("event:") || t.starts_with("data:") || t.starts_with(':')) {
        return None;
    }
    body.lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .map(str::trim)
        .rfind(|d| d.starts_with('{'))
        .map(str::to_string)
}

/// 解析一次 `tools/call` 的 HTTP 响应体，返回业务 JSON。
pub fn parse_response(tool: &str, body: &str) -> DtResult<Value> {
    let owned;
    let body = match unwrap_sse(body) {
        Some(s) => {
            owned = s;
            owned.as_str()
        }
        None => body,
    };
    let env: Value = serde_json::from_str(body.trim())
        .map_err(|e| DtError::api(format!("{tool}: 响应不是 JSON-RPC: {e}")))?;
    let Value::Object(env) = env else {
        return Err(DtError::api(format!("{tool}: 响应不是 JSON 对象")));
    };
    if let Some(err) = env.get("error").filter(|e| !e.is_null()) {
        return Err(rpc_error(tool, err));
    }
    let result = match env.get("result") {
        Some(Value::Object(r)) if !r.is_empty() => r,
        _ => return Err(DtError::api(format!("{tool}: 响应缺少 result"))),
    };
    let structured = result
        .get("structuredContent")
        .filter(|v| !v.is_null())
        .cloned();
    let content = result.get("content").cloned().unwrap_or(Value::Null);
    let mut texts: Vec<String> = Vec::new();
    let payload: Option<Value> = match &content {
        Value::Null => structured,
        Value::Object(_) => Some(content.clone()),
        Value::Array(blocks) => {
            for b in blocks {
                if let Some(t) = b.get("text").and_then(Value::as_str) {
                    texts.push(t.to_string());
                }
            }
            structured.or_else(|| {
                texts.iter().find_map(|t| {
                    serde_json::from_str::<Value>(t.trim())
                        .ok()
                        .filter(Value::is_object)
                })
            })
        }
        _ => structured,
    };

    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        let msg = texts
            .iter()
            .find(|t| !t.trim().is_empty())
            .cloned()
            .or_else(|| {
                payload.as_ref().and_then(|p| {
                    p.get("message")
                        .or_else(|| p.get("error"))
                        .map(value_text)
                        .filter(|s| !s.is_empty())
                })
            })
            .unwrap_or_else(|| "MCP tool returned an error response".into());
        let code = payload
            .as_ref()
            .map(extract_code)
            .or_else(|| {
                texts.iter().find_map(|t| {
                    serde_json::from_str::<Value>(t)
                        .ok()
                        .map(|v| extract_code(&v))
                })
            })
            .unwrap_or_default();
        let parsed_msg = serde_json::from_str::<Value>(&msg)
            .ok()
            .map(|v| extract_message(&v))
            .filter(|s| !s.is_empty())
            .unwrap_or(msg);
        return Err(classify(tool, parsed_msg, code));
    }

    let Some(mut payload) = payload else {
        let joined = texts.join("\n");
        return Ok(if joined.trim().is_empty() {
            Value::Object(Map::new())
        } else {
            Value::String(joined)
        });
    };

    if let Some(e) = nested_success_false(&payload, 0) {
        return Err(e.into_error(tool));
    }
    if let Some(e) = business_error(&payload) {
        return Err(e.into_error(tool));
    }
    if let Value::Object(m) = &mut payload {
        if !m.contains_key("success") {
            m.insert("success".into(), Value::Bool(true));
        }
    }
    Ok(payload)
}

fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.trim().to_string(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn rpc_error(tool: &str, err: &Value) -> DtError {
    let code = err.get("code").and_then(Value::as_i64).unwrap_or(0);
    let msg = err
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("JSON-RPC error")
        .to_string();
    let lower = msg.to_lowercase();
    let kind = if code == -32602 {
        ErrorKind::Validation
    } else if code == 401
        || code == 403
        || [
            "unauthorized",
            "forbidden",
            "permission",
            "access denied",
            "token",
            "credential",
            "login",
        ]
        .iter()
        .any(|k| lower.contains(k))
    {
        ErrorKind::Auth
    } else {
        ErrorKind::Api
    };
    DtError::new(kind, format!("{tool}: {msg}")).with_code(code.to_string())
}

struct BizErr {
    code: String,
    message: String,
}

impl BizErr {
    fn into_error(self, tool: &str) -> DtError {
        classify(tool, self.message, self.code)
    }
}

const AUTH_CODES: &[&str] = &[
    "DWS_SERVICE_UNAUTHORIZED",
    "DWS_AUTH_SERVICE_FAILED",
    "TOKEN_VERIFIED_FAILED",
    "USER_TOKEN_ILLEGAL",
];

fn classify(tool: &str, message: String, code: String) -> DtError {
    let kind = if AUTH_CODES.contains(&code.as_str())
        || message.contains("Missing service_id or access_key")
        || code.starts_with("PAT_")
    {
        ErrorKind::Auth
    } else {
        ErrorKind::Business
    };
    let mut m = if message.is_empty() {
        format!("{tool}: business error")
    } else {
        format!("{tool}: {message}")
    };
    if code.starts_with("PAT_") {
        m.push_str("（需要在钉钉里为这个操作授权，可先用 dws 执行一次同类命令完成授权）");
    }
    DtError::new(kind, m).with_code(code)
}

fn extract_code(v: &Value) -> String {
    for k in ["errorCode", "error_code", "code"] {
        if let Some(s) = v.get(k).map(value_text).filter(|s| !s.is_empty()) {
            return s;
        }
    }
    v.get("error")
        .and_then(|e| e.get("code"))
        .map(value_text)
        .unwrap_or_default()
}

fn extract_message(v: &Value) -> String {
    for k in ["errorMsg", "errorMessage", "message"] {
        if let Some(s) = v
            .get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return s.trim().to_string();
        }
    }
    match v.get("error") {
        Some(Value::String(s)) if !s.trim().is_empty() => return s.trim().to_string(),
        Some(Value::Object(o)) => {
            if let Some(s) = o.get("message").and_then(Value::as_str) {
                return s.to_string();
            }
        }
        _ => {}
    }
    v.get("summary").map(value_text).unwrap_or_default()
}

/// `success == false`（在 content / result / data 里递归，深度 ≤ 8）。
fn nested_success_false(v: &Value, depth: u8) -> Option<BizErr> {
    if depth > 8 {
        return None;
    }
    let m = v.as_object()?;
    if m.get("success") == Some(&Value::Bool(false)) {
        let msg = m
            .get("errorMsg")
            .map(value_text)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let c = extract_code(v);
                (!c.is_empty()).then(|| format!("business error: code {c}"))
            })
            .unwrap_or_else(|| "business error: success=false".into());
        return Some(BizErr {
            code: extract_code(v),
            message: msg,
        });
    }
    for k in ["content", "result", "data"] {
        if let Some(child) = m.get(k) {
            if let Some(e) = nested_success_false(child, depth + 1) {
                return Some(e);
            }
        }
    }
    None
}

/// dws `helpers.isBusinessError`。
fn business_error(v: &Value) -> Option<BizErr> {
    let m = v.as_object()?;
    let mut hit = false;
    match m.get("error") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) => hit |= !s.trim().is_empty(),
        Some(_) => hit = true,
    }
    if m.get("status")
        .and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("error"))
    {
        hit = true;
    }
    for k in ["errorCode", "error_code", "errcode", "err_code", "code"] {
        match m.get(k) {
            Some(Value::String(s)) => {
                let s = s.trim().to_lowercase();
                if !s.is_empty() && !["0", "ok", "success", "succeed"].contains(&s.as_str()) {
                    hit = true;
                }
            }
            Some(Value::Number(n)) if n.as_f64() != Some(0.0) => hit = true,
            _ => {}
        }
    }
    match m.get("success") {
        Some(Value::Bool(false)) => hit = true,
        Some(Value::String(s)) if s.eq_ignore_ascii_case("false") => hit = true,
        _ => {}
    }
    hit.then(|| BizErr {
        code: extract_code(v),
        message: extract_message(v),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(result: Value) -> String {
        json!({ "jsonrpc": "2.0", "id": 3, "result": result }).to_string()
    }

    #[test]
    fn text_block_payload() {
        let body = env(
            json!({ "content": [{ "type": "text", "text": "{\"result\":{\"openTaskId\":\"t1\"}}" }] }),
        );
        let v = parse_response("send_personal_message", &body).unwrap();
        assert_eq!(v["result"]["openTaskId"], "t1");
        assert_eq!(v["success"], true);
    }

    #[test]
    fn structured_content_wins() {
        let body = env(
            json!({ "content": [{ "type": "text", "text": "hi" }], "structuredContent": { "a": 1 } }),
        );
        assert_eq!(parse_response("t", &body).unwrap()["a"], 1);
    }

    #[test]
    fn is_error_and_business_errors() {
        let body = env(json!({ "isError": true, "content": [{ "type": "text", "text": "boom" }] }));
        let e = parse_response("t", &body).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Business);
        assert!(e.message.contains("boom"));

        let body = env(
            json!({ "content": [{ "type": "text", "text": "{\"success\":false,\"errorCode\":\"X1\",\"errorMsg\":\"Request is repeated\"}" }] }),
        );
        let e = parse_response("t", &body).unwrap_err();
        assert_eq!(e.code.as_deref(), Some("X1"));
        assert!(e.message.contains("Request is repeated"));

        let body = env(
            json!({ "content": [{ "type": "text", "text": "{\"errorCode\":\"USER_TOKEN_ILLEGAL\"}" }] }),
        );
        assert_eq!(
            parse_response("t", &body).unwrap_err().kind,
            ErrorKind::Auth
        );

        let body = env(
            json!({ "content": [{ "type": "text", "text": "{\"data\":{\"success\":false,\"errorMsg\":\"deep\"}}" }] }),
        );
        assert!(parse_response("t", &body)
            .unwrap_err()
            .message
            .contains("deep"));

        let body =
            env(json!({ "content": [{ "type": "text", "text": "{\"code\":\"0\",\"x\":1}" }] }));
        assert!(parse_response("t", &body).is_ok());
    }

    #[test]
    fn rpc_and_sse() {
        let body =
            json!({ "jsonrpc": "2.0", "id": 3, "error": { "code": -32602, "message": "bad" } })
                .to_string();
        assert_eq!(
            parse_response("t", &body).unwrap_err().kind,
            ErrorKind::Validation
        );
        let sse = format!(
            "event: message\ndata: {}\n\n",
            env(json!({ "structuredContent": { "ok": 1 } }))
        );
        assert_eq!(parse_response("t", &sse).unwrap()["ok"], 1);
    }

    #[test]
    fn plain_text_payload() {
        let body = env(json!({ "content": [{ "type": "text", "text": "hello" }] }));
        assert_eq!(
            parse_response("t", &body).unwrap(),
            Value::String("hello".into())
        );
    }

    #[test]
    fn input_validation() {
        assert!(validate_tool_input("t", &json!({ "a": "x\ny\t" })).is_ok());
        assert!(validate_tool_input("t", &json!({ "a": ["\u{0007}"] })).is_err());
        assert!(validate_tool_input("t", &json!({ "a": "\u{202e}" })).is_err());
        assert_eq!(sanitize_text("a\r\nb\u{0}c"), "a\nbc");
    }

    #[test]
    fn trusted_hosts() {
        assert!(is_trusted("https://mcp-gw.dingtalk.com/server/x"));
        assert!(is_trusted("https://mcp.dingtalk.io/x"));
        assert!(!is_trusted("http://mcp-gw.dingtalk.com/server/x"));
        assert!(!is_trusted("https://evil.com/dingtalk.com"));
        assert!(!is_trusted("https://dingtalk.com.evil.com/"));
    }
}
