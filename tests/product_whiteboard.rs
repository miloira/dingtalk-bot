//! `whiteboard` 产品移植的离线测试：假 ToolCaller，不访问钉钉。
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::whiteboard::*;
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

fn bot_with(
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

fn calls(c: &Calls) -> Vec<(String, String, Value)> {
    c.lock().unwrap().clone()
}

fn last(c: &Calls) -> (String, String, Value) {
    c.lock().unwrap().last().cloned().unwrap()
}

fn summary(nodes: usize) -> Value {
    json!({ "nodeCount": nodes, "pageCount": 1, "readOnlyNodeCount": 0, "unknownNodeCount": 0,
            "resultBytes": 10, "resultSha256": "abc" })
}

fn snapshot(nodes: Value) -> Value {
    json!({ "schemaVersion": "1.0", "catalogVersion": "dml-v1",
            "pages": [ { "id": "p1", "nodes": nodes } ] })
}

const SOURCE: &str = r#"{"source":{"schemaVersion":"1.0","catalogVersion":"dml-v1","nodes":[{"id":"s1","type":"shape","x":40,"y":40,"width":120,"height":80,"geometry":"dml:roundRect"}]}}"#;

fn real_node() -> Value {
    json!({ "id": "r1", "type": "shape", "x": 40.2, "y": 40, "width": 120, "height": 80, "geometry": "dml:roundRect", "extra": 1 })
}

#[tokio::test]
async fn query_embedded_and_standalone() {
    let (b, c) = bot_with(false, |t, a| {
        Ok(match t {
            "read_whiteboard_content" => json!({ "success": true,
                "resultJson": snapshot(json!([ { "id": "n1", "type": "text" } ])).to_string(),
                "resultSummary": summary(1) }),
            _ => json!({ "success": true, "nodeId": a["nodeId"], "revision": 3, "view": a["view"],
                "resultSummary": summary(1) }),
        })
    });
    let r = b
        .whiteboard().get_nodes(WhiteboardQueryOptions {
            node: " doc1 ".into(),
            part_id: Some("part1".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        last(&c),
        (
            "whiteboard".into(),
            "read_whiteboard_content".into(),
            json!({ "nodeId": "doc1", "partId": "part1" })
        )
    );
    let d = r.data.unwrap();
    assert_eq!(d["source"]["pages"][0]["nodes"][0]["id"], "n1");

    let r = b
        .whiteboard().get_nodes(WhiteboardQueryOptions {
            node: "wb1".into(),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(last(&c).2, json!({ "nodeId": "wb1", "view": "summary" }));
    assert_eq!(r.data.unwrap()["revision"], 3);

    let n = calls(&c).len();
    for o in [
        WhiteboardQueryOptions {
            node: " ".into(),
            ..Default::default()
        },
        WhiteboardQueryOptions {
            node: "d".into(),
            part_id: Some("p".into()),
            view: Some("all".into()),
            ..Default::default()
        },
        WhiteboardQueryOptions {
            node: "w".into(),
            view: Some("page".into()),
            ..Default::default()
        },
        WhiteboardQueryOptions {
            node: "w".into(),
            view: Some("x".into()),
            ..Default::default()
        },
    ] {
        assert!(!b.whiteboard().get_nodes(o).await.ok);
    }
    assert_eq!(calls(&c).len(), n);

    let (b, _) = bot_with(false, |_, a| {
        Ok(
            json!({ "success": true, "nodeId": a["nodeId"], "revision": 3, "view": "page",
            "resultSummary": summary(1) }),
        )
    });
    let r = b
        .whiteboard().get_nodes(WhiteboardQueryOptions {
            node: "w".into(),
            view: Some("page".into()),
            page_id: Some("p1".into()),
            ..Default::default()
        })
        .await;
    assert_eq!(r.error_code.as_deref(), Some("missing_result_payload"));
}

#[tokio::test]
async fn update_embedded_verifies_readback() {
    let (b, c) = bot_with(false, |t, a| {
        Ok(match t {
            "update_whiteboard" => {
                json!({ "success": true, "nodeId": a["nodeId"], "partId": a["partId"],
                "resultJson": { "mode": "append", "message": "ok", "createdNodeIds": ["r1"],
                                "idMap": { "s1": "r1" }, "deletedNodeCount": 0 } })
            }
            _ => json!({ "success": true, "resultJson": snapshot(json!([ real_node() ])),
                         "resultSummary": summary(1) }),
        })
    });
    let r = b
        .whiteboard().update_nodes(WhiteboardUpdateOptions {
            target: UpdateTarget {
                node: "doc1".into(),
                part_id: Some("part1".into()),
                ..Default::default()
            },
            source: SOURCE.into(),
            expected_source_digest: None,
        })
        .await;
    assert!(r.ok, "{r:?}");
    let v = calls(&c);
    assert_eq!(v[0].1, "update_whiteboard");
    assert_eq!(v[0].2["mode"], "append");
    assert!(v[0].2["nodes"].as_str().unwrap().contains("\"s1\""));
    assert_eq!(v[1].2, json!({ "nodeId": "doc1", "partId": "part1" }));
    let d = r.data.unwrap();
    assert_eq!(d["verified"], true);
    assert_eq!(d["receipt"]["idMap"], json!({ "s1": "r1" }));

    // 内嵌分支禁止独立白板参数
    let r = b
        .whiteboard().update_nodes(WhiteboardUpdateOptions {
            target: UpdateTarget {
                node: "doc1".into(),
                part_id: Some("part1".into()),
                request_id: Some("x".into()),
                ..Default::default()
            },
            source: SOURCE.into(),
            expected_source_digest: None,
        })
        .await;
    assert!(!r.ok);
}

#[tokio::test]
async fn update_standalone_and_committed_verification_failure() {
    let (b, c) = bot_with(false, |t, a| {
        Ok(match t {
            "update_whiteboard_content" => {
                json!({ "success": true, "nodeId": a["nodeId"], "mode": a["mode"],
                "pageId": "p1", "previousRevision": 12, "committedRevision": 13,
                "createdNodeIds": ["r1"], "deletedNodeCount": 0, "idempotentReplay": false, "message": "done" })
            }
            _ => json!({ "success": true, "nodeId": a["nodeId"], "revision": 13, "view": "page",
                "resultJson": snapshot(json!([ { "id": "r1", "type": "shape", "x": 99, "y": 40, "width": 120, "height": 80, "geometry": "dml:roundRect" } ])),
                "resultSummary": summary(1) }),
        })
    });
    let target = UpdateTarget {
        node: "wb1".into(),
        expected_revision: Some(12),
        request_id: Some("wb-update-001".into()),
        ..Default::default()
    };
    let r = b
        .whiteboard().update_nodes(WhiteboardUpdateOptions {
            target: target.clone(),
            source: SOURCE.into(),
            expected_source_digest: None,
        })
        .await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("readback_field_mismatch"));
    let d = r.data.unwrap();
    assert_eq!(d["commitState"], "committed");
    assert_eq!(d["committedRevision"], 13);
    let v = calls(&c);
    assert_eq!(
        v[0].2,
        json!({ "nodeId": "wb1", "mode": "append", "nodes": v[0].2["nodes"], "expectedRevision": 12, "requestId": "wb-update-001" })
    );
    assert_eq!(
        v[1].2,
        json!({ "nodeId": "wb1", "view": "page", "pageId": "p1" })
    );

    // 独立白板缺 request-id / overwrite 缺 page-id
    let n = calls(&c).len();
    let mut t2 = target.clone();
    t2.request_id = None;
    assert!(
        !b.whiteboard().update_nodes(WhiteboardUpdateOptions {
            target: t2,
            source: SOURCE.into(),
            expected_source_digest: None
        })
        .await
        .ok
    );
    let ow = SOURCE.replace("{\"source\"", "{\"overwrite\":true,\"source\"");
    assert!(
        !b.whiteboard().update_nodes(WhiteboardUpdateOptions {
            target: target.clone(),
            source: ow,
            expected_source_digest: None
        })
        .await
        .ok
    );
    let bad = SOURCE.replace("\"width\":120", "\"width\":-1");
    assert!(
        !b.whiteboard().update_nodes(WhiteboardUpdateOptions {
            target: target.clone(),
            source: bad,
            expected_source_digest: None
        })
        .await
        .ok
    );
    let r = b
        .whiteboard().update_nodes(WhiteboardUpdateOptions {
            target,
            source: SOURCE.into(),
            expected_source_digest: Some(format!("sha256:{}", "0".repeat(64))),
        })
        .await;
    assert_eq!(r.error_code.as_deref(), Some("source_digest_mismatch"));
    assert_eq!(calls(&c).len(), n);
}

#[tokio::test]
async fn update_dry_run_preview_and_atomic_commands() {
    let (b, c) = bot_with(true, |_, _| Ok(json!({ "success": true })));
    let r = b
        .whiteboard().update_nodes(WhiteboardUpdateOptions {
            target: UpdateTarget {
                node: "wb1".into(),
                expected_revision: Some(0),
                request_id: Some("r-1".into()),
                ..Default::default()
            },
            source: SOURCE.into(),
            expected_source_digest: None,
        })
        .await;
    assert!(r.ok && r.dry_run);
    let d = r.data.unwrap();
    assert_eq!(d["receipt"], json!({ "dryRun": true, "executed": false }));
    assert_eq!(d["expectedRevision"], 0);
    assert_eq!(
        r.tool.as_deref(),
        Some("whiteboard/update_whiteboard_content")
    );

    let r = b
        .whiteboard().update_nodes_atomic(
            UpdateTarget {
                node: "doc".into(),
                part_id: Some("pt".into()),
                ..Default::default()
            },
            SOURCE,
        )
        .await;
    assert_eq!(r.tool.as_deref(), Some("whiteboard/update_whiteboard"));
    assert!(calls(&c).is_empty());

    b.whiteboard().get_nodes_atomic("wb", None, Some("all"), None)
        .await;
    assert_eq!(
        last(&c),
        (
            "whiteboard".into(),
            "get_whiteboard_detail".into(),
            json!({ "nodeId": "wb", "view": "all" })
        )
    );
}

#[tokio::test]
async fn export_and_create_with_content() {
    let (b, c) = bot_with(true, |_, _| Ok(json!({})));
    let r = b.whiteboard().export_board("wb1", Some("PDF"), "out").await;
    assert!(r.dry_run);
    assert_eq!(
        r.arguments.unwrap(),
        json!({ "nodeId": "wb1", "exportFormat": "pdf" })
    );
    assert!(!b.whiteboard().export_board("wb1", Some("svg"), "out").await.ok);
    assert!(b.whiteboard().get_export("j1", None, "out").await.dry_run);
    let r = b
        .whiteboard().create_board(WhiteboardCreateOptions {
            name: "N".into(),
            source: r#"{"schemaVersion":"1.0","catalogVersion":"dml-v1","nodes":[{"id":"a","type":"text"}]}"#.into(),
            request_id: "req-1".into(),
            folder: Some("f1".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let d = r.data.unwrap();
    assert_eq!(d["nodeCount"], 1);
    assert_eq!(d["folderId"], "f1");
    assert!(d["sourceDigest"].as_str().unwrap().starts_with("sha256:"));
    assert!(calls(&c).is_empty());

    let (b, c) = bot_with(false, |t, a| {
        Ok(match t {
            "export_whiteboard" => json!({ "result": { "jobId": "j1" } }),
            "query_export_job" => {
                json!({ "result": { "jobId": a["jobId"], "status": "FAILED", "message": "boom" } })
            }
            _ => {
                json!({ "success": true, "result": { "nodeId": "w9", "requestId": a["requestId"], "revision": "0", "contentType": "WBD" } })
            }
        })
    });
    let r = b.whiteboard().export_board("wb1", None, "out").await;
    assert!(!r.ok);
    assert!(r.error.unwrap().contains("status=FAILED"));
    assert_eq!(
        calls(&c)[1],
        (
            "whiteboard".into(),
            "query_export_job".into(),
            json!({ "jobId": "j1" })
        )
    );
    let r = b
        .whiteboard().create_board(WhiteboardCreateOptions {
            name: "N".into(),
            source: SOURCE.into(),
            request_id: "req-1".into(),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let (_, t, a) = last(&c);
    assert_eq!(t, "create_whiteboard");
    assert_eq!(a["requestId"], "req-1");
    assert!(a["source"]
        .as_str()
        .unwrap()
        .contains("\"schemaVersion\":\"1.0\""));
    assert_eq!(r.data.unwrap()["revision"], 0);
    assert!(
        !b.whiteboard().create_board(WhiteboardCreateOptions {
            name: "N".into(),
            source: SOURCE.into(),
            request_id: "bad id".into(),
            ..Default::default()
        })
        .await
        .ok
    );
}

#[tokio::test]
async fn templates() {
    let (b, c) = bot_with(false, |t, a| {
        Ok(match t {
            "save_team_whiteboard_tpl" => {
                json!({ "result": { "templateId": "t1", "requestId": a["requestId"], "scope": "team", "templateWorkspaceId": "tw" } })
            }
            "list_public_whiteboard_tpls" => {
                if a.get("nextCursor").is_some() {
                    json!({ "result": { "templates": [ { "templateId": "t2", "scope": "public" } ], "hasMore": false } })
                } else {
                    json!({ "result": { "templates": [ { "templateId": "t1", "scope": "public" } ], "hasMore": true, "nextCursor": "5" } })
                }
            }
            _ => {
                json!({ "result": { "templateId": a["templateId"], "templateScope": "personal", "nodeId": "w" } })
            }
        })
    });
    let r = b
        .whiteboard().save_template(TemplateScope::Team, "wb", "T", None, "req-1", Some("tw"))
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        last(&c),
        (
            "whiteboard".into(),
            "save_team_whiteboard_tpl".into(),
            json!({ "sourceNodeId": "wb", "name": "T", "language": "zh_CN", "requestId": "req-1", "templateWorkspaceId": "tw" })
        )
    );
    let r = b
        .whiteboard().list_templates(
            TemplateScope::Public,
            WhiteboardTemplateListOptions {
                page_all: true,
                ..Default::default()
            },
        )
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        last(&c).2,
        json!({ "query": "", "maxResults": 20, "nextCursor": "5" })
    );
    assert_eq!(r.data.unwrap()["templates"].as_array().unwrap().len(), 2);
    assert!(
        !b.whiteboard().list_templates(TemplateScope::Team, Default::default())
            .await
            .ok
    );
    let r = b
        .whiteboard().create_board_from_template(
            TemplateScope::Personal,
            WhiteboardTemplateCreateOptions {
                template_id: "t1".into(),
                name: Some("新白板".into()),
                request_id: "req-2".into(),
                ..Default::default()
            },
        )
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        last(&c),
        (
            "whiteboard".into(),
            "apply_personal_whiteboard_tpl".into(),
            json!({ "templateId": "t1", "name": "新白板", "requestId": "req-2" })
        )
    );
}

/* ---------------- +diff / +insert-image / render / ValidateText ---------------- */

fn bot_in(
    cwd: &std::path::Path,
    dry_run: bool,
    respond: impl Fn(&str, &Value) -> Result<Value, DtError> + Send + Sync + 'static,
) -> (DingTalkBot, Calls) {
    let calls: Calls = Default::default();
    let b = DingTalkBot::with_caller(
        BotOptions {
            dry_run,
            cwd: cwd.to_path_buf(),
            ..Default::default()
        },
        Arc::new(Mock {
            calls: calls.clone(),
            respond: Box::new(respond),
        }),
    );
    (b, calls)
}

fn temp_dir() -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("wb-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn standalone_page(revision: i64, nodes: Value) -> Value {
    let n = nodes.as_array().unwrap().len();
    json!({ "success": true, "nodeId": "wb1", "revision": revision, "view": "page",
            "resultJson": snapshot(nodes), "resultSummary": summary(n) })
}

#[tokio::test]
async fn diff_standalone_without_identity_map() {
    let (b, c) = bot_with(true, |_, _| {
        Ok(standalone_page(
            7,
            json!([ { "id": "r1", "type": "shape", "x": 1, "y": 2 } ]),
        ))
    });
    let r = b
        .whiteboard().preview_diff(WhiteboardDiffOptions {
            node: " wb1 ".into(),
            page_id: Some("p1".into()),
            source: SOURCE.into(),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        last(&c),
        (
            "whiteboard".into(),
            "get_whiteboard_detail".into(),
            json!({ "nodeId": "wb1", "view": "page", "pageId": "p1" })
        )
    );
    let d = r.data.unwrap();
    assert_eq!(d["mode"], "append");
    assert_eq!(d["identityStrategy"], "unmatched");
    assert_eq!(
        d["target"],
        json!({ "kind": "standalone", "nodeId": "wb1", "pageId": "p1", "revision": 7 })
    );
    assert_eq!(d["summary"]["executionAdded"], 1);
    assert_eq!(d["summary"]["executionPreserved"], 1);
    assert_eq!(d["summary"]["logicalUnmatched"], 2);
    assert_eq!(d["summary"]["warningCount"], 0);
    assert_eq!(d["executionDiff"]["added"][0]["id"], "s1");
    assert_eq!(d["detailTotal"], 3);
    assert_eq!(d["detailsTruncated"], false);
    assert!(d["snapshotDigest"].as_str().unwrap().starts_with("sha256:"));

    // sourceDigest 与 +update 的 expected_source_digest 绑定
    let digest = d["sourceDigest"].as_str().unwrap().to_string();
    let r = b
        .whiteboard().update_nodes(WhiteboardUpdateOptions {
            target: UpdateTarget {
                node: "wb1".into(),
                expected_revision: Some(7),
                request_id: Some("r-1".into()),
                ..Default::default()
            },
            source: SOURCE.into(),
            expected_source_digest: Some(digest),
        })
        .await;
    assert!(r.ok && r.dry_run, "{r:?}");

    // detail_limit 截断
    let r = b
        .whiteboard().preview_diff(WhiteboardDiffOptions {
            node: "wb1".into(),
            page_id: Some("p1".into()),
            source: SOURCE.into(),
            detail_limit: Some(1),
            ..Default::default()
        })
        .await;
    let d = r.data.unwrap();
    assert_eq!(d["detailReturned"], 1);
    assert_eq!(d["detailsTruncated"], true);
    assert_eq!(d["truncationReasons"], json!(["detail_limit"]));
    assert_eq!(d["summary"]["logicalUnmatched"], 2);
}

#[tokio::test]
async fn diff_embedded_identity_map_overwrite() {
    let (b, c) = bot_with(false, |_, _| {
        Ok(json!({ "success": true,
            "resultJson": snapshot(json!([
                { "id": "r1", "type": "shape", "x": 40.2, "y": 40, "width": 100, "height": 80, "geometry": "dml:roundRect", "source": "page" },
                { "id": "r2", "type": "shape", "locked": true },
                { "id": "r3", "type": "chart", "writeSupport": "readOnly" },
                { "id": "m1", "type": "shape", "source": "master" }
            ])),
            "resultSummary": summary(4) }))
    });
    let src = r#"{"overwrite":true,"source":{"schemaVersion":"1.0","catalogVersion":"dml-v1","nodes":[{"id":"s1","type":"shape","x":40.7,"y":40,"width":120,"height":80,"geometry":"dml:roundRect"}]}}"#;
    let idm = r#"{"version":1,"target":{"nodeId":"doc1","partId":"part1"},"nodes":{"s1":"r1"}}"#;
    let opts = WhiteboardDiffOptions {
        node: "doc1".into(),
        part_id: Some("part1".into()),
        source: src.into(),
        identity_map: Some(idm.into()),
        ..Default::default()
    };
    let r = b.whiteboard().preview_diff(opts.clone()).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        last(&c),
        (
            "whiteboard".into(),
            "read_whiteboard_content".into(),
            json!({ "nodeId": "doc1", "partId": "part1" })
        )
    );
    let d = r.data.unwrap();
    assert_eq!(d["mode"], "overwrite");
    assert_eq!(d["identityStrategy"], "explicit_id_map");
    let s = &d["summary"];
    assert_eq!(s["executionDeleted"], 3);
    assert_eq!(s["executionPreserved"], 1);
    assert_eq!(s["logicalModified"], 1);
    assert_eq!(s["blockerCount"], 2);
    assert_eq!(s["warningCount"], 1);
    // semantic：x 偏差 0.5 在容差内，只报告 width
    assert_eq!(
        d["logicalDiff"]["modified"][0]["changedFields"],
        json!([ { "path": "/width", "before": 100, "after": 120 } ])
    );
    assert_eq!(
        d["blockerSummary"],
        json!([ { "reason": "locked_node_would_be_deleted", "count": 1 },
                { "reason": "query_only_node_would_be_deleted", "count": 1 } ])
    );
    assert_eq!(d["warnings"][0]["reason"], "embedded_preview_not_atomic");
    assert_eq!(d["target"]["kind"], "embedded");

    let r = b
        .whiteboard().preview_diff(WhiteboardDiffOptions {
            comparison: Some("exact".into()),
            ..opts.clone()
        })
        .await;
    let d = r.data.unwrap();
    let paths: Vec<&str> = d["logicalDiff"]["modified"][0]["changedFields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, vec!["/width", "/x"]);

    // identity map 校验
    let n = calls(&c).len();
    for (bad, code) in [
        (
            r#"{"version":2,"target":{"nodeId":"doc1"},"nodes":{}}"#,
            "invalid_identity_map",
        ),
        (
            r#"{"version":1,"target":{"nodeId":"doc1"},"nodes":{"a":"x","b":"x"}}"#,
            "identity_map_not_bijective",
        ),
        (
            r#"{"version":1,"target":{"nodeId":"doc1"},"nodes":{},"extra":1}"#,
            "invalid_identity_map",
        ),
    ] {
        let r = b
            .whiteboard().preview_diff(WhiteboardDiffOptions {
                identity_map: Some(bad.into()),
                ..opts.clone()
            })
            .await;
        assert_eq!(r.error_code.as_deref(), Some(code), "{bad}: {r:?}");
    }
    assert_eq!(calls(&c).len(), n);
    let r = b
        .whiteboard().preview_diff(WhiteboardDiffOptions {
            identity_map: Some(
                r#"{"version":1,"target":{"nodeId":"doc1","partId":"other"},"nodes":{"s1":"r1"}}"#
                    .into(),
            ),
            ..opts.clone()
        })
        .await;
    assert_eq!(
        r.error_code.as_deref(),
        Some("identity_map_target_mismatch")
    );
    let r = b
        .whiteboard().preview_diff(WhiteboardDiffOptions {
            identity_map: Some(
                r#"{"version":1,"target":{"nodeId":"doc1","partId":"part1"},"nodes":{"s1":"gone"}}"#
                    .into(),
            ),
            ..opts.clone()
        })
        .await;
    assert_eq!(r.error_code.as_deref(), Some("stale_identity_mapping"));
}

#[tokio::test]
async fn diff_validation_and_download_only() {
    let (b, c) = bot_with(false, |_, a| {
        Ok(
            json!({ "success": true, "nodeId": a["nodeId"], "revision": 1, "view": "page",
                   "resultSummary": summary(1), "resultDownloadUrl": "https://x/y" }),
        )
    });
    let base = WhiteboardDiffOptions {
        node: "wb1".into(),
        page_id: Some("p1".into()),
        source: SOURCE.into(),
        ..Default::default()
    };
    for o in [
        WhiteboardDiffOptions {
            detail_limit: Some(0),
            ..base.clone()
        },
        WhiteboardDiffOptions {
            comparison: Some("fuzzy".into()),
            ..base.clone()
        },
        WhiteboardDiffOptions {
            page_id: None,
            ..base.clone()
        },
        WhiteboardDiffOptions {
            part_id: Some("pt".into()),
            ..base.clone()
        },
    ] {
        assert!(!b.whiteboard().preview_diff(o).await.ok);
    }
    assert!(calls(&c).is_empty());
    let r = b.whiteboard().preview_diff(base).await;
    assert_eq!(r.error_code.as_deref(), Some("snapshot_download_required"));
}

#[tokio::test]
async fn text_validation_rejects_bad_rich_text() {
    let (b, c) = bot_with(true, |_, _| Ok(json!({})));
    let make = |text: Value| {
        json!({ "source": { "schemaVersion": "1.0", "catalogVersion": "dml-v1",
            "nodes": [ { "id": "t1", "type": "text", "text": text } ] } })
        .to_string()
    };
    let ok = json!({ "blocks": [ { "type": "paragraph", "lineHeight": 1.5, "runs": [
        { "text": "hi", "marks": { "fontSize": 18, "bold": true, "color": "#000" },
          "link": { "url": "https://a.b" } } ] } ], "verticalAlign": "center", "padding": [4, 8] });
    let target = UpdateTarget {
        node: "doc".into(),
        part_id: Some("pt".into()),
        ..Default::default()
    };
    let r = b.whiteboard().update_nodes_atomic(target.clone(), &make(ok)).await;
    assert!(r.ok && r.dry_run, "{r:?}");
    let cases = [
        (
            json!({ "blocks": [ { "type": "paragraph", "runs": [ { "text": "a\nb" } ] } ] }),
            "含非法换行符",
        ),
        (
            json!({ "blocks": [ { "type": "paragraph", "verticalAlign": "top", "runs": [ { "text": "a" } ] } ] }),
            "verticalAlign 仅允许位于 /source/nodes/0/text/verticalAlign",
        ),
        (
            json!({ "blocks": [ { "type": "paragraph", "runs": [ { "text": "a", "marks": { "fontColor": "#f00" } } ] } ] }),
            "OpenNodes unknownField: /source/nodes/0/text/blocks/0/runs/0/marks/fontColor；文字颜色请使用 marks.color",
        ),
        (
            json!({ "blocks": [ { "type": "paragraph", "lineHeight": 0.5, "runs": [ { "text": "a" } ] } ] }),
            "OpenNodes invalidValue: /source/nodes/0/text/blocks/0/lineHeight",
        ),
        (
            json!({ "blocks": [], "plainText": "x" }),
            "OpenNodes readOnlyField: /source/nodes/0/text/plainText",
        ),
        (
            json!({ "blocks": [ { "type": "paragraph", "runs": [ { "text": "a", "link": { "url": "javascript:alert(1)" } } ] } ] }),
            "OpenNodes invalidValue: /source/nodes/0/text/blocks/0/runs/0/link/url",
        ),
        (json!("plain"), "OpenNodes invalidType: /source/nodes/0/text"),
    ];
    for (text, want) in cases {
        let r = b
            .whiteboard().update_nodes_atomic(target.clone(), &make(text))
            .await;
        assert!(!r.ok);
        let e = r.error.unwrap();
        assert!(e.contains(want), "{e}");
    }
    assert!(calls(&c).is_empty());
}

const RENDER_SRC: &str = r##"{"schemaVersion":"1.0","catalogVersion":"dml-v1","nodes":[
 {"id":"f1","type":"frame","x":0,"y":0,"width":400,"height":300,"title":{"text":{"blocks":[{"type":"paragraph","runs":[{"text":"Frame <1>"}]}]}}},
 {"id":"s1","type":"shape","parentId":"f1","x":20,"y":40,"width":120,"height":60,"style":{"fill":{"type":"solid","color":"#ff0000"}}},
 {"id":"s2","type":"shape","x":200,"y":40,"width":120,"height":60,"geometry":"dml:diamond"},
 {"id":"c1","type":"connector","start":{"type":"node","nodeRef":{"scope":"request","id":"s1"}},"end":{"type":"node","nodeRef":{"scope":"request","id":"s2"},"marker":{"catalogId":"arrow.filled"}},"routing":"straight"},
 {"id":"i1","type":"image","x":10,"y":200,"width":50,"height":50,"intrinsicWidth":10,"intrinsicHeight":10,"resource":{"kind":"managed","resourceId":"r","url":"https://x/r"}}
]}"##;

#[tokio::test]
async fn render_writes_svg_in_cwd() {
    let dir = temp_dir();
    std::fs::write(dir.join("wb.json"), RENDER_SRC).unwrap();
    let (b, c) = bot_in(&dir, false, |_, _| Ok(json!({})));
    let r = b
        .whiteboard().render_svg(WhiteboardRenderOptions {
            source: "@wb.json".into(),
            output: "out/preview.svg".into(),
            force: false,
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.tool.as_deref(), Some("whiteboard/render"));
    let d = r.data.unwrap();
    let svg = std::fs::read_to_string(dir.join("out/preview.svg")).unwrap();
    assert!(svg.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\""));
    assert!(svg.contains("Frame &lt;1&gt;"));
    assert!(svg.contains("fill=\"#ff0000\""));
    assert!(svg.contains("marker-end=\"url(#arrow-filled)\""));
    // 子节点坐标叠加父 frame：s1 中心 (80,70) → s2 中心 (260,70)
    assert!(svg.contains("points=\"80,70 260,70\""), "{svg}");
    assert_eq!(d["svgBytes"], svg.len());
    assert_eq!(d["fidelity"], "placeholder");
    assert_eq!(d["nodeCount"], 5);
    assert_eq!(d["renderedCount"], 5);
    assert_eq!(d["placeholderCount"], 1);
    assert_eq!(d["exactCount"], 2);
    assert_eq!(d["approximateCount"], 2);
    assert_eq!(d["rendererVersion"], RENDERER_VERSION);
    assert_eq!(d["remoteReads"], false);
    assert_eq!(d["nextAction"], "await_user_confirmation");
    assert_eq!(
        d["bounds"],
        json!({ "x": -24, "y": -24, "width": 448, "height": 348 })
    );
    assert_eq!(
        d["warningCodes"],
        json!(["font_metrics_approximate", "placeholder_rendered"])
    );
    assert!(calls(&c).is_empty());

    // sourceDigest 与 create-with-content 的校验一致（dws opennodes.DigestSource）
    let digest = d["sourceDigest"].as_str().unwrap().to_string();
    let (b2, _) = bot_in(&dir, true, |_, _| Ok(json!({})));
    let r = b2
        .whiteboard().create_board(WhiteboardCreateOptions {
            name: "N".into(),
            source: RENDER_SRC.into(),
            request_id: "req-1".into(),
            expected_source_digest: Some(digest.clone()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.data.unwrap()["sourceDigest"], json!(digest));

    // 已存在：无 force 拒绝，force 原子替换
    let again = WhiteboardRenderOptions {
        source: RENDER_SRC.into(),
        output: "out/preview.svg".into(),
        force: false,
    };
    let r = b.whiteboard().render_svg(again.clone()).await;
    assert!(!r.ok && r.error.unwrap().contains("输出文件已存在"));
    let r = b
        .whiteboard().render_svg(WhiteboardRenderOptions {
            force: true,
            ..again.clone()
        })
        .await;
    assert!(r.ok, "{r:?}");
    for o in [
        WhiteboardRenderOptions {
            output: "out/preview.png".into(),
            ..again.clone()
        },
        WhiteboardRenderOptions {
            output: "../escape.svg".into(),
            ..again.clone()
        },
        WhiteboardRenderOptions {
            source: r#"{"schemaVersion":"1.0","catalogVersion":"dml-v1","nodes":null}"#.into(),
            output: "x.svg".into(),
            force: false,
        },
        WhiteboardRenderOptions {
            source: r#"{"schemaVersion":"1.0","catalogVersion":"dml-v1","nodes":[{"id":"t","type":"text","text":{"blocks":[{"type":"paragraph","runs":[{"text":"a\nb"}]}]}}]}"#.into(),
            output: "x.svg".into(),
            force: false,
        },
    ] {
        assert!(!b.whiteboard().render_svg(o).await.ok);
    }
    assert!(!dir.join("x.svg").exists());
    assert!(!b2.whiteboard().render_svg(again).await.ok, "dry_run 不支持");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn insert_image_display_size_rules() {
    use dingtalk_bot::products::whiteboard::insert_image::{
        image_display_size, non_default_exif_orientation,
    };
    assert_eq!(
        image_display_size(1600, 900, None, None).unwrap(),
        (800, 450)
    );
    assert_eq!(
        image_display_size(400, 300, None, None).unwrap(),
        (400, 300)
    );
    assert_eq!(
        image_display_size(400, 300, None, Some(150)).unwrap(),
        (200, 150)
    );
    assert_eq!(
        image_display_size(400, 300, Some(200), Some(150)).unwrap(),
        (200, 150)
    );
    assert!(image_display_size(400, 300, Some(200), Some(300)).is_err());
    assert!(image_display_size(400, 300, Some(0), None).is_err());
    assert!(image_display_size(40000, 1, Some(1), None).is_err());
    // EXIF orientation=6（大端）
    let mut jpeg = vec![0xff, 0xd8, 0xff, 0xe1];
    let mut tiff = b"MM\x00\x2a\x00\x00\x00\x08\x00\x01".to_vec();
    tiff.extend_from_slice(&[0x01, 0x12, 0x00, 0x03, 0, 0, 0, 1, 0x00, 0x06, 0, 0]);
    let mut seg = b"Exif\x00\x00".to_vec();
    seg.extend_from_slice(&tiff);
    let len = (seg.len() + 2) as u16;
    jpeg.extend_from_slice(&len.to_be_bytes());
    jpeg.extend_from_slice(&seg);
    jpeg.extend_from_slice(&[0xff, 0xda, 0, 2]);
    assert!(non_default_exif_orientation(&jpeg));
    let pos = jpeg.len() - 4 - 4;
    jpeg[pos] = 0x00;
    jpeg[pos + 1] = 0x01;
    assert!(!non_default_exif_orientation(&jpeg));
}

/// 本地 HTTP PUT 接收端（代替 OSS 上传地址，不访问外网）。
async fn put_server() -> (String, Arc<Mutex<Vec<(String, usize)>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/upload", l.local_addr().unwrap());
    let got: Arc<Mutex<Vec<(String, usize)>>> = Default::default();
    let g = got.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            let mut buf = Vec::new();
            let mut tmp = [0u8; 8192];
            loop {
                let n = s.read(&mut tmp).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let head = text[..end].to_lowercase();
                    let len: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .map(|v| v.trim().parse().unwrap())
                        .unwrap_or(0);
                    if buf.len() >= end + 4 + len {
                        let ct = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-type:"))
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        g.lock().unwrap().push((ct, len));
                        break;
                    }
                }
            }
            let _ = s
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
        }
    });
    (url, got)
}

#[tokio::test]
async fn insert_image_dry_run_and_standalone_commit() {
    let dir = temp_dir();
    image::RgbImage::new(40, 20)
        .save(dir.join("pic.png"))
        .unwrap();
    std::fs::copy(dir.join("pic.png"), dir.join("fake.jpg")).unwrap();
    let existing = json!({ "id": "r1", "type": "shape", "x": 0, "y": 0 });

    // dry_run：只读预览，不上传
    let ex = existing.clone();
    let (b, c) = bot_in(&dir, true, move |_, _| {
        Ok(standalone_page(3, json!([ex.clone()])))
    });
    let opts = WhiteboardInsertImageOptions {
        node: "wb1".into(),
        page_id: Some("p1".into()),
        file: "pic.png".into(),
        x: 100,
        y: 80,
        height: Some(10),
        ..Default::default()
    };
    let r = b.whiteboard().insert_image(opts.clone()).await;
    assert!(r.ok && r.dry_run, "{r:?}");
    let d = r.data.unwrap();
    assert_eq!(d["uploaded"], false);
    assert_eq!(d["preview"]["width"], 20);
    assert_eq!(d["preview"]["height"], 10);
    assert_eq!(d["preview"]["intrinsicWidth"], 40);
    assert_eq!(d["preview"]["target"]["revision"], 3);
    assert_eq!(
        calls(&c),
        vec![(
            "whiteboard".into(),
            "get_whiteboard_detail".into(),
            json!({ "nodeId": "wb1", "view": "page", "pageId": "p1" })
        )]
    );
    for o in [
        WhiteboardInsertImageOptions {
            file: "fake.jpg".into(),
            ..opts.clone()
        },
        WhiteboardInsertImageOptions {
            part_id: Some("pt".into()),
            ..opts.clone()
        },
        WhiteboardInsertImageOptions {
            page_id: None,
            ..opts.clone()
        },
        WhiteboardInsertImageOptions {
            file: "../pic.png".into(),
            ..opts.clone()
        },
        WhiteboardInsertImageOptions {
            width: Some(30),
            ..opts.clone()
        },
    ] {
        assert!(!b.whiteboard().insert_image(o).await.ok);
    }
    assert_eq!(calls(&c).len(), 1);

    // 正式执行：上传 → diff → append → 读回
    let (url, got) = put_server().await;
    let written: Arc<Mutex<Option<Value>>> = Default::default();
    let w = written.clone();
    let ex = existing.clone();
    let (b, c) = bot_in(&dir, false, move |t, a| {
        Ok(match t {
            "get_doc_attachment_upload_info" => json!({ "result": {
                "uploadUrl": url, "resourceId": "res-1", "resourceUrl": "https://cdn/res-1" } }),
            "update_whiteboard_content" => {
                let nodes: Value = serde_json::from_str(a["nodes"].as_str().unwrap()).unwrap();
                let rid = nodes[0]["id"].as_str().unwrap().to_string();
                *w.lock().unwrap() = Some(nodes[0].clone());
                let mut id_map = serde_json::Map::new();
                id_map.insert(rid, json!("real-img"));
                json!({ "success": true, "nodeId": a["nodeId"], "mode": "append", "pageId": "p1",
                        "requestId": a["requestId"], "previousRevision": 3, "committedRevision": 4,
                        "createdNodeIds": ["real-img"], "idMap": id_map,
                        "deletedNodeCount": 0, "idempotentReplay": false, "message": "ok" })
            }
            _ => match w.lock().unwrap().clone() {
                Some(mut n) => {
                    n["id"] = json!("real-img");
                    standalone_page(4, json!([ex.clone(), n]))
                }
                None => standalone_page(3, json!([ex.clone()])),
            },
        })
    });
    let r = b.whiteboard().insert_image(opts.clone()).await;
    assert!(r.ok, "{r:?}");
    let d = r.data.unwrap();
    assert_eq!(d["uploaded"], true);
    assert_eq!(d["committed"], true);
    assert_eq!(d["verified"], true);
    assert_eq!(d["resourceId"], "res-1");
    assert_eq!(d["update"]["committedRevision"], 4);
    assert_eq!(
        d["update"]["receipt"]["idMap"].as_object().unwrap().len(),
        1
    );
    let size = std::fs::metadata(dir.join("pic.png")).unwrap().len();
    assert_eq!(
        *got.lock().unwrap(),
        vec![("image/png".to_string(), size as usize)]
    );
    let cs = calls(&c);
    let tools: Vec<&str> = cs.iter().map(|x| x.1.as_str()).collect();
    assert_eq!(
        tools,
        vec![
            "get_whiteboard_detail",
            "get_doc_attachment_upload_info",
            "get_whiteboard_detail",
            "update_whiteboard_content",
            "get_whiteboard_detail"
        ]
    );
    assert_eq!(cs[1].0, "doc");
    assert_eq!(
        cs[1].2,
        json!({ "nodeId": "wb1", "fileName": "pic.png", "fileSize": size, "mimeType": "image/png" })
    );
    let up = &cs[3].2;
    assert_eq!(up["expectedRevision"], 3);
    assert_eq!(up["mode"], "append");
    assert!(up["requestId"].as_str().unwrap().starts_with("wb-image-"));
    let node: Value = serde_json::from_str(up["nodes"].as_str().unwrap()).unwrap();
    assert_eq!(node[0]["type"], "image");
    assert_eq!(node[0]["width"], 20);
    assert_eq!(node[0]["x"], 100);
    assert_eq!(
        node[0]["resource"],
        json!({ "kind": "managed", "resourceId": "res-1", "url": "https://cdn/res-1" })
    );
    let receipt: Value =
        serde_json::from_str(&std::fs::read_to_string(d["receiptFile"].as_str().unwrap()).unwrap())
            .unwrap();
    assert_eq!(receipt["committed"], true);
    assert_eq!(receipt["verified"], true);
    assert_eq!(receipt["upload"]["resourceId"], "res-1");
    assert!(d["receiptFile"]
        .as_str()
        .unwrap()
        .contains("whiteboard-image-receipts"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn insert_image_stops_when_target_changes_after_upload() {
    let dir = temp_dir();
    image::RgbImage::new(8, 8).save(dir.join("a.png")).unwrap();
    let (url, _) = put_server().await;
    let reads = Arc::new(Mutex::new(0));
    let rc = reads.clone();
    let (b, c) = bot_in(&dir, false, move |t, _| {
        Ok(match t {
            "get_doc_attachment_upload_info" => json!({
                "uploadUrl": url, "resourceId": "res-2", "resourceUrl": "https://cdn/res-2" }),
            _ => {
                let mut n = rc.lock().unwrap();
                *n += 1;
                json!({ "success": true,
                    "resultJson": snapshot(json!([ { "id": format!("n{}", *n), "type": "text" } ])),
                    "resultSummary": summary(1) })
            }
        })
    });
    let r = b
        .whiteboard().insert_image(WhiteboardInsertImageOptions {
            node: "doc1".into(),
            part_id: Some("pt1".into()),
            file: "a.png".into(),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    let e = r.error.unwrap();
    assert!(
        e.contains("图片资源已上传") && e.contains("必须重新确认差异"),
        "{e}"
    );
    let d = r.data.unwrap();
    assert_eq!(d["uploaded"], true);
    assert_eq!(d["committed"], false);
    assert_eq!(calls(&c)[0].2, json!({ "nodeId": "doc1", "partId": "pt1" }));
    assert!(!calls(&c).iter().any(|x| x.1 == "update_whiteboard"));
    let _ = std::fs::remove_dir_all(&dir);
}
