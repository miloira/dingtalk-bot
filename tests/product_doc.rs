//! `doc` 产品（在线文档）移植的离线测试：假 ToolCaller + 本机 HTTP PUT 桩，断言实际发出的 product / tool / 参数，不访问钉钉。
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::doc::*;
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

fn temp_dir() -> PathBuf {
    let d = std::env::temp_dir().join(format!("dingtalk-bot-doc-test-{}", uuid_like()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn uuid_like() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    format!(
        "{}-{}-{n}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

fn make(
    dry_run: bool,
    cwd: Option<PathBuf>,
    respond: impl Fn(&str, &str, &Value) -> Result<Value, DtError> + Send + Sync + 'static,
) -> (DingTalkBot, Calls) {
    let calls: Calls = Default::default();
    let mut opts = BotOptions {
        dry_run,
        ..Default::default()
    };
    if let Some(c) = cwd {
        opts.cwd = c;
    }
    let b = DingTalkBot::with_caller(
        opts,
        Arc::new(Mock {
            calls: calls.clone(),
            respond: Box::new(respond),
        }),
    );
    (b, calls)
}

fn bot(
    respond: impl Fn(&str, &str, &Value) -> Result<Value, DtError> + Send + Sync + 'static,
) -> (DingTalkBot, Calls) {
    make(false, None, respond)
}

fn ok_empty() -> impl Fn(&str, &str, &Value) -> Result<Value, DtError> + Send + Sync + 'static {
    |_, _, _| Ok(json!({ "success": true }))
}

fn only(c: &Calls) -> (String, String, Value) {
    let v = c.lock().unwrap();
    assert_eq!(v.len(), 1, "calls: {v:?}");
    v[0].clone()
}

fn all(c: &Calls) -> Vec<(String, String, Value)> {
    c.lock().unwrap().clone()
}

fn tools(c: &Calls) -> Vec<String> {
    c.lock()
        .unwrap()
        .iter()
        .map(|(p, t, _)| format!("{p}/{t}"))
        .collect()
}

/// 本机 HTTP 桩：接受 PUT，回 200，记录 (路径, 请求头, 体长度)。
async fn put_server() -> (String, Arc<Mutex<Vec<(String, String, usize)>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen: Arc<Mutex<Vec<(String, String, usize)>>> = Default::default();
    let s2 = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let seen = s2.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let header_end;
                loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = i + 4;
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                let len: usize = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse().ok())?
                    })
                    .unwrap_or(0);
                while buf.len() - header_end < len {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let path = head
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_string();
                seen.lock()
                    .unwrap()
                    .push((path, head.to_lowercase(), buf.len() - header_end));
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
            });
        }
    });
    (format!("http://{addr}"), seen)
}

/* ------------------------------------------------------------------ */
/* 搜索 / 列表 / 复制移动                                               */
/* ------------------------------------------------------------------ */

#[tokio::test]
async fn search_projects_single_page() {
    let (b, c) = bot(|_, _, _| {
        Ok(json!({ "documents": [
            { "nodeId": "n1", "name": "周报", "docType": "adoc", "url": "https://x/n1", "extra": 1 }
        ], "hasMore": true, "nextPageToken": "t2" }))
    });
    let r = b
        .doc().search_docs(DocSearchOptions {
            query: Some("周报".into()),
            extensions: vec!["adoc,pdf".into()],
            created_after: Some("2026-01-01".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let (p, t, a) = only(&c);
    assert_eq!((p.as_str(), t.as_str()), ("doc", "search_documents"));
    assert_eq!(a["keyword"], "周报");
    assert_eq!(a["pageSize"], 10);
    assert_eq!(a["extensions"], json!(["adoc", "pdf"]));
    assert_eq!(a["createdTimeFrom"], 1767225600000i64);
    let d = r.data.unwrap();
    assert_eq!(
        d["documents"][0],
        json!({ "nodeId": "n1", "name": "周报", "docType": "adoc", "url": "https://x/n1" })
    );
    assert_eq!(d["stopReason"], "single_page");
    assert_eq!(d["nextCursor"], "t2");
}

#[tokio::test]
async fn search_folder_filter_and_validation() {
    let (b, c) = bot(|_, tool, _| match tool {
        "search_documents" => {
            Ok(json!({ "documents": [{ "nodeId": "a" }, { "nodeId": "b" }], "hasMore": false }))
        }
        _ => Ok(json!({ "nodes": [{ "nodeId": "b" }], "hasMore": false })),
    });
    let r = b
        .doc().search_docs(DocSearchOptions {
            folder: Some("F".into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert!(c.lock().unwrap().is_empty());
    let r = b
        .doc().search_docs(DocSearchOptions {
            folder: Some("F".into()),
            page_all: true,
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let calls = all(&c);
    assert_eq!(calls[1].1, "list_nodes");
    assert_eq!(calls[1].2, json!({ "folderId": "F", "pageSize": 50 }));
    let d = r.data.unwrap();
    assert_eq!(d["count"], 1);
    assert_eq!(d["documents"][0]["nodeId"], "b");
    // 时间文本与毫秒参数冲突
    let r = b
        .doc().search_docs(DocSearchOptions {
            created_after: Some("2026-01-01".into()),
            created_from: Some(1),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    // max_pages 只能与 page_all 一起
    let r = b
        .doc().search_docs(DocSearchOptions {
            max_pages: Some(3),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
}

#[tokio::test]
async fn find_and_list() {
    let (b, c) = bot(|_, tool, _| match tool {
        "search_documents" => Ok(
            json!({ "result": { "docs": [{ "name": "合同", "docUrl": "u", "type": "adoc", "nodeId": "n" }] } }),
        ),
        _ => Ok(json!({ "nodes": [{ "id": "x", "title": "子", "type": "folder" }] })),
    });
    let r = b.doc().find_docs("合同", Some(5)).await;
    assert!(r.ok, "{r:?}");
    let (p, t, a) = only(&c);
    assert_eq!(
        (p.as_str(), t.as_str(), a),
        (
            "doc",
            "search_documents",
            json!({ "keyword": "合同", "pageSize": 5 })
        )
    );
    assert_eq!(
        r.data.unwrap()["documents"][0],
        json!({ "title": "合同", "url": "u", "type": "adoc", "token": "n" })
    );
    c.lock().unwrap().clear();
    let r = b
        .doc().list_children(DocListOptions {
            folder: Some("F".into()),
            limit: Some(20),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let (_, t, a) = only(&c);
    assert_eq!(t, "list_nodes");
    assert_eq!(a, json!({ "folderId": "F", "pageSize": 20 }));
    let d = r.data.unwrap();
    assert_eq!(
        d["nodes"][0],
        json!({ "nodeId": "x", "name": "子", "nodeType": "folder" })
    );
    assert_eq!(d["complete"], true);
}

#[tokio::test]
async fn copy_and_move() {
    let (b, c) = bot(ok_empty());
    assert!(b.doc().copy_doc("N", Some("F"), None).await.ok);
    assert!(b.doc().move_doc("N", None, Some("W")).await.ok);
    let calls = all(&c);
    assert_eq!(calls[0].1, "copy_document");
    assert_eq!(calls[0].2, json!({ "nodeId": "N", "targetFolderId": "F" }));
    assert_eq!(calls[1].1, "move_document");
    assert_eq!(calls[1].2, json!({ "nodeId": "N", "workspaceId": "W" }));
    let r = b.doc().copy_doc(" ", None, None).await;
    assert!(!r.ok);
}

/* ------------------------------------------------------------------ */
/* 读取 / 检查                                                          */
/* ------------------------------------------------------------------ */

#[tokio::test]
async fn fetch_by_node_markdown_and_query_resolution() {
    let (b, c) = bot(|_, tool, _| match tool {
        "search_documents" => Ok(json!({ "documents": [
            { "nodeId": "n1", "name": "项目周报", "docType": "adoc" },
            { "nodeId": "n2", "name": "项目周报-草稿", "docType": "adoc" }
        ], "hasMore": false })),
        _ => Ok(json!({ "markdown": "# 项目周报\n\n结论：上线" })),
    });
    let r = b
        .doc().get_content(DocFetchOptions {
            node: Some("N".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let (p, t, a) = only(&c);
    assert_eq!((p.as_str(), t.as_str()), ("doc", "get_document_content"));
    assert_eq!(a, json!({ "nodeId": "N", "format": "markdown" }));
    c.lock().unwrap().clear();
    let r = b
        .doc().get_content(DocFetchOptions {
            query: Some("项目周报".into()),
            scope: Some("keyword".into()),
            keyword: Some("结论".into()),
            version: Some(0),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let calls = all(&c);
    assert_eq!(calls[0].2, json!({ "keyword": "项目周报", "pageSize": 30 }));
    assert_eq!(
        calls[1].2,
        json!({ "nodeId": "n1", "format": "jsonml", "historyVersion": 0 })
    );
    let d = r.data.unwrap();
    assert_eq!(d["target"]["canonicalId"], "n1");
    assert_eq!(d["target"]["matchedBy"], "exact_title");
    assert_eq!(d["content"]["count"], 1);
    // 互斥 / 校验
    assert!(!b.doc().get_content(DocFetchOptions::default()).await.ok);
    assert!(
        !b.doc().get_content(DocFetchOptions {
            node: Some("N".into()),
            revision: Some(1),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(
        !b.doc().get_content(DocFetchOptions {
            node: Some("N".into()),
            scope: Some("keyword".into()),
            ..Default::default()
        })
        .await
        .ok
    );
}

#[tokio::test]
async fn fetch_chapter_selects_local_subtree() {
    let root = json!(["root", {}, ["h1", { "uuid": "h1" }, "第一章"], ["p", { "uuid": "p1" }, "正文"],
                      ["h1", { "uuid": "h2" }, "第二章"], ["p", { "uuid": "p2" }, "其他"]]);
    let (b, c) = bot(move |_, _, _| Ok(json!({ "jsonml": root.to_string() })));
    let r = b
        .doc().get_content(DocFetchOptions {
            node: Some("N".into()),
            scope: Some("chapter".into()),
            start_block_id: Some("h1".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let (_, _, a) = only(&c);
    assert_eq!(a, json!({ "nodeId": "N", "format": "jsonml" }));
    let content = r.data.unwrap()["content"].clone();
    assert_eq!(content["selectedBlockCount"], 2);
    let frag: Value = serde_json::from_str(content["jsonml"].as_str().unwrap()).unwrap();
    assert_eq!(frag[0], "fragment");
    assert_eq!(frag[3][1]["uuid"], "p1");
}

#[tokio::test]
async fn fetch_include_comments_pages() {
    let (b, c) = bot(|p, _, _| {
        if p == "doc-comment" {
            Ok(json!({ "commentList": [{ "commentKey": "k1" }], "hasMore": false }))
        } else {
            Ok(json!({ "markdown": "x" }))
        }
    });
    let r = b
        .doc().get_content(DocFetchOptions {
            node: Some("N".into()),
            include_comments: true,
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let calls = all(&c);
    assert_eq!(calls[1].0, "doc-comment");
    assert_eq!(calls[1].2, json!({ "nodeId": "N", "pageSize": 50 }));
    assert_eq!(r.data.unwrap()["comments"]["count"], 1);
}

#[tokio::test]
async fn inspect_and_info() {
    let (b, c) = bot(|_, tool, _| {
        if tool == "list_permission" {
            Err(DtError::api("boom"))
        } else {
            Ok(json!({ "ok": tool }))
        }
    });
    let r = b
        .doc().inspect_doc(DocInspectOptions {
            node: "N".into(),
            include_style: true,
            include_comments: true,
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        tools(&c),
        [
            "doc/get_document_info",
            "doc/get_document_style",
            "doc-comment/list_comments"
        ]
    );
    c.lock().unwrap().clear();
    let r = b
        .doc().inspect_doc(DocInspectOptions {
            node: "N".into(),
            include_permissions: true,
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("doc_inspect_partial"));
    c.lock().unwrap().clear();
    assert!(b.doc().get_info("N").await.ok);
    assert_eq!(only(&c).2, json!({ "nodeId": "N" }));
}

/* ------------------------------------------------------------------ */
/* 创建 / 更新                                                          */
/* ------------------------------------------------------------------ */

#[tokio::test]
async fn create_markdown_writes_and_verifies() {
    let (b, c) = bot(|_, tool, _| match tool {
        "create_document" => Ok(json!({ "result": { "nodeId": "new1" } })),
        _ => Ok(json!({ "markdown": "# 周报\n\n本周进展" })),
    });
    let r = b
        .doc().create_doc(DocCreateOptions {
            name: Some("周报".into()),
            content: Some("# 周报\n本周进展".into()),
            folder: Some("F".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let calls = all(&c);
    assert_eq!(calls[0].1, "create_document");
    assert_eq!(
        calls[0].2,
        json!({ "name": "周报", "folderId": "F", "markdown": "本周进展" })
    );
    assert_eq!(calls[1].1, "get_document_content");
    assert_eq!(
        calls[1].2,
        json!({ "nodeId": "new1", "format": "markdown" })
    );
    let d = r.data.unwrap();
    assert_eq!(d["data"]["nodeId"], "new1");
    assert_eq!(d["data"]["verified"], true);
}

#[tokio::test]
async fn create_jsonml_overwrites_and_default_title() {
    let body = json!(["root", {}, ["p", {}, "hi"]]).to_string();
    let b2 = body.clone();
    let (b, c) = bot(move |_, tool, _| match tool {
        "create_document" => Ok(json!({ "nodeId": "j1" })),
        "update_document" => Ok(json!({ "success": true })),
        _ => Ok(
            json!({ "jsonml": json!(["root", { "sectPr": {} }, ["p", { "uuid": "x" }, "hi"]]).to_string(), "b": b2 }),
        ),
    });
    let r = b
        .doc().create_doc(DocCreateOptions {
            content: Some(body.clone()),
            doc_format: Some("jsonml".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let calls = all(&c);
    assert_eq!(calls[0].2, json!({ "name": "未命名文档" }));
    assert_eq!(calls[1].1, "update_document");
    assert_eq!(
        calls[1].2,
        json!({ "nodeId": "j1", "format": "jsonml", "jsonml": body, "mode": "overwrite" })
    );
    // jsonml body 必须以 root 为根
    let r = b
        .doc().create_doc(DocCreateOptions {
            content: Some("[\"p\",{},\"x\"]".into()),
            doc_format: Some("jsonml".into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
}

#[tokio::test]
async fn create_dry_run_and_with_media_dry_run() {
    let dir = temp_dir();
    std::fs::write(dir.join("a.png"), b"png").unwrap();
    let (b, c) = make(true, Some(dir.clone()), ok_empty());
    let r = b
        .doc().create_doc(DocCreateOptions {
            content: Some("# 标题\n正文".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok && r.dry_run, "{r:?}");
    assert_eq!(r.data.as_ref().unwrap()["data"]["create"]["name"], "标题");
    let r = b
        .doc().create_doc_with_media(DocCreateOptions {
            name: Some("资料".into()),
            media_files: vec!["a.png".into()],
            ..Default::default()
        })
        .await;
    assert!(r.ok && r.dry_run, "{r:?}");
    let d = r.data.unwrap();
    assert_eq!(d["executed"], false);
    assert_eq!(d["mediaFiles"], json!(["a.png"]));
    assert!(c.lock().unwrap().is_empty());
    let r = b
        .doc().create_doc_with_media(DocCreateOptions {
            media_files: vec!["a.png".into(), "a.png".into()],
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn update_append_verifies_readback() {
    let (b, c) = bot(|_, tool, _| match tool {
        "update_document" => Ok(json!({ "success": true })),
        _ => Ok(json!({ "markdown": "旧内容\n\n补充说明" })),
    });
    let r = b
        .doc().update_content(DocUpdateOptions {
            node: "N".into(),
            command: "append".into(),
            content: Some("补充说明".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let calls = all(&c);
    assert_eq!(calls[0].1, "update_document");
    assert_eq!(
        calls[0].2,
        json!({ "nodeId": "N", "mode": "append", "markdown": "补充说明" })
    );
    assert_eq!(calls[1].2, json!({ "nodeId": "N", "format": "markdown" }));
}

#[tokio::test]
async fn update_heading_insert_and_sequence() {
    let (b, c) = bot(|_, tool, args| match tool {
        "insert_document_block" | "update_document_block" => Ok(json!({ "blockId": "new" })),
        _ => {
            assert_eq!(args["startIndex"], 0);
            Ok(json!({ "blocks": [
                { "blockId": "ref", "blockType": "paragraph", "paragraph": { "text": "a" } },
                { "blockId": "new", "blockType": "heading", "heading": { "text": "发布说明", "level": "2" } }
            ], "hasMore": false }))
        }
    });
    let r = b
        .doc().update_content(DocUpdateOptions {
            node: "N".into(),
            command: "block_insert_after".into(),
            after_block_id: Some("ref".into()),
            content: Some("发布说明".into()),
            heading_level: Some(2),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let calls = all(&c);
    assert_eq!(
        calls[0].2,
        json!({ "nodeId": "N", "referenceBlockId": "ref", "where": "after",
                "element": { "blockType": "heading", "heading": { "text": "发布说明", "level": "2" } } })
    );
    assert_eq!(
        calls[1].2,
        json!({ "nodeId": "N", "format": "element", "startIndex": 0, "endIndex": 49 })
    );
    c.lock().unwrap().clear();
    // Markdown 块替换走原子序列，不回读
    let r = b
        .doc().update_content(DocUpdateOptions {
            node: "N".into(),
            command: "block_replace".into(),
            block_id: Some("B".into()),
            content: Some("**新**".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let (_, t, a) = only(&c);
    assert_eq!(t, "update_document_block");
    assert_eq!(
        a,
        json!({ "nodeId": "N", "blockId": "B", "format": "markdown", "markdown": "**新**" })
    );
}

#[tokio::test]
async fn update_delete_and_str_replace() {
    let (b, c) = bot(|_, tool, _| match tool {
        "delete_document_block" | "update_document_block" => Ok(json!({ "success": true })),
        _ => Ok(
            json!({ "blocks": [{ "blockId": "p1", "paragraph": { "text": "计划下周发布" } }], "hasMore": false }),
        ),
    });
    let r = b
        .doc().update_content(DocUpdateOptions {
            node: "N".into(),
            command: "block_delete".into(),
            block_id: Some("x, y,x".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(all(&c)[0].2, json!({ "nodeId": "N", "blockId": "x,y" }));
    c.lock().unwrap().clear();
    // str_replace：回读唯一匹配块并改写，再回读校验
    let written: Arc<Mutex<bool>> = Default::default();
    let w = written.clone();
    let (b2, c2) = bot(move |_, tool, _| match tool {
        "update_document_block" => {
            *w.lock().unwrap() = true;
            Ok(json!({ "success": true }))
        }
        _ => {
            let text = if *w.lock().unwrap() {
                "计划下周发布"
            } else {
                "计划本周发布"
            };
            Ok(
                json!({ "blocks": [{ "blockId": "p1", "paragraph": { "text": text } }], "hasMore": false }),
            )
        }
    });
    let r = b2
        .doc().update_content(DocUpdateOptions {
            node: "N".into(),
            command: "str_replace".into(),
            old: Some("本周".into()),
            new: Some("下周".into()),
            ..Default::default()
        })
        .await;
    let calls = all(&c2);
    assert_eq!(calls[0].1, "list_document_blocks");
    assert_eq!(
        calls[1].2,
        json!({ "nodeId": "N", "blockId": "p1", "element": { "blockType": "paragraph", "paragraph": { "text": "计划下周发布" } } })
    );
    assert!(r.ok, "{r:?}");
    assert_eq!(r.data.unwrap()["data"]["verified"], true);
    // 校验错误
    let r = b
        .doc().update_content(DocUpdateOptions {
            node: "N".into(),
            command: "str_replace".into(),
            old: Some("a".into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    let r = b
        .doc().update_content(DocUpdateOptions {
            node: "N".into(),
            command: "append".into(),
            content: Some("x".into()),
            doc_format: Some("jsonml".into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert!(c.lock().unwrap().is_empty());
}

#[tokio::test]
async fn update_dry_run_plans() {
    let (b, c) = make(true, None, ok_empty());
    let r = b
        .doc().update_content(DocUpdateOptions {
            node: "N".into(),
            command: "overwrite".into(),
            content: Some("x".into()),
            force: true,
            ..Default::default()
        })
        .await;
    assert!(r.ok && r.dry_run, "{r:?}");
    assert_eq!(r.data.unwrap()["data"]["command"], "overwrite");
    assert!(c.lock().unwrap().is_empty());
}

#[tokio::test]
async fn checkpoint_update_saves_then_writes() {
    let (b, c) = bot(|_, tool, _| match tool {
        "save_doc_version" => Ok(json!({ "version": 7 })),
        "update_document" => Ok(json!({ "success": true })),
        _ => Ok(json!({ "markdown": "全文" })),
    });
    let r = b
        .doc().update_content_with_checkpoint(DocCheckpointUpdateOptions {
            node: "N".into(),
            mode: Some("overwrite".into()),
            content: "全文".into(),
            force: false,
        })
        .await;
    assert!(r.ok, "{r:?}");
    let calls = all(&c);
    assert_eq!(
        tools(&c),
        [
            "doc/save_doc_version",
            "doc/update_document",
            "doc/get_document_content"
        ]
    );
    assert_eq!(
        calls[1].2,
        json!({ "nodeId": "N", "markdown": "全文", "mode": "overwrite", "force": false })
    );
}

#[tokio::test]
async fn append_alias_and_block_atomic_commands() {
    let (b, c) = bot(ok_empty());
    assert!(b.doc().append_text("N", "补一句").await.ok);
    assert_eq!(
        only(&c).2,
        json!({ "nodeId": "N", "markdown": "补一句", "mode": "append" })
    );
    c.lock().unwrap().clear();
    assert!(
        b.doc().list_blocks(DocBlockListOptions {
            node: "N".into(),
            start_index: Some(0),
            end_index: Some(5),
            block_type: Some("heading".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    assert_eq!(
        only(&c).2,
        json!({ "nodeId": "N", "startIndex": 0, "endIndex": 5, "blockType": "heading" })
    );
    c.lock().unwrap().clear();
    assert!(
        b.doc().insert_block(DocBlockInsertOptions {
            node: "N".into(),
            heading: Some("标题".into()),
            level: Some(9),
            ref_block: Some("R".into()),
            where_: Some("before".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    assert_eq!(
        only(&c).2,
        json!({ "nodeId": "N", "element": { "blockType": "heading", "heading": { "text": "标题", "level": 1 } }, "where": "before", "referenceBlockId": "R" })
    );
    c.lock().unwrap().clear();
    assert!(
        b.doc().insert_block(DocBlockInsertOptions {
            node: "N".into(),
            content_format: Some("markdown".into()),
            content: Some("- a\n- b".into()),
            index: Some(2),
            ..Default::default()
        })
        .await
        .ok
    );
    assert_eq!(
        only(&c).2,
        json!({ "nodeId": "N", "index": 2, "format": "markdown", "markdown": "- a\n- b" })
    );
    c.lock().unwrap().clear();
    assert!(
        b.doc().update_block(DocBlockUpdateOptions {
            node: "N".into(),
            block_id: Some("B".into()),
            content_format: Some("jsonml".into()),
            element: Some("[\"p\",{},\"新\"]".into()),
            suggestion: true,
            ..Default::default()
        })
        .await
        .ok
    );
    assert_eq!(
        only(&c).2,
        json!({ "nodeId": "N", "blockId": "B", "jsonml": "[\"p\",{},\"新\"]", "format": "jsonml", "suggestion": true })
    );
    c.lock().unwrap().clear();
    assert!(b.doc().delete_block("N", "a,b", false).await.ok);
    assert_eq!(
        only(&c),
        (
            "doc".into(),
            "delete_document_block".into(),
            json!({ "nodeId": "N", "blockId": "a,b" })
        )
    );
    assert!(
        !b.doc().update_block(DocBlockUpdateOptions {
            node: "N".into(),
            ..Default::default()
        })
        .await
        .ok
    );
}

#[tokio::test]
async fn script_parse_and_init_draft() {
    let dir = temp_dir();
    let (b, c) = make(false, Some(dir.clone()), |_, _, _| {
        Ok(json!({ "markdown": "# 标题\n\n你好 world 123" }))
    });
    let r = b
        .doc().prepare_script(DocScriptOptions {
            command: "parse".into(),
            node: Some("N".into()),
            required_blocks: vec!["heading".into()],
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(only(&c).2, json!({ "nodeId": "N", "format": "markdown" }));
    let p = r.data.unwrap()["profile"].clone();
    assert_eq!(p["word_count"], 6);
    assert_eq!(p["blocks"]["heading"], 1);
    let r = b
        .doc().prepare_script(DocScriptOptions {
            command: "parse".into(),
            content: Some("只有段落".into()),
            required_blocks: vec!["table".into()],
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(r.data.unwrap()["missingBlocks"], json!(["table"]));
    let r = b
        .doc().prepare_script(DocScriptOptions {
            command: "init-draft".into(),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let path = r.data.unwrap()["draft_path"].as_str().unwrap().to_string();
    assert!(dir.join(path).exists());
    let _ = std::fs::remove_dir_all(dir);
}

/* ------------------------------------------------------------------ */
/* 评论                                                                */
/* ------------------------------------------------------------------ */

#[tokio::test]
async fn comment_list_reply_update_delete() {
    let (b, c) = bot(ok_empty());
    assert!(
        b.doc().list_comments(DocCommentListOptions {
            node: "N".into(),
            limit: Some(20),
            cursor: Some("t".into()),
            comment_type: Some("inline".into()),
            resolve_status: Some("unresolved".into())
        })
        .await
        .ok
    );
    assert_eq!(
        only(&c),
        (
            "doc-comment".into(),
            "list_comments".into(),
            json!({ "nodeId": "N", "pageSize": 20, "nextToken": "t", "commentType": "inline", "resolveStatus": "unresolved" })
        )
    );
    c.lock().unwrap().clear();
    assert!(
        b.doc().reply_comment(DocCommentReplyOptions {
            node: "N".into(),
            comment_key: "K".into(),
            content: "鼓掌".into(),
            emoji: true,
            mention: Some(vec!["[\"u1\", 2]".into()])
        })
        .await
        .ok
    );
    assert_eq!(
        only(&c).2,
        json!({ "nodeId": "N", "content": "鼓掌", "replyCommentKey": "K", "emoji": true, "mentionedUserIds": ["u1", "2"] })
    );
    assert!(
        !b.doc().reply_comment(DocCommentReplyOptions {
            node: "N".into(),
            comment_key: "K".into(),
            content: "😄".into(),
            emoji: true,
            mention: None
        })
        .await
        .ok
    );
    c.lock().unwrap().clear();
    assert!(
        b.doc().update_comment(DocCommentUpdateOptions {
            node: "N".into(),
            comment_key: "K".into(),
            content: "新".into(),
            mention: None
        })
        .await
        .ok
    );
    assert!(b.doc().delete_comment("N", "K").await.ok);
    assert!(b.doc().resolve_comment("N", "K").await.ok);
    assert!(b.doc().restore_comment("N", "K").await.ok);
    assert!(b.doc().react_comment("N", "K", "赞").await.ok);
    let calls = all(&c);
    assert_eq!(calls[0].1, "update_comment");
    assert_eq!(
        calls[0].2,
        json!({ "nodeId": "N", "commentKey": "K", "content": "新" })
    );
    assert_eq!(calls[1].1, "delete_comment");
    assert_eq!(calls[2].1, "resolve_comment");
    assert_eq!(calls[3].1, "restore_comment");
    assert_eq!(
        calls[4].2,
        json!({ "nodeId": "N", "replyCommentKey": "K", "content": "赞", "emoji": true })
    );
    assert!(calls.iter().all(|(p, _, _)| p == "doc-comment"));
}

#[tokio::test]
async fn comment_create_global_selection_and_block() {
    let (b, c) = bot(|p, tool, _| {
        if p == "doc" && tool == "list_document_blocks" {
            Ok(
                json!({ "blocks": [{ "blockId": "b1", "paragraph": { "text": "😀计划下周发布" } }] }),
            )
        } else {
            Ok(json!({ "commentKey": "ck" }))
        }
    });
    let r = b
        .doc().create_comment(DocCommentCreateOptions {
            node: "N".into(),
            content: "请补充".into(),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        only(&c),
        (
            "doc-comment".into(),
            "create_comment".into(),
            json!({ "nodeId": "N", "content": "请补充" })
        )
    );
    c.lock().unwrap().clear();
    let r = b
        .doc().create_comment(DocCommentCreateOptions {
            node: "N".into(),
            content: "确认".into(),
            selection: Some("下周".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let calls = all(&c);
    assert_eq!(calls[0].2, json!({ "nodeId": "N", "format": "element" }));
    assert_eq!(calls[1].1, "create_inline_comment");
    assert_eq!(
        calls[1].2,
        json!({ "nodeId": "N", "content": "确认", "blockId": "b1", "start": 4, "end": 6, "selectedText": "下周" })
    );
    c.lock().unwrap().clear();
    let r = b
        .doc().create_inline_comment(DocCommentCreateOptions {
            node: "N".into(),
            content: "x".into(),
            block_id: Some("b1".into()),
            start: Some(2),
            end: Some(4),
            selected_text: Some("计划".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let calls = all(&c);
    assert_eq!(
        calls[0].2,
        json!({ "nodeId": "N", "blockId": "b1", "format": "element" })
    );
    assert_eq!(calls[1].2["selectedText"], "计划");
    // 切开代理对
    let r = b
        .doc().create_inline_comment(DocCommentCreateOptions {
            node: "N".into(),
            content: "x".into(),
            block_id: Some("b1".into()),
            start: Some(1),
            end: Some(3),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    // 缺 end
    let r = b
        .doc().create_inline_comment(DocCommentCreateOptions {
            node: "N".into(),
            content: "x".into(),
            block_id: Some("b1".into()),
            start: Some(1),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
}

#[tokio::test]
async fn comment_batch_query_and_list_replies() {
    let (b, c) = bot(|_, tool, _| match tool {
        "list_replies" => Ok(json!({ "scope": "DIRECT", "complete": true, "replyList": [
            { "commentKey": "r1", "replyToCommentKey": "K", "isEmoji": false }
        ], "scannedCount": 1, "stopReason": "END" })),
        _ => Ok(json!({ "commentList": [] })),
    });
    assert!(
        b.doc().batch_get_comments("N", &["global:k1".into(), "t2:k2".into()])
            .await
            .ok
    );
    assert_eq!(
        only(&c).2,
        json!({ "nodeId": "N", "comments": [{ "topicId": "global", "commentKey": "k1" }, { "topicId": "t2", "commentKey": "k2" }] })
    );
    assert!(!b.doc().batch_get_comments("N", &["bad".into()]).await.ok);
    c.lock().unwrap().clear();
    let r = b
        .doc().list_comment_replies(DocCommentListRepliesOptions {
            node: "N".into(),
            topic_id: "T".into(),
            comment_key: "K".into(),
            page_size: None,
            page_token: Some("p".into()),
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        only(&c).2,
        json!({ "nodeId": "N", "topicId": "T", "commentKey": "K", "pageSize": 20, "pageToken": "p" })
    );
    assert_eq!(r.data.unwrap()["replies"][0]["commentKey"], "r1");
}

#[tokio::test]
async fn review_aggregates_unresolved() {
    let (b, c) = bot(|p, _, _| {
        if p == "doc-comment" {
            Ok(json!({ "commentList": [
                { "commentKey": "g", "content": "全文意见" },
                { "commentKey": "i", "content": "划词", "selectedText": "下周" }
            ] }))
        } else {
            Ok(json!({ "blocks": [{ "blockId": "b1", "paragraph": { "text": "计划下周发布" } }] }))
        }
    });
    let r = b.doc().review_comments("N").await;
    assert!(r.ok, "{r:?}");
    let calls = all(&c);
    assert_eq!(
        calls[0].2,
        json!({ "nodeId": "N", "resolveStatus": "unresolved" })
    );
    assert_eq!(calls[1].2, json!({ "nodeId": "N", "format": "element" }));
    let d = r.data.unwrap();
    assert_eq!(d["counts"], json!({ "total": 2, "global": 1, "inline": 1 }));
    assert_eq!(d["comments"][1]["blockId"], "b1");
    assert_eq!(d["comments"][1]["context"], "计划下周发布");
}

/* ------------------------------------------------------------------ */
/* 版本 / 模板                                                          */
/* ------------------------------------------------------------------ */

#[tokio::test]
async fn version_save_list_revert() {
    let (b, c) = bot(|_, tool, _| match tool {
        "list_doc_versions" => Ok(json!({ "versions": [{ "version": 3 }], "hasMore": false })),
        "revert_doc_version" => Ok(json!({ "success": true, "revertedToVersion": 3 })),
        _ => Ok(json!({ "nodeId": "N" })),
    });
    assert!(b.doc().save_version("N").await.ok);
    assert!(b.doc().list_versions("N", Some(20), Some("c")).await.ok);
    let calls = all(&c);
    assert_eq!(calls[0].1, "save_doc_version");
    assert_eq!(
        calls[1].2,
        json!({ "nodeId": "N", "maxResults": 20, "nextCursor": "c" })
    );
    c.lock().unwrap().clear();
    let r = b.doc().revert_version("N", 3).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        tools(&c),
        [
            "doc/list_doc_versions",
            "doc/revert_doc_version",
            "doc/get_document_info"
        ]
    );
    assert_eq!(all(&c)[1].2, json!({ "nodeId": "N", "version": 3 }));
    c.lock().unwrap().clear();
    let r = b.doc().revert_version("N", 9).await;
    assert!(!r.ok);
    assert_eq!(tools(&c), ["doc/list_doc_versions"]);
}

#[tokio::test]
async fn version_revert_without_evidence_is_partial() {
    let (b, _c) = bot(|_, tool, _| match tool {
        "list_doc_versions" => Ok(json!({ "items": [{ "versionNumber": "2" }] })),
        _ => Ok(json!({ "success": true })),
    });
    let r = b.doc().revert_version("N", 2).await;
    assert!(!r.ok);
    assert_eq!(
        r.error_code.as_deref(),
        Some("doc_history_revert_target_unproven")
    );
}

#[tokio::test]
async fn templates_list_search_apply_create() {
    let (b, c) = bot(|_, tool, args| match tool {
        "list_doc_templates" => Ok(
            json!({ "templates": [{ "templateId": "t1", "templateName": "周报" }], "hasMore": false }),
        ),
        "search_doc_templates" => {
            if args["maxResults"] == 2 {
                Ok(json!({ "result": [{ "templateId": "t9", "name": "合同" }], "hasMore": false }))
            } else {
                Ok(
                    json!({ "result": [{ "templateId": "t1", "name": "周报" }, { "templateId": "t2", "name": "周报2" }], "hasMore": false }),
                )
            }
        }
        _ => Ok(json!({ "nodeId": "n" })),
    });
    let r = b
        .doc().list_templates(DocTemplateListOptions {
            source: Some("PUBLIC".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        only(&c).2,
        json!({ "templateSource": "PUBLIC", "maxResults": 20 })
    );
    assert_eq!(
        r.data.unwrap()["templates"][0],
        json!({ "templateId": "t1", "name": "周报" })
    );
    c.lock().unwrap().clear();
    let r = b
        .doc().search_templates(DocTemplateSearchOptions {
            query: "周报".into(),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        only(&c).2,
        json!({ "searchName": "周报", "maxResults": 50 })
    );
    assert_eq!(
        r.data.unwrap()["data"]["selection"]["status"],
        "selection_required"
    );
    c.lock().unwrap().clear();
    assert!(
        b.doc().apply_template(DocTemplateApplyOptions {
            template_id: Some("t1".into()),
            name: Some("我的".into()),
            folder: Some("F".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    assert_eq!(
        only(&c),
        (
            "doc".into(),
            "apply_doc_template".into(),
            json!({ "templateId": "t1", "name": "我的", "folderId": "F" })
        )
    );
    c.lock().unwrap().clear();
    let r = b
        .doc().create_from_template(DocTemplateApplyOptions {
            query: Some("合同".into()),
            workspace: Some("W".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let calls = all(&c);
    assert_eq!(calls[0].2, json!({ "searchName": "合同", "maxResults": 2 }));
    assert_eq!(
        calls[1].2,
        json!({ "templateId": "t9", "workspaceId": "W" })
    );
    assert!(
        !b.doc().create_from_template(DocTemplateApplyOptions::default())
            .await
            .ok
    );
}

/* ------------------------------------------------------------------ */
/* 样式 / 权限 / 分享 / 白板                                             */
/* ------------------------------------------------------------------ */

#[tokio::test]
async fn style_get_cover_and_background() {
    let (b, c) = bot(ok_empty());
    assert!(b.doc().get_style("N").await.ok);
    assert!(b.doc().delete_cover("N").await.ok);
    assert!(b.doc().update_background("N", "#E8F2FE").await.ok);
    assert!(b.doc().delete_background("N").await.ok);
    assert!(!b.doc().update_background("N", "red").await.ok);
    let calls = all(&c);
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[0].1, "get_document_style");
    assert_eq!(
        calls[1].2,
        json!({ "nodeId": "N", "cover": { "action": "clear" } })
    );
    assert_eq!(
        calls[2].2,
        json!({ "nodeId": "N", "background": { "action": "set", "backgroundColor": "#E8F2FE" } })
    );
    assert_eq!(
        calls[3].2,
        json!({ "nodeId": "N", "background": { "action": "clear" } })
    );
}

fn contact_or(
    perms: Value,
) -> impl Fn(&str, &str, &Value) -> Result<Value, DtError> + Send + Sync + 'static {
    move |p, tool, args| {
        if p == "contact" {
            let k = args["keyword"].as_str().unwrap_or_default().to_string();
            let (uid, oid) = if k == "张三" {
                ("u1", "o1")
            } else {
                ("u2", "o2")
            };
            return Ok(
                json!({ "result": [{ "userId": uid, "openDingTalkId": oid, "name": k }], "hasMore": false }),
            );
        }
        if tool == "list_permission" {
            return Ok(perms.clone());
        }
        Ok(json!({ "success": true }))
    }
}

#[tokio::test]
async fn access_grant_change_revoke() {
    let perms = json!({ "members": [{ "userId": "u1", "roleId": "READER" }] });
    let (b, c) = bot(contact_or(perms));
    let r = b
        .doc().grant_access(DocAccessOptions {
            node: "N".into(),
            to: vec!["张三,李四".into()],
            role: Some("editor".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let calls = all(&c);
    assert_eq!(calls[0].0, "contact");
    assert_eq!(calls[2].1, "add_permission");
    assert_eq!(
        calls[2].2,
        json!({ "nodeId": "N", "roleId": "EDITOR", "userIds": ["u1", "u2"] })
    );
    c.lock().unwrap().clear();
    let r = b
        .doc().change_access(DocAccessOptions {
            node: "N".into(),
            to: vec!["张三".into()],
            role: Some("EDITOR".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        tools(&c),
        [
            "contact/search_contact_by_key_word",
            "doc/list_permission",
            "doc/update_permission"
        ]
    );
    c.lock().unwrap().clear();
    // 李四不是协作者：revoke 预检失败，不写
    let r = b
        .doc().revoke_access(DocAccessOptions {
            node: "N".into(),
            to: vec!["李四".into()],
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(
        tools(&c),
        ["contact/search_contact_by_key_word", "doc/list_permission"]
    );
    c.lock().unwrap().clear();
    let r = b
        .doc().revoke_access(DocAccessOptions {
            node: "N".into(),
            to: vec!["张三".into()],
            workspace: Some("W".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        all(&c)[2].2,
        json!({ "nodeId": "N", "userIds": ["u1"], "workspaceId": "W" })
    );
}

#[tokio::test]
async fn share_and_grant_and_share() {
    let perms = json!({ "members": [{ "userId": "u1", "roleId": "READER" }] });
    let (b, c) = bot(contact_or(perms));
    let r = b
        .doc().share_doc(
            &["张三".into()],
            "https://alidocs/x",
            Some("请看"),
            Some(false),
        )
        .await;
    assert!(r.ok, "{r:?}");
    let calls = all(&c);
    assert_eq!(calls[1].0, "chat");
    assert_eq!(calls[1].1, "send_personal_message");
    let content: Value = serde_json::from_str(calls[1].2["content"].as_str().unwrap()).unwrap();
    assert_eq!(
        content,
        json!({ "title": "文档分享", "text": "[文档](https://alidocs/x)\n\n请看" })
    );
    assert_eq!(calls[1].2["receiverOpenDingTalkId"], "o1");
    assert!(calls[1].2.get("clawType").is_none());
    c.lock().unwrap().clear();
    let r = b
        .doc().grant_and_share(DocAccessOptions {
            node: "N".into(),
            to: vec!["张三".into(), "李四".into()],
            role: Some("EDITOR".into()),
            url: Some("https://alidocs/x".into()),
            ai_tag: Some(true),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let t = tools(&c);
    assert_eq!(
        t,
        [
            "contact/search_contact_by_key_word",
            "contact/search_contact_by_key_word",
            "doc/list_permission",
            "doc/add_permission",
            "doc/update_permission",
            "chat/send_personal_message",
            "chat/send_personal_message"
        ]
    );
    let calls = all(&c);
    assert_eq!(calls[3].2["userIds"], json!(["u2"]));
    assert_eq!(calls[4].2["userIds"], json!(["u1"]));
    assert!(calls[5].2.get("clawType").is_some());
    let d = r.data.unwrap();
    assert_eq!(d["data"]["recipients"][0]["permission"], "upgraded");
    assert_eq!(d["data"]["recipients"][1]["permission"], "granted");
}

#[tokio::test]
async fn whiteboard_insert_verifies_metadata() {
    let inserted: Arc<Mutex<String>> = Default::default();
    let ins = inserted.clone();
    let (b, c) = bot(move |_, tool, args| {
        if tool == "insert_document_block" {
            *ins.lock().unwrap() = args["jsonml"].as_str().unwrap().to_string();
            return Ok(json!({ "success": true }));
        }
        Ok(
            json!({ "blocks": [{ "blockId": args["blockId"], "jsonml": ins.lock().unwrap().clone() }] }),
        )
    });
    let r = b
        .doc().insert_whiteboard(DocWhiteboardInsertOptions {
            node: "N".into(),
            ref_block: Some("R".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let calls = all(&c);
    assert_eq!(calls[0].2["referenceBlockId"], "R");
    assert_eq!(calls[0].2["where"], "after");
    assert_eq!(calls[0].2["format"], "jsonml");
    let card: Value = serde_json::from_str(calls[0].2["jsonml"].as_str().unwrap()).unwrap();
    assert_eq!(card[0], "card");
    assert_eq!(
        card[1]["metadata"]["type"],
        "application/x-alidocs-plugin-draw"
    );
    let d = r.data.unwrap();
    assert_eq!(d["result"]["whiteboardId"], card[1]["metadata"]["id"]);
    assert_eq!(calls[1].2["blockId"], card[1]["uuid"]);
    assert!(
        !b.doc().insert_whiteboard(DocWhiteboardInsertOptions {
            node: "N".into(),
            ref_block: Some("R".into()),
            parent_block: Some("P".into()),
            ..Default::default()
        })
        .await
        .ok
    );
}

/* ------------------------------------------------------------------ */
/* 导出 / 导入 / 媒体                                                   */
/* ------------------------------------------------------------------ */

#[tokio::test]
async fn export_submit_get_and_export_download_failure() {
    let (b, c) = bot(|_, tool, _| match tool {
        "submit_export_job" => Ok(json!({ "jobId": "J" })),
        _ => Ok(json!({ "status": "SUCCESS", "downloadUrl": "https://127.0.0.1:1/x.md" })),
    });
    let r = b.doc().submit_export("N", Some("markdown")).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        only(&c).2,
        json!({ "nodeId": "N", "exportFormat": "markdown" })
    );
    c.lock().unwrap().clear();
    let r = b.doc().get_export("J", None).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        only(&c),
        (
            "doc".into(),
            "query_export_job".into(),
            json!({ "jobId": "J" })
        )
    );
    assert_eq!(r.data.unwrap()["status"], "success");
    c.lock().unwrap().clear();
    let dir = temp_dir();
    let (b2, c2) = make(false, Some(dir.clone()), |_, tool, _| match tool {
        "submit_export_job" => Ok(json!({ "result": { "jobId": "J" } })),
        _ => Ok(json!({ "status": "SUCCESS", "downloadUrl": "https://127.0.0.1:1/x.docx" })),
    });
    let r = b2
        .doc().export_doc(DocExportOptions {
            node: "N".into(),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("doc_export_download_failed"));
    assert_eq!(r.data.unwrap()["jobId"], "J");
    assert_eq!(
        tools(&c2),
        ["doc/submit_export_job", "doc/query_export_job"]
    );
    assert!(
        !b.doc().export_doc(DocExportOptions {
            node: "N".into(),
            output: Some("../x".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn import_full_flow_with_local_upload() {
    let (base, seen) = put_server().await;
    let dir = temp_dir();
    std::fs::write(dir.join("notes.md"), "# hi").unwrap();
    let url = format!("{base}/upload");
    let (b, c) = make(false, Some(dir.clone()), move |p, tool, _| {
        match (p, tool) {
            ("drive", "list_spaces") => Ok(
                json!({ "result": { "items": [{ "spaceType": "orgSpace", "rootFolderId": "ROOT" }] } }),
            ),
            (_, "create_import_session") => Ok(json!({ "sessionId": "S", "uploadUrl": url })),
            (_, "confirm_import") => Ok(json!({ "taskId": "T" })),
            (_, "query_import_task") => Ok(
                json!({ "status": "completed", "documentUrl": "https://alidocs.dingtalk.com/i/nodes/NODE1", "documentName": "notes" }),
            ),
            _ => Ok(json!({ "nodeId": "NODE1", "folderId": "ROOT" })),
        }
    });
    let r = b
        .doc().import_doc(DocImportOptions {
            file: "notes.md".into(),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let calls = all(&c);
    assert_eq!(
        tools(&c),
        [
            "drive/list_spaces",
            "doc/create_import_session",
            "doc/confirm_import",
            "doc/query_import_task",
            "doc/get_document_info"
        ]
    );
    assert_eq!(
        calls[1].2,
        json!({ "fileName": "notes", "suffix": "md", "fileSize": 4, "targetFolderId": "ROOT" })
    );
    assert_eq!(seen.lock().unwrap()[0].2, 4);
    let d = r.data.unwrap();
    assert_eq!(d["nodeId"], "NODE1");
    assert_eq!(d["targetSource"], "default_org_root");
    assert!(
        !b.doc().import_doc(DocImportOptions {
            file: "notes.md".into(),
            folder: Some("F".into()),
            workspace: Some("W".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn import_fallback_upload_and_import_get() {
    let (base, seen) = put_server().await;
    let dir = temp_dir();
    std::fs::write(dir.join("a.pdf"), b"%PDF").unwrap();
    let url = format!("{base}/oss");
    let (b, c) = make(false, Some(dir.clone()), move |_, tool, _| match tool {
        "get_file_upload_info" => Ok(
            json!({ "result": { "resourceUrl": url, "uploadKey": "UK", "headers": { "x-oss-a": "1" } } }),
        ),
        "commit_uploaded_file" => Ok(json!({ "result": { "dentryUuid": "D1" } })),
        "query_import_task" => Ok(json!({ "status": "processing" })),
        _ => Ok(json!({ "nodeId": "D1", "workspaceId": "W" })),
    });
    let r = b
        .doc().import_doc(DocImportOptions {
            file: "a.pdf".into(),
            workspace: Some("W".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let calls = all(&c);
    assert_eq!(
        calls[0].2,
        json!({ "fileSize": 4, "name": "a.pdf", "workspaceId": "W" })
    );
    assert_eq!(
        calls[1].2,
        json!({ "uploadKey": "UK", "name": "a.pdf", "fileSize": 4, "workspaceId": "W" })
    );
    assert!(seen.lock().unwrap()[0].1.contains("x-oss-a: 1"));
    let d = r.data.unwrap();
    assert_eq!(d["fallback"], "upload");
    assert_eq!(d["converted"], false);
    c.lock().unwrap().clear();
    let r = b.doc().get_import("T", None, None).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(only(&c).2, json!({ "taskId": "T" }));
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn import_dry_run_plans_without_calls() {
    let dir = temp_dir();
    std::fs::write(dir.join("r.docx"), b"x").unwrap();
    let (b, c) = make(true, Some(dir.clone()), ok_empty());
    let r = b
        .doc().import_doc(DocImportOptions {
            file: "r.docx".into(),
            name: Some("报告".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok && r.dry_run, "{r:?}");
    let d = r.data.unwrap();
    assert_eq!(d["name"], "报告");
    assert_eq!(d["targetSource"], "default_org_root");
    assert!(c.lock().unwrap().is_empty());
    assert!(
        !b.doc().import_doc(DocImportOptions {
            file: "../r.docx".into(),
            ..Default::default()
        })
        .await
        .ok
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn media_list_and_insert_with_local_upload() {
    let (base, seen) = put_server().await;
    let dir = temp_dir();
    std::fs::write(dir.join("report.pdf"), b"%PDF-1").unwrap();
    let url = format!("{base}/att");
    let rid = "6f1c2c1e-8d1f-4c55-9a0e-1234567890ab";
    let (b, c) = make(false, Some(dir.clone()), move |_, tool, args| match tool {
        "get_doc_attachment_upload_info" => {
            Ok(json!({ "result": { "uploadUrl": url, "resourceId": rid } }))
        }
        "insert_document_block" => Ok(json!({ "blockId": "blk" })),
        _ => {
            if args.get("startIndex").is_some() {
                Ok(
                    json!({ "blocks": [{ "blockId": "blk", "jsonml": json!(["attachment", { "uuid": "blk", "resourceId": rid, "viewType": "wideCard" }]).to_string() }], "hasMore": false }),
                )
            } else {
                Ok(
                    json!({ "blocks": [{ "blockId": "blk", "attachment": { "resourceId": rid, "name": "report.pdf" } }] }),
                )
            }
        }
    });
    let r = b.doc().list_media("N").await;
    assert!(r.ok, "{r:?}");
    assert_eq!(only(&c).2, json!({ "nodeId": "N", "format": "element" }));
    assert_eq!(
        r.data.unwrap()["data"]["media"][0],
        json!({ "blockId": "blk", "resourceId": rid, "name": "report.pdf" })
    );
    c.lock().unwrap().clear();
    let r = b
        .doc().insert_media(DocMediaInsertOptions {
            node: "N".into(),
            file: "report.pdf".into(),
            file_view: Some("summary".into()),
            position: MediaPosition {
                ref_block: Some("R".into()),
                where_: Some("after".into()),
                index: None,
            },
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let calls = all(&c);
    assert_eq!(
        calls[0].2,
        json!({ "nodeId": "N", "fileName": "report.pdf", "fileSize": 6, "mimeType": "application/pdf" })
    );
    assert_eq!(
        calls[1].2,
        json!({ "nodeId": "N", "element": { "blockType": "attachment", "attachment": {
            "resourceId": rid, "type": "application/pdf", "name": "report.pdf", "viewType": "summary" } },
            "where": "after", "referenceBlockId": "R" })
    );
    assert_eq!(
        calls[2].2,
        json!({ "nodeId": "N", "format": "jsonml", "startIndex": 0, "endIndex": 49 })
    );
    let put = seen.lock().unwrap()[0].clone();
    assert_eq!(put.0, "/att");
    assert!(put.1.contains("content-type: application/pdf"));
    assert_eq!(r.data.unwrap()["data"]["blockId"], "blk");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn media_upload_verification_and_downloads_fail_offline() {
    let (base, _seen) = put_server().await;
    let dir = temp_dir();
    std::fs::write(dir.join("i.png"), b"PNG").unwrap();
    let url = format!("{base}/up");
    let rid = "6f1c2c1e-8d1f-4c55-9a0e-1234567890ab";
    let (b, c) = make(false, Some(dir.clone()), move |_, tool, _| match tool {
        "get_doc_attachment_upload_info" => {
            Ok(json!({ "uploadUrl": url, "resourceId": rid, "resourceUrl": "https://res/x" }))
        }
        "get_document_style" => Ok(json!({ "cover": { "imageUrl": "https://127.0.0.1:1/c.png" } })),
        _ => Ok(json!({ "downloadUrl": "https://127.0.0.1:1/i.png" })),
    });
    let r = b
        .doc().upload_media(DocMediaUploadOptions {
            node: "N".into(),
            file: "i.png".into(),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(
        r.error_code.as_deref(),
        Some("doc_media_upload_verification_failed")
    );
    assert_eq!(
        tools(&c),
        [
            "doc/get_doc_attachment_upload_info",
            "doc/download_doc_attachment"
        ]
    );
    assert_eq!(all(&c)[1].2, json!({ "nodeId": "N", "resourceId": rid }));
    c.lock().unwrap().clear();
    let r = b.doc().download_media("N", rid, Some("out/")).await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("doc_media_download_failed"));
    assert_eq!(only(&c).1, "download_doc_attachment");
    assert!(!b.doc().download_media("N", "not-a-uuid", None).await.ok);
    c.lock().unwrap().clear();
    let r = b.doc().download_cover("N", Some("cover.png")).await;
    assert!(!r.ok);
    assert_eq!(
        only(&c),
        (
            "doc".into(),
            "get_document_style".into(),
            json!({ "nodeId": "N" })
        )
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn media_preview_and_download_overwrite_dry_run() {
    let (b, c) = make(true, None, ok_empty());
    let rid = "6f1c2c1e-8d1f-4c55-9a0e-1234567890ab";
    let r = b.doc().preview_media("N", rid, None).await;
    assert!(r.ok && r.dry_run, "{r:?}");
    assert_eq!(r.data.unwrap()["data"]["output"], "managed_temp_dir");
    let r = b
        .doc().download_media_overwrite(DocDownloadOverwriteOptions {
            node: "N".into(),
            source: Some("cover".into()),
            output: "c.png".into(),
            ..Default::default()
        })
        .await;
    assert!(r.ok && r.dry_run, "{r:?}");
    assert!(
        !b.doc().download_media_overwrite(DocDownloadOverwriteOptions {
            node: "N".into(),
            source: Some("cover".into()),
            resource_id: Some(rid.into()),
            output: "c.png".into()
        })
        .await
        .ok
    );
    assert!(c.lock().unwrap().is_empty());
    // 非 dry_run：preview 解析临时链接后下载失败（离线）
    let (b2, c2) = bot(|_, _, _| Ok(json!({ "downloadUrl": "https://127.0.0.1:1/p.png" })));
    let r = b2.doc().preview_media("N", rid, None).await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("doc_media_preview_failed"));
    assert_eq!(only(&c2).2, json!({ "nodeId": "N", "resourceId": rid }));
}

#[tokio::test]
async fn resource_update_image_and_file() {
    let (base, seen) = put_server().await;
    let dir = temp_dir();
    std::fs::write(dir.join("cover.png"), b"PNG!").unwrap();
    let url = format!("{base}/cover");
    let (b, c) = make(false, Some(dir.clone()), move |_, tool, _| match tool {
        "get_doc_attachment_upload_info" => {
            Ok(json!({ "result": { "uploadUrl": url, "resourceId": "R1" } }))
        }
        _ => Ok(json!({ "success": true })),
    });
    assert!(
        b.doc().update_cover(DocResourceUpdateOptions {
            node: "N".into(),
            image: Some("https://e/c.png".into()),
            position: Some(0.25),
            ..Default::default()
        })
        .await
        .ok
    );
    assert_eq!(
        only(&c),
        (
            "doc".into(),
            "update_document_style".into(),
            json!({ "nodeId": "N", "cover": { "action": "set", "position": 0.25, "imageUrl": "https://e/c.png" } })
        )
    );
    c.lock().unwrap().clear();
    let r = b
        .doc().update_cover(DocResourceUpdateOptions {
            node: "N".into(),
            file: Some("cover.png".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let calls = all(&c);
    assert_eq!(
        calls[0].2,
        json!({ "nodeId": "N", "fileName": "cover.png", "fileSize": 4, "mimeType": "image/png" })
    );
    assert_eq!(
        calls[1].2,
        json!({ "nodeId": "N", "cover": { "action": "set", "resourceId": "R1" } })
    );
    assert!(seen.lock().unwrap()[0]
        .1
        .contains("content-type: image/png"));
    assert!(
        !b.doc().update_cover(DocResourceUpdateOptions {
            node: "N".into(),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(
        !b.doc().update_cover(DocResourceUpdateOptions {
            node: "N".into(),
            image: Some("https://e".into()),
            position: Some(2.0),
            ..Default::default()
        })
        .await
        .ok
    );
    let _ = std::fs::remove_dir_all(dir);
}
