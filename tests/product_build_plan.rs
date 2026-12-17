//! `aitable().run_build_plan` / `aitable().verify_build_plan`（dws `aitable +build-plan` / `+build-plan-verify`）
//! 的离线测试：假 ToolCaller，计划和检查点写在临时目录里。
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::aitable_base::AitableBuildPlanOptions;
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
        self.calls.lock().unwrap().push((product.into(), tool.into(), args.clone()));
        let r = (self.respond)(tool, &args);
        Box::pin(async move { r })
    }
}

fn workdir() -> PathBuf {
    let d = std::env::temp_dir().join(format!("dingtalk-bot-build-plan-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn bot(dir: &Path, dry_run: bool, f: impl Fn(&str, &Value) -> Result<Value, DtError> + Send + Sync + 'static) -> (DingTalkBot, Calls) {
    let calls: Calls = Default::default();
    let b = DingTalkBot::with_caller(
        BotOptions { dry_run, cwd: dir.to_path_buf(), ..Default::default() },
        Arc::new(Mock { calls: calls.clone(), respond: Box::new(f) }),
    );
    b.set_user(Some(UserInfo { user_id: Some("u1".into()), name: None, corp_id: Some("c1".into()), corp_name: None }));
    b.on(|_| {});
    (b, calls)
}

fn tools(c: &Calls) -> Vec<String> {
    c.lock().unwrap().iter().map(|x| x.1.clone()).collect()
}

fn write_plan(dir: &Path, plan: &Value) -> String {
    std::fs::write(dir.join("plan.json"), serde_json::to_vec_pretty(plan).unwrap()).unwrap();
    "plan.json".into()
}

fn opts(plan: &str) -> AitableBuildPlanOptions {
    AitableBuildPlanOptions { plan: plan.into(), checkpoint: "cp.json".into(), ..Default::default() }
}

/// 两步计划：建表（含一个字段）→ 用 fieldBindings 和 $ref 往新表写两条记录。
fn two_step_plan() -> Value {
    json!({
        "version": 1, "baseId": "B",
        "steps": [
            {
                "id": "t1", "tool": "create_table",
                "arguments": { "baseId": "B", "tableName": "任务", "fields": [{ "fieldName": "标题", "type": "text" }] },
                "verify": { "tool": "get_tables", "arguments": { "baseId": "B" },
                            "expected": { "data": { "tables": [{ "tableId": { "$ref": "t1.tableId" }, "tableName": "任务" }] } } }
            },
            {
                "id": "r1", "dependsOn": ["t1"], "tool": "create_records",
                "fieldBindings": { "标题": { "$ref": "t1.fieldsByName.标题" } },
                "arguments": { "baseId": "B", "tableId": { "$ref": "t1.tableId" },
                               "records": [{ "cells": { "标题": "写周报" } }, { "cells": { "标题": "评审" } }] },
                "verify": { "tool": "query_records", "arguments": { "baseId": "B", "tableId": { "$ref": "t1.tableId" } },
                            "expected": { "data": { "records": [{ "cells": { "标题": "写周报" } }, { "cells": { "标题": "评审" } }] } } }
            }
        ]
    })
}

/// 按工具返回一个“正常”的后端；`records_ok=false` 时回读的记录值不对。
fn backend(records_ok: Arc<Mutex<bool>>) -> impl Fn(&str, &Value) -> Result<Value, DtError> + Send + Sync + 'static {
    move |tool, args| {
        Ok(match tool {
            "create_table" => json!({ "data": { "baseId": "B", "tableId": "T9" } }),
            "get_tables" => json!({ "data": { "baseId": "B", "tables": [{ "tableId": "T9", "tableName": "任务" }] } }),
            "get_fields" => json!({ "data": { "baseId": "B", "tableId": "T9", "fields": [{ "fieldId": "F1", "fieldName": "标题", "type": "text" }] } }),
            "create_records" => {
                assert_eq!(args["tableId"], "T9", "$ref 绑定成新表 ID");
                assert!(args["records"][0]["cells"].get("F1").is_some(), "逻辑字段名换成真实字段 ID");
                assert!(args["clientToken"].as_str().is_some_and(|t| !t.is_empty()));
                json!({ "data": { "baseId": "B", "tableId": "T9", "newRecordIds": ["R1", "R2"] } })
            }
            "query_records" => {
                let second = if *records_ok.lock().unwrap() { "评审" } else { "错的值" };
                json!({ "data": { "baseId": "B", "tableId": "T9", "records": [
                    { "recordId": "R1", "cells": { "F1": "写周报" } },
                    { "recordId": "R2", "cells": { "F1": second } }
                ] } })
            }
            other => panic!("unexpected tool {other}"),
        })
    }
}

fn checkpoint(dir: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(dir.join("cp.json")).unwrap()).unwrap()
}

#[tokio::test]
async fn full_run_binds_refs_and_verifies_every_step() {
    let dir = workdir();
    let plan = write_plan(&dir, &two_step_plan());
    let (b, calls) = bot(&dir, false, backend(Arc::new(Mutex::new(true))));
    let r = b.aitable().run_build_plan(opts(&plan)).await;
    assert!(r.ok, "{:?} {:?}", r.error, r.data);
    assert_eq!(r.data.as_ref().unwrap()["status"], "verified");
    assert_eq!(tools(&calls), ["create_table", "get_tables", "get_fields", "create_records", "query_records"]);
    let cp = checkpoint(&dir);
    assert_eq!(cp["status"], "verified");
    assert_eq!(cp["steps"][0]["resources"]["fieldsByName"]["标题"], "F1");
    assert_eq!(cp["metrics"]["writeCalls"], 2);
    assert_eq!(cp["calls"].as_array().unwrap().len(), 5);
    assert!(!dir.join("cp.json.lock").exists(), "结束后释放锁");

    // 检查点能被离线报告读取
    let rep = b.aitable().summarize_task_report(dingtalk_bot::products::aitable_base::AitableTaskReportOptions { checkpoint: "cp.json".into(), ..Default::default() }).await;
    assert!(rep.ok, "{:?}", rep.error);
    assert_eq!(rep.data.unwrap()["kind"], "build_plan");

    // 新任务拒绝覆盖已有检查点
    let again = b.aitable().run_build_plan(opts(&plan)).await;
    assert!(!again.ok && again.error.unwrap().contains("拒绝覆盖"));
}

#[tokio::test]
async fn mismatch_marks_unknown_then_verify_only_rechecks_without_writing() {
    let dir = workdir();
    let plan = write_plan(&dir, &two_step_plan());
    let good = Arc::new(Mutex::new(false));
    let (b, calls) = bot(&dir, false, backend(good.clone()));
    let r = b.aitable().run_build_plan(opts(&plan)).await;
    assert!(!r.ok);
    let d = r.data.unwrap();
    assert_eq!(d["result"]["status"], "unknown");
    assert_eq!(d["result"]["steps"][0]["status"], "verified");
    assert_eq!(d["result"]["steps"][1]["status"], "unknown");
    assert_eq!(d["checkpoint"], "cp.json");

    // 远端数据其实已经正确：只读续验通过，且不发任何写入
    *good.lock().unwrap() = true;
    let n = calls.lock().unwrap().len();
    let v = b.aitable().verify_build_plan(opts(&plan)).await;
    assert!(v.ok, "{:?} {:?}", v.error, v.data);
    assert_eq!(v.data.unwrap()["status"], "verified");
    let after: Vec<String> = tools(&calls)[n..].to_vec();
    assert!(after.iter().all(|t| !t.starts_with("create_")), "续验不写入: {after:?}");
    assert_eq!(checkpoint(&dir)["metrics"]["invocations"], 2);
}

#[tokio::test]
async fn resume_skips_verified_and_writes_remaining() {
    let dir = workdir();
    let mut p = two_step_plan();
    let plan = write_plan(&dir, &p);
    // 第一次只让第一步成功：第二步的写入失败且没有回执
    let (b, _) = bot(&dir, false, |tool, args| {
        if tool == "create_records" {
            return Err(DtError::api("网关 502"));
        }
        backend(Arc::new(Mutex::new(true)))(tool, args)
    });
    let r = b.aitable().run_build_plan(opts(&plan)).await;
    assert!(!r.ok);
    assert_eq!(checkpoint(&dir)["steps"][1]["status"], "unknown");

    // 结果未知的步骤不会被 resume 重新写入，只按原 clientToken 对账；对账仍未知就停下
    let applied = Arc::new(Mutex::new(false));
    let a2 = applied.clone();
    let (b2, calls2) = bot(&dir, false, move |tool, args| {
        if tool == "get_record_write_result" {
            let mut body = json!({ "baseId": "B", "tableId": "T9", "clientToken": args["clientToken"], "state": "unknown" });
            if *a2.lock().unwrap() {
                body["state"] = json!("applied");
                body["recordIds"] = json!(["R1", "R2"]);
            }
            return Ok(json!({ "data": body }));
        }
        backend(Arc::new(Mutex::new(true)))(tool, args)
    });
    let r = b2.aitable().run_build_plan(AitableBuildPlanOptions { resume: true, ..opts(&plan) }).await;
    assert!(!r.ok);
    assert!(!tools(&calls2).contains(&"create_records".to_string()), "{:?}", tools(&calls2));
    assert_eq!(tools(&calls2).last().map(String::as_str), Some("get_record_write_result"));

    // 对账确认了原 token 写入的全部 ID：用它们回读核验，整份计划 verified
    *applied.lock().unwrap() = true;
    let r = b2.aitable().run_build_plan(AitableBuildPlanOptions { resume: true, ..opts(&plan) }).await;
    assert!(r.ok, "{:?} {:?}", r.error, r.data);
    assert_eq!(r.data.unwrap()["status"], "verified");
    assert!(!tools(&calls2).contains(&"create_records".to_string()));
    assert_eq!(checkpoint(&dir)["steps"][1]["resources"]["reconciled"], true);

    // 计划改了（摘要不同）就不能复用检查点
    p["steps"][0]["arguments"]["tableName"] = json!("任务2");
    p["steps"][0]["verify"]["expected"]["data"]["tables"][0]["tableName"] = json!("任务2");
    write_plan(&dir, &p);
    let r = b2.aitable().verify_build_plan(opts(&plan)).await;
    assert!(!r.ok && r.error.unwrap().contains("不匹配"));
}

#[tokio::test]
async fn dry_run_plans_without_calls_or_files() {
    let dir = workdir();
    let plan = write_plan(&dir, &two_step_plan());
    let (b, calls) = bot(&dir, true, |_, _| Ok(json!({})));
    let r = b.aitable().run_build_plan(opts(&plan)).await;
    assert!(r.ok && r.dry_run);
    let d = r.data.unwrap();
    assert_eq!(d["status"], "planned");
    assert_eq!(d["steps"].as_array().unwrap().len(), 2);
    assert_eq!(d["planDigest"].as_str().unwrap().len(), 64);
    assert!(calls.lock().unwrap().is_empty());
    assert!(!dir.join("cp.json").exists());
}

#[tokio::test]
async fn plan_validation_rejects_unsafe_plans() {
    let dir = workdir();
    let (b, calls) = bot(&dir, true, |_, _| Ok(json!({})));
    let cases: Vec<(Value, &str)> = vec![
        (json!({ "version": 2, "baseId": "B", "steps": [] }), "version 必须为 1"),
        (json!({ "version": 1, "baseId": "B", "steps": [], "extra": 1 }), "unknown field"),
        ({ let mut p = two_step_plan(); p["steps"][1]["dependsOn"] = json!([]); p }, "dependsOn"),
        ({ let mut p = two_step_plan(); p["steps"][0]["verify"]["tool"] = json!("get_fields"); p }, "对应完整数据回读断言"),
        ({ let mut p = two_step_plan(); p["steps"][0]["arguments"]["baseId"] = json!("OTHER"); p }, "同一 baseId"),
        ({ let mut p = two_step_plan(); p["steps"][0]["verify"]["expected"] = json!({ "success": true }); p }, "完整业务 data"),
        ({ let mut p = two_step_plan(); p["steps"][1]["id"] = json!("t1"); p }, "无效或重复"),
        ({ let mut p = two_step_plan(); p["steps"][1]["arguments"]["records"] = json!([]); p }, "1～100 项"),
        ({ let mut p = two_step_plan(); p["steps"][0]["arguments"]["fields"][0] = json!({ "fieldName": "x" }); p }, "fieldName 和 type"),
    ];
    for (plan, want) in cases {
        let path = write_plan(&dir, &plan);
        let r = b.aitable().run_build_plan(opts(&path)).await;
        assert!(!r.ok, "应拒绝: {plan}");
        assert!(r.error.as_deref().unwrap_or_default().contains(want), "{want} vs {:?}", r.error);
    }
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn chart_template_expands_and_ai_step_requires_evidence() {
    let dir = workdir();
    let plan = json!({
        "version": 1, "baseId": "B",
        "templates": { "bar": { "chartType": "BAR", "name": "默认" } },
        "steps": [{
            "id": "c1", "tool": "create_chart", "template": "bar",
            "arguments": { "baseId": "B", "dashboardId": "D", "config": { "name": "销量" }, "layout": { "x": 0, "y": 0, "w": 6, "h": 4 } },
            "verify": { "tool": "get_chart", "arguments": { "baseId": "B", "dashboardId": "D", "chartId": { "$ref": "c1.chartId" } },
                        "expected": { "data": { "chartId": { "$ref": "c1.chartId" } } } }
        }]
    });
    let path = write_plan(&dir, &plan);
    let (b, _) = bot(&dir, true, |_, _| Ok(json!({})));
    assert!(b.aitable().run_build_plan(opts(&path)).await.ok, "模板展开后通过预检");

    let mut bad = plan.clone();
    bad["steps"][0]["arguments"]["config"]["chartType"] = json!("PIE");
    let path = write_plan(&dir, &bad);
    assert!(b.aitable().run_build_plan(opts(&path)).await.error.unwrap().contains("不能更改模板 chartType"));

    let ai = json!({ "version": 1, "baseId": "B", "steps": [{
        "id": "a1", "tool": "run_ai_field",
        "arguments": { "baseId": "B", "tableId": "T", "fieldIds": ["F"], "recordIds": ["R"] },
        "verify": { "tool": "get_ai_field_task_status", "arguments": { "baseId": "B", "tableId": "T", "tasks": { "$ref": "a1.taskTargets" } },
                    "expected": { "data": { "terminalVerified": true } } }
    }]});
    let path = write_plan(&dir, &ai);
    let r = b.aitable().run_build_plan(opts(&path)).await;
    assert!(r.error.unwrap().contains("结果可读"), "AI 断言必须同时要求终态和结果可读");
}

#[tokio::test]
async fn stale_locks_can_be_taken_over() {
    let dir = workdir();
    let plan = write_plan(&dir, &two_step_plan());
    // 本进程上次遗留的锁
    std::fs::write(dir.join("cp.json.lock"), std::process::id().to_string()).unwrap();
    let (b, _) = bot(&dir, false, backend(Arc::new(Mutex::new(true))));
    assert!(b.aitable().run_build_plan(opts(&plan)).await.ok, "本进程遗留的锁可以接管");
    std::fs::remove_file(dir.join("cp.json")).unwrap();
    std::fs::write(dir.join("cp.json.lock"), "4294967294").unwrap();
    assert!(b.aitable().run_build_plan(opts(&plan)).await.ok, "已退出进程的锁可以接管");
}

#[tokio::test]
async fn live_lock_blocks_second_runner() {
    let dir = workdir();
    let plan = write_plan(&dir, &two_step_plan());
    let mut child = if cfg!(windows) {
        std::process::Command::new("cmd").args(["/C", "ping -n 30 127.0.0.1 >NUL"]).spawn().unwrap()
    } else {
        std::process::Command::new("sleep").arg("30").spawn().unwrap()
    };
    std::fs::write(dir.join("cp.json.lock"), child.id().to_string()).unwrap();
    let (b, calls) = bot(&dir, false, backend(Arc::new(Mutex::new(true))));
    let r = b.aitable().run_build_plan(opts(&plan)).await;
    let _ = child.kill();
    assert!(!r.ok && r.error.unwrap().contains("正在"), "存活进程持有的锁不能接管");
    assert!(calls.lock().unwrap().is_empty());
    assert!(dir.join("cp.json.lock").exists(), "不能删除别人的锁");
}

fn ai_status(state: &str, terminal: bool) -> Value {
    let mut row = json!({ "taskId": "K", "fieldId": "F", "recordId": "r1", "state": state, "terminal": terminal });
    if state == "succeeded" {
        row["resultVersion"] = json!(3);
    }
    json!({ "data": {
        "baseId": "B", "tableId": "T", "resultReadableVerified": false,
        "resultVersionAvailable": state == "succeeded", "terminalVerified": terminal,
        "successTerminalVerifiable": true, "queryComplete": true,
        "tasks": [{ "taskId": "K", "fieldId": "F", "recordIds": ["r1"], "rows": [row], "terminalVerified": terminal }],
    }})
}

fn ai_plan() -> Value {
    json!({ "version": 1, "baseId": "B", "steps": [{
        "id": "a1", "tool": "run_ai_field",
        "arguments": { "baseId": "B", "tableId": "T", "fieldIds": ["F"], "recordIds": ["r1"] },
        "verify": { "tool": "get_ai_field_task_status",
                    "arguments": { "baseId": "B", "tableId": "T", "tasks": { "$ref": "a1.taskTargets" } },
                    "expected": { "data": { "terminalVerified": true, "resultReadableVerified": true } } }
    }]})
}

#[tokio::test]
async fn ai_step_waits_to_terminal_but_stays_pending() {
    let dir = workdir();
    let plan = write_plan(&dir, &ai_plan());
    let polls = Arc::new(Mutex::new(0));
    let p2 = polls.clone();
    let (b, calls) = bot(&dir, false, move |tool, _| {
        Ok(match tool {
            "run_ai_field" => json!({ "data": { "baseId": "B", "tableId": "T",
                "tasks": [{ "taskId": "K", "fieldId": "F", "recordIds": ["r1"], "status": "submitted" }] } }),
            "get_ai_field_task_status" => {
                let mut n = p2.lock().unwrap();
                *n += 1;
                if *n == 1 { ai_status("running", false) } else { ai_status("succeeded", true) }
            }
            other => panic!("unexpected tool {other}"),
        })
    });
    let r = b.aitable().run_build_plan(opts(&plan)).await;
    assert!(r.ok, "{:?} {:?}", r.error, r.data);
    let d = r.data.unwrap();
    assert_eq!(d["status"], "pending", "AI 结果可读性无法证实，计划停在 pending");
    assert_eq!(d["operation"]["state"], "pending");
    assert_eq!(*polls.lock().unwrap(), 2);
    assert_eq!(tools(&calls), ["run_ai_field", "get_ai_field_task_status", "get_ai_field_task_status"]);
    let cp = checkpoint(&dir);
    assert_eq!(cp["steps"][0]["status"], "pending");
    assert_eq!(cp["steps"][0]["aiProgress"]["body"]["terminalVerified"], true);
    assert_eq!(cp["steps"][0]["resources"]["taskTargets"][0]["taskId"], "K");
    assert_eq!(cp["calls"].as_array().unwrap().len(), 1, "AI 等待只计入 metrics");
    assert_eq!(cp["metrics"]["readCalls"], 2);

    // 失败行 → 终态失败，ok=false
    let dir = workdir();
    let plan = write_plan(&dir, &ai_plan());
    let (b, _) = bot(&dir, false, |tool, _| {
        Ok(match tool {
            "run_ai_field" => json!({ "data": { "tasks": [{ "taskId": "K", "fieldId": "F", "recordIds": ["r1"], "status": "submitted" }] } }),
            _ => ai_status("failed", true),
        })
    });
    let r = b.aitable().run_build_plan(opts(&plan)).await;
    assert_eq!(r.error_code.as_deref(), Some("aitable_ai_task_terminal_failure"));
}
