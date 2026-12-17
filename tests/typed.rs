//! 带类型的返回值：into_result / parse / into_receipt / into_messages，以及枚举参数。

use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::*;
use serde_json::{json, Value};

type Respond = Box<dyn Fn(&str, &Value) -> Result<Value, DtError> + Send + Sync>;

struct Mock(Respond);

impl ToolCaller for Mock {
    fn call(&self, _product: &str, tool: &str, args: Value) -> ToolFuture {
        let r = (self.0)(tool, &args);
        Box::pin(async move { r })
    }
}

fn bot(dry_run: bool, f: impl Fn(&str, &Value) -> Result<Value, DtError> + Send + Sync + 'static) -> DingTalkBot {
    let b = DingTalkBot::with_caller(BotOptions { dry_run, ..Default::default() }, Arc::new(Mock(Box::new(f))));
    b.set_self_open_id(Some("DKself".into()));
    b.on(|_| {});
    b
}

#[tokio::test]
async fn receipt_without_wait() {
    let b = bot(false, |tool, _| match tool {
        "send_personal_message" => Ok(json!({ "result": { "openMessageId": "M1", "openConversationId": "C1" } })),
        _ => Ok(json!({})),
    });
    let r = b
        .send_text(&Target::Group("C1".into()), "hi", SendOptions::default())
        .await
        .into_receipt()
        .unwrap();
    assert_eq!(r.message_id.as_deref(), Some("M1"));
    assert_eq!(r.conversation_id.as_deref(), Some("C1"));
    assert!(!r.dry_run);
}

#[tokio::test]
async fn receipt_with_wait_delivery() {
    let b = bot(false, |tool, _| match tool {
        "send_personal_message" => Ok(json!({ "result": { "openTaskId": "T9" } })),
        "query_message_send_status" => Ok(json!({ "result": { "openMessageId": "M9", "sendStatus": "SUCCESS" } })),
        _ => Ok(json!({})),
    });
    let r = b
        .send_text(&Target::Group("cidG".into()), "hi", SendOptions { wait_delivery: true, ..Default::default() })
        .await
        .into_receipt()
        .unwrap();
    assert_eq!(r.message_id.as_deref(), Some("M9"));
    assert_eq!(r.conversation_id.as_deref(), Some("cidG"));
    assert_eq!(r.task_id.as_deref(), Some("T9"));
    assert_eq!(r.delivery_status.as_deref(), Some("delivered"));
    assert!(r.idempotency_key.is_some());
}

#[tokio::test]
async fn dry_run_receipt_is_empty_but_ok() {
    let b = bot(true, |_, _| Ok(json!({})));
    let r = b
        .send_text(&Target::Group("C1".into()), "hi", SendOptions::default())
        .await
        .into_receipt()
        .unwrap();
    assert!(r.dry_run);
    assert!(r.message_id.is_none());
}

#[tokio::test]
async fn failure_becomes_api_error() {
    let b = bot(false, |_, _| Err(DtError::business("没有权限").with_code("403")));
    let e = b
        .send_text(&Target::Group("C1".into()), "hi", SendOptions::default())
        .await
        .into_result()
        .unwrap_err();
    assert!(e.message.contains("没有权限"), "{e}");
    assert_eq!(e.code.as_deref(), Some("403"));
    assert_eq!(e.tool.as_deref(), Some("chat/send_personal_message"));
    // 可以转成 anyhow::Error 用 `?`
    let any: anyhow::Error = e.into();
    assert!(any.to_string().contains("403"));
}

#[tokio::test]
async fn messages_are_parsed() {
    let b = bot(false, |tool, _| match tool {
        "list_conversation_message_v2" => Ok(json!({ "messages": [
            { "openMessageId": "m1", "senderId": "u1", "senderName": "张三", "createTime": "2023-11-15 00:00:00", "content": "你好" }
        ], "hasMore": false })),
        _ => Ok(json!({})),
    });
    let page = b
        .get_messages(&Target::Group("cidG".into()), GetMessagesOptions { order: Some(SortOrder::Desc), no_reactions: true, ..Default::default() })
        .await
        .into_messages()
        .unwrap();
    assert_eq!(page.messages.len(), 1);
    let m = &page.messages[0];
    assert_eq!(m.message_id.as_deref(), Some("m1"));
    assert_eq!(m.text.as_deref(), Some("你好"));
    assert!(!page.has_more);
    assert!(page.extra.contains_key("count"));
}

#[tokio::test]
async fn partial_messages_are_kept_in_error() {
    // 补查表情失败：结果不完整，ok=false，但已拿到的消息仍可从 ApiError::partial 解析
    let b = bot(false, |tool, _| match tool {
        "list_conversation_message_v2" => Ok(json!({ "messages": [
            { "openMessageId": "m1", "senderId": "u1", "createTime": "2023-11-15 00:00:00", "content": "你好" }
        ], "hasMore": false })),
        _ => Ok(json!({})),
    });
    let e = b
        .get_messages(&Target::Group("cidG".into()), GetMessagesOptions::default())
        .await
        .into_messages()
        .unwrap_err();
    let page = MessagePage::from_value(e.partial.unwrap());
    assert_eq!(page.messages.len(), 1);
    assert!(page.extra["failures"].as_array().is_some_and(|f| !f.is_empty()));
}

#[tokio::test]
async fn parse_into_custom_struct() {
    #[derive(serde::Deserialize)]
    struct Profile {
        name: String,
    }
    let b = bot(false, |_, _| Ok(json!({ "name": "张三" })));
    let p: Profile = b.read("contact", "get_current_user_profile", Value::Null).await.parse().unwrap();
    assert_eq!(p.name, "张三");
    let e = b.read("contact", "x", Value::Null).await.parse::<Vec<String>>().unwrap_err();
    assert!(e.message.contains("无法解析"), "{e}");
}

#[tokio::test]
async fn handler_can_return_api_result() {
    let b = bot(false, |_, _| Err(DtError::business("发送失败")));
    let errors: Arc<Mutex<Vec<String>>> = Default::default();
    let e = errors.clone();
    b.on(move |ev| {
        if let BotEvent::Error(s) = ev {
            e.lock().unwrap().push(s.clone());
        }
    });
    b.fallback(|msg| async move { msg.reply("hi").await });
    b.dispatch(
        json!({ "event_id": "e1", "message_id": "m1", "conversation_id": "c1", "sender": "张三",
                "sender_open_dingtalk_id": "DKzhang", "content": "你好", "conversation_type": "1" }),
        "all-direct",
    )
    .await;
    let errors = errors.lock().unwrap().clone();
    assert!(errors.iter().any(|s| s.contains("发送失败")), "{errors:?}");
}

#[tokio::test]
async fn client_works_without_bot() {
    let calls: Arc<Mutex<Vec<String>>> = Default::default();
    let c2 = calls.clone();
    let client = Client::with_caller(
        BotOptions { dry_run: true, ..Default::default() },
        Arc::new(Mock(Box::new(move |tool, _| {
            c2.lock().unwrap().push(tool.to_string());
            Ok(json!({ "success": true, "result": [{ "userId": "u1", "name": "张三", "openDingTalkId": "Du1" }], "hasMore": false }))
        }))),
    );
    // 写操作受 dry_run 控制
    let r = client.send_text(&Target::Group("C1".into()), "hi", SendOptions::default()).await;
    assert!(r.ok && r.dry_run);
    // 产品接口挂在 Client 上
    let r = client.contact().search_users("张三").await;
    assert!(r.ok, "{:?}", r.error);
    assert!(calls.lock().unwrap().iter().all(|t| t != "send_personal_message"));
}

#[tokio::test]
async fn bot_shares_client_state() {
    let client = Client::with_caller(BotOptions { dry_run: true, ..Default::default() }, Arc::new(Mock(Box::new(|_, _| Ok(json!({}))))));
    let seen: Arc<Mutex<usize>> = Default::default();
    let s = seen.clone();
    client.on(move |ev| {
        if matches!(ev, BotEvent::Log(_)) {
            *s.lock().unwrap() += 1;
        }
    });
    client.set_self_open_id(Some("DKself".into()));
    let bot = DingTalkBot::from_client(client.clone());
    assert_eq!(bot.self_open_id().as_deref(), Some("DKself"));
    bot.send_text(&Target::Group("C1".into()), "hi", SendOptions::default()).await;
    assert_eq!(*seen.lock().unwrap(), 1);
}

#[test]
fn enums_parse_and_print() {
    assert_eq!("ALL-DIRECT".parse::<ListenKind>().unwrap(), ListenKind::AllDirect);
    assert_eq!(ListenKind::AtMe.to_string(), "at-me");
    assert_eq!(GroupType::External.as_str(), "EXTERNAL");
    let e = "x".parse::<SortOrder>().unwrap_err();
    assert!(e.message.contains("asc / desc"), "{}", e.message);
    let spec = ListenSpec::group_name("项目群");
    assert_eq!(spec.kind, ListenKind::Group);
    assert_eq!(spec.chat_query.as_deref(), Some("项目群"));
    assert_eq!(spec.events, vec![ListenEvent::Message]);
}
