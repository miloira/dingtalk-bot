//! aitable_base（Base / 数据表 / 字段 / 分区 / 权限角色 / 引导）离线测试：假 ToolCaller，不访问钉钉。
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::aitable_base::*;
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

fn tmpdir() -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "dingtalk-bot-aitable-base-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn bot_in(
    cwd: PathBuf,
    dry_run: bool,
    f: impl Fn(&str, &str, &Value) -> Result<Value, DtError> + Send + Sync + 'static,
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
            respond: Box::new(f),
        }),
    );
    b.on(|_| {});
    (b, calls)
}

fn bot(
    f: impl Fn(&str, &str, &Value) -> Result<Value, DtError> + Send + Sync + 'static,
) -> (DingTalkBot, Calls) {
    bot_in(std::env::temp_dir(), false, f)
}

fn ok_any() -> (DingTalkBot, Calls) {
    bot(|_, _, _| Ok(json!({"data": {"ok": true}})))
}

fn tools(c: &Calls) -> Vec<String> {
    c.lock().unwrap().iter().map(|x| x.1.clone()).collect()
}

fn last(c: &Calls) -> (String, String, Value) {
    c.lock().unwrap().last().cloned().unwrap()
}

fn nth(c: &Calls, tool: &str, n: usize) -> Value {
    c.lock()
        .unwrap()
        .iter()
        .filter(|x| x.1 == tool)
        .nth(n)
        .unwrap()
        .2
        .clone()
}

fn s(v: &str) -> String {
    v.to_string()
}

/* ------------------------------------------------------------------ */
/* Base                                                                */
/* ------------------------------------------------------------------ */

#[tokio::test]
async fn base_list_projects_and_paginates() {
    let (b, c) = bot(|_, _, _| {
        Ok(
            json!({"data": {"bases": [{"id": "b1", "name": "项目", "url": "https://x/b1", "extra": 1}], "hasMore": true, "nextCursor": "c2"}}),
        )
    });
    let r = b
        .aitable().list_bases(AitableBaseListOptions {
            limit: Some(5),
            cursor: Some(s("c1")),
        })
        .await;
    assert!(r.ok, "{r:?}");
    let (p, t, a) = last(&c);
    assert_eq!((p.as_str(), t.as_str()), ("aitable", "list_bases"));
    assert_eq!(a, json!({"limit": 5, "cursor": "c1"}));
    let d = r.data.unwrap();
    assert_eq!(d["count"], 1);
    assert_eq!(
        d["bases"][0],
        json!({"baseId": "b1", "baseName": "项目", "url": "https://x/b1"})
    );
    assert_eq!(d["hasMore"], true);
    assert_eq!(d["nextCursor"], "c2");

    // 游标未前进 → 错误
    let (b, _) = bot(|_, _, _| Ok(json!({"bases": [], "nextCursor": "c1"})));
    let r = b
        .aitable().list_bases(AitableBaseListOptions {
            limit: None,
            cursor: Some(s("c1")),
        })
        .await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("aitable_cursor_stalled"));

    // 缺少列表 → 协议错误
    let (b, _) = bot(|_, _, _| Ok(json!({"success": true})));
    assert!(!b.aitable().list_bases(Default::default()).await.ok);
}

#[tokio::test]
async fn base_search_get_update_delete() {
    let (b, c) =
        bot(|_, _, _| Ok(json!({"result": {"list": [{"baseId": "b2", "baseName": "搜到"}]}})));
    assert!(!b.aitable().search_bases(" ", None).await.ok);
    assert!(c.lock().unwrap().is_empty());
    let r = b.aitable().search_bases("项目", Some("cur")).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(last(&c).2, json!({"query": "项目", "cursor": "cur"}));
    assert_eq!(r.data.unwrap()["bases"][0]["baseId"], "b2");

    let (b, c) = ok_any();
    b.aitable().get_base("B").await;
    assert_eq!(
        last(&c),
        (s("aitable"), s("get_base"), json!({"baseId": "B"}))
    );
    b.aitable().update_base("B", "新名", Some("备注")).await;
    assert_eq!(last(&c).1, "update_base");
    assert_eq!(
        last(&c).2,
        json!({"baseId": "B", "newBaseName": "新名", "description": "备注"})
    );
    b.aitable().delete_base("B", Some("不用了")).await;
    assert_eq!(
        last(&c).2,
        json!({"baseId": "B", "confirm": true, "reason": "不用了"})
    );
    assert_eq!(last(&c).1, "delete_base");
}

#[tokio::test]
async fn base_primary_doc_falls_back_when_tool_missing() {
    let (b, c) = bot(|_, t, _| {
        if t == "get_cell_doc" {
            Err(DtError::business("get_cell_doc: tool not found"))
        } else {
            Ok(json!({"data": {"exists": true, "nodeId": "n1"}}))
        }
    });
    let r = b.aitable().get_base_primary_doc_id("B", "T", "R").await;
    assert!(r.ok, "{r:?}");
    assert_eq!(tools(&c), vec!["get_cell_doc", "get_base_primary_doc_id"]);
    assert_eq!(
        last(&c).2,
        json!({"baseId": "B", "tableId": "T", "recordId": "R"})
    );
}

#[tokio::test]
async fn base_create_checks_navigation_status() {
    let (b, c) = bot(|_, _, _| {
        Ok(json!({"data": {"baseId": "nb", "url": "https://alidocs.dingtalk.com/i/nodes/nb"}}))
    });
    let r = b
        .aitable().create_base(AitableBaseCreateOptions {
            name: s("项目"),
            folder_id: Some(s("F")),
            template_id: Some(s("")),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(last(&c).1, "create_base");
    assert_eq!(last(&c).2, json!({"baseName": "项目", "folderId": "F"}));
    assert_eq!(r.data.unwrap()["baseId"], "nb");

    let (b, _) =
        bot(|_, _, _| Ok(json!({"data": {"baseId": "nb", "verificationStatus": "weird"}})));
    let r = b
        .aitable().create_base(AitableBaseCreateOptions {
            name: s("x"),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("projection_unknown"));
}

#[tokio::test]
async fn base_copy_renames_and_verifies() {
    let (b, c) = bot(|_, t, _| match t {
        "copy_base" => Ok(
            json!({"data": {"newBaseId": "nb", "url": "https://alidocs.dingtalk.com/i/nodes/nb"}}),
        ),
        "update_base" => Ok(json!({"data": {"baseId": "nb"}})),
        "get_base" => Ok(json!({"data": {"baseId": "nb", "baseName": "副本"}})),
        _ => unreachable!(),
    });
    let r = b
        .aitable().copy_base(AitableBaseCopyOptions {
            base_id: s("src"),
            only_struct: true,
            new_name: Some(s("副本")),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(tools(&c), vec!["copy_base", "update_base", "get_base"]);
    assert_eq!(
        nth(&c, "copy_base", 0),
        json!({"baseId": "src", "onlyCopyMeta": true})
    );
    assert_eq!(
        nth(&c, "update_base", 0),
        json!({"baseId": "nb", "newBaseName": "副本"})
    );
    let d = r.data.unwrap();
    assert_eq!(d["contractVersion"], "aitable.composite.v1");
    assert_eq!(d["verification"]["status"], "verified");
    assert_eq!(d["result"]["newBaseId"], "nb");
    assert_eq!(
        d["result"]["url"],
        "https://alidocs.dingtalk.com/i/nodes/nb"
    );

    // 读回名称不一致 → partial_success
    let (b, _) = bot(|_, t, _| match t {
        "copy_base" => Ok(json!({"data": {"baseId": "nb"}})),
        "update_base" => Ok(json!({})),
        _ => Ok(json!({"data": {"baseId": "nb", "baseName": "旧"}})),
    });
    let r = b
        .aitable().copy_base(AitableBaseCopyOptions {
            base_id: s("src"),
            new_name: Some(s("副本")),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(
        r.error_code.as_deref(),
        Some("aitable_composite_partial_success")
    );

    // URL 源 + dry_run：只给计划
    let (b, c) = bot_in(std::env::temp_dir(), true, |_, _, _| Ok(json!({})));
    let r = b
        .aitable().copy_base(AitableBaseCopyOptions {
            base_id: s("https://alidocs.dingtalk.com/i/nodes/src"),
            ..Default::default()
        })
        .await;
    assert!(r.ok && r.dry_run);
    assert_eq!(r.data.unwrap()["status"], "planned");
    assert!(c.lock().unwrap().is_empty());
    let r = b
        .aitable().copy_base(AitableBaseCopyOptions {
            base_id: s("src"),
            new_name: Some(s("")),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
}

#[tokio::test]
async fn base_schema_snapshot_reads_every_layer() {
    let (b, c) = bot(|_, t, a| match t {
        "get_base" => {
            Ok(json!({"data": {"baseId": "B", "tables": [{"tableId": "t1", "tableName": "任务"}]}}))
        }
        "get_tables" => Ok(json!({"data": {"tables": [{"tableId": a["tableIds"][0]}]}})),
        "get_fields" => Ok(
            json!({"data": {"fields": [{"fieldId": "f1", "fieldName": "标题", "type": "text"}]}}),
        ),
        "get_views" => Ok(json!({"data": {"views": []}})),
        _ => unreachable!(),
    });
    let r = b.aitable().snapshot_base_schema("B").await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        tools(&c),
        vec!["get_base", "get_tables", "get_fields", "get_views"]
    );
    assert_eq!(
        nth(&c, "get_views", 0),
        json!({"baseId": "B", "tableId": "t1"})
    );
    let d = r.data.unwrap();
    assert_eq!(d["result"]["tables"][0]["fields"][0]["fieldId"], "f1");
    assert_eq!(d["verification"]["tableCount"], 1);
}

fn text_fields(n: usize) -> Vec<Value> {
    (0..n)
        .map(|i| json!({"fieldName": format!("字段{i}"), "type": "text"}))
        .collect()
}

#[tokio::test]
async fn base_bootstrap_splits_fields_and_verifies() {
    let decl = text_fields(16);
    let readback = decl.clone();
    let (b, c) = bot(move |_, t, _| match t {
        "create_base" => Ok(json!({"data": {"baseId": "B"}})),
        "get_base" => Ok(json!({"data": {"baseId": "B"}})),
        "create_table" => Ok(json!({"data": {"tableId": "T", "url": "https://u/T"}})),
        "create_fields" => Ok(json!({"data": {"results": []}})),
        "get_tables" => Ok(json!({"data": {"tables": [{"tableId": "T"}]}})),
        "get_fields" => Ok(json!({"data": {"fields": readback}})),
        _ => unreachable!(),
    });
    let r = b
        .aitable().bootstrap_base(AitableBaseBootstrapOptions {
            name: s("项目"),
            tables: json!([{"name": "任务", "fields": decl}]),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        tools(&c),
        vec![
            "create_base",
            "get_base",
            "create_table",
            "create_fields",
            "get_tables",
            "get_fields"
        ]
    );
    assert_eq!(
        nth(&c, "create_table", 0)["fields"]
            .as_array()
            .unwrap()
            .len(),
        15
    );
    assert_eq!(
        nth(&c, "create_fields", 0)["fields"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(nth(&c, "create_base", 0), json!({"baseName": "项目"}));
    let d = r.data.unwrap();
    assert_eq!(d["result"]["tables"][0]["tableId"], "T");
    assert_eq!(d["result"]["tables"][0]["url"], "https://u/T");

    // 校验：未知字段属性、重复表名
    let (b, c) = ok_any();
    let r = b
        .aitable().bootstrap_base(AitableBaseBootstrapOptions {
            name: s("x"),
            tables: json!(
                "[{\"name\":\"a\",\"fields\":[{\"fieldName\":\"x\",\"type\":\"text\",\"bad\":1}]}]"
            ),
            ..Default::default()
        })
        .await;
    assert!(!r.ok && r.error.unwrap().contains("未知属性"));
    let r = b
        .aitable().bootstrap_base(AitableBaseBootstrapOptions {
            name: s("x"),
            tables: json!([{"name": "a"}, {"name": "a"}]),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert!(c.lock().unwrap().is_empty());
}

#[tokio::test]
async fn template_search_projects() {
    let (b, c) =
        bot(|_, _, _| Ok(json!({"data": {"templates": [{"id": "tp1", "title": "项目管理"}]}})));
    let r = b
        .aitable().search_templates(AitableTemplateSearchOptions {
            query: Some(s("项目")),
            limit: Some(3),
            cursor: None,
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        last(&c),
        (
            s("aitable"),
            s("search_templates"),
            json!({"query": "项目", "limit": 3})
        )
    );
    assert_eq!(
        r.data.unwrap(),
        json!({"count": 1, "templates": [{"templateId": "tp1", "templateName": "项目管理"}]})
    );
}

/* ------------------------------------------------------------------ */
/* URL                                                                 */
/* ------------------------------------------------------------------ */

#[tokio::test]
async fn url_resolve_parses_and_verifies() {
    let (b, c) =
        bot(|_, _, _| Ok(json!({"data": {"tables": [{"tableId": "T1", "tableName": "任务"}]}})));
    let r = b
        .aitable().resolve_url(
            "https://alidocs.dingtalk.com/i/nodes/BASE?iframeQuery=sheetId%3DT1%26viewId%3DV1",
            false,
        )
        .await;
    assert!(r.ok, "{r:?}");
    let t = &r.data.as_ref().unwrap()["target"];
    assert_eq!(t["kind"], "view");
    assert_eq!(t["baseId"], "BASE");
    assert_eq!(t["tableId"], "T1");
    assert_eq!(t["viewId"], "V1");
    assert!(c.lock().unwrap().is_empty());

    let r = b
        .aitable().resolve_url(
            "https://docs.dingtalk.com/notable/record?dentryUuid=B&record=T1_V1_R9",
            false,
        )
        .await;
    let t = &r.data.as_ref().unwrap()["target"];
    assert_eq!(
        (t["kind"].as_str(), t["recordId"].as_str()),
        (Some("record"), Some("R9"))
    );

    assert!(
        !b.aitable().resolve_url("https://evil.com/i/nodes/B", false)
            .await
            .ok
    );
    let r = b
        .aitable().resolve_url(
            "https://alidocs.dingtalk.com/i/nodes/B?sheetId=a&tableId=b",
            false,
        )
        .await;
    assert_eq!(r.error_code.as_deref(), Some("invalid_aitable_url"));

    let r = b
        .aitable().resolve_url(
            "https://alidocs.dingtalk.com/i/nodes/BASE?iframeQuery=sheetId%3DT1",
            true,
        )
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        last(&c),
        (
            s("aitable"),
            s("get_tables"),
            json!({"baseId": "BASE", "tableIds": ["T1"]})
        )
    );
    assert_eq!(r.data.unwrap()["verificationStatus"], "verified");
}

/* ------------------------------------------------------------------ */
/* 数据表                                                              */
/* ------------------------------------------------------------------ */

#[tokio::test]
async fn table_get_create_update_delete() {
    let (b, c) = bot(|_, t, _| match t {
        "update_table" => Ok(json!({"data": {"tableId": "T", "verificationStatus": "pending"}})),
        _ => Ok(json!({"data": {"tableId": "T"}})),
    });
    b.aitable().get_tables("B", &[s("t1, t2")]).await;
    assert_eq!(
        last(&c),
        (
            s("aitable"),
            s("get_tables"),
            json!({"baseId": "B", "tableIds": ["t1", "t2"]})
        )
    );

    let r = b
        .aitable().create_table(AitableTableCreateOptions {
            base_id: s("B"),
            name: s("任务"),
            fields: json!({"fields": [{"fieldName": "标题", "type": "text"}]}),
            description: Some(s("说明")),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        last(&c).2,
        json!({"baseId": "B", "tableName": "任务", "fields": [{"fieldName": "标题", "type": "text"}], "description": "说明"})
    );
    let r = b
        .aitable().create_table(AitableTableCreateOptions {
            base_id: s("B"),
            name: s("x"),
            fields: json!([]),
            wait_timeout: Some(5),
            ..Default::default()
        })
        .await;
    assert!(!r.ok && r.error.unwrap().contains("requires --wait"));

    assert!(
        !b.aitable().update_table(AitableTableUpdateOptions {
            base_id: s("B"),
            table_id: s("T"),
            ..Default::default()
        })
        .await
        .ok
    );
    let r = b
        .aitable().update_table(AitableTableUpdateOptions {
            base_id: s("B"),
            table_id: s("T"),
            name: Some(s("新")),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        last(&c),
        (
            s("aitable"),
            s("update_table"),
            json!({"baseId": "B", "tableId": "T", "newTableName": "新"})
        )
    );

    b.aitable().delete_table("B", "T", None).await;
    assert_eq!(
        last(&c),
        (
            s("aitable"),
            s("delete_table"),
            json!({"baseId": "B", "tableId": "T", "confirm": true})
        )
    );
}

#[tokio::test]
async fn table_create_wait_reads_twice() {
    let (b, c) = bot(|_, t, _| match t {
        "create_table" => Ok(json!({"data": {"tableId": "T"}})),
        _ => Ok(
            json!({"data": {"fields": [{"fieldId": "f1", "fieldName": "标题", "type": "text"}]}}),
        ),
    });
    let r = b
        .aitable().create_table(AitableTableCreateOptions {
            base_id: s("B"),
            name: s("任务"),
            fields: json!([{"fieldName": "标题", "type": "text"}]),
            wait: true,
            wait_timeout: Some(8),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(tools(&c), vec!["create_table", "get_fields", "get_fields"]);
    assert_eq!(
        nth(&c, "get_fields", 0),
        json!({"baseId": "B", "tableId": "T"})
    );
    assert_eq!(r.data.unwrap()["data"]["readiness"]["consecutiveReads"], 2);
}

#[tokio::test]
async fn table_bootstrap_verifies_fields() {
    let (b, c) = bot(|_, t, _| match t {
        "create_table" => Ok(json!({"data": {"tableId": "T"}})),
        "get_tables" => Ok(json!({"data": {"tables": [{"tableId": "T", "url": "https://u/T"}]}})),
        "get_fields" => Ok(
            json!({"data": {"fields": [{"fieldId": "f1", "fieldName": "标题", "type": "text"}]}}),
        ),
        _ => unreachable!(),
    });
    let r = b
        .aitable().bootstrap_table("B", "任务", &json!([{"fieldName": "标题", "type": "text"}]))
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        nth(&c, "create_table", 0),
        json!({"baseId": "B", "tableName": "任务", "fields": [{"fieldName": "标题", "type": "text"}]})
    );
    let d = r.data.unwrap();
    assert_eq!(d["result"]["tableId"], "T");
    assert_eq!(d["result"]["url"], "https://u/T");

    // 读回类型不符 → partial_success
    let (b, _) = bot(|_, t, _| match t {
        "create_table" => Ok(json!({"data": {"tableId": "T"}})),
        "get_tables" => Ok(json!({"data": {"tables": [{"tableId": "T"}]}})),
        _ => Ok(
            json!({"data": {"fields": [{"fieldId": "f1", "fieldName": "标题", "type": "number"}]}}),
        ),
    });
    let r = b
        .aitable().bootstrap_table("B", "任务", &json!([{"fieldName": "标题", "type": "text"}]))
        .await;
    assert_eq!(
        r.error_code.as_deref(),
        Some("aitable_composite_partial_success")
    );
}

#[tokio::test]
async fn table_copy_with_records() {
    let (b, c) = bot(|_, t, a| match t {
        "get_fields" if a["baseId"] == "SB" => Ok(json!({"data": {"fields": [
            {"fieldId": "sf1", "fieldName": "标题", "type": "text"},
            {"fieldId": "sf2", "fieldName": "合计", "type": "formula"},
        ]}})),
        "get_fields" => Ok(
            json!({"data": {"fields": [{"fieldId": "tf1", "fieldName": "标题", "type": "text"}]}}),
        ),
        "query_records" if a.get("recordIds").is_some() => {
            Ok(json!({"data": {"records": [{"recordId": "nr1", "cells": {"tf1": "a"}}]}}))
        }
        "query_records" => Ok(
            json!({"data": {"records": [{"recordId": "r1", "cells": {"sf1": "a", "sf2": 3}}], "hasMore": false}}),
        ),
        "create_table" => Ok(json!({"data": {"tableId": "TT"}})),
        "create_records" => Ok(json!({"data": {"newRecordIds": ["nr1"]}})),
        _ => unreachable!("{t}"),
    });
    let r = b
        .aitable().copy_table(AitableTableCopyOptions {
            source_base_id: s("SB"),
            source_table_id: s("ST"),
            target_base_id: s("TB"),
            new_name: s("副本"),
            include_records: true,
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        nth(&c, "create_table", 0),
        json!({"baseId": "TB", "tableName": "副本", "fields": [{"fieldName": "标题", "type": "text"}]})
    );
    let w = nth(&c, "create_records", 0);
    assert_eq!(w["records"], json!([{"cells": {"tf1": "a"}}]));
    assert_eq!(w["clientToken"].as_str().unwrap().len(), 36);
    let d = r.data.unwrap();
    assert_eq!(d["result"]["recordCount"], 1);
    assert!(d["warnings"][0].as_str().unwrap().contains("合计"));

    // strict_fields：有无法重建字段时写前失败
    let (b, c) = bot(|_, _, _| {
        Ok(json!({"data": {"fields": [{"fieldId": "f", "fieldName": "x", "type": "lookup"}]}}))
    });
    let r = b
        .aitable().copy_table(AitableTableCopyOptions {
            source_base_id: s("SB"),
            source_table_id: s("ST"),
            target_base_id: s("TB"),
            new_name: s("副本"),
            strict_fields: true,
            ..Default::default()
        })
        .await;
    assert_eq!(
        r.error_code.as_deref(),
        Some("table_copy_unsupported_fields")
    );
    assert_eq!(tools(&c), vec!["get_fields"]);
}

/* ------------------------------------------------------------------ */
/* 字段                                                                */
/* ------------------------------------------------------------------ */

#[tokio::test]
async fn field_get_update_delete_search() {
    let (b, c) = ok_any();
    b.aitable().get_fields("B", "T", &[s("f1,f2")]).await;
    assert_eq!(
        last(&c),
        (
            s("aitable"),
            s("get_fields"),
            json!({"baseId": "B", "tableId": "T", "fieldIds": ["f1", "f2"]})
        )
    );

    let o = AitableFieldUpdateOptions {
        base_id: s("B"),
        table_id: s("T"),
        field_id: s("F"),
        ..Default::default()
    };
    assert!(!b.aitable().update_field(o.clone()).await.ok);
    let r = b
        .aitable().update_field(AitableFieldUpdateOptions {
            description: Some(s("")),
            config: Some(json!("{\"options\":[]}")),
            ..o.clone()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        last(&c),
        (
            s("aitable"),
            s("update_field"),
            json!({"baseId": "B", "tableId": "T", "fieldId": "F", "description": "", "config": {"options": []}})
        )
    );
    let long = "字".repeat(151);
    assert!(
        !b.aitable().update_field(AitableFieldUpdateOptions {
            name: Some(long),
            ..o
        })
        .await
        .ok
    );

    b.aitable().delete_field("B", "T", "F").await;
    assert_eq!(
        last(&c),
        (
            s("aitable"),
            s("delete_field"),
            json!({"baseId": "B", "tableId": "T", "fieldId": "F", "confirm": true})
        )
    );

    b.aitable().search_field_options(AitableFieldSearchOptionsOptions {
        base_id: s("B"),
        table_id: s("T"),
        field_id: s("F"),
        keyword: Some(s("高")),
        limit: Some(0),
    })
    .await;
    assert_eq!(
        last(&c),
        (
            s("aitable"),
            s("search_field_options"),
            json!({"baseId": "B", "tableId": "T", "fieldId": "F", "keyword": "高"})
        )
    );
}

#[tokio::test]
async fn field_create_composite_verifies_new_ids() {
    let (b, c) = bot(|_, t, a| match t {
        "get_fields" if a.get("fieldIds").is_none() => Ok(
            json!({"data": {"fields": [{"fieldId": "f0", "fieldName": "已有", "type": "text"}]}}),
        ),
        "get_fields" => Ok(
            json!({"data": {"fields": [{"fieldId": "f1", "fieldName": "状态", "type": "singleSelect", "config": {"options": [{"id": "o1", "name": "开"}]}}]}}),
        ),
        "create_fields" => Ok(
            json!({"data": {"results": [{"fieldName": "状态", "fieldId": "f1", "success": true}]}}),
        ),
        _ => unreachable!(),
    });
    let r = b
        .aitable().create_field(AitableFieldCreateOptions {
            base_id: s("B"),
            table_id: s("T"),
            fields: json!([{"fieldName": "状态", "type": "singleSelect", "config": {"options": [{"name": "开"}]}}]),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(tools(&c), vec!["get_fields", "create_fields", "get_fields"]);
    assert_eq!(
        nth(&c, "get_fields", 1),
        json!({"baseId": "B", "tableId": "T", "fieldIds": ["f1"]})
    );
    let d = r.data.unwrap();
    assert_eq!(d["result"]["fields"][0]["fieldId"], "f1");
    assert!(d["result"]["fields"][0]["url"]
        .as_str()
        .unwrap()
        .contains("fieldId%3Df1"));

    // 名称已存在 → 写前失败
    let (b, c) = bot(|_, _, _| {
        Ok(json!({"data": {"fields": [{"fieldId": "f0", "fieldName": "状态", "type": "text"}]}}))
    });
    let r = b
        .aitable().create_field(AitableFieldCreateOptions {
            base_id: s("B"),
            table_id: s("T"),
            fields: json!([{"fieldName": "状态", "type": "text"}]),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(tools(&c), vec!["get_fields"]);
}

#[tokio::test]
async fn field_create_atomic_single_field() {
    let (b, c) = ok_any();
    let r = b
        .aitable().create_field_atomic(AitableFieldCreateAtomicOptions {
            base_id: s("B"),
            table_id: s("T"),
            name: Some(s("优先级")),
            field_type: Some(s("singleSelect")),
            options: Some(json!([{"name": "高"}])),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        last(&c),
        (
            s("aitable"),
            s("create_fields"),
            json!({"baseId": "B", "tableId": "T", "fields": [{"fieldName": "优先级", "type": "singleSelect", "config": {"options": [{"name": "高"}]}}]})
        )
    );
    let r = b
        .aitable().create_field_atomic(AitableFieldCreateAtomicOptions {
            base_id: s("B"),
            table_id: s("T"),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
}

#[tokio::test]
async fn field_run_ai_preflight_and_receipt() {
    let (b, c) = bot(|_, t, _| match t {
        "get_fields" => {
            Ok(json!({"data": {"fields": [{"fieldId": "F1", "aiConfig": {"prompt": []}}]}}))
        }
        "run_ai_field" => Ok(
            json!({"data": {"tasks": [{"fieldId": "F1", "status": "submitted", "taskId": "K"}]}}),
        ),
        _ => unreachable!(),
    });
    let r = b
        .aitable().run_field_ai(AitableFieldRunAiOptions {
            base_id: s("B"),
            table_id: s("T"),
            field_ids: vec![s("F1")],
            record_ids: vec![s("r2,r1")],
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        last(&c),
        (
            s("aitable"),
            s("run_ai_field"),
            json!({"baseId": "B", "tableId": "T", "fieldIds": ["F1"], "recordIds": ["r1", "r2"]})
        )
    );
    assert_eq!(r.data.unwrap()["status"], "submitted");

    let (b, _) = bot(|_, t, _| match t {
        "get_fields" => Ok(json!({"data": {"fields": [{"fieldId": "F1", "aiConfig": {"x": 1}}]}})),
        _ => Ok(json!({"data": {"tasks": []}})),
    });
    let r = b
        .aitable().run_field_ai(AitableFieldRunAiOptions {
            base_id: s("B"),
            table_id: s("T"),
            field_ids: vec![s("F1")],
            ..Default::default()
        })
        .await;
    assert_eq!(
        r.error_code.as_deref(),
        Some("aitable_ai_submission_unverified")
    );
    let (b, c) = bot(|_, _, _| Ok(json!({"data": {"fields": [{"fieldId": "F1"}]}})));
    let r = b
        .aitable().run_field_ai(AitableFieldRunAiOptions {
            base_id: s("B"),
            table_id: s("T"),
            field_ids: vec![s("F1")],
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(tools(&c), vec!["get_fields"]);
}

#[tokio::test]
async fn field_ai_plugins_and_task_status_unwrap_data() {
    let (b, c) = bot(|_, _, _| Ok(json!({"data": {"plugins": []}})));
    let r = b.aitable().list_field_ai_plugins("B", "T").await;
    assert_eq!(r.data.unwrap(), json!({"plugins": []}));
    assert_eq!(
        last(&c),
        (
            s("aitable"),
            s("list_builtin_ai_field_plugins"),
            json!({"baseId": "B", "tableId": "T"})
        )
    );

    let tasks = json!([{"taskId": "K", "fieldId": "F", "recordIds": ["r1"]}]);
    let r = b.aitable().get_field_task_status("B", "T", &tasks).await;
    assert!(r.ok);
    assert_eq!(
        last(&c),
        (
            s("aitable"),
            s("get_ai_field_task_status"),
            json!({"baseId": "B", "tableId": "T", "tasks": tasks})
        )
    );
    assert!(
        !b.aitable().get_field_task_status(
            "B",
            "T",
            &json!([{"taskId": "K", "fieldId": "F", "recordIds": []}])
        )
        .await
        .ok
    );

    let (b, _) = bot(|_, _, _| Ok(json!({"success": true})));
    assert!(!b.aitable().list_field_ai_plugins("B", "T").await.ok);
}

fn status_body(state: &str, terminal: bool) -> Value {
    let mut row = json!({"taskId": "K", "fieldId": "F", "recordId": "r1", "state": state, "terminal": terminal});
    if state == "succeeded" {
        row["resultVersion"] = json!(3);
    }
    json!({"data": {
        "baseId": "B", "tableId": "T", "resultReadableVerified": false,
        "resultVersionAvailable": state == "succeeded", "terminalVerified": terminal,
        "successTerminalVerifiable": true, "queryComplete": true,
        "tasks": [{"taskId": "K", "fieldId": "F", "recordIds": ["r1"], "rows": [row], "terminalVerified": terminal}],
    }})
}

#[tokio::test]
async fn field_wait_ai_polls_until_terminal() {
    let n = Arc::new(Mutex::new(0));
    let n2 = n.clone();
    let (b, c) = bot(move |_, _, _| {
        let mut k = n2.lock().unwrap();
        *k += 1;
        Ok(if *k == 1 {
            status_body("running", false)
        } else {
            status_body("succeeded", true)
        })
    });
    let tasks = json!([{"taskId": "K", "fieldId": "F", "recordIds": ["r1"]}]);
    let r = b
        .aitable().wait_field_ai_task(AitableFieldWaitAiOptions {
            base_id: s("B"),
            table_id: s("T"),
            tasks: tasks.clone(),
            timeout: Some(Duration::from_secs(10)),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        tools(&c),
        vec!["get_ai_field_task_status", "get_ai_field_task_status"]
    );
    assert_eq!(
        nth(&c, "get_ai_field_task_status", 0),
        json!({"baseId": "B", "tableId": "T", "tasks": tasks})
    );
    let d = r.data.unwrap();
    assert_eq!(d["terminalVerified"], true);
    assert_eq!(d["resultReadableVerified"], false);
    assert_eq!(d["operation"]["state"], "terminal_results_unverified");
    assert_eq!(d["polls"], 2);

    // 失败行 → terminal failure
    let (b, _) = bot(|_, _, _| Ok(status_body("failed", true)));
    let r = b
        .aitable().wait_field_ai_task(AitableFieldWaitAiOptions {
            base_id: s("B"),
            table_id: s("T"),
            tasks: tasks.clone(),
            timeout: Some(Duration::ZERO),
            ..Default::default()
        })
        .await;
    assert_eq!(
        r.error_code.as_deref(),
        Some("aitable_ai_task_terminal_failure")
    );

    // timeout=0：只查一批，返回 pending
    let (b, c) = bot(|_, _, _| Ok(status_body("running", false)));
    let r = b
        .aitable().wait_field_ai_task(AitableFieldWaitAiOptions {
            base_id: s("B"),
            table_id: s("T"),
            tasks: tasks.clone(),
            timeout: Some(Duration::ZERO),
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    assert_eq!(tools(&c).len(), 1);
    assert_eq!(r.data.unwrap()["operation"]["state"], "pending");

    // dry_run / checkpoint 无登录身份 → 拒绝
    let (b, _) = bot_in(std::env::temp_dir(), true, |_, _, _| Ok(json!({})));
    assert!(
        !b.aitable().wait_field_ai_task(AitableFieldWaitAiOptions {
            base_id: s("B"),
            table_id: s("T"),
            tasks: tasks.clone(),
            ..Default::default()
        })
        .await
        .ok
    );
    let (b, c) = bot_in(tmpdir(), false, |_, _, _| Ok(json!({})));
    let r = b
        .aitable().wait_field_ai_task(AitableFieldWaitAiOptions {
            base_id: s("B"),
            table_id: s("T"),
            tasks,
            checkpoint: Some(s("cp.json")),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert!(c.lock().unwrap().is_empty());
}

#[tokio::test]
async fn field_group_commands() {
    let (b, c) = bot(|_, t, _| match t {
        "list_field_groups" => Ok(json!({"data": {"baseId": "B", "tableId": "T", "groups": []}})),
        "ungroup_field_group" => Ok(json!({"data": {"verificationStatus": "bogus"}})),
        _ => Ok(json!({"data": {"verificationStatus": "verified"}})),
    });
    assert!(b.aitable().list_field_groups("B", "T").await.ok);
    assert_eq!(
        last(&c),
        (
            s("aitable"),
            s("list_field_groups"),
            json!({"baseId": "B", "tableId": "T"})
        )
    );

    let r = b
        .aitable().create_field_group(AitableFieldGroupCreateOptions {
            base_id: s("B"),
            table_id: s("T"),
            name: s("地址"),
            field_ids: vec![s("F1,F2")],
            confirm_empty_group: Some(true),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        last(&c).2,
        json!({"baseId": "B", "tableId": "T", "name": "地址", "fieldIds": ["F1", "F2"], "confirmEmptyGroup": true})
    );
    assert!(
        !b.aitable().create_field_group(AitableFieldGroupCreateOptions {
            base_id: s("B"),
            table_id: s("T"),
            name: s("x"),
            field_ids: vec![s("F1,F1")],
            ..Default::default()
        })
        .await
        .ok
    );

    let up = AitableFieldGroupUpdateOptions {
        base_id: s("B"),
        table_id: s("T"),
        group_id: s("G"),
        ..Default::default()
    };
    assert!(!b.aitable().update_field_group(up.clone()).await.ok);
    assert!(
        b.aitable().update_field_group(AitableFieldGroupUpdateOptions {
            description: Some(s("")),
            ..up
        })
        .await
        .ok
    );
    assert_eq!(
        last(&c),
        (
            s("aitable"),
            s("update_field_group"),
            json!({"baseId": "B", "tableId": "T", "groupId": "G", "description": ""})
        )
    );

    let r = b.aitable().ungroup_fields("B", "T", "G").await;
    assert_eq!(r.error_code.as_deref(), Some("invalid_field_group_receipt"));
    assert_eq!(
        last(&c).2,
        json!({"baseId": "B", "tableId": "T", "groupId": "G"})
    );

    assert!(
        b.aitable().move_fields_to_group(AitableFieldGroupMoveOptions {
            base_id: s("B"),
            table_id: s("T"),
            field_ids: vec![s("F1")],
            ..Default::default()
        })
        .await
        .ok
    );
    assert_eq!(
        last(&c),
        (
            s("aitable"),
            s("move_field_group_fields"),
            json!({"baseId": "B", "tableId": "T", "fieldIds": ["F1"]})
        )
    );
    assert!(
        !b.aitable().move_fields_to_group(AitableFieldGroupMoveOptions {
            base_id: s("B"),
            table_id: s("T"),
            field_ids: vec![s("F1")],
            target_group_id: Some(s(" ")),
            ..Default::default()
        })
        .await
        .ok
    );
}

/* ------------------------------------------------------------------ */
/* 高级权限 / 角色 / 分区                                              */
/* ------------------------------------------------------------------ */

#[tokio::test]
async fn advperm_and_roles_route_through_helper() {
    let (b, c) = bot(|p, t, _| {
        if p == "aitable-helper" && t == "create_role" {
            Err(DtError::business("create_role: unknown tool"))
        } else {
            Ok(json!({"data": {"roleId": "1"}}))
        }
    });
    b.aitable().enable_advperm("B").await;
    assert_eq!(
        last(&c),
        (
            s("aitable-helper"),
            s("set_advanced_permission"),
            json!({"baseId": "B", "enabled": true})
        )
    );
    b.aitable().disable_advperm("B").await;
    assert_eq!(last(&c).2, json!({"baseId": "B", "enabled": false}));
    b.aitable().list_roles("B").await;
    assert_eq!(
        last(&c),
        (s("aitable-helper"), s("list_roles"), json!({"baseId": "B"}))
    );
    b.aitable().get_role("B", "1").await;
    assert_eq!(
        last(&c),
        (
            s("aitable-helper"),
            s("get_role"),
            json!({"baseId": "B", "roleId": "1"})
        )
    );

    let r = b
        .aitable().create_role(AitableRoleOptions {
            base_id: s("B"),
            name: Some(s("编辑")),
            sub_roles: Some(json!(
                "[{\"targetId\":\"T\",\"targetType\":\"sheet\",\"authLevel\":\"read\"}]"
            )),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let calls = c.lock().unwrap().clone();
    let n = calls.len();
    assert_eq!(
        (calls[n - 2].0.as_str(), calls[n - 1].0.as_str()),
        ("aitable-helper", "aitable")
    );
    assert_eq!(
        calls[n - 1].2,
        json!({"baseId": "B", "name": "编辑", "subRoles": [{"targetId": "T", "targetType": "sheet", "authLevel": "read"}]})
    );
    assert!(
        !b.aitable().create_role(AitableRoleOptions {
            base_id: s("B"),
            name: Some(s("x")),
            sub_roles: Some(json!({})),
            ..Default::default()
        })
        .await
        .ok
    );

    b.aitable().update_role(AitableRoleOptions {
        base_id: s("B"),
        role_id: s("1"),
        flow_type: Some(s("f")),
        ..Default::default()
    })
    .await;
    assert_eq!(
        last(&c),
        (
            s("aitable-helper"),
            s("patch_role"),
            json!({"baseId": "B", "roleId": "1", "flowType": "f"})
        )
    );
    b.aitable().delete_role("B", "1").await;
    assert_eq!(
        last(&c),
        (
            s("aitable-helper"),
            s("delete_role"),
            json!({"baseId": "B", "roleId": "1"})
        )
    );
}

#[tokio::test]
async fn role_members_copy_query() {
    let (b, c) = bot(|_, _, _| Ok(json!({"data": {"roleId": "1", "members": []}})));
    let r = b
        .aitable().add_role_members("B", "1", &json!([{"id": " u1 ", "memberType": "2"}]))
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.data.unwrap(), json!({"roleId": "1", "members": []}));
    assert_eq!(
        last(&c),
        (
            s("aitable"),
            s("add_role_members"),
            json!({"baseId": "B", "roleId": "1", "members": [{"id": "u1", "memberType": "2"}]})
        )
    );
    assert!(
        !b.aitable().add_role_members("B", "1", &json!([{"id": "u1", "memberType": 2}]))
            .await
            .ok
    );

    let o = AitableRoleMembersUpdateOptions {
        base_id: s("B"),
        role_id: s("1"),
        members: json!([]),
        default_role_mode: 1,
        default_role_id: None,
    };
    assert!(!b.aitable().update_role_members(o.clone()).await.ok);
    assert!(
        b.aitable().update_role_members(AitableRoleMembersUpdateOptions {
            default_role_id: Some(s("9")),
            ..o.clone()
        })
        .await
        .ok
    );
    assert_eq!(
        last(&c),
        (
            s("aitable"),
            s("update_role_members"),
            json!({"baseId": "B", "roleId": "1", "members": [], "defaultRoleMode": 1, "defaultRoleId": "9"})
        )
    );
    assert!(
        !b.aitable().update_role_members(AitableRoleMembersUpdateOptions {
            default_role_mode: 3,
            ..o
        })
        .await
        .ok
    );

    b.aitable().copy_role("B", "1", Some("副本")).await;
    assert_eq!(
        last(&c),
        (
            s("aitable"),
            s("copy_role"),
            json!({"baseId": "B", "sourceRoleId": "1", "name": "副本"})
        )
    );
    b.aitable().query_user_role("B", Some("123")).await;
    assert_eq!(
        last(&c),
        (
            s("aitable"),
            s("query_user_roles"),
            json!({"baseId": "B", "targetUid": "123"})
        )
    );
}

#[tokio::test]
async fn sections() {
    let (b, c) = bot(|_, t, _| match t {
        "list_nsheet_nodes" => Ok(json!({"data": {"items": [
            {"nodeId": "n1", "nodeType": "sheet", "parentSectionId": ""},
            {"nodeId": "n2", "nodeType": "section", "parentSectionId": ""},
            {"nodeId": "n3", "nodeType": "sheet", "parentSectionId": "n2"},
        ]}})),
        _ => Ok(json!({"data": {}})),
    });
    b.aitable().create_section(AitableSectionCreateOptions {
        base_id: s("B"),
        name: s("资料"),
        parent_section_id: Some(s("")),
        index: Some(-1),
    })
    .await;
    assert_eq!(
        last(&c),
        (
            s("aitable-helper"),
            s("create_section"),
            json!({"baseId": "B", "name": "资料", "parentSectionId": ""})
        )
    );
    b.aitable().rename_section("B", "S", "新").await;
    assert_eq!(
        last(&c),
        (
            s("aitable-helper"),
            s("rename_section"),
            json!({"baseId": "B", "sectionId": "S", "newName": "新"})
        )
    );
    b.aitable().delete_section("B", "S").await;
    assert_eq!(last(&c).1, "delete_section");
    b.aitable().reorder_sections("B", "S", 0).await;
    assert_eq!(
        last(&c).2,
        json!({"baseId": "B", "sectionId": "S", "targetIndex": 0})
    );
    b.aitable().list_empty_sections("B").await;
    assert_eq!(
        last(&c),
        (
            s("aitable-helper"),
            s("list_empty_sections"),
            json!({"baseId": "B"})
        )
    );
    b.aitable().move_node(AitableSectionMoveNodeOptions {
        base_id: s("B"),
        node_id: s("n1"),
        new_parent_section_id: s("n2"),
        target_index: Some(2),
    })
    .await;
    assert_eq!(
        last(&c),
        (
            s("aitable-helper"),
            s("move_nsheet_node"),
            json!({"baseId": "B", "nodeId": "n1", "newParentSectionId": "n2", "targetIndex": 2})
        )
    );

    let r = b
        .aitable().list_nodes(AitableSectionListNodesOptions {
            base_id: s("B"),
            ..Default::default()
        })
        .await;
    assert!(r.data.unwrap()["data"]["items"].is_array());
    let r = b
        .aitable().list_nodes(AitableSectionListNodesOptions {
            base_id: s("B"),
            node_type: Some(s("sheet")),
            parent_id: Some(s("")),
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        last(&c),
        (
            s("aitable-helper"),
            s("list_nsheet_nodes"),
            json!({"baseId": "B"})
        )
    );
    let d = r.data.unwrap();
    assert_eq!(d["count"], 1);
    assert_eq!(d["nodes"][0]["nodeId"], "n1");
}

#[tokio::test]
async fn dry_run_writes_are_previewed() {
    let (b, c) = bot_in(std::env::temp_dir(), true, |_, _, _| Ok(json!({})));
    let r = b.aitable().delete_base("B", None).await;
    assert!(r.ok && r.dry_run);
    assert_eq!(
        r.arguments.unwrap(),
        json!({"baseId": "B", "confirm": true})
    );
    let r = b.aitable().bootstrap_table("B", "x", &json!([])).await;
    assert!(r.dry_run);
    assert!(c.lock().unwrap().is_empty());
}

/* ------------------------------------------------------------------ */
/* 离线任务报告                                                        */
/* ------------------------------------------------------------------ */

#[tokio::test]
async fn task_report_reads_ai_wait_checkpoint() {
    let dir = tmpdir();
    let targets = json!([{"taskId": "K", "fieldId": "F", "recordIds": ["r1"]}]);
    let body = json!({
        "baseId": "B", "tableId": "T", "resultReadableVerified": false, "resultVersionAvailable": false,
        "terminalVerified": false, "queryComplete": false, "queryRetryable": true,
        "tasks": [{"taskId": "K", "fieldId": "F", "recordIds": ["r1"], "terminalVerified": false,
                   "rows": [{"taskId": "K", "fieldId": "F", "recordId": "r1", "state": "unknown", "terminal": false}]}],
    });
    let cp = json!({
        "version": 1, "kind": "ai_wait", "identity": "id1", "baseId": "B", "tableId": "T", "targets": targets,
        "progress": {"body": body, "read": {}, "exact": {}, "queried": {}},
        "metrics": {"invocations": 1, "remoteCalls": 2, "readCalls": 2, "writeCalls": 0, "requestMs": 5, "backoffMs": 1, "responseBytes": 10},
        "metricsPartial": false, "invocationComplete": true, "elapsedMs": 30,
    });
    std::fs::write(dir.join("cp.json"), cp.to_string()).unwrap();
    let (b, c) = bot_in(dir.clone(), false, |_, _, _| Ok(json!({})));
    let r = b
        .aitable().summarize_task_report(AitableTaskReportOptions {
            checkpoint: s("cp.json"),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let d = r.data.unwrap();
    assert_eq!(d["kind"], "ai_wait");
    assert_eq!(d["runId"], "K");
    assert_eq!(d["status"], "pending");
    assert_eq!(d["metricsComplete"], true);
    assert_eq!(d["inputDigest"].as_str().unwrap().len(), 64);
    assert!(c.lock().unwrap().is_empty());

    let r = b
        .aitable().summarize_task_report(AitableTaskReportOptions {
            checkpoint: s("cp.json"),
            baseline_model_metrics: Some(s("m.json")),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert!(
        !b.aitable().summarize_task_report(AitableTaskReportOptions {
            checkpoint: s("missing.json"),
            ..Default::default()
        })
        .await
        .ok
    );
}
