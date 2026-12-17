//! `wiki` 产品移植的离线测试：假 ToolCaller，断言实际发出的 product / tool / 参数，不访问钉钉。
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::wiki::*;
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
    respond: impl Fn(&str, &str, &Value) -> Result<Value, DtError> + Send + Sync + 'static,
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

fn bot(
    respond: impl Fn(&str, &str, &Value) -> Result<Value, DtError> + Send + Sync + 'static,
) -> (DingTalkBot, Calls) {
    mk(false, respond)
}

fn ok_any(_: &str, _: &str, _: &Value) -> Result<Value, DtError> {
    Ok(json!({ "success": true, "result": { "ok": 1 } }))
}

fn all(c: &Calls) -> Vec<(String, String, Value)> {
    c.lock().unwrap().clone()
}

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

fn check(cases: Vec<(ApiResult, &str, &str, Value)>, c: &Calls) {
    let sent = all(c);
    assert_eq!(sent.len(), cases.len(), "{sent:?}");
    for (i, (r, p, t, a)) in cases.into_iter().enumerate() {
        assert!(r.ok, "{t}: {r:?}");
        assert_eq!((sent[i].0.as_str(), sent[i].1.as_str()), (p, t));
        assert_eq!(sent[i].2, a, "{t}");
    }
}

#[tokio::test]
async fn leaf_space_member_node_commands() {
    let (b, c) = bot(ok_any);
    let cases = vec![
        (
            b.wiki().create_space("库", Some("描述"), Some("i")).await,
            "wiki",
            "create_wikiSpace",
            json!({ "name": "库", "description": "描述", "icon": "i" }),
        ),
        (
            b.wiki().get_space("w").await,
            "wiki",
            "get_wikiSpace",
            json!({ "workspaceId": "w" }),
        ),
        (
            b.wiki().list_spaces(None, Some("10"), Some("c")).await,
            "wiki",
            "list_wikiSpaces",
            json!({ "wikiSpaceType": "orgWikiSpace", "pageSize": "10", "pageToken": "c" }),
        ),
        (
            b.wiki().list_spaces(Some("orgSpace"), Some("10"), None).await,
            "drive",
            "list_spaces",
            json!({ "spaceType": "orgSpace", "maxResults": 10 }),
        ),
        (
            b.wiki().search_spaces(Some("产品"), None, Some("5")).await,
            "wiki",
            "search_wikiSpaces",
            json!({ "keyword": "产品", "pageSize": "5" }),
        ),
        (
            b.wiki().search_spaces(None, Some("myWikiSpace"), None).await,
            "wiki",
            "list_wikiSpaces",
            json!({ "wikiSpaceType": "myWikiSpace" }),
        ),
        (
            b.wiki().delete_space("w").await,
            "wiki",
            "delete_wikiSpace",
            json!({ "workspaceId": "w" }),
        ),
        (
            b.wiki().add_member(WikiMemberOptions {
                workspace: "w".into(),
                users: Some("u1,u2".into()),
                role: Some("reader".into()),
                ..Default::default()
            })
            .await,
            "wiki",
            "add_member",
            json!({ "workspaceId": "w", "roleId": "READER", "userIds": ["u1", "u2"] }),
        ),
        (
            b.wiki().update_member(WikiMemberOptions {
                workspace: "w".into(),
                members: Some(
                    r#"[{"type":"DEPT","id":"d","corpId":"c","roleId":"editor"}]"#.into(),
                ),
                notify: Some(false),
                ..Default::default()
            })
            .await,
            "wiki",
            "update_member",
            json!({ "workspaceId": "w", "members": [{ "type": "DEPT", "id": "d", "corpId": "c", "roleId": "EDITOR" }], "notify": false }),
        ),
        (
            b.wiki().list_members("w", Some(20), Some("owner,manager"), Some("t"))
                .await,
            "wiki",
            "list_member",
            json!({ "workspaceId": "w", "pageSize": 20, "nextToken": "t", "filterRoleIds": ["OWNER", "MANAGER"] }),
        ),
        (
            b.wiki().remove_member(WikiMemberOptions {
                workspace: "w".into(),
                users: Some("u1".into()),
                ..Default::default()
            })
            .await,
            "wiki",
            "remove_member",
            json!({ "workspaceId": "w", "userIds": ["u1"] }),
        ),
        (
            b.wiki().set_share_scope(WikiShareScopeOptions {
                workspace: "w".into(),
                visibility: "ORGANIZATION".into(),
                role: Some("EDITOR".into()),
                partner: Some(true),
                can_search: Some(false),
                ..Default::default()
            })
            .await,
            "wiki",
            "set_space_share_scope",
            json!({ "workspaceId": "w", "targetVisibility": "ORGANIZATION", "defaultRole": "EDITOR", "partnerIncluded": true, "canSearch": false }),
        ),
        (
            b.wiki().list_nodes("w", Some("f"), Some(30), Some("c")).await,
            "doc",
            "list_nodes",
            json!({ "workspaceId": "w", "folderId": "f", "pageSize": 30, "pageToken": "c" }),
        ),
        (
            b.wiki().create_node("w", "新文档", None, Some("f")).await,
            "doc",
            "create_file",
            json!({ "workspaceId": "w", "name": "新文档", "type": "adoc", "folderId": "f" }),
        ),
        (
            b.wiki().copy_node("w", "n", Some("f")).await,
            "doc",
            "copy_document",
            json!({ "nodeId": "n", "workspaceId": "w", "targetFolderId": "f" }),
        ),
        (
            b.wiki().move_node("w", "n", None).await,
            "doc",
            "move_document",
            json!({ "nodeId": "n", "workspaceId": "w" }),
        ),
        (
            b.wiki().delete_node("w", "n").await,
            "doc",
            "delete_document",
            json!({ "nodeId": "n" }),
        ),
        (
            b.wiki().search_nodes(WikiNodeSearchOptions {
                workspace: "w".into(),
                query: "方案".into(),
                extensions: vec!["adoc".into()],
                limit: Some(5),
                cursor: Some("p".into()),
            })
            .await,
            "doc",
            "search_documents",
            json!({ "keyword": "方案", "workspaceIds": ["w"], "extensions": ["adoc"], "pageSize": 5, "pageToken": "p" }),
        ),
    ];
    check(cases, &c);
}

#[tokio::test]
async fn leaf_validation() {
    let (b, c) = bot(ok_any);
    let owner = WikiMemberOptions {
        workspace: "w".into(),
        users: Some("u".into()),
        role: Some("owner".into()),
        ..Default::default()
    };
    assert!(b
        .wiki().add_member(owner)
        .await
        .error
        .unwrap()
        .contains("OWNER"));
    let owner_m = WikiMemberOptions {
        workspace: "w".into(),
        members: Some(r#"[{"type":"USER","id":"u","corpId":"c","roleId":"OWNER"}]"#.into()),
        ..Default::default()
    };
    assert!(!b.wiki().add_member(owner_m).await.ok);
    assert!(
        !b.wiki().update_member(WikiMemberOptions {
            workspace: "w".into(),
            users: Some("u".into()),
            ..Default::default()
        })
        .await
        .ok,
        "旧格式需 role"
    );
    assert!(!b.wiki().list_members("w", Some(0), None, None).await.ok);
    let pub_editor = WikiShareScopeOptions {
        workspace: "w".into(),
        visibility: "PUBLIC".into(),
        role: Some("EDITOR".into()),
        ..Default::default()
    };
    assert!(!b.wiki().set_share_scope(pub_editor).await.ok);
    let priv_partner = WikiShareScopeOptions {
        workspace: "w".into(),
        visibility: "PRIVATE".into(),
        partner: Some(true),
        ..Default::default()
    };
    assert!(!b.wiki().set_share_scope(priv_partner).await.ok);
    assert!(
        !b.wiki().list_nodes("w", Some("123"), None, None).await.ok,
        "纯数字 folder"
    );
    assert!(!b.wiki().search_spaces(None, None, None).await.ok);
    assert!(!b.wiki().delete_node("", "n").await.ok);
    assert!(all(&c).is_empty(), "{:?}", all(&c));
}

#[tokio::test]
async fn feed_list_formats_time() {
    let (b, c) = bot(|_, _, _| {
        Ok(json!({ "feeds": [{ "time": 1773100800000.0, "type": 0 }, { "time": 0 }] }))
    });
    let r = b.wiki().list_feeds("w", Some(5), Some("c"), Some(true)).await;
    assert_eq!(
        only(&c),
        (
            "wiki".into(),
            "list_workspace_feeds".into(),
            json!({ "workspaceId": "w", "maxResults": 5, "nextToken": "c", "excludeFile": true })
        )
    );
    let d = r.data.unwrap();
    assert_eq!(d["feeds"][0]["timeFormatted"], "2026-03-10 08:00");
    assert_eq!(d["feeds"][0]["typeLabel"], "创建文档");
    assert!(d["feeds"][1].get("timeFormatted").is_none());
}

#[tokio::test]
async fn strict_space_reads() {
    let (b, c) = bot(|_, t, a| {
        Ok(match t {
            "list_wikiSpaces" if a.get("pageToken").is_none() => {
                json!({ "result": { "wikiSpaces": [{ "workspaceId": "w1", "name": "A", "spaceType": "orgWikiSpace", "x": 1 }], "hasMore": true, "nextToken": "p2" } })
            }
            "list_wikiSpaces" => {
                json!({ "result": { "wikiSpaces": [{ "id": "w2", "spaceName": "B" }], "hasMore": false } })
            }
            "search_wikiSpaces" => {
                json!({ "result": { "spaces": [{ "spaceId": "w3", "title": "C", "spaceUrl": "u" }] } })
            }
            "get_wikiSpace" => {
                json!({ "result": { "workspaceId": a["workspaceId"], "name": "D" } })
            }
            "list_member" => {
                json!({ "result": { "members": [{ "userId": "u", "nick": "张三", "roleId": "READER" }] } })
            }
            _ => json!({}),
        })
    });
    let r = b
        .wiki().list_spaces_strict(
            None,
            Some("10"),
            WikiPageOptions {
                page_all: true,
                ..Default::default()
            },
        )
        .await;
    let calls = all(&c);
    assert_eq!(
        calls[0].2,
        json!({ "wikiSpaceType": "orgWikiSpace", "pageSize": 10 })
    );
    assert_eq!(
        calls[1].2,
        json!({ "wikiSpaceType": "orgWikiSpace", "pageSize": 10, "pageToken": "p2" })
    );
    let d = r.data.unwrap();
    assert_eq!(
        d["spaces"],
        json!([{ "workspaceId": "w1", "name": "A", "spaceType": "orgWikiSpace" }, { "workspaceId": "w2", "name": "B" }])
    );
    assert_eq!(
        (
            d["count"].as_i64(),
            d["autoPageComplete"].as_bool(),
            d["pagesFetched"].as_i64()
        ),
        (Some(2), Some(true), Some(2))
    );
    c.lock().unwrap().clear();
    let r = b.wiki().search_spaces_strict("C", None).await;
    assert_eq!(
        only(&c),
        (
            "wiki".into(),
            "search_wikiSpaces".into(),
            json!({ "keyword": "C", "pageSize": 10 })
        )
    );
    assert_eq!(
        r.data.unwrap()["spaces"][0],
        json!({ "workspaceId": "w3", "name": "C", "url": "u" })
    );
    c.lock().unwrap().clear();
    let r = b.wiki().get_space_strict("w9").await;
    assert_eq!(only(&c).2, json!({ "workspaceId": "w9" }));
    assert_eq!(r.data.unwrap()["name"], "D");
    c.lock().unwrap().clear();
    let r = b
        .wiki().list_members_strict("w", None, &["READER".into()])
        .await;
    assert_eq!(
        only(&c),
        (
            "wiki".into(),
            "list_member".into(),
            json!({ "workspaceId": "w", "maxResults": 30, "filterRoleIds": ["READER"] })
        )
    );
    assert_eq!(
        r.data.unwrap()["members"][0],
        json!({ "id": "u", "name": "张三", "role": "READER" })
    );
    assert!(
        !b.wiki().list_spaces_strict(None, Some("99"), WikiPageOptions::default())
            .await
            .ok
    );
    assert!(
        !b.wiki().list_spaces_strict(
            None,
            None,
            WikiPageOptions {
                max_items: Some(1),
                ..Default::default()
            }
        )
        .await
        .ok
    );
    assert!(!b.wiki().list_members_strict("w", Some(60), &[]).await.ok);
    // 缺数组不是空结果
    let (b, _) = bot(|_, _, _| Ok(json!({ "result": { "x": 1 } })));
    assert_eq!(
        b.wiki().search_spaces_strict("q", None)
            .await
            .error_code
            .as_deref(),
        Some("missing_collection")
    );
}

#[tokio::test]
async fn strict_page_limit_and_max_items() {
    let (b, c) = bot(|_, _, a| {
        let n = a
            .get("pageToken")
            .and_then(Value::as_str)
            .unwrap_or("0")
            .parse::<i64>()
            .unwrap();
        Ok(
            json!({ "nodes": [{ "nodeId": format!("n{n}"), "name": "x" }, { "nodeId": format!("m{n}") }], "hasMore": true, "nextPageToken": (n + 1).to_string() }),
        )
    });
    let r = b
        .wiki().list_nodes_strict(WikiNodeListOptions {
            workspace: "w".into(),
            folder: Some("f".into()),
            limit: Some(2),
            page: WikiPageOptions {
                page_all: true,
                page_limit: Some(2),
                ..Default::default()
            },
        })
        .await;
    assert_eq!(r.error_code.as_deref(), Some("page_limit_reached"));
    assert_eq!(r.data.unwrap()["nextCursor"], "2");
    assert_eq!(
        all(&c)[0],
        (
            "doc".into(),
            "list_nodes".into(),
            json!({ "workspaceId": "w", "folderId": "f", "pageSize": 2 })
        )
    );
    c.lock().unwrap().clear();
    let r = b
        .wiki().list_nodes_strict(WikiNodeListOptions {
            workspace: "w".into(),
            folder: None,
            limit: Some(2),
            page: WikiPageOptions {
                page_all: true,
                max_items: Some(3),
                ..Default::default()
            },
        })
        .await;
    assert!(r.ok, "{r:?}");
    let calls = all(&c);
    assert_eq!(calls[1].2["pageSize"], 1, "剩余额度缩小请求");
    let d = r.data.unwrap();
    assert_eq!(
        (d["count"].as_i64(), d["autoPageStopReason"].as_str()),
        (Some(3), Some("max_items"))
    );
    assert_eq!(d["nodes"][0]["name"], "x");
}

#[tokio::test]
async fn node_get_search_feed_strict() {
    let (b, c) = bot(|_, t, _| {
        Ok(match t {
            "get_document_info" => {
                json!({ "result": { "id": "n", "title": "T", "docType": "adoc", "spaceId": "w" } })
            }
            "search_documents" => {
                json!({ "result": { "documents": [{ "dentryUuid": "d", "fileName": "F" }], "hasMore": false } })
            }
            "list_workspace_feeds" => {
                json!({ "result": { "feeds": [{ "feedId": "1", "action": 2, "fileId": "x" }], "hasMore": false } })
            }
            _ => json!({}),
        })
    });
    let r = b.wiki().get_node("n").await;
    assert_eq!(
        only(&c),
        (
            "doc".into(),
            "get_document_info".into(),
            json!({ "nodeId": "n" })
        )
    );
    let d = r.data.unwrap();
    assert_eq!(
        (
            d["nodeId"].as_str(),
            d["name"].as_str(),
            d["workspaceId"].as_str(),
            d["extension"].as_str()
        ),
        (Some("n"), Some("T"), Some("w"), Some("adoc"))
    );
    c.lock().unwrap().clear();
    let r = b
        .wiki().search_nodes_strict(WikiNodeSearchStrictOptions {
            workspace: "w".into(),
            query: "q".into(),
            extensions: Some(vec!["pdf".into()]),
            ..Default::default()
        })
        .await;
    assert_eq!(
        only(&c).2,
        json!({ "workspaceIds": ["w"], "keyword": "q", "extensions": ["pdf"], "pageSize": 10 })
    );
    assert_eq!(r.data.unwrap()["nodes"][0]["nodeId"], "d");
    c.lock().unwrap().clear();
    let r = b
        .wiki().list_feeds_strict(WikiFeedListStrictOptions {
            workspace: "w".into(),
            exclude_file: Some(false),
            ..Default::default()
        })
        .await;
    assert_eq!(
        only(&c),
        (
            "wiki".into(),
            "list_workspace_feeds".into(),
            json!({ "workspaceId": "w", "excludeFile": false, "maxResults": 10 })
        )
    );
    let d = r.data.unwrap();
    assert_eq!(
        (
            d["feeds"][0]["id"].as_str(),
            d["feeds"][0]["type"].as_i64(),
            d["feeds"][0]["nodeId"].as_str()
        ),
        (Some("1"), Some(2), Some("x"))
    );
    assert!(
        !b.wiki().search_nodes_strict(WikiNodeSearchStrictOptions {
            workspace: "w".into(),
            query: "q".into(),
            limit: Some(31),
            ..Default::default()
        })
        .await
        .ok
    );
}

#[tokio::test]
async fn space_create_verifies_type_and_delete_preflights() {
    let (b, c) = bot(|_, t, a| {
        Ok(match t {
            "create_wikiSpace" => json!({ "success": true, "result": { "workspaceId": "w1" } }),
            "get_wikiSpace" => {
                json!({ "result": { "workspaceId": a["workspaceId"], "name": "库" } })
            }
            "list_wikiSpaces" if a["wikiSpaceType"] == "myWikiSpace" => {
                json!({ "result": { "wikiSpaces": [{ "workspaceId": "w1" }], "hasMore": false } })
            }
            "list_wikiSpaces" => json!({ "result": { "wikiSpaces": [], "hasMore": false } }),
            "delete_wikiSpace" => json!({ "success": true }),
            _ => json!({}),
        })
    });
    let r = b.wiki().create_space_verified("库", Some("d"), None).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        arg(&c, "wiki", "create_wikiSpace"),
        json!({ "name": "库", "description": "d" })
    );
    assert_eq!(
        arg(&c, "wiki", "get_wikiSpace"),
        json!({ "workspaceId": "w1" })
    );
    assert_eq!(
        arg(&c, "wiki", "list_wikiSpaces"),
        json!({ "wikiSpaceType": "orgWikiSpace", "pageSize": 50 })
    );
    let d = r.data.unwrap();
    assert_eq!(
        (d["spaceType"].as_str(), d["spaceTypeEvidence"].as_str()),
        (
            Some("myWikiSpace"),
            Some("list_wikiSpaces.myWikiSpace.workspaceId_match")
        )
    );
    assert!(
        !b.wiki().create_space_verified(&"长".repeat(33), None, None)
            .await
            .ok
    );
    c.lock().unwrap().clear();
    let r = b.wiki().delete_space_verified("w1").await;
    assert!(r.ok);
    let calls = all(&c);
    assert_eq!(calls[0].1, "get_wikiSpace");
    assert_eq!(
        calls[1],
        (
            "wiki".into(),
            "delete_wikiSpace".into(),
            json!({ "workspaceId": "w1" })
        )
    );
    assert_eq!(r.data.unwrap()["deleted"], true);
    // dry_run：只预读
    let (b, c) = mk(true, |_, _, a| {
        Ok(json!({ "result": { "workspaceId": a["workspaceId"], "name": "x" } }))
    });
    let r = b.wiki().delete_space_verified("w1").await;
    assert!(r.dry_run);
    assert_eq!(r.data.unwrap()["target"]["name"], "x");
    assert_eq!(only(&c).1, "get_wikiSpace");
}

#[tokio::test]
async fn member_shortcuts() {
    let (b, c) = bot(|_, _, _| Ok(json!({ "success": true })));
    let users = vec!["u1".to_string(), " u2 ".to_string()];
    let r = b.wiki().add_member_verified("w", &users, "reader").await;
    assert!(r.ok);
    assert_eq!(r.data.unwrap()["verifiedBy"], "write_terminal_success");
    assert!(
        b.wiki().update_member_verified("w", &users, "EDITOR")
            .await
            .ok
    );
    assert!(b.wiki().remove_member_verified("w", &users).await.ok);
    let calls = all(&c);
    assert_eq!(
        calls[0],
        (
            "wiki".into(),
            "add_member".into(),
            json!({ "workspaceId": "w", "userIds": ["u1", "u2"], "roleId": "READER" })
        )
    );
    assert_eq!(
        calls[1],
        (
            "wiki".into(),
            "update_member".into(),
            json!({ "workspaceId": "w", "userIds": ["u1", "u2"], "roleId": "EDITOR" })
        )
    );
    assert_eq!(
        calls[2],
        (
            "wiki".into(),
            "remove_member".into(),
            json!({ "workspaceId": "w", "userIds": ["u1", "u2"] })
        )
    );
    assert!(!b.wiki().add_member_verified("w", &[], "READER").await.ok);
    assert!(!b.wiki().add_member_verified("w", &users, "OWNER").await.ok);
    let (b, _) = bot(|_, _, _| Ok(json!({ "result": {} })));
    assert_eq!(
        b.wiki().remove_member_verified("w", &users)
            .await
            .error_code
            .as_deref(),
        Some("missing_terminal_success")
    );
}

#[tokio::test]
async fn node_create_copy_delete_verified() {
    let (b, c) = bot(|_, t, a| {
        Ok(match t {
            "create_file" => json!({ "success": true, "result": { "nodeId": "new" } }),
            "copy_document" => json!({ "success": true, "nodeId": "copy" }),
            "delete_document" => json!({ "success": true }),
            "get_document_info" => {
                json!({ "result": { "nodeId": a["nodeId"], "name": "新文档", "extension": "adoc", "workspaceId": "w", "folderId": "f" } })
            }
            _ => json!({}),
        })
    });
    let r = b
        .wiki().create_node_verified("w", "新文档", None, Some("f"))
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        arg(&c, "doc", "create_file"),
        json!({ "workspaceId": "w", "name": "新文档", "type": "adoc", "folderId": "f" })
    );
    assert_eq!(
        arg(&c, "doc", "get_document_info"),
        json!({ "nodeId": "new" })
    );
    assert_eq!(r.data.unwrap()["requestedType"], "adoc");
    let r = b
        .wiki().create_node_verified("w", "新文档", Some("axls"), None)
        .await;
    assert_eq!(r.error_code.as_deref(), Some("readback_type_mismatch"));
    assert!(r.data.unwrap()["writeReceipt"]["returnedNodeId"] == "new");
    c.lock().unwrap().clear();
    let r = b.wiki().copy_node_verified("w", "src", Some("f")).await;
    assert!(r.ok, "{r:?}");
    let calls = all(&c);
    assert_eq!(calls[0].2, json!({ "nodeId": "src" }));
    assert_eq!(
        calls[1],
        (
            "doc".into(),
            "copy_document".into(),
            json!({ "workspaceId": "w", "nodeId": "src", "targetFolderId": "f" })
        )
    );
    let d = r.data.unwrap();
    assert_eq!(
        (d["nodeId"].as_str(), d["targetFolderId"].as_str()),
        (Some("copy"), Some("f"))
    );
    assert!(
        !b.wiki().copy_node_verified("w", "https://alidocs.dingtalk.com/i/nodes/x", None)
            .await
            .ok
    );
    c.lock().unwrap().clear();
    let r = b.wiki().delete_node_verified("w", "n").await;
    assert!(r.ok);
    assert_eq!(arg(&c, "doc", "delete_document"), json!({ "nodeId": "n" }));
    assert_eq!(
        b.wiki().delete_node_verified("other", "n")
            .await
            .error_code
            .as_deref(),
        Some("workspace_preflight_mismatch")
    );
}

#[tokio::test]
async fn move_and_move_to_drive() {
    let moved = Arc::new(Mutex::new(false));
    let m2 = moved.clone();
    let (b, c) = bot(move |_, t, a| {
        Ok(match t {
            "move_document" => {
                *m2.lock().unwrap() = true;
                json!({ "success": true })
            }
            "get_document_info" => {
                let ws = if *m2.lock().unwrap() { "my" } else { "w0" };
                json!({ "result": { "nodeId": a["nodeId"], "workspaceId": ws, "folderId": "f" } })
            }
            "list_wikiSpaces" => {
                json!({ "result": { "wikiSpaces": [{ "workspaceId": "my", "name": "我的文档" }], "hasMore": false } })
            }
            _ => json!({}),
        })
    });
    let r = b.wiki().move_node_to_drive("n", Some("w0"), Some("f")).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        arg(&c, "doc", "move_document"),
        json!({ "nodeId": "n", "targetFolderId": "f" })
    );
    assert_eq!(
        arg(&c, "wiki", "list_wikiSpaces"),
        json!({ "wikiSpaceType": "myWikiSpace", "pageSize": 50 })
    );
    let d = r.data.unwrap();
    assert_eq!(
        (d["targetDomain"].as_str(), d["targetWorkspaceId"].as_str()),
        (Some("my_documents"), Some("my"))
    );
    assert_eq!(d["targetSpace"]["name"], "我的文档");
    *moved.lock().unwrap() = false;
    c.lock().unwrap().clear();
    let r = b.wiki().move_node_verified("my", "n", None).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        arg(&c, "doc", "move_document"),
        json!({ "nodeId": "n", "workspaceId": "my" })
    );
    *moved.lock().unwrap() = false;
    let r = b.wiki().move_node_verified("elsewhere", "n", None).await;
    assert_eq!(r.error_code.as_deref(), Some("workspace_readback_mismatch"));
    *moved.lock().unwrap() = false;
    let r = b.wiki().move_node_to_drive("n", Some("wrong"), None).await;
    assert_eq!(r.error_code.as_deref(), Some("source_workspace_mismatch"));
}

#[tokio::test]
async fn resolve_space_and_new_doc() {
    let (b, c) = bot(|_, t, a| {
        Ok(match t {
            "search_wikiSpaces" if a["keyword"] == "多" => {
                json!({ "result": { "wikiSpaces": [{ "workspaceId": "a", "name": "多" }, { "workspaceId": "b", "name": "多多" }] } })
            }
            "search_wikiSpaces" if a["keyword"] == "无" => {
                json!({ "result": { "wikiSpaces": [] } })
            }
            "search_wikiSpaces" => {
                json!({ "result": { "wikiSpaces": [{ "workspaceId": "w1", "name": "产品库" }] } })
            }
            "create_file" => json!({ "success": true, "result": { "nodeId": "d1" } }),
            "get_document_info" => json!({ "result": { "nodeId": "d1" } }),
            _ => json!({}),
        })
    });
    let r = b.wiki().resolve_space("产品").await;
    assert_eq!(
        only(&c),
        (
            "wiki".into(),
            "search_wikiSpaces".into(),
            json!({ "keyword": "产品" })
        )
    );
    assert_eq!(
        r.data.unwrap(),
        json!({ "resolved": true, "spaceId": "w1", "name": "产品库" })
    );
    let r = b.wiki().resolve_space("多").await;
    assert_eq!(r.data.unwrap()["count"], 2);
    assert!(!b.wiki().resolve_space("无").await.ok);
    c.lock().unwrap().clear();
    let r = b.wiki().create_doc("产品库", " 周报 ").await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        arg(&c, "doc", "create_file"),
        json!({ "workspaceId": "w1", "name": "周报", "type": "adoc" })
    );
    assert_eq!(
        arg(&c, "doc", "get_document_info"),
        json!({ "nodeId": "d1" })
    );
    assert_eq!(r.data.unwrap()["nodeId"], "d1");
    let r = b.wiki().create_doc("产品", "x").await;
    assert!(r.error.unwrap().contains("精确同名"));
    // dry_run
    let (b, c) = mk(true, |_, _, _| {
        Ok(json!({ "result": { "wikiSpaces": [{ "workspaceId": "w1", "name": "产品库" }] } }))
    });
    let r = b.wiki().create_doc("产品库", "t").await;
    assert!(r.dry_run);
    assert_eq!(r.data.unwrap()["wouldCreateIn"], "w1");
    assert_eq!(only(&c).1, "search_wikiSpaces");
}
