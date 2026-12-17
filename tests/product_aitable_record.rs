//! aitable 记录 / 附件 / 导入导出 / 查询 移植的离线测试：假 ToolCaller（内存数据表）+ 本机 HTTP 服务，不访问钉钉。
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::aitable_record::*;
use dingtalk_bot::*;
use serde_json::{json, Map, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

type Calls = Arc<Mutex<Vec<(String, String, Value)>>>;
type Extra = Box<dyn Fn(&str, &Value) -> Option<Result<Value, DtError>> + Send + Sync>;

/// 内存数据表。
#[derive(Default)]
struct Table {
    rows: Vec<(String, Map<String, Value>)>,
    next: usize,
    fields: Vec<Value>,
}

impl Table {
    fn record(&self, i: usize) -> Value {
        json!({ "recordId": self.rows[i].0, "cells": self.rows[i].1 })
    }
}

struct Fake {
    calls: Calls,
    table: Arc<Mutex<Table>>,
    extra: Extra,
}

fn handle(t: &mut Table, tool: &str, a: &Value) -> Result<Value, DtError> {
    Ok(match tool {
        "query_records" => {
            if let Some(ids) = a.get("recordIds").and_then(Value::as_array) {
                let recs: Vec<Value> = (0..t.rows.len())
                    .filter(|&i| ids.iter().any(|x| x.as_str() == Some(&t.rows[i].0)))
                    .map(|i| t.record(i))
                    .collect();
                return Ok(
                    json!({ "success": true, "data": { "records": recs, "hasMore": false } }),
                );
            }
            let mut idx: Vec<usize> = (0..t.rows.len()).collect();
            if let Some(c) = a.pointer("/filters/operands/0") {
                if c["operator"] == "eq" {
                    let (f, v) = (
                        c["operands"][0].as_str().unwrap().to_string(),
                        c["operands"][1].clone(),
                    );
                    idx.retain(|&i| t.rows[i].1.get(&f) == Some(&v));
                }
            }
            let off: usize = a
                .get("cursor")
                .and_then(Value::as_str)
                .map(|c| c.parse().unwrap())
                .unwrap_or(0);
            let lim = a.get("limit").and_then(Value::as_u64).unwrap_or(100) as usize;
            let end = (off + lim).min(idx.len());
            let recs: Vec<Value> = idx[off.min(end)..end]
                .iter()
                .map(|&i| t.record(i))
                .collect();
            let more = end < idx.len();
            let mut d = json!({ "records": recs, "hasMore": more, "totalCount": idx.len() });
            if more {
                d["nextCursor"] = json!(end.to_string());
            }
            json!({ "success": true, "data": d })
        }
        "update_records" => {
            for r in a["records"].as_array().unwrap() {
                let id = r["recordId"].as_str().unwrap();
                if let Some(row) = t.rows.iter_mut().find(|x| x.0 == id) {
                    for (k, v) in r["cells"].as_object().unwrap() {
                        row.1.insert(k.clone(), v.clone());
                    }
                }
            }
            json!({ "success": true, "data": { "updatedRecordIds": [] } })
        }
        "create_records" => {
            let mut ids = Vec::new();
            for r in a["records"].as_array().unwrap() {
                t.next += 1;
                let id = format!("new{}", t.next);
                t.rows
                    .push((id.clone(), r["cells"].as_object().unwrap().clone()));
                ids.push(id);
            }
            json!({ "success": true, "data": { "newRecordIds": ids } })
        }
        "record_upsert" => {
            let (mut created, mut updated) = (Vec::new(), Vec::new());
            for r in a["records"].as_array().unwrap() {
                match r.get("recordId").and_then(Value::as_str) {
                    Some(id) => {
                        let row = t.rows.iter_mut().find(|x| x.0 == id).unwrap();
                        for (k, v) in r["cells"].as_object().unwrap() {
                            row.1.insert(k.clone(), v.clone());
                        }
                        updated.push(id.to_string());
                    }
                    None => {
                        t.next += 1;
                        let id = format!("new{}", t.next);
                        t.rows
                            .push((id.clone(), r["cells"].as_object().unwrap().clone()));
                        created.push(id);
                    }
                }
            }
            json!({ "success": true, "data": { "createdRecordIds": created, "updatedRecordIds": updated } })
        }
        "delete_records" => {
            let ids: Vec<String> = a["recordIds"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_str().unwrap().to_string())
                .collect();
            t.rows.retain(|r| !ids.contains(&r.0));
            json!({ "success": true })
        }
        "get_fields" => json!({ "success": true, "data": { "fields": t.fields } }),
        "remove_attachments" => {
            let id = a["recordId"].as_str().unwrap_or_default();
            let (Some(f), Some(row)) =
                (a["fieldId"].as_str(), t.rows.iter_mut().find(|x| x.0 == id))
            else {
                return Ok(json!({ "success": true }));
            };
            match a.get("resourceIds").and_then(Value::as_array) {
                Some(ids) => {
                    let list = row.1[f].as_array().unwrap().clone();
                    row.1.insert(
                        f.into(),
                        json!(list
                            .into_iter()
                            .filter(|it| !ids.contains(&it["resourceId"]))
                            .collect::<Vec<_>>()),
                    );
                }
                None => {
                    row.1.insert(f.into(), json!([]));
                }
            }
            json!({ "success": true })
        }
        _ => json!({ "success": true, "data": {} }),
    })
}

impl ToolCaller for Fake {
    fn call(&self, product: &str, tool: &str, args: Value) -> ToolFuture {
        self.calls
            .lock()
            .unwrap()
            .push((product.into(), tool.into(), args.clone()));
        let r = match (self.extra)(tool, &args) {
            Some(r) => r,
            None => handle(&mut self.table.lock().unwrap(), tool, &args),
        };
        Box::pin(async move { r })
    }
}

fn tmpdir() -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "dingtalk-bot-aitable-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

struct Env {
    bot: DingTalkBot,
    calls: Calls,
    table: Arc<Mutex<Table>>,
    dir: PathBuf,
}

fn env_with(
    dry_run: bool,
    rows: Vec<(&str, Value)>,
    extra: impl Fn(&str, &Value) -> Option<Result<Value, DtError>> + Send + Sync + 'static,
) -> Env {
    let calls: Calls = Default::default();
    let mut t = Table::default();
    for (id, cells) in rows {
        t.rows
            .push((id.to_string(), cells.as_object().unwrap().clone()));
    }
    t.fields = vec![
        json!({"fieldId":"fT","fieldName":"标题","type":"text"}),
        json!({"fieldId":"fN","fieldName":"数量","type":"number"}),
        json!({"fieldId":"fA","fieldName":"附件","type":"attachment"}),
    ];
    let table = Arc::new(Mutex::new(t));
    let dir = tmpdir();
    let bot = DingTalkBot::with_caller(
        BotOptions {
            dry_run,
            cwd: dir.clone(),
            ..Default::default()
        },
        Arc::new(Fake {
            calls: calls.clone(),
            table: table.clone(),
            extra: Box::new(extra),
        }),
    );
    bot.on(|_| {});
    Env {
        bot,
        calls,
        table,
        dir,
    }
}

fn env(rows: Vec<(&str, Value)>) -> Env {
    env_with(false, rows, |_, _| None)
}

fn five() -> Vec<(&'static str, Value)> {
    vec![
        ("r1", json!({"fT":"a","fN":1})),
        ("r2", json!({"fT":"b","fN":2})),
        ("r3", json!({"fT":"c","fN":3})),
        ("r4", json!({"fT":"d","fN":4})),
        ("r5", json!({"fT":"e","fN":5})),
    ]
}

fn tools(c: &Calls) -> Vec<String> {
    c.lock().unwrap().iter().map(|x| x.1.clone()).collect()
}

fn nth(c: &Calls, tool: &str, n: usize) -> (String, Value) {
    let v = c.lock().unwrap();
    let x = v
        .iter()
        .filter(|x| x.1 == tool)
        .nth(n)
        .unwrap_or_else(|| panic!("no call #{n} to {tool}"));
    (x.0.clone(), x.2.clone())
}

fn arg(c: &Calls, tool: &str, n: usize) -> Value {
    nth(c, tool, n).1
}

/* ---------------- 本机 HTTP ---------------- */

/// PUT 接收服务：记录 (头部小写文本, 字节数)，返回 200。GET 返回 `serve` 字节。
async fn http_server(serve: Vec<u8>) -> (String, Arc<Mutex<Vec<(String, usize)>>>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let got: Arc<Mutex<Vec<(String, usize)>>> = Default::default();
    let g = got.clone();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let g = g.clone();
            let serve = serve.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let (head_end, len, head) = loop {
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
                        break (i + 4, len, head);
                    }
                };
                while buf.len() < head_end + len {
                    let n = s.read(&mut tmp).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                if head.starts_with("get") {
                    let _ = s
                        .write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", serve.len()).as_bytes())
                        .await;
                    let _ = s.write_all(&serve).await;
                } else {
                    g.lock().unwrap().push((head, buf.len() - head_end));
                    let _ = s
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                }
            });
        }
    });
    (format!("http://{addr}"), got)
}

/* ================================================================== */
/* 查询                                                                */
/* ================================================================== */

#[tokio::test]
async fn record_query_strict_pages_and_exact_ids() {
    let e = env(five());
    let r = e
        .bot
        .aitable().query_records_strict(AitableRecordQueryStrictOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            limit: Some(2),
            query: Some("kw".into()),
            field_ids: Some(vec![" fT ".into()]),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    let d = &r.data.unwrap()["data"];
    assert_eq!(d["size"], 2);
    assert_eq!(d["hasMore"], true);
    assert_eq!(d["nextCursor"], "2");
    assert_eq!(d["totalCount"], 5);
    let (p, a) = nth(&e.calls, "query_records", 0);
    assert_eq!(p, "aitable");
    assert_eq!(a["keyword"], "kw");
    assert_eq!(a["limit"], 2);
    assert_eq!(a["fieldIds"], json!(["fT"]));

    let r = e
        .bot
        .aitable().query_records_strict(AitableRecordQueryStrictOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            record_ids: Some(vec!["r3".into(), "r1".into(), "r3".into(), "zz".into()]),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    let d = &r.data.unwrap()["data"];
    assert_eq!(
        arg(&e.calls, "query_records", 1)["recordIds"],
        json!(["r1", "r3", "zz"])
    );
    assert_eq!(d["missingRecordIds"], json!(["zz"]));
    assert_eq!(d["complete"], false);
    assert_eq!(d["requestedCount"], 3);

    // 互斥与范围校验
    let bad = e
        .bot
        .aitable().query_records_strict(AitableRecordQueryStrictOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            all: true,
            cursor: Some("c".into()),
            ..Default::default()
        })
        .await;
    assert!(!bad.ok);
    let bad = e
        .bot
        .aitable().query_records_strict(AitableRecordQueryStrictOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            limit: Some(101),
            ..Default::default()
        })
        .await;
    assert!(bad.error.unwrap().contains("--limit"));
}

#[tokio::test]
async fn record_query_strict_all_exports_ndjson() {
    let e = env(five());
    let r = e
        .bot
        .aitable().query_records_strict(AitableRecordQueryStrictOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            all: true,
            limit: Some(2),
            export_output: Some("out/recs.ndjson".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    let d = r.data.unwrap();
    assert_eq!(d["recordCount"], 5);
    assert_eq!(d["format"], "ndjson");
    assert_eq!(d["sha256"].as_str().unwrap().len(), 64);
    assert_eq!(d["columns"].as_array().unwrap().len(), 3);
    let text = std::fs::read_to_string(e.dir.join("out").join("recs.ndjson")).unwrap();
    assert_eq!(text.lines().count(), 5);
    // 每页 limit=2，共 3 页
    assert_eq!(
        tools(&e.calls)
            .iter()
            .filter(|t| *t == "query_records")
            .count(),
        3
    );
    assert_eq!(arg(&e.calls, "query_records", 1)["cursor"], "2");
    // 已存在的文件不覆盖
    let again = e
        .bot
        .aitable().query_records_strict(AitableRecordQueryStrictOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            all: true,
            export_output: Some("out/recs.ndjson".into()),
            ..Default::default()
        })
        .await;
    assert!(!again.ok);
}

#[tokio::test]
async fn record_query_strict_view_and_small_page_fallback() {
    let e = env_with(false, five(), |tool, a| match tool {
        "get_views" => Some(Ok(json!({"data":{"views":[{"viewId":"V","viewType":"Grid",
            "filter":[{"operator":"eq","operands":["fT","a"]}],"sort":[{"fieldId":"fN","desc":true}]}]}}))),
        "query_records" if a["limit"] == 100 => {
            Some(Ok(json!({"success":true,"status":"success","data":{}})))
        }
        _ => None,
    });
    let r = e
        .bot
        .aitable().query_records_strict(AitableRecordQueryStrictOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            view_id: Some("V".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(arg(&e.calls, "get_views", 0)["viewIds"], json!(["V"]));
    let first = arg(&e.calls, "query_records", 0);
    assert_eq!(
        first["filters"],
        json!({"operator":"and","operands":[{"operator":"eq","operands":["fT","a"]}]})
    );
    assert_eq!(first["sort"], json!([{"fieldId":"fN","direction":"DESC"}]));
    assert!(first.get("viewId").is_none());
    // 大页旧式空对象 → 20 条小页重查
    assert_eq!(arg(&e.calls, "query_records", 1)["limit"], 20);
    assert_eq!(r.data.unwrap()["data"]["size"], 1);
}

#[tokio::test]
async fn record_query_atomic_and_fetch_all() {
    let e = env(five());
    let r = e
        .bot
        .aitable().query_records(AitableRecordQueryOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            sort: Some(json!([{"fieldId":"fN","order":"desc"}])),
            filters: Some(
                json!({"operator":"and","operands":[{"fieldId":"fT","operator":"eq","value":"c"}]}),
            ),
            limit: Some(10),
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    let a = arg(&e.calls, "query_records", 0);
    assert_eq!(a["sort"], json!([{"fieldId":"fN","direction":"desc"}]));
    assert_eq!(
        a["filters"]["operands"][0],
        json!({"operator":"eq","operands":["fT","c"]})
    );
    let r = e
        .bot
        .aitable().query_records(AitableRecordQueryOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            limit: Some(2),
            all: true,
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    let d = &r.data.unwrap()["data"];
    assert_eq!(d["fetchedCount"], 5);
    assert_eq!(d["pages"], 3);
    assert_eq!(d["complete"], true);
    let r = e
        .bot
        .aitable().query_records(AitableRecordQueryOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            limit: Some(2),
            all: true,
            page_limit: Some(1),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("record_query_incomplete"));
    assert_eq!(r.data.unwrap()["records"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn record_ids_stats_and_group_stats() {
    let e = env_with(false, vec![], |tool, _| match tool {
        "query_record_ids" => Some(Ok(
            json!({"success":true,"data":{"recordIds":["a","b"],"nextCursor":"n2"}}),
        )),
        _ => None,
    });
    let r = e.bot.aitable().list_record_ids("B", "T", Some(50), None).await;
    assert!(r.ok, "{:?}", r.error);
    let d = r.data.unwrap();
    assert_eq!(d["pagination"]["nextToken"], "n2");
    assert_eq!(d["pagination"]["endpointExhausted"], false);
    assert_eq!(
        arg(&e.calls, "query_record_ids", 0),
        json!({"baseId":"B","tableId":"T","limit":50})
    );
    assert!(!e.bot.aitable().list_record_ids("B", "T", Some(101), None).await.ok);
    assert!(
        !e.bot
            .aitable().list_record_ids("B", "T", None, Some("n2"))
            .await
            .ok,
        "未前进游标"
    );

    let r = e
        .bot
        .aitable().get_record_stats(AitableRecordStatsOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            stats: json!([{"fieldId":"fN","statsType":"SUM"}]),
            sort: Some(json!([{"fieldId":"fN","direction":"ASC"}])),
            filters: Some(
                json!({"operator":"and","operands":[{"fieldId":"fN","operator":"gt","value":0}]}),
            ),
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    let a = arg(&e.calls, "query_records_stats", 0);
    assert_eq!(a["sort"], json!(r#"[{"fieldId":"fN","direction":"ASC"}]"#));
    assert_eq!(
        a["filters"]["operands"][0],
        json!({"operator":"gt","operands":["fN",0]})
    );
    let bad = e
        .bot
        .aitable().get_record_stats(AitableRecordStatsOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            stats: json!([{"fieldId":"fN","statsType":"sum"}]),
            ..Default::default()
        })
        .await;
    assert!(bad.error.unwrap().contains("大写"));

    let r = e
        .bot
        .aitable().get_record_group_stats(AitableRecordGroupStatsOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            stats: json!([{"fieldId":"fN","statsType":"SUM"}]),
            group: Some(json!([{"fieldId":"fT"}])),
            sort: Some(json!([{"fieldId":"fT","direction":"DESC"}])),
            limit: Some(10),
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    let a = arg(&e.calls, "query_stats", 0);
    assert_eq!(a["group"], json!(r#"[{"fieldId":"fT"}]"#));
    assert_eq!(
        a["sortDsl"],
        json!(r#"[{"fieldId":"fT","direction":"DESC"}]"#)
    );
    let bad = e
        .bot
        .aitable().get_record_group_stats(AitableRecordGroupStatsOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            stats: json!([{"fieldId":"fN","statsType":"SUM"}]),
            sort: Some(json!([{"fieldId":"fT"}])),
            ..Default::default()
        })
        .await;
    assert!(!bad.ok);
}

#[tokio::test]
async fn data_query_scalar_and_grouped() {
    let e = env_with(false, vec![], |tool, _| match tool {
        "query_records_stats" => Some(Ok(
            json!({"data":{"results":[{"results":[{"fieldId":"fN","statsType":"SUM","value":15}]}]}}),
        )),
        "query_stats" => Some(Ok(
            json!({"data":{"dataVersion":3,"results":[{"groupKeys":[],"fieldStatsMap":{}}]}}),
        )),
        _ => None,
    });
    let r = e
        .bot
        .aitable().query_data(
            "B",
            "T",
            &json!({"stats":[{"fieldId":"fN","statsType":"SUM"}],"keyword":"x"}),
        )
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(r.data.unwrap()["mode"], "scalar");
    assert_eq!(arg(&e.calls, "query_records_stats", 0)["keyword"], "x");
    let r = e
        .bot
        .aitable().query_data("B", "T", &json!({"stats":[{"fieldId":"fN","statsType":"SUM"}],"group":[{"fieldId":"fT"}],"sort":[{"fieldId":"fT","direction":"asc"}]}))
        .await;
    assert!(r.ok, "{:?}", r.error);
    let d = r.data.unwrap();
    assert_eq!(d["mode"], "grouped");
    assert_eq!(d["result"]["results"], json!([]));
    let a = arg(&e.calls, "query_stats", 0);
    assert_eq!(a["group"], json!(r#"[{"fieldId":"fT"}]"#));
    assert!(a["sortDsl"].is_string());
    assert!(
        !e.bot
            .aitable().query_data("B", "T", &json!({"stats":[],"limit":1}))
            .await
            .ok
    );
}

#[tokio::test]
async fn read_batch_and_psql() {
    let e = env_with(false, vec![], |tool, a| match tool {
        "get_tables" => Some(Ok(json!({"tables":[a["tableIds"].clone()]}))),
        "otable_pg_list_tables" => Some(Ok(
            json!({"status":"success","data":[{"tableId":"t1","tableName":"项目"}]}),
        )),
        "otable_pg_execute" => Some(Ok(
            json!({"status":"success","data":{"columns":[{"columnName":"c"}],"rows":[[1]],"rowCount":1,"truncated":false}}),
        )),
        _ => None,
    });
    let reqs = json!([
        {"tool":"get_tables","arguments":{"baseId":"B","tableIds":["T1"]}},
        {"tool":"get_fields","arguments":{"baseId":"B","tableId":"T1"}}
    ]);
    let r = e.bot.aitable().batch_read("B", &reqs, Some(2)).await;
    assert!(r.ok, "{:?}", r.error);
    let d = r.data.unwrap();
    assert_eq!(d["items"][0]["tool"], "get_tables");
    assert_eq!(d["items"][1]["index"], 1);
    assert_eq!(d["requests"], 2);
    assert!(
        !e.bot
            .aitable().batch_read(
                "B",
                &json!([{"tool":"update_records","arguments":{"baseId":"B"}}]),
                None
            )
            .await
            .ok
    );
    assert!(
        !e.bot
            .aitable().batch_read(
                "B",
                &json!([{"tool":"get_base","arguments":{"baseId":"X"}}]),
                None
            )
            .await
            .ok
    );

    let r = e
        .bot
        .aitable().query_psql(AitablePsqlOptions {
            database: "B".into(),
            list: true,
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(r.data.unwrap()[0]["tableName"], "项目");
    let r = e
        .bot
        .aitable().query_psql(AitablePsqlOptions {
            database: "B".into(),
            command: Some("SELECT 1".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        arg(&e.calls, "otable_pg_execute", 0),
        json!({"baseId":"B","sql":"SELECT 1","limit":200,"timeoutSeconds":30})
    );
    let bad = e
        .bot
        .aitable().query_psql(AitablePsqlOptions {
            database: "B".into(),
            ..Default::default()
        })
        .await;
    assert!(bad.error.unwrap().contains("exactly one mode"));
}

#[tokio::test]
async fn helper_reads_route_to_aitable_helper() {
    let e = env_with(false, vec![], |tool, _| match tool {
        "get_record_share_url" => Some(Err(DtError::api("tool not found: get_record_share_url"))),
        _ => None,
    });
    let r = e
        .bot
        .aitable().query_empty_records("B", "T", Some(50), Some("c1"))
        .await;
    assert!(r.ok);
    assert_eq!(
        nth(&e.calls, "query_empty_records", 0),
        (
            "aitable-helper".into(),
            json!({"baseId":"B","tableId":"T","limit":50,"cursor":"c1"})
        )
    );
    assert!(
        !e.bot
            .aitable().query_empty_records("B", "T", Some(0), None)
            .await
            .ok
    );

    let r = e
        .bot
        .aitable().list_record_history("B", "T", "R", Some(0), Some(50))
        .await;
    assert!(r.ok);
    assert_eq!(
        nth(&e.calls, "query_record_history", 0).1,
        json!({"baseId":"B","tableId":"T","recordId":"R","offset":0,"limit":50})
    );
    assert!(
        !e.bot
            .aitable().list_record_history("B", "T", "R", None, Some(51))
            .await
            .ok
    );

    // helper 上工具不存在时回退到 aitable（同一个假调用器两次都返回不存在）
    let r = e
        .bot
        .aitable().get_record_share_urls("B", "T", &["r1,r2".into()], Some("V"))
        .await;
    assert!(!r.ok);
    assert_eq!(
        nth(&e.calls, "get_record_share_url", 0),
        (
            "aitable-helper".into(),
            json!({"baseId":"B","tableId":"T","recordIds":["r1","r2"],"viewId":"V"})
        )
    );
    assert_eq!(nth(&e.calls, "get_record_share_url", 1).0, "aitable");
    let many: Vec<String> = (0..21).map(|i| format!("r{i}")).collect();
    assert!(
        !e.bot
            .aitable().get_record_share_urls("B", "T", &many, None)
            .await
            .ok
    );
}

/* ================================================================== */
/* 写入                                                                */
/* ================================================================== */

#[tokio::test]
async fn record_update_verified_and_mismatch() {
    let e = env(five());
    let r = e
        .bot
        .aitable().update_records_verified("B", "T", &json!([{"recordId":"r1","cells":{"fT":"x","fN":null}},{"recordId":"r2","cells":{"fN":"20"}}]))
        .await;
    assert!(r.ok, "{:?} {:?}", r.error, r.data);
    let d = r.data.unwrap();
    assert_eq!(d["contractVersion"], "aitable.composite.v1");
    assert_eq!(d["status"], "success");
    assert_eq!(d["verification"]["status"], "verified");
    let w = arg(&e.calls, "update_records", 0);
    assert_eq!(w["records"][0]["cells"], json!({"fT":"x"}), "null 视为省略");
    // 字符串 "20" 读回 "20"（假表原样保存）→ 精确相等
    assert_eq!(e.table.lock().unwrap().rows[1].1["fN"], "20");

    // 写入被接受但读回不一致 → unknown，给出 nextOffset
    let e = env_with(false, five(), |tool, _| {
        (tool == "update_records").then(|| Ok(json!({"success":true})))
    });
    let r = e
        .bot
        .aitable().update_records_verified("B", "T", &json!([{"recordId":"r1","cells":{"fT":"zzz"}}]))
        .await;
    assert!(!r.ok);
    let d = r.data.unwrap();
    assert_eq!(d["status"], "unknown");
    assert_eq!(d["verification"]["status"], "failed");
    assert_eq!(d["checkpoint"]["nextOffset"], 0);
    assert!(
        tools(&e.calls).contains(&"get_fields".to_string())
            || tools(&e.calls).contains(&"query_records".to_string())
    );
    // 缺 recordId 时本地拒绝
    assert!(
        !e.bot
            .aitable().update_records_verified("B", "T", &json!([{"cells":{"fT":"a"}}]))
            .await
            .ok
    );
}

#[tokio::test]
async fn record_upsert_and_batch_create_verified() {
    let e = env(five());
    let r = e
        .bot
        .aitable().upsert_records_verified(
            "B",
            "T",
            &json!([{"recordId":"r1","cells":{"fT":"u"}},{"cells":{"fT":"new"}}]),
            None,
        )
        .await;
    assert!(r.ok, "{:?} {:?}", r.error, r.data);
    let (p, a) = nth(&e.calls, "record_upsert", 0);
    assert_eq!(p, "aitable-helper");
    assert_eq!(
        a["clientToken"].as_str().unwrap().len(),
        36,
        "含创建的批次自动生成 clientToken"
    );
    assert_eq!(r.data.unwrap()["verification"]["verifiedCount"], 2);
    assert!(
        !e.bot
            .aitable().upsert_records_verified("B", "T", &json!([{"cells":{"fT":"x"}}]), Some("bad"))
            .await
            .ok
    );

    let r = e
        .bot
        .aitable().batch_create_records(
            "B",
            "T",
            &json!([{"cells":{"fT":"c1"}},{"cells":{"fT":"c2"}}]),
        )
        .await;
    assert!(r.ok, "{:?} {:?}", r.error, r.data);
    let a = arg(&e.calls, "create_records", 0);
    assert_eq!(a["records"].as_array().unwrap().len(), 2);
    assert!(a["clientToken"].is_string());
    let d = r.data.unwrap();
    assert_eq!(d["operation"], "record_create");
    assert_eq!(
        d["knownSideEffects"][0]["recordIds"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(
        !e.bot
            .aitable().batch_create_records("B", "T", &json!([{"recordId":"r1","cells":{"fT":"c"}}]))
            .await
            .ok
    );
}

#[tokio::test]
async fn batch_create_unknown_receipt_reconciles_without_rewrite() {
    let e = env_with(false, vec![], |tool, a| match tool {
        "create_records" => Some(Err(DtError::network("timeout"))),
        "get_record_write_result" => Some(Ok(
            json!({"data":{"baseId":"B","tableId":"T","clientToken":a["clientToken"],"state":"unknown"}}),
        )),
        _ => None,
    });
    let r = e
        .bot
        .aitable().batch_create_records("B", "T", &json!([{"cells":{"fT":"c1"}}]))
        .await;
    assert!(!r.ok);
    assert_eq!(
        tools(&e.calls)
            .iter()
            .filter(|t| *t == "create_records")
            .count(),
        1,
        "不重放写入"
    );
    let d = r.data.unwrap();
    assert_eq!(d["retryable"], false);
    assert!(d["nextCommand"]
        .as_str()
        .unwrap()
        .contains("+record-write-result"));
}

#[tokio::test]
async fn record_delete_verified_and_dry_run() {
    let e = env(five());
    let r = e
        .bot
        .aitable().delete_records_verified("B", "T", &["r2".into(), "r9".into()])
        .await;
    assert!(r.ok, "{:?} {:?}", r.error, r.data);
    assert_eq!(
        arg(&e.calls, "delete_records", 0),
        json!({"baseId":"B","tableId":"T","recordIds":["r2"],"confirm":true})
    );
    let d = r.data.unwrap();
    assert_eq!(d["result"]["deletedCount"], 1);
    assert_eq!(d["resolved"]["missingRecordIds"], json!(["r9"]));
    assert_eq!(e.table.lock().unwrap().rows.len(), 4);

    let e = env_with(true, five(), |_, _| None);
    let r = e
        .bot
        .aitable().delete_records_verified("B", "T", &["r1".into()])
        .await;
    assert!(r.ok && r.dry_run);
    assert_eq!(r.data.unwrap()["status"], "planned");
    assert!(tools(&e.calls).is_empty());
}

#[tokio::test]
async fn record_bulk_patch_selects_then_updates() {
    let e = env(five());
    let r = e
        .bot
        .aitable().bulk_patch_records(AitableRecordBulkPatchOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            patch: json!({"fN":9}),
            filters: Some(
                json!({"operator":"and","operands":[{"operator":"eq","operands":["fT","b"]}]}),
            ),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?} {:?}", r.error, r.data);
    assert_eq!(
        arg(&e.calls, "update_records", 0)["records"],
        json!([{"recordId":"r2","cells":{"fN":9}}])
    );
    assert_eq!(r.data.unwrap()["operation"], "record_bulk_patch");
    let none = e
        .bot
        .aitable().bulk_patch_records(AitableRecordBulkPatchOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            patch: json!({"fN":1}),
            ..Default::default()
        })
        .await;
    assert!(none.error.unwrap().contains("必须显式提供"));
    let over = e
        .bot
        .aitable().bulk_patch_records(AitableRecordBulkPatchOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            patch: json!({"fN":1}),
            all: true,
            max_matches: Some(2),
            ..Default::default()
        })
        .await;
    assert!(!over.ok, "超过 max_matches 写前停止");
}

#[tokio::test]
async fn record_upsert_by_key_create_and_update() {
    let e = env(five());
    let r = e
        .bot
        .aitable().upsert_records_by_key(AitableRecordUpsertByKeyOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            key_field_id: "fT".into(),
            key_value: json!("K-1"),
            cells: json!({"fN":7}),
        })
        .await;
    assert!(r.ok, "{:?} {:?}", r.error, r.data);
    let q = arg(&e.calls, "query_records", 0);
    assert_eq!(q["limit"], 2);
    assert_eq!(
        q["filters"],
        json!({"operator":"and","operands":[{"operator":"eq","operands":["fT","K-1"]}]})
    );
    assert_eq!(
        arg(&e.calls, "create_records", 0)["records"],
        json!([{"cells":{"fN":7,"fT":"K-1"}}])
    );
    assert_eq!(r.data.unwrap()["result"]["action"], "create");

    let r = e
        .bot
        .aitable().upsert_records_by_key(AitableRecordUpsertByKeyOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            key_field_id: "fT".into(),
            key_value: json!("c"),
            cells: json!({"fN":33}),
        })
        .await;
    assert!(r.ok, "{:?} {:?}", r.error, r.data);
    assert_eq!(
        arg(&e.calls, "update_records", 0)["records"][0]["recordId"],
        "r3"
    );
    assert_eq!(r.data.unwrap()["verification"]["status"], "verified");
    let conflict = e
        .bot
        .aitable().upsert_records_by_key(AitableRecordUpsertByKeyOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            key_field_id: "fT".into(),
            key_value: json!("c"),
            cells: json!({"fT":"other"}),
        })
        .await;
    assert_eq!(conflict.error_code.as_deref(), Some("key_value_conflict"));
}

#[tokio::test]
async fn record_write_result_states() {
    let tok = "123e4567-e89b-42d3-a456-426614174000";
    let e = env_with(false, vec![], move |tool, a| match tool {
        "get_record_write_result" if a["baseId"] == "B" => Some(Ok(
            json!({"data":{"baseId":"B","tableId":"T","clientToken":tok,"state":"applied","recordIds":["n1"]}}),
        )),
        "get_record_write_result" if a["baseId"] == "U" => Some(Ok(
            json!({"data":{"baseId":"U","tableId":"T","clientToken":tok,"state":"unknown"}}),
        )),
        "get_record_write_result" => Some(Ok(
            json!({"data":{"baseId":"other","tableId":"T","clientToken":tok,"state":"applied","recordIds":["n1"]}}),
        )),
        _ => None,
    });
    let r = e.bot.aitable().get_write_result("B", "T", tok).await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        arg(&e.calls, "get_record_write_result", 0),
        json!({"baseId":"B","tableId":"T","clientToken":tok})
    );
    let r = e.bot.aitable().get_write_result("U", "T", tok).await;
    assert!(r.ok);
    assert_eq!(r.error_code.as_deref(), Some("pending"));
    let r = e.bot.aitable().get_write_result("X", "T", tok).await;
    assert_eq!(r.error_code.as_deref(), Some("invalid_record_write_result"));
    assert!(!e.bot.aitable().get_write_result("B", "T", "nope").await.ok);
}

#[tokio::test]
async fn primary_doc_commands() {
    let e = env_with(false, five(), |tool, _| match tool {
        "get_fields" => Some(Ok(
            json!({"data":{"fields":[{"fieldId":"fP","fieldName":"文档","type":"primaryDoc"}]}}),
        )),
        "get_cell_doc" => Some(Err(DtError::api("tool not found"))),
        "get_base_primary_doc_id" => Some(Ok(json!({"data":{"nodeId":"node1"}}))),
        _ => None,
    });
    let r = e
        .bot
        .aitable().get_record_primary_doc_strict("B", "T", "r1")
        .await;
    assert!(r.ok, "{:?}", r.error);
    let d = r.data.unwrap();
    assert_eq!(d["status"], "associated");
    assert_eq!(d["nodeId"], "node1");
    assert_eq!(arg(&e.calls, "query_records", 0)["fieldIds"], json!(["fP"]));
    let r = e.bot.aitable().get_record_primary_doc("B", "T", "r1").await;
    assert!(r.ok);
    assert_eq!(
        arg(&e.calls, "get_base_primary_doc_id", 1),
        json!({"baseId":"B","tableId":"T","recordId":"r1"})
    );
    let missing = e
        .bot
        .aitable().get_record_primary_doc_strict("B", "T", "nope")
        .await;
    assert_eq!(missing.error_code.as_deref(), Some("RESOURCE_NOT_FOUND"));

    let r = e
        .bot
        .aitable().create_record_primary_doc("B", "T", "fP", "r1", Some("名"), None)
        .await;
    assert!(r.ok);
    assert_eq!(
        arg(&e.calls, "create_cell_doc", 0),
        json!({"baseId":"B","tableId":"T","fieldId":"fP","recordId":"r1","docName":"名"})
    );
}

#[tokio::test]
async fn atomic_record_writes() {
    let e = env(five());
    let r = e
        .bot
        .aitable().create_record(
            "B",
            "T",
            &json!([{"cells":{"fT":"a"}}]),
            Some("123e4567-e89b-42d3-a456-426614174000"),
        )
        .await;
    assert!(r.ok);
    assert_eq!(
        arg(&e.calls, "create_records", 0)["clientToken"],
        "123e4567-e89b-42d3-a456-426614174000"
    );
    assert_eq!(r.data.unwrap()["data"]["createdRecordIds"], json!(["new1"]));
    assert!(
        !e.bot
            .aitable().create_record("B", "T", &json!({"cells":{}}), None)
            .await
            .ok
    );

    let r = e
        .bot
        .aitable().create_sub_record(AitableRecordCreateSubOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            parent_record_id: "r1".into(),
            records: json!([{"cells":{"fT":"子"}}]),
            view_id: Some("V".into()),
            client_token: None,
        })
        .await;
    assert!(r.ok);
    assert_eq!(
        arg(&e.calls, "create_sub_records", 0),
        json!({"baseId":"B","tableId":"T","parentRecordId":"r1","records":[{"cells":{"fT":"子"}}],"viewId":"V"})
    );

    assert!(
        e.bot
            .aitable().update_record("B", "T", &json!([{"recordId":"r1","cells":{"fT":"z"}}]))
            .await
            .ok
    );
    assert_eq!(
        arg(&e.calls, "update_records", 0)["records"][0]["recordId"],
        "r1"
    );

    assert!(
        e.bot
            .aitable().delete_record("B", "T", &["r1, r2".into()])
            .await
            .ok
    );
    assert_eq!(
        arg(&e.calls, "delete_records", 0),
        json!({"baseId":"B","tableId":"T","recordIds":["r1","r2"],"confirm":true})
    );

    assert!(
        e.bot
            .aitable().batch_update_records("B", "T", &["r3".into(), "r4".into()], &json!({"fN":0}))
            .await
            .ok
    );
    assert_eq!(
        arg(&e.calls, "update_records", 1)["records"],
        json!([{"recordId":"r3","cells":{"fN":0}},{"recordId":"r4","cells":{"fN":0}}])
    );
    assert!(
        !e.bot
            .aitable().batch_update_records("B", "T", &["r3".into()], &json!({}))
            .await
            .ok
    );

    let r = e
        .bot
        .aitable().upsert_records("B", "T", &json!([{"cells":{"fT":"u"}}]), None)
        .await;
    assert!(r.ok);
    assert_eq!(nth(&e.calls, "record_upsert", 0).0, "aitable-helper");

    // dry_run：不调用，返回参数
    let e = env_with(true, vec![], |_, _| None);
    let r = e.bot.aitable().delete_record("B", "T", &["r1".into()]).await;
    assert!(r.dry_run);
    assert_eq!(r.arguments.unwrap()["confirm"], true);
    assert!(tools(&e.calls).is_empty());
}

/* ================================================================== */
/* 附件                                                                */
/* ================================================================== */

#[tokio::test]
async fn attachment_atomic_commands() {
    let e = env(vec![]);
    let r = e
        .bot
        .aitable().upload_attachment("B", "a.png", 1024, Some("image/png"))
        .await;
    assert!(r.ok);
    assert_eq!(
        arg(&e.calls, "prepare_attachment_upload", 0),
        json!({"baseId":"B","fileName":"a.png","size":1024,"mimeType":"image/png"})
    );
    assert!(
        !e.bot
            .aitable().upload_attachment("B", "a.png", 0, None)
            .await
            .ok
    );

    let r = e
        .bot
        .aitable().remove_attachment("B", "T", "R", None, Some(&["res1".into()]))
        .await;
    assert!(r.ok);
    assert_eq!(
        arg(&e.calls, "remove_attachments", 0),
        json!({"baseId":"B","tableId":"T","recordId":"R","resourceIds":["res1"]})
    );
    assert!(
        !e.bot
            .aitable().remove_attachment("B", "T", "R", None, None)
            .await
            .ok
    );
}

#[tokio::test]
async fn attachment_put_uploads_and_verifies() {
    let (base_url, got) = http_server(vec![]).await;
    let url = format!("{base_url}/up");
    let e = env_with(
        false,
        vec![("r1", json!({"fA":[{"fileToken":"old","name":"x.txt"}]}))],
        move |tool, a| match tool {
            "prepare_attachment_upload" => Some(Ok(
                json!({"data":{"uploadUrl":url,"fileToken":format!("tok-{}", a["fileName"].as_str().unwrap()),
            "uploadHeaders":{"Content-Type":"text/plain","X-Sig":"s1"}}}),
            )),
            _ => None,
        },
    );
    std::fs::write(e.dir.join("a.txt"), b"hello").unwrap();
    let r = e
        .bot
        .aitable().put_attachment(AitableAttachmentPutOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            record_id: "r1".into(),
            field_id: "fA".into(),
            file: "a.txt".into(),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?} {:?}", r.error, r.data);
    assert_eq!(
        arg(&e.calls, "prepare_attachment_upload", 0),
        json!({"baseId":"B","fileName":"a.txt","size":5,"mimeType":"text/plain; charset=utf-8"})
    );
    let puts = got.lock().unwrap().clone();
    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0].1, 5);
    assert!(puts[0].0.contains("x-sig: s1"));
    assert_eq!(
        arg(&e.calls, "update_records", 0)["records"][0]["cells"]["fA"],
        json!([{"fileToken":"old"},{"fileToken":"tok-a.txt"}])
    );
    let d = r.data.unwrap();
    assert_eq!(d["result"]["fileToken"], "tok-a.txt");
    assert_eq!(d["result"]["attachmentCount"], 2);
    // 工作目录外的文件被拒绝
    let bad = e
        .bot
        .aitable().put_attachment(AitableAttachmentPutOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            record_id: "r1".into(),
            field_id: "fA".into(),
            file: "../x.txt".into(),
            ..Default::default()
        })
        .await;
    assert!(!bad.ok);
}

#[tokio::test]
async fn attachment_remove_verified_by_name() {
    let e = env(vec![(
        "r1",
        json!({"fA":[{"name":"a.txt","resourceId":"res1"},{"name":"b.txt","resourceId":"res2"}]}),
    )]);
    let r = e
        .bot
        .aitable().remove_attachment_verified(AitableAttachmentRemoveOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            record_id: "r1".into(),
            field_id: "fA".into(),
            remove_name: Some("a.txt".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?} {:?}", r.error, r.data);
    assert_eq!(
        arg(&e.calls, "remove_attachments", 0),
        json!({"baseId":"B","tableId":"T","recordId":"r1","fieldId":"fA","resourceIds":["res1"]})
    );
    assert_eq!(r.data.unwrap()["result"]["attachmentCount"], 1);
    let two = e
        .bot
        .aitable().remove_attachment_verified(AitableAttachmentRemoveOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            record_id: "r1".into(),
            field_id: "fA".into(),
            remove_name: Some("b.txt".into()),
            clear_all: true,
            ..Default::default()
        })
        .await;
    assert!(!two.ok, "选择器必须三选一");
}

#[tokio::test]
async fn record_download_attachment_checks_size_and_hash() {
    let (base_url, _) = http_server(b"abcdef".to_vec()).await;
    let e = env(vec![(
        "r1",
        json!({"fA":[{"name":"f.bin","resourceId":"res1","size":6,"url":format!("{base_url}/f.bin")}]}),
    )]);
    let r = e
        .bot
        .aitable().download_record_attachment("B", "T", "r1", "fA", "res1", "dl/f.bin")
        .await;
    assert!(r.ok, "{:?}", r.error);
    let d = r.data.unwrap();
    assert_eq!(d["sizeBytes"], 6);
    assert_eq!(
        d["sha256"],
        "bef57ec7f53a6d40beb640a780a639c83bc29ac8a9816f1fc6c5c6dcd93c4721"
    );
    assert_eq!(
        std::fs::read(e.dir.join("dl").join("f.bin")).unwrap(),
        b"abcdef"
    );
    assert_eq!(
        arg(&e.calls, "query_records", 0)["recordIds"],
        json!(["r1"])
    );
    let missing = e
        .bot
        .aitable().download_record_attachment("B", "T", "r1", "fA", "nope", "x.bin")
        .await;
    assert_eq!(missing.error_code.as_deref(), Some("attachment_not_found"));
}

/* ================================================================== */
/* 导入导出                                                            */
/* ================================================================== */

#[tokio::test]
async fn export_data_continues_pending_task() {
    let e = env_with(false, vec![], |tool, a| match tool {
        "export_data" if a.get("taskId").is_none() => {
            Some(Ok(json!({"data":{"status":"pending","taskId":"t1"}})))
        }
        "export_data" => Some(Ok(
            json!({"data":{"status":"success","downloadUrl":"https://x/f.xlsx","fileName":"f.xlsx"}}),
        )),
        _ => None,
    });
    let r = e
        .bot
        .aitable().export_data(AitableExportDataOptions {
            base_id: "B".into(),
            scope: Some("table".into()),
            format: Some("excel".into()),
            table_id: Some("T".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(r.data.unwrap()["data"]["fileName"], "f.xlsx");
    assert_eq!(
        arg(&e.calls, "export_data", 0),
        json!({"baseId":"B","scope":"table","format":"excel","tableId":"T","timeoutMs":5000})
    );
    assert_eq!(
        arg(&e.calls, "export_data", 1),
        json!({"baseId":"B","taskId":"t1","timeoutMs":5000})
    );
    let bad = e
        .bot
        .aitable().export_data(AitableExportDataOptions {
            base_id: "B".into(),
            scope: Some("table".into()),
            format: Some("excel".into()),
            ..Default::default()
        })
        .await;
    assert!(!bad.ok);
    let bad = e
        .bot
        .aitable().export_data(AitableExportDataOptions {
            base_id: "B".into(),
            task_id: Some("t".into()),
            scope: Some("all".into()),
            ..Default::default()
        })
        .await;
    assert!(bad.error.unwrap().contains("mutually exclusive"));
}

#[tokio::test]
async fn import_upload_and_import_data_status() {
    let e = env_with(false, vec![], |tool, a| match tool {
        "import_data" if a["importId"] == "P" => Some(Ok(
            json!({"success":true,"data":{"status":"pending","taskId":"x"}}),
        )),
        "import_data" if a["importId"] == "F" => {
            Some(Ok(json!({"success":true,"data":{"status":"all_fail"}})))
        }
        "import_data" => Some(Ok(
            json!({"success":true,"data":{"status":"success","tableIds":["t1"]}}),
        )),
        _ => None,
    });
    let r = e
        .bot
        .aitable().create_import_upload("B", "d.xlsx", 2048, Some(&["表1".into()]))
        .await;
    assert!(r.ok);
    assert_eq!(
        arg(&e.calls, "prepare_import_upload", 0),
        json!({"baseId":"B","fileName":"d.xlsx","fileSize":2048,"tableNames":["表1"]})
    );
    assert!(!e.bot.aitable().create_import_upload("B", "d.xlsx", 0, None).await.ok);

    let r = e
        .bot
        .aitable().import_data(AitableImportDataOptions {
            import_id: "OK".into(),
            table_id: Some("T".into()),
            header_row: Some(2),
            field_mapping: Some(json!({"标题":"Title"})),
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    assert_eq!(
        arg(&e.calls, "import_data", 0),
        json!({"importId":"OK","tableId":"T","headerRow":2,"fieldMapping":{"标题":"Title"}})
    );
    assert_eq!(r.data.unwrap()["tableIds"], json!(["t1"]));
    let p = e
        .bot
        .aitable().import_data(AitableImportDataOptions {
            import_id: "P".into(),
            ..Default::default()
        })
        .await;
    assert!(p.ok);
    assert_eq!(p.error_code.as_deref(), Some("pending"));
    let f = e
        .bot
        .aitable().import_data(AitableImportDataOptions {
            import_id: "F".into(),
            ..Default::default()
        })
        .await;
    assert!(!f.ok);
    assert_eq!(f.error_code.as_deref(), Some("import_task_failed"));
}

#[tokio::test]
async fn import_file_resume_and_untrusted_upload() {
    let e = env_with(false, vec![], |tool, _| match tool {
        "import_data" => Some(Ok(
            json!({"success":true,"data":{"status":"success","tableId":"t9","uploadUrl":"https://secret"}}),
        )),
        "prepare_import_upload" => Some(Ok(
            json!({"data":{"uploadUrl":"https://evil.example.com/x.csv","importId":"I1"}}),
        )),
        _ => None,
    });
    let r = e
        .bot
        .aitable().import_file(AitableImportFileOptions {
            resume_import_id: Some("I0".into()),
            timeout: Some(60),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?} {:?}", r.error, r.data);
    assert_eq!(
        arg(&e.calls, "import_data", 0),
        json!({"importId":"I0","timeout":60})
    );
    let d = r.data.unwrap();
    assert_eq!(d["result"]["tableId"], "t9");
    assert_eq!(d["result"]["response"]["data"]["uploadUrl"], "<redacted>");

    std::fs::write(e.dir.join("d.csv"), b"a,b\n1,2\n").unwrap();
    let r = e
        .bot
        .aitable().import_file(AitableImportFileOptions {
            base_id: Some("B".into()),
            file: Some("d.csv".into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(
        arg(&e.calls, "prepare_import_upload", 0),
        json!({"baseId":"B","fileName":"d.csv","fileSize":8})
    );
    assert_eq!(r.data.unwrap()["status"], "partial_success");
    assert_eq!(
        tools(&e.calls)
            .iter()
            .filter(|t| *t == "import_data")
            .count(),
        1,
        "未上传成功不触发导入"
    );
    let bad = e
        .bot
        .aitable().import_file(AitableImportFileOptions {
            base_id: Some("B".into()),
            file: Some("d.csv".into()),
            header_row: Some(2),
            ..Default::default()
        })
        .await;
    assert!(bad.error.unwrap().contains("CSV"));
    let bad = e
        .bot
        .aitable().import_file(AitableImportFileOptions {
            resume_import_id: Some("I".into()),
            table_id: Some("T".into()),
            ..Default::default()
        })
        .await;
    assert!(!bad.ok);
}

/* ================================================================== */
/* 评论                                                                */
/* ================================================================== */

#[tokio::test]
async fn comment_commands() {
    let item = json!({"topicId":"tp","commentKey":"ck","content":"hi","createTime":1});
    let it = item.clone();
    let e = env_with(false, vec![], move |tool, _| match tool {
        "list_comments" => Some(Ok(
            json!({"success":true,"data":{"comments":[it.clone()],"hasMore":true,"nextToken":"n2"}}),
        )),
        "create_comment" | "reply_comment" | "update_comment" | "delete_comment" => {
            Some(Ok(json!({"success":true,"data":it.clone()})))
        }
        _ => None,
    });
    let r = e.bot.aitable().list_comments("B", "T", "R", None, None).await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        arg(&e.calls, "list_comments", 0),
        json!({"baseId":"B","tableId":"T","recordId":"R","pageSize":50})
    );
    assert_eq!(r.data.unwrap()["pagination"]["nextToken"], "n2");
    assert!(
        !e.bot
            .aitable().list_comments("B", "T", "R", Some(0), None)
            .await
            .ok
    );
    assert!(
        !e.bot
            .aitable().list_comments("B", "T", "R", None, Some("n2"))
            .await
            .ok,
        "未前进的 nextToken"
    );

    let base = AitableCommentWriteOptions {
        base_id: "B".into(),
        table_id: "T".into(),
        record_id: "R".into(),
        ..Default::default()
    };
    let r = e
        .bot
        .aitable().create_comment(AitableCommentWriteOptions {
            content: Some("请确认".into()),
            ..base.clone()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        arg(&e.calls, "create_comment", 0)["richContent"],
        json!([{"type":"text","text":"请确认"}])
    );
    assert_eq!(r.data.unwrap(), item);

    let r = e
        .bot
        .aitable().reply_comment(AitableCommentWriteOptions {
            topic_id: Some("tp".into()),
            comment_key: Some("ck".into()),
            rich_content: Some(
                json!([{"type":"mention","userId":"u1"},{"type":"text","text":" ok"}]),
            ),
            ..base.clone()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    let a = arg(&e.calls, "reply_comment", 0);
    assert_eq!(a["replyCommentKey"], "ck");
    assert_eq!(a["topicId"], "tp");

    let r = e
        .bot
        .aitable().update_comment(AitableCommentWriteOptions {
            topic_id: Some("tp".into()),
            comment_key: Some("ck".into()),
            content: Some("改".into()),
            ..base.clone()
        })
        .await;
    assert!(r.ok);
    assert_eq!(arg(&e.calls, "update_comment", 0)["commentKey"], "ck");

    let both = e
        .bot
        .aitable().create_comment(AitableCommentWriteOptions {
            content: Some("a".into()),
            rich_content: Some(json!([{"type":"text","text":"b"}])),
            ..base.clone()
        })
        .await;
    assert!(!both.ok);

    let r = e
        .bot
        .aitable().delete_comment("B", "T", "R", "tp", "ck")
        .await;
    assert!(r.ok);
    assert_eq!(
        arg(&e.calls, "delete_comment", 0),
        json!({"baseId":"B","tableId":"T","recordId":"R","topicId":"tp","commentKey":"ck"})
    );
}
