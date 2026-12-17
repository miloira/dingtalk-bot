//! api.rs 各操作的参数构造（假 ToolCaller，不联网）。

use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::{
    BotOptions, ChatMembersOptions, DingTalkBot, MyGroupsOptions, Target, ToolCaller,
    UnreadChatsOptions,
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
        self.calls
            .lock()
            .unwrap()
            .push((product.into(), tool.into(), args.clone()));
        let r = (self.respond)(tool, &args);
        Box::pin(async move { r })
    }
}

fn bot(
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
    b.on(|_| {});
    (b, calls)
}

#[tokio::test]
async fn unread_and_conversation_info() {
    let (b, calls) = bot(false, |_, _| Ok(json!({})));
    b.list_unread_chats(UnreadChatsOptions {
        count: Some(5),
        exclude_muted: true,
    })
    .await;
    b.get_conversation_info(&Target::Group("cid1".into())).await;
    assert!(!b.get_conversation_info(&Target::UserId("u".into())).await.ok);
    let c = calls.lock().unwrap();
    assert_eq!(c[0].1, "unread_message_conversation_list");
    assert_eq!(c[0].2, json!({ "count": 5, "excludeMuted": true }));
    assert_eq!(c[1].2, json!({ "openConversationId": "cid1" }));
    assert_eq!(c.len(), 2);
}

#[tokio::test]
async fn my_groups_page_all_follows_cursor() {
    let (b, calls) = bot(false, |_, a| {
        Ok(match a.get("cursor").and_then(Value::as_str) {
            None => {
                json!({ "result": [{ "openConversationId": "cid1" }], "hasMore": true, "nextCursor": "c2" })
            }
            Some(_) => json!({ "result": [{ "openConversationId": "cid2" }], "hasMore": false }),
        })
    });
    let r = b
        .list_my_groups(MyGroupsOptions {
            page_all: true,
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    assert_eq!(r.data.unwrap()["count"], 2);
    let c = calls.lock().unwrap();
    assert_eq!(c[0].2, json!({ "limit": 200 }));
    assert_eq!(c[1].2, json!({ "limit": 200, "cursor": "c2" }));
}

#[tokio::test]
async fn chat_members_users_and_bots() {
    let (b, calls) = bot(false, |tool, _| {
        Ok(match tool {
            "get_group_members" => {
                json!({ "result": [{ "openDingtalkId": "D1" }], "hasMore": false })
            }
            "list_group_bots" => json!({ "result": [{ "robotCode": "r1" }] }),
            _ => json!({}),
        })
    });
    let r = b
        .list_group_members("cidABCDEFGHIJK", ChatMembersOptions::default())
        .await;
    assert!(r.ok, "{:?}", r.error);
    let d = r.data.unwrap();
    assert_eq!(d["users"][0]["openDingtalkId"], "D1");
    assert_eq!(d["bots"][0]["robotCode"], "r1");
    let c = calls.lock().unwrap();
    assert_eq!(
        c[0].2,
        json!({ "openconversation_id": "cidABCDEFGHIJK", "cursor": "0" })
    );
    assert_eq!(c[1].0, "bot");
}

#[tokio::test]
async fn set_top_and_flags_are_batched_writes() {
    let (b, calls) = bot(false, |tool, a| {
        if tool == "list_messages_by_ids" {
            let id = a["openMsgIds"][0].clone();
            return Ok(
                json!({ "result": [{ "openMessageId": id, "openConversationId": "cidZ" }] }),
            );
        }
        Ok(json!({}))
    });
    let r = b.set_conversation_top(["cid1", "cid1", "cid2"], false).await;
    assert!(r.ok);
    let r = b.flag_messages(["m1"], None).await;
    assert!(r.ok);
    let c = calls.lock().unwrap();
    assert_eq!(
        c[0].2,
        json!({ "openConversationId": "cid1", "cid": "cid1", "top": false })
    );
    assert_eq!(
        c.iter().filter(|x| x.1 == "set_top_conversation").count(),
        2
    );
    let fav = c.iter().find(|x| x.1 == "add_message_favorite").unwrap();
    assert_eq!(
        fav.2,
        json!({ "openMessageId": "m1", "openConversationId": "cidZ" })
    );
}

#[tokio::test]
async fn set_top_rejects_empty_list() {
    let (b, calls) = bot(false, |_, _| Ok(json!({})));
    assert!(!b.set_conversation_top(Vec::<String>::new(), true).await.ok);
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn bot_and_webhook_dry_run() {
    let (b, calls) = bot(true, |_, _| panic!("dry_run"));
    let r = b
        .send_as_bot(
            "robot1",
            &dingtalk_bot::BotTarget {
                groups: vec!["cid1".into(), "cid2".into()],
                ..Default::default()
            },
            dingtalk_bot::BotContent::Markdown("周报\n内容".into()),
        )
        .await;
    assert!(r.ok && r.dry_run);
    let w = b
        .send_webhook(
            "tok",
            dingtalk_bot::WebhookContent::Text("hi".into()),
            dingtalk_bot::WebhookOptions {
                at_all: true,
                ..Default::default()
            },
        )
        .await;
    assert_eq!(
        w.arguments.unwrap(),
        json!({ "robotToken": "tok", "title": "hi", "text": "hi", "isAtAll": true })
    );
    assert!(calls.lock().unwrap().is_empty());
}
/// 批量撤回：没给会话 ID 时只查一次 list_messages_by_ids，各自带上自己的会话；查不到的单独失败。
#[tokio::test]
async fn recall_many_looks_up_messages_in_one_call() {
    let (b, calls) = bot(false, |tool, a| {
        if tool == "list_messages_by_ids" {
            let rows: Vec<Value> = a["openMsgIds"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|id| id.as_str() != Some("gone"))
                .map(|id| json!({ "openMessageId": id, "openConversationId": format!("c-{}", id.as_str().unwrap()) }))
                .collect();
            return Ok(json!({ "result": rows }));
        }
        Ok(json!({ "success": true }))
    });
    let r = b.recall_many(["m1", "m2", "gone"], None).await;
    assert!(!r.ok, "有一条查不到，整体应失败");
    let data = r.data.unwrap();
    assert_eq!(data["succeededCount"], 2);
    assert_eq!(data["failedCount"], 1);
    let c = calls.lock().unwrap();
    assert_eq!(c.iter().filter(|x| x.1 == "list_messages_by_ids").count(), 1);
    let recalls: Vec<&Value> = c.iter().filter(|x| x.1 == "recall_message").map(|x| &x.2).collect();
    assert_eq!(
        recalls,
        [
            &json!({ "openConversationId": "c-m1", "openMessageId": "m1" }),
            &json!({ "openConversationId": "c-m2", "openMessageId": "m2" }),
        ]
    );
}
