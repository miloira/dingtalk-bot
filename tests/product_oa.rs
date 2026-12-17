//! `oa` 产品（审批）移植的离线测试：假 ToolCaller，断言实际发出的 product / tool / 参数，不访问钉钉。
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::oa::*;
use dingtalk_bot::*;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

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

fn tmpdir() -> PathBuf {
    let d = std::env::temp_dir().join(format!("dingtalk-bot-oa-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn bot_in(
    cwd: PathBuf,
    dry_run: bool,
    respond: impl Fn(&str, &Value) -> Result<Value, DtError> + Send + Sync + 'static,
) -> (DingTalkBot, Calls) {
    let calls: Calls = Default::default();
    let b = DingTalkBot::with_caller(
        BotOptions {
            dry_run,
            cwd,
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
    bot_in(std::env::temp_dir(), false, respond)
}

fn ok() -> (DingTalkBot, Calls) {
    bot(|_, _| Ok(json!({ "success": true, "result": {} })))
}

fn only(c: &Calls) -> (String, String, Value) {
    let v = c.lock().unwrap();
    assert_eq!(v.len(), 1, "calls: {v:?}");
    v[0].clone()
}

fn tools(c: &Calls) -> Vec<String> {
    c.lock().unwrap().iter().map(|x| x.1.clone()).collect()
}

fn instances(has_more: Option<bool>) -> Value {
    let mut r = json!({ "values": [
        { "processInstanceId": "p1", "title": "报销单", "status": "RUNNING", "businessId": 2026001,
          "originatorName": "张三", "processCreateTime": 1700000000000i64, "extra": "x" }
    ]});
    if let Some(h) = has_more {
        r["hasMore"] = json!(h);
    }
    json!({ "success": true, "result": r })
}

/* ---------------- 列表 ---------------- */

#[tokio::test]
async fn list_pending_maps_legacy_range_and_projects() {
    let (b, c) = bot(|_, _| Ok(instances(Some(true))));
    let r = b
        .oa().list_pending_approvals(OaApprovalListOptions {
            start: Some("1785513600000".into()),
            end: Some("1788191999000".into()),
            query: Some(" 报销 ".into()),
            create_before: Some("2026-09-01".into()),
            limit: Some(10),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let (p, t, a) = only(&c);
    assert_eq!((p.as_str(), t.as_str()), ("oa", "get_todo_tasks"));
    assert_eq!(
        a,
        json!({ "pageNumber": 1, "pageSize": 10, "query": "报销", "createBefore": "2026-09-01",
                "createTimeFrom": "2026-08-01", "createTimeTo": "2026-08-31" })
    );
    let d = r.data.unwrap();
    assert_eq!(d["count"], 1);
    assert_eq!(d["complete"], false);
    assert_eq!(d["nextPage"], "2");
    assert_eq!(
        d["instances"][0],
        json!({ "processInstanceId": "p1", "title": "报销单", "status": "RUNNING", "businessId": "2026001",
                "originatorName": "张三", "createTime": 1700000000000i64 })
    );
}

#[tokio::test]
async fn list_pending_validates_locally() {
    let (b, c) = ok();
    for o in [
        OaApprovalListOptions {
            page: Some(0),
            ..Default::default()
        },
        OaApprovalListOptions {
            limit: Some(101),
            ..Default::default()
        },
        OaApprovalListOptions {
            create_time_from: Some("2026/08/01".into()),
            ..Default::default()
        },
        OaApprovalListOptions {
            start: Some("1788191999000".into()),
            end: Some("1785513600000".into()),
            ..Default::default()
        },
        OaApprovalListOptions {
            start: Some("2026-08-01T00:00:00+08:00".into()),
            create_time_from: Some("2026-08-01".into()),
            ..Default::default()
        },
        OaApprovalListOptions {
            unread_only: Some(true),
            ..Default::default()
        },
    ] {
        assert!(!b.oa().list_pending_approvals(o).await.ok);
    }
    assert!(c.lock().unwrap().is_empty());
}

#[tokio::test]
async fn list_executed_accepts_empty_terminal_page_without_has_more() {
    let (b, c) = bot(|_, _| Ok(json!({ "success": "true", "result": { "values": [] } })));
    let r = b
        .oa().list_executed_approvals(OaApprovalListOptions {
            process_instance_status: Some("COMPLETED".into()),
            finish_time_from: Some("2026-08-01".into()),
            finish_time_to: Some("2026-08-31".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let (_, t, a) = only(&c);
    assert_eq!(t, "get_done_tasks");
    assert_eq!(a["processInstanceStatus"], "COMPLETED");
    assert_eq!(a["finishTimeTo"], "2026-08-31");
    assert_eq!(
        r.data.unwrap(),
        json!({ "count": 0, "instances": [], "complete": true })
    );
}

#[tokio::test]
async fn list_submitted_and_cc() {
    let (b, c) = bot(|tool, _| {
        Ok(if tool == "get_noticed_instances" {
            json!({ "success": true, "result": { "values": [] } })
        } else {
            instances(Some(false))
        })
    });
    let r = b
        .oa().list_submitted_approvals(OaApprovalListOptions {
            page: Some(3),
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    assert_eq!(r.data.unwrap()["complete"], true);
    // 抄送接口的空页也必须带 hasMore
    let r = b
        .oa().list_cc_approvals(OaApprovalListOptions {
            unread_only: Some(false),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("missing_pagination"));
    let v = c.lock().unwrap();
    assert_eq!(v[0].1, "get_submitted_instances");
    assert_eq!(v[0].2, json!({ "pageNumber": 3, "pageSize": 20 }));
    assert_eq!(v[1].1, "get_noticed_instances");
    assert_eq!(
        v[1].2,
        json!({ "pageNumber": 1, "pageSize": 20, "unreadOnly": false })
    );
}

#[tokio::test]
async fn list_forms_cursor_pagination() {
    let (b, c) = bot(|_, _| {
        Ok(json!({ "success": true, "result": {
            "processCodeList": [{ "processCode": "PROC-1", "processName": "请假", "processIconUrl": "i" }],
            "hasMore": true, "nextCursor": "100" } }))
    });
    let r = b.oa().list_forms(None, None).await;
    assert!(r.ok, "{r:?}");
    let (_, t, a) = only(&c);
    assert_eq!(t, "list_user_visible_process");
    assert_eq!(a, json!({ "cursor": 0, "pageSize": 100 }));
    let d = r.data.unwrap();
    assert_eq!(
        d["forms"][0],
        json!({ "processCode": "PROC-1", "name": "请假", "iconUrl": "i" })
    );
    assert_eq!(d["nextPage"], "100");
    // 游标没有前进
    let r = b.oa().list_forms(Some(100), Some(50)).await;
    assert_eq!(r.error_code.as_deref(), Some("stalled_cursor"));
    assert!(!b.oa().list_forms(Some(-1), None).await.ok);
}

#[tokio::test]
async fn search_forms() {
    let (b, c) = bot(|_, _| {
        Ok(json!({ "success": true, "result": [{ "processCode": "PROC-2", "name": "报销" }] }))
    });
    let r = b.oa().search_forms("  报销 ").await;
    assert_eq!(only(&c).2, json!({ "query": "报销" }));
    assert_eq!(
        r.data.unwrap(),
        json!({ "count": 1, "forms": [{ "processCode": "PROC-2", "name": "报销" }], "complete": true })
    );
    assert!(!b.oa().search_forms(" ").await.ok);
}

#[tokio::test]
async fn compat_first_page_commands() {
    let (b, c) = bot(|tool, _| Ok(instances(Some(tool == "get_todo_tasks"))));
    let r = b.oa().get_pending_summary(Some(10)).await;
    assert_eq!(r.error_code.as_deref(), Some("unavailable_continuation"));
    let r = b.oa().get_done_summary(None).await;
    assert!(r.ok);
    assert_eq!(r.data.unwrap()["done"][0]["processInstanceId"], "p1");
    let r = b.oa().list_my_initiated(Some("差旅"), Some(2), Some(5)).await;
    assert!(r.ok);
    assert_eq!(r.data.unwrap()["initiated"][0]["processInstanceId"], "p1");
    assert!(!b.oa().get_pending_summary(Some(0)).await.ok);
    let v = c.lock().unwrap();
    assert_eq!(v[0].1, "get_todo_tasks");
    assert_eq!(v[0].2["pageSize"], 10);
    assert!(v[0].2["createTimeFrom"].is_string() && v[0].2["createTimeTo"].is_string());
    assert_eq!(v[1].1, "get_done_tasks");
    assert_eq!(v[1].2, json!({ "pageNumber": 1, "pageSize": 20 }));
    assert_eq!(v[2].1, "get_submitted_instances");
    assert_eq!(
        v[2].2,
        json!({ "pageNumber": 2, "pageSize": 5, "query": "差旅" })
    );
    assert_eq!(v.len(), 3);
}

/* ---------------- approve-by ---------------- */

fn approve_by_bot(dry: bool, still_pending: bool) -> (DingTalkBot, Calls) {
    let n = Arc::new(AtomicUsize::new(0));
    bot_in(std::env::temp_dir(), dry, move |tool, _| {
        Ok(match tool {
            "get_todo_tasks" => instances(Some(false)),
            "list_pending_tasks" => {
                let first = n.fetch_add(1, Ordering::SeqCst) == 0;
                if first || still_pending {
                    json!({ "success": true, "result": { "taskIdList": [{ "taskId": 9007199254740993i64 }] } })
                } else {
                    json!({ "success": true, "result": { "taskIdList": [] } })
                }
            }
            "approve_processInstance" => json!({ "success": true }),
            _ => json!({}),
        })
    })
}

#[tokio::test]
async fn approve_by_locates_writes_and_verifies() {
    let (b, c) = approve_by_bot(false, false);
    let r = b.oa().approve_by_keyword("2026001", Some("同意")).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        tools(&c),
        [
            "get_todo_tasks",
            "list_pending_tasks",
            "approve_processInstance",
            "list_pending_tasks"
        ]
    );
    let v = c.lock().unwrap();
    assert_eq!(v[0].2["query"], "2026001");
    assert_eq!(v[0].2["pageSize"], 20);
    assert_eq!(v[1].2, json!({ "processInstanceId": "p1" }));
    assert_eq!(
        v[2].2,
        json!({ "processInstanceId": "p1", "taskId": 9007199254740993i64, "remark": "同意" })
    );
    assert_eq!(
        r.data.unwrap(),
        json!({ "processInstanceId": "p1", "taskId": "9007199254740993", "verified": true })
    );
}

#[tokio::test]
async fn approve_by_fails_when_task_still_pending_and_respects_dry_run() {
    let (b, _) = approve_by_bot(false, true);
    let r = b.oa().approve_by_keyword("报销", None).await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("write_not_observed"));

    let (b, c) = approve_by_bot(true, false);
    let r = b.oa().approve_by_keyword("报销", None).await;
    assert!(r.ok && r.dry_run);
    assert_eq!(tools(&c), ["get_todo_tasks", "list_pending_tasks"]);

    let (b, c) = approve_by_bot(false, false);
    assert!(!b.oa().approve_by_keyword("没有这个", None).await.ok);
    assert_eq!(tools(&c), ["get_todo_tasks"]);
}

/* ---------------- 原子读命令 ---------------- */

#[tokio::test]
async fn raw_reads() {
    let (b, c) = ok();
    assert!(b.oa().get_approval(" p1 ").await.ok);
    assert!(b.oa().list_approval_records("p1").await.ok);
    assert!(b.oa().list_approval_tasks("p1").await.ok);
    assert!(b.oa().get_ding_info("t1").await.ok);
    assert!(b.oa().get_form_schema("PROC-1").await.ok);
    assert!(b.oa().list_revert_activities("123").await.ok);
    assert!(!b.oa().list_revert_activities("abc").await.ok);
    assert!(!b.oa().get_approval("").await.ok);
    let v = c.lock().unwrap();
    let got: Vec<(&str, &str, &Value)> = v
        .iter()
        .map(|x| (x.0.as_str(), x.1.as_str(), &x.2))
        .collect();
    assert_eq!(
        got,
        vec![
            (
                "oa",
                "get_processInstance_detail",
                &json!({ "processInstanceId": "p1" })
            ),
            (
                "oa",
                "get_processInstance_records",
                &json!({ "processInstanceId": "p1" })
            ),
            (
                "oa",
                "list_pending_tasks",
                &json!({ "processInstanceId": "p1" })
            ),
            ("oa", "oa_ding_user", &json!({ "taskId": "t1" })),
            (
                "oa",
                "get_process_schema",
                &json!({ "processCode": "PROC-1" })
            ),
            (
                "oa",
                "get_inst_revert_activities",
                &json!({ "taskId": 123 })
            ),
        ]
    );
}

#[tokio::test]
async fn list_initiated_args() {
    let (b, c) = ok();
    let r = b
        .oa().list_initiated_approvals(OaListInitiatedOptions {
            process_code: "PROC-1".into(),
            start: "2026-03-10T00:00:00+08:00".into(),
            end: "2026-03-10 23:59:59".into(),
            cursor: Some(5),
            limit: None,
        })
        .await;
    assert!(r.ok);
    let (_, t, a) = only(&c);
    assert_eq!(t, "list_initiated_instances");
    assert_eq!(
        a,
        json!({ "processCode": "PROC-1", "startTime": 1773072000000i64, "endTime": 1773158399000i64,
                "nextToken": 5, "maxResults": 20 })
    );
    let bad = OaListInitiatedOptions {
        process_code: "P".into(),
        start: "2026-03-10".into(),
        end: "2026-03-09".into(),
        ..Default::default()
    };
    assert!(!b.oa().list_initiated_approvals(bad).await.ok);
}

/* ---------------- 原子写命令 ---------------- */

#[tokio::test]
async fn approve_reject_revoke() {
    let (b, c) = ok();
    assert!(b.oa().approve("p1", "123", Some("好")).await.ok);
    assert!(b.oa().reject("p1", "124", None).await.ok);
    assert!(b.oa().revoke("p1", Some("误发")).await.ok);
    assert!(!b.oa().approve("p1", "abc", None).await.ok);
    assert!(!b.oa().reject("", "1", None).await.ok);
    let v = c.lock().unwrap();
    assert_eq!(v.len(), 3);
    assert_eq!(v[0].1, "approve_processInstance");
    assert_eq!(
        v[0].2,
        json!({ "processInstanceId": "p1", "taskId": 123, "remark": "好" })
    );
    assert_eq!(v[1].1, "reject_processInstance");
    assert_eq!(v[1].2, json!({ "processInstanceId": "p1", "taskId": 124 }));
    assert_eq!(v[2].1, "revoke_processInstance");
    assert_eq!(
        v[2].2,
        json!({ "processInstanceId": "p1", "remark": "误发" })
    );
}

#[tokio::test]
async fn writes_respect_dry_run() {
    let (b, c) = bot_in(std::env::temp_dir(), true, |_, _| Ok(json!({})));
    let r = b.oa().approve("p1", "1", None).await;
    assert!(r.ok && r.dry_run);
    assert_eq!(
        r.arguments.unwrap(),
        json!({ "processInstanceId": "p1", "taskId": 1 })
    );
    assert!(c.lock().unwrap().is_empty());
}

#[tokio::test]
async fn task_operations() {
    let (b, c) = ok();
    assert!(b.oa().redirect_task("t1", "u2", Some("请处理")).await.ok);
    assert!(b.oa().add_comment("p1", "看过了").await.ok);
    assert!(b.oa().add_cc("p1", &["u1, u2".into()]).await.ok);
    assert!(
        b.oa().append_task(OaAppendTaskOptions {
            instance_id: "p1".into(),
            task_id: "t1".into(),
            append_type: "before".into(),
            appender_user_ids: vec!["u3".into()],
            activate_type: "ALL".into(),
            agree_all: true,
        })
        .await
        .ok
    );
    assert!(
        b.oa().revert_task(OaRevertTaskOptions {
            instance_id: "p1".into(),
            task_id: "77".into(),
            target_activity_id: "sid-startevent".into(),
            action: "REVERT_FOR_RESUBMIT".into(),
            remark: Some("补充".into()),
        })
        .await
        .ok
    );
    // 本地校验
    assert!(
        !b.oa().append_task(OaAppendTaskOptions {
            instance_id: "p1".into(),
            task_id: "t1".into(),
            append_type: "middle".into(),
            appender_user_ids: vec!["u3".into()],
            activate_type: "ALL".into(),
            agree_all: false,
        })
        .await
        .ok
    );
    assert!(
        !b.oa().revert_task(OaRevertTaskOptions {
            instance_id: "p1".into(),
            task_id: "77".into(),
            target_activity_id: "node-2".into(),
            action: "REVERT_FOR_RESUBMIT".into(),
            remark: None,
        })
        .await
        .ok
    );
    assert!(!b.oa().add_comment("p1", "").await.ok);
    let v = c.lock().unwrap();
    assert_eq!(v.len(), 5);
    assert_eq!(
        (v[0].1.as_str(), &v[0].2),
        (
            "redirect_task",
            &json!({ "taskId": "t1", "toActionerId": "u2", "remark": "请处理" })
        )
    );
    assert_eq!(
        (v[1].1.as_str(), &v[1].2),
        (
            "dingflow_comments",
            &json!({ "processInstanceId": "p1", "text": "看过了" })
        )
    );
    assert_eq!(
        (v[2].1.as_str(), &v[2].2),
        (
            "oa_cc_noticer",
            &json!({ "processInstanceId": "p1", "userList": ["u1", "u2"] })
        )
    );
    assert_eq!(
        (v[3].1.as_str(), &v[3].2),
        (
            "append_task",
            &json!({ "processInstanceId": "p1", "taskId": "t1", "type": "before",
                     "appenderUserIds": ["u3"], "activateType": "ALL", "agreeAll": true })
        )
    );
    assert_eq!(
        (v[4].1.as_str(), &v[4].2),
        (
            "revert_task",
            &json!({ "RevertTaskRequest": { "processInstanceId": "p1", "taskId": 77,
                     "targetActivityId": "sid-startevent", "revertAction": "REVERT_FOR_RESUBMIT", "remark": "补充" } })
        )
    );
}

/* ---------------- 模板 ---------------- */

#[tokio::test]
async fn template_list_and_detail() {
    let (b, c) = bot(|tool, _| {
        Ok(if tool == "list_manage_templates" {
            json!({ "success": true, "result": [{ "processCode": "PROC-1", "flowTitle": "请假" }] })
        } else {
            json!({ "success": true, "result": [{ "processCode": "PROC-1" }, { "processCode": "PROC-2" }] })
        })
    });
    let r = b.oa().list_templates().await;
    assert_eq!(
        r.data.unwrap(),
        json!({ "templates": [{ "processCode": "PROC-1", "flowTitle": "请假" }] })
    );
    let r = b.oa().get_template(" PROC-1 ").await;
    assert!(!r.ok, "多个模板必须失败");
    let v = c.lock().unwrap();
    assert_eq!(
        (v[0].1.as_str(), &v[0].2),
        ("list_manage_templates", &json!({}))
    );
    assert_eq!(
        (v[1].1.as_str(), &v[1].2),
        (
            "get_template_detail",
            &json!({ "processCodes": ["PROC-1"] })
        )
    );
}

const SCHEMA: &str =
    r#"{"items":[{"componentName":"TextField","props":{"id":"TextField-reason","label":"事由"}}]}"#;

#[tokio::test]
async fn template_create_from_flags() {
    let (b, c) =
        bot(|_, _| Ok(json!({ "success": true, "result": { "processCode": "PROC-NEW" } })));
    let r = b
        .oa().create_template(OaTemplateWriteOptions {
            name: Some(" 出差申请 ".into()),
            schema_content: Some(SCHEMA.into()),
            description: Some(String::new()),
            visible_range: Some("[]".into()),
            static_workflow: Some("1".into()),
            expected_version: Some(3.0),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.data.unwrap(), json!({ "processCode": "PROC-NEW" }));
    let (_, t, a) = only(&c);
    assert_eq!(t, "create_process_template");
    assert_eq!(
        a,
        json!({ "name": "出差申请", "schemaContent": SCHEMA, "visibleRange": [], "description": "",
                "staticWorkflow": "1", "expectedVersion": 3.0 })
    );
}

#[tokio::test]
async fn template_create_validation_and_rejection() {
    let (b, c) = bot(|_, _| {
        Err(DtError::business("oa/create_process_template: 名称重复").with_code("810001"))
    });
    for o in [
        OaTemplateWriteOptions {
            name: Some("a".into()),
            ..Default::default()
        },
        OaTemplateWriteOptions {
            name: Some("a".into()),
            schema_content: Some("[]".into()),
            ..Default::default()
        },
        OaTemplateWriteOptions {
            name: Some("a".into()),
            schema_content: Some(SCHEMA.into()),
            static_workflow: Some("2".into()),
            ..Default::default()
        },
        OaTemplateWriteOptions {
            from_document: Some("x.json".into()),
            name: Some("a".into()),
            ..Default::default()
        },
    ] {
        assert!(!b.oa().create_template(o).await.ok);
    }
    assert!(c.lock().unwrap().is_empty());
    let r = b
        .oa().create_template(OaTemplateWriteOptions {
            name: Some("a".into()),
            schema_content: Some(SCHEMA.into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("template_name_conflict"));
}

#[tokio::test]
async fn template_update_from_document() {
    let dir = tmpdir();
    let doc = json!({
        "name": "出差申请",
        "schemaContent": serde_json::from_str::<Value>(SCHEMA).unwrap(),
        "processConfig": { "type": "start", "nodeId": "sid-startevent", "childNode": { "type": "approver", "nodeId": "n1" } },
        "managerUserIds": ["u1"],
    });
    std::fs::write(dir.join("tpl.json"), format!("\u{feff}{doc}")).unwrap();
    let (b, c) = bot_in(dir, false, |_, _| {
        Ok(json!({ "success": true, "result": { "processCode": "PROC-1" } }))
    });
    let r = b
        .oa().update_template(OaTemplateWriteOptions {
            from_document: Some("tpl.json".into()),
            process_code: Some("PROC-1".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let (_, t, a) = only(&c);
    assert_eq!(t, "update_process_template");
    assert_eq!(a["processCode"], "PROC-1");
    assert_eq!(a["managerUserIds"], json!(["u1"]));
    assert!(a["schemaContent"].is_string() && a["processConfig"].is_string());
    let pc: Value = serde_json::from_str(a["processConfig"].as_str().unwrap()).unwrap();
    assert_eq!(pc["childNode"]["nodeId"], "n1");
    // 逐项模式缺 process_config
    let r = b
        .oa().update_template(OaTemplateWriteOptions {
            name: Some("a".into()),
            schema_content: Some(SCHEMA.into()),
            process_code: Some("PROC-1".into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
}

/* ---------------- 预测 / 管理员 / 发起 ---------------- */

#[tokio::test]
async fn forecast_process_modes() {
    let (b, c) = ok();
    assert!(
        b.oa().get_forecast_process(OaForecastOptions {
            process_code: Some("PROC-1".into()),
            dept_id: Some(123),
            form_values: Some(json!({ "金额": "100" })),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(
        b.oa().get_forecast_process(OaForecastOptions {
            request: Some(json!(r#"{"processCode":"PROC-2","deptId":1}"#)),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(
        !b.oa().get_forecast_process(OaForecastOptions {
            request: Some(json!({})),
            dept_id: Some(1),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(
        !b.oa().get_forecast_process(OaForecastOptions {
            process_code: Some("P".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    let v = c.lock().unwrap();
    assert_eq!(v.len(), 2);
    assert_eq!(v[0].1, "forecast_process");
    assert_eq!(
        v[0].2,
        json!({ "ProcessForecastPopRequest": { "processCode": "PROC-1", "deptId": 123,
                "formComponentValues": [[{ "name": "金额", "value": "100" }]] } })
    );
    assert_eq!(
        v[1].2,
        json!({ "ProcessForecastPopRequest": { "processCode": "PROC-2", "deptId": 1 } })
    );
}

#[tokio::test]
async fn list_by_admin_modes() {
    let (b, c) = ok();
    assert!(
        b.oa().list_instances_by_admin(OaListByAdminOptions {
            process_code: Some("PROC-1".into()),
            start: Some("2026-03-10T00:00:00+08:00".into()),
            end: Some("2026-03-10T23:59:59+08:00".into()),
            statuses: vec!["RUNNING,COMPLETED".into()],
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(b
        .oa().list_instances_by_admin(OaListByAdminOptions {
            request: Some(json!({ "processCode": "PROC-1", "startTime": "2026-03-10 00:00:00", "pageSize": 20 })),
            ..Default::default()
        })
        .await
        .ok);
    for o in [
        OaListByAdminOptions {
            process_code: Some("P".into()),
            ..Default::default()
        },
        OaListByAdminOptions {
            process_code: Some("P".into()),
            start: Some("2026-03-10".into()),
            limit: Some(21.0),
            ..Default::default()
        },
        OaListByAdminOptions {
            request: Some(json!({ "processCode": "P", "startTime": 1773072000000i64 })),
            ..Default::default()
        },
        OaListByAdminOptions {
            request: Some(json!({ "processCode": "P", "startTime": "2026-03-10 00:00:00" })),
            cursor: Some(1.0),
            ..Default::default()
        },
    ] {
        assert!(!b.oa().list_instances_by_admin(o).await.ok);
    }
    let v = c.lock().unwrap();
    assert_eq!(v.len(), 2);
    assert_eq!(v[0].1, "get_process_instances_by_admin");
    assert_eq!(
        v[0].2,
        json!({ "ProcessInstanceListQueryRequest": { "processCode": "PROC-1", "startTime": "2026-03-10 00:00:00",
                "cursor": 0, "pageSize": 20, "endTime": "2026-03-10 23:59:59", "statuses": ["RUNNING", "COMPLETED"] } })
    );
}

#[tokio::test]
async fn create_instance_simple_mode_and_denial_message() {
    let (b, c) = bot(|_, a| {
        if a["ProcessInstanceCreationPopRequest"]["processCode"] == "PROC-BAD" {
            Err(DtError::business(
                "oa/start_process_instance: the supply check point has already been bound to an approval",
            ))
        } else {
            Ok(json!({ "success": true, "result": { "processInstanceId": "p9" } }))
        }
    });
    let r = b
        .oa().create_instance(OaCreateInstanceOptions {
            process_code: Some("PROC-1".into()),
            form_values: Some(json!({ "事由": "测试" })),
            approvers: vec!["u1,u2".into()],
            approvers_action_type: Some("AND".into()),
            cc_list: vec!["u3".into()],
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    let r = b
        .oa().create_instance(OaCreateInstanceOptions {
            process_code: Some("PROC-BAD".into()),
            form_values: Some(json!({})),
            ..Default::default()
        })
        .await;
    assert_eq!(
        r.error.as_deref(),
        Some("该卡点已补卡完成或有正在进行中的审批流程，请勿重复提交")
    );
    assert!(
        !b.oa().create_instance(OaCreateInstanceOptions {
            process_code: Some("P".into()),
            form_values: Some(json!({})),
            cc_list: vec!["u".into()],
            cc_position: Some("MIDDLE".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    let v = c.lock().unwrap();
    assert_eq!(v.len(), 2);
    assert_eq!(v[0].1, "start_process_instance");
    assert_eq!(
        v[0].2,
        json!({ "ProcessInstanceCreationPopRequest": {
            "processCode": "PROC-1", "formComponentValues": [{ "name": "事由", "value": "测试" }], "deptId": -1,
            "approvers": [{ "actionType": "AND", "userIds": ["u1", "u2"] }], "ccList": ["u3"], "ccPosition": "START" } })
    );
}

/* ---------------- 附件 / 图片 ---------------- */

#[tokio::test]
async fn attachment_links_and_authorizations() {
    let (b, c) = bot(|tool, _| {
        Ok(match tool {
            "get_attachment_download_url" => {
                json!({ "success": true, "result": { "spaceId": 1, "agentId": 2, "downloadUri": "https://x", "fileId": "f1" } })
            }
            _ => json!({ "success": true, "result": true }),
        })
    });
    let r = b.oa().get_attachment_download_url("p1", "f1", Some(true)).await;
    assert_eq!(r.data.unwrap()["downloadUri"], "https://x");
    let r = b
        .oa().authorize_attachment_download(&json!(
            r#"[{"spaceId":27827223951,"fileId":" 232271651278 "}]"#
        ))
        .await;
    assert_eq!(r.data, Some(json!(true)));
    let r = b
        .oa().authorize_attachment_preview("p1", &["f1,f2".into()], None)
        .await;
    assert!(r.ok);
    assert!(
        !b.oa().authorize_attachment_download(&json!([{ "spaceId": "1", "fileId": "f" }]))
            .await
            .ok
    );
    assert!(
        !b.oa().authorize_attachment_download(&json!([{ "spaceId": 1, "fileId": "f", "x": 1 }]))
            .await
            .ok
    );
    assert!(!b.oa().authorize_attachment_download(&json!([])).await.ok);
    assert!(
        !b.oa().authorize_attachment_preview("p1", &["f1,".into()], None)
            .await
            .ok
    );
    let v = c.lock().unwrap();
    assert_eq!(v.len(), 3);
    assert_eq!(
        (v[0].1.as_str(), &v[0].2),
        (
            "get_attachment_download_url",
            &json!({ "processInstanceId": "p1", "fileId": "f1", "withCommentAttachment": true })
        )
    );
    assert_eq!(
        (v[1].1.as_str(), &v[1].2),
        (
            "auth_download_file",
            &json!({ "fileInfos": [{ "spaceId": 27827223951i64, "fileId": "232271651278" }] })
        )
    );
    assert_eq!(
        (v[2].1.as_str(), &v[2].2),
        (
            "auth_preview_attachment",
            &json!({ "processInstanceId": "p1", "fileIdList": ["f1", "f2"] })
        )
    );
}

/// 本机 HTTP 服务：记录收到的 PUT 字节数，返回 200。
async fn put_server() -> (String, Arc<Mutex<Vec<usize>>>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let got: Arc<Mutex<Vec<usize>>> = Default::default();
    let g = got.clone();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let g = g.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let (head_end, len) = loop {
                    let n = s.read(&mut tmp).await.unwrap();
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..i]).to_lowercase();
                        let len = head
                            .lines()
                            .find_map(|l| {
                                l.strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        break (i + 4, len);
                    }
                };
                while buf.len() < head_end + len {
                    let n = s.read(&mut tmp).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                g.lock().unwrap().push(buf.len() - head_end);
                let _ = s
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
            });
        }
    });
    (format!("http://{addr}/upload"), got)
}

#[tokio::test]
async fn attachment_upload_init_put_commit() {
    let dir = tmpdir();
    std::fs::write(dir.join("合同.pdf"), vec![7u8; 3000]).unwrap();
    let (url, got) = put_server().await;
    let (b, c) = bot_in(dir.clone(), false, move |tool, _| {
        Ok(match tool {
            "init_attachment_upload_info" => json!({ "success": true, "result": {
                "uploadKey": "K1", "resourceUrls": [url.clone()],
                "headers": { "Authorization": "sig", "x-oss-date": "d" } } }),
            "commit_attachment_upload_info" => json!({ "success": true, "result": {
                "spaceId": "123", "fileName": "Q1.pdf", "fileSize": 3000, "fileId": "F1", "fileType": "pdf" } }),
            _ => json!({}),
        })
    });
    let r = b
        .oa().upload_attachment(OaAttachmentUploadOptions {
            file: "合同.pdf".into(),
            file_name: Some("Q1.pdf".into()),
            md5: None,
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(*got.lock().unwrap(), vec![3000]);
    let v = c.lock().unwrap();
    assert_eq!(v[0].1, "init_attachment_upload_info");
    assert_eq!(v[0].2["fileName"], "Q1.pdf");
    assert_eq!(v[0].2["fileSize"], 3000);
    assert_eq!(v[0].2["md5"].as_str().unwrap().len(), 32);
    assert_eq!(v[1].1, "commit_attachment_upload_info");
    assert_eq!(
        v[1].2,
        json!({ "fileName": "Q1.pdf", "uploadKey": "K1", "fileSize": 3000 })
    );
    assert_eq!(r.data.unwrap()["spaceId"], 123);
}

#[tokio::test]
async fn attachment_upload_dry_run_and_path_guard() {
    let dir = tmpdir();
    std::fs::write(dir.join("a.txt"), b"hello").unwrap();
    let (b, c) = bot_in(dir, true, |_, _| Ok(json!({})));
    let r = b
        .oa().upload_attachment(OaAttachmentUploadOptions {
            file: "a.txt".into(),
            md5: Some("d41d8cd98f00b204e9800998ecf8427e".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok && r.dry_run);
    assert_eq!(r.data.as_ref().unwrap()["preview_kind"], "plan");
    assert_eq!(
        r.arguments.unwrap(),
        json!({ "fileName": "a.txt", "fileSize": 5, "md5": "d41d8cd98f00b204e9800998ecf8427e" })
    );
    let r = b
        .oa().upload_attachment(OaAttachmentUploadOptions {
            file: "../x.txt".into(),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert!(c.lock().unwrap().is_empty());
}

#[tokio::test]
async fn image_upload_uses_approval_image_biz_type() {
    let dir = tmpdir();
    image::RgbImage::new(4, 4)
        .save(dir.join("证据.png"))
        .unwrap();
    let (b, c) = bot_in(dir, false, |_, _| {
        Ok(json!({ "success": true, "mediaIdV2": "@lAD", "mediaIdV1": "v1" }))
    });
    let r = b.oa().upload_image("证据.png").await;
    assert!(r.ok, "{r:?}");
    let (p, t, a) = only(&c);
    assert_eq!((p.as_str(), t.as_str()), ("dingtalk-file", "upload_media"));
    assert_eq!(a["bizType"], "approval_image");
    assert_eq!(a["imageType"], "png");
    assert!(a["content"].as_str().unwrap().len() > 10);
    let d = r.data.unwrap();
    assert_eq!(d["mediaIdV2"], "@lAD");
    assert_eq!(d["mediaIdV1"], "v1");
    assert_eq!(d["compressed"], false);
    assert_eq!(d["bizType"], "approval_image");
}
