//! dws `mail` 移植的离线测试：假 ToolCaller（+ 本机 HTTP 服务接收附件上传 / 提供下载），不访问钉钉。
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::mail::*;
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
    let d = std::env::temp_dir().join(format!("dingtalk-bot-mail-{}", uuid::Uuid::new_v4().simple()));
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

fn ok_bot() -> (DingTalkBot, Calls) {
    bot(false, |_, _| Ok(json!({ "success": true })))
}

fn tools(c: &Calls) -> Vec<String> {
    c.lock().unwrap().iter().map(|x| x.1.clone()).collect()
}

/// 唯一一次调用：断言 product = mail、工具名，返回参数。
fn only(c: &Calls, tool: &str) -> Value {
    let v = c.lock().unwrap();
    assert_eq!(v.len(), 1, "calls: {:?}", *v);
    assert_eq!(v[0].0, "mail");
    assert_eq!(v[0].1, tool);
    v[0].2.clone()
}

/// 第 n 次调用某工具的参数（并断言 product = mail）。
fn arg(c: &Calls, tool: &str, n: usize) -> Value {
    let v = c.lock().unwrap();
    let x = v
        .iter()
        .filter(|x| x.1 == tool)
        .nth(n)
        .unwrap_or_else(|| panic!("no call {tool}#{n}: {v:?}"));
    assert_eq!(x.0, "mail");
    x.2.clone()
}

fn clear(c: &Calls) {
    c.lock().unwrap().clear();
}

/// 本机 HTTP 服务：记录 (method, path, body 字节数)；GET 返回 `body`。
async fn http_server(body: &'static [u8]) -> (String, Arc<Mutex<Vec<(String, String, usize)>>>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let got: Arc<Mutex<Vec<(String, String, usize)>>> = Default::default();
    let g = got.clone();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let g = g.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let (head_end, len, method, path) = loop {
                    let n = s.read(&mut tmp).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..i]).to_string();
                        let first: Vec<String> = head
                            .lines()
                            .next()
                            .unwrap_or_default()
                            .split(' ')
                            .map(str::to_string)
                            .collect();
                        let len = head
                            .to_lowercase()
                            .lines()
                            .find_map(|l| {
                                l.strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        break (i + 4, len, first[0].clone(), first[1].clone());
                    }
                };
                while buf.len() < head_end + len {
                    let n = s.read(&mut tmp).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                g.lock()
                    .unwrap()
                    .push((method.clone(), path, buf.len() - head_end));
                let payload: &[u8] = if method == "GET" { body } else { b"" };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = s.write_all(head.as_bytes()).await;
                let _ = s.write_all(payload).await;
            });
        }
    });
    (format!("http://{addr}"), got)
}

/* ---------------- 邮箱 ---------------- */

#[tokio::test]
async fn mailbox_list_profile_shared() {
    let (b, c) = ok_bot();
    assert!(b.mail().list_mailboxes().await.ok);
    assert_eq!(only(&c, "list_user_mailboxes"), json!({}));
    clear(&c);

    assert!(b.mail().get_mailbox_profile(" a@x.com ").await.ok);
    assert_eq!(
        only(&c, "get_mailbox_profile"),
        json!({ "email": "a@x.com" })
    );
    clear(&c);
    let r = b.mail().get_mailbox_profile(" ").await;
    assert!(!r.ok && tools(&c).is_empty());

    assert!(b.mail().list_shared_mailboxes(None, None).await.ok);
    assert_eq!(only(&c, "list_shared_with_me"), json!({}));
    clear(&c);
    b.mail().list_shared_mailboxes(Some(20), Some(0)).await;
    assert_eq!(
        only(&c, "list_shared_with_me"),
        json!({ "limit": 20, "offset": 0 })
    );
}

/* ---------------- 邮件：读 ---------------- */

#[tokio::test]
async fn message_search_and_list() {
    let (b, c) = ok_bot();
    b.mail().search_mail_ids("a@x.com", "subject:周报", None, None)
        .await;
    assert_eq!(
        only(&c, "search_emails"),
        json!({ "email": "a@x.com", "query": "subject:周报", "size": "20" })
    );
    clear(&c);
    b.mail().search_mail_ids("a@x.com", "isRead:false", Some(5), Some("c1"))
        .await;
    assert_eq!(
        only(&c, "search_emails"),
        json!({ "email": "a@x.com", "query": "isRead:false", "size": "5", "cursor": "c1" })
    );
    clear(&c);
    assert!(!b.mail().search_mail_ids("a@x.com", " ", None, None).await.ok);
    assert!(tools(&c).is_empty());

    b.mail().list_mails("a@x.com", None, None, None).await;
    assert_eq!(arg(&c, "search_emails", 0)["query"], "folderId:2");
    clear(&c);
    b.mail().list_mails("a@x.com", Some("1"), Some(50), None)
        .await;
    assert_eq!(
        only(&c, "search_emails"),
        json!({ "email": "a@x.com", "query": "folderId:1", "size": "50" })
    );
}

fn message_bot() -> (DingTalkBot, Calls) {
    bot(false, |tool, a| match tool {
        "list_user_mailboxes" => Ok(
            json!({ "success": true, "emailAccounts": [{ "email": "me@x.com", "type": "ENTERPRISE" }] }),
        ),
        "get_email_by_message_id" => {
            let id = a["messageId"].as_str().unwrap();
            let rid = if id == "bad" { "other" } else { id };
            Ok(json!({ "success": true, "message": { "id": rid, "subject": format!("S-{id}") } }))
        }
        _ => Ok(json!({ "success": true })),
    })
}

#[tokio::test]
async fn message_get_resolves_mailbox_and_checks_identity() {
    let (b, c) = message_bot();
    let r = b.mail().get_mail("m1", Some("a@x.com")).await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        only(&c, "get_email_by_message_id"),
        json!({ "email": "a@x.com", "messageId": "m1" })
    );
    assert_eq!(r.data.unwrap()["value"]["subject"], "S-m1");
    clear(&c);

    // 省略 email：先取当前身份第一个邮箱
    let r = b.mail().get_mail("m2", None).await;
    assert!(r.ok);
    assert_eq!(
        tools(&c),
        ["list_user_mailboxes", "get_email_by_message_id"]
    );
    assert_eq!(arg(&c, "get_email_by_message_id", 0)["email"], "me@x.com");
    clear(&c);

    let r = b.mail().get_mail("bad", Some("a@x.com")).await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("identity_mismatch"));
}

#[tokio::test]
async fn messages_and_batch_get() {
    let (b, c) = message_bot();
    assert!(
        !b.mail().get_mails(Vec::<String>::new(), Some("a@x.com"))
            .await
            .ok
    );
    assert!(tools(&c).is_empty());
    let r = b.mail().get_mails(["m1", "m2"], Some("a@x.com")).await;
    assert!(r.ok);
    assert_eq!(r.data.unwrap()["count"], 2);
    assert_eq!(
        arg(&c, "get_email_by_message_id", 1),
        json!({ "email": "a@x.com", "messageId": "m2" })
    );
    clear(&c);

    let many: Vec<String> = (0..21).map(|i| format!("m{i}")).collect();
    assert!(!b.mail().batch_get_mails("a@x.com", many).await.ok);
    assert!(tools(&c).is_empty());
    let r = b.mail().batch_get_mails("a@x.com", ["m1, m2"]).await;
    assert!(r.ok);
    let d = r.data.unwrap();
    assert_eq!(d["email"], "a@x.com");
    assert_eq!(d["messages"][1]["id"], "m2");
    assert_eq!(
        tools(&c),
        ["get_email_by_message_id", "get_email_by_message_id"]
    );
}

#[tokio::test]
async fn verify_by_internet_message_id() {
    let (b, c) = ok_bot();
    b.mail().verify_mail("a@x.com", "<abc@x>").await;
    assert_eq!(
        only(&c, "get_email_by_internet_message_id"),
        json!({ "email": "a@x.com", "internetMessageId": "<abc@x>" })
    );
}

#[tokio::test]
async fn export_writes_eml() {
    let dir = tmpdir();
    let (b, c) = bot_in(dir.clone(), false, |tool, _| match tool {
        "get_email_by_message_id" => {
            Ok(json!({ "success": true, "message": { "id": "m1", "subject": "周报/1" } }))
        }
        "export_message_mime" => Ok(json!({ "result": { "emlContent": "From: a\r\n\r\nhi" } })),
        _ => unreachable!(),
    });
    let r = b.mail().export_mail("a@x.com", "m1", None, false).await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        tools(&c),
        ["get_email_by_message_id", "export_message_mime"]
    );
    assert_eq!(
        arg(&c, "export_message_mime", 0),
        json!({ "email": "a@x.com", "id": "m1" })
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("周报_1.eml")).unwrap(),
        "From: a\r\n\r\nhi"
    );
    // 同名文件且不覆盖 → 失败；overwrite=true 成功
    assert!(
        !b.mail().export_mail("a@x.com", "m1", Some("周报_1"), false)
            .await
            .ok
    );
    let r = b.mail().export_mail("a@x.com", "m1", Some("周报_1"), true).await;
    assert!(r.ok, "{:?}", r.error);

    let (b, c) = bot_in(dir, true, |_, _| unreachable!());
    let r = b.mail().export_mail("a@x.com", "m1", None, false).await;
    assert!(r.ok && r.dry_run);
    assert!(tools(&c).is_empty());
}

/* ---------------- 发送 / 回复 / 转发 ---------------- */

#[tokio::test]
async fn send_without_attachments() {
    let (b, c) = ok_bot();
    let r = b
        .mail().send_mail(MailSendOptions {
            from: "me@x.com".into(),
            to: vec!["a@x.com, b@x.com".into()],
            cc: vec!["c@x.com".into()],
            subject: "Hi".into(),
            content: "Body".into(),
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    assert_eq!(
        only(&c, "send_email"),
        json!({ "from": "me@x.com", "toRecipients": ["a@x.com", "b@x.com"], "ccRecipients": ["c@x.com"],
                "subject": "Hi", "body": "Body" })
    );
    clear(&c);
    let r = b
        .mail().send_mail(MailSendOptions {
            from: "me@x.com".into(),
            to: vec![" , ".into()],
            subject: "Hi".into(),
            content: "Body".into(),
            ..Default::default()
        })
        .await;
    assert!(!r.ok && tools(&c).is_empty());
}

#[tokio::test]
async fn send_with_attachments_uploads_then_sends_draft() {
    let dir = tmpdir();
    std::fs::write(dir.join("a.txt"), b"12345").unwrap();
    std::fs::write(dir.join("pic.png"), b"PNGDATA!").unwrap();
    let (base, got) = http_server(b"").await;
    let (b, c) = bot_in(dir.clone(), false, move |tool, _| match tool {
        "list_user_mailboxes" => Ok(
            json!({ "success": true, "emailAccounts": [{ "email": "me@x.com", "type": "ENTERPRISE" }] }),
        ),
        "create_draft" => Ok(json!({ "result": { "message": { "id": "d1" } } })),
        "create_upload_session" => Ok(json!({ "result": { "uploadUrl": format!("{base}/up") } })),
        "send_draft" => Ok(json!({ "success": true })),
        t => panic!("unexpected {t}"),
    });
    let r = b
        .mail().send_mail(MailSendOptions {
            from: "me@x.com".into(),
            to: vec!["a@x.com".into()],
            subject: "Hi".into(),
            content: "见图\n[inline:pic.png]".into(),
            attachments: vec!["a.txt".into()],
            inline_attachments: vec!["pic.png".into()],
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        tools(&c),
        [
            "list_user_mailboxes",
            "create_draft",
            "create_upload_session",
            "create_upload_session",
            "send_draft"
        ]
    );
    let cid = "inline-pic-1@alimail.com";
    assert_eq!(
        arg(&c, "create_draft", 0)["body"],
        format!(r#"<html><body>见图<br><img src="cid:{cid}" alt="pic.png"></body></html>"#)
    );
    assert_eq!(
        arg(&c, "create_upload_session", 0),
        json!({ "email": "me@x.com", "messageId": "d1", "name": "a.txt", "isInline": false })
    );
    assert_eq!(
        arg(&c, "create_upload_session", 1),
        json!({ "email": "me@x.com", "messageId": "d1", "name": "pic.png", "isInline": true, "contentId": cid })
    );
    assert_eq!(
        arg(&c, "send_draft", 0),
        json!({ "email": "me@x.com", "messageId": "d1", "saveToSentItems": true })
    );
    let got = got.lock().unwrap().clone();
    assert_eq!(
        got,
        [
            ("POST".into(), "/up".into(), 5),
            ("POST".into(), "/up".into(), 8)
        ]
    );

    // 内联附件不是图片 → 本地校验失败，不调用
    let (b, c) = bot_in(dir.clone(), false, |_, _| unreachable!());
    let r = b
        .mail().send_mail(MailSendOptions {
            from: "me@x.com".into(),
            to: vec!["a@x.com".into()],
            subject: "Hi".into(),
            content: "x".into(),
            inline_attachments: vec!["a.txt".into()],
            ..Default::default()
        })
        .await;
    assert!(!r.ok && tools(&c).is_empty());

    // dry_run：只做本地校验，返回计划
    let (b, c) = bot_in(dir, true, |_, _| unreachable!());
    let r = b
        .mail().send_mail(MailSendOptions {
            from: "me@x.com".into(),
            to: vec!["a@x.com".into()],
            subject: "Hi".into(),
            content: "x".into(),
            attachments: vec!["a.txt".into()],
            ..Default::default()
        })
        .await;
    assert!(r.ok && r.dry_run);
    assert!(tools(&c).is_empty());
    let plan = r.arguments.unwrap();
    assert_eq!(plan["draftTool"], "create_draft");
    assert_eq!(plan["then"], "send_draft");
    assert_eq!(plan["attachments"], json!(["a.txt"]));
}

fn draft_bot() -> (DingTalkBot, Calls) {
    bot(false, |tool, _| match tool {
        "list_user_mailboxes" => Ok(json!({ "success": true, "emailAccounts": [] })),
        "create_reply_draft"
        | "create_replyall_draft"
        | "create_forward_draft"
        | "create_draft" => Ok(json!({ "result": { "messageId": "r1" } })),
        _ => Ok(json!({ "success": true })),
    })
}

#[tokio::test]
async fn reply_reply_all_forward() {
    let (b, c) = draft_bot();
    let o = MailReplyOptions {
        from: "me@x.com".into(),
        id: "m1".into(),
        to: vec!["a@x.com".into(), "b@x.com".into()],
        subject: Some("Re".into()),
        content: Some("ok".into()),
        ..Default::default()
    };
    assert!(b.mail().reply_mail(o.clone()).await.ok);
    assert_eq!(
        tools(&c),
        ["list_user_mailboxes", "create_reply_draft", "send_draft"]
    );
    assert_eq!(
        arg(&c, "create_reply_draft", 0),
        json!({ "from": "me@x.com", "messageId": "m1", "to": "a@x.com,b@x.com", "subject": "Re", "body": "ok" })
    );
    assert_eq!(
        arg(&c, "send_draft", 0),
        json!({ "email": "me@x.com", "messageId": "r1", "saveToSentItems": true })
    );
    clear(&c);

    assert!(b.mail().reply_all_mail(o.clone()).await.ok);
    assert_eq!(
        arg(&c, "create_replyall_draft", 0)["toRecipients"],
        json!(["a@x.com", "b@x.com"])
    );
    clear(&c);
    assert!(b.mail().forward_mail(o).await.ok);
    assert_eq!(
        arg(&c, "create_forward_draft", 0)["toRecipients"],
        json!(["a@x.com", "b@x.com"])
    );
    assert_eq!(arg(&c, "send_draft", 0)["messageId"], "r1");
    clear(&c);

    let r = b
        .mail().reply_mail(MailReplyOptions {
            from: "me@x.com".into(),
            ..Default::default()
        })
        .await;
    assert!(!r.ok && tools(&c).is_empty());
}

/* ---------------- 邮件整理 / 分享 / 撤回 ---------------- */

#[tokio::test]
async fn message_batch_ops() {
    let (b, c) = ok_bot();
    b.mail().batch_move_mails("a@x.com", ["m1,m2"], "7").await;
    assert_eq!(
        only(&c, "batch_move_message"),
        json!({ "email": "a@x.com", "ids": ["m1", "m2"], "destinationFolderId": "7" })
    );
    clear(&c);
    b.mail().batch_delete_mails("a@x.com", ["m1"]).await;
    assert_eq!(
        only(&c, "batch_delete_message"),
        json!({ "email": "a@x.com", "ids": ["m1"] })
    );
    clear(&c);
    b.mail().batch_update_mails("a@x.com", ["m1"], "addTags", ["t1, t2"])
        .await;
    assert_eq!(
        only(&c, "batch_update_message"),
        json!({ "email": "a@x.com", "ids": ["m1"], "action": "addTags", "tags": ["t1", "t2"] })
    );
    clear(&c);
    b.mail().batch_update_mails("a@x.com", ["m1"], "markRead", Vec::<String>::new())
        .await;
    assert_eq!(
        only(&c, "batch_update_message"),
        json!({ "email": "a@x.com", "ids": ["m1"], "action": "markRead" })
    );
    clear(&c);
    assert!(
        !b.mail().batch_update_mails("a@x.com", ["m1"], "removeTags", Vec::<String>::new())
            .await
            .ok
    );
    assert!(
        !b.mail().batch_update_mails("a@x.com", ["m1"], "star", Vec::<String>::new())
            .await
            .ok
    );
    assert!(
        !b.mail().batch_delete_mails("a@x.com", Vec::<String>::new())
            .await
            .ok
    );
    assert!(tools(&c).is_empty());
}

#[tokio::test]
async fn share_to_chat_resubmits_with_sign() {
    let (b, c) = bot(false, |_, a| {
        if a.get("sign").is_some() {
            Ok(json!({ "success": true, "shared": true }))
        } else {
            Ok(json!({ "result": { "sign": "S1", "riskMessage": "外部用户" } }))
        }
    });
    let r = b.mail().share_mail_to_chat("a@x.com", "m1", ["u1,u2"]).await;
    assert!(r.ok);
    assert_eq!(
        arg(&c, "share_message_to_chat", 0),
        json!({ "email": "a@x.com", "id": "m1", "uids": ["u1", "u2"] })
    );
    assert_eq!(arg(&c, "share_message_to_chat", 1)["sign"], "S1");
    let d = r.data.unwrap();
    assert_eq!(d["shared"], true);
    assert_eq!(d["riskMessage"], "外部用户");

    let (b, c) = bot(false, |_, _| Ok(json!({ "result": { "done": true } })));
    let r = b
        .mail().share_mail_to_chat("a@x.com", "m1", Vec::<String>::new())
        .await;
    assert_eq!(
        only(&c, "share_message_to_chat"),
        json!({ "email": "a@x.com", "id": "m1" })
    );
    assert_eq!(r.data.unwrap(), json!({ "done": true }));
}

#[tokio::test]
async fn recall_and_detail() {
    let (b, c) = ok_bot();
    b.mail().recall_mail("a@x.com", "m1", "Hi").await;
    assert_eq!(
        only(&c, "recall_sent_message"),
        json!({ "email": "a@x.com", "id": "m1", "subject": "Hi" })
    );
    clear(&c);
    b.mail().get_recall_detail("a@x.com", "task1").await;
    assert_eq!(
        only(&c, "get_recall_detail"),
        json!({ "email": "a@x.com", "id": "task1" })
    );
    clear(&c);
    assert!(!b.mail().recall_mail("a@x.com", "m1", "").await.ok);
    assert!(tools(&c).is_empty());
}

/* ---------------- 草稿 ---------------- */

#[tokio::test]
async fn draft_create_update_send() {
    let (b, c) = ok_bot();
    let o = MailDraftOptions {
        from: "me@x.com".into(),
        to: vec!["a@x.com".into()],
        cc: vec!["c@x.com".into()],
        subject: Some("S".into()),
        content: Some("B".into()),
        ..Default::default()
    };
    b.mail().create_draft(o.clone()).await;
    assert_eq!(
        only(&c, "create_draft"),
        json!({ "from": "me@x.com", "subject": "S", "toRecipients": ["a@x.com"], "ccRecipients": ["c@x.com"], "body": "B" })
    );
    clear(&c);
    assert!(
        !b.mail().create_draft(MailDraftOptions {
            from: "me@x.com".into(),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(tools(&c).is_empty());

    b.mail().update_draft(
        "d1",
        MailDraftOptions {
            from: "me@x.com".into(),
            subject: Some("S2".into()),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        only(&c, "update_draft"),
        json!({ "from": "me@x.com", "id": "d1", "subject": "S2" })
    );
    clear(&c);

    b.mail().send_draft("me@x.com", "d1").await;
    assert_eq!(
        only(&c, "send_draft"),
        json!({ "email": "me@x.com", "messageId": "d1", "saveToSentItems": true })
    );
}

#[tokio::test]
async fn draft_update_with_attachment_reads_back() {
    let dir = tmpdir();
    std::fs::write(dir.join("a.txt"), b"abc").unwrap();
    let (base, got) = http_server(b"").await;
    let (b, c) = bot_in(dir, false, move |tool, _| match tool {
        "list_user_mailboxes" => Ok(json!({ "success": true, "emailAccounts": [] })),
        "update_draft" => Ok(json!({ "success": true })),
        "create_upload_session" => Ok(json!({ "uploadUrl": format!("{base}/u") })),
        "get_email_by_message_id" => Ok(json!({ "success": true, "message": { "id": "d1" } })),
        t => panic!("unexpected {t}"),
    });
    let r = b
        .mail().update_draft(
            "d1",
            MailDraftOptions {
                from: "me@x.com".into(),
                attachments: vec!["a.txt".into()],
                ..Default::default()
            },
        )
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        tools(&c),
        [
            "list_user_mailboxes",
            "update_draft",
            "create_upload_session",
            "get_email_by_message_id"
        ]
    );
    assert_eq!(
        arg(&c, "update_draft", 0),
        json!({ "from": "me@x.com", "id": "d1" })
    );
    assert_eq!(
        arg(&c, "get_email_by_message_id", 0),
        json!({ "email": "me@x.com", "messageId": "d1" })
    );
    assert_eq!(got.lock().unwrap().len(), 1);
}

fn verify_bot(subject: &'static str) -> (DingTalkBot, Calls) {
    bot(false, move |tool, _| match tool {
        "create_draft" | "update_draft" => {
            Ok(json!({ "success": true, "result": { "message": { "id": "d1" } } }))
        }
        "get_email_by_message_id" => Ok(json!({ "success": true, "message": {
            "id": "d1", "subject": subject, "body": "B", "from": { "email": "Me@x.com" },
            "toRecipients": [{ "email": "a@x.com" }], "ccRecipients": ["c@x.com"]
        } })),
        t => panic!("unexpected {t}"),
    })
}

#[tokio::test]
async fn draft_create_verified_reads_back() {
    let o = MailDraftCreateOptions {
        from: "me@x.com".into(),
        to: vec!["a@x.com".into()],
        cc: vec!["c@x.com".into()],
        subject: "S".into(),
        body: Some("B".into()),
    };
    let (b, c) = verify_bot("S");
    let r = b.mail().create_draft_verified(o.clone()).await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        arg(&c, "create_draft", 0),
        json!({ "from": "me@x.com", "subject": "S", "toRecipients": ["a@x.com"], "ccRecipients": ["c@x.com"], "body": "B" })
    );
    assert_eq!(
        arg(&c, "get_email_by_message_id", 0),
        json!({ "email": "me@x.com", "messageId": "d1" })
    );
    assert_eq!(r.data.unwrap()["value"]["id"], "d1");

    let (b, _) = verify_bot("other");
    let r = b.mail().create_draft_verified(o).await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("verification_mismatch"));
    assert!(r.data.unwrap()["receipt"]["result"]["message"]["id"] == "d1");
}

#[tokio::test]
async fn draft_edit_verified() {
    let (b, c) = verify_bot("S2");
    let r = b
        .mail().edit_draft(MailDraftEditOptions {
            from: "me@x.com".into(),
            id: "d1".into(),
            ..Default::default()
        })
        .await;
    assert!(!r.ok && tools(&c).is_empty());
    let r = b
        .mail().edit_draft(MailDraftEditOptions {
            from: "me@x.com".into(),
            id: "d1".into(),
            subject: Some("S2".into()),
            to: Some(vec!["A@x.com".into()]),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        arg(&c, "update_draft", 0),
        json!({ "from": "me@x.com", "id": "d1", "subject": "S2", "toRecipients": ["A@x.com"] })
    );
    assert_eq!(tools(&c), ["update_draft", "get_email_by_message_id"]);
}

/* ---------------- 会话 ---------------- */

#[tokio::test]
async fn thread_list_projects_and_paginates() {
    let (b, c) = bot(false, |_, a| {
        let next = if a.get("cursor").is_some() { "$" } else { "c2" };
        Ok(json!({ "success": true, "result": {
            "conversations": [{ "id": "t1", "subject": "S", "lastModifiedDateTime": "2026-01-01T00:00:00Z", "isRead": false }],
            "nextCursor": next
        } }))
    });
    let r = b
        .mail().list_threads(MailThreadListOptions {
            email: "a@x.com".into(),
            folder: "2".into(),
            start: Some("2026-01-01T00:00:00Z".into()),
            end: Some("2026-02-01T00:00:00Z".into()),
            ascending: Some(true),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        only(&c, "list_mailbox_threads"),
        json!({ "email": "a@x.com", "folderId": "2", "size": 20, "startTime": "2026-01-01T00:00:00Z",
                "endTime": "2026-02-01T00:00:00Z", "isAscending": true })
    );
    let d = r.data.unwrap();
    assert_eq!(
        d["threads"],
        json!([{ "conversationId": "t1", "subject": "S", "lastUpdated": "2026-01-01T00:00:00Z", "isRead": false }])
    );
    assert_eq!(d["complete"], false);
    assert_eq!(d["nextCursor"], "c2");
    clear(&c);

    let r = b
        .mail().list_threads(MailThreadListOptions {
            email: "a@x.com".into(),
            folder: "2".into(),
            cursor: Some("c2".into()),
            limit: Some(5),
            ..Default::default()
        })
        .await;
    let d = r.data.unwrap();
    assert_eq!(d["complete"], true);
    assert!(d.get("nextCursor").is_none());
    assert_eq!(arg(&c, "list_mailbox_threads", 0)["size"], 5);
    clear(&c);

    for o in [
        MailThreadListOptions {
            email: "a".into(),
            folder: "2".into(),
            limit: Some(0),
            ..Default::default()
        },
        MailThreadListOptions {
            email: "a".into(),
            folder: "2".into(),
            start: Some("2026-01-01T08:00:00+08:00".into()),
            ..Default::default()
        },
        MailThreadListOptions {
            email: "a".into(),
            folder: "2".into(),
            start: Some("2026-02-01T00:00:00Z".into()),
            end: Some("2026-01-01T00:00:00Z".into()),
            ..Default::default()
        },
        MailThreadListOptions {
            email: "a".into(),
            ..Default::default()
        },
    ] {
        assert!(!b.mail().list_threads(o).await.ok);
    }
    assert!(tools(&c).is_empty());
}

#[tokio::test]
async fn thread_list_rejects_unproven_response() {
    let (b, _) = bot(false, |_, _| {
        Ok(json!({ "result": { "conversations": [], "nextCursor": "" } }))
    });
    let r = b
        .mail().list_threads(MailThreadListOptions {
            email: "a".into(),
            folder: "2".into(),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("missing_success"));
}

#[tokio::test]
async fn thread_get_update_trash() {
    let (b, c) = bot(false, |tool, a| match tool {
        "get_thread" => Ok(
            json!({ "success": true, "conversation": { "id": a["conversationId"], "messages": [] } }),
        ),
        _ => Ok(json!({ "success": true })),
    });
    let r = b.mail().get_thread("t1", Some("a@x.com")).await;
    assert!(r.ok);
    assert_eq!(
        only(&c, "get_thread"),
        json!({ "email": "a@x.com", "conversationId": "t1" })
    );
    assert_eq!(r.data.unwrap()["value"]["id"], "t1");
    clear(&c);

    b.mail().update_thread("a@x.com", "t1", "addTags", ["g1"])
        .await;
    assert_eq!(
        only(&c, "update_mailbox_thread"),
        json!({ "email": "a@x.com", "id": "t1", "action": "addTags", "tagIds": ["g1"] })
    );
    clear(&c);
    b.mail().batch_update_threads("a@x.com", ["t1,t2"], "markUnread", Vec::<String>::new())
        .await;
    assert_eq!(
        only(&c, "batch_update_mailbox_threads"),
        json!({ "email": "a@x.com", "ids": ["t1", "t2"], "action": "markUnread" })
    );
    clear(&c);
    b.mail().trash_thread("a@x.com", "t1").await;
    assert_eq!(
        only(&c, "trash_mailbox_thread"),
        json!({ "email": "a@x.com", "id": "t1" })
    );
    clear(&c);
    b.mail().batch_trash_threads("a@x.com", ["t1", "t2"]).await;
    assert_eq!(
        only(&c, "batch_trash_mailbox_threads"),
        json!({ "email": "a@x.com", "ids": ["t1", "t2"] })
    );
    clear(&c);

    let many: Vec<String> = (0..101).map(|i| format!("t{i}")).collect();
    assert!(!b.mail().batch_trash_threads("a@x.com", many.clone()).await.ok);
    assert!(
        !b.mail().batch_update_threads("a@x.com", many, "markRead", Vec::<String>::new())
            .await
            .ok
    );
    assert!(
        !b.mail().update_thread("a@x.com", "t1", "removeTags", Vec::<String>::new())
            .await
            .ok
    );
    assert!(tools(&c).is_empty());
}

/* ---------------- 文件夹 / 标签 ---------------- */

#[tokio::test]
async fn folders() {
    let (b, c) = bot(false, |tool, _| match tool {
        "list_folders" => Ok(
            json!({ "success": true, "folders": [{ "id": "2", "displayName": "收件箱", "parentFolderId": "0", "x": 1 }] }),
        ),
        _ => Ok(json!({ "success": true })),
    });
    let r = b.mail().list_folders("a@x.com", None).await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(only(&c, "list_folders"), json!({ "email": "a@x.com" }));
    let d = r.data.unwrap();
    assert_eq!(d["count"], 1);
    assert_eq!(
        d["folders"],
        json!([{ "id": "2", "name": "收件箱", "parentId": "0" }])
    );
    clear(&c);
    b.mail().list_folders("a@x.com", Some("9")).await;
    assert_eq!(
        only(&c, "list_folders"),
        json!({ "email": "a@x.com", "folderId": "9" })
    );
    clear(&c);

    b.mail().create_folder("a@x.com", "项目", Some("9")).await;
    assert_eq!(
        only(&c, "create_mail_folder"),
        json!({ "email": "a@x.com", "name": "项目", "folder": "9" })
    );
    clear(&c);
    b.mail().create_folder("a@x.com", "项目", None).await;
    assert_eq!(
        only(&c, "create_mail_folder"),
        json!({ "email": "a@x.com", "name": "项目" })
    );
    clear(&c);
    b.mail().delete_folder("a@x.com", "9").await;
    assert_eq!(
        only(&c, "delete_mail_folder"),
        json!({ "email": "a@x.com", "id": "9" })
    );
    clear(&c);
    b.mail().update_folder("a@x.com", "9", "新名").await;
    assert_eq!(
        only(&c, "update_mail_folder"),
        json!({ "email": "a@x.com", "id": "9", "name": "新名" })
    );
}

#[tokio::test]
async fn tags() {
    let (b, c) = bot(false, |tool, _| match tool {
        "list_tags" => Ok(json!({ "success": true, "tags": [{ "id": "g1", "name": "重要" }] })),
        _ => Ok(json!({ "success": true })),
    });
    let r = b.mail().list_tags("a@x.com").await;
    assert_eq!(only(&c, "list_tags"), json!({ "email": "a@x.com" }));
    assert_eq!(
        r.data.unwrap()["tags"],
        json!([{ "id": "g1", "name": "重要" }])
    );
    clear(&c);
    b.mail().create_tag("a@x.com", "重要", Some("g0")).await;
    assert_eq!(
        only(&c, "create_mail_tag"),
        json!({ "email": "a@x.com", "name": "重要", "parentId": "g0" })
    );
    clear(&c);
    b.mail().delete_tag("a@x.com", "g1").await;
    assert_eq!(
        only(&c, "delete_mail_tag"),
        json!({ "email": "a@x.com", "id": "g1" })
    );
    clear(&c);
    b.mail().update_tag("a@x.com", "g1", "紧急").await;
    assert_eq!(
        only(&c, "update_mail_tag"),
        json!({ "email": "a@x.com", "id": "g1", "name": "紧急" })
    );
}

/* ---------------- 邮箱用户 ---------------- */

#[tokio::test]
async fn user_search() {
    let (b, c) = bot(false, |_, _| {
        Ok(
            json!({ "success": true, "users": [{ "id": 42, "name": "张三", "email": "z@x.com", "employeeNo": "E1" }], "nextCursor": "" }),
        )
    });
    let r = b
        .mail().search_users(MailUserSearchOptions {
            keyword: Some("张".into()),
            email: Some("a@x.com".into()),
            limit: Some(10),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        only(&c, "search_mail_users"),
        json!({ "keyword": "张", "email": "a@x.com", "size": "10" })
    );
    let d = r.data.unwrap();
    assert_eq!(
        d["users"],
        json!([{ "name": "张三", "email": "z@x.com", "employeeNo": "E1", "userId": 42 }])
    );
    assert_eq!(d["complete"], true);
    clear(&c);

    b.mail().search_users(MailUserSearchOptions {
        employee_no: Some("E1".into()),
        ..Default::default()
    })
    .await;
    assert_eq!(only(&c, "search_mail_users"), json!({ "employeeNo": "E1" }));
    clear(&c);
    assert!(
        !b.mail().search_users(MailUserSearchOptions::default())
            .await
            .ok
    );
    assert!(
        !b.mail().search_users(MailUserSearchOptions {
            keyword: Some(" ".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(tools(&c).is_empty());
}

#[tokio::test]
async fn user_get() {
    let (b, c) = bot(false, |_, _| {
        Ok(
            json!({ "success": true, "result": { "uid": 1, "name": "张三", "orgEmail": "z@x.com" } }),
        )
    });
    let r = b.mail().get_user("z@x.com").await;
    assert!(r.ok);
    assert_eq!(
        only(&c, "get_user_by_org_email"),
        json!({ "orgEmail": "z@x.com" })
    );

    let (b, _) = bot(false, |_, _| Ok(json!({ "result": {} })));
    assert!(!b.mail().get_user("z@x.com").await.ok);
    let (b, _) = bot(false, |_, _| {
        Ok(json!({ "success": true, "result": { "uid": "abc" } }))
    });
    assert!(!b.mail().get_user("z@x.com").await.ok);
}

#[tokio::test]
async fn user_batch_get() {
    let (b, c) = bot(false, |_, _| {
        Ok(json!({ "success": true, "result": {
            "users": [{ "uid": 1, "orgEmail": "A@x.com", "name": "A" }],
            "notFoundOrgEmails": ["b@x.com"]
        } }))
    });
    let r = b.mail().batch_get_users(["a@x.com, b@x.com", "a@x.com"]).await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        only(&c, "batch_get_users_by_org_emails"),
        json!({ "orgEmails": ["a@x.com", "b@x.com", "a@x.com"] })
    );
    assert_eq!(
        r.data.unwrap()["result"]["notFoundOrgEmails"],
        json!(["b@x.com"])
    );

    // 后端因单个非法邮箱拒绝整批 → 逐个兜底
    let (b, c) = bot(false, |tool, a| match tool {
        "batch_get_users_by_org_emails" => {
            Err(DtError::api("orgEmails[1] 必须是完整有效的企业邮箱地址").with_code("1001"))
        }
        _ => match a["orgEmail"].as_str().unwrap() {
            "a@x.com" => {
                Ok(json!({ "success": true, "result": { "uid": 1, "orgEmail": "a@x.com" } }))
            }
            _ => Err(DtError::api("invalid email")),
        },
    });
    let r = b.mail().batch_get_users(["a@x.com", "bad"]).await;
    assert!(!r.ok);
    assert_eq!(
        tools(&c),
        [
            "batch_get_users_by_org_emails",
            "get_user_by_org_email",
            "get_user_by_org_email"
        ]
    );
    assert_eq!(
        arg(&c, "get_user_by_org_email", 1),
        json!({ "orgEmail": "bad" })
    );
    let d = r.data.unwrap();
    assert_eq!(d["succeeded"][0]["found"], true);
    assert_eq!(d["failed"][0]["id"], "bad");

    let (b, c) = ok_bot();
    let many: Vec<String> = (0..101).map(|i| format!("u{i}@x.com")).collect();
    assert!(!b.mail().batch_get_users(many).await.ok);
    assert!(tools(&c).is_empty());
}

/* ---------------- 附件 ---------------- */

#[tokio::test]
async fn attachment_list_and_download() {
    let (b, c) = ok_bot();
    b.mail().list_attachments("a@x.com", "m1").await;
    assert_eq!(
        only(&c, "list_mail_attachments"),
        json!({ "email": "a@x.com", "messageId": "m1" })
    );

    let dir = tmpdir();
    let (base, got) = http_server(b"hello").await;
    let (b, c) = bot_in(dir.clone(), false, move |tool, _| match tool {
        "list_user_mailboxes" => Ok(json!({ "success": true, "emailAccounts": [] })),
        "create_download_session" => {
            Ok(json!({ "result": { "downloadUrl": format!("{base}/dl") } }))
        }
        t => panic!("unexpected {t}"),
    });
    let r = b
        .mail().download_attachment("a@x.com", "m1", "att1", "report.txt", None)
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        tools(&c),
        ["list_user_mailboxes", "create_download_session"]
    );
    assert_eq!(
        arg(&c, "create_download_session", 0),
        json!({ "email": "a@x.com", "messageId": "m1", "attachmentId": "att1" })
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("report.txt")).unwrap(),
        "hello"
    );
    assert_eq!(got.lock().unwrap()[0].0, "GET");
    clear(&c);

    assert!(
        !b.mail().download_attachment("a@x.com", "m1", "att1", "x.txt", Some("../out"))
            .await
            .ok
    );
    assert!(
        !b.mail().download_attachment("a@x.com", "m1", "", "x.txt", None)
            .await
            .ok
    );
    assert!(tools(&c).is_empty());
}

/* ---------------- 模板 ---------------- */

#[tokio::test]
async fn template_crud() {
    let (b, c) = bot(false, |tool, _| match tool {
        "list_user_message_templates" => Ok(
            json!({ "success": true, "templates": [{ "id": "tp1", "name": "N", "subject": "S", "x": 1 }], "nextCursor": "n2" }),
        ),
        _ => Ok(json!({ "success": true })),
    });
    b.mail().create_template(MailTemplateOptions {
        email: "a@x.com".into(),
        name: Some("N".into()),
        subject: Some("S".into()),
        content: Some("B".into()),
        to: vec!["t@x.com".into()],
        ..Default::default()
    })
    .await;
    assert_eq!(
        only(&c, "create_user_message_template"),
        json!({ "email": "a@x.com", "name": "N", "subject": "S", "body": "B", "toRecipients": ["t@x.com"], "isDraft": false })
    );
    clear(&c);
    assert!(
        !b.mail().create_template(MailTemplateOptions {
            email: "a@x.com".into(),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(tools(&c).is_empty());

    let r = b.mail().list_templates("a@x.com", 10, None).await;
    assert_eq!(
        only(&c, "list_user_message_templates"),
        json!({ "email": "a@x.com", "size": "10" })
    );
    let d = r.data.unwrap();
    assert_eq!(
        d["templates"],
        json!([{ "id": "tp1", "name": "N", "subject": "S" }])
    );
    assert_eq!(d["nextCursor"], "n2");
    clear(&c);
    assert!(!b.mail().list_templates("a@x.com", 0, None).await.ok);
    assert!(tools(&c).is_empty());

    b.mail().get_template("a@x.com", "tp1").await;
    assert_eq!(
        only(&c, "get_user_message_template"),
        json!({ "email": "a@x.com", "id": "tp1" })
    );
    clear(&c);
    b.mail().update_template(
        "tp1",
        MailTemplateOptions {
            email: "a@x.com".into(),
            subject: Some("S2".into()),
            cc: vec!["c@x.com".into()],
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        only(&c, "update_user_message_template"),
        json!({ "email": "a@x.com", "id": "tp1", "subject": "S2", "ccRecipients": ["c@x.com"] })
    );
    clear(&c);
    assert!(
        !b.mail().update_template(
            "tp1",
            MailTemplateOptions {
                email: "a@x.com".into(),
                ..Default::default()
            }
        )
        .await
        .ok
    );
    assert!(tools(&c).is_empty());
    b.mail().delete_template("a@x.com", "tp1").await;
    assert_eq!(
        only(&c, "delete_user_message_template"),
        json!({ "email": "a@x.com", "id": "tp1" })
    );
}

#[tokio::test]
async fn template_update_hint_for_non_draft() {
    let (b, _) = bot(false, |_, _| Err(DtError::api("Invalid parameter")));
    let r = b
        .mail().update_template(
            "tp1",
            MailTemplateOptions {
                email: "a@x.com".into(),
                name: Some("N".into()),
                ..Default::default()
            },
        )
        .await;
    assert!(!r.ok);
    assert!(r.error.unwrap().contains("仅支持更新草稿模板"));
}

fn template_bot(name: &'static str) -> (DingTalkBot, Calls) {
    bot(false, move |tool, _| match tool {
        "create_user_message_template" => Ok(json!({ "success": true, "id": "tp1" })),
        "update_user_message_template" => Ok(json!({ "success": true })),
        "get_user_message_template" => Ok(json!({
            "success": true, "id": "tp1", "name": name, "isDraft": true,
            "message": { "subject": "S", "body": "B" }
        })),
        t => panic!("unexpected {t}"),
    })
}

#[tokio::test]
async fn template_create_and_update_verified() {
    let (b, c) = template_bot("N");
    let r = b
        .mail().create_template_verified(MailTemplateVerifiedOptions {
            email: "a@x.com".into(),
            name: Some("N".into()),
            subject: Some("S".into()),
            body: Some("B".into()),
            is_draft: Some(true),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        arg(&c, "create_user_message_template", 0),
        json!({ "email": "a@x.com", "name": "N", "subject": "S", "body": "B", "isDraft": true })
    );
    assert_eq!(
        arg(&c, "get_user_message_template", 0),
        json!({ "email": "a@x.com", "id": "tp1" })
    );
    assert_eq!(r.data.unwrap()["value"]["name"], "N");
    clear(&c);

    // 草稿状态不一致
    let r = b
        .mail().create_template_verified(MailTemplateVerifiedOptions {
            email: "a@x.com".into(),
            name: Some("N".into()),
            subject: Some("S".into()),
            body: Some("B".into()),
            is_draft: Some(false),
            ..Default::default()
        })
        .await;
    assert_eq!(r.error_code.as_deref(), Some("verification_mismatch"));
    clear(&c);

    let r = b
        .mail().update_template_verified(MailTemplateVerifiedOptions {
            email: "a@x.com".into(),
            id: Some("tp1".into()),
            subject: Some("S".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        arg(&c, "update_user_message_template", 0),
        json!({ "email": "a@x.com", "id": "tp1", "subject": "S" })
    );

    let (b, c) = template_bot("old");
    let r = b
        .mail().update_template_verified(MailTemplateVerifiedOptions {
            email: "a@x.com".into(),
            id: Some("tp1".into()),
            name: Some("new".into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("verification_mismatch"));
    clear(&c);
    let r = b
        .mail().update_template_verified(MailTemplateVerifiedOptions {
            email: "a@x.com".into(),
            id: Some("tp1".into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok && tools(&c).is_empty());
}

/* ---------------- 联系人 ---------------- */

#[tokio::test]
async fn contacts() {
    let (b, c) = bot(false, |tool, _| match tool {
        "list_user_mail_contacts" => Ok(
            json!({ "success": true, "contacts": [{ "id": "c1", "email": "p@x.com", "name": "P" }], "nextCursor": "$" }),
        ),
        _ => Ok(json!({ "success": true })),
    });
    b.mail().create_contact(
        "a@x.com",
        MailContactOptions {
            contact_email: Some("p@x.com".into()),
            display_name: Some("P".into()),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        only(&c, "create_user_mail_contact"),
        json!({ "email": "a@x.com", "contactEmail": "p@x.com", "displayName": "P" })
    );
    clear(&c);
    assert!(
        !b.mail().create_contact("a@x.com", MailContactOptions::default())
            .await
            .ok
    );
    assert!(tools(&c).is_empty());

    let r = b.mail().list_contacts("a@x.com", 20, Some("cur")).await;
    assert_eq!(
        only(&c, "list_user_mail_contacts"),
        json!({ "email": "a@x.com", "size": "20", "cursor": "cur" })
    );
    let d = r.data.unwrap();
    assert_eq!(
        d["contacts"],
        json!([{ "id": "c1", "contactEmail": "p@x.com", "displayName": "P" }])
    );
    assert_eq!(d["complete"], true);
    clear(&c);

    b.mail().update_contact(
        "a@x.com",
        "c1",
        MailContactOptions {
            first_name: Some("F".into()),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        only(&c, "update_user_mail_contact"),
        json!({ "email": "a@x.com", "contactId": "c1", "firstName": "F" })
    );
    clear(&c);
    b.mail().batch_delete_contacts("a@x.com", ["c1,c2"]).await;
    assert_eq!(
        only(&c, "batch_delete_user_mail_contacts"),
        json!({ "email": "a@x.com", "contactIds": ["c1", "c2"] })
    );
}

/* ---------------- 自动回复 / 规则 / 黑白名单 ---------------- */

#[tokio::test]
async fn auto_reply() {
    let (b, c) = ok_bot();
    b.mail().get_auto_reply("a@x.com").await;
    assert_eq!(only(&c, "get_auto_reply"), json!({ "email": "a@x.com" }));
    clear(&c);
    b.mail().update_auto_reply(
        "a@x.com",
        MailAutoReplyOptions {
            enabled: true,
            start: "2026/07/01 09:00:00 +0800".into(),
            end: "2026/07/07 18:00:00 +0800".into(),
            scope: "all".into(),
            content: "出差".into(),
        },
    )
    .await;
    assert_eq!(
        only(&c, "update_auto_reply"),
        json!({ "email": "a@x.com", "enabled": true, "startTime": "2026/07/01 09:00:00 +0800",
                "endTime": "2026/07/07 18:00:00 +0800", "scope": "all", "content": "出差" })
    );
    clear(&c);
    assert!(
        !b.mail().update_auto_reply("a@x.com", MailAutoReplyOptions::default())
            .await
            .ok
    );
    assert!(tools(&c).is_empty());
}

#[tokio::test]
async fn rules() {
    let (b, c) = ok_bot();
    b.mail().list_rules("a@x.com").await;
    assert_eq!(only(&c, "list_mail_rules"), json!({ "email": "a@x.com" }));
    clear(&c);

    let conds = json!([{ "object": "from", "or": [{ "and": [{ "operation": "oneof", "keyword": "a@t.com" }] }] }]);
    let actions = json!([{ "action": "ActFlagMail2", "parameters": ["asread"] }]);
    let o = MailRuleOptions {
        name: "VIP".into(),
        enabled: true,
        conditions: Some(conds.clone()),
        actions: actions.clone(),
    };
    b.mail().create_rule("a@x.com", o.clone()).await;
    assert_eq!(
        only(&c, "create_mail_rule"),
        json!({ "email": "a@x.com", "name": "VIP", "enabled": true, "conditions": conds, "actions": actions })
    );
    clear(&c);
    b.mail().update_rule(
        "a@x.com",
        "r1",
        MailRuleOptions {
            conditions: None,
            ..o.clone()
        },
    )
    .await;
    assert_eq!(
        only(&c, "update_mail_rule"),
        json!({ "email": "a@x.com", "id": "r1", "name": "VIP", "enabled": true, "actions": actions })
    );
    clear(&c);

    let bad = json!([{ "object": "subject", "or": [{ "and": [{ "operation": "oneof" }] }] }]);
    assert!(
        !b.mail().create_rule(
            "a@x.com",
            MailRuleOptions {
                conditions: Some(bad),
                ..o.clone()
            }
        )
        .await
        .ok
    );
    let bad = json!([{ "object": "cc", "or": [] }]);
    assert!(
        !b.mail().create_rule(
            "a@x.com",
            MailRuleOptions {
                conditions: Some(bad),
                ..o.clone()
            }
        )
        .await
        .ok
    );
    assert!(
        !b.mail().create_rule(
            "a@x.com",
            MailRuleOptions {
                actions: json!({}),
                ..o
            }
        )
        .await
        .ok
    );
    assert!(tools(&c).is_empty());

    b.mail().delete_rule("a@x.com", "r1").await;
    assert_eq!(
        only(&c, "delete_mail_rule"),
        json!({ "email": "a@x.com", "id": "r1" })
    );
    clear(&c);
    b.mail().reorder_rules("a@x.com", "r1", "up").await;
    assert_eq!(
        only(&c, "adjust_mail_rule"),
        json!({ "email": "a@x.com", "id": "r1", "direction": "up" })
    );
}

#[tokio::test]
async fn allow_and_block_lists() {
    let (b, c) = ok_bot();
    b.mail().list_allowed_senders("a@x.com").await;
    assert_eq!(
        only(&c, "list_mailbox_allowlist"),
        json!({ "email": "a@x.com" })
    );
    clear(&c);
    b.mail().add_allowed_senders("a@x.com", ["v@x.com, @y.com"]).await;
    assert_eq!(
        only(&c, "add_mailbox_allowlist"),
        json!({ "email": "a@x.com", "entries": ["v@x.com", "@y.com"] })
    );
    clear(&c);
    b.mail().remove_allowed_senders("a@x.com", ["@y.com"]).await;
    assert_eq!(
        only(&c, "remove_mailbox_allowlist"),
        json!({ "email": "a@x.com", "entries": ["@y.com"] })
    );
    clear(&c);
    b.mail().list_blocked_senders("a@x.com").await;
    assert_eq!(
        only(&c, "list_mailbox_blocklist"),
        json!({ "email": "a@x.com" })
    );
    clear(&c);
    b.mail().add_blocked_senders("a@x.com", ["s@spam.com"]).await;
    assert_eq!(
        only(&c, "add_mailbox_blocklist"),
        json!({ "email": "a@x.com", "entries": ["s@spam.com"] })
    );
    clear(&c);
    b.mail().remove_blocked_senders("a@x.com", ["s@spam.com"]).await;
    assert_eq!(
        only(&c, "remove_mailbox_blocklist"),
        json!({ "email": "a@x.com", "entries": ["s@spam.com"] })
    );
    clear(&c);
    assert!(!b.mail().add_blocked_senders("a@x.com", [" , "]).await.ok);
    assert!(tools(&c).is_empty());
}

/* ---------------- 邮箱日历 ---------------- */

#[tokio::test]
async fn mailbox_calendars() {
    let (b, c) = ok_bot();
    b.mail().list_calendars("a@x.com").await;
    assert_eq!(
        only(&c, "list_mailbox_calendars"),
        json!({ "email": "a@x.com" })
    );
    clear(&c);
    b.mail().list_calendar_events(
        "a@x.com",
        "cal1",
        "2026-01-01T00:00:00Z",
        "2026-01-31T00:00:00Z",
        Some("k"),
    )
    .await;
    assert_eq!(
        only(&c, "list_mailbox_calendar_events"),
        json!({ "email": "a@x.com", "id": "cal1", "startTime": "2026-01-01T00:00:00Z",
                "endTime": "2026-01-31T00:00:00Z", "cursor": "k" })
    );
    clear(&c);
    assert!(
        !b.mail().list_calendar_events("a@x.com", "cal1", "", "x", None)
            .await
            .ok
    );
    assert!(tools(&c).is_empty());
}

/* ---------------- 摘要类快捷命令 ---------------- */

fn smart_bot() -> (DingTalkBot, Calls) {
    bot(false, |tool, a| match tool {
        "list_user_mailboxes" => Ok(json!({ "success": true, "emailAccounts": ["me@x.com"] })),
        "list_folders" => Ok(
            json!({ "success": true, "folders": [{ "id": "1", "displayName": "已发送" }, { "id": "2", "displayName": "Inbox" }] }),
        ),
        "search_emails" => Ok(
            json!({ "success": true, "total": 1, "nextCursor": "$", "messages": [{
            "id": "m1", "subject": "Hi", "from": { "name": "A", "email": "a@x.com" },
            "receivedDateTime": "2026-01-02T00:00:00Z", "date": "2026-01-01"
        }] }),
        ),
        "list_mailbox_threads" => Ok(
            json!({ "success": true, "result": { "nextCursor": "", "conversations": [{
            "id": "t1", "subject": "S", "senders": [{ "name": "B", "email": "b@x.com" }, { "email": "c@x.com" }],
            "lastModifiedDateTime": "2026-01-03T00:00:00Z"
        }] } }),
        ),
        "search_mail_users" => Ok(json!({ "success": true, "nextCursor": "$", "users": [{
            "userId": "u1", "displayName": "张三", "mail": "z@x.com", "jobNumber": 7, "title": "工程师"
        }] })),
        t => panic!("unexpected {t} {a}"),
    })
}

#[tokio::test]
async fn triage_locates_inbox() {
    let (b, c) = smart_bot();
    let r = b.mail().triage_inbox(None, None, None, None).await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        tools(&c),
        ["list_user_mailboxes", "list_folders", "search_emails"]
    );
    assert_eq!(arg(&c, "list_folders", 0), json!({ "email": "me@x.com" }));
    assert_eq!(
        arg(&c, "search_emails", 0),
        json!({ "email": "me@x.com", "query": "folderId:2", "size": "20" })
    );
    let d = r.data.unwrap();
    assert_eq!(
        d["messages"],
        json!([{ "messageId": "m1", "subject": "Hi", "from": "A <a@x.com>", "date": "2026-01-02T00:00:00Z" }])
    );
    assert_eq!(d["complete"], true);
    clear(&c);

    b.mail().triage_inbox(Some("isRead:false"), Some("a@x.com"), Some(5), Some("c1"))
        .await;
    assert_eq!(
        only(&c, "search_emails"),
        json!({ "email": "a@x.com", "query": "isRead:false", "size": "5", "cursor": "c1" })
    );
    clear(&c);
    assert!(
        !b.mail().triage_inbox(None, Some("a@x.com"), Some(101), None)
            .await
            .ok
    );
    assert!(tools(&c).is_empty());
}

#[tokio::test]
async fn search_and_unread_summaries() {
    let (b, c) = smart_bot();
    let r = b
        .mail().search_mails("subject:Hi", Some("a@x.com"), None, None)
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        only(&c, "search_emails"),
        json!({ "email": "a@x.com", "query": "subject:Hi", "size": "20" })
    );
    // +search-mail 的日期候选字段先取 date
    assert_eq!(r.data.unwrap()["messages"][0]["date"], "2026-01-01");
    clear(&c);
    assert!(!b.mail().search_mails(" ", Some("a@x.com"), None, None).await.ok);
    assert!(tools(&c).is_empty());

    let r = b.mail().list_unread(None, Some(3), None).await;
    assert!(r.ok);
    assert_eq!(
        arg(&c, "search_emails", 0),
        json!({ "email": "me@x.com", "query": "isRead:false", "size": "3" })
    );
}

#[tokio::test]
async fn search_empty_sentinel_and_bad_sender() {
    let (b, _) = bot(false, |_, _| {
        Ok(
            json!({ "success": true, "total": 0, "nextCursor": "", "messages": [{ "toRecipients": null, "tags": null }] }),
        )
    });
    let r = b.mail().list_unread(Some("a@x.com"), None, None).await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(r.data.unwrap()["count"], 0);

    let (b, _) = bot(false, |_, _| {
        Ok(
            json!({ "success": true, "total": 1, "nextCursor": "$", "messages": [{ "id": "m1", "from": null }] }),
        )
    });
    let r = b.mail().list_unread(Some("a@x.com"), None, None).await;
    assert_eq!(r.error_code.as_deref(), Some("malformed_sender"));
}

#[tokio::test]
async fn recent_mail_threads() {
    let (b, c) = smart_bot();
    let r = b.mail().list_recent(None, None, Some(10), None).await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        tools(&c),
        [
            "list_user_mailboxes",
            "list_folders",
            "list_mailbox_threads"
        ]
    );
    assert_eq!(
        arg(&c, "list_mailbox_threads", 0),
        json!({ "email": "me@x.com", "folderId": "2", "size": 10 })
    );
    assert_eq!(
        r.data.unwrap()["mails"],
        json!([{ "subject": "S", "from": ["B <b@x.com>", "c@x.com"], "date": "2026-01-03T00:00:00Z", "threadId": "t1" }])
    );
    clear(&c);
    b.mail().list_recent(Some("a@x.com"), Some("5"), None, Some("k"))
        .await;
    assert_eq!(
        only(&c, "list_mailbox_threads"),
        json!({ "email": "a@x.com", "folderId": "5", "size": 20, "cursor": "k" })
    );
}

#[tokio::test]
async fn find_mail_user_projection() {
    let (b, c) = smart_bot();
    let r = b.mail().find_user("张", Some(5), None).await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        only(&c, "search_mail_users"),
        json!({ "keyword": "张", "size": "5" })
    );
    assert_eq!(
        r.data.unwrap()["users"],
        json!([{ "name": "张三", "nickname": "张三", "email": "z@x.com", "employeeNo": 7,
                 "jobTitle": "工程师", "workLocation": "", "id": "u1" }])
    );
    clear(&c);
    assert!(!b.mail().find_user("", None, None).await.ok);
    assert!(tools(&c).is_empty());
}

/* ---------------- dry_run ---------------- */

#[tokio::test]
async fn writes_respect_dry_run() {
    let (b, c) = bot(true, |_, _| unreachable!());
    let r = b.mail().delete_folder("a@x.com", "9").await;
    assert!(r.ok && r.dry_run);
    assert_eq!(r.tool.as_deref(), Some("mail/delete_mail_folder"));
    assert_eq!(
        r.arguments.unwrap(),
        json!({ "email": "a@x.com", "id": "9" })
    );
    let r = b.mail().share_mail_to_chat("a@x.com", "m1", ["u1"]).await;
    assert!(r.ok && r.dry_run);
    let r = b
        .mail().create_draft_verified(MailDraftCreateOptions {
            from: "me@x.com".into(),
            subject: "S".into(),
            ..Default::default()
        })
        .await;
    assert!(r.ok && r.dry_run);
    assert!(tools(&c).is_empty());
}
