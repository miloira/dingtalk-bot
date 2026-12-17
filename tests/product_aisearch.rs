//! `aisearch` 产品移植的离线测试：假 ToolCaller，断言实际发出的 product / tool / 参数与证据元数据。
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::aisearch::*;
use dingtalk_bot::*;
use serde_json::{json, Value};

type Calls = Arc<Mutex<Vec<(String, String, Value)>>>;
type Respond = Box<dyn Fn(&str, &str, &Value) -> Result<Value, DtError> + Send + Sync>;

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
        let r = (self.respond)(product, tool, &args);
        Box::pin(async move { r })
    }
}

fn bot(
    f: impl Fn(&str, &str, &Value) -> Result<Value, DtError> + Send + Sync + 'static,
) -> (DingTalkBot, Calls) {
    let calls: Calls = Default::default();
    let b = DingTalkBot::with_caller(
        BotOptions {
            cwd: std::env::temp_dir(),
            ..Default::default()
        },
        Arc::new(Mock {
            calls: calls.clone(),
            respond: Box::new(f),
        }),
    );
    b.on(|_| {});
    (b, calls)
}

fn calls(c: &Calls) -> Vec<(String, String, Value)> {
    c.lock().unwrap().clone()
}

fn now_cn() -> chrono::DateTime<chrono::FixedOffset> {
    chrono::Utc::now().with_timezone(&chrono::FixedOffset::east_opt(8 * 3600).unwrap())
}

#[tokio::test]
async fn person_search_adds_evidence() {
    let (b, c) = bot(|_, _, _| {
        Ok(json!({ "success": true, "result": [
            { "title": "张三", "meta": { "name": "张三", "nick": "三哥" }, "userId": "u1" },
            { "title": "李四" } ] }))
    });
    let r = b.aisearch().search_people_atomic("张三", ["name, department"]).await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        calls(&c),
        vec![(
            "aisearch".into(),
            "enterprise_person_search".into(),
            json!({ "keyword": "张三", "dimension": ["name", "department"] })
        )]
    );
    let d = r.data.unwrap();
    assert_eq!(d["searchEvidence"]["returnedCandidateCount"], 2);
    assert_eq!(d["searchEvidence"]["exactAliasContainsCount"], 1);
    assert_eq!(
        d["result"][0]["_searchEvidence"]["aliases"],
        json!(["张三", "三哥"])
    );
    assert_eq!(
        d["result"][0]["_searchEvidence"]["identityRefs"],
        json!([{ "domain": "contact.userId", "value": "u1" }])
    );
    // 维度默认 all
    b.aisearch().search_people_atomic("x", Vec::<String>::new()).await;
    assert_eq!(calls(&c)[1].2["dimension"], json!(["all"]));
    assert!(!b.aisearch().search_people_atomic("", ["all"]).await.ok);
}

#[tokio::test]
async fn person_supervisor_relation() {
    let (b, c) = bot(|_, _, a| {
        if a["keyword"] == "张三" {
            Ok(
                json!({ "success": true, "result": [{ "title": "张三", "meta": { "supervisor": "王五" } }] }),
            )
        } else {
            Ok(json!({ "success": true, "result": [] }))
        }
    });
    let r = b.aisearch().search_people_atomic("张三的上级", ["supervisor"]).await;
    let cs = calls(&c);
    assert_eq!(cs.len(), 2);
    assert_eq!(cs[1].2, json!({ "keyword": "张三", "dimension": ["name"] }));
    let d = r.data.unwrap();
    assert_eq!(d["resolvedRelation"]["supervisor"], "王五");
    assert_eq!(d["resolvedRelation"]["target"], "张三");
}

#[tokio::test]
async fn enterprise_search_args_and_compaction() {
    let (b, c) = bot(|_, _, _| {
        Ok(json!({ "success": true, "result": [
            { "sourceType": "im", "title": "发版群", "snippet": "今天发版" },
            { "sourceType": "im", "title": "a", "snippet": "无关1" },
            { "sourceType": "mail", "title": "b", "snippet": "无关" },
            { "sourceType": "mail", "title": "c", "snippet": "无关" },
            { "sourceType": "mail", "title": "d", "snippet": "无关" },
            { "sourceType": "mail", "title": "e", "snippet": "无关" } ] }))
    });
    let r = b
        .aisearch().search_enterprise_atomic(EnterpriseSearchOptions {
            queries: vec!["发版".into()],
            types: vec!["im,doc".into(), "mail".into()],
            time_range: Some("未知时间".into()),
        })
        .await;
    assert_eq!(
        calls(&c),
        vec![(
            "aisearch".into(),
            "search_enterprise".into(),
            json!({ "queries": ["发版"], "searchTypes": ["im", "document", "mail"], "timeRange": "未知时间" })
        )]
    );
    let d = r.data.unwrap();
    let res = d["result"].as_array().unwrap();
    // im 有证据 → 无证据的 im 被丢；mail 无任何证据 → 保留 3 个示例
    assert_eq!(res.len(), 4);
    assert_eq!(
        res[0]["_searchEvidence"]["queryMatch"],
        "text_evidence_present"
    );
    let ev = &d["searchEvidence"];
    assert_eq!(ev["delivery"]["omittedUnverifiedCandidateCount"], 2);
    assert_eq!(ev["returnedItemCount"], 6);
    assert_eq!(
        ev["sources"],
        json!([
            { "sourceType": "im", "requested": true, "status": "items_returned", "itemCount": 2 },
            { "sourceType": "document", "requested": true, "status": "no_returned_items", "itemCount": 0 },
            { "sourceType": "mail", "requested": true, "status": "items_returned", "itemCount": 4 }
        ])
    );
    assert_eq!(ev["requestConstraints"]["timeRange"], "未知时间");
}

#[tokio::test]
async fn enterprise_defaults_and_null_queries() {
    let (b, c) = bot(|_, _, _| Ok(json!({ "success": true, "result": [] })));
    let r = b
        .aisearch().search_enterprise_atomic(EnterpriseSearchOptions::default())
        .await;
    assert_eq!(
        calls(&c)[0].2,
        json!({ "queries": null, "searchTypes": ["all"] })
    );
    let d = r.data.unwrap();
    assert_eq!(
        d["searchEvidence"]["requestConstraints"]["queries"],
        Value::Null
    );
    assert_eq!(d["searchEvidence"]["sources"], json!([]));
}

#[tokio::test]
async fn enterprise_resolves_unique_exact_candidates() {
    let (b, c) = bot(|p, t, _| match (p, t) {
        ("aisearch", _) => Ok(json!({ "success": true, "result": [
            { "sourceType": "doc", "title": "《智能化方案》", "nodeId": "n1", "meta": { "doc_type": "adoc" } },
            { "sourceType": "todo", "title": "智能化方案", "url": "https://t.cn/todo?taskId=T9" },
            { "sourceType": "minute", "title": "智能化方案", "meta": { "summary": "纪要" } } ] })),
        ("doc", "get_document_content") => Ok(json!({ "success": true, "markdown": "正文" })),
        ("todo", "get_todo_detail") => Err(DtError::business("no perm")),
        _ => Ok(json!({ "success": true })),
    });
    let r = b
        .aisearch().search_enterprise_atomic(EnterpriseSearchOptions {
            queries: vec!["智能化方案".into()],
            types: vec!["document".into(), "todo".into(), "minute".into()],
            ..Default::default()
        })
        .await;
    let cs = calls(&c);
    assert_eq!(
        cs[1],
        (
            "doc".into(),
            "get_document_content".into(),
            json!({ "nodeId": "n1" })
        )
    );
    assert_eq!(
        cs[2],
        (
            "todo".into(),
            "get_todo_detail".into(),
            json!({ "taskId": "T9" })
        )
    );
    assert_eq!(cs.len(), 3);
    let d = r.data.unwrap();
    let res = d["result"].as_array().unwrap();
    assert_eq!(res[0]["resolvedDetail"]["status"], "resolved");
    assert_eq!(
        res[0]["_searchEvidence"]["contentKind"],
        "resolved_original_object"
    );
    assert_eq!(res[1]["resolvedDetail"]["status"], "failed");
    assert_eq!(res[2]["resolvedDetail"]["source"], "minute.summary");
}

#[tokio::test]
async fn enterprise_calendar_fallback_and_time_evidence() {
    let today = now_cn().format("%Y-%m-%d").to_string();
    let (b, c) = bot(move |p, _, _| match p {
        "aisearch" => Ok(json!({ "success": true, "result": [
            { "sourceType": "im", "title": "x", "snippet": "周会", "date": "2001-01-01 10:00:00" } ] })),
        "calendar" => Ok(json!({ "success": true, "result": { "events": [
            { "id": "e1", "summary": "周会", "start": { "dateTime": "t" } }, { "id": "e2", "summary": "别的" } ] } })),
        _ => unreachable!(),
    });
    let r = b
        .aisearch().search_enterprise_atomic(EnterpriseSearchOptions {
            queries: vec!["周会".into()],
            types: vec!["all".into()],
            time_range: Some("今天".into()),
        })
        .await;
    let cs = calls(&c);
    assert_eq!(cs[1].0, "calendar");
    assert_eq!(cs[1].1, "list_calendar_events");
    assert_eq!(cs[1].2["limit"], 100);
    let start = cs[1].2["startTime"].as_i64().unwrap();
    let day = chrono::NaiveDate::parse_from_str(&today, "%Y-%m-%d")
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc()
        .timestamp_millis()
        - 8 * 3600 * 1000;
    assert_eq!(start, day);
    let d = r.data.unwrap();
    let res = d["result"].as_array().unwrap();
    // im 候选日期在范围外被丢弃，只剩补进来的日程
    assert_eq!(res.len(), 1);
    assert_eq!(
        res[0]["meta"],
        json!({ "eventId": "e1", "nativeFallback": true })
    );
    assert_eq!(d["searchEvidence"]["delivery"]["omittedOutOfRangeCount"], 1);
}

#[tokio::test]
async fn behavior_resolves_messages() {
    let (b, c) = bot(|p, t, a| match (p, t) {
        ("aisearch", "search_enterprise_behavior") => Ok(json!({ "success": true, "result": [
            { "sourceType": "im", "title": "群", "snippet": "..." } ] })),
        ("aisearch", "enterprise_person_search") => {
            assert_eq!(a, &json!({ "keyword": "汐峰", "dimension": ["name"] }));
            Ok(
                json!({ "success": true, "result": [{ "title": "汐峰", "meta": { "name": "王汐峰" } }] }),
            )
        }
        ("chat", "search_messages_by_time_range") => {
            Ok(json!({ "success": true, "result": { "messages": [
            { "sender": "汐峰", "text": "发版完成", "messageId": "m1", "time": "2000-01-01 00:00:00" },
            { "sender": "汐峰", "text": "发版完成", "messageId": "m2" },
            { "sender": "别人", "text": "发版", "messageId": "m3" },
            { "sender": "汐峰", "text": "吃饭", "messageId": "m4" } ] } }))
        }
        _ => unreachable!("{p}/{t}"),
    });
    let r = b
        .aisearch().search_behaviors_atomic(BehaviorSearchOptions {
            queries: vec!["发版".into()],
            types: vec!["im".into()],
            behavior_type: Some("send".into()),
            direction: Some("汐峰->我".into()),
            time_range: Some("本周".into()),
            ..Default::default()
        })
        .await;
    let cs = calls(&c);
    assert_eq!(
        cs[0].2,
        json!({ "queries": ["发版"], "searchTypes": ["im"], "behaviorType": "send", "timeRange": "本周", "direction": "汐峰->我" })
    );
    assert_eq!(cs[2].0, "chat");
    assert_eq!(cs[2].2["limit"], 100);
    assert_eq!(cs[2].2["cursor"], "0");
    let d = r.data.unwrap();
    let ev = &d["resolvedMessageEvidence"];
    assert_eq!(ev["status"], "resolved");
    assert_eq!(ev["identity"]["aliases"], json!(["王汐峰", "汐峰"]));
    // m1 超出本周被过滤，m3 发送者不匹配，m4 不含关键词
    assert_eq!(ev["messageCount"], 1);
    assert_eq!(ev["messages"][0]["messageId"], "m2");
    assert_eq!(d["result"], json!([]));
    assert_eq!(
        d["searchEvidence"]["delivery"]["action"],
        "answer_from_resolved_messages"
    );
    assert_eq!(
        d["searchEvidence"]["requestConstraints"]["behaviorType"],
        "send"
    );
}

#[tokio::test]
async fn behavior_defaults() {
    let (b, c) = bot(|_, _, _| Ok(json!({ "success": true, "result": [] })));
    b.aisearch().search_behaviors_atomic(BehaviorSearchOptions::default()).await;
    assert_eq!(
        calls(&c),
        vec![(
            "aisearch".into(),
            "search_enterprise_behavior".into(),
            json!({ "queries": null, "searchTypes": ["all"], "behaviorType": "all" })
        )]
    );
}

#[tokio::test]
async fn search_person_shortcut_strict() {
    let (b, c) = bot(|_, _, _| {
        Ok(json!({ "success": true, "result": [
            { "sourceType": " person ", "userId": " u1 ", "url": "", "name": "张三" } ] }))
    });
    let r = b.aisearch().search_people("张三", ["name,duty"]).await;
    assert_eq!(
        calls(&c),
        vec![(
            "aisearch".into(),
            "enterprise_person_search".into(),
            json!({ "keyword": "张三", "dimension": ["name", "duty"] })
        )]
    );
    assert_eq!(
        r.data.unwrap(),
        json!({ "count": 1, "matches": [{ "sourceType": "person", "userId": "u1", "name": "张三" }] })
    );
    assert_eq!(
        b.aisearch().search_people("x", ["all", "name"])
            .await
            .error_code
            .as_deref(),
        Some("conflicting_selector")
    );
    assert_eq!(
        b.aisearch().search_people("x", ["foo"])
            .await
            .error_code
            .as_deref(),
        Some("invalid_selector")
    );
    assert!(!b.aisearch().search_people(" ", ["all"]).await.ok);
    assert_eq!(calls(&c).len(), 1);
}

#[tokio::test]
async fn search_person_shortcut_rejects_bad_items() {
    let (b, _) = bot(|_, _, _| {
        Ok(json!({ "success": true, "result": [{ "sourceType": "doc", "url": "x" }] }))
    });
    let r = b.aisearch().search_people("x", Vec::<String>::new()).await;
    assert_eq!(r.error_code.as_deref(), Some("unexpected_item_source"));
    let (b, _) = bot(|_, _, _| {
        Ok(json!({ "success": true, "result": [{ "sourceType": "person", "name": "无 ID" }] }))
    });
    let r = b.aisearch().search_people("x", Vec::<String>::new()).await;
    assert_eq!(r.error_code.as_deref(), Some("missing_item_identity"));
}

#[tokio::test]
async fn unavailable_shortcuts_validate_without_calling() {
    let (b, c) = bot(|_, _, _| Ok(json!({ "success": true })));
    let r = b
        .aisearch().search_enterprise(EnterpriseSearchOptions {
            queries: vec!["发布方案".into()],
            ..Default::default()
        })
        .await;
    assert_eq!(r.error_code.as_deref(), Some("capability_unavailable"));
    let r = b
        .aisearch().search_enterprise(EnterpriseSearchOptions {
            queries: vec!["x".into()],
            types: vec!["mail".into()],
            ..Default::default()
        })
        .await;
    assert_eq!(r.error_code.as_deref(), Some("unsupported_search_type"));
    let r = b
        .aisearch().search_behaviors(BehaviorSearchOptions {
            types: vec!["mail".into()],
            chat_scope: Some("群".into()),
            ..Default::default()
        })
        .await;
    assert_eq!(r.error_code.as_deref(), Some("invalid_chat_scope"));
    let r = b
        .aisearch().search_behaviors(BehaviorSearchOptions::default())
        .await;
    assert_eq!(r.error_code.as_deref(), Some("capability_unavailable"));
    assert!(calls(&c).is_empty());
}
