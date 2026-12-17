//! `report` 产品（日志）移植的离线测试：假 ToolCaller，断言实际发出的 product / tool / 参数，不访问钉钉。
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::report::*;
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

fn only(c: &Calls) -> (String, String, Value) {
    let v = c.lock().unwrap();
    assert_eq!(v.len(), 1, "calls: {v:?}");
    v[0].clone()
}

fn tools(c: &Calls) -> Vec<String> {
    c.lock().unwrap().iter().map(|x| x.1.clone()).collect()
}

fn entries(has_more: bool, next: i64) -> Value {
    json!({ "success": true, "hasMore": has_more, "nextCursor": next, "result": { "report_list": [
        { "report_id": "r1", "template_name": "日报", "creator_name": "张三", "creatorUserId": "u1", "create_time": 1000 }
    ] } })
}

#[tokio::test]
async fn inbox_list_args_and_projection() {
    let (b, c) = bot(|_, _| Ok(entries(true, 20)));
    let r = b
        .report().list_received_reports(ReportInboxListOptions {
            start: "2026-03-10T00:00:00+08:00".into(),
            end: "2026-03-10T23:59:59+08:00".into(),
            sender_user_ids: vec!["s1".into()],
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let (p, t, a) = only(&c);
    assert_eq!(
        (p.as_str(), t.as_str()),
        ("report", "get_received_report_list")
    );
    assert_eq!(
        a,
        json!({ "startTime": 1773072000000i64, "endTime": 1773158399000i64, "cursor": 0, "size": 20, "senderUserIds": ["s1"] })
    );
    let d = r.data.unwrap();
    assert_eq!(
        d["reports"][0],
        json!({ "reportId": "r1", "templateName": "日报", "creatorName": "张三", "creatorUserId": "u1", "createTime": 1000 })
    );
    assert_eq!(d["complete"], false);
    assert_eq!(d["nextCursor"], "20");
}

#[tokio::test]
async fn inbox_list_validates_locally() {
    let (b, c) = bot(|_, _| Ok(json!({})));
    for o in [
        ReportInboxListOptions {
            start: "2026-03-10".into(),
            end: "2026-03-11T00:00:00+08:00".into(),
            ..Default::default()
        },
        ReportInboxListOptions {
            start: "2026-03-10T00:00:00+08:00".into(),
            end: "2026-03-09T00:00:00+08:00".into(),
            ..Default::default()
        },
        ReportInboxListOptions {
            start: "2025-01-01T00:00:00+08:00".into(),
            end: "2026-03-09T00:00:00+08:00".into(),
            ..Default::default()
        },
        ReportInboxListOptions {
            start: "2026-03-10T00:00:00+08:00".into(),
            end: "2026-03-11T00:00:00+08:00".into(),
            size: Some(21),
            ..Default::default()
        },
    ] {
        assert!(!b.report().list_received_reports(o).await.ok);
    }
    assert!(c.lock().unwrap().is_empty());
}

#[tokio::test]
async fn outbox_list_default_window_and_stalled_cursor() {
    let (b, c) = bot(|_, _| Ok(entries(true, 5)));
    let r = b
        .report().list_sent_reports(ReportOutboxListOptions {
            cursor: Some(5),
            template_name: Some(" 周报 ".into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("stalled_cursor"));
    let (_, t, a) = only(&c);
    assert_eq!(t, "get_send_report_list");
    assert_eq!(a["report_template_name"], "周报");
    assert_eq!(a["cursor"], 5);
    let span = a["endTime"].as_i64().unwrap() - a["startTime"].as_i64().unwrap();
    assert_eq!(span, 20 * 24 * 3600 * 1000);
    // 修改时间必须成对
    let r = b
        .report().list_sent_reports(ReportOutboxListOptions {
            modified_start: Some("2026-03-10T00:00:00+08:00".into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(c.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn template_search_filters_locally() {
    let (b, c) = bot(|_, _| {
        Ok(json!({ "success": true, "items": [
            { "report_template_id": "t1", "report_template_name": "研发日报", "last_modified_time": 1 },
            { "report_template_id": "t2", "report_template_name": "销售周报" }
        ] }))
    });
    let r = b.report().search_templates("日报").await;
    assert_eq!(only(&c).1, "get_available_report_templates");
    assert_eq!(
        r.data.unwrap(),
        json!({ "count": 1, "templates": [{ "templateId": "t1", "name": "研发日报", "lastModifiedTime": 1 }] })
    );
    assert!(!b.report().search_templates(" ").await.ok);
}

#[tokio::test]
async fn latest_picks_unique_newest_then_reads_detail() {
    let (b, c) = bot(|tool, a| {
        Ok(match tool {
            "get_send_report_list" if a["cursor"] == 0 => {
                json!({ "success": true, "hasMore": true, "nextCursor": 20,
                "result": [{ "reportId": "r1", "createTime": 100 }, { "reportId": "r2", "createTime": 300 }] })
            }
            "get_send_report_list" => json!({ "success": true, "hasMore": false,
                "result": [{ "reportId": "r3", "createTime": 200 }, { "reportId": "r1", "createTime": 100 }] }),
            _ => {
                json!({ "success": true, "result": { "report_Id": "r2", "report_name": "日报 3/10",
                "report_content": [{ "key": "今日", "value": "写代码", "sort": 0, "type": 1 }] } })
            }
        })
    });
    let r = b
        .report().get_latest_report(ReportLatestOptions {
            keyword: Some("日报".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        tools(&c),
        [
            "get_send_report_list",
            "get_send_report_list",
            "get_report_entry_details"
        ]
    );
    let v = c.lock().unwrap();
    assert_eq!(v[0].2["size"], 20);
    assert_eq!(v[0].2["report_template_name"], "日报");
    assert_eq!(v[1].2["cursor"], 20);
    assert_eq!(v[2].2, json!({ "report_id": "r2" }));
    let d = r.data.unwrap();
    assert_eq!(d["report"]["reportId"], "r2");
    assert_eq!(d["report"]["title"], "日报 3/10");
    assert_eq!(
        d["report"]["fields"][0],
        json!({ "key": "今日", "value": "写代码", "sort": 0, "type": 1 })
    );
}

#[tokio::test]
async fn latest_rejects_ties_and_half_ranges() {
    let (b, _) = bot(|_, _| {
        Ok(json!({ "success": true, "hasMore": false,
            "result": [{ "reportId": "r1", "createTime": 100 }, { "reportId": "r2", "createTime": 100 }] }))
    });
    let r = b.report().get_latest_report(ReportLatestOptions::default()).await;
    assert_eq!(r.error_code.as_deref(), Some("ambiguous_latest_order"));
    let r = b
        .report().get_latest_report(ReportLatestOptions {
            start: Some("2026-03-10T00:00:00+08:00".into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
}

#[tokio::test]
async fn scheduled_list_and_cancel() {
    let (b, c) = bot(|tool, _| {
        Ok(match tool {
            "get_scheduled_reports" => {
                json!({ "success": "true", "result": { "hasMore": false, "report_list": [
                { "report_id": "r9", "scheduledSendTime": "1792000000000", "report_name": "明日计划",
                  "report_template_id": "t1", "report_template_name": "日报" }
            ] } })
            }
            _ => json!({ "success": true, "cancelResult": "CANCELLED", "reportId": "r9" }),
        })
    });
    let r = b.report().list_scheduled_reports(None, Some(10)).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        r.data.unwrap()["reports"][0],
        json!({ "reportId": "r9", "scheduledSendTime": 1792000000000i64, "title": "明日计划",
                "templateId": "t1", "templateName": "日报" })
    );
    let r = b.report().cancel_scheduled_report(" r9 ").await;
    assert_eq!(
        r.data.unwrap(),
        json!({ "success": true, "reportId": "r9", "cancelResult": "CANCELLED" })
    );
    let v = c.lock().unwrap();
    assert_eq!(
        (v[0].1.as_str(), &v[0].2),
        ("get_scheduled_reports", &json!({ "cursor": 0, "size": 10 }))
    );
    assert_eq!(
        (v[1].1.as_str(), &v[1].2),
        ("cancel_scheduled_report", &json!({ "reportId": "r9" }))
    );
}

#[tokio::test]
async fn scheduled_cancel_rejects_identity_mismatch() {
    let (b, _) = bot(|_, _| {
        Ok(json!({ "success": true, "cancelResult": "CANCELLED", "reportId": "other" }))
    });
    let r = b.report().cancel_scheduled_report("r9").await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("identity_mismatch"));
}

#[tokio::test]
async fn raw_reads() {
    let (b, c) = bot(|_, _| Ok(json!({ "success": true, "result": {} })));
    assert!(b.report().list_templates().await.ok);
    assert!(b.report().get_template("日报").await.ok);
    assert!(b.report().get_report("r1").await.ok);
    assert!(b.report().get_report_stats("r1").await.ok);
    assert!(!b.report().get_report(" ").await.ok);
    let v = c.lock().unwrap();
    let got: Vec<(&str, &Value)> = v.iter().map(|x| (x.1.as_str(), &x.2)).collect();
    assert_eq!(
        got,
        vec![
            ("get_available_report_templates", &json!({})),
            (
                "get_template_details_by_name",
                &json!({ "report_template_name": "日报" })
            ),
            ("get_report_entry_details", &json!({ "report_id": "r1" })),
            ("get_report_statistics_by_id", &json!({ "report_id": "r1" })),
        ]
    );
    assert!(v.iter().all(|x| x.0 == "report"));
}

#[tokio::test]
async fn submit_normalizes_contents_and_attaches_link() {
    let (b, c) = bot(|tool, _| {
        Ok(match tool {
            "create_report" => json!({ "success": true, "result": { "reportId": "r1" } }),
            _ => json!({ "success": true, "result": { "url": "dingtalk://report/r1" } }),
        })
    });
    let r = b
        .report().submit_report(ReportSubmitOptions {
            template_id: "T1".into(),
            contents: Some(json!([{ "key": "今日", "sort": 0, "content": "写代码", "contentType": "TEXT", "type": "text" }])),
            to_user_ids: vec!["u1, u2".into()],
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(tools(&c), ["create_report", "get_report_entry_details"]);
    let v = c.lock().unwrap();
    assert_eq!(
        v[0].2,
        json!({ "templateId": "T1", "ddFrom": "dws", "toChat": false, "toUserIds": ["u1", "u2"],
                "contents": [{ "key": "今日", "sort": "0", "content": "写代码", "contentType": "markdown", "type": "1" }] })
    );
    assert_eq!(v[1].2, json!({ "report_id": "r1" }));
    let d = r.data.unwrap();
    assert_eq!(d["dingtalkOpenUrl"], "dingtalk://report/r1");
    assert_eq!(d["result"]["url"], "dingtalk://report/r1");
}

#[tokio::test]
async fn submit_validation_file_and_scheduled_receipt() {
    let dir =
        std::env::temp_dir().join(format!("dingtalk-bot-report-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("c.json"),
        r#"[{"key":"附件","sort":"2","content":"","contentType":"origin","type":9}]"#,
    )
    .unwrap();
    let (b, c) = bot_in(dir, false, |_, _| Ok(json!({})));
    // 无接收人
    let r = b
        .report().submit_report(ReportSubmitOptions {
            template_id: "T1".into(),
            contents_file: Some("c.json".into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert!(c.lock().unwrap().is_empty());
    // 定时创建返回空响应 → 失败
    let r = b
        .report().submit_report(ReportSubmitOptions {
            template_id: "T1".into(),
            contents_file: Some("c.json".into()),
            to_user_ids: vec!["u1".into()],
            scheduled_send_time: Some("2026-10-21T09:00:00+08:00".into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("empty_tool_response"));
    let (_, t, a) = only(&c);
    assert_eq!(t, "create_report");
    assert_eq!(a["scheduledSendTime"], "2026-10-21T09:00:00+08:00");
    assert_eq!(a["contents"][0]["type"], "9");
    assert_eq!(a["contents"][0]["sort"], "2");
}

#[tokio::test]
async fn submit_respects_dry_run() {
    let (b, c) = bot_in(std::env::temp_dir(), true, |_, _| Ok(json!({})));
    let r = b
        .report().submit_report(ReportSubmitOptions {
            template_id: "T1".into(),
            contents: Some(json!([{ "key": "a", "sort": 1, "content": "x", "contentType": "markdown", "type": 1 }])),
            to_user_ids: vec!["u1".into()],
            ..Default::default()
        })
        .await;
    assert!(r.ok && r.dry_run);
    assert_eq!(r.arguments.unwrap()["templateId"], "T1");
    assert!(c.lock().unwrap().is_empty());
}
