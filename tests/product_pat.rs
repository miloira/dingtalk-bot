//! `pat` 产品（行为授权）移植的离线测试：假 ToolCaller，不访问钉钉；浏览器策略写到临时目录。
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::pat::*;
use dingtalk_bot::*;
use serde_json::{json, Value};

type Calls = Arc<Mutex<Vec<(String, String, Value)>>>;
type Respond = Box<dyn Fn(&str, &Value) -> Result<Value, DtError> + Send + Sync>;

struct Mock {
    calls: Calls,
    respond: Respond,
}

impl ToolCaller for Mock {
    fn call(&self, product: &str, tool: &str, args: Value) -> ToolFuture {
        self.calls
            .lock()
            .unwrap()
            .push((product.into(), tool.into(), args.clone()));
        let r = (self.respond)(tool, &args);
        Box::pin(async move { r })
    }
}

fn bot_with(
    opts: BotOptions,
    respond: impl Fn(&str, &Value) -> Result<Value, DtError> + Send + Sync + 'static,
) -> (DingTalkBot, Calls) {
    let calls: Calls = Default::default();
    let b = DingTalkBot::with_caller(
        opts,
        Arc::new(Mock {
            calls: calls.clone(),
            respond: Box::new(respond),
        }),
    );
    (b, calls)
}

fn bot(
    respond: impl Fn(&str, &Value) -> Result<Value, DtError> + Send + Sync + 'static,
) -> (DingTalkBot, Calls) {
    bot_with(BotOptions::default(), respond)
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("dingtalk-bot-pat-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[tokio::test]
async fn browser_policy_writes_and_verifies() {
    let dir = temp_dir("policy");
    let (b, c) = bot_with(
        BotOptions {
            config_dir: Some(dir.clone()),
            ..Default::default()
        },
        |_, _| Ok(json!({})),
    );
    let r = b.pat().set_browser_policy(false, None).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        r.data.unwrap(),
        json!({ "scope": "default", "openBrowser": false, "executed": true, "verified": true })
    );
    let r = b.pat().set_browser_policy(true, Some(" agent_1 ")).await;
    assert_eq!(
        r.data.unwrap(),
        json!({ "scope": "agent", "openBrowser": true, "executed": true, "verified": true })
    );
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("pat_policy.json")).unwrap())
            .unwrap();
    assert_eq!(
        saved,
        json!({ "default": { "openBrowser": false }, "agents": { "agent_1": { "openBrowser": true } } })
    );
    assert!(!b.pat().set_browser_policy(true, Some("bad code!")).await.ok);
    assert!(c.lock().unwrap().is_empty(), "只写本地文件，不调用 MCP");

    let dir2 = temp_dir("policy-dry");
    let (b, _) = bot_with(
        BotOptions {
            config_dir: Some(dir2.clone()),
            dry_run: true,
            ..Default::default()
        },
        |_, _| Ok(json!({})),
    );
    let r = b.pat().set_browser_policy(true, None).await;
    assert!(r.ok && r.dry_run);
    assert_eq!(r.data.unwrap()["executed"], false);
    assert!(!dir2.join("pat_policy.json").exists());
}

#[tokio::test]
async fn chmod_direct_scopes_with_fallbacks() {
    let (b, c) = bot(|_, _| Ok(json!({ "success": true, "data": { "grantedScopes": ["a.b:c"] } })));
    let r = b
        .pat().grant_scopes(PatChmodOptions {
            scopes: vec!["aitable.record:query".into()],
            grant_type: Some("once".into()),
            agent_code: Some("A1".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let v = c.lock().unwrap().clone();
    assert_eq!(
        (v[0].0.as_str(), v[0].1.as_str()),
        ("pat", "pat.batch_grant")
    );
    assert_eq!(
        v[0].2,
        json!({ "scopes": ["aitable.record:query"], "grantType": "once", "agentCode": "A1" })
    );

    // 批量不支持 → pat.grant；pat.grant 未注册 → 旧中文工具，参数键改为 scope
    let (b, c) = bot(|tool, _| match tool {
        "pat.batch_grant" => {
            Err(DtError::api("batch unsupported").with_code("PAT_BATCH_AUTH_UNSUPPORTED"))
        }
        "pat.grant" => Err(DtError::api("tool not found")),
        _ => Ok(json!({ "success": true })),
    });
    let r = b
        .pat().grant_scopes(PatChmodOptions {
            scopes: vec!["chat.message:list".into()],
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let v = c.lock().unwrap().clone();
    let tools: Vec<&str> = v.iter().map(|x| x.1.as_str()).collect();
    assert_eq!(tools, ["pat.batch_grant", "pat.grant", "个人授权"]);
    assert_eq!(
        v[2].2,
        json!({ "scope": ["chat.message:list"], "grantType": "permanent" })
    );
    assert_eq!(r.tool.as_deref(), Some("pat/个人授权"));
}

#[tokio::test]
async fn chmod_plan_and_validation() {
    let (b, c) = bot(|tool, _| {
        Ok(match tool {
            "pat.batch_plan" => {
                json!({ "success": true, "data": { "selectedScopes": ["calendar.event:get"], "skippedScopes": [] } })
            }
            _ => json!({ "success": true, "data": {} }),
        })
    });
    let r = b
        .pat().grant_scopes(PatChmodOptions {
            products: vec!["calendar,aitable".into(), "calendar".into()],
            grant_type: Some("permanent".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let v = c.lock().unwrap().clone();
    assert_eq!(v[0].1, "pat.batch_plan");
    assert_eq!(
        v[0].2,
        json!({ "scopes": [], "productCodes": ["calendar", "aitable"], "recommend": false, "grantType": "permanent", "dryRun": true })
    );
    assert_eq!(v[1].1, "pat.batch_grant");
    assert_eq!(
        v[1].2,
        json!({ "scopes": ["calendar.event:get"], "grantType": "permanent" })
    );

    // dry_run：只做计划，不授权
    let (b, c) = bot_with(
        BotOptions {
            dry_run: true,
            ..Default::default()
        },
        |_, _| Ok(json!({ "success": true, "data": { "selectedScopes": ["x"] } })),
    );
    let r = b
        .pat().grant_scopes(PatChmodOptions {
            recommend: true,
            ..Default::default()
        })
        .await;
    assert!(r.ok && r.dry_run);
    assert_eq!(c.lock().unwrap().len(), 1);
    let r = b
        .pat().grant_scopes(PatChmodOptions {
            scopes: vec!["a.b:c".into()],
            ..Default::default()
        })
        .await;
    assert!(r.dry_run);
    assert_eq!(r.arguments.unwrap()["scopes"], json!(["a.b:c"]));
    assert_eq!(c.lock().unwrap().len(), 1);

    let (b, c) = bot(|_, _| Ok(json!({ "success": true, "agentCode": "OTHER" })));
    assert!(!b.pat().grant_scopes(PatChmodOptions::default()).await.ok);
    assert!(
        !b.pat().grant_scopes(PatChmodOptions {
            scopes: vec!["a".into()],
            grant_type: Some("forever".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(
        !b.pat().grant_scopes(PatChmodOptions {
            scopes: vec!["a".into()],
            agent_code: Some("bad code".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(c.lock().unwrap().is_empty());
    let r = b
        .pat().grant_scopes(PatChmodOptions {
            scopes: vec!["a".into()],
            agent_code: Some("MINE".into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok, "服务端返回的 agentCode 不一致必须报错");
}
