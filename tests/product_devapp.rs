//! `devapp` 产品移植的离线测试（快捷命令 + `dev app` 原子命令）：假 ToolCaller，不访问钉钉。
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::devapp::app::*;
use dingtalk_bot::products::devapp::shortcuts::*;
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
    dry_run: bool,
    respond: impl Fn(&str, &Value) -> Result<Value, DtError> + Send + Sync + 'static,
) -> (DingTalkBot, Calls) {
    let calls: Calls = Default::default();
    let b = DingTalkBot::with_caller(
        BotOptions {
            dry_run,
            ..Default::default()
        },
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
    bot_with(false, respond)
}

fn calls(c: &Calls) -> Vec<(String, String, Value)> {
    c.lock().unwrap().clone()
}

fn last(c: &Calls) -> (String, String, Value) {
    c.lock().unwrap().last().cloned().unwrap()
}

/// 一个“服务端”：按工具返回合理的成功响应。
fn server(tool: &str, a: &Value) -> Result<Value, DtError> {
    let app = a["unifiedAppId"].clone();
    Ok(match tool {
        "list_dev_app" => json!({ "success": true, "result": {
            "list": [ { "unifiedAppId": "other", "appName": "X", "clientId": "k", "extra": 1 } ],
            "hasMore": false } }),
        "get_dev_app" => json!({ "success": true, "result": {
            "unifiedAppId": app, "name": "Demo", "desc": "d", "appKey": "ak", "appStatus": "normal" } }),
        "create_dev_app" => json!({ "success": true, "result": { "unifiedAppId": "u-new" } }),
        "get_dev_app_credentials" => json!({ "success": true, "result": {
            "unifiedAppId": app, "clientId": "ck", "clientSecret": "cs" } }),
        "get_extension_webapp_config" => json!({ "success": true, "result": {
            "unifiedAppId": app, "homepageUrl": "https://h" } }),
        "list_dev_app_permissions" => json!({ "success": true, "result": {
            "permissions": [ { "permissionCode": "qyapi_a", "name": "A", "status": "AUTHED" } ],
            "hasMore": true, "nextCursor": "c2" } }),
        "list_dev_app_members" => json!({ "success": true, "result": { "members": [
            { "userId": "u1", "memberType": "DEVELOPER" }, { "userId": "u2", "memberType": "ADMIN" } ] } }),
        "get_extension_robot_config" => json!({ "success": true, "result": {
            "unifiedAppId": app, "name": "Bot", "mode": "STREAM", "addScope": true,
            "skills": ["s1", "s2"], "robotStatus": "online" } }),
        "list_dev_app_events" => json!({ "success": true, "content": { "items": [
            { "eventCode": "e1", "eventName": "E1" }, { "eventCode": "e2" } ], "hasMore": false } }),
        "create_dev_app_version" => json!({ "success": true, "result": { "versionId": "v1" } }),
        "get_dev_app_version_detail" | "get_dev_app_version_status" | "publish_dev_app_version" => {
            json!({ "success": true, "result": { "unifiedAppId": app, "versionId": a["versionId"], "version": "1.0.1", "desc": "d" } })
        }
        "list_dev_app_versions" => json!({ "success": true, "result": {
            "versions": [ { "id": "v1", "versionName": "1.0" } ], "hasMore": false } }),
        _ => json!({ "success": true }),
    })
}

#[tokio::test]
async fn list_projects_and_requires_pagination_evidence() {
    let (b, c) = bot(server);
    let r = b
        .devapp().list_apps(DevappListOptions {
            name: Some("Demo".into()),
            app_group_id: Some(3),
            page: DevappCursor {
                cursor: Some("c1".into()),
                page_size: Some(0),
            },
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        last(&c),
        (
            "devapp".into(),
            "list_dev_app".into(),
            json!({ "cursor": "c1", "pageSize": 20, "name": "Demo", "appGroupId": 3 })
        )
    );
    let d = r.data.unwrap();
    assert_eq!(
        d["apps"][0],
        json!({ "unifiedAppId": "other", "name": "X", "appKey": "k" })
    );
    assert_eq!(d["hasMore"], false);

    let (b, _) = bot(|_, _| Ok(json!({ "success": true, "list": [ { "unifiedAppId": "a" } ] })));
    let r = b.devapp().list_apps(Default::default()).await;
    assert_eq!(r.error_code.as_deref(), Some("missing_pagination"));
    let (b, _) =
        bot(|_, _| Ok(json!({ "success": true, "list": [ { "name": "a" } ], "hasMore": false })));
    assert_eq!(
        b.devapp().list_apps(Default::default())
            .await
            .error_code
            .as_deref(),
        Some("missing_item_id")
    );
    let (b, _) = bot(|_, _| Ok(json!({ "success": true, "errorCode": "E", "list": [] })));
    assert_eq!(
        b.devapp().list_apps(Default::default())
            .await
            .error_code
            .as_deref(),
        Some("conflicting_error")
    );
}

#[tokio::test]
async fn reads_check_identity() {
    let (b, c) = bot(server);
    assert!(b.devapp().get_app("u1").await.ok);
    assert_eq!(last(&c).2, json!({ "unifiedAppId": "u1" }));
    let r = b.devapp().get_app_credentials("u1").await;
    assert_eq!(r.data.unwrap()["clientSecret"], "cs");
    assert!(b.devapp().get_webapp("u1").await.ok);
    assert_eq!(last(&c).1, "get_extension_webapp_config");
    assert!(b.devapp().get_robot("u1").await.ok);
    assert_eq!(last(&c).1, "get_extension_robot_config");
    assert!(b.devapp().get_version("u1", "v9").await.ok);
    assert_eq!(
        last(&c),
        (
            "devapp".into(),
            "get_dev_app_version_detail".into(),
            json!({ "unifiedAppId": "u1", "versionId": "v9" })
        )
    );
    assert!(b.devapp().get_version_status("u1", "v9").await.ok);
    assert_eq!(last(&c).1, "get_dev_app_version_status");
    assert!(b.devapp().check_version_approval("u1", "v9").await.ok);
    assert_eq!(
        last(&c).2,
        json!({ "unifiedAppId": "u1", "versionId": "v9", "precheckOnly": true })
    );

    let (b, _) = bot(|_, _| Ok(json!({ "success": true, "result": { "unifiedAppId": "zzz" } })));
    assert_eq!(
        b.devapp().get_app("u1").await.error_code.as_deref(),
        Some("readback_id_mismatch")
    );
    let (b, _) = bot(|_, _| {
        Ok(json!({ "success": true, "result": { "unifiedAppId": "u1", "clientId": "c" } }))
    });
    assert_eq!(
        b.devapp().get_app_credentials("u1").await.error_code.as_deref(),
        Some("missing_client_secret")
    );
}

#[tokio::test]
async fn list_like_reads() {
    let (b, c) = bot(server);
    let r = b
        .devapp().list_app_permissions(DevappPermissionListOptions {
            unified_app_id: "u1".into(),
            scope_type: Some("app".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        last(&c).2,
        json!({ "unifiedAppId": "u1", "authStatus": "ALL", "scopeType": "APP", "pageSize": 20 })
    );
    let d = r.data.unwrap();
    assert_eq!(
        d["permissions"][0],
        json!({ "scopeValue": "qyapi_a", "scopeName": "A", "authStatus": "AUTHED" })
    );
    assert_eq!(d["nextCursor"], "c2");

    let r = b.devapp().list_app_members("u1", Some("u2")).await;
    assert_eq!(last(&c).1, "list_dev_app_members");
    assert_eq!(r.data.unwrap()["count"], 1);

    let r = b
        .devapp().list_app_events("u1", Some("e"), DevappCursor::default())
        .await;
    assert_eq!(
        last(&c).2,
        json!({ "unifiedAppId": "u1", "keyword": "e", "pageSize": 20 })
    );
    assert_eq!(r.data.unwrap()["events"][1], json!({ "eventCode": "e2" }));

    let r = b.devapp().list_versions("u1", DevappCursor::default()).await;
    assert_eq!(last(&c).1, "list_dev_app_versions");
    assert_eq!(
        r.data.unwrap()["versions"][0],
        json!({ "versionId": "v1", "version": "1.0" })
    );
}

#[tokio::test]
async fn create_update_status_verify_readback() {
    let (b, c) = bot(server);
    let r = b.devapp().create_app("Demo", Some("d"), None).await;
    assert!(r.ok, "{r:?}");
    let v = calls(&c);
    assert_eq!(v[0].1, "create_dev_app");
    assert_eq!(v[0].2, json!({ "name": "Demo", "desc": "d" }));
    assert_eq!(
        (v[1].1.as_str(), v[1].2.clone()),
        ("get_dev_app", json!({ "unifiedAppId": "u-new" }))
    );
    let d = r.data.unwrap();
    assert_eq!(
        (d["action"].clone(), d["verified"].clone()),
        (json!("create"), json!(true))
    );

    let r = b
        .devapp().update_app(DevappUpdateOptions {
            unified_app_id: "u1".into(),
            name: Some("Other".into()),
            ..Default::default()
        })
        .await;
    assert_eq!(r.error_code.as_deref(), Some("readback_field_mismatch"));
    assert_eq!(
        calls(&c)[2].2,
        json!({ "unifiedAppId": "u1", "name": "Other" })
    );
    assert!(!b.devapp().update_app(DevappUpdateOptions::default()).await.ok);

    assert!(b.devapp().enable_app("u1").await.ok);
    assert_eq!(calls(&c)[c.lock().unwrap().len() - 2].1, "enable_dev_app");
    let r = b.devapp().disable_app("u1").await;
    assert_eq!(r.error_code.as_deref(), Some("readback_field_mismatch"));
}

#[tokio::test]
async fn delete_reads_key_then_verifies_absence() {
    let (b, c) = bot(server);
    let r = b.devapp().delete_app("u1").await;
    assert!(r.ok, "{r:?}");
    let v = calls(&c);
    let tools: Vec<&str> = v.iter().map(|x| x.1.as_str()).collect();
    assert_eq!(tools, ["get_dev_app", "delete_dev_app", "list_dev_app"]);
    assert_eq!(v[2].2, json!({ "appKey": "ak", "pageSize": 20 }));
    assert_eq!(
        r.data.unwrap(),
        json!({ "action": "delete", "unifiedAppId": "u1", "verified": true })
    );

    let (b, c) = bot_with(true, server);
    let r = b.devapp().delete_app("u1").await;
    assert!(r.dry_run);
    assert!(calls(&c).is_empty());
}

#[tokio::test]
async fn webapp_robot_member_event_version_writes() {
    let (b, c) = bot(server);
    let r = b
        .devapp().configure_webapp(DevappWebappConfigOptions {
            unified_app_id: "u1".into(),
            homepage_url: Some("https://h".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        calls(&c)[0],
        (
            "devapp".into(),
            "set_extension_webapp_config".into(),
            json!({ "unifiedAppId": "u1", "homepageUrl": "https://h" })
        )
    );

    c.lock().unwrap().clear();
    let r = b
        .devapp().configure_robot(DevappRobotConfigOptions {
            unified_app_id: "u1".into(),
            mode: Some("stream".into()),
            skills: Some(vec!["s1".into(), "s2".into()]),
            add_scope: Some(true),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        calls(&c)[0].2,
        json!({ "unifiedAppId": "u1", "mode": "STREAM", "skills": ["s1", "s2"], "addScope": true })
    );
    assert!(
        !b.devapp().configure_robot(DevappRobotConfigOptions {
            unified_app_id: "u1".into(),
            ..Default::default()
        })
        .await
        .ok
    );

    let r = b.devapp().enable_robot("u1").await;
    assert!(r.ok, "{r:?}");
    assert_eq!(last(&c).1, "get_extension_robot_config");
    let r = b.devapp().disable_robot("u1").await;
    assert_eq!(r.error_code.as_deref(), Some("readback_status_mismatch"));

    c.lock().unwrap().clear();
    let r = b.devapp().add_app_members("u1", &["u1".into()], "DEVELOPER").await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        calls(&c)[0].2,
        json!({ "unifiedAppId": "u1", "userIds": ["u1"], "memberType": "DEVELOPER" })
    );
    let r = b
        .devapp().remove_app_members("u1", &["u9".into()], "DEVELOPER")
        .await;
    assert!(r.ok, "{r:?}");
    let r = b
        .devapp().remove_app_members("u1", &["u1".into()], "DEVELOPER")
        .await;
    assert_eq!(
        r.error_code.as_deref(),
        Some("member_remove_readback_present")
    );
    assert!(
        !b.devapp().add_app_members("u1", &["a".into(), "a".into()], "X")
            .await
            .ok
    );

    c.lock().unwrap().clear();
    let r = b.devapp().subscribe_app_events("u1", &["e2".into()]).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        calls(&c)[1].2,
        json!({ "unifiedAppId": "u1", "pageSize": 100 })
    );
    let r = b.devapp().subscribe_app_events("u1", &["e3".into()]).await;
    assert_eq!(
        r.error_code.as_deref(),
        Some("subscription_readback_missing")
    );

    c.lock().unwrap().clear();
    let r = b.devapp().create_version("u1", Some("1.0.1"), None).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        calls(&c)[1].2,
        json!({ "unifiedAppId": "u1", "versionId": "v1" })
    );
}

#[tokio::test]
async fn shortcut_writes_dry_run_preview() {
    let (b, c) = bot_with(true, server);
    let r = b.devapp().create_app("Demo", None, Some("m")).await;
    assert!(r.dry_run && r.ok);
    assert_eq!(r.tool.as_deref(), Some("devapp/create_dev_app"));
    assert_eq!(
        r.arguments.unwrap(),
        json!({ "name": "Demo", "iconMediaId": "m" })
    );
    assert!(calls(&c).is_empty());
}

#[tokio::test]
async fn atomic_dev_app_commands_map_args() {
    let (b, c) = bot_with(true, server);
    let r = b
        .devapp().list_apps_atomic(DevAppListOptions {
            name: Some(" Demo ".into()),
            creator: Some(" ".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    assert_eq!(
        last(&c),
        (
            "devapp".into(),
            "list_dev_app".into(),
            json!({ "name": "Demo", "pageSize": 20 })
        )
    );
    assert!(!b.devapp().get_app_atomic(None, Some(" ")).await.ok);
    b.devapp().get_app_atomic(None, Some("ak")).await;
    assert_eq!(last(&c).2, json!({ "appKey": "ak" }));
    b.devapp().get_app_credentials_atomic("u1").await;
    assert_eq!(last(&c).1, "get_dev_app_credentials");
    b.devapp().get_app_scope("u1").await;
    assert_eq!(last(&c).1, "get_dev_app_visible_scope");
    b.devapp().get_webapp_atomic("u1").await;
    assert_eq!(last(&c).1, "get_extension_webapp_config");
    b.devapp().list_app_permissions_atomic(DevAppPermissionListOptions {
        unified_app_id: "u1".into(),
        auth_status: Some("authed".into()),
        page: DevappCursor {
            cursor: None,
            page_size: Some(50),
        },
        ..Default::default()
    })
    .await;
    assert_eq!(
        last(&c).2,
        json!({ "unifiedAppId": "u1", "authStatus": "AUTHED", "pageSize": 50 })
    );
    b.devapp().list_app_members_atomic("u1").await;
    assert_eq!(last(&c).1, "list_dev_app_members");
    b.devapp().get_robot_creation_result("t1").await;
    assert_eq!(
        last(&c),
        (
            "devapp".into(),
            "query_robot_create_result".into(),
            json!({ "taskId": "t1" })
        )
    );
    b.devapp().get_robot_atomic("u1").await;
    assert_eq!(last(&c).1, "get_extension_robot_config");
    b.devapp().list_versions_atomic("u1", DevappCursor::default()).await;
    assert_eq!(last(&c).2, json!({ "unifiedAppId": "u1", "pageSize": 20 }));
    b.devapp().get_version_atomic("u1", "v1").await;
    assert_eq!(last(&c).1, "get_dev_app_version_detail");
    b.devapp().check_version_approval_atomic("u1", "v1").await;
    assert_eq!(
        last(&c).2,
        json!({ "unifiedAppId": "u1", "versionId": "v1", "precheckOnly": true })
    );
    b.devapp().get_version_status_atomic("u1", "v1").await;
    assert_eq!(last(&c).1, "get_dev_app_version_status");
    b.devapp().list_app_events_atomic("u1", None, DevappCursor::default())
        .await;
    assert_eq!(last(&c).1, "list_dev_app_events");
    let reads = calls(&c).len();

    // 写操作在 dry_run 下只返回参数
    let w = |r: ApiResult| (r.tool.unwrap(), r.arguments.unwrap());
    assert_eq!(
        w(b.devapp().create_app_atomic("N", Some(" "), None).await),
        ("devapp/create_dev_app".into(), json!({ "name": "N" }))
    );
    assert_eq!(
        w(b.devapp().update_app_atomic("u1", Some("N2"), None, None).await).1,
        json!({ "unifiedAppId": "u1", "name": "N2" })
    );
    assert!(!b.devapp().update_app_atomic("u1", None, None, None).await.ok);
    assert_eq!(
        w(b.devapp().delete_app_atomic("u1", None).await).0,
        "devapp/delete_dev_app"
    );
    assert_eq!(w(b.devapp().enable_app_atomic("u1").await).0, "devapp/enable_dev_app");
    assert_eq!(w(b.devapp().disable_app_atomic("u1").await).0, "devapp/disable_dev_app");
    assert_eq!(
        w(b.devapp().set_app_scope(DevAppScopeSetOptions {
            unified_app_id: "u1".into(),
            dept_visible_scopes: Some("[1, \"2\"]".into()),
            is_hidden: Some(false),
            ..Default::default()
        })
        .await),
        (
            "devapp/update_dev_app_visible_scope".into(),
            json!({ "unifiedAppId": "u1", "deptVisibleScopes": ["1", "2"], "isHidden": false })
        )
    );
    assert!(
        !b.devapp().set_app_scope(DevAppScopeSetOptions {
            unified_app_id: "u1".into(),
            user_visible_scopes: Some(",".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    assert_eq!(
        w(
            b.devapp().configure_webapp_atomic("u1", None, None, Some("https://pc"), None)
                .await
        )
        .1,
        json!({ "unifiedAppId": "u1", "pcHomepageUrl": "https://pc" })
    );
    assert_eq!(
        w(b.devapp().add_app_permission("u1", "a,b;c").await),
        (
            "devapp/apply_dev_app_permissions".into(),
            json!({ "unifiedAppId": "u1", "scopeValues": ["a", "b", "c"] })
        )
    );
    assert_eq!(
        w(b.devapp().remove_app_permission("u1", "a").await).0,
        "devapp/remove_dev_app_permissions"
    );
    assert_eq!(
        w(b.devapp().add_app_members_atomic("u1", "u1,u2", "DEVELOPER").await).1,
        json!({ "unifiedAppId": "u1", "userIds": ["u1", "u2"], "memberType": "DEVELOPER" })
    );
    assert!(!b.devapp().add_app_members_atomic("u1", ",", "DEVELOPER").await.ok);
    assert_eq!(
        w(b.devapp().remove_app_members_atomic("u1", "u1", "DEVELOPER").await).0,
        "devapp/remove_dev_app_members"
    );
    assert_eq!(
        w(b.devapp().configure_app_security(DevAppSecurityConfigOptions {
            unified_app_id: "u1".into(),
            ip_whitelist: Some("1.1.1.1;2.2.2.2".into()),
            ..Default::default()
        })
        .await),
        (
            "devapp/update_dev_app_security_config".into(),
            json!({ "unifiedAppId": "u1", "ipWhitelist": ["1.1.1.1", "2.2.2.2"] })
        )
    );
    assert_eq!(
        w(b.devapp().submit_robot_creation(DevAppRobotSubmitOptions {
            name: "A".into(),
            robot_name: "B".into(),
            desc: "C".into(),
            ..Default::default()
        })
        .await),
        (
            "devapp/submit_robot_create_task".into(),
            json!({ "name": "A", "robotName": "B", "desc": "C", "iconMediaId": "", "previewMediaId": "" })
        )
    );
    assert_eq!(
        w(b.devapp().configure_robot_atomic(DevAppRobotConfigOptions {
            unified_app_id: "u1".into(),
            mode: Some("https".into()),
            skills: Some("a,b".into()),
            i18n_name: Some("{\"en_US\":\"Bot\"}".into()),
            ..Default::default()
        })
        .await)
        .1,
        json!({ "unifiedAppId": "u1", "mode": "HTTPS", "skills": ["a", "b"], "i18nName": { "en_US": "Bot" } })
    );
    assert!(
        !b.devapp().configure_robot_atomic(DevAppRobotConfigOptions {
            unified_app_id: "u1".into(),
            i18n_name: Some("[]".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    assert_eq!(
        w(b.devapp().enable_robot_atomic("u1").await).0,
        "devapp/enable_dev_app_robot"
    );
    assert_eq!(
        w(b.devapp().disable_robot_atomic("u1").await).0,
        "devapp/disable_dev_app_robot"
    );
    assert_eq!(
        w(b.devapp().create_version_atomic("u1", None, Some("d")).await).1,
        json!({ "unifiedAppId": "u1", "desc": "d" })
    );
    assert_eq!(
        w(b.devapp().publish_version(DevAppVersionPublishOptions {
            unified_app_id: "u1".into(),
            version_id: "v1".into(),
            confirmed_sensitive: Some(true),
            ..Default::default()
        })
        .await),
        (
            "devapp/publish_dev_app_version".into(),
            json!({ "unifiedAppId": "u1", "versionId": "v1", "confirmedSensitive": true, "precheckOnly": false })
        )
    );
    assert_eq!(
        w(b.devapp().subscribe_app_events_atomic("u1", "[\"e1\"]").await).1,
        json!({ "unifiedAppId": "u1", "eventCodes": ["e1"] })
    );
    assert_eq!(
        w(b.devapp().unsubscribe_app_events("u1", "e1").await).0,
        "devapp/unsubscribe_dev_app_events"
    );
    assert_eq!(calls(&c).len(), reads);
}

#[tokio::test]
async fn atomic_delete_requires_matching_confirm_name() {
    let (b, c) = bot(server);
    assert!(!b.devapp().delete_app_atomic("u1", None).await.ok);
    let r = b.devapp().delete_app_atomic("u1", Some("Wrong")).await;
    assert!(!r.ok);
    assert!(r.error.unwrap().contains("名称不匹配"));
    let r = b.devapp().delete_app_atomic("u1", Some("Demo")).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        last(&c),
        (
            "devapp".into(),
            "delete_dev_app".into(),
            json!({ "unifiedAppId": "u1" })
        )
    );
}

mod dev_subcommands {
    use super::*;
    use dingtalk_bot::products::devapp::event::*;
    use dingtalk_bot::products::devapp::liteapp::*;
    use dingtalk_bot::products::devapp::mcp::*;

    fn bot_in(dir: &std::path::Path, dry_run: bool) -> (DingTalkBot, Calls) {
        let calls: Calls = Default::default();
        let b = DingTalkBot::with_caller(
            BotOptions {
                dry_run,
                cwd: dir.to_path_buf(),
                ..Default::default()
            },
            Arc::new(Mock {
                calls: calls.clone(),
                respond: Box::new(|t, _| {
                    Ok(match t {
                        "debug_event_definition" => json!({ "success": true, "result": {
                            "debugPassed": true, "testedRevision": 3,
                            "stages": { "appAuthenticated": true, "eventAccepted": true,
                                        "subscriptionMatched": true, "consumerReceived": true } } }),
                        _ => json!({ "success": true }),
                    })
                }),
            }),
        );
        (b, calls)
    }

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("dingbot_devapp_{name}_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[tokio::test]
    async fn liteapp_commands() {
        let d = tmp("lite");
        let (b, c) = bot_in(&d, true);
        let r = b
            .devapp().create_liteapp(LiteappCreateOptions {
                name: " A ".into(),
                homepage_url: "https://h".into(),
                desc: "d".into(),
                ..Default::default()
            })
            .await;
        assert_eq!(r.tool.as_deref(), Some("devapp/create_lite_app"));
        assert_eq!(
            r.arguments.unwrap(),
            json!({ "name": "A", "homepageUrl": "https://h", "desc": "d" })
        );
        assert!(!b.devapp().create_liteapp(Default::default()).await.ok);
        let r = b
            .devapp().update_liteapp(LiteappUpdateOptions {
                unified_app_id: "u1".into(),
                redirect_uris: Some("https://a, https://b".into()),
                ..Default::default()
            })
            .await;
        assert_eq!(
            r.arguments.unwrap(),
            json!({ "unifiedAppId": "u1", "redirectUris": ["https://a", "https://b"] })
        );
        assert!(
            !b.devapp().update_liteapp(LiteappUpdateOptions {
                unified_app_id: "u1".into(),
                name: Some(" ".into()),
                ..Default::default()
            })
            .await
            .ok
        );
        assert_eq!(
            b.devapp().delete_liteapp("u1").await.tool.as_deref(),
            Some("devapp/delete_lite_app")
        );
        b.devapp().list_liteapps(None, Some(5)).await;
        assert_eq!(
            last(&c),
            (
                "devapp".into(),
                "list_lite_apps".into(),
                json!({ "pageSize": 20, "offset": 5 })
            )
        );
        assert!(!b.devapp().list_liteapps(Some(51), None).await.ok);
        b.devapp().get_liteapp("u1").await;
        assert_eq!(last(&c).1, "get_lite_app_detail");
        b.devapp().get_liteapp_credential("u1").await;
        assert_eq!(
            last(&c),
            (
                "devapp".into(),
                "get_lite_app_credentials".into(),
                json!({ "unifiedAppId": "u1" })
            )
        );
    }

    #[tokio::test]
    async fn event_definition_commands() {
        let d = tmp("event");
        let def = json!({
            "eventKey": "app_user_hr_employee_joined", "name": "入职",
            "payloadSchema": { "type": "object", "properties": {
                "staffId": { "type": "string", "format": "staff_id", "description": "员工 staffId" } },
                "required": ["staffId"] },
            "samplePayload": { "staffId": "s1" }
        });
        std::fs::write(d.join("def.json"), def.to_string()).unwrap();
        std::fs::write(d.join("bad.json"), json!({ "eventKey": "bad", "name": "x", "status": "ONLINE",
            "payloadSchema": { "type": "object", "properties": { "a": { "type": "string", "description": "a" } } },
            "samplePayload": { "a": 1 } }).to_string()).unwrap();
        let (b, c) = bot_in(&d, false);

        b.devapp().list_event_definitions(DevEventListOptions {
            unified_app_id: "u1".into(),
            status: Some("DRAFT".into()),
            ..Default::default()
        })
        .await;
        assert_eq!(
            last(&c),
            (
                "devapp".into(),
                "list_event_definitions".into(),
                json!({ "unifiedAppId": "u1", "status": "DRAFT", "pageSize": 20 })
            )
        );
        b.devapp().get_event_definition("u1", "k", Some("draft")).await;
        assert_eq!(
            last(&c).2,
            json!({ "unifiedAppId": "u1", "eventKey": "k", "view": "draft" })
        );
        let r = b.devapp().create_event_definition("u1", "def.json").await;
        assert!(r.ok, "{r:?}");
        let (_, t, a) = last(&c);
        assert_eq!(t, "create_event_definition");
        assert_eq!(a["eventKey"], "app_user_hr_employee_joined");
        assert!(a["payloadSchema"].is_string());
        assert!(!b.devapp().create_event_definition("u1", "bad.json").await.ok);
        assert!(
            !b.devapp().update_event_definition("u1", "app_user_other_x_y", "def.json", 2)
                .await
                .ok
        );
        assert!(
            !b.devapp().update_event_definition("u1", "app_user_hr_employee_joined", "def.json", 0)
                .await
                .ok
        );
        b.devapp().update_event_definition("u1", "app_user_hr_employee_joined", "def.json", 2)
            .await;
        assert_eq!(last(&c).2["expectedConfigRevision"], 2);
        b.devapp().validate_event_definition("u1", "k").await;
        assert_eq!(last(&c).1, "validate_event_definition");
        let r = b
            .devapp().debug_event_definition(DevEventDebugOptions {
                unified_app_id: "u1".into(),
                event_key: "app_user_hr_employee_joined".into(),
                expected_revision: 3,
                timeout: Some("2m".into()),
                payload_file: Some("def.json".into()),
            })
            .await;
        assert!(r.ok, "{r:?}");
        assert_eq!(last(&c).2["timeout"], "2m");
        assert!(r.data.unwrap()["nextCommand"]
            .as_str()
            .unwrap()
            .contains("--expected-revision 3"));
        assert!(
            !b.devapp().debug_event_definition(DevEventDebugOptions {
                unified_app_id: "u1".into(),
                event_key: "k".into(),
                expected_revision: 1,
                timeout: Some("10m".into()),
                ..Default::default()
            })
            .await
            .ok
        );
        b.devapp().publish_event_definition("u1", "k", 3).await;
        assert_eq!(
            last(&c),
            (
                "devapp".into(),
                "publish_event_definition".into(),
                json!({ "unifiedAppId": "u1", "eventKey": "k", "expectedConfigRevision": 3 })
            )
        );
        b.devapp().offline_event_definition("u1", "k", 3).await;
        assert_eq!(last(&c).1, "remove_event_definition");

        let n = c.lock().unwrap().len();
        let r = b.devapp().lint_event_definition("def.json");
        assert_eq!(r.data.unwrap(), json!({ "valid": true, "issues": [] }));
        let r = b.devapp().lint_event_definition("bad.json");
        let issues = r.data.unwrap()["issues"].clone();
        let text = issues.to_string();
        assert!(
            text.contains("status")
                && text.contains("不符合命名规则")
                && text.contains("samplePayload 不符"),
            "{text}"
        );
        assert_eq!(c.lock().unwrap().len(), n);
    }

    #[tokio::test]
    async fn mcp_commands() {
        let d = tmp("mcp");
        std::fs::write(d.join("cred.json"), "{\"k\":\"v\"}").unwrap();
        let (b, c) = bot_in(&d, false);
        b.devapp().get_mcp_url(7, None).await;
        assert_eq!(
            last(&c),
            (
                "mcpdev".into(),
                "mcp_server_url_get".into(),
                json!({ "mcpId": 7, "source": "MARKET" })
            )
        );
        assert!(!b.devapp().get_mcp_url(7, Some("x")).await.ok);
        b.devapp().list_mcp_services(Some("k"), None, Some(0), Some(10))
            .await;
        assert_eq!(last(&c).2, json!({ "pageSize": 10, "keyword": "k" }));
        b.devapp().get_mcp_service(7).await;
        assert_eq!(last(&c).1, "mcp_service_get");
        b.devapp().create_mcp_service("n", "d", None, None, Some("My-Svc"))
            .await;
        assert_eq!(
            last(&c).2,
            json!({ "name": "n", "description": "d", "serverName": "my-svc" })
        );
        assert!(
            !b.devapp().create_mcp_service("n", "d", None, None, Some("a--b"))
                .await
                .ok
        );
        assert!(
            !b.devapp().update_mcp_service(7, None, None, None, None, None)
                .await
                .ok
        );
        b.devapp().update_mcp_service(7, None, None, Some("https://i"), None, None)
            .await;
        assert_eq!(last(&c).2, json!({ "mcpId": 7, "icon_url": "https://i" }));
        b.devapp().delete_mcp_service(7).await;
        assert_eq!(last(&c).1, "mcp_service_delete");
        b.devapp().list_mcp_tools(7, None, None, None).await;
        assert_eq!(last(&c).1, "mcp_tool_list");
        b.devapp().get_mcp_tool(7, "G-ACT-1", Some("v1")).await;
        assert_eq!(
            last(&c).2,
            json!({ "mcpId": 7, "toolId": "G-ACT-1", "versionId": "v1" })
        );

        let upsert = McpToolUpsertOptions {
            mcp_id: 7,
            name: "lookup_word".into(),
            http_info: "{\"method\":\"GET\",\"url\":\"https://x\"}".into(),
            api_outputs: Some("{\"body\":[]}".into()),
            tool_inputs: Some("[{\"key\":\"q\",\"type\":\"string\",\"description\":\"查询词\"}]".into()),
            tool_outputs: Some("[]".into()),
            output_mappings: Some("[{\"target\":\"$\",\"type\":\"reference\",\"source\":\"$.node_service_activator.Body\"}]".into()),
            timeout: Some(30),
            ..Default::default()
        };
        let r = b.devapp().create_mcp_tool(upsert.clone()).await;
        assert!(r.ok, "{r:?}");
        let (p, t, a) = last(&c);
        assert_eq!((p.as_str(), t.as_str()), ("mcpdev", "mcp_tool_create_http"));
        assert_eq!(a["httpInfo"]["method"], "GET");
        assert_eq!(a["timeout"], 30);
        assert!(
            !b.devapp().create_mcp_tool(McpToolUpsertOptions {
                name: "word".into(),
                ..upsert.clone()
            })
            .await
            .ok
        );
        assert!(
            !b.devapp().create_mcp_tool(McpToolUpsertOptions {
                output_mappings: None,
                ..upsert.clone()
            })
            .await
            .ok
        );
        assert!(
            !b.devapp().create_mcp_tool(McpToolUpsertOptions {
                tool_inputs: Some("[{\"key\":\"q\",\"type\":\"string\"}]".into()),
                ..upsert.clone()
            })
            .await
            .ok
        );
        assert!(!b.devapp().update_mcp_tool(upsert.clone()).await.ok);
        b.devapp().update_mcp_tool(McpToolUpsertOptions {
            tool_id: Some("G-ACT-1".into()),
            ..upsert
        })
        .await;
        assert_eq!(last(&c).1, "mcp_tool_update_http");
        assert!(
            !b.devapp().debug_mcp_tool(McpToolDebugOptions {
                mcp_id: 7,
                tool_id: "G-ACT-1".into(),
                value: "{}".into(),
                ..Default::default()
            })
            .await
            .ok
        );
        b.devapp().debug_mcp_tool(McpToolDebugOptions {
            mcp_id: 7,
            tool_id: "G-ACT-1".into(),
            value: "{\"q\":1}".into(),
            credential_id: Some(9),
            ..Default::default()
        })
        .await;
        assert_eq!(
            last(&c).2,
            json!({ "mcpId": 7, "toolId": "G-ACT-1", "value": { "q": 1 }, "credentialId": 9 })
        );
        b.devapp().publish_mcp_tool(7, "G-ACT-1").await;
        assert_eq!(last(&c).1, "mcp_tool_publish");
        b.devapp().delete_mcp_tool(7, "G-ACT-1").await;
        assert_eq!(last(&c).1, "mcp_tool_delete");
        b.devapp().list_mcp_tool_versions(7, "G-ACT-1", Some(1), None).await;
        assert_eq!(
            last(&c).2,
            json!({ "mcpId": 7, "toolId": "G-ACT-1", "cursor": 1 })
        );
        let r = b
            .devapp().create_hsf_mcp_tool(McpHsfToolOptions {
                mcp_id: 7,
                name: Some("query_user".into()),
                hsf_info: Some("{\"interfaceName\":\"a.B\",\"methodName\":\"m\"}".into()),
                tool_inputs: Some("[]".into()),
                input_mappings: Some("[]".into()),
                tool_outputs: Some("[]".into()),
                output_mappings: Some("[]".into()),
                ..Default::default()
            })
            .await;
        assert!(r.ok, "{r:?}");
        assert_eq!(last(&c).1, "mcp_tool_create_hsf");
        assert!(
            !b.devapp().update_hsf_mcp_tool(McpHsfToolOptions {
                mcp_id: 7,
                tool_id: Some("G".into()),
                ..Default::default()
            })
            .await
            .ok
        );
        b.devapp().update_hsf_mcp_tool(McpHsfToolOptions {
            mcp_id: 7,
            tool_id: Some("G".into()),
            title: Some("T".into()),
            ..Default::default()
        })
        .await;
        assert_eq!(
            last(&c).2,
            json!({ "mcpId": 7, "toolId": "G", "title": "T" })
        );
        b.devapp().list_hsf_methods("a.B", None).await;
        assert_eq!(
            last(&c),
            (
                "mcpdev".into(),
                "mcp_hsf_method_list".into(),
                json!({ "interfaceName": "a.B" })
            )
        );
        b.devapp().get_mcp_auth(7).await;
        assert_eq!(last(&c).1, "mcp_auth_config_get");
        assert!(
            !b.devapp().save_mcp_auth(McpAuthSaveOptions {
                mcp_id: 7,
                auth_type: "OAUTH".into(),
                ..Default::default()
            })
            .await
            .ok
        );
        b.devapp().save_mcp_auth(McpAuthSaveOptions {
            mcp_id: 7,
            auth_type: "basic".into(),
            basic_auth_config: Some("{\"u\":1}".into()),
            ..Default::default()
        })
        .await;
        assert_eq!(
            last(&c).2,
            json!({ "mcpId": 7, "authType": "BASIC", "basicAuthConfig": { "u": 1 } })
        );
        b.devapp().list_mcp_credentials(7, None, Some(20)).await;
        assert_eq!(last(&c).1, "mcp_credential_list");
        b.devapp().get_mcp_credential(7, 9).await;
        assert_eq!(last(&c).2, json!({ "mcpId": 7, "credentialId": 9 }));
        b.devapp().save_mcp_credential(McpCredentialSaveOptions {
            mcp_id: 7,
            name: "c".into(),
            content_file: Some("cred.json".into()),
            ..Default::default()
        })
        .await;
        assert_eq!(
            last(&c).2,
            json!({ "mcpId": 7, "name": "c", "content": { "k": "v" } })
        );
        b.devapp().debug_mcp_credential(7, 9).await;
        assert_eq!(last(&c).1, "mcp_credential_debug");
        b.devapp().bind_mcp_credential(7, 9).await;
        assert_eq!(last(&c).1, "mcp_credential_bind");
        b.devapp().unbind_mcp_credential(7).await;
        assert_eq!(last(&c).2, json!({ "mcpId": 7 }));
        b.devapp().delete_mcp_credential(7, 9).await;
        assert_eq!(last(&c).1, "mcp_credential_delete");
        b.devapp().list_mcp_members(7).await;
        assert_eq!(last(&c).1, "mcp_member_list");
        b.devapp().add_mcp_member(7, "s1;s2").await;
        assert_eq!(
            last(&c).2,
            json!({ "mcpId": 7, "memberUserIds": ["s1", "s2"] })
        );
        b.devapp().remove_mcp_member(7, "s1").await;
        assert_eq!(last(&c).1, "mcp_member_remove");
        assert!(!b.devapp().add_mcp_member(7, ",").await.ok);
    }
}
