//! 新移植能力的离线测试：假 ToolCaller + 本机 HTTP 服务（接收上传 PUT），不访问钉钉。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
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
    let d = std::env::temp_dir().join(format!("dingtalk-bot-feat-{}", uuid::Uuid::new_v4().simple()));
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
    b.on(|_| {});
    (b, calls)
}

fn bot(
    dry: bool,
    f: impl Fn(&str, &Value) -> Result<Value, DtError> + Send + Sync + 'static,
) -> (DingTalkBot, Calls) {
    bot_in(std::env::temp_dir(), dry, f)
}

fn tools(c: &Calls) -> Vec<String> {
    c.lock().unwrap().iter().map(|x| x.1.clone()).collect()
}

fn arg(c: &Calls, tool: &str, n: usize) -> Value {
    c.lock()
        .unwrap()
        .iter()
        .filter(|x| x.1 == tool)
        .nth(n)
        .unwrap()
        .2
        .clone()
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
async fn send_file_runs_init_put_commit_send() {
    let dir = tmpdir();
    std::fs::write(dir.join("报告.pdf"), vec![7u8; 5000]).unwrap();
    let (url, got) = put_server().await;
    let (b, calls) = bot_in(dir.clone(), false, move |tool, _| {
        Ok(match tool {
            "init_conversation_file_upload" => {
                json!({ "result": { "resourceUrl": url, "uploadKey": "K1", "headers": { "x-oss-a": "1" } } })
            }
            "commit_conversation_file_upload" => {
                json!({ "result": { "dentryId": 11, "spaceId": "22" } })
            }
            _ => json!({ "result": { "openTaskId": "t" } }),
        })
    });
    let r = b
        .send_file(
            &Target::Group("cidG".into()),
            "报告.pdf",
            dingtalk_bot::FileOptions::default(),
        )
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        tools(&calls),
        [
            "init_conversation_file_upload",
            "commit_conversation_file_upload",
            "send_personal_message"
        ]
    );
    assert_eq!(*got.lock().unwrap(), [5000]);
    let init = arg(&calls, "init_conversation_file_upload", 0);
    assert_eq!(init["openConversationId"], "cidG");
    assert_eq!(init["fileSize"], 5000);
    assert_eq!(init["md5"].as_str().unwrap().len(), 32);
    assert_eq!(
        arg(&calls, "commit_conversation_file_upload", 0)["uploadKey"],
        "K1"
    );
    let send = arg(&calls, "send_personal_message", 0);
    assert_eq!(send["msgType"], "file");
    assert_eq!(
        send["content"],
        "{\"dentryId\":11,\"spaceId\":22,\"fileName\":\"报告.pdf\",\"fileType\":\"pdf\",\"filePath\":\"/报告.pdf\",\"fileSize\":5000}"
    );
    assert_eq!(send["uuid"], init["uuid"]);
    assert_eq!(r.data.unwrap()["sendReceipt"]["openTaskId"], "t");
    // 越界路径被拒绝，不发请求
    let n = calls.lock().unwrap().len();
    assert!(
        !b.send_file(
            &Target::Group("cidG".into()),
            "../x.pdf",
            dingtalk_bot::FileOptions::default()
        )
        .await
        .ok
    );
    assert_eq!(calls.lock().unwrap().len(), n);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn markdown_local_images_are_uploaded_and_rewritten() {
    let dir = tmpdir();
    image::RgbImage::new(8, 8).save(dir.join("a.png")).unwrap();
    std::fs::copy(dir.join("a.png"), dir.join("b.png")).unwrap();
    let (b, calls) = bot_in(dir.clone(), false, |tool, _| {
        Ok(match tool {
            "upload_media" => json!({ "success": true, "mediaIdV2": "@lADPimg" }),
            _ => json!({}),
        })
    });
    let md = "![x](a.png)\n文字 ![y](<b.png> \"t\") ![r](https://x/y.png)";
    let r = b
        .send_markdown(&Target::UserId("007".into()), md, SendOptions::default())
        .await;
    assert!(r.ok, "{:?}", r.error);
    // 两张同内容图片只上传一次
    assert_eq!(tools(&calls), ["upload_media", "send_personal_message"]);
    let up = arg(&calls, "upload_media", 0);
    assert_eq!(up["bizType"], "CHAT_IMAGE");
    assert_eq!(up["imageType"], "png");
    let send = arg(&calls, "send_personal_message", 0);
    let inner: Value = serde_json::from_str(send["content"].as_str().unwrap()).unwrap();
    assert_eq!(
        inner["text"],
        "![x](@lADPimg)\n文字 ![y](<@lADPimg> \"t\") ![r](https://x/y.png)"
    );
    assert_eq!(inner["title"], "图文消息");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn bot_media_image_url_and_validation() {
    let (b, calls) = bot(false, |_, _| Ok(json!({})));
    let t = BotTarget {
        groups: vec!["cid1".into()],
        ..Default::default()
    };
    assert!(
        b.send_as_bot("r1", &t, BotContent::ImageUrl("https://x/a.png".into()))
            .await
            .ok
    );
    assert_eq!(
        arg(&calls, "send_robot_group_message", 0),
        json!({ "robotCode": "r1", "msgKey": "sampleImageMsg", "photoURL": "https://x/a.png", "openConversationId": "cid1" })
    );
    let u = BotTarget {
        user_ids: vec!["u1".into()],
        ..Default::default()
    };
    assert!(
        b.send_as_bot("r1", &u, BotContent::ImageUrl("https://x/a.png".into()))
            .await
            .ok
    );
    assert_eq!(
        arg(&calls, "batch_send_robot_msg_to_users", 0)["msgType"],
        "sampleImageMsg"
    );
    assert!(
        !b.send_as_bot("r1", &t, BotContent::ImageUrl("ftp://x".into()))
            .await
            .ok
    );
    let two = BotTarget {
        groups: vec!["a".into(), "b".into()],
        ..Default::default()
    };
    assert!(
        !b.send_as_bot("r1", &two, BotContent::File("x.txt".into()))
            .await
            .ok
    );
}

#[tokio::test]
async fn wait_delivery_polls_task_status() {
    let n = Arc::new(Mutex::new(0));
    let n2 = n.clone();
    let (b, calls) = bot(false, move |tool, _| match tool {
        "send_personal_message" => Ok(json!({ "result": { "openTaskId": "T9" } })),
        _ => {
            let mut k = n2.lock().unwrap();
            *k += 1;
            if *k == 1 {
                Err(DtError::business("消息不存在").with_code("1001"))
            } else {
                Ok(json!({ "result": { "openMessageId": "M9", "sendStatus": "SUCCESS" } }))
            }
        }
    });
    let r = b
        .send_text(
            &Target::Group("cidG".into()),
            "hi",
            SendOptions {
                wait_delivery: true,
                ..Default::default()
            },
        )
        .await;
    assert!(r.ok);
    let d = r.data.unwrap();
    assert_eq!(d["deliveryStatus"], "delivered");
    assert_eq!(d["openMessageId"], "M9");
    assert_eq!(d["conversationId"], "cidG");
    assert_eq!(
        tools(&calls)
            .iter()
            .filter(|t| *t == "query_message_send_status")
            .count(),
        2
    );
}

#[tokio::test]
async fn thread_reply_converts_and_sends_to_thread() {
    let (b, calls) = bot(false, |tool, a| {
        Ok(match tool {
            "list_messages_by_ids" => {
                json!({ "result": [{ "openMessageId": a["openMsgIds"][0], "openConversationId": "cidG", "senderOpenDingTalkId": "Ds" }] })
            }
            "convert_message_to_thread" => json!({ "result": { "openConvThreadId": "cidThread" } }),
            _ => json!({}),
        })
    });
    let r = b
        .reply(
            "m1",
            "收到",
            dingtalk_bot::ReplyOptions {
                in_thread: true,
                create_thread: true,
                ..Default::default()
            },
        )
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        tools(&calls),
        [
            "list_messages_by_ids",
            "convert_message_to_thread",
            "send_personal_message"
        ]
    );
    let s = arg(&calls, "send_personal_message", 0);
    assert_eq!(s["openConversationId"], "cidThread");
    assert_eq!(s["msgType"], "markdown");
    assert_eq!(r.data.unwrap()["mode"], "thread");
    // 不在话题里且没要求转换 → 拒绝
    let r = b
        .reply(
            "m2",
            "x",
            dingtalk_bot::ReplyOptions {
                in_thread: true,
                ..Default::default()
            },
        )
        .await;
    assert!(!r.ok);
}

#[tokio::test]
async fn direct_quote_reply_checks_conversation() {
    let (b, calls) = bot(false, |tool, a| {
        Ok(match tool {
            "list_messages_by_ids" => {
                json!({ "result": [{ "openMessageId": a["openMsgIds"][0], "openConversationId": "cidDM", "senderOpenDingTalkId": "Ds" }] })
            }
            "get_conversation_info" => json!({ "result": { "openConversationId": "cidDM" } }),
            _ => json!({}),
        })
    });
    let r = b
        .reply(
            "m1",
            "a<b",
            dingtalk_bot::ReplyOptions {
                open_dingtalk_id: Some("Dpeer".into()),
                ..Default::default()
            },
        )
        .await;
    assert!(r.ok, "{:?}", r.error);
    let s = arg(&calls, "send_personal_message", 0);
    assert_eq!(s["receiverOpenDingTalkId"], "Dpeer");
    assert_eq!(s["msgType"], "reply");
    let inner: Value = serde_json::from_str(s["content"].as_str().unwrap()).unwrap();
    assert_eq!(inner["referenceOpenMessageId"], "m1");
    assert_eq!(inner["srcMsgSendOpenDingTalkId"], "Ds");
}

#[tokio::test]
async fn stream_card_create_then_update() {
    let (b, calls) = bot(false, |tool, _| {
        Ok(match tool {
            "create_and_send_card" => {
                json!({ "result": { "bizId": "B1", "atTag": "<@Dx> ", "openMessageId": "m", "openConversationId": "cidG" } })
            }
            "update_streaming_card" => json!({ "success": true, "result": { "updated": true } }),
            _ => json!({}),
        })
    });
    let r = b
        .send_stream_card(
            &Target::Group("cidG".into()),
            StreamCardOptions {
                content: Some("完成".into()),
                at_open_dingtalk_ids: vec!["Dx".into()],
                ..Default::default()
            },
        )
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        arg(&calls, "create_and_send_card", 0),
        json!({ "openConversationId": "cidG", "atOpenDingTalkIds": ["Dx"] })
    );
    assert_eq!(
        arg(&calls, "update_streaming_card", 0),
        json!({ "bizId": "B1", "msgContent": "<@Dx> 完成", "flowStatus": 3 })
    );
    let d = r.data.unwrap();
    assert_eq!(d["cardRef"]["bizId"], "B1");
    assert_eq!(d["updateVerified"], true);
    assert!(!b.update_stream_card("your-biz-id", "x", 3).await.ok);
}

#[tokio::test]
async fn chat_messages_paginates_by_ms_cursor_and_filters_sender() {
    let (b, calls) = bot(false, |tool, a| {
        Ok(match tool {
            "list_conversation_message_v2" => {
                if a["time"].as_str().unwrap().ends_with('Z')
                    && a["time"].as_str().unwrap().starts_with("2023")
                {
                    json!({ "messages": [{ "openMessageId": "m3", "senderId": "u1", "createTime": "2023-11-14 00:00:00", "content": "c" }], "hasMore": false })
                } else {
                    json!({ "messages": [
                        { "openMessageId": "m1", "senderId": "u1", "createTime": "2023-11-15 00:00:00", "content": "a" },
                        { "openMessageId": "m2", "senderId": "u2", "createTime": "2023-11-14 12:00:00", "content": "b" }
                    ], "hasMore": true, "nextCursor": 1700000000000u64 })
                }
            }
            "search_contact_by_key_word" => {
                json!({ "result": [{ "userId": "u1", "openDingTalkId": "Du1", "name": "张三" }], "hasMore": false })
            }
            "list_message_emotion_replies" => json!({ "result": [
                { "openMessageId": "m1", "emotionReplyList": [{ "emotionName": "赞", "count": 2 }] },
                { "openMessageId": "m3", "emotionReplyList": [] }
            ] }),
            _ => json!({}),
        })
    });
    let r = b
        .get_messages(
            &Target::Group("cidG".into()),
            GetMessagesOptions {
                page_all: true,
                sender: vec!["张三".into()],
                ..Default::default()
            },
        )
        .await;
    assert!(r.ok, "{:?} {:?}", r.error, r.data);
    let d = r.data.unwrap();
    assert_eq!(d["pagesFetched"], 2);
    assert_eq!(d["complete"], true);
    assert_eq!(d["count"], 2);
    assert_eq!(d["messages"][0]["messageId"], "m1");
    assert_eq!(d["messages"][0]["reactions"]["counts"][0]["count"], 2);
    assert_eq!(d["senderFilter"]["status"], "applied");
    let second = arg(&calls, "list_conversation_message_v2", 1);
    assert_eq!(second["time"], "2023-11-14T22:13:20Z");
    assert_eq!(second["limit"], 100);
}

#[tokio::test]
async fn chat_messages_stops_on_stalled_cursor_and_reports_incomplete() {
    let (b, _) = bot(false, |_, _| {
        Ok(
            json!({ "messages": [{ "openMessageId": "m", "createTime": "2023-01-01 00:00:00" }], "hasMore": true, "nextCursor": 1700000000000u64 }),
        )
    });
    let r = b
        .get_messages(
            &Target::Group("cidG".into()),
            GetMessagesOptions {
                page_all: true,
                no_reactions: true,
                ..Default::default()
            },
        )
        .await;
    assert!(!r.ok);
    let d = r.data.unwrap();
    assert_eq!(d["stopReason"], "pagination_error");
    assert_eq!(d["pagesFetched"], 2);
    assert_eq!(d["count"], 1);
}

#[tokio::test]
async fn search_paginates_enriches_and_resolves() {
    let (b, calls) = bot(false, |tool, a| {
        Ok(match tool {
            "search_contact_by_key_word" => {
                json!({ "result": [{ "userId": "007", "openDingTalkId": "D007", "name": "张三" }], "hasMore": false })
            }
            "search_messages" => {
                if a["cursor"] == "0" {
                    json!({ "result": { "conversationMessagesList": [{ "openConversationId": "c1", "title": "群", "singleChat": false,
                        "messages": [{ "openMessageId": "m1", "senderOpenDingTalkId": "D007" }] }], "hasMore": true, "nextCursor": "p2" } })
                } else {
                    json!({ "result": { "conversationMessagesList": [{ "openConversationId": "c1", "messages": [{ "openMessageId": "m2", "senderOpenDingTalkId": "D007" }] }], "hasMore": false } })
                }
            }
            "list_messages_by_ids" => {
                json!({ "result": a["openMsgIds"].as_array().unwrap().iter().map(|i| json!({ "openMessageId": i, "content": "合同", "senderOpenDingTalkId": "D007", "createTime": "2024-01-01 00:00:00" })).collect::<Vec<_>>() })
            }
            "list_message_emotion_replies" => {
                json!({ "result": a["openMessageIds"].as_array().unwrap().iter().map(|i| json!({ "openMessageId": i, "emotionReplyList": [] })).collect::<Vec<_>>() })
            }
            _ => json!({}),
        })
    });
    let r = b
        .search_messages(SearchMessagesOptions {
            query: Some(" 合同 ".into()),
            senders: vec!["007".into()],
            page_all: true,
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?} {:?}", r.error, r.data);
    let d = r.data.unwrap();
    assert_eq!(d["count"], 2);
    assert_eq!(d["enrichedCount"], 2);
    assert_eq!(d["messages"][0]["text"], "合同");
    let s = arg(&calls, "search_messages", 0);
    assert_eq!(s["keyword"], "合同");
    assert_eq!(s["senderOpenDingTakIds"], json!(["D007"]));
    assert!(s["endTime"].as_i64().unwrap() - s["startTime"].as_i64().unwrap() == 7 * 86_400_000);
    assert_eq!(arg(&calls, "search_messages", 1)["cursor"], "p2");
    assert!(
        !b.search_messages(SearchMessagesOptions::default()).await.ok,
        "无过滤条件应拒绝"
    );
}

#[tokio::test]
async fn at_me_flag_list_thread_replies_mget() {
    let (b, calls) = bot(false, |tool, a| {
        Ok(match tool {
            "search_at_me_message" => {
                if a["cursor"] == "0" {
                    json!({ "result": { "list": [{ "openMessageId": "a1", "conversationTitle": "群A" }], "hasMore": true, "nextCursor": "n2" } })
                } else {
                    json!({ "result": { "list": [{ "openMessageId": "a2" }], "hasMore": false } })
                }
            }
            "list_message_favorites" => {
                json!({ "result": { "items": [{ "openMessageId": "f1", "openConversationId": "c1" }], "hasMore": false } })
            }
            "list_messages_by_ids" => {
                let ids = a["openMsgIds"].as_array().unwrap();
                if ids.iter().any(|i| i == "bad") {
                    return Err(DtError::api("invalid openMsgId: bad").with_code("PARAM_ERROR"));
                }
                json!({ "result": ids.iter().map(|i| json!({ "openMessageId": i, "openConversationId": "c1", "openConvThreadId": "t1", "content": "x" })).collect::<Vec<_>>() })
            }
            "list_topic_replies" => {
                json!({ "result": { "replies": [{ "openMessageId": "r1", "openConversationId": "c1", "content": "回复" }], "hasMore": false } })
            }
            "list_message_emotion_replies" => {
                json!({ "result": a["openMessageIds"].as_array().unwrap().iter().map(|i| json!({ "openMessageId": i, "emotionReplyList": [] })).collect::<Vec<_>>() })
            }
            _ => json!({}),
        })
    });
    let r = b
        .list_at_me_messages(AtMeOptions {
            page_all: true,
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.data);
    let d = r.data.unwrap();
    assert_eq!(d["count"], 2);
    assert_eq!(d["messages"][0]["conversation"]["name"], "群A");

    let r = b.list_flagged_messages(FlagListOptions::default()).await;
    assert!(r.ok, "{:?}", r.data);
    assert_eq!(r.data.unwrap()["items"][0]["message"]["text"], "x");

    let r = b
        .list_thread_replies(ThreadRepliesOptions {
            message_id: Some("root".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.data);
    let d = r.data.unwrap();
    assert_eq!(d["threadId"], "t1");
    assert_eq!(d["replies"][0]["text"], "回复");
    assert_eq!(
        arg(&calls, "list_topic_replies", 0),
        json!({ "openconversationId": "c1", "topicId": "t1", "forward": false })
    );

    let r = b
        .get_messages_by_ids_with(&["m1", "bad", "m2"], MgetOptions::default())
        .await;
    assert!(r.ok);
    let d = r.data.unwrap();
    assert_eq!(d["foundCount"], 2);
    assert_eq!(d["notFoundMessageIds"], json!(["bad"]));
    assert_eq!(d["failures"][0]["reason"], "invalid_message_id");
    assert_eq!(d["messages"][0]["thread"]["replies"][0]["messageId"], "r1");
}

#[tokio::test]
async fn recent_conversations_aggregates_pages() {
    let (b, calls) = bot(false, |_, a| {
        let now = chrono::Utc::now();
        let t = |h: i64| (now - chrono::Duration::hours(h)).timestamp_millis();
        Ok(if a["cursor"] == "0" {
            json!({ "result": { "hasMore": true, "nextCursor": "c2", "conversationMessagesList": [
                { "openConversationId": "g1", "title": "群1", "singleChat": false, "messages": [{ "createTime": t(3) }] },
                { "openConversationId": "d1", "singleChat": true, "messages": [{ "createTime": t(48) }] }
            ] } })
        } else {
            json!({ "result": { "hasMore": false, "conversationMessagesList": [
                { "openConversationId": "g1", "title": "群1新名", "messages": [{ "createTime": t(1) }] }
            ] } })
        })
    });
    let r = b
        .list_recent_conversations(RecentConversationsOptions {
            page_delay_ms: Some(0),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    let d = r.data.unwrap();
    assert_eq!(d["count"], 1, "24 小时外的会话不计入");
    assert_eq!(d["conversations"][0]["name"], "群1新名");
    assert_eq!(d["conversations"][0]["type"], "group");
    assert_eq!(d["complete"], true);
    assert_eq!(tools(&calls).len(), 2);
}

#[tokio::test]
async fn chat_list_filters_and_sorts() {
    let (b, _) = bot(false, |_, _| {
        Ok(json!({ "result": { "conversationList": [
            { "openConversationId": "g1", "conversationName": "A", "singleChat": false, "lastMsgCreateAt": 100 },
            { "openConversationId": "g2", "conversationName": "B", "singleChat": false, "lastMsgCreateAt": 300 },
            { "openConversationId": "d1", "conversationName": "C", "singleChat": true, "lastMsgCreateAt": 200 }
        ], "hasMore": false } }))
    });
    let r = b
        .list_chats(ChatListOptions {
            sort: Some(dingtalk_bot::ChatSort::ActiveTime),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.data);
    let d = r.data.unwrap();
    assert_eq!(d["count"], 2);
    assert_eq!(d["chats"][0]["openConversationId"], "g2");
    let r = b
        .list_chats(ChatListOptions {
            types: vec![dingtalk_bot::ConversationKind::P2p],
            ..Default::default()
        })
        .await;
    assert_eq!(r.data.unwrap()["chats"][0]["chatMode"], "p2p");
}

#[tokio::test]
async fn top_conversations_with_detail_and_my_groups_type_filter() {
    let (b, calls) = bot(false, |tool, a| {
        Ok(match tool {
            "list_top_conversations" => json!({ "result": { "conversations": [
                { "openConversationId": "g1", "name": "群", "singleChat": false },
                { "openConversationId": "d1", "name": "人", "singleChat": true }
            ] } }),
            "get_conversation_info" => {
                json!({ "result": { "openConversationId": a["openConversationId"], "memberCount": 3 } })
            }
            "list_my_groups_pagination" => json!({ "result": [
                { "openConversationId": "g1", "name": "内部", "groupType": "INTERNAL" },
                { "openConversationId": "g2", "name": "外部", "groupType": "EXTERNAL" }
            ], "hasMore": false }),
            _ => json!({}),
        })
    });
    let r = b
        .list_top_conversations(TopConversationsOptions {
            conversation_type: Some(dingtalk_bot::ConversationFilter::Group),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.data);
    let d = r.data.unwrap();
    assert_eq!(d["count"], 1);
    assert_eq!(d["conversations"][0]["detail"]["memberCount"], 3);
    assert_eq!(
        tools(&calls)
            .iter()
            .filter(|t| *t == "get_conversation_info")
            .count(),
        1
    );
    let r = b
        .list_my_groups(MyGroupsOptions {
            group_type: Some("external".into()),
            ..Default::default()
        })
        .await;
    let d = r.data.unwrap();
    assert_eq!(d["count"], 1);
    assert_eq!(d["groups"][0]["conversationId"], "g2");
}

#[tokio::test]
async fn chat_create_adds_bots_after_create() {
    let (b, calls) = bot(false, |tool, _| {
        Ok(match tool {
            "get_current_user_profile" => {
                json!({ "result": [{ "orgEmployeeModel": { "userId": "me" } }] })
            }
            "create_group_conversation" => json!({ "result": { "openCid": "cidNew" } }),
            "add_robot_to_group" => json!({}),
            _ => json!({}),
        })
    });
    let r = b
        .create_group(ChatCreateOptions {
            name: Some("新群".into()),
            users: vec!["u2".into()],
            bots: vec!["r1".into(), "r2".into()],
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        arg(&calls, "create_group_conversation", 0),
        json!({ "groupMembers": ["me", "u2"], "groupType": "INTERNAL", "groupName": "新群" })
    );
    assert_eq!(
        arg(&calls, "add_robot_to_group", 1),
        json!({ "openConversationId": "cidNew", "robotCode": "r2" })
    );
    assert_eq!(r.data.unwrap()["failedBotCount"], 0);
}

#[tokio::test]
async fn event_list_offline_returns_builtin_catalog() {
    let (b, _) = bot(false, |_, _| Ok(json!({})));
    let r = b
        .list_events(EventListOptions {
            category: Some(dingtalk_bot::EventCategory::Im),
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    let ev = r.data.unwrap()["events"].as_array().unwrap().clone();
    assert_eq!(ev.len(), 16);
    assert_eq!(ev[0]["event_key"], "user_im_message_receive_at");
    assert!(ev
        .iter()
        .any(|e| e["event_key"] == "user_im_message_receive_o2o" && e["constraints"].is_object()));
    let r = b
        .list_events(EventListOptions {
            category: Some(dingtalk_bot::EventCategory::Yida),
            ..Default::default()
        })
        .await;
    assert_eq!(r.data.unwrap()["events"].as_array().unwrap().len(), 10);
}

#[tokio::test]
async fn download_resource_verifies_message_and_dry_runs() {
    let (b, calls) = bot(true, |tool, a| {
        Ok(match tool {
            "list_messages_by_ids" => {
                json!({ "result": [{ "openMessageId": a["openMsgIds"][0], "openConversationId": "c1",
                "content": "{\"mediaId\":\"@img\",\"fileName\":\"p.png\"}" }] })
            }
            _ => panic!("dry_run 不应取下载地址"),
        })
    });
    let r = b
        .download_resource(
            "@img",
            DownloadResourceOptions {
                message_id: Some("m1".into()),
                ..Default::default()
            },
        )
        .await;
    assert!(r.ok, "{:?}", r.error);
    let d = r.data.unwrap();
    assert_eq!(d["resourceType"], "mediaId");
    assert_eq!(d["openConversationId"], "c1");
    assert!(
        !b.download_resource(
            "@other",
            DownloadResourceOptions {
                message_id: Some("m1".into()),
                ..Default::default()
            }
        )
        .await
        .ok
    );
    assert!(
        !b.download_resource("@img", DownloadResourceOptions::default())
            .await
            .ok,
        "mediaId 必须带 message_id"
    );
    assert!(
        !b.download_resource(
            "F1",
            DownloadResourceOptions {
                resource_type: Some(dingtalk_bot::ResourceType::FileId),
                output: Some("../x".into()),
                ..Default::default()
            }
        )
        .await
        .ok
    );
    assert_eq!(tools(&calls).len(), 2);
}

#[tokio::test]
async fn search_download_resources_dry_run_ledger() {
    let (b, _) = bot(true, |tool, a| {
        Ok(match tool {
            "search_messages" => {
                json!({ "result": { "list": [{ "openMessageId": "m1", "openConversationId": "c1", "content": "[文件] a.pdf fileId: F1" }], "hasMore": false } })
            }
            "list_messages_by_ids" => {
                json!({ "result": a["openMsgIds"].as_array().unwrap().iter().map(|i| json!({ "openMessageId": i, "openConversationId": "c1", "content": "[文件] a.pdf fileId: F1" })).collect::<Vec<_>>() })
            }
            _ => json!({ "result": [] }),
        })
    });
    let r = b
        .search_messages(SearchMessagesOptions {
            query: Some("a".into()),
            no_reactions: true,
            download: DownloadTo {
                download_resources: true,
                ..Default::default()
            },
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.data);
    let led = &r.data.unwrap()["resourceDownloads"];
    assert_eq!(led["dryRun"], true);
    assert_eq!(led["resources"][0]["resourceId"], "F1");
    assert_eq!(led["resources"][0]["name"], "a.pdf");
}
