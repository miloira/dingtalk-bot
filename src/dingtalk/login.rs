//! 登录：浏览器授权（本机回调）和设备码两种方式。
//!
//! 移植自 dws `internal/auth/oauth_provider.go`、`device_flow.go`、`oauth_helpers.go`
//! （开源版的 MCP 托管模式：clientId 从 `/cli/clientId` 获取，换 token 不需要 client secret）。

use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::auth::{self, DataLock, TokenData};
use super::config;
use super::error::{DtError, DtResult};
use super::event::fetch_client_id;
use super::mcp;

/// 登录选项。
#[derive(Debug, Clone, Default)]
pub struct LoginOptions {
    /// 国际版（.io 域名）。
    pub intl: bool,
    /// 不自动打开浏览器，只打印链接。
    pub no_browser: bool,
    /// 指定组织 corpId（可选）。
    pub corp_id: Option<String>,
}

/// 用系统默认浏览器打开链接（不经过 cmd，避免 `&` 被解析）。
pub fn open_browser(url: &str) -> bool {
    #[cfg(windows)]
    let r = std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn();
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let r = std::process::Command::new("xdg-open").arg(url).spawn();
    r.is_ok()
}

fn trace_id() -> String {
    std::env::var("DINGTALK_TRACE_ID")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string())
}

/// 组织是否允许 CLI 访问（`GET {MCP}/cli/cliAuthEnabled`），不允许时返回原因。
pub async fn check_cli_access(
    http: &reqwest::Client,
    mcp_base: &str,
    access_token: &str,
) -> DtResult<()> {
    let mut last = DtError::network("检查组织 CLI 权限失败");
    for attempt in 0..3u64 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(attempt)).await;
        }
        let tid = trace_id();
        let mut req = http
            .get(format!("{mcp_base}/cli/cliAuthEnabled"))
            .header("x-user-access-token", access_token)
            .header("EagleEye-TraceId", &tid)
            .header("X-Dingtalk-Trace-Id", &tid);
        if let Ok(ch) = std::env::var("DWS_CHANNEL") {
            if !ch.trim().is_empty() {
                req = req.header("x-dws-channel", ch.trim());
            }
        }
        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                last = e.into();
                continue;
            }
        };
        let status = resp.status().as_u16();
        let text = resp.text().await.unwrap_or_default();
        if status >= 500 || status == 429 {
            last = DtError::api(format!("cliAuthEnabled: HTTP {status}")).with_status(status);
            continue;
        }
        let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        return cli_access_verdict(&v);
    }
    Err(last)
}

fn cli_access_verdict(v: &Value) -> DtResult<()> {
    let code = v
        .get("errorCode")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let msg = v
        .get("errorMsg")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let deny =
        |reason: &str| {
            Err(DtError::auth(format!(
            "当前组织未开放钉钉 CLI 访问（{reason}{}），请联系组织管理员在钉钉开放平台开启后重试",
            if msg.is_empty() { String::new() } else { format!("：{msg}") }
        ))
            .with_code(code))
        };
    match code {
        "CHANNEL_REQUIRED" => return deny("需要指定渠道"),
        "ENTERPRISE_NOT_AUTHORIZED" => return deny("企业未授权"),
        "NO_AUTH" => return deny("无权限"),
        _ => {}
    }
    let r = v.get("result");
    if v.get("success").and_then(Value::as_bool) != Some(true) || r.is_none_or(Value::is_null) {
        return deny("未知原因");
    }
    let r = r.unwrap();
    if r.get("cliAuthEnabled").and_then(Value::as_bool) == Some(true) {
        return Ok(());
    }
    match r.get("userScope").and_then(Value::as_str) {
        Some("forbidden") => deny("你的账号被禁止使用"),
        Some("specified") => deny("你不在允许名单中"),
        _ => deny("组织未开启"),
    }
}

/// 换到 token 后：校验组织权限、补全身份、写入 dws 的存储并设为当前。
async fn finish(
    cfg: &Path,
    http: &reqwest::Client,
    mcp_base: &str,
    mut t: TokenData,
    intl: bool,
) -> DtResult<TokenData> {
    check_cli_access(http, mcp_base, &t.access_token).await?;
    if intl {
        t.login_region = config::REGION_INTL.into();
    }
    if t.user_id.is_empty() || t.user_name.is_empty() || t.corp_name.is_empty() {
        if let Ok(p) = current_user_profile(cfg, &t).await {
            if t.user_id.is_empty() {
                t.user_id = p.0;
            }
            if t.user_name.is_empty() {
                t.user_name = p.1;
            }
            if t.corp_name.is_empty() {
                t.corp_name = p.2;
            }
        }
    }
    let cfg2 = cfg.to_path_buf();
    let t2 = t.clone();
    tokio::task::spawn_blocking(move || {
        let _lock = DataLock::acquire(&cfg2)?;
        auth::publish_login(&cfg2, &t2)
    })
    .await
    .map_err(|e| DtError::api(e.to_string()))??;
    Ok(t)
}

/// 用一个尚未保存的 token 直接调 `contact/get_current_user_profile`，返回 (userId, userName, corpName)。
async fn current_user_profile(cfg: &Path, t: &TokenData) -> DtResult<(String, String, String)> {
    let url = config::endpoint("contact", cfg, t.is_intl())
        .ok_or_else(|| DtError::api("contact 端点缺失"))?;
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| DtError::network(e.to_string()))?;
    let resp = http
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("X-Cli-Source", "dws-cli")
        .header("Authorization", format!("Bearer {}", t.access_token))
        .header("x-user-access-token", &t.access_token)
        .header("claw-type", mcp::claw_type())
        .json(&json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": { "name": "get_current_user_profile", "arguments": null } }))
        .send()
        .await?;
    let text = resp.text().await?;
    let v = mcp::parse_response("get_current_user_profile", &text)?;
    Ok(super::profile_from_response(&v, &t.corp_id))
}

/// 浏览器授权登录：本机起一个 127.0.0.1 回调，打开钉钉授权页，拿到 authCode 后换 token。
pub async fn login_browser(
    cfg: &Path,
    o: &LoginOptions,
    mut on_url: impl FnMut(&str),
) -> DtResult<TokenData> {
    let http = auth::auth_http();
    let mcp_base = config::mcp_base(cfg, o.intl);
    let client_id = fetch_client_id(&http, &mcp_base).await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| DtError::api(format!("无法监听本机回调端口: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| DtError::api(e.to_string()))?
        .port();
    let redirect = format!("http://127.0.0.1:{port}/callback");
    let mut u = url::Url::parse(&format!("{}/oauth2/auth", config::login_base(o.intl))).unwrap();
    {
        let mut q = u.query_pairs_mut();
        q.append_pair("client_id", &client_id);
        q.append_pair("prompt", "consent");
        q.append_pair("redirect_uri", &redirect);
        q.append_pair("response_type", "code");
        q.append_pair("scope", "openid corpid");
        if let Some(c) = o.corp_id.as_deref().filter(|c| !c.trim().is_empty()) {
            q.append_pair("corpId", c.trim());
        }
    }
    let auth_url = u.to_string();
    on_url(&auth_url);
    if !o.no_browser {
        open_browser(&auth_url);
    }
    let code = tokio::time::timeout(Duration::from_secs(300), wait_callback(listener))
        .await
        .map_err(|_| DtError::auth("等待浏览器授权超时（5 分钟）"))??;
    let t = auth::exchange_auth_code(&http, &mcp_base, &client_id, &code).await?;
    finish(cfg, &http, &mcp_base, t, o.intl).await
}

async fn wait_callback(listener: tokio::net::TcpListener) -> DtResult<String> {
    loop {
        let (mut sock, _) = listener
            .accept()
            .await
            .map_err(|e| DtError::api(format!("回调连接失败: {e}")))?;
        let mut buf = vec![0u8; 8192];
        let n = sock.read(&mut buf).await.unwrap_or(0);
        let req = String::from_utf8_lossy(&buf[..n]).to_string();
        let path = req
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("/")
            .to_string();
        let parsed = url::Url::parse(&format!("http://127.0.0.1{path}")).ok();
        let is_cb = parsed.as_ref().is_some_and(|u| u.path() == "/callback");
        let code = parsed.as_ref().and_then(|u| {
            u.query_pairs()
                .find(|(k, _)| k == "authCode" || k == "code")
                .map(|(_, v)| v.to_string())
        });
        let (status, body) = match (&code, is_cb) {
            (Some(_), true) => ("200 OK", "<h3>dingtalk-bot 登录成功，可以关闭这个页面。</h3>"),
            (None, true) => (
                "400 Bad Request",
                "<h3>授权失败：回调里没有 authCode。</h3>",
            ),
            _ => ("404 Not Found", "not found"),
        };
        let resp = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = sock.write_all(resp.as_bytes()).await;
        let _ = sock.shutdown().await;
        if let (Some(c), true) = (code, is_cb) {
            return Ok(c);
        }
    }
}

/// 设备码登录事件。
pub enum DeviceStep<'a> {
    /// 请在浏览器 / 钉钉里打开 `url` 并确认（`user_code` 为验证码）。
    Prompt { url: &'a str, user_code: &'a str },
}

/// 设备码登录（无浏览器环境）。
pub async fn login_device(
    cfg: &Path,
    o: &LoginOptions,
    mut on_step: impl FnMut(DeviceStep),
) -> DtResult<TokenData> {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .expect("reqwest");
    let mcp_base = config::mcp_base(cfg, o.intl);
    let login = config::login_base(o.intl);
    let client_id = fetch_client_id(&http, &mcp_base).await?;
    let resp = http
        .post(format!("{login}/oauth2/device/code.json"))
        .form(&[
            ("client_id", client_id.as_str()),
            ("scope", "openid corpid"),
        ])
        .send()
        .await?;
    let v: Value = serde_json::from_str(&resp.text().await?)
        .map_err(|_| DtError::api("设备码接口响应不是 JSON"))?;
    if v.get("success").and_then(Value::as_bool) != Some(true) {
        return Err(DtError::auth(format!(
            "申请设备码失败: {}",
            v.get("errorMsg")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
        )));
    }
    let r = &v["result"];
    let s = |k: &str| {
        r.get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let device_code = s("deviceCode");
    let user_code = s("userCode");
    let flow_id = s("flowId");
    let url = Some(s("verificationUriComplete"))
        .filter(|x| !x.is_empty())
        .unwrap_or_else(|| s("verificationUri"));
    let mut interval = r
        .get("interval")
        .and_then(Value::as_u64)
        .filter(|i| (1..=30).contains(i))
        .unwrap_or(2);
    let expires = r
        .get("expiresIn")
        .and_then(Value::as_u64)
        .filter(|e| *e > 0)
        .unwrap_or(900);
    on_step(DeviceStep::Prompt {
        url: &url,
        user_code: &user_code,
    });
    if !o.no_browser && !url.is_empty() {
        open_browser(&url);
    }
    let deadline = Instant::now() + Duration::from_secs(expires.min(600));
    loop {
        if Instant::now() >= deadline {
            return Err(DtError::auth("设备码已过期，请重新登录"));
        }
        tokio::time::sleep(Duration::from_secs(interval)).await;
        let code = if !flow_id.is_empty() {
            let r = http
                .get(format!("{mcp_base}/cli/oauth/device/poll"))
                .query(&[("flowId", flow_id.as_str())])
                .send()
                .await;
            let Ok(r) = r else { continue };
            let v: Value =
                serde_json::from_str(&r.text().await.unwrap_or_default()).unwrap_or(Value::Null);
            let d = match v.get("data") {
                Some(d)
                    if d.get("status")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty()) =>
                {
                    d
                }
                _ => &v["result"],
            };
            match d.get("status").and_then(Value::as_str).unwrap_or_default() {
                "APPROVED" => d
                    .get("authCode")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                "REJECTED" | "CANCELLED" => return Err(DtError::auth("用户拒绝了授权")),
                "EXPIRED" => return Err(DtError::auth("设备码已过期，请重新登录")),
                _ => None,
            }
        } else {
            let r = http
                .post(format!("{login}/oauth2/device/token.json"))
                .form(&[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("device_code", device_code.as_str()),
                    ("client_id", client_id.as_str()),
                ])
                .send()
                .await;
            let Ok(r) = r else { continue };
            let v: Value =
                serde_json::from_str(&r.text().await.unwrap_or_default()).unwrap_or(Value::Null);
            let res = &v["result"];
            match res.get("error").and_then(Value::as_str).unwrap_or_default() {
                "" => res
                    .get("authCode")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                "authorization_pending" => None,
                "slow_down" => {
                    interval = (interval + 5).min(30);
                    None
                }
                "access_denied" => return Err(DtError::auth("用户拒绝了授权")),
                "expired_token" => return Err(DtError::auth("设备码已过期，请重新登录")),
                other => return Err(DtError::auth(format!("设备码登录失败: {other}"))),
            }
        };
        if let Some(c) = code.filter(|c| !c.is_empty()) {
            let t = auth::exchange_auth_code(&http, &mcp_base, &client_id, &c).await?;
            return finish(cfg, &http, &mcp_base, t, o.intl).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdicts() {
        assert!(
            cli_access_verdict(&json!({"success":true,"result":{"cliAuthEnabled":true}})).is_ok()
        );
        let e = cli_access_verdict(
            &json!({"success":true,"result":{"cliAuthEnabled":false,"userScope":"forbidden"}}),
        )
        .unwrap_err();
        assert!(e.message.contains("禁止"));
        assert!(cli_access_verdict(&json!({"success":false,"errorCode":"NO_AUTH"})).is_err());
        assert!(cli_access_verdict(&Value::Null).is_err());
    }
}
