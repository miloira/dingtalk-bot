//! im_ext.rs / event_ext.rs 新增操作的参数构造（假 ToolCaller，不联网、不发消息）。

use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::{
    AppEventSend, BotOptions, ChatSearchOptions, ConsumeSpec, DingTalkBot, EditMessageOptions,
    JoinAudit, RuleOptions, TextEmotion, ToolCaller,
};
use serde_json::{json, Value};

type Calls = Arc<Mutex<Vec<(String, String, Value)>>>;
type Respond = Box<dyn Fn(&str, &Value) -> Result<Value, DtError> + Send + Sync>;

struct Mock {
    calls: Calls,
    respond: Respond,
}

impl ToolCaller for Mock {
    fn call(&self, product: &str, tool: &str, args: Value) -> ToolFuture {
        self.calls.lock().unwrap().push((product.into(), tool.into(), args.clone()));
        let r = (self.respond)(tool, &args);
        Box::pin(async move { r })
    }
}

const CID: &str = "cidAAAABBBBCCCCDDDD";

fn bot(dry_run: bool, respond: impl Fn(&str, &Value) -> Result<Value, DtError> + Send + Sync + 'static) -> (DingTalkBot, Calls) {
    let calls: Calls = Default::default();
    let b = DingTalkBot::with_caller(
        BotOptions { dry_run, ..Default::default() },
        Arc::new(Mock { calls: calls.clone(), respond: Box::new(respond) }),
    );
    b.on(|_| {});
    (b, calls)
}

/// `list_messages_by_ids` 返回一条在 CID 里、发送人 DKsrc 的消息。
fn with_message(tool: &str) -> Result<Value, DtError> {
    if tool == "list_messages_by_ids" {
        return Ok(json!({ "result": { "messages": [{ "openMessageId": "m1", "openConversationId": CID, "senderOpenDingTalkId": "DKsrc" }] } }));
    }
    Ok(json!({ "success": true }))
}

fn last(c: &Calls) -> (String, String, Value) {
    c.lock().unwrap().last().cloned().unwrap()
}

#[tokio::test]
async fn edit_message_args_and_success_check() {
    let (b, calls) = bot(false, |t, _| with_message(t));
    let r = b.edit_message("m1", "## 新标题\n正文", EditMessageOptions::default()).await;
    assert!(r.ok, "{:?}", r.error);
    let (p, t, a) = last(&calls);
    assert_eq!((p.as_str(), t.as_str()), ("im", "edit_message"));
    assert_eq!(a["openConversationId"], CID);
    let content: Value = serde_json::from_str(a["content"].as_str().unwrap()).unwrap();
    assert_eq!(content, json!({ "text": "## 新标题\n正文", "title": "## 新标题" }));

    // 没有明确 success 时不算成功
    let (b, _) = bot(false, |t, _| if t == "edit_message" { Ok(json!({})) } else { with_message(t) });
    assert!(!b.edit_message("m1", "x", EditMessageOptions::default()).await.ok);
}

#[tokio::test]
async fn dry_run_does_not_call_write_tools() {
    let (b, calls) = bot(true, |t, _| with_message(t));
    let r = b.dismiss_group(CID).await;
    assert!(r.ok && r.dry_run);
    assert_eq!(r.tool.as_deref(), Some("im/dismiss_group"));
    assert_eq!(r.arguments.unwrap(), json!({ "openConversationId": CID }));
    b.clear_messages(CID).await;
    b.mute_conversation(CID, true).await;
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn conversation_and_message_writes() {
    let (b, calls) = bot(false, |t, _| with_message(t));
    b.mute_conversation(CID, false).await;
    assert_eq!(last(&calls).2, json!({ "openConversationId": CID, "cid": CID, "mute": false }));
    b.pin_message(CID, "m1").await;
    assert_eq!(last(&calls).1, "set_pin_message");
    b.top_message(CID, "m1").await;
    assert_eq!(last(&calls).2, json!({ "openConversationId": CID, "openMessageId": "m1" }));
    b.combine_forward(CID, ["m1", "m2", "m1"], "cidDEST000000").await;
    let (_, t, a) = last(&calls);
    assert_eq!(t, "combine_forward_messages");
    assert_eq!(a["srcOpenMessageIds"], json!(["m1", "m2"]));
    assert!(a["uuid"].as_str().unwrap().len() > 8);
    let e = TextEmotion { emotion_id: "e".into(), emotion_name: "赞".into(), text: "nice".into(), background_id: "im_bg_5".into() };
    b.add_text_emotion(CID, "m1", &e).await;
    assert_eq!(last(&calls).2["openMsgId"], "m1");
    b.add_conversation_to_category(CID, &[1, 2]).await;
    assert_eq!(last(&calls).2, json!({ "openConversationId": CID, "categoryIds": [1, 2] }));
    // 参数缺失时不调用
    let n = calls.lock().unwrap().len();
    assert!(!b.mute_conversation(" ", true).await.ok);
    assert!(!b.mute_group_members(CID, ["DKx"], true, None).await.ok);
    assert_eq!(calls.lock().unwrap().len(), n);
}

#[tokio::test]
async fn group_admin_and_owner_split_ids() {
    let (b, calls) = bot(false, |_, _| Ok(json!({})));
    // openDingTalkId 格式：D + base64（8 字节）
    let oid = "DAAAAAAAAAAA=".replace('=', "iE");
    b.set_group_admin(CID, [oid.as_str(), "007"], true).await;
    let a = last(&calls).2;
    assert_eq!(a["uids"], json!(["007"]));
    assert_eq!(a["openDingTalkIds"], json!([oid]));
    b.transfer_group_owner(CID, "007").await;
    assert_eq!(last(&calls).2["newOwnerUid"], "007");
}

#[tokio::test]
async fn batch_audit_join_validation() {
    let (b, calls) = bot(false, |_, _| Ok(json!({})));
    let ok = JoinAudit { apply_record_id: 1, status: "AuditApprove".into(), applicant: "u1".into(), inviter: "u2".into(), description: None };
    b.batch_audit_join_requests(CID, std::slice::from_ref(&ok)).await;
    assert_eq!(last(&calls).2["items"][0], json!({ "applyRecordId": 1, "status": "AuditApprove", "applicantUserId": "u1", "inviterUserId": "u2" }));
    let n = calls.lock().unwrap().len();
    let bad = JoinAudit { status: "AuditDelete".into(), ..ok.clone() };
    assert!(!b.batch_audit_join_requests(CID, &[bad]).await.ok);
    assert!(!b.batch_audit_join_requests(CID, &[ok.clone(), ok]).await.ok, "重复 applyRecordId");
    assert_eq!(calls.lock().unwrap().len(), n);
}

#[tokio::test]
async fn role_set_user_verifies_by_readback() {
    let (b, _) = bot(false, |t, _| match t {
        "query_custom_user_roles" => Ok(json!({ "result": { "roles": [{ "openRoleId": "r1" }] } })),
        _ => Ok(json!({ "success": true })),
    });
    let r = b.set_user_group_role(CID, "007", ["r1"]).await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(r.data.unwrap()["verified"], true);
    let r = b.set_user_group_role(CID, "007", ["r1", "r2"]).await;
    assert!(!r.ok, "回读不一致应失败");
}

#[tokio::test]
async fn chat_search_paginates() {
    let (b, calls) = bot(false, |_, a| {
        Ok(match a["cursor"].as_str() {
            Some("0") => json!({ "result": { "groups": [{ "openConversationId": "cid1aaaaaaaaa" }], "hasMore": true, "nextCursor": "c2" } }),
            _ => json!({ "result": { "groups": [{ "openConversationId": "cid2aaaaaaaaa" }], "hasMore": false } }),
        })
    });
    let r = b.search_groups(ChatSearchOptions { query: "项目".into(), page_all: true, ..Default::default() }).await;
    assert!(r.ok, "{:?}", r.error);
    let d = r.data.unwrap();
    assert_eq!(d["count"], 2);
    assert_eq!(d["complete"], true);
    assert_eq!(calls.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn reply_as_bot_and_send_status() {
    let (b, calls) = bot(false, |t, _| match t {
        "query_message_send_status" => Ok(json!({ "result": { "openMessageId": "m9", "openConversationId": CID } })),
        _ => with_message(t),
    });
    b.reply_as_bot("rc", "m1", "收到", dingtalk_bot::ReplyOptions::default()).await;
    let (p, t, a) = last(&calls);
    assert_eq!((p.as_str(), t.as_str()), ("bot", "send_robot_group_message"));
    assert_eq!(a["referenceOpenMessageId"], "m1");
    assert_eq!(a["srcMsgSendOpenDingTalkId"], "DKsrc");
    let r = b.get_message_send_status("task1").await;
    assert_eq!(r.data.unwrap()["readyForMessageActions"], true);
}

#[tokio::test]
async fn event_schema_and_send_dry_run() {
    let (b, _) = bot(true, |_, _| Ok(json!({})));
    let r = b.get_event_schema("user_meeting_invited", None).await;
    assert!(r.ok);
    assert!(r.data.unwrap()["flattenFields"].as_array().unwrap().iter().any(|f| f == "room_id"));
    assert!(!b.get_event_schema("user_meeting_invited", Some("3")).await.ok);
    let r = b
        .send_app_event(AppEventSend {
            event_key: "app_x".into(),
            event_id: "e1".into(),
            payload_schema_version: "1".into(),
            user_ids: vec!["u1".into()],
            payload: json!({ "k": 1 }),
            ..Default::default()
        })
        .await;
    assert!(r.ok && r.dry_run);
    assert_eq!(r.arguments.unwrap()["userIds"], json!(["u1"]));
}

#[tokio::test]
async fn consume_without_login_reports_exit() {
    // with_caller 构造的 bot 没有登录态：consume 应该报错退出，而不是 panic
    let (b, _) = bot(false, |_, _| Ok(json!({})));
    let states = Arc::new(Mutex::new(Vec::new()));
    let s2 = states.clone();
    b.on(move |ev| {
        if let dingtalk_bot::BotEvent::Listener(l) = ev {
            s2.lock().unwrap().push((l.kind.clone(), l.state));
        }
    });
    let mut spec = ConsumeSpec::new(["user_todo_task_create"]);
    spec.rule = RuleOptions { role_types: vec!["executor".into()], ..Default::default() };
    spec.label = Some("todo".into());
    b.consume(spec);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(states.lock().unwrap().iter().any(|(k, s)| k == "todo" && *s == "exit"));
}
