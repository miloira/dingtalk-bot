//! `drive` 产品移植的离线测试：假 ToolCaller，断言实际发出的 product / tool / 参数，不访问钉钉。
//! 需要 HTTP 的步骤（PUT / GET 预签名地址）指向 `https://127.0.0.1:1`，只验证到 MCP 调用为止。
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::drive::*;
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

fn mk(
    dry_run: bool,
    cwd: Option<PathBuf>,
    respond: impl Fn(&str, &str, &Value) -> Result<Value, DtError> + Send + Sync + 'static,
) -> (DingTalkBot, Calls) {
    let calls: Calls = Default::default();
    let mut o = BotOptions {
        dry_run,
        ..Default::default()
    };
    if let Some(c) = cwd {
        o.cwd = c;
    }
    let b = DingTalkBot::with_caller(
        o,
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
    mk(false, None, respond)
}

fn ok_any(_: &str, _: &str, _: &Value) -> Result<Value, DtError> {
    Ok(json!({ "success": true, "result": { "ok": 1 } }))
}

fn all(c: &Calls) -> Vec<(String, String, Value)> {
    c.lock().unwrap().clone()
}

/// 第一个 product/tool 调用的参数。
fn arg(c: &Calls, p: &str, t: &str) -> Value {
    all(c)
        .into_iter()
        .find(|(a, b, _)| a == p && b == t)
        .unwrap_or_else(|| panic!("no call {p}/{t}: {:?}", all(c)))
        .2
}

fn only(c: &Calls) -> (String, String, Value) {
    let v = all(c);
    assert_eq!(v.len(), 1, "calls: {v:?}");
    v[0].clone()
}

fn tmpdir() -> PathBuf {
    let d = std::env::temp_dir().join(format!("drive-test-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/* ---------------- 叶子命令：透传 ---------------- */

#[tokio::test]
async fn simple_reads_send_dws_arguments() {
    let (b, c) = bot(ok_any);
    let cases: Vec<(ApiResult, &str, &str, Value)> = vec![
        (
            b.drive().list_spaces(Some(10), Some("mySpace"), Some("t"))
                .await,
            "drive",
            "list_spaces",
            json!({ "maxResults": 10, "spaceType": "mySpace", "nextToken": "t" }),
        ),
        (
            b.drive().get_stats("n").await,
            "drive",
            "get_node_stats",
            json!({ "nodeId": "n" }),
        ),
        (
            b.drive().get_quota(None, Some("s1")).await,
            "drive",
            "get_storage_quota",
            json!({ "spaceId": "s1" }),
        ),
        (
            b.drive().list_app_quotas(Some(5), Some("c"), Some("used-quota"), Some("asc"))
                .await,
            "drive",
            "list_storage_apps",
            json!({ "maxResults": 5, "nextToken": "c", "orderBy": "usedQuota", "order": "asc" }),
        ),
        (
            b.drive().get_permission_setting("n").await,
            "drive",
            "get_permission_setting",
            json!({ "nodeId": "n" }),
        ),
        (
            b.drive().get_permission_apply_info("n").await,
            "drive",
            "query_permission_apply_info",
            json!({ "nodeId": "n" }),
        ),
        (
            b.drive().list_permissions(
                "n",
                Some(20),
                Some("editor, reader"),
                Some("tok"),
                Some("w"),
            )
            .await,
            "doc",
            "list_permission",
            json!({ "nodeId": "n", "pageSize": 20, "nextToken": "tok", "filterRoleIds": ["EDITOR", "READER"], "workspaceId": "w" }),
        ),
        (
            b.drive().get_publish("f").await,
            "drive",
            "get_file_publish_status",
            json!({ "fileId": "f" }),
        ),
        (
            b.drive().list_recycle_bin(Some("s"), Some(30), Some("c")).await,
            "drive",
            "list_recycle_items",
            json!({ "spaceId": "s", "maxResults": 30, "nextCursor": "c" }),
        ),
        (
            b.drive().list_recent(DriveRecentOptions {
                operate_type: vec![1],
                creator_type: Some(0),
                file_types: vec![2],
                org_ids: vec![9],
                limit: Some(5),
                cursor: Some("x".into()),
            })
            .await,
            "doc",
            "get_recent_list",
            json!({ "fileTypes": [2], "operateTypes": [1], "creatorType": 0, "resourceOrgIds": [9], "maxResults": 5, "nextToken": "x" }),
        ),
        (
            b.drive().list_stars(DriveStarListOptions {
                limit: Some(3),
                cursor: Some("c".into()),
                order_by: Some("createTime".into()),
                sort: Some("asc".into()),
                resource_types: vec!["DENTRY".into()],
                content_types: vec!["doc".into()],
            })
            .await,
            "drive",
            "get_star_list",
            json!({ "limit": 3, "cursor": "c", "orderBy": "createTime", "sortType": "asc", "supportResourceTypes": ["DENTRY"], "contentTypes": ["doc"] }),
        ),
        (
            b.drive().get_cover("n").await,
            "drive",
            "get_cover",
            json!({ "nodeId": "n" }),
        ),
        (
            b.drive().get_upload_info("a.pdf", 12, Some("s"), Some("application/pdf"), Some("dx"))
                .await,
            "drive",
            "get_upload_info",
            json!({ "fileName": "a.pdf", "fileSize": 12, "spaceId": "s", "mimeType": "application/pdf", "parentId": "dx" }),
        ),
    ];
    let sent = all(&c);
    assert_eq!(sent.len(), cases.len());
    for (i, (r, p, t, a)) in cases.into_iter().enumerate() {
        assert!(r.ok, "{t}: {r:?}");
        assert_eq!((sent[i].0.as_str(), sent[i].1.as_str()), (p, t));
        assert_eq!(sent[i].2, a, "{t}");
    }
}

#[tokio::test]
async fn simple_writes_send_dws_arguments_and_respect_dry_run() {
    let (b, c) = bot(ok_any);
    let cases: Vec<(ApiResult, &str, &str, Value)> = vec![
        (
            b.drive().make_dir("资料", Some("s"), Some("dx")).await,
            "drive",
            "create_folder",
            json!({ "name": "资料", "spaceId": "s", "parentId": "dx" }),
        ),
        (
            b.drive().commit_upload("a.pdf", 3, "u1", None, None).await,
            "drive",
            "commit_upload",
            json!({ "fileName": "a.pdf", "fileSize": 3, "uploadId": "u1" }),
        ),
        (
            b.drive().delete_file("n").await,
            "doc",
            "delete_document",
            json!({ "nodeId": "n" }),
        ),
        (
            b.drive().create_shortcut_atomic("n", Some("fx"), Some("w")).await,
            "drive",
            "create_shortcut",
            json!({ "nodeId": "n", "targetFolderId": "fx", "workspaceId": "w" }),
        ),
        (
            b.drive().add_permission(DrivePermissionOptions {
                node: "n".into(),
                users: Some("u1, u2".into()),
                role: Some("editor".into()),
                ..Default::default()
            })
            .await,
            "doc",
            "add_permission",
            json!({ "nodeId": "n", "roleId": "EDITOR", "userIds": ["u1", "u2"] }),
        ),
        (
            b.drive().update_permission(DrivePermissionOptions {
                node: "n".into(),
                members: Some(
                    r#"[{"type":"USER","id":"u","corpId":"c","roleId":"reader"}]"#.into(),
                ),
                notify: Some(true),
                workspace: Some("w".into()),
                ..Default::default()
            })
            .await,
            "doc",
            "update_permission",
            json!({ "nodeId": "n", "members": [{ "type": "USER", "id": "u", "corpId": "c", "roleId": "READER" }], "notify": true, "workspaceId": "w" }),
        ),
        (
            b.drive().remove_permission(DrivePermissionOptions {
                node: "n".into(),
                users: Some("u1".into()),
                ..Default::default()
            })
            .await,
            "doc",
            "remove_permission",
            json!({ "nodeId": "n", "userIds": ["u1"] }),
        ),
        (
            b.drive().transfer_owner(Some("n"), None, "u9", Some("EDITOR"), Some(false))
                .await,
            "doc",
            "transfer_owner",
            json!({ "newOwnerId": "u9", "nodeId": "n", "reserveOldOwnerRole": "EDITOR", "recursiveChange": false }),
        ),
        (
            b.drive().apply_permission("n", "reader", "a,b", Some("DEFAULT"), Some("看一下"))
                .await,
            "drive",
            "apply_permission",
            json!({ "nodeId": "n", "roleId": "READER", "receivers": ["a", "b"], "notifyMode": "DEFAULT", "reason": "看一下" }),
        ),
        (
            b.drive().restore_from_recycle_bin("r1").await,
            "drive",
            "restore_recycle_item",
            json!({ "recycleItemId": "r1" }),
        ),
        (
            b.drive().create_folder_atomic("F", Some("p"), Some("w")).await,
            "doc",
            "create_folder",
            json!({ "name": "F", "folderId": "p", "workspaceId": "w" }),
        ),
        (
            b.drive().set_publish("f", Some("READER"), Some(""), Some(7))
                .await,
            "drive",
            "set_file_publish",
            json!({ "fileId": "f", "published": true, "publishPermission": "READER", "requirePassword": false, "expireDays": 7 }),
        ),
        (
            b.drive().unset_publish("f").await,
            "drive",
            "set_file_publish",
            json!({ "fileId": "f", "published": false }),
        ),
        (
            b.drive().add_star("n").await,
            "drive",
            "mark_star",
            json!({ "nodeId": "n" }),
        ),
        (
            b.drive().remove_star("n").await,
            "drive",
            "unmark_star",
            json!({ "nodeId": "n" }),
        ),
        (
            b.drive().revert_version_atomic("n", 3).await,
            "drive",
            "revert_file_version",
            json!({ "nodeId": "n", "version": 3 }),
        ),
        (
            b.drive().set_share_scope(DriveShareScopeOptions {
                node: "n".into(),
                visibility: "PUBLIC".into(),
                role: Some("READER".into()),
                password: Some("ab12".into()),
                expire_days: Some(0),
                ..Default::default()
            })
            .await,
            "drive",
            "set_share_scope",
            json!({ "nodeId": "n", "targetVisibility": "PUBLIC", "defaultRole": "READER", "requirePassword": true, "password": "ab12", "expireDays": 0 }),
        ),
    ];
    let sent = all(&c);
    assert_eq!(sent.len(), cases.len(), "{sent:?}");
    for (i, (r, p, t, a)) in cases.into_iter().enumerate() {
        assert!(r.ok, "{t}: {r:?}");
        assert_eq!((sent[i].0.as_str(), sent[i].1.as_str()), (p, t));
        assert_eq!(sent[i].2, a, "{t}");
    }

    // dry_run：不调用，密码打码
    let (b, c) = mk(true, None, ok_any);
    let r = b
        .drive().set_share_scope(DriveShareScopeOptions {
            node: "n".into(),
            visibility: "PUBLIC".into(),
            password: Some("ab12".into()),
            ..Default::default()
        })
        .await;
    assert!(r.dry_run && r.ok);
    assert_eq!(r.arguments.unwrap()["password"], "***");
    assert!(all(&c).is_empty());
}

#[tokio::test]
async fn leaf_validation_matches_dws() {
    let (b, c) = bot(ok_any);
    assert!(
        !b.drive().make_dir("x", None, Some("12345")).await.ok,
        "纯数字 folder 是 dentryId"
    );
    assert!(!b.drive().get_quota(Some("a"), Some("s")).await.ok);
    assert!(!b.drive().list_app_quotas(Some(99), None, None, None).await.ok);
    assert!(!b.drive().list_app_quotas(None, None, Some("bad"), None).await.ok);
    assert!(
        !b.drive().list_permissions("n", Some(51), None, None, None)
            .await
            .ok
    );
    let both = DrivePermissionOptions {
        node: "n".into(),
        users: Some("u".into()),
        members: Some("[]".into()),
        ..Default::default()
    };
    assert!(!b.drive().add_permission(both).await.ok);
    let no_role = DrivePermissionOptions {
        node: "n".into(),
        users: Some("u".into()),
        ..Default::default()
    };
    assert!(!b.drive().add_permission(no_role).await.ok);
    let priv_role = DriveShareScopeOptions {
        node: "n".into(),
        visibility: "PRIVATE".into(),
        role: Some("READER".into()),
        ..Default::default()
    };
    assert!(b
        .drive().set_share_scope(priv_role)
        .await
        .error
        .unwrap()
        .contains("PRIVATE"));
    let bad_pwd = DriveShareScopeOptions {
        node: "n".into(),
        visibility: "PUBLIC".into(),
        password: Some("abc".into()),
        ..Default::default()
    };
    assert!(!b.drive().set_share_scope(bad_pwd).await.ok);
    let org_pwd = DriveShareScopeOptions {
        node: "n".into(),
        visibility: "ORGANIZATION".into(),
        expire_days: Some(1),
        ..Default::default()
    };
    assert!(!b.drive().set_share_scope(org_pwd).await.ok);
    assert!(
        !b.drive().transfer_owner(Some("n"), Some("w"), "u", None, None)
            .await
            .ok
    );
    assert!(!b.drive().revert_version_atomic("n", 0).await.ok);
    assert!(!b.drive().get_task("zip", "1").await.ok);
    assert!(all(&c).is_empty(), "校验失败不应发请求: {:?}", all(&c));
}

#[tokio::test]
async fn list_routes_and_modes() {
    let (b, c) = bot(|p, t, _| {
        Ok(match (p, t) {
            ("drive", "list_files") => json!({ "result": { "items": [
                { "name": "日报.docx", "fileId": "f1", "type": "FILE", "modifiedTime": 200 },
                { "name": "周报.pdf", "fileId": "f2", "type": "FILE", "modifiedTime": 300 },
                { "name": "sub", "fileId": "d1", "type": "FOLDER", "modifiedTime": 100 }
            ] } }),
            _ => json!({ "success": true }),
        })
    });
    // 默认：钉盘单页，limit 封顶 50
    let r = b
        .drive().list_files(DriveListOptions {
            limit: Some(99),
            folder: Some("dx".into()),
            order_by: Some("name".into()),
            thumbnail: true,
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    assert_eq!(
        only(&c).2,
        json!({ "maxResults": 50, "parentId": "dx", "orderBy": "name", "withThumbnail": true })
    );
    c.lock().unwrap().clear();
    // pattern 页内过滤
    let r = b
        .drive().list_files(DriveListOptions {
            pattern: Some("日报".into()),
            ..Default::default()
        })
        .await;
    assert_eq!(
        r.data.unwrap()["result"]["items"].as_array().unwrap().len(),
        1
    );
    c.lock().unwrap().clear();
    // workspace → doc/list_nodes
    b.drive().list_files(DriveListOptions {
        workspace: Some("w".into()),
        folder: Some("fd".into()),
        limit: Some(10),
        cursor: Some("c".into()),
        ..Default::default()
    })
    .await;
    assert_eq!(
        only(&c),
        (
            "doc".into(),
            "list_nodes".into(),
            json!({ "workspaceId": "w", "folderId": "fd", "pageSize": 10, "pageToken": "c" })
        )
    );
    c.lock().unwrap().clear();
    // versions
    b.drive().list_files(DriveListOptions {
        versions: true,
        node: Some("n".into()),
        limit: Some(5),
        ..Default::default()
    })
    .await;
    assert_eq!(
        only(&c),
        (
            "drive".into(),
            "list_file_versions".into(),
            json!({ "nodeId": "n", "maxResults": 5 })
        )
    );
    c.lock().unwrap().clear();
    // latest：倒序扫描，只要文件
    let r = b
        .drive().list_files(DriveListOptions {
            latest: Some(1),
            ..Default::default()
        })
        .await;
    assert_eq!(
        only(&c).2,
        json!({ "maxResults": 50, "orderBy": "modifyTime", "order": "desc" })
    );
    assert_eq!(r.data.unwrap()["items"][0]["fileId"], "f1");
    c.lock().unwrap().clear();
    // depth=2：BFS 进入子目录，按 rel_path 排序
    let r = b
        .drive().list_files(DriveListOptions {
            depth: Some(2),
            ..Default::default()
        })
        .await;
    let calls = all(&c);
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].2, json!({ "maxResults": 50, "parentId": "d1" }));
    let d = r.data.unwrap();
    assert_eq!(d["maxDepth"], 2);
    assert_eq!(d["truncated"], false);
    assert!(d["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["rel_path"] == "sub/日报.docx"));
    c.lock().unwrap().clear();
    // type 过滤：全量扫描，单层时去掉装饰字段
    let r = b
        .drive().list_files(DriveListOptions {
            node_type: Some("folder".into()),
            ..Default::default()
        })
        .await;
    let items = r.data.unwrap()["items"].clone();
    assert_eq!(items.as_array().unwrap().len(), 1);
    assert!(items[0].get("rel_path").is_none());
    // 互斥
    assert!(
        !b.drive().list_files(DriveListOptions {
            latest: Some(3),
            limit: Some(1),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(
        !b.drive().list_files(DriveListOptions {
            depth: Some(6),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(
        !b.drive().list_files(DriveListOptions {
            node_type: Some("file".into()),
            cursor: Some("c".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(
        !b.drive().list_files(DriveListOptions {
            workspace: Some("w".into()),
            pattern: Some("x".into()),
            ..Default::default()
        })
        .await
        .ok
    );
}

#[tokio::test]
async fn info_merges_doc_metadata() {
    let (b, c) = bot(|p, _, _| {
        Ok(if p == "drive" {
            json!({ "success": true, "result": { "fileId": "f", "extension": "adoc", "fileSize": 9, "path": "/a" } })
        } else {
            json!({ "success": true, "result": { "nodeId": "f", "name": "真实名" } })
        })
    });
    let r = b.drive().get_file_info("f", Some("s")).await;
    assert_eq!(
        arg(&c, "drive", "get_file_info"),
        json!({ "fileId": "f", "spaceId": "s" })
    );
    assert_eq!(
        arg(&c, "doc", "get_document_info"),
        json!({ "nodeId": "f" })
    );
    let d = r.data.unwrap();
    assert_eq!(d["result"]["name"], "真实名");
    assert_eq!(d["result"]["fileSize"], 9);
}

#[tokio::test]
async fn search_aggregates_and_routes() {
    let (b, c) = bot(|p, _, _| Ok(json!({ "from": p })));
    let r = b
        .drive().search_files(DriveSearchOptions {
            query: "合同".into(),
            extensions: vec!["pdf".into()],
            created_from: Some(0),
            limit: Some(5),
            ..Default::default()
        })
        .await;
    assert_eq!(
        arg(&c, "drive", "search_files"),
        json!({ "keyword": "合同", "extensions": ["pdf"], "pageSize": 5 })
    );
    assert_eq!(
        arg(&c, "doc", "search_documents"),
        json!({ "keyword": "合同", "pageSize": 5 })
    );
    let d = r.data.unwrap();
    assert_eq!(d["drive_results"]["from"], "drive");
    assert_eq!(d["doc_results"]["from"], "doc");
    c.lock().unwrap().clear();
    b.drive().search_files(DriveSearchOptions {
        query: "q".into(),
        target: Some("file".into()),
        cursor: Some("p2".into()),
        ..Default::default()
    })
    .await;
    assert_eq!(
        only(&c).2,
        json!({ "keyword": "q", "searchTarget": "file", "pageToken": "p2" })
    );
    assert!(
        !b.drive().search_files(DriveSearchOptions {
            query: "q".into(),
            cursor: Some("p".into()),
            ..Default::default()
        })
        .await
        .ok
    );
}

#[tokio::test]
async fn copy_move_poll_async_task() {
    let (b, c) = bot(|_, t, _| {
        Ok(match t {
            "copy_document" | "move_document" => {
                json!({ "success": true, "result": { "taskId": "t1" } })
            }
            "query_task" => json!({ "result": { "status": "done", "resultName": "x" } }),
            _ => json!({}),
        })
    });
    let r = b.drive().copy_file("n", Some("fx"), None, Some(1)).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        arg(&c, "doc", "copy_document"),
        json!({ "nodeId": "n", "targetFolderId": "fx" })
    );
    assert_eq!(
        arg(&c, "drive", "query_task"),
        json!({ "taskId": "t1", "taskType": "copy" })
    );
    assert_eq!(
        r.data.unwrap(),
        json!({ "id": "t1", "type": "copy", "status": "SUCCESS", "resultName": "x" })
    );
    c.lock().unwrap().clear();
    let r = b.drive().move_file("n", None, Some("w"), Some(1)).await;
    assert!(r.ok);
    assert_eq!(
        arg(&c, "doc", "move_document"),
        json!({ "nodeId": "n", "workspaceId": "w" })
    );
    assert_eq!(arg(&c, "drive", "query_task")["taskType"], "move");
    // 部分失败
    let (b, _) = bot(|_, t, _| {
        Ok(if t == "query_task" {
            json!({ "status": "PARTIAL_FAILED" })
        } else {
            json!({ "taskId": "t2" })
        })
    });
    let r = b.drive().copy_file("n", None, None, Some(1)).await;
    assert!(!r.ok);
    assert_eq!(r.data.unwrap()["status"], "PARTIAL_FAILED");
}

#[tokio::test]
async fn rename_strips_current_extension() {
    let (b, c) = bot(|_, t, _| {
        Ok(if t == "get_file_info" {
            json!({ "result": { "type": "file", "extension": "pdf" } })
        } else {
            json!({ "success": true })
        })
    });
    let r = b.drive().rename_file("n", "报告.PDF").await;
    assert!(r.ok);
    assert_eq!(arg(&c, "drive", "get_file_info"), json!({ "fileId": "n" }));
    assert_eq!(
        arg(&c, "doc", "rename_document"),
        json!({ "nodeId": "n", "newName": "报告" })
    );
}

#[tokio::test]
async fn task_and_export_flows() {
    let (b, c) = bot(|_, t, _| {
        Ok(match t {
            "query_task" => {
                json!({ "result": { "status": "SUCCESS", "resultUrl": "https://127.0.0.1:1/x.docx" } })
            }
            "submit_export_job" => json!({ "result": { "jobId": "j1" } }),
            "get_document_info" => json!({ "result": { "extension": "axls" } }),
            _ => json!({}),
        })
    });
    let r = b.drive().get_task("import", "9").await;
    assert_eq!(
        only(&c),
        (
            "drive".into(),
            "query_task".into(),
            json!({ "taskId": "9", "taskType": "import" })
        )
    );
    assert_eq!(r.data.unwrap()["status"], "SUCCESS");
    c.lock().unwrap().clear();
    let r = b.drive().get_export("j9").await;
    assert_eq!(only(&c).2, json!({ "taskId": "j9", "taskType": "export" }));
    assert!(r.ok);
    c.lock().unwrap().clear();
    // 自动推断格式 + 轮询 + 无 output 只返回地址
    let r = b
        .drive().export_file(DriveExportOptions {
            node: "n".into(),
            poll_interval_ms: Some(1),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        arg(&c, "doc", "submit_export_job"),
        json!({ "nodeId": "n", "exportFormat": "xlsx" })
    );
    assert_eq!(
        r.data.unwrap(),
        json!({ "success": true, "taskId": "j1", "downloadUrl": "https://127.0.0.1:1/x.docx" })
    );
    c.lock().unwrap().clear();
    let r = b
        .drive().export_file(DriveExportOptions {
            node: "n".into(),
            export_format: Some("md".into()),
            async_mode: true,
            ..Default::default()
        })
        .await;
    assert_eq!(
        only(&c).2,
        json!({ "nodeId": "n", "exportFormat": "markdown" })
    );
    assert_eq!(r.data.unwrap()["status"], "PENDING");
    assert!(
        !b.drive().export_file(DriveExportOptions {
            node: "n".into(),
            export_format: Some("zip".into()),
            ..Default::default()
        })
        .await
        .ok
    );
}

#[tokio::test]
async fn download_and_upload_stop_after_mcp_when_http_unreachable() {
    let dir = tmpdir();
    std::fs::write(dir.join("a.txt"), b"abc").unwrap();
    let (b, c) = mk(false, Some(dir.clone()), |_, t, _| {
        Ok(match t {
            "download_file" | "download_file_version" => {
                json!({ "result": { "downloadUrl": "https://127.0.0.1:1/a.bin", "fileName": "a.bin", "fileSize": 3, "version": 2 } })
            }
            "get_upload_info" => {
                json!({ "result": { "uploadId": "u1", "resourceUrl": "https://127.0.0.1:1/put" } })
            }
            "get_file_upload_info" => {
                json!({ "result": { "uploadKey": "k", "resourceUrl": "https://127.0.0.1:1/put" } })
            }
            _ => json!({}),
        })
    });
    // url_only：只返回地址
    let r = b
        .drive().download_file(DriveDownloadOptions {
            node: "n".into(),
            space_id: Some("s".into()),
            url_only: true,
            ..Default::default()
        })
        .await;
    assert_eq!(
        only(&c),
        (
            "drive".into(),
            "download_file".into(),
            json!({ "fileId": "n", "spaceId": "s" })
        )
    );
    let d = r.data.unwrap();
    assert_eq!(
        (
            d["downloadUrl"].as_str(),
            d["version"].as_i64(),
            d["fileSize"].as_i64()
        ),
        (Some("https://127.0.0.1:1/a.bin"), Some(2), Some(3))
    );
    c.lock().unwrap().clear();
    let r = b
        .drive().download_version_atomic(DriveDownloadOptions {
            node: "n".into(),
            version: Some(4),
            output: Some("out/".into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(
        arg(&c, "drive", "download_file_version"),
        json!({ "nodeId": "n", "version": 4 })
    );
    c.lock().unwrap().clear();
    let r = b.drive().download_file_strict("n", None, "x.bin").await;
    assert!(!r.ok);
    assert_eq!(arg(&c, "drive", "download_file"), json!({ "fileId": "n" }));
    c.lock().unwrap().clear();
    assert!(
        !b.drive().download_file_strict("n", None, "../x").await.ok,
        "不能离开工作目录"
    );
    assert!(
        !b.drive().download_file(DriveDownloadOptions {
            node: "n".into(),
            version: Some(0),
            ..Default::default()
        })
        .await
        .ok
    );
    // 上传：凭证调用参数正确，PUT 失败后不提交
    c.lock().unwrap().clear();
    let r = b
        .drive().upload_file(DriveUploadOptions {
            file: "a.txt".into(),
            folder: Some("dx".into()),
            mime_type: Some("text/plain".into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(
        only(&c),
        (
            "drive".into(),
            "get_upload_info".into(),
            json!({ "fileName": "a.txt", "fileSize": 3, "mimeType": "text/plain", "parentId": "dx" })
        )
    );
    c.lock().unwrap().clear();
    let r = b
        .drive().upload_file(DriveUploadOptions {
            file: "a.txt".into(),
            workspace: Some("w".into()),
            node: Some("old".into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(
        only(&c),
        (
            "doc".into(),
            "get_file_upload_info".into(),
            json!({ "fileSize": 3, "name": "a.txt", "workspaceId": "w", "overwriteNodeId": "old" })
        )
    );
    c.lock().unwrap().clear();
    let r = b
        .drive().upload_file_verified(DriveUploadStrictOptions {
            file: "a.txt".into(),
            node: Some("old".into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(
        only(&c).2,
        json!({ "fileName": "a.txt", "fileSize": 3, "overwriteFileId": "old" })
    );
    // 路径安全
    assert!(
        !b.drive().upload_file(DriveUploadOptions {
            file: "../a.txt".into(),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(
        !b.drive().upload_file_verified(DriveUploadStrictOptions {
            file: "a.txt".into(),
            workspace: Some("w".into()),
            mime_type: Some("x".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    // dry_run：不访问网络
    let (b, c) = mk(true, Some(dir.clone()), ok_any);
    let r = b
        .drive().upload_file_verified(DriveUploadStrictOptions {
            file: "a.txt".into(),
            space_id: Some("s".into()),
            ..Default::default()
        })
        .await;
    assert!(r.dry_run);
    assert_eq!(r.data.unwrap()["sizeBytes"], 3);
    let r = b
        .drive().upload_file(DriveUploadOptions {
            file: "a.txt".into(),
            ..Default::default()
        })
        .await;
    assert!(r.dry_run);
    assert!(all(&c).is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

/* ---------------- 评论 ---------------- */

#[tokio::test]
async fn comment_commands() {
    let (b, c) = bot(|_, t, _| {
        Ok(match t {
            "list_file_comments" => {
                json!({ "result": { "fileId": "f", "total": 2, "hasMore": false, "items": [
                { "commentId": "c1", "content": "hi", "creatorId": "u", "anchor": { "scope": "whole" } },
                { "commentId": "c2", "anchor": { "scope": "partial" } }
            ] } })
            }
            "create_file_comment" => {
                json!({ "result": { "fileId": "f", "comment": { "commentId": "c3", "content": "x", "anchor": {} } } })
            }
            "list_replies" => {
                json!({ "result": { "scope": "DIRECT", "complete": false, "nextPageToken": "p2", "scannedCount": 3, "stopReason": "PAGE_SIZE",
                "replyList": [{ "commentKey": "r1", "replyToCommentKey": "k", "isEmoji": false, "content": "ok" }] } })
            }
            _ => json!({ "success": true, "commentKey": "k1" }),
        })
    });
    let r = b
        .drive().list_comments(DriveCommentListOptions {
            node: "f".into(),
            scope: Some("whole".into()),
            ..Default::default()
        })
        .await;
    assert_eq!(
        only(&c),
        (
            "doc-comment".into(),
            "list_file_comments".into(),
            json!({ "fileId": "f", "maxResults": 200 })
        )
    );
    let d = r.data.unwrap();
    assert_eq!(
        (d["count"].as_i64(), d["complete"].as_bool()),
        (Some(1), Some(true))
    );
    assert_eq!(d["comments"][0]["creator"]["userId"], "u");
    c.lock().unwrap().clear();
    let r = b.drive().create_comment("123", Some("s"), "内容").await;
    assert_eq!(
        only(&c).2,
        json!({ "fileId": "123", "content": "内容", "spaceId": "s" })
    );
    assert_eq!(r.data.unwrap()["commentId"], "c3");
    assert!(
        !b.drive().create_comment("123", None, "x").await.ok,
        "数字 dentry ID 需要 space_id"
    );
    c.lock().unwrap().clear();

    let cases: Vec<(ApiResult, &str, Value)> = vec![
        (
            b.drive().list_comments_v2("f", Some(20), Some("t"), Some("unresolved"))
                .await,
            "list_comments",
            json!({ "nodeId": "f", "pageSize": 20, "nextToken": "t", "resolveStatus": "unresolved", "commentType": "global" }),
        ),
        (
            b.drive().create_comment_v2("f", "c").await,
            "create_comment",
            json!({ "nodeId": "f", "content": "c" }),
        ),
        (
            b.drive().reply_comment("f", "k", "re").await,
            "reply_comment",
            json!({ "nodeId": "f", "replyCommentKey": "k", "content": "re", "emoji": false }),
        ),
        (
            b.drive().update_comment("f", "k", "new").await,
            "update_comment",
            json!({ "nodeId": "f", "commentKey": "k", "content": "new" }),
        ),
        (
            b.drive().delete_comment("f", "k").await,
            "delete_comment",
            json!({ "nodeId": "f", "commentKey": "k" }),
        ),
        (
            b.drive().batch_get_comments("f", &["k1".into(), " k2 ".into()])
                .await,
            "batch_query_comments",
            json!({ "nodeId": "f", "comments": [{ "topicId": "global", "commentKey": "k1" }, { "topicId": "global", "commentKey": "k2" }] }),
        ),
        (
            b.drive().resolve_comment("f", "k").await,
            "resolve_comment",
            json!({ "nodeId": "f", "commentKey": "k" }),
        ),
        (
            b.drive().restore_comment("f", "k").await,
            "restore_comment",
            json!({ "nodeId": "f", "commentKey": "k" }),
        ),
        (
            b.drive().react_comment("f", "k", "鼓掌").await,
            "reply_comment",
            json!({ "nodeId": "f", "replyCommentKey": "k", "content": "鼓掌", "emoji": true }),
        ),
        (
            b.drive().list_comment_replies("f", "k", Some(5), None).await,
            "list_replies",
            json!({ "nodeId": "f", "commentKey": "k", "pageSize": 5, "topicId": "global" }),
        ),
    ];
    let sent = all(&c);
    assert_eq!(sent.len(), cases.len());
    for (i, (r, t, a)) in cases.into_iter().enumerate() {
        assert!(r.ok, "{t}: {r:?}");
        assert_eq!((sent[i].0.as_str(), sent[i].1.as_str()), ("doc-comment", t));
        assert_eq!(sent[i].2, a, "{t}");
    }
    c.lock().unwrap().clear();
    let r = b.drive().list_comment_replies("f", "k", None, None).await;
    let d = r.data.unwrap();
    assert_eq!(
        (d["scope"].as_str(), d["nextToken"].as_str()),
        (Some("DIRECT"), Some("p2"))
    );
    assert!(!b.drive().react_comment("f", "k", "😄").await.ok);
    assert!(!b.drive().list_comments_v2("f", Some(51), None, None).await.ok);
    assert!(
        !b.drive().list_comments(DriveCommentListOptions {
            node: "f".into(),
            all: true,
            cursor: Some("1".into()),
            ..Default::default()
        })
        .await
        .ok
    );
}

/* ---------------- 快捷命令 ---------------- */

fn info_for(id: &Value) -> Value {
    json!({ "success": true, "result": { "fileId": id, "name": "资料", "extension": "pdf", "fileSize": 3, "type": "file" } })
}

#[tokio::test]
async fn strict_lists_paginate_and_project() {
    let (b, c) = bot(|_, t, a| {
        Ok(match t {
            "list_files" if a.get("nextToken").is_none() => {
                json!({ "result": { "items": [{ "fileId": "f1", "name": "a", "x": 1 }], "hasMore": true, "nextToken": "p2" } })
            }
            "list_files" => {
                json!({ "result": { "items": [{ "fileId": "f2", "name": "b" }], "hasMore": false } })
            }
            "search_files" => {
                json!({ "result": { "files": [{ "dentryUuid": "d", "fileName": "f", "creatorUserId": "u" }], "hasMore": false } })
            }
            "get_recent_list" => {
                json!({ "result": { "recentItems": [{ "nodeId": "n", "name": "r", "docUrl": "u" }], "nextCursor": "c2", "hasMore": true } })
            }
            "search_documents" => {
                json!({ "result": { "documents": [{ "docId": "d1", "title": "t" }], "hasMore": false } })
            }
            _ => json!({}),
        })
    });
    let r = b
        .drive().list_files_strict(DriveListStrictOptions {
            page_all: true,
            folder: Some("dx".into()),
            ..Default::default()
        })
        .await;
    let calls = all(&c);
    assert_eq!(calls[0].2, json!({ "parentId": "dx", "maxResults": 20 }));
    assert_eq!(
        calls[1].2,
        json!({ "parentId": "dx", "maxResults": 20, "nextToken": "p2" })
    );
    let d = r.data.unwrap();
    assert_eq!(
        d["files"],
        json!([{ "name": "a", "nodeId": "f1" }, { "name": "b", "nodeId": "f2" }])
    );
    assert_eq!(
        (d["count"].as_i64(), d["hasMore"].as_bool()),
        (Some(2), Some(false))
    );
    c.lock().unwrap().clear();
    let r = b
        .drive().search_files_strict(DriveSearchStrictOptions {
            query: "q".into(),
            target: Some("file".into()),
            modified_from: Some(5),
            ..Default::default()
        })
        .await;
    assert_eq!(
        only(&c).2,
        json!({ "keyword": "q", "searchTarget": "file", "modifiedTimeFrom": 5, "pageSize": 10 })
    );
    assert_eq!(
        r.data.unwrap()["files"][0],
        json!({ "name": "f", "nodeId": "d", "creatorId": "u" })
    );
    c.lock().unwrap().clear();
    let r = b
        .drive().list_recent_strict(DriveRecentStrictOptions {
            operate_type: Some(1),
            ..Default::default()
        })
        .await;
    assert_eq!(
        only(&c),
        (
            "doc".into(),
            "get_recent_list".into(),
            json!({ "operateTypes": [1], "maxResults": 20 })
        )
    );
    assert_eq!(r.data.unwrap()["nextCursor"], "c2");
    c.lock().unwrap().clear();
    let r = b.drive().search_docs("季度", Some(3)).await;
    assert_eq!(
        only(&c),
        (
            "doc".into(),
            "search_documents".into(),
            json!({ "keyword": "季度", "pageSize": 3 })
        )
    );
    assert_eq!(
        r.data.unwrap()["docs"][0],
        json!({ "name": "t", "nodeId": "d1" })
    );
    assert!(
        !b.drive().list_files_strict(DriveListStrictOptions {
            max_pages: Some(3),
            ..Default::default()
        })
        .await
        .ok
    );
    // 缺字段不是空结果
    let (b, _) = bot(|_, _, _| Ok(json!({ "result": {} })));
    let r = b.drive().list_files_strict(DriveListStrictOptions::default()).await;
    assert!(!r.ok);
    assert_eq!(
        r.error_code.as_deref(),
        Some("drive_pagination_invalid_page")
    );
}

#[tokio::test]
async fn strict_objects_and_inspect() {
    let (b, c) = bot(|_, t, a| {
        Ok(match t {
            "get_file_info" => info_for(&a["fileId"]),
            "get_node_stats" => json!({ "result": { "viewCount": 3 } }),
            "get_file_publish_status" => json!({ "result": { "published": false } }),
            "get_cover" => json!({ "success": false, "message": "无封面" }),
            _ => json!({}),
        })
    });
    let r = b.drive().get_file_info_strict("f", Some("s")).await;
    assert_eq!(only(&c).2, json!({ "fileId": "f", "spaceId": "s" }));
    assert_eq!(r.data.unwrap()["name"], "资料");
    c.lock().unwrap().clear();
    assert!(b.drive().get_stats_strict("n").await.ok);
    assert!(!b.drive().get_cover_strict("n").await.ok);
    assert!(b.drive().get_publish_strict("f").await.ok);
    let calls = all(&c);
    assert_eq!(
        calls[0],
        (
            "drive".into(),
            "get_node_stats".into(),
            json!({ "nodeId": "n" })
        )
    );
    assert_eq!(
        calls[1],
        ("drive".into(), "get_cover".into(), json!({ "nodeId": "n" }))
    );
    assert_eq!(
        calls[2],
        (
            "drive".into(),
            "get_file_publish_status".into(),
            json!({ "fileId": "f" })
        )
    );
    c.lock().unwrap().clear();
    let r = b
        .drive().inspect_node(DriveInspectOptions {
            node: "f".into(),
            include_stats: true,
            include_cover: true,
            ..Default::default()
        })
        .await;
    assert!(!r.ok, "封面失败 → partial");
    let d = r.data.unwrap();
    assert_eq!(d["status"], "partial_success");
    assert_eq!(d["data"]["stats"]["viewCount"], 3);
    assert_eq!(all(&c).len(), 3);
}

#[tokio::test]
async fn verified_writes_read_back() {
    let (b, c) = bot(|p, t, a| {
        Ok(match (p, t) {
            ("drive", "create_folder") => json!({ "success": true, "result": { "fileId": "nf" } }),
            ("drive", "get_file_info") => {
                json!({ "success": true, "result": { "fileId": a["fileId"], "name": "项目资料", "type": "folder" } })
            }
            ("drive", "create_shortcut") => json!({ "success": true, "fileId": "sc" }),
            ("doc", "get_document_info") => {
                json!({ "result": { "nodeId": a["nodeId"], "extension": "adoc", "folderId": "fx", "workspaceId": "w" } })
            }
            ("doc", "copy_document") => json!({ "success": true, "result": { "nodeId": "copy1" } }),
            ("doc", "move_document") | ("doc", "delete_document") => json!({ "success": true }),
            ("drive", "mark_star") | ("drive", "unmark_star") => json!({ "success": true }),
            _ => json!({}),
        })
    });
    let r = b.drive().create_folder("项目资料", None, Some("px")).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        arg(&c, "drive", "create_folder"),
        json!({ "name": "项目资料", "parentId": "px" })
    );
    assert_eq!(r.data.unwrap()["nodeId"], "nf");
    c.lock().unwrap().clear();
    let r = b.drive().create_shortcut("n", Some("fx"), None).await;
    assert!(r.ok);
    assert_eq!(
        arg(&c, "drive", "create_shortcut"),
        json!({ "nodeId": "n", "targetFolderId": "fx" })
    );
    assert_eq!(arg(&c, "drive", "get_file_info"), json!({ "fileId": "sc" }));
    c.lock().unwrap().clear();
    let r = b.drive().copy_file_verified("src", Some("fx"), None).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        arg(&c, "doc", "copy_document"),
        json!({ "nodeId": "src", "targetFolderId": "fx" })
    );
    assert_eq!(r.data.unwrap()["nodeId"], "copy1");
    c.lock().unwrap().clear();
    let r = b.drive().move_file_verified("n", Some("fx"), Some("w")).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        arg(&c, "doc", "move_document"),
        json!({ "nodeId": "n", "targetFolderId": "fx", "workspaceId": "w" })
    );
    let r = b.drive().move_file_verified("n", Some("other"), None).await;
    assert_eq!(r.error_code.as_deref(), Some("readback_folder_mismatch"));
    c.lock().unwrap().clear();
    let r = b.drive().delete_file_verified("n").await;
    assert_eq!(
        only(&c),
        (
            "doc".into(),
            "delete_document".into(),
            json!({ "nodeId": "n" })
        )
    );
    assert_eq!(r.data.unwrap()["success"], true);
    c.lock().unwrap().clear();
    assert!(b.drive().add_star_verified("n").await.ok);
    assert!(b.drive().remove_star_verified("n").await.ok);
    assert_eq!(
        all(&c)[0],
        ("drive".into(), "mark_star".into(), json!({ "nodeId": "n" }))
    );
    assert_eq!(
        all(&c)[1],
        (
            "drive".into(),
            "unmark_star".into(),
            json!({ "nodeId": "n" })
        )
    );
    // 普通文件不能 +copy
    let (b, c) =
        bot(|_, _, _| Ok(json!({ "result": { "nodeId": "n", "extension": "pdf", "x": 1 } })));
    let r = b.drive().copy_file_verified("n", None, None).await;
    assert_eq!(
        r.error_code.as_deref(),
        Some("ordinary_file_copy_unsupported")
    );
    assert_eq!(only(&c).1, "get_document_info");
    // dry_run：写不执行
    let (b, c) = mk(true, None, |_, _, _| {
        Ok(json!({ "result": { "nodeId": "n", "extension": "adoc" } }))
    });
    let r = b.drive().copy_file_verified("n", None, None).await;
    assert!(r.dry_run);
    assert_eq!(only(&c).1, "get_document_info");
}

#[tokio::test]
async fn rename_publish_recycle_and_versions() {
    let (b, c) = bot(|_, t, a| {
        Ok(match t {
            "get_file_info" => {
                json!({ "success": true, "result": { "fileId": a["fileId"], "name": "报告", "extension": "pdf", "type": "file" } })
            }
            "rename_document" | "set_file_publish" | "revert_file_version" => {
                json!({ "success": true })
            }
            "get_file_publish_status" => {
                json!({ "result": { "published": true, "publishPermission": "READER" } })
            }
            "list_recycle_items" => {
                json!({ "result": { "recycleItems": [{ "recycleItemId": "r1", "originalName": "a.pdf", "operatorTime": 1 }], "hasMore": false } })
            }
            "restore_recycle_item" => json!({ "success": true, "result": { "fileId": "back" } }),
            "get_star_list" => {
                json!({ "result": { "starList": [{ "nodeId": "s", "name": "x", "starTime": 2 }] } })
            }
            "get_document_info" => {
                json!({ "result": { "nodeId": a["nodeId"], "name": "报告", "extension": "pdf" } })
            }
            "list_file_versions" => {
                json!({ "result": { "versions": [{ "version": 2, "fileSize": 3 }, { "version": "1" }], "hasMore": false } })
            }
            _ => json!({}),
        })
    });
    let r = b.drive().rename_file_verified("n", "报告.pdf").await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        arg(&c, "doc", "rename_document"),
        json!({ "nodeId": "n", "newName": "报告" })
    );
    c.lock().unwrap().clear();
    let r = b.drive().set_publish_verified("f", Some("READER")).await;
    assert!(r.ok);
    assert_eq!(
        arg(&c, "drive", "set_file_publish"),
        json!({ "fileId": "f", "published": true, "publishPermission": "READER" })
    );
    let r = b.drive().unset_publish_verified("f").await;
    assert_eq!(
        r.error_code.as_deref(),
        Some("readback_mismatch"),
        "读回仍是公开"
    );
    c.lock().unwrap().clear();
    let r = b
        .drive().list_recycle_bin_strict(Some("s"), None, Some("c"))
        .await;
    assert_eq!(
        only(&c).2,
        json!({ "maxResults": 20, "spaceId": "s", "nextCursor": "c" })
    );
    assert_eq!(
        r.data.unwrap()["items"][0],
        json!({ "recycleItemId": "r1", "originalName": "a.pdf", "deleteTime": 1 })
    );
    c.lock().unwrap().clear();
    let r = b.drive().restore_from_recycle_bin_verified("r1").await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        arg(&c, "drive", "list_recycle_items"),
        json!({ "maxResults": 50 })
    );
    assert_eq!(
        arg(&c, "drive", "restore_recycle_item"),
        json!({ "recycleItemId": "r1" })
    );
    assert_eq!(r.data.unwrap()["nodeId"], "back");
    assert_eq!(
        b.drive().restore_from_recycle_bin_verified("zz")
            .await
            .error_code
            .as_deref(),
        Some("recycle_item_not_found")
    );
    c.lock().unwrap().clear();
    let r = b.drive().list_stars_strict(None, None, &["doc".into()]).await;
    assert_eq!(only(&c).2, json!({ "limit": 20, "contentTypes": ["doc"] }));
    assert_eq!(r.data.unwrap()["items"][0]["createTime"], 2);
    c.lock().unwrap().clear();
    let r = b.drive().list_versions("n", None, Some("c")).await;
    assert_eq!(
        only(&c),
        (
            "drive".into(),
            "list_file_versions".into(),
            json!({ "nodeId": "n", "maxResults": 20, "nextCursor": "c" })
        )
    );
    assert_eq!(r.data.unwrap()["count"], 2);
    c.lock().unwrap().clear();
    let r = b.drive().get_version("n", 1).await;
    assert_eq!(only(&c).2, json!({ "nodeId": "n", "maxResults": 50 }));
    assert_eq!(r.data.unwrap()["version"]["version"], "1");
    assert_eq!(
        b.drive().get_version("n", 7).await.error_code.as_deref(),
        Some("version_not_found")
    );
    c.lock().unwrap().clear();
    let r = b.drive().revert_version("n", 2).await;
    assert!(r.ok);
    assert_eq!(
        arg(&c, "drive", "revert_file_version"),
        json!({ "nodeId": "n", "version": 2 })
    );
    assert_eq!(r.data.unwrap()["revertedTo"], 2);
    c.lock().unwrap().clear();
    let r = b.drive().download_version("n", 2, "v.pdf").await;
    assert!(!r.ok, "HTTP 不可达");
    assert_eq!(
        arg(&c, "drive", "download_file_version"),
        json!({ "nodeId": "n", "version": 2 })
    );
    assert!(!b.drive().revert_version("n", 0).await.ok);
}

#[tokio::test]
async fn find_file_projects_four_fields() {
    let (b, c) = bot(|_, _, _| {
        Ok(
            json!({ "result": { "items": [{ "fileName": "合同.pdf", "extension": "pdf", "dentryId": "d1", "size": 12.0 }] } }),
        )
    });
    let r = b.drive().find_file(" 合同 ").await;
    assert_eq!(
        only(&c),
        (
            "drive".into(),
            "search_files".into(),
            json!({ "keyword": "合同", "searchTarget": "file" })
        )
    );
    assert_eq!(
        r.data.unwrap(),
        json!({ "files": [{ "name": "合同.pdf", "type": "pdf", "dentryId": "d1", "fileSize": 12 }] })
    );
}

/* ---------------- 镜像 ---------------- */

fn remote_tree(_: &str, t: &str, a: &Value) -> Result<Value, DtError> {
    Ok(match t {
        "list_files" if a.get("parentId") == Some(&json!("root")) => json!({ "result": { "items": [
            { "type": "FILE", "name": "same.txt", "fileId": "f1", "md5": "kAFQmDzST7DWlj99KOF/cg==", "modifiedTime": 100 },
            { "type": "FILE", "name": "remote.txt", "fileId": "f2", "md5": "x", "modifiedTime": 100 },
            { "type": "FOLDER", "name": "sub", "fileId": "d1" }
        ] } }),
        "list_files" => json!({ "result": { "items": [] } }),
        "create_folder" => json!({ "success": true, "result": { "fileId": "newd" } }),
        _ => json!({}),
    })
}

#[tokio::test]
async fn status_compares_md5_and_paths() {
    let dir = tmpdir();
    std::fs::create_dir_all(dir.join("m")).unwrap();
    std::fs::write(dir.join("m/same.txt"), b"abc").unwrap();
    std::fs::write(dir.join("m/local.txt"), b"x").unwrap();
    let (b, c) = mk(false, Some(dir.clone()), remote_tree);
    let r = b
        .drive().compare_folder(DriveStatusOptions {
            local_folder: "m".into(),
            remote_folder: "root".into(),
            space_id: Some("s".into()),
            quick: false,
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        all(&c)[0],
        (
            "drive".into(),
            "list_files".into(),
            json!({ "maxResults": 50, "spaceId": "s", "parentId": "root" })
        )
    );
    let d = r.data.unwrap();
    assert_eq!(d["unchanged"], json!([{ "rel_path": "same.txt" }]));
    assert_eq!(d["new_local"], json!([{ "rel_path": "local.txt" }]));
    assert_eq!(d["new_remote"], json!([{ "rel_path": "remote.txt" }]));
    assert!(
        !b.drive().compare_folder(DriveStatusOptions {
            local_folder: "..".into(),
            remote_folder: "root".into(),
            ..Default::default()
        })
        .await
        .ok
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn pull_push_sync_plans_and_skips() {
    let dir = tmpdir();
    std::fs::create_dir_all(dir.join("m/newdir")).unwrap();
    std::fs::write(dir.join("m/same.txt"), b"abc").unwrap();
    std::fs::write(dir.join("m/remote.txt"), b"changed").unwrap();
    std::fs::write(dir.join("m/newdir/n.txt"), b"n").unwrap();
    // dry_run 计划
    let (b, c) = mk(true, Some(dir.clone()), remote_tree);
    let r = b
        .drive().pull_folder(DriveMirrorOptions {
            local_folder: "m".into(),
            remote_folder: "root".into(),
            ..Default::default()
        })
        .await;
    assert!(r.dry_run);
    let d = r.data.unwrap();
    assert_eq!(
        d["plan"]["summary"],
        json!({ "downloaded": 0, "skipped": 2, "failed": 0 })
    );
    assert!(all(&c).iter().all(|x| x.1 == "list_files"));
    let r = b
        .drive().push_folder(DriveMirrorOptions {
            local_folder: "m".into(),
            remote_folder: "root".into(),
            if_exists: Some("overwrite".into()),
            ..Default::default()
        })
        .await;
    let d = r.data.unwrap();
    assert_eq!(d["plan"]["summary"]["planned_folders"], 1);
    assert_eq!(d["plan"]["summary"]["planned_uploads"], 3);
    let r = b
        .drive().sync_folder(DriveSyncOptions {
            local_folder: "m".into(),
            remote_folder: "root".into(),
            on_conflict: Some("keep-both".into()),
            ..Default::default()
        })
        .await;
    let d = r.data.unwrap();
    assert_eq!(
        d["plan"]["diff"]["modified"],
        json!([{ "rel_path": "remote.txt" }])
    );
    assert!(d["plan"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["rel_path"] == "remote.conflict-f2.txt"));
    assert!(
        all(&c).iter().all(|x| x.1 == "list_files"),
        "dry_run 只读远端"
    );
    // 执行：pull skip 已存在；push 先建目录，已存在文件 skip，新文件上传（HTTP 不可达 → failed）
    let (b, c) = mk(false, Some(dir.clone()), remote_tree);
    let r = b
        .drive().pull_folder(DriveMirrorOptions {
            local_folder: "m".into(),
            remote_folder: "root".into(),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        r.data.unwrap()["summary"],
        json!({ "downloaded": 0, "skipped": 2, "failed": 0 })
    );
    c.lock().unwrap().clear();
    let r = b
        .drive().push_folder(DriveMirrorOptions {
            local_folder: "m".into(),
            remote_folder: "root".into(),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(
        arg(&c, "drive", "create_folder"),
        json!({ "name": "newdir", "parentId": "root" })
    );
    assert_eq!(
        arg(&c, "drive", "get_upload_info"),
        json!({ "fileName": "n.txt", "fileSize": 1, "parentId": "newd" })
    );
    let d = r.data.unwrap();
    assert_eq!(d["summary"]["skipped"], 2);
    assert_eq!(d["summary"]["failed"], 1);
    // sync：ask 不支持；skip 冲突
    assert!(
        !b.drive().sync_folder(DriveSyncOptions {
            local_folder: "m".into(),
            remote_folder: "root".into(),
            on_conflict: Some("ask".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(
        !b.drive().pull_folder(DriveMirrorOptions {
            local_folder: "m".into(),
            remote_folder: "root".into(),
            if_exists: Some("bad".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    let _ = std::fs::remove_dir_all(dir);
}
