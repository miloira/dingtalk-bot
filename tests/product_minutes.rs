//! `minutes` 产品（AI 听记）移植的离线测试：假 ToolCaller，断言实际发出的 product / tool / 参数，不访问钉钉。
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::minutes::*;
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
    let d = std::env::temp_dir().join(format!(
        "dingtalk-bot-minutes-{}",
        uuid::Uuid::new_v4().simple()
    ));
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

fn s(v: &str) -> String {
    v.to_string()
}

fn env(result: Value) -> Result<Value, DtError> {
    Ok(json!({ "success": true, "result": result }))
}

fn basic(id: &str, title: &str) -> Result<Value, DtError> {
    env(json!({ "taskUuid": id, "title": title }))
}

/// 本机 HTTP 服务：记录每个请求的方法与正文字节数，回固定正文。
async fn http_server(body: &'static [u8]) -> (String, Arc<Mutex<Vec<(String, usize)>>>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let got: Arc<Mutex<Vec<(String, usize)>>> = Default::default();
    let g = got.clone();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let g = g.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let (head_end, len, method) = loop {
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
                        let method = head.split(' ').next().unwrap_or_default().to_string();
                        break (i + 4, len, method);
                    }
                };
                while buf.len() < head_end + len {
                    let n = s.read(&mut tmp).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                g.lock().unwrap().push((method, buf.len() - head_end));
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(head.as_bytes()).await;
                let _ = s.write_all(body).await;
            });
        }
    });
    (format!("http://{addr}"), got)
}

fn list_page(items: Value, has_more: bool, next: &str) -> Result<Value, DtError> {
    let mut r = json!({ "itemList": items, "hasMore": has_more });
    if !next.is_empty() {
        r["nextToken"] = json!(next);
    }
    env(r)
}

fn transcript(paragraphs: Value) -> Result<Value, DtError> {
    env(json!({ "paragraphList": paragraphs, "hasNext": false }))
}

/* ---------------- 列表 / 搜索 ---------------- */

#[tokio::test]
async fn list_mine_projects_and_sends_filters() {
    let (b, c) = bot(|_, _| {
        list_page(
            json!([{ "taskUuid": "u1", "title": "周会", "creatorName": "张三", "createTime": 1, "x": 9 }]),
            false,
            "",
        )
    });
    let r = b
        .minutes().list_my_minutes(MinutesListOptions {
            query: Some(s("周会")),
            start: Some(s("2026-03-01")),
            end: Some(s("2026-03-02")),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let (p, t, a) = only(&c);
    assert_eq!(
        (p.as_str(), t.as_str()),
        ("minutes", "list_by_keyword_and_time_range")
    );
    assert_eq!(a["belongingConditionId"], "created");
    assert_eq!(a["maxResults"], 10);
    assert_eq!(a["keyword"], "周会");
    assert_eq!(a["createTimeStart"], 1772294400000i64);
    assert_eq!(a["createTimeEnd"], 1772380800000i64);
    let d = r.data.unwrap();
    assert_eq!(d["complete"], true);
    assert_eq!(
        d["minutes"][0],
        json!({ "taskUuid": "u1", "title": "周会", "creator": "张三", "startTime": 1 })
    );
}

#[tokio::test]
async fn list_shared_rejects_missing_has_more() {
    let (b, c) = bot(|_, _| env(json!({ "itemList": [] })));
    let r = b.minutes().list_shared_minutes(MinutesListOptions::default()).await;
    assert!(!r.ok);
    assert!(r.error.unwrap().contains("completeness"));
    assert_eq!(only(&c).2["belongingConditionId"], "shared");
}

#[tokio::test]
async fn list_all_preview_and_page_all_merge() {
    let (b, c) = bot(
        |_, a| match (a["belongingConditionId"].as_str(), a.get("nextToken")) {
            (Some("noLimit"), _) => list_page(json!([{ "taskUuid": "a" }]), true, "n1"),
            (Some("created"), None) => list_page(json!([{ "taskUuid": "a" }]), true, "m2"),
            (Some("created"), Some(_)) => list_page(json!([{ "taskUuid": "b" }]), false, ""),
            _ => list_page(json!([{ "taskUuid": "b" }, { "taskUuid": "c" }]), false, ""),
        },
    );
    let r = b.minutes().list_all_minutes(MinutesListOptions::default()).await;
    let d = r.data.unwrap();
    assert_eq!(d["complete"], false);
    assert_eq!(d["nextToken"], "n1");
    assert_eq!(d["nextAction"], "dws minutes +list-all --page-all");
    c.lock().unwrap().clear();

    let r = b
        .minutes().list_all_minutes(MinutesListOptions {
            page_all: true,
            ..Default::default()
        })
        .await;
    let d = r.data.unwrap();
    assert_eq!(d["complete"], true);
    assert_eq!(d["count"], 3);
    assert_eq!(d["scopeLedger"][0]["pages"], 2);
    let calls = c.lock().unwrap().clone();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[1].2["nextToken"], "m2");
    assert_eq!(calls[2].2["belongingConditionId"], "shared");

    let r = b
        .minutes().list_all_minutes(MinutesListOptions {
            page_all: true,
            cursor: Some(s("x")),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
}

#[tokio::test]
async fn list_partial_failure_keeps_rows() {
    let (b, _c) = bot(|_, a| {
        if a.get("nextToken").is_some() {
            Err(DtError::network("boom"))
        } else {
            list_page(json!([{ "taskUuid": "a" }]), true, "t2")
        }
    });
    let r = b
        .minutes().list_my_minutes(MinutesListOptions {
            page_all: true,
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(
        r.error_code.as_deref(),
        Some("minutes_pagination_incomplete")
    );
    assert_eq!(r.data.unwrap()["count"], 1);
}

#[tokio::test]
async fn search_filters_titles() {
    let (b, c) = bot(|_, _| {
        list_page(
            json!([{ "taskUuid": "a", "title": "Q3 周会" }, { "taskUuid": "b", "title": "其他" }]),
            false,
            "",
        )
    });
    let r = b
        .minutes().search_minutes(MinutesSearchOptions {
            query: Some(s("周会")),
            scope: Some(s("mine")),
            start: Some(s("2026-08-01T00:00:00+08:00")),
            ..Default::default()
        })
        .await;
    let d = r.data.unwrap();
    assert_eq!(d["count"], 1);
    assert_eq!(d["scannedCount"], 2);
    let a = only(&c).2;
    assert_eq!(a["belongingConditionId"], "created");
    assert_eq!(a["maxResults"], 20);
    assert_eq!(a["keyword"], "周会");
    assert!(a["createTimeStart"].is_i64());
    c.lock().unwrap().clear();
    assert!(!b.minutes().search_minutes(MinutesSearchOptions::default()).await.ok);
    let bad = b
        .minutes().search_minutes(MinutesSearchOptions {
            start: Some(s("2026-08-01")),
            ..Default::default()
        })
        .await;
    assert!(!bad.ok);
    assert!(c.lock().unwrap().is_empty());
}

/* ---------------- 原子读取 ---------------- */

#[tokio::test]
async fn atomic_reads() {
    let (b, c) = ok();
    for ((tool, r), (p, t, a)) in [
        ("get_minutes_basic_info", b.minutes().get_info("u1").await),
        ("get_minutes_ai_summary", b.minutes().get_summary("u1").await),
        ("get_minutes_keywords", b.minutes().get_keywords("u1").await),
        ("list_minutes_todos", b.minutes().get_todos("u1").await),
        ("query_minutes_audio_url", b.minutes().get_audio("u1").await),
        (
            "query_mind_graph_status",
            b.minutes().get_mind_graph_status("u1").await,
        ),
    ]
    .into_iter()
    .zip(c.lock().unwrap().drain(..).collect::<Vec<_>>())
    {
        assert!(r.ok);
        assert_eq!((p.as_str(), t.as_str()), ("minutes", tool));
        assert_eq!(a, json!({ "taskUuid": "u1" }));
    }
    b.minutes().get_transcription("u1", Some("1"), Some("tok"))
        .await;
    assert_eq!(
        c.lock().unwrap().pop().unwrap().2,
        json!({ "taskUuid": "u1", "direction": "1", "nextToken": "tok" })
    );
    b.minutes().get_transcription("u1", None, None).await;
    assert_eq!(
        c.lock().unwrap().pop().unwrap().2,
        json!({ "taskUuid": "u1", "direction": "0" })
    );
    b.minutes().batch_get_minutes(&[s("a, b"), s("c")]).await;
    let (_, t, a) = c.lock().unwrap().pop().unwrap();
    assert_eq!(t, "batch_get_minutes_details");
    assert_eq!(
        a,
        json!({ "requestBody": { "taskUuids": ["a", "b", "c"] } })
    );
    b.minutes().get_speaker_summary(&[s("a,b")]).await;
    assert_eq!(
        c.lock().unwrap().pop().unwrap(),
        (
            s("minutes"),
            s("get_speaker_summary"),
            json!({ "uuids": ["a", "b"] })
        )
    );
    b.minutes().list_hot_words().await;
    assert_eq!(c.lock().unwrap().pop().unwrap().1, "list_my_hotwords");
    b.minutes().list_tags().await;
    assert_eq!(c.lock().unwrap().pop().unwrap().1, "query_user_tag_list");
    b.minutes().list_minutes_by_tag("t1", Some(20), Some("n")).await;
    assert_eq!(
        c.lock().unwrap().pop().unwrap(),
        (
            s("minutes"),
            s("query_minutes_by_tag_id"),
            json!({ "tagId": "t1", "maxResults": 20, "nextToken": "n" })
        )
    );
    b.minutes().list_audio_memos(MinutesAudioMemoListOptions {
        cursor: Some(5),
        start: Some(s("2026-03-01 08:00:00")),
        ..Default::default()
    })
    .await;
    assert_eq!(
        c.lock().unwrap().pop().unwrap(),
        (
            s("minutes"),
            s("list_audio_memos"),
            json!({ "pageSize": 200, "cursor": 5, "startTime": "2026-03-01T08:00:00+08:00" })
        )
    );
    // 校验失败不发请求
    assert!(!b.minutes().get_info(" ").await.ok);
    assert!(!b.minutes().batch_get_minutes(&[]).await.ok);
    assert!(
        !b.minutes().list_audio_memos(MinutesAudioMemoListOptions {
            max: Some(1001),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(c.lock().unwrap().is_empty());
}

/* ---------------- 原子写 ---------------- */

#[tokio::test]
async fn atomic_writes_send_dws_arguments() {
    let (b, c) = ok();
    let cases: Vec<(ApiResult, &str, Value)> = vec![
        (
            b.minutes().update_title("u1", "新标题").await,
            "update_minutes_title",
            json!({ "taskUuid": "u1", "title": "新标题" }),
        ),
        (
            b.minutes().update_summary("u1", "# 纪要").await,
            "update_minutes_summary",
            json!({ "taskUuid": "u1", "summaryText": "# 纪要" }),
        ),
        (
            b.minutes().replace_text("u1", "旧", "新").await,
            "replace_minutes_text",
            json!({ "taskUuid": "u1", "originalText": "旧", "replacedText": "新" }),
        ),
        (
            b.minutes().create_mind_graph("u1").await,
            "create_mind_graph",
            json!({ "taskUuid": "u1" }),
        ),
        (
            b.minutes().replace_speaker(MinutesSpeakerReplaceOptions {
                id: s("u1"),
                from: s("发言人1"),
                to: s("张三"),
                target_uid: Some(s("99")),
                ..Default::default()
            })
            .await,
            "replace_speaker",
            json!({ "taskUuid": "u1", "speakerNick": "发言人1", "targetNickName": "张三", "targetUid": "99" }),
        ),
        (
            b.minutes().create_speaker_summary(&[s("a,b")]).await,
            "create_speaker_summary",
            json!({ "uuids": ["a", "b"] }),
        ),
        (
            b.minutes().add_hot_word(&[s("DWS, 听记")]).await,
            "add_personal_hot_word",
            json!({ "hotWordList": ["DWS", "听记"] }),
        ),
        (
            b.minutes().delete_hot_word(&[s("DWS")]).await,
            "delete_personal_hotword",
            json!({ "hotWordList": ["DWS"] }),
        ),
        (
            b.minutes().add_permissions(MinutesPermissionAddOptions {
                ids: vec![s("u1,u2")],
                member_staff_ids: vec![s("074360")],
                policy: Some(3),
                cover: Some(false),
                sub_resources: vec![s("Summary")],
                ..Default::default()
            })
            .await,
            "add_member_permission",
            json!({ "uuids": ["u1", "u2"], "policyId": 3, "memberStaffIds": ["074360"], "coverPermission": "false", "roleSubResourceIds": ["Summary"] }),
        ),
        (
            b.minutes().remove_permissions(&[s("u1")], &[s("m1")]).await,
            "remove_member_permission",
            json!({ "uuids": ["u1"], "memberUids": ["m1"] }),
        ),
        (
            b.minutes().apply_permission_atomic("u1", 4).await,
            "apply_minutes_permission",
            json!({ "taskUuid": "u1", "policyId": 4 }),
        ),
        (
            b.minutes().create_upload(MinutesUploadCreateOptions {
                file_name: s("m.mp4"),
                file_size: 10,
                title: Some(s("周会")),
                template_id: Some(s("tp")),
                ..Default::default()
            })
            .await,
            "create_upload_session",
            json!({ "fileName": "m.mp4", "fileSize": 10, "title": "周会", "minutesOption": { "templateId": "tp" } }),
        ),
        (
            b.minutes().create_upload_and_notify(MinutesUploadCreateOptions {
                file_name: s("m.mp4"),
                file_size: 10,
                ..Default::default()
            })
            .await,
            "create_upload_session",
            json!({ "fileName": "m.mp4", "fileSize": 10, "minutesOption": { "enableMessageCard": true } }),
        ),
        (
            b.minutes().complete_upload("s1").await,
            "complete_upload_session",
            json!({ "sessionId": "s1" }),
        ),
        (
            b.minutes().cancel_upload("s1").await,
            "cancel_upload_session",
            json!({ "sessionId": "s1" }),
        ),
    ];
    let calls = c.lock().unwrap().clone();
    assert_eq!(calls.len(), cases.len());
    for ((r, tool, args), (p, t, a)) in cases.into_iter().zip(calls) {
        assert!(r.ok, "{tool}: {r:?}");
        assert_eq!((p.as_str(), t.as_str()), ("minutes", tool));
        assert_eq!(a, args, "{tool}");
    }
    c.lock().unwrap().clear();
    // 校验失败不发请求
    assert!(
        !b.minutes().add_permissions(MinutesPermissionAddOptions {
            ids: vec![s("u1")],
            member_uids: vec![s("m")],
            member_staff_ids: vec![s("s")],
            policy: Some(3),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(
        !b.minutes().add_permissions(MinutesPermissionAddOptions {
            ids: vec![s("u1")],
            member_uids: vec![s("m")],
            policy: Some(5),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(!b.minutes().apply_permission_atomic("u1", 1).await.ok);
    assert!(
        !b.minutes().create_upload(MinutesUploadCreateOptions {
            file_name: s("m.mp4"),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(!b.minutes().add_hot_word(&[s(" , ")]).await.ok);
    assert!(c.lock().unwrap().is_empty());
}

#[tokio::test]
async fn dry_run_skips_writes_and_composites() {
    let cwd = tmpdir();
    std::fs::write(cwd.join("m.mp3"), b"abc").unwrap();
    let (b, c) = bot_in(cwd, true, |_, _| env(json!({})));
    let r = b.minutes().update_title("u1", "x").await;
    assert!(r.ok && r.dry_run);
    assert_eq!(r.arguments.unwrap()["title"], "x");
    let r = b.minutes().stop_record("u1", None).await;
    assert!(r.dry_run);
    let r = b.minutes().update_title_verified("u1", "x").await;
    assert_eq!(r.data.unwrap()["executed"], false);
    let r = b
        .minutes().upload_file(MinutesUploadOptions {
            file: s("m.mp3"),
            ..Default::default()
        })
        .await;
    let d = r.data.unwrap();
    assert_eq!(d["sizeBytes"], 3);
    assert_eq!(d["completeTimeoutSeconds"], 90);
    assert_eq!(
        b.minutes().sync_hot_words(&[s("a")]).await.data.unwrap()["operation"],
        "minutes.sync_asr"
    );
    assert!(
        b.minutes().share_minutes(MinutesShareOptions {
            ids: vec![s("u")],
            member_uids: vec![s("m")],
            permission: s("view"),
            ..Default::default()
        })
        .await
        .dry_run
    );
    assert!(
        b.minutes().wrap_up_record(MinutesRecordWrapUpOptions {
            id: s("u"),
            ..Default::default()
        })
        .await
        .dry_run
    );
    assert!(
        b.minutes().generate_mind_graph(MinutesPollOptions {
            id: s("u"),
            ..Default::default()
        })
        .await
        .dry_run
    );
    assert!(b.minutes().create_tag("周会").await.dry_run);
    assert!(c.lock().unwrap().is_empty());
}

/* ---------------- 录音 ---------------- */

#[tokio::test]
async fn record_commands_validate_receipt() {
    let (b, c) = bot(|_, a| {
        let cmd = a["cmd"].as_str().unwrap();
        match cmd {
            "create" => env(json!({ "cmd": "create", "taskUuid": "new1" })),
            "pause" => env(json!({ "cmd": "pause", "uuid": "other" })),
            _ => env(json!({ "cmd": cmd, "uuid": a["uuid"] })),
        }
    });
    let r = b.minutes().start_record(Some("sess")).await;
    let d = r.data.unwrap();
    assert_eq!(d["bound"], true);
    assert_eq!(d["taskUuid"], "new1");
    assert_eq!(
        only(&c),
        (
            s("minutes"),
            s(RECORD_TOOL),
            json!({ "cmd": "create", "sessionId": "sess" })
        )
    );
    c.lock().unwrap().clear();
    let r = b.minutes().pause_record("u1", None).await;
    assert!(!r.ok, "task UUID mismatch must fail");
    let r = b.minutes().resume_record("u1", None).await;
    assert!(r.ok);
    let r = b.minutes().stop_record("u1", None).await;
    assert_eq!(r.data.unwrap()["command"], "end");
    let calls = c.lock().unwrap().clone();
    assert_eq!(calls[0].2, json!({ "cmd": "pause", "uuid": "u1" }));
    assert_eq!(calls[2].2, json!({ "cmd": "end", "uuid": "u1" }));
}

#[tokio::test]
async fn record_start_unbound() {
    let (b, _) = bot(|_, _| env(json!({ "cmd": "create" })));
    let d = b.minutes().start_record(None).await.data.unwrap();
    assert_eq!(d["controlReady"], false);
    assert_eq!(d["reason"], "gateway_did_not_return_task_uuid");
}

#[tokio::test]
async fn record_wrap_up_collects_artifacts() {
    let (b, c) = bot(|t, a| match t {
        RECORD_TOOL => env(json!({ "cmd": "end", "uuid": a["uuid"] })),
        "get_minutes_ai_summary" => env(json!({ "fullSummary": "# 结论" })),
        "list_minutes_todos" => env(json!({ "actions": [{ "content": "写周报" }] })),
        _ => panic!("unexpected {t}"),
    });
    let r = b
        .minutes().wrap_up_record(MinutesRecordWrapUpOptions {
            id: s("u1"),
            artifacts: vec![s("summary,todos")],
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let d = r.data.unwrap();
    assert_eq!(d["artifacts"]["summary"], "# 结论");
    assert_eq!(d["artifacts"]["todos"]["state"], "ready");
    assert_eq!(
        tools(&c),
        vec![RECORD_TOOL, "get_minutes_ai_summary", "list_minutes_todos"]
    );
}

#[tokio::test]
async fn record_wrap_up_reports_unsupported_todos() {
    let (b, _) = bot(|t, a| match t {
        RECORD_TOOL => env(json!({ "cmd": "end", "uuid": a["uuid"] })),
        _ => env(json!({ "other": 1 })),
    });
    let r = b
        .minutes().wrap_up_record(MinutesRecordWrapUpOptions {
            id: s("u1"),
            artifacts: vec![s("todos")],
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(
        r.error_code.as_deref(),
        Some("minutes_record_wrap_up_incomplete")
    );
    assert_eq!(r.data.unwrap()["failures"][0]["state"], "unsupported_shape");
}

/* ---------------- 写后读回 ---------------- */

#[tokio::test]
async fn update_title_verified_reads_back() {
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = n.clone();
    let (b, c) = bot(move |t, _| match t {
        "get_minutes_basic_info" => {
            if n2.fetch_add(1, Ordering::SeqCst) == 0 {
                basic("u1", "旧")
            } else {
                basic("u1", "新")
            }
        }
        _ => env(json!({})),
    });
    let r = b.minutes().update_title_verified("u1", " 新 ").await;
    let d = r.data.unwrap();
    assert_eq!(d["changed"], true);
    assert_eq!(d["before"], "旧");
    assert_eq!(
        c.lock().unwrap()[1].2,
        json!({ "taskUuid": "u1", "title": "新" })
    );
    // 已是目标标题：不写
    c.lock().unwrap().clear();
    let r = b.minutes().update_title_verified("u1", "新").await;
    assert_eq!(r.data.unwrap()["changed"], false);
    assert_eq!(tools(&c), vec!["get_minutes_basic_info"]);
}

#[tokio::test]
async fn update_summary_verified_protects_images() {
    let (b, c) = bot(|t, a| match t {
        "get_minutes_ai_summary" => env(json!({ "fullSummary": "![图](https://x/a.png) 正文" })),
        _ => panic!("unexpected {t} {a}"),
    });
    let r = b.minutes().update_summary_verified("u1", "新正文").await;
    assert!(!r.ok);
    assert!(r.error.unwrap().contains("图片"));
    assert_eq!(tools(&c), vec!["get_minutes_ai_summary"]);

    let after = "![图](https://x/a.png) 新正文";
    let n = Arc::new(AtomicUsize::new(0));
    let (b, c) = bot(move |t, _| match t {
        "get_minutes_ai_summary" if n.fetch_add(1, Ordering::SeqCst) == 0 => {
            env(json!({ "fullSummary": "![图](https://x/a.png) 正文" }))
        }
        "get_minutes_ai_summary" => env(json!({ "fullSummary": after })),
        _ => env(json!({})),
    });
    let r = b.minutes().update_summary_verified("u1", after).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        c.lock().unwrap()[1].2,
        json!({ "taskUuid": "u1", "summaryText": after })
    );
}

#[tokio::test]
async fn speaker_replace_verified_counts_paragraphs() {
    let n = Arc::new(AtomicUsize::new(0));
    let (b, c) = bot(move |t, _| match t {
        "get_minutes_transcription" if n.fetch_add(1, Ordering::SeqCst) == 0 => transcript(json!([
            { "paragraphId": "p1", "speakerNick": "发言人1" },
            { "paragraphId": "p2", "speakerNick": "发言人1" },
            { "paragraphId": "p2", "speakerNick": "发言人1" }
        ])),
        "get_minutes_transcription" => transcript(json!([
            { "paragraphId": "p1", "speakerNick": "张三" },
            { "paragraphId": "p2", "speakerNick": "张三" }
        ])),
        _ => env(json!({})),
    });
    let r = b
        .minutes().replace_speaker_verified(MinutesSpeakerReplaceOptions {
            id: s("u1"),
            from: s("发言人1"),
            to: s("张三"),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.data.unwrap()["affectedParagraphs"], 2);
    let calls = c.lock().unwrap().clone();
    assert_eq!(calls[0].2, json!({ "taskUuid": "u1", "direction": "0" }));
    assert_eq!(
        calls[1].2,
        json!({ "taskUuid": "u1", "speakerNick": "发言人1", "targetNickName": "张三" })
    );
    assert!(
        !b.minutes().replace_speaker_verified(MinutesSpeakerReplaceOptions {
            id: s("u1"),
            from: s("a"),
            to: s(" a "),
            ..Default::default()
        })
        .await
        .ok
    );
}

/* ---------------- 思维导图 / 发言人洞察 ---------------- */

#[tokio::test]
async fn mindmap_polls_until_terminal() {
    let (b, c) = bot(|t, _| match t {
        "create_mind_graph" => Ok(json!({})),
        _ => env(json!({ "taskStatus": 1, "url": "x" })),
    });
    let r = b
        .minutes().generate_mind_graph(MinutesPollOptions {
            id: s("u1"),
            ..Default::default()
        })
        .await;
    let d = r.data.unwrap();
    assert_eq!(d["complete"], true);
    assert_eq!(d["createAcknowledged"], false);
    assert_eq!(
        tools(&c),
        vec!["create_mind_graph", "query_mind_graph_status"]
    );

    let (b, c) = bot(|_, _| env(json!({ "taskStatus": "2" })));
    let r = b
        .minutes().generate_mind_graph(MinutesPollOptions {
            id: s("u1"),
            resume: true,
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("minutes_mindmap_failed"));
    assert_eq!(tools(&c), vec!["query_mind_graph_status"]);
}

#[tokio::test]
async fn speaker_insights_ready_and_timeout() {
    let (b, c) = bot(|t, _| match t {
        "create_speaker_summary" => env(json!({ "taskId": "k1", "status": "Processing" })),
        _ => env(
            json!({ "taskId": "k1", "status": "completed", "innerStatus": "Finished",
            "success": true, "content": "张三：结论", "errorMsg": "" }),
        ),
    });
    let r = b
        .minutes().generate_speaker_insights(MinutesPollOptions {
            id: s("u1"),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let d = r.data.unwrap();
    assert_eq!(d["state"], "ready");
    assert_eq!(d["createStatus"], "processing");
    assert!(d.get("recovery").is_none());
    assert_eq!(c.lock().unwrap()[0].2, json!({ "uuids": ["u1"] }));

    let (b, _) = bot(|_, _| env(json!({ "taskId": "k1", "status": "processing" })));
    let r = b
        .minutes().generate_speaker_insights(MinutesPollOptions {
            id: s("u1"),
            resume: true,
            timeout: Some(1),
            interval: Some(1),
            task_id: Some(s("k1")),
        })
        .await;
    assert!(!r.ok);
    assert_eq!(
        r.error_code.as_deref(),
        Some("minutes_speaker_insights_timeout")
    );
    let d = r.data.unwrap();
    assert_eq!(d["state"], "pending");
    assert_eq!(d["recovery"]["nextCommand"][5], "--resume");
}

/* ---------------- 热词 ---------------- */

#[tokio::test]
async fn prepare_and_sync_asr() {
    let state = Arc::new(Mutex::new(vec![s("旧词"), s("DWS")]));
    let st = state.clone();
    let (b, c) = bot(move |t, a| {
        let mut w = st.lock().unwrap();
        let list: Vec<String> = a
            .get("hotWordList")
            .and_then(Value::as_array)
            .map(|x| x.iter().map(|v| v.as_str().unwrap().to_string()).collect())
            .unwrap_or_default();
        match t {
            "add_personal_hot_word" => w.extend(list),
            "delete_personal_hotword" => w.retain(|x| !list.contains(x)),
            _ => {}
        }
        env(json!({ "hotWordList": w.clone() }))
    });
    let r = b.minutes().prepare_hot_words(&[s("DWS,听记")]).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.data.unwrap()["add"], json!(["听记"]));
    assert_eq!(c.lock().unwrap()[1].2, json!({ "hotWordList": ["听记"] }));
    c.lock().unwrap().clear();
    let r = b.minutes().sync_hot_words(&[s("DWS")]).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        tools(&c),
        vec![
            "list_my_hotwords",
            "delete_personal_hotword",
            "list_my_hotwords"
        ]
    );
    assert_eq!(
        c.lock().unwrap()[1].2,
        json!({ "hotWordList": ["听记", "旧词"] })
    );
    assert_eq!(*state.lock().unwrap(), vec![s("DWS")]);
}

/* ---------------- 权限 ---------------- */

#[tokio::test]
async fn apply_permission_semantic() {
    let (b, c) = bot(|_, _| env(json!({ "applied": true })));
    let r = b.minutes().apply_permission("u1", "download").await;
    assert_eq!(r.data.unwrap()["requested"], true);
    assert_eq!(
        only(&c),
        (
            s("minutes"),
            s("apply_minutes_permission"),
            json!({ "taskUuid": "u1", "policyId": 3 })
        )
    );
    assert!(!b.minutes().apply_permission("u1", "admin").await.ok);
}

#[tokio::test]
async fn share_stops_at_first_failure() {
    let (b, c) = bot(|_, a| {
        if a["memberUids"][0] == "m2" {
            Err(DtError::business("denied"))
        } else {
            env(json!({}))
        }
    });
    let r = b
        .minutes().share_minutes(MinutesShareOptions {
            ids: vec![s("u1,u2")],
            member_uids: vec![s("m1,m2,m3")],
            permission: s("edit"),
            cover: Some(true),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("minutes_permission_partial"));
    let d = r.data.unwrap();
    assert_eq!(d["succeeded"], 1);
    assert_eq!(d["unattempted"], json!(["m3"]));
    let calls = c.lock().unwrap().clone();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].1, "add_member_permission");
    assert_eq!(
        calls[0].2,
        json!({ "policyId": 2, "coverPermission": "true", "uuids": ["u1", "u2"], "memberUids": ["m1"] })
    );
}

#[tokio::test]
async fn unshare_preflight_and_result_map() {
    let (b, c) = bot(|t, a| match t {
        "get_minutes_basic_info" => basic(a["taskUuid"].as_str().unwrap(), "x"),
        _ => {
            let m = a["memberUids"][0].clone();
            env(json!({ "resultMap": { "u1": [m] } }))
        }
    });
    let r = b
        .minutes().unshare_minutes(MinutesUnshareOptions {
            ids: vec![s("u1")],
            member_uids: vec![s("m1"), s("m2")],
            failure_policy: Some(s("continue")),
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.data.unwrap()["succeeded"], 2);
    assert_eq!(
        tools(&c),
        vec![
            "get_minutes_basic_info",
            "remove_member_permission",
            "remove_member_permission"
        ]
    );
    assert_eq!(
        c.lock().unwrap()[2].2,
        json!({ "uuids": ["u1"], "memberUids": ["m2"] })
    );

    // resultMap 未覆盖目标 → 失败
    let (b, _) = bot(|t, a| match t {
        "get_minutes_basic_info" => basic(a["taskUuid"].as_str().unwrap(), "x"),
        _ => env(json!({ "resultMap": { "u1": [] } })),
    });
    let r = b
        .minutes().unshare_minutes(MinutesUnshareOptions {
            ids: vec![s("u1")],
            member_uids: vec![s("m1")],
            failure_policy: None,
        })
        .await;
    assert!(!r.ok);
}

/* ---------------- 下载 / 上传 / 导出 ---------------- */

#[tokio::test]
async fn download_url_only_and_file() {
    let (base, _) = http_server(b"MEDIA").await;
    let url = format!("{base}/a/rec.MP3?Signature=1");
    let cwd = tmpdir();
    let u2 = url.clone();
    let (b, c) = bot_in(cwd.clone(), false, move |_, a| {
        if a["taskUuid"] == "bad" {
            env(json!({}))
        } else {
            env(json!({ "audioUrl": u2 }))
        }
    });
    let r = b
        .minutes().download_media(MinutesDownloadOptions {
            ids: vec![s("u1")],
            url_only: true,
            ..Default::default()
        })
        .await;
    assert_eq!(r.data.unwrap()["results"][0]["url"], url.as_str());
    assert_eq!(
        only(&c),
        (
            s("minutes"),
            s("query_minutes_audio_url"),
            json!({ "taskUuid": "u1" })
        )
    );

    let r = b
        .minutes().download_media(MinutesDownloadOptions {
            ids: vec![s("u1,bad")],
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("minutes_download_incomplete"));
    let d = r.data.unwrap();
    assert_eq!(d["results"][0]["path"], "minutes-downloads/u1.mp3");
    assert_eq!(
        std::fs::read(cwd.join("minutes-downloads/u1.mp3")).unwrap(),
        b"MEDIA"
    );
    assert_eq!(d["failed"], 1);
    assert!(
        !b.minutes().download_media(MinutesDownloadOptions {
            ids: vec![s("a,b")],
            output: Some(s("x.mp3")),
            ..Default::default()
        })
        .await
        .ok
    );
}

#[tokio::test]
async fn upload_full_flow() {
    let (base, got) = http_server(b"").await;
    let cwd = tmpdir();
    std::fs::write(cwd.join("meeting.mp3"), b"0123456789").unwrap();
    let put = format!("{base}/put");
    let (b, c) = bot_in(cwd.clone(), false, move |t, _| match t {
        "create_upload_session" => env(json!({ "sessionId": "s1", "presignedUrl": put })),
        "complete_upload_session" => env(json!({ "taskUuid": "new1" })),
        "get_minutes_basic_info" => basic("new1", "meeting"),
        _ => panic!("unexpected {t}"),
    });
    let r = b
        .minutes().upload_file(MinutesUploadOptions {
            file: s("meeting.mp3"),
            title: Some(s(" 周会 ")),
            input_language: Some(s("zh")),
            enable_message_card: Some(false),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let d = r.data.unwrap();
    assert_eq!(d["taskUuid"], "new1");
    assert_eq!(d["sizeBytes"], 10);
    assert_eq!(*got.lock().unwrap(), vec![(s("put"), 10)]);
    let calls = c.lock().unwrap().clone();
    assert_eq!(
        calls[0].2,
        json!({ "fileName": "meeting.mp3", "fileSize": 10, "title": "周会",
        "minutesOption": { "inputLanguage": "zh", "enableMessageCard": false } })
    );
    assert_eq!(calls[1].2, json!({ "sessionId": "s1" }));
    assert_eq!(
        tools(&c),
        vec![
            "create_upload_session",
            "complete_upload_session",
            "get_minutes_basic_info"
        ]
    );

    // 工作目录之外的文件被拒绝，且不发请求
    c.lock().unwrap().clear();
    assert!(
        !b.minutes().upload_file_and_notify(MinutesUploadOptions {
            file: s("../x.mp3"),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(c.lock().unwrap().is_empty());
}

#[tokio::test]
async fn upload_and_analyze_resume() {
    let (b, c) = bot(|t, _| match t {
        "get_minutes_basic_info" => basic("u9", "x"),
        "get_minutes_keywords" => env(json!({ "keywords": [{ "word": "增长" }] })),
        _ => panic!("unexpected {t}"),
    });
    let r = b
        .minutes().upload_file_and_analyze(MinutesUploadAndAnalyzeOptions {
            resume_id: Some(s("u9")),
            artifacts: vec![s("basic"), s("keywords")],
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let d = r.data.unwrap();
    assert_eq!(d["stages"][0]["result"]["resumed"], true);
    assert_eq!(d["artifacts"]["keywords"]["keywords"][0]["word"], "增长");
    assert_eq!(
        tools(&c),
        vec!["get_minutes_basic_info", "get_minutes_keywords"]
    );
    assert!(
        !b.minutes().upload_file_and_analyze(MinutesUploadAndAnalyzeOptions {
            file: Some(s("a.mp3")),
            resume_id: Some(s("u")),
            ..Default::default()
        })
        .await
        .ok
    );
}

#[tokio::test]
async fn export_pack_sanitizes_and_publishes() {
    let cwd = tmpdir();
    let (b, c) = bot_in(cwd.clone(), false, |t, _| match t {
        "get_minutes_ai_summary" => env(json!({})),
        "get_minutes_transcription" => transcript(json!([
            { "paragraphId": "p1", "text": "见 https://oss.x/a.png?OSSAccessKeyId=k&Expires=1" }
        ])),
        _ => panic!("unexpected {t}"),
    });
    let r = b
        .minutes().export_pack(MinutesExportPackOptions {
            id: s("u1"),
            output: s("out/pack"),
            artifacts: vec![s("summary,transcript")],
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let d = r.data.unwrap();
    assert_eq!(d["path"], "out/pack");
    assert_eq!(d["redactionCount"], 1);
    assert_eq!(
        std::fs::read_to_string(cwd.join("out/pack/summary.md")).unwrap(),
        ""
    );
    let t = std::fs::read_to_string(cwd.join("out/pack/transcript.json")).unwrap();
    assert!(t.contains("[signed-url-removed]") && !t.contains("OSSAccessKeyId"));
    assert!(cwd.join("out/pack/manifest.json").is_file());
    assert_eq!(
        tools(&c),
        vec!["get_minutes_ai_summary", "get_minutes_transcription"]
    );
    // 目标已存在时拒绝
    let r = b
        .minutes().export_pack(MinutesExportPackOptions {
            id: s("u1"),
            output: s("out/pack"),
            artifacts: vec![s("summary")],
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert!(r.error.unwrap().contains("LOCAL_FILE_EXISTS"));
    assert!(
        !b.minutes().export_pack(MinutesExportPackOptions {
            id: s("u1"),
            output: s("../escape"),
            ..Default::default()
        })
        .await
        .ok
    );
}

/* ---------------- 模板 / 标签 ---------------- */

#[tokio::test]
async fn templates_validate_service_result() {
    let (b, c) = bot(|t, a| match t {
        "list_system_templates" => env(
            json!({ "items": [{ "templateId": "t1", "title": "周会", "brief": "" }],
            "hasMore": true, "nextToken": "n2" }),
        ),
        "list_custom_templates" => env(
            json!({ "items": [{ "templateKey": "k", "title": "x", "prompt": "p", "version": -1 }],
            "hasMore": false }),
        ),
        "create_custom_template" => {
            env(json!({ "success": true, "templateKey": "k1", "title": a["title"], "version": 0 }))
        }
        "update_custom_template" => {
            env(json!({ "success": true, "templateKey": "other", "title": "x", "version": 1 }))
        }
        "delete_custom_template" => {
            env(json!({ "success": true, "templateKey": a["templateKey"] }))
        }
        "set_default_template" => {
            env(json!({ "success": true, "templateId": "diy", "templateKey": a["templateKey"] }))
        }
        _ => panic!("unexpected {t}"),
    });
    let r = b.minutes().list_system_templates(None, None, None).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.data.unwrap()["nextToken"], "n2");
    assert_eq!(only(&c).2, json!({ "maxResults": 20, "locale": "zh_CN" }));
    c.lock().unwrap().clear();
    let r = b.minutes().list_custom_templates(Some(3), Some("n2")).await;
    assert!(!r.ok, "negative version is invalid");
    assert_eq!(r.error_code.as_deref(), Some("malformed_tool_response"));
    assert_eq!(only(&c).2, json!({ "maxResults": 3, "nextToken": "n2" }));
    c.lock().unwrap().clear();
    assert!(
        b.minutes().create_template("周会", "归纳结论", Some(""))
            .await
            .ok
    );
    assert_eq!(only(&c).2, json!({ "title": "周会", "prompt": "归纳结论" }));
    let r = b
        .minutes().update_template(MinutesTemplateUpdateOptions {
            template_key: s("k1"),
            brief_intro: Some(s("")),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("write_outcome_unknown"));
    assert_eq!(
        c.lock().unwrap()[1].2,
        json!({ "templateKey": "k1", "briefIntro": "" })
    );
    let r = b.minutes().delete_template("k1").await;
    assert_eq!(r.data.unwrap()["wasDefault"], Value::Null);
    let r = b
        .minutes().set_default_template(MinutesSetDefaultTemplateOptions {
            template_key: Some(s("k1")),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(c.lock().unwrap()[3].2, json!({ "templateKey": "k1" }));
    c.lock().unwrap().clear();
    // 校验失败不发请求
    assert!(
        !b.minutes().list_system_templates(Some(51), None, None)
            .await
            .ok
    );
    assert!(!b.minutes().list_custom_templates(None, Some(" ")).await.ok);
    assert!(
        !b.minutes().create_template(&"长".repeat(151), "p", None)
            .await
            .ok
    );
    assert!(
        !b.minutes().update_template(MinutesTemplateUpdateOptions {
            template_key: s("k"),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(
        !b.minutes().set_default_template(MinutesSetDefaultTemplateOptions {
            template_id: Some(s("diy")),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(
        !b.minutes().set_default_template(MinutesSetDefaultTemplateOptions {
            template_id: Some(s("a")),
            template_key: Some(s("b")),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(c.lock().unwrap().is_empty());
}

#[tokio::test]
async fn tags_write_and_relation_ledger() {
    let (b, c) = bot(|t, a| match t {
        "create_minutes_tag" => {
            env(json!({ "success": true, "tagId": "t9", "displayName": a["displayName"] }))
        }
        "delete_minutes_tag" => env(json!({ "success": true, "tagId": a["tagId"] })),
        "add_tags_to_minutes" => env(
            json!({ "success": true, "taskUuid": a["taskUuid"], "results": [
            { "tagId": "t1", "status": "APPLIED" }, { "tagId": "t2", "status": "UNCHANGED" }] }),
        ),
        _ => env(
            json!({ "success": false, "taskUuid": a["taskUuid"], "results": [
            { "tagId": "t1", "status": "APPLIED" },
            { "tagId": "t2", "status": "FAILED", "errorCode": "E1", "errorMessage": "boom" },
            { "tagId": "t3", "status": "NOT_PROCESSED" }] }),
        ),
    });
    assert_eq!(
        b.minutes().create_tag("周会").await.data.unwrap()["tagId"],
        "t9"
    );
    assert!(b.minutes().delete_tag(" t9 ").await.ok);
    let r = b
        .minutes().add_tag_to_minutes("u1", &[s(" t1 ,t2,t1")], Some("zh"))
        .await;
    assert!(r.ok, "{r:?}");
    let r = b.minutes().remove_tag_from_minutes("u1", &[s("t1,t2,t3")]).await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("partial_failure"));
    let d = r.data.unwrap();
    assert_eq!(d["succeeded"][0]["id"], "t1");
    assert_eq!(d["unknown"][0]["id"], "t2");
    assert_eq!(d["failed"][0]["id"], "t3");
    let calls = c.lock().unwrap().clone();
    assert_eq!(calls[0].2, json!({ "displayName": "周会" }));
    assert_eq!(calls[1].2, json!({ "tagId": "t9" }));
    assert_eq!(
        calls[2],
        (
            s("minutes"),
            s("add_tags_to_minutes"),
            json!({ "taskUuid": "u1", "tagIds": ["t1", "t2"], "locale": "zh" })
        )
    );
    assert_eq!(calls[3].1, "remove_tags_from_minutes");
    c.lock().unwrap().clear();
    assert!(!b.minutes().create_tag(" ").await.ok);
    assert!(!b.minutes().add_tag_to_minutes("u1", &[s("t1,,t2")], None).await.ok);
    assert!(c.lock().unwrap().is_empty());
}
