//! `ding` 产品（DING）移植的离线测试：假 ToolCaller，断言实际发出的 product / tool / 参数，不访问钉钉。
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::ding::*;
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

fn bot_dry(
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
    bot_dry(false, respond)
}

fn only(c: &Calls) -> (String, String, Value) {
    let v = c.lock().unwrap();
    assert_eq!(v.len(), 1, "calls: {v:?}");
    v[0].clone()
}

#[tokio::test]
async fn list_projects_and_paginates() {
    let (b, c) = bot(|_, _| {
        Ok(
            json!({ "success": true, "result": { "hasMore": true, "nextCursor": 7, "dingMessages": [
            { "openDingId": "d1", "dingContent": " 开会 ", "senderNick": "张三", "sendTime": "2026-03-10 10:00:00", "x": 1 }
        ] } }),
        )
    });
    let r = b.ding().list_dings(DingListOptions::default()).await;
    assert!(r.ok, "{r:?}");
    let (p, t, a) = only(&c);
    assert_eq!((p.as_str(), t.as_str()), ("im", "list_ding_messages"));
    assert_eq!(a, json!({ "type": "ALL" }));
    let d = r.data.unwrap();
    assert_eq!(
        d["messages"][0],
        json!({ "openDingId": "d1", "content": "开会", "senderNick": "张三", "sendTime": "2026-03-10 10:00:00" })
    );
    assert_eq!(d["complete"], false);
    assert_eq!(d["nextCursor"], "7");
}

#[tokio::test]
async fn list_rejects_stalled_cursor_and_bad_input() {
    let (b, c) = bot(|_, _| {
        Ok(
            json!({ "success": true, "result": { "hasMore": true, "nextCursor": 7,
            "dingMessages": [{ "openDingId": "d1" }] } }),
        )
    });
    let r = b
        .ding().list_dings(DingListOptions {
            cursor: Some(7),
            ding_type: Some("UNREAD".into()),
        })
        .await;
    assert_eq!(r.error_code.as_deref(), Some("stalled_cursor"));
    assert_eq!(only(&c).2, json!({ "type": "UNREAD", "cursor": 7 }));
    assert!(
        !b.ding().list_dings(DingListOptions {
            cursor: Some(-1),
            ..Default::default()
        })
        .await
        .ok
    );
    assert_eq!(c.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn list_requires_has_more() {
    let (b, _) = bot(|_, _| Ok(json!({ "success": true, "result": { "dingMessages": [] } })));
    let r = b.ding().list_dings(DingListOptions::default()).await;
    assert_eq!(r.error_code.as_deref(), Some("missing_pagination"));
}

#[tokio::test]
async fn receiver_status_checks_identity() {
    let (b, c) = bot(|_, a| {
        let id = a["openDingId"].as_str().unwrap().to_string();
        let echoed = if id == "d1" { "d1" } else { "zzz" };
        Ok(json!({ "success": true, "result": { "receivers": [
            { "openDingId": echoed, "confirmedStatus": 1, "receiverNick": "李四" }
        ] } }))
    });
    let r = b.ding().get_receiver_status(" d1 ").await;
    assert_eq!(
        r.data.unwrap(),
        json!({ "count": 1, "receivers": [{ "openDingId": "d1", "confirmedStatus": 1, "receiverNick": "李四" }] })
    );
    let r = b.ding().get_receiver_status("d2").await;
    assert_eq!(r.error_code.as_deref(), Some("identity_mismatch"));
    assert!(!b.ding().get_receiver_status("").await.ok);
    let v = c.lock().unwrap();
    assert_eq!(v.len(), 2);
    assert_eq!(
        (v[0].0.as_str(), v[0].1.as_str()),
        ("im", "list_ding_receiver_status")
    );
    assert_eq!(v[0].2, json!({ "openDingId": "d1" }));
}

#[tokio::test]
async fn send_personal_maps_remind_type() {
    let (b, c) = bot(|_, _| Ok(json!({ "success": true, "result": { "openDingId": "d9" } })));
    let r = b
        .ding().send_ding(DingSendPersonalOptions {
            users: vec!["o1,o2".into()],
            content: "请看".into(),
            remind_type: Some("sms".into()),
            uuid: Some("k1".into()),
        })
        .await;
    assert!(r.ok);
    let (p, t, a) = only(&c);
    assert_eq!((p.as_str(), t.as_str()), ("im", "send_personal_ding"));
    assert_eq!(
        a,
        json!({ "receiverOpenDingTalkIds": ["o1", "o2"], "content": "请看", "remindType": "SMS", "uuid": "k1" })
    );
    for o in [
        DingSendPersonalOptions {
            users: vec!["o1".into()],
            content: "x".into(),
            remind_type: Some("fax".into()),
            uuid: None,
        },
        DingSendPersonalOptions {
            users: vec![],
            content: "x".into(),
            ..Default::default()
        },
        DingSendPersonalOptions {
            users: vec!["o1".into()],
            content: " ".into(),
            ..Default::default()
        },
    ] {
        assert!(!b.ding().send_ding(o).await.ok);
    }
    assert_eq!(c.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn send_personal_respects_dry_run() {
    let (b, c) = bot_dry(true, |_, _| Ok(json!({})));
    let r = b
        .ding().send_ding(DingSendPersonalOptions {
            users: vec!["o1".into()],
            content: "x".into(),
            ..Default::default()
        })
        .await;
    assert!(r.ok && r.dry_run);
    assert_eq!(r.arguments.unwrap()["remindType"], "APP");
    assert!(c.lock().unwrap().is_empty());
}

#[tokio::test]
async fn send_by_message_enriches_receipt() {
    let (b, c) = bot(|_, _| Ok(json!({ "success": true, "result": { "openDingId": "d5" } })));
    let r = b
        .ding().send_ding_by_message(DingSendByMessageOptions {
            conversation_id: "cid1".into(),
            message_id: "mid1".into(),
            users: vec!["o1".into()],
            remind_type: Some("call".into()),
            uuid: None,
        })
        .await;
    assert!(r.ok, "{r:?}");
    let (p, t, a) = only(&c);
    assert_eq!((p.as_str(), t.as_str()), ("im", "send_ding_by_message"));
    assert_eq!(
        a,
        json!({ "openConversationId": "cid1", "openMessageId": "mid1", "receiverOpenDingTalkIds": ["o1"], "remindType": "PHONE" })
    );
    let res = &r.data.unwrap()["result"];
    assert_eq!(
        res["recallTarget"],
        json!({ "resourceType": "ding", "openDingId": "d5" })
    );
    assert_eq!(res["sourceMessageId"], "mid1");
    assert_eq!(res["sourceConversationId"], "cid1");
}

#[tokio::test]
async fn send_by_message_without_ding_id_fails() {
    let (b, _) = bot(|_, _| Ok(json!({ "success": true, "result": {} })));
    let r = b
        .ding().send_ding_by_message(DingSendByMessageOptions {
            conversation_id: "cid1".into(),
            message_id: "mid1".into(),
            users: vec!["o1".into()],
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("missing_ding_identity"));
}

#[tokio::test]
async fn recall_personal() {
    let (b, c) = bot(|_, _| Ok(json!({ "success": true })));
    assert!(b.ding().recall_ding("d1").await.ok);
    assert!(!b.ding().recall_ding("  ").await.ok);
    let (p, t, a) = only(&c);
    assert_eq!((p.as_str(), t.as_str()), ("im", "recall_personal_ding"));
    assert_eq!(a, json!({ "openDingId": "d1" }));
}

#[tokio::test]
async fn robot_send_and_recall() {
    let (b, c) = bot(|_, _| Ok(json!({ "success": true })));
    assert!(
        b.ding().send_robot_ding(DingRobotSendOptions {
            robot_code: Some("rc1".into()),
            users: vec!["u1, u2".into()],
            content: "紧急".into(),
            remind_type: Some("call".into()),
        })
        .await
        .ok
    );
    assert!(
        b.ding().send_robot_ding(DingRobotSendOptions {
            robot_code: Some("rc1".into()),
            users: vec!["u1".into()],
            content: "x".into(),
            remind_type: Some("unknown".into()),
        })
        .await
        .ok
    );
    assert!(b.ding().recall_robot_ding(Some("rc1"), "d1").await.ok);
    assert!(!b.ding().recall_robot_ding(Some("rc1"), "").await.ok);
    let v = c.lock().unwrap();
    assert_eq!(v.len(), 3);
    assert_eq!(
        (v[0].0.as_str(), v[0].1.as_str()),
        ("ding", "send_ding_message")
    );
    assert_eq!(
        v[0].2,
        json!({ "robotCode": "rc1", "remindType": 3, "receiverUserIdList": ["u1", "u2"], "content": "紧急" })
    );
    assert_eq!(v[1].2["remindType"], 1);
    assert_eq!(
        (v[2].0.as_str(), v[2].1.as_str()),
        ("ding", "recall_ding_message")
    );
    assert_eq!(v[2].2, json!({ "robotCode": "rc1", "openDingId": "d1" }));
}
