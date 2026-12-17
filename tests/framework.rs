//! 离线测试：用假的 ToolCaller / dry_run + dispatch 注入事件，不联网、不发消息。
//! 运行：cargo test

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::guards::{self, RateLimit};
use dingtalk_bot::{BotEvent, BotOptions, DingTalkBot, SendOptions, Target, ToolCaller};
use regex::Regex;
use serde_json::{json, Value};

const SELF: &str = "DKself";
static SEQ: AtomicUsize = AtomicUsize::new(0);

fn ev(over: Value) -> Value {
    let n = SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let mut base = json!({
        "event_id": format!("e{n}"), "message_id": format!("m{n}"), "conversation_id": "cidX",
        "sender": "张三", "sender_open_dingtalk_id": "DKzhang", "content": "你好"
    });
    for (k, v) in over.as_object().unwrap() {
        base[k] = v.clone();
    }
    base
}

type Logs = Arc<Mutex<Vec<Value>>>;
type Calls = Arc<Mutex<Vec<(String, String, Value)>>>;

/// 记录所有调用；`respond` 决定返回值。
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

fn mock(
    respond: impl Fn(&str, &str, &Value) -> Result<Value, DtError> + Send + Sync + 'static,
) -> (Arc<dyn ToolCaller>, Calls) {
    let calls: Calls = Default::default();
    (
        Arc::new(Mock {
            calls: calls.clone(),
            respond: Box::new(respond),
        }),
        calls,
    )
}

fn opts(dry_run: bool) -> BotOptions {
    BotOptions {
        dry_run,
        ..Default::default()
    }
}

fn attach(bot: &DingTalkBot) -> Logs {
    bot.set_self_open_id(Some(SELF.into()));
    let logs: Logs = Default::default();
    let l = logs.clone();
    bot.on(move |e| {
        if let BotEvent::Log(r) = e {
            l.lock().unwrap().push(r.clone());
        }
    });
    logs
}

/// dry_run 模式的 bot：调用任何工具都 panic。
fn dry_bot() -> (DingTalkBot, Logs) {
    let (caller, _) = mock(|_, t, _| panic!("dry_run 不应调用工具 {t}"));
    let bot = DingTalkBot::with_caller(opts(true), caller);
    let logs = attach(&bot);
    (bot, logs)
}

/// 真实执行模式，假 caller 记录参数；`list_messages_by_ids` 返回一条源消息。
fn recording_bot() -> (DingTalkBot, Calls) {
    let (caller, calls) = mock(|_, tool, args| {
        if tool == "list_messages_by_ids" {
            let id = args["openMsgIds"][0].as_str().unwrap().to_string();
            return Ok(
                json!({ "result": [{ "openMessageId": id, "openConversationId": "cidG", "senderOpenDingTalkId": "DKsrc" }] }),
            );
        }
        Ok(json!({ "success": true }))
    });
    let bot = DingTalkBot::with_caller(opts(false), caller);
    attach(&bot);
    (bot, calls)
}

fn dir_eq(logs: &Logs, dir: &str, field: &str) -> Vec<String> {
    logs.lock()
        .unwrap()
        .iter()
        .filter(|r| r["dir"] == dir)
        .map(|r| r[field].as_str().unwrap_or_default().to_string())
        .collect()
}

fn inner(args: &Value) -> Value {
    serde_json::from_str(args["content"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn hear_matches_in_order_and_sets_captures() {
    let (bot, logs) = dry_bot();
    bot.hear(Regex::new(r"^查(.+)").unwrap(), |m| async move {
        m.reply(&format!("查:{}", m.cap(1))).await;
    });
    bot.hear("查", |m| async move {
        m.reply("不应命中").await;
    });
    bot.fallback(|m| async move {
        m.reply("兜底").await;
    });
    bot.dispatch(ev(json!({ "content": "查天气" })), "all-direct")
        .await;
    bot.dispatch(ev(json!({ "content": "随便" })), "all-direct")
        .await;
    assert_eq!(dir_eq(&logs, "out", "reply"), ["查:天气", "兜底"]);
}

#[tokio::test]
async fn direct_reply_targets_sender_group_reply_targets_conversation() {
    let (bot, calls) = recording_bot();
    bot.fallback(|m| async move {
        m.reply("ok").await;
    });
    bot.dispatch(ev(json!({})), "all-direct").await;
    bot.dispatch(ev(json!({})), "all-group").await;
    let calls = calls.lock().unwrap();
    let (p, t, a) = &calls[0];
    assert_eq!((p.as_str(), t.as_str()), ("chat", "send_personal_message"));
    assert_eq!(a["receiverOpenDingTalkId"], "DKzhang");
    assert_eq!(a["msgType"], "text");
    assert_eq!(inner(a)["content"], "ok");
    assert!(a.get("clawType").is_none(), "ai_tag 默认关闭");
    assert!(a["uuid"].as_str().unwrap().starts_with("dtbot-"));
    assert_eq!(calls[1].2["openConversationId"], "cidX");
}

#[tokio::test]
async fn self_direct_message_reply_goes_to_conversation_not_self() {
    let (caller, calls) = mock(|_, _, _| Ok(json!({})));
    let bot = DingTalkBot::with_caller(
        BotOptions {
            handle_self: true,
            ..opts(false)
        },
        caller,
    );
    attach(&bot);
    bot.fallback(|m| async move {
        m.reply("ok").await;
    });
    bot.dispatch(
        ev(json!({ "sender_open_dingtalk_id": SELF, "conversation_id": "cidDM" })),
        "all-direct",
    )
    .await;
    let c = calls.lock().unwrap();
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].2["openConversationId"], "cidDM");
    assert!(c[0].2.get("receiverOpenDingTalkId").is_none());
}

#[tokio::test]
async fn self_messages_and_duplicates_are_filtered() {
    let (bot, logs) = dry_bot();
    let handled = Arc::new(AtomicUsize::new(0));
    let h = handled.clone();
    bot.fallback(move |_| {
        let h = h.clone();
        async move {
            h.fetch_add(1, Ordering::SeqCst);
        }
    });
    bot.dispatch(ev(json!({ "sender_open_dingtalk_id": SELF })), "all-direct")
        .await;
    let dup = ev(json!({}));
    bot.dispatch(dup.clone(), "all-direct").await;
    bot.dispatch(dup, "all-direct").await;
    assert_eq!(handled.load(Ordering::SeqCst), 1);
    assert_eq!(
        dir_eq(&logs, "skip", "reason"),
        ["self-message", "duplicate"]
    );
}

#[tokio::test]
async fn reaction_and_recall_are_emitted_not_routed() {
    let (bot, _) = dry_bot();
    let seen: Arc<Mutex<Vec<String>>> = Default::default();
    let s = seen.clone();
    bot.on(move |e| match e {
        BotEvent::Reaction(m) | BotEvent::Recall(m) => {
            s.lock().unwrap().push(m.msg_type.as_str().into())
        }
        _ => {}
    });
    let s = seen.clone();
    bot.fallback(move |_| {
        let s = s.clone();
        async move { s.lock().unwrap().push("routed".into()) }
    });
    bot.dispatch(
        ev(json!({ "content": null, "operator_open_dingtalk_id": "DKzhang", "reaction_name": "赞", "operation_type": "add" })),
        "all-direct",
    )
    .await;
    bot.dispatch(
        ev(json!({ "content": null, "recaller_open_dingtalk_id": "DKzhang" })),
        "all-direct",
    )
    .await;
    assert_eq!(*seen.lock().unwrap(), ["reaction", "recall"]);
}

#[tokio::test]
async fn middleware_skip_is_logged_and_rate_limit_counts_only_replies() {
    let (bot, logs) = dry_bot();
    bot.middleware(guards::block_name_keywords(["通知"]));
    bot.middleware(guards::rate_limit(RateLimit {
        cooldown_seconds: 60,
        ..Default::default()
    }));
    bot.hear("静默", |_| async {});
    bot.fallback(|m| async move {
        m.reply("hi").await;
    });
    bot.dispatch(ev(json!({ "sender": "系统通知" })), "all-direct")
        .await;
    bot.dispatch(ev(json!({ "content": "静默" })), "all-direct")
        .await;
    bot.dispatch(ev(json!({})), "all-direct").await;
    bot.dispatch(ev(json!({})), "all-direct").await;
    let seq: Vec<String> = logs
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r["dir"] != "in")
        .map(|r| {
            if r["dir"] == "skip" {
                r["reason"].as_str().unwrap().to_string()
            } else {
                "out".into()
            }
        })
        .collect();
    assert_eq!(seq, ["sender-name-blocked", "out", "cooldown"]);
}

#[tokio::test]
async fn rate_limit_blocks_concurrent_messages_from_same_sender() {
    let (bot, logs) = dry_bot();
    bot.middleware(guards::rate_limit(RateLimit {
        cooldown_seconds: 60,
        ..Default::default()
    }));
    bot.fallback(|m| async move {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        m.reply("hi").await;
    });
    let (a, b) = (ev(json!({})), ev(json!({})));
    tokio::join!(bot.dispatch(a, "all-direct"), bot.dispatch(b, "all-direct"));
    assert_eq!(dir_eq(&logs, "out", "reply"), ["hi"]);
    assert_eq!(dir_eq(&logs, "skip", "reason"), ["cooldown"]);
}

#[tokio::test]
async fn rate_limit_releases_slot_when_handler_does_not_reply() {
    let (bot, logs) = dry_bot();
    bot.middleware(guards::rate_limit(RateLimit {
        cooldown_seconds: 60,
        ..Default::default()
    }));
    bot.hear("静默", |_| async {});
    bot.hear("崩", |_| async {
        if true {
            panic!("boom")
        }
    });
    bot.fallback(|m| async move {
        m.reply("hi").await;
    });
    bot.dispatch(ev(json!({ "content": "静默" })), "all-direct")
        .await;
    bot.dispatch(ev(json!({ "content": "崩" })), "all-direct")
        .await;
    bot.dispatch(ev(json!({})), "all-direct").await;
    assert_eq!(dir_eq(&logs, "out", "reply"), ["hi"]);
    assert!(dir_eq(&logs, "skip", "reason").is_empty());
}

#[tokio::test]
async fn message_actions_build_correct_args() {
    let (bot, calls) = recording_bot();
    let o = dingtalk_bot::ReplyOptions {
        conversation_id: Some("cidG".into()),
        ..Default::default()
    };
    assert!(bot.reply("m1", "hi", o).await.ok);
    bot.add_reaction("cidG", "m1", "赞").await;
    bot.recall("m1", Some("cidG")).await;
    bot.forward("m1", "cidA", "cidB").await;
    bot.mark_read("cidG", "m1").await;
    let c = calls.lock().unwrap();
    let tools: Vec<String> = c.iter().map(|(p, t, _)| format!("{p}/{t}")).collect();
    assert_eq!(
        tools,
        [
            "im/list_messages_by_ids",
            "chat/send_personal_message",
            "im/add_emoji_reaction",
            "im/recall_message",
            "im/forward_message",
            "im/mark_message_read"
        ]
    );
    let reply = &c[1].2;
    assert_eq!(reply["msgType"], "reply");
    assert_eq!(reply["openConversationId"], "cidG");
    let q = inner(reply);
    assert_eq!(q["referenceOpenMessageId"], "m1");
    assert_eq!(q["srcMsgSendOpenDingTalkId"], "DKsrc");
    assert_eq!(q["replyMsgType"], "text");
    assert_eq!(
        c[2].2,
        json!({ "openConversationId": "cidG", "openMsgId": "m1", "emojiName": "赞" })
    );
    assert_eq!(
        c[3].2,
        json!({ "openConversationId": "cidG", "openMessageId": "m1" })
    );
    assert!(Regex::new(r"^fwd-[0-9a-f]{24}$")
        .unwrap()
        .is_match(c[4].2["uuid"].as_str().unwrap()));
    assert_eq!(c[4].2["srcOpenCid"], "cidA");
    assert_eq!(c[4].2["destOpenCid"], "cidB");
}

#[tokio::test]
async fn recall_without_conversation_looks_up_source_message() {
    let (bot, calls) = recording_bot();
    assert!(bot.recall("m9", None).await.ok);
    let c = calls.lock().unwrap();
    assert_eq!(c[0].1, "list_messages_by_ids");
    assert_eq!(c[1].2["openConversationId"], "cidG");
}

#[tokio::test]
async fn reply_rejects_conversation_mismatch() {
    let (bot, calls) = recording_bot();
    bot.on(|_| {});
    let r = bot
        .reply(
            "m1",
            "hi",
            dingtalk_bot::ReplyOptions {
                conversation_id: Some("cidOther".into()),
                ..Default::default()
            },
        )
        .await;
    assert!(!r.ok);
    assert_eq!(calls.lock().unwrap().len(), 1, "不应发送");
}

#[tokio::test]
async fn multiple_replies_in_one_handler_use_distinct_idempotency_keys() {
    let (bot, calls) = recording_bot();
    bot.fallback(|m| async move {
        m.reply("1").await;
        m.reply("2").await;
        m.quote("3").await;
    });
    // 假 caller 的源消息在 cidG
    bot.dispatch(ev(json!({ "conversation_id": "cidG" })), "all-direct")
        .await;
    let keys: std::collections::HashSet<String> = calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, t, _)| t == "send_personal_message")
        .map(|(_, _, a)| a["uuid"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(keys.len(), 3);
}

#[tokio::test]
async fn same_event_redelivered_reuses_idempotency_key() {
    let (b1, c1) = recording_bot();
    let (b2, c2) = recording_bot();
    for b in [&b1, &b2] {
        b.fallback(|m| async move {
            m.reply("x").await;
        });
    }
    let e = ev(json!({}));
    b1.dispatch(e.clone(), "all-direct").await;
    b2.dispatch(e, "all-direct").await;
    let key = |c: &Calls| c.lock().unwrap()[0].2["uuid"].clone();
    assert_eq!(key(&c1), key(&c2));
}

#[tokio::test]
async fn dry_run_write_does_not_execute_and_returns_arguments() {
    let (bot, _) = dry_bot();
    let r = bot
        .send_markdown(
            &Target::UserId("007".into()),
            "# 标题\n正文",
            SendOptions {
                ai_tag: Some(true),
                ..Default::default()
            },
        )
        .await;
    assert!(r.ok && r.dry_run);
    let a = r.arguments.unwrap();
    assert_eq!(a["receiverUserId"], "007");
    assert_eq!(a["clawType"], "openClaw");
    assert_eq!(inner(&a)["title"], "# 标题");
}

#[tokio::test]
async fn name_targets_are_resolved_before_sending() {
    let (caller, calls) = mock(|_, tool, _| match tool {
        "search_contact_by_key_word" => Ok(
            json!({ "result": [{ "userId": "u1", "openDingTalkId": "DKli", "name": "李四" }], "hasMore": false }),
        ),
        "search_groups" => Ok(json!({ "result": [
            { "openConversationId": "cid1", "title": "产品群" },
            { "openConversationId": "cid2", "title": "产品群二组" }
        ], "hasMore": false })),
        _ => Ok(json!({})),
    });
    let bot = DingTalkBot::with_caller(opts(false), caller);
    bot.on(|_| {});
    assert!(
        bot.send_to_name("李四", "hi", SendOptions::default())
            .await
            .ok
    );
    assert!(
        bot.send_to_group_name("产品群", "hi", SendOptions::default())
            .await
            .ok
    );
    let c = calls.lock().unwrap();
    assert_eq!(c[1].2["receiverOpenDingTalkId"], "DKli");
    assert_eq!(c[1].2["msgType"], "markdown");
    assert_eq!(c[3].2["openConversationId"], "cid1", "精确同名优先");
}

#[tokio::test]
async fn ambiguous_name_fails_without_sending() {
    let (caller, calls) = mock(|_, _, _| {
        Ok(
            json!({ "result": [{ "userId": "u1", "openDingTalkId": "D1", "name": "王五" }, { "userId": "u2", "openDingTalkId": "D2", "name": "王五" }] }),
        )
    });
    let bot = DingTalkBot::with_caller(opts(false), caller);
    bot.on(|_| {});
    let r = bot.send_to_name("王五", "hi", SendOptions::default()).await;
    assert!(!r.ok);
    assert!(r.error.unwrap().contains("多个"));
    assert_eq!(calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn repeated_request_is_treated_as_already_sent() {
    let (caller, _) = mock(|_, _, _| {
        Err(DtError::business(
            "send_personal_message: Request is repeated",
        ))
    });
    let bot = DingTalkBot::with_caller(opts(false), caller);
    bot.on(|_| {});
    let r = bot
        .send_text(&Target::Group("cidG".into()), "x", SendOptions::default())
        .await;
    assert!(r.ok && r.already_sent);
}

#[tokio::test]
async fn api_error_marks_failure() {
    let (caller, _) =
        mock(|_, _, _| Err(DtError::business("no permission").with_code("NO_PERMISSION")));
    let bot = DingTalkBot::with_caller(opts(false), caller);
    let errors: Arc<Mutex<Vec<String>>> = Default::default();
    let e = errors.clone();
    bot.on(move |ev| {
        if let BotEvent::Error(s) = ev {
            e.lock().unwrap().push(s.clone());
        }
    });
    let r = bot
        .send_text(&Target::Group("cidG".into()), "x", SendOptions::default())
        .await;
    assert!(!r.ok);
    assert_eq!(r.error.as_deref(), Some("no permission"));
    assert_eq!(r.error_code.as_deref(), Some("NO_PERMISSION"));
    assert_eq!(errors.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn log_content_false_redacts_text_and_reply() {
    let (caller, _) = mock(|_, _, _| Ok(json!({})));
    let bot = DingTalkBot::with_caller(
        BotOptions {
            log_content: false,
            ..opts(true)
        },
        caller,
    );
    let logs = attach(&bot);
    bot.fallback(|m| async move {
        m.reply("回复内容").await;
    });
    bot.dispatch(ev(json!({ "content": "秘密" })), "all-direct")
        .await;
    let l = logs.lock().unwrap();
    assert_eq!(l[0]["text"], "[redacted:2]");
    assert_eq!(l[1]["reply"], "[redacted:4]");
}

#[tokio::test]
async fn handler_panic_does_not_propagate() {
    let (bot, _) = dry_bot();
    let errors = Arc::new(AtomicUsize::new(0));
    let e = errors.clone();
    bot.on(move |ev| {
        if matches!(ev, BotEvent::Error(_)) {
            e.fetch_add(1, Ordering::SeqCst);
        }
    });
    bot.fallback(|_| async {
        if true {
            panic!("boom")
        }
    });
    bot.dispatch(ev(json!({})), "all-direct").await;
    assert_eq!(errors.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn handler_error_is_logged_and_emitted() {
    let (bot, logs) = dry_bot();
    let errors: Arc<Mutex<Vec<String>>> = Default::default();
    let e = errors.clone();
    bot.on(move |ev| {
        if let BotEvent::Error(s) = ev {
            e.lock().unwrap().push(s.clone());
        }
    });
    // handler 里可以用 `?`：DtError 自动转成 anyhow::Error
    bot.hear("查", |_| async move {
        Err::<(), DtError>(DtError::validation("缺少参数"))?;
        Ok(())
    });
    bot.middleware(|_m, next| async move {
        next.run().await;
        Ok(())
    });
    bot.dispatch(ev(json!({ "content": "查天气" })), "all-direct").await;
    let errors = errors.lock().unwrap().clone();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("缺少参数"), "{errors:?}");
    let fail: Vec<Value> = logs.lock().unwrap().iter().filter(|r| r["dir"] == "fail").cloned().collect();
    assert_eq!(fail.len(), 1);
    assert_eq!(fail[0]["action"], "handle");
    assert!(fail[0]["error"].as_str().unwrap().contains("缺少参数"));
}

#[tokio::test]
async fn start_without_login_state_is_refused() {
    let (caller, _) = mock(|_, _, _| Ok(json!({})));
    let bot = DingTalkBot::with_caller(opts(true), caller);
    assert!(bot.start().await.is_err());
}

#[tokio::test]
async fn own_reply_coming_back_is_skipped_as_echo() {
    let (caller, calls) = mock(|_, _, _| Ok(json!({})));
    let bot = DingTalkBot::with_caller(
        BotOptions {
            handle_self: true,
            ..opts(false)
        },
        caller,
    );
    let logs = attach(&bot);
    bot.fallback(|m| async move {
        m.reply("我现在不在").await;
    });
    // 别人发来消息 → 回复
    bot.dispatch(ev(json!({})), "all-direct").await;
    // 回复作为“自己的消息”回流 → 跳过，不再回复
    bot.dispatch(
        ev(json!({ "sender_open_dingtalk_id": SELF, "content": "我现在不在" })),
        "all-direct",
    )
    .await;
    // 自己手动发的其他内容 → 正常处理
    bot.dispatch(
        ev(json!({ "sender_open_dingtalk_id": SELF, "content": "查天气" })),
        "all-direct",
    )
    .await;
    assert_eq!(calls.lock().unwrap().len(), 2);
    assert_eq!(dir_eq(&logs, "skip", "reason"), ["self-echo"]);
}

/// 一个 on() 回调 panic 不能影响其他订阅者，也不能把 panic 传给 emit 的调用方。
#[test]
fn emit_isolates_panicking_subscriber() {
    let (caller, _) = mock(|_, _, _| Ok(json!({})));
    let bot = DingTalkBot::with_caller(opts(true), caller);
    let hits = Arc::new(AtomicUsize::new(0));
    bot.on(|_| panic!("boom"));
    let h = hits.clone();
    bot.on(move |_| {
        h.fetch_add(1, Ordering::SeqCst);
    });
    bot.emit(&BotEvent::Error("x".into()));
    bot.emit(&BotEvent::Error("y".into()));
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}

/// 日志由后台线程写入：flush_logs 后文件里按顺序有全部记录。
#[test]
fn log_lines_written_in_order_after_flush() {
    let dir = std::env::temp_dir().join(format!("dingtalk-bot-log-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let (caller, _) = mock(|_, _, _| Ok(json!({})));
    let bot = DingTalkBot::with_caller(
        BotOptions {
            log_dir: Some(dir.clone()),
            ..Default::default()
        },
        caller,
    );
    for i in 0..200 {
        bot.log(json!({ "dir": "in", "n": i }));
    }
    bot.flush_logs();
    let mut lines = Vec::new();
    for e in std::fs::read_dir(&dir).unwrap() {
        let text = std::fs::read_to_string(e.unwrap().path()).unwrap();
        lines.extend(text.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()));
    }
    let ns: Vec<i64> = lines.iter().map(|r| r["n"].as_i64().unwrap()).collect();
    assert_eq!(ns, (0..200).collect::<Vec<_>>());
    let _ = std::fs::remove_dir_all(&dir);
}

/// 会话类型未知（kind=sender）时，Markdown 回复发回原会话，而不是私聊发送人。
#[tokio::test]
async fn reply_markdown_unknown_kind_goes_to_conversation() {
    let (bot, calls) = recording_bot();
    bot.fallback(|m| async move {
        m.reply_markdown("**hi**").await;
    });
    bot.dispatch(ev(json!({ "content": "你好", "conversation_id": "cidG1" })), "sender")
        .await;
    let c = calls.lock().unwrap();
    let send = c
        .iter()
        .find(|(_, t, _)| t.contains("send"))
        .expect("应发送一条消息");
    let args = send.2.to_string();
    assert!(args.contains("cidG1"), "应发到原会话: {args}");
    assert!(!args.contains("DKzhang"), "不应私聊发送人: {args}");
}