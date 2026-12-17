//! dws `internal/shortcut/smart` 组合命令（contact / todo / minutes）的离线测试：
//! 假 ToolCaller，断言发出的工具、参数、串联顺序和投影。
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::minutes::{MinutesTranscriptOptions, ReplacePair};
use dingtalk_bot::products::todo::TodoRelatedOptions;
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

fn bot(dry_run: bool, f: impl Fn(&str, &Value) -> Result<Value, DtError> + Send + Sync + 'static) -> (DingTalkBot, Calls) {
    let calls: Calls = Default::default();
    let b = DingTalkBot::with_caller(
        BotOptions { dry_run, cwd: std::env::temp_dir(), ..Default::default() },
        Arc::new(Mock { calls: calls.clone(), respond: Box::new(f) }),
    );
    b.on(|_| {});
    (b, calls)
}

fn tools(c: &Calls) -> Vec<String> {
    c.lock().unwrap().iter().map(|x| x.1.clone()).collect()
}

fn args_of(c: &Calls, tool: &str) -> Value {
    c.lock().unwrap().iter().rev().find(|x| x.1 == tool).map(|x| x.2.clone()).unwrap_or(Value::Null)
}

fn user_search(name: &str, ids: &[&str]) -> Value {
    json!({ "success": true, "result": ids.iter().map(|i| json!({ "userId": i, "name": name, "openDingTalkId": format!("DK{i}") })).collect::<Vec<_>>() })
}

fn profile(uid: &str, dept: i64) -> Value {
    json!({ "success": true, "result": [{ "orgEmployeeModel": {
        "orgUserId": uid, "userId": uid, "orgUserName": "张三", "orgUserMobile": "138", "orgName": "公司",
        "depts": [{ "deptId": dept, "deptName": "研发部" }, { "deptId": 99, "deptName": "兼职部" }] } }] })
}

/* ---------------- contact ---------------- */

#[tokio::test]
async fn contact_me_projects_profile() {
    let (b, _) = bot(false, |_, _| Ok(profile("u1", 7)));
    let r = b.contact().get_my_profile().await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(r.data.unwrap(), json!({ "userId": "u1", "name": "张三", "mobile": "138", "org": "公司", "dept": "研发部" }));
}

#[tokio::test]
async fn contact_team_chains_primary_dept() {
    let (b, calls) = bot(false, |t, _| {
        Ok(match t {
            "search_contact_by_key_word" => user_search("张三", &["u1"]),
            "get_user_info_by_user_ids" => profile("u1", 7),
            "get_dept_members_by_deptId" => json!({ "success": true, "deptUserList": [{ "userInfo": { "userId": "u2", "name": "李四" } }] }),
            _ => json!({}),
        })
    });
    let r = b.contact().list_user_team_members("张三").await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(r.data.unwrap(), json!({ "count": 1, "members": [{ "userId": "u2", "name": "李四" }] }));
    assert_eq!(tools(&calls), ["search_contact_by_key_word", "get_user_info_by_user_ids", "get_dept_members_by_deptId"]);
    assert_eq!(args_of(&calls, "get_dept_members_by_deptId"), json!({ "deptIds": ["7"] }));
}

#[tokio::test]
async fn contact_lookup_rejects_ambiguous_and_mismatch() {
    let (b, calls) = bot(false, |_, _| Ok(user_search("张三", &["u1", "u2"])));
    let r = b.contact().lookup_user("张三").await;
    assert_eq!(r.error_code.as_deref(), Some("ambiguous_match"));
    assert_eq!(tools(&calls).len(), 1, "多人命中不再取详情");

    let (b, _) = bot(false, |t, _| Ok(if t == "search_contact_by_key_word" { user_search("张三", &["u1"]) } else { profile("other", 1) }));
    assert_eq!(b.contact().lookup_user("张三").await.error_code.as_deref(), Some("identity_mismatch"));
}

#[tokio::test]
async fn contact_org_checks_dept_identity() {
    let (b, calls) = bot(false, |t, _| {
        Ok(match t {
            "search_contact_by_key_word" => user_search("张三", &["u1"]),
            "get_user_info_by_user_ids" => profile("u1", 7),
            _ => json!({ "success": true, "result": { "deptId": "7", "deptName": "研发部" } }),
        })
    });
    let r = b.contact().get_user_main_dept("张三").await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(r.data.unwrap()["department"]["deptId"], 7);
    assert_eq!(args_of(&calls, "get_dept_info_by_dept_id"), json!({ "deptId": 7 }));
}

#[tokio::test]
async fn contact_by_mobile_normalizes_and_not_found() {
    let (b, calls) = bot(false, |t, _| Ok(if t == "search_user_by_mobile" { json!({ "success": true }) } else { json!({}) }));
    let r = b.contact().lookup_user_by_mobile("+86 138-0000-0000").await;
    assert_eq!(r.error_code.as_deref(), Some("not_found"));
    assert_eq!(args_of(&calls, "search_user_by_mobile"), json!({ "mobile": "8613800000000" }));
    assert_eq!(b.contact().lookup_user_by_mobile("12a").await.error_code.as_deref(), Some("invalid_mobile"));
}

#[tokio::test]
async fn contact_resolve_dept_and_dept_members() {
    let depts = |n: usize| json!({ "success": true, "deptList": (1..=n).map(|i| json!({ "deptId": i, "deptName": format!("<red>技术</red>{i}部") })).collect::<Vec<_>>() });
    let (b, _) = bot(false, move |_, _| Ok(depts(1)));
    assert_eq!(b.contact().resolve_dept("技术").await.data.unwrap(), json!({ "resolved": true, "deptId": "1", "name": "技术1部" }));
    let (b, calls) = bot(false, move |_, _| Ok(depts(2)));
    let r = b.contact().resolve_dept("技术").await;
    assert_eq!(r.data.unwrap()["candidates"].as_array().unwrap().len(), 2);
    let r = b.contact().list_dept_members_by_name("技术").await;
    assert!(!r.ok && r.error.unwrap().contains("技术1部(1)"));
    assert!(!tools(&calls).contains(&"get_dept_members_by_deptId".to_string()));
}

/* ---------------- todo ---------------- */

fn cards(page: &Value, list: Vec<Value>, more: bool) -> Value {
    let _ = page;
    json!({ "success": true, "result": { "todoCards": list, "hasMore": more } })
}

#[tokio::test]
async fn todo_assign_resolves_then_creates_and_verifies() {
    let (b, calls) = bot(false, |t, _| {
        Ok(match t {
            "search_contact_by_key_word" => user_search("张三", &["u1"]),
            "create_personal_todo" => json!({ "success": true, "result": { "taskId": "t1" } }),
            "get_todo_detail" => json!({ "success": true, "result": { "todoDetailModel": { "taskId": "t1", "subject": "写周报" } } }),
            _ => json!({}),
        })
    });
    let r = b.todo().assign_task("张三", "写周报", Some("2026-12-20T18:00:00+08:00")).await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(r.data.unwrap(), json!({ "taskId": "t1", "subject": "写周报", "executorId": "u1", "verified": true }));
    let vo = &args_of(&calls, "create_personal_todo")["PersonalTodoCreateVO"];
    assert_eq!(vo["executorIds"], json!(["u1"]));
    assert_eq!(vo["dueTime"], 1797760800000i64);
    assert!(!b.todo().assign_task("张三", "x", Some("2026-12-20 18:00")).await.ok, "非 RFC3339");
}

#[tokio::test]
async fn todo_assign_multi_aborts_on_any_failure() {
    let (b, calls) = bot(false, |_, a| Ok(if a["keyword"] == "张三" { user_search("张三", &["u1"]) } else { json!({ "success": true, "result": [] }) }));
    let r = b.todo().assign_task_to_many(["张三,查无此人"], "排期").await;
    assert!(!r.ok);
    assert!(r.error.unwrap().contains("查无此人"));
    assert!(!tools(&calls).contains(&"create_personal_todo".to_string()), "有解析失败时不能创建");
}

#[tokio::test]
async fn todo_done_by_title_matches_uniquely() {
    let done = Arc::new(Mutex::new(false));
    let d2 = done.clone();
    let (b, calls) = bot(false, move |t, _| {
        Ok(match t {
            "get_user_todos_in_current_org" => cards(&json!(null), vec![json!({ "taskId": "t1", "subject": "提交周报" }), json!({ "taskId": "t2", "subject": "评审" })], false),
            "update_todo_done_status" => {
                *d2.lock().unwrap() = true;
                json!({ "success": true })
            }
            "get_todo_detail" => json!({ "success": true, "result": { "todoDetailModel": { "taskId": "t1", "isDone": *d2.lock().unwrap() } } }),
            _ => json!({ "success": true }),
        })
    });
    let r = b.todo().complete_task_by_title("周报").await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(r.data.unwrap(), json!({ "taskId": "t1", "subject": "提交周报", "verified": true }));
    assert!(*done.lock().unwrap());
    assert_eq!(args_of(&calls, "get_user_todos_in_current_org")["roleTypes"], json!(["executor"]));
    assert_eq!(args_of(&calls, "update_todo_done_status"), json!({ "taskId": "t1", "isDone": "true" }));
    let (b2, calls2) = bot(false, |_, _| Ok(cards(&json!(null), vec![json!({ "taskId": "t1", "subject": "周报 A" }), json!({ "taskId": "t2", "subject": "周报 B" })], false)));
    let r = b2.todo().complete_task_by_title("周报").await;
    assert!(!r.ok && r.error.unwrap().contains("匹配到 2 条"));
    assert!(!tools(&calls2).contains(&"update_todo_done_status".to_string()));
}

#[tokio::test]
async fn todo_lists_paginate_dedupe_and_filter() {
    let (b, calls) = bot(false, |_, a| {
        Ok(if a["pageNum"] == "1" {
            cards(&json!(null), vec![json!({ "taskId": "t1", "subject": "A", "dueTime": 1 }), json!({ "taskId": "t2", "subject": "B", "isDone": true, "dueTime": 1 })], true)
        } else {
            cards(&json!(null), vec![json!({ "taskId": "t1", "subject": "A", "dueTime": 1 }), json!({ "taskId": "t3", "subject": "C", "dueTime": 99999999999999i64 })], false)
        })
    });
    let r = b.todo().list_related_tasks(TodoRelatedOptions::default()).await;
    assert_eq!(r.data.unwrap()["count"], 3, "按 taskId 去重");
    assert_eq!(args_of(&calls, "get_user_todos_in_current_org")["roleTypes"], json!(["creator", "executor", "participant"]));
    let r = b.todo().list_overdue().await;
    let ids: Vec<&str> = r.data.as_ref().unwrap()["overdue"].as_array().unwrap().iter().map(|x| x["taskId"].as_str().unwrap()).collect();
    assert_eq!(ids, ["t1", "t1"], "已完成和未到期的都排除");
    assert!(!b.todo().list_related_tasks(TodoRelatedOptions { role_types: Some("boss".into()), ..Default::default() }).await.ok);
}

#[tokio::test]
async fn todo_lists_reject_malformed_pages() {
    let (b, _) = bot(false, |_, _| Ok(json!({ "success": true, "result": { "todoCards": [{ "subject": "无ID" }], "hasMore": false } })));
    assert_eq!(b.todo().list_created_tasks().await.error_code.as_deref(), Some("missing_stable_id"));
    let (b, _) = bot(false, |_, _| Ok(json!({ "success": true, "result": { "todoCards": [] } })));
    assert_eq!(b.todo().list_overdue().await.error_code.as_deref(), Some("malformed_has_more"));
}

#[tokio::test]
async fn todo_due_today_sends_local_day_window() {
    let (b, calls) = bot(false, |_, _| Ok(cards(&json!(null), vec![], false)));
    let r = b.todo().list_due_today(None).await;
    assert!(r.ok, "{:?}", r.error);
    let a = args_of(&calls, "get_user_todos_in_current_org");
    let (s, e) = (a["planFinishDateStart"].as_i64().unwrap(), a["planFinishDateEnd"].as_i64().unwrap());
    let now = chrono::Utc::now().timestamp_millis();
    assert!(s <= now && now < e && e - s >= 23 * 3600 * 1000);
}

#[tokio::test]
async fn todo_remind_dry_run_does_not_write() {
    let (b, calls) = bot(true, |_, _| Ok(json!({ "success": true, "result": [{ "orgEmployeeModel": { "userId": "me" } }] })));
    let r = b.todo().create_self_reminder("喝水", None).await;
    assert!(r.ok && r.dry_run, "{:?}", r.error);
    assert!(!tools(&calls).contains(&"create_personal_todo".to_string()));
}

/* ---------------- minutes ---------------- */

fn minutes_list() -> Value {
    json!({ "success": true, "result": { "itemList": [
        { "taskUuid": "old", "createTime": 100 }, { "taskUuid": "new", "createTime": 300 }, { "taskUuid": "mid", "createTime": "200" }
    ], "hasMore": false } })
}

#[tokio::test]
async fn minutes_latest_picks_newest() {
    let (b, calls) = bot(false, |t, _| Ok(if t == "list_by_keyword_and_time_range" { minutes_list() } else { json!({ "success": true, "result": { "taskUuid": "new", "title": "周会" } }) }));
    let r = b.minutes().get_latest_minutes(Some("周会")).await;
    assert_eq!(args_of(&calls, "get_minutes_basic_info"), json!({ "taskUuid": "new" }));
    assert_eq!(args_of(&calls, "list_by_keyword_and_time_range")["keyword"], "周会");
    let _ = r;
    let (b, _) = bot(false, |_, _| Ok(json!({ "success": true, "result": { "itemList": [], "hasMore": false } })));
    assert_eq!(b.minutes().get_latest_minutes(None).await.error.as_deref(), Some("暂无妙记"));
}

#[tokio::test]
async fn minutes_transcript_follows_tokens_and_single_page() {
    let (b, calls) = bot(false, |_, a| {
        Ok(match a.get("nextToken").and_then(Value::as_str) {
            None => json!({ "success": true, "result": { "paragraphList": [{ "paragraphId": "p1", "paragraph": "你好" }], "hasNext": true, "nextToken": "n2" } }),
            _ => json!({ "success": true, "result": { "paragraphList": [{ "paragraphId": "p2", "paragraph": "再见" }], "hasNext": false } }),
        })
    });
    let r = b.minutes().get_transcript(MinutesTranscriptOptions { id: Some("m1".into()), direction: Some("1".into()), ..Default::default() }).await;
    let d = r.data.unwrap();
    assert_eq!((d["complete"].as_bool(), d["pages"].as_i64(), d["paragraphCount"].as_i64()), (Some(true), Some(2), Some(2)));
    assert_eq!(args_of(&calls, "get_minutes_transcription")["direction"], "1");
    let r = b.minutes().get_transcript(MinutesTranscriptOptions { id: Some("m1".into()), single_page: true, ..Default::default() }).await;
    let d = r.data.unwrap();
    assert_eq!((d["complete"].as_bool(), d["nextToken"].as_str()), (Some(false), Some("n2")));
    assert!(!b.minutes().get_transcript(MinutesTranscriptOptions { id: Some("m1".into()), direction: Some("x".into()), ..Default::default() }).await.ok);
}

#[tokio::test]
async fn minutes_replace_batch_preflight_and_verify() {
    let replaced = Arc::new(Mutex::new(false));
    let r2 = replaced.clone();
    let (b, calls) = bot(false, move |t, _| {
        Ok(match t {
            "replace_minutes_text" => {
                *r2.lock().unwrap() = true;
                json!({ "success": true, "result": true })
            }
            _ => {
                let text = if *r2.lock().unwrap() { "第二季度目标" } else { "Q2目标" };
                json!({ "success": true, "result": { "paragraphList": [{ "paragraphId": "p", "paragraph": text }], "hasNext": false } })
            }
        })
    });
    let pairs = vec![ReplacePair::parse("Q2=>第二季度").unwrap()];
    let r = b.minutes().batch_replace_text("m1", &pairs, false, None).await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(r.data.unwrap()["applied"], 1);

    // 原文不存在：预检失败，不写入
    let n = tools(&calls).iter().filter(|t| *t == "replace_minutes_text").count();
    let r = b.minutes().batch_replace_text("m1", &[ReplacePair::parse("不存在=>x").unwrap()], false, None).await;
    assert!(!r.ok);
    assert_eq!(tools(&calls).iter().filter(|t| *t == "replace_minutes_text").count(), n);

    // 重复原文、JSON 解析
    let dup = vec![ReplacePair::parse("a=>b").unwrap(), ReplacePair::parse("a=>c").unwrap()];
    assert!(!b.minutes().batch_replace_text("m1", &dup, false, None).await.ok);
    let j = ReplacePair::parse_json(&json!({ "replacements": [{ "source": "a", "replacement": "b" }, { "originalText": "c" }] })).unwrap();
    assert_eq!(j[1], ReplacePair { original: "c".into(), replacement: String::new() });
    assert!(ReplacePair::parse("没有分隔符").is_err());
}

#[tokio::test]
async fn minutes_replace_batch_dry_run_plans_only() {
    let (b, calls) = bot(true, |_, _| Ok(json!({})));
    let r = b.minutes().batch_replace_text("m1", &[ReplacePair::parse("a=>b").unwrap()], true, None).await;
    assert!(r.ok && r.dry_run);
    assert_eq!(r.data.unwrap()["failurePolicy"], "continue");
    assert!(tools(&calls).is_empty());
}

/* ---------------- aitable ---------------- */

#[tokio::test]
async fn aitable_resolve_base_pages_then_selects() {
    let (b, calls) = bot(false, |_, a| {
        Ok(match a.get("cursor").and_then(Value::as_str) {
            None => json!({ "result": { "bases": [{ "baseId": "b1", "baseName": "项目管理-归档" }], "hasMore": true, "nextCursor": "c2" } }),
            _ => json!({ "result": { "bases": [{ "baseId": "b2", "baseName": "项目管理" }], "hasMore": false } }),
        })
    });
    let r = b.aitable().resolve_base("项目管理", false).await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(r.data.unwrap()["baseId"], "b2");
    assert_eq!(tools(&calls), ["search_bases", "search_bases"]);

    // 声明有后续页但没给 cursor：不完整，不选择
    let (b, _) = bot(false, |_, _| Ok(json!({ "result": { "bases": [{ "baseId": "b1", "baseName": "x" }], "hasMore": true } })));
    let r = b.aitable().resolve_base("x", false).await;
    assert_eq!(r.error_code.as_deref(), Some("target_incomplete"));
}

#[tokio::test]
async fn aitable_resolve_table_ambiguous_lists_candidates() {
    let (b, _) = bot(false, |_, _| Ok(json!({ "result": { "tables": [{ "tableId": "t1", "tableName": "任务A" }, { "tableId": "t2", "tableName": "任务B" }] } })));
    let r = b.aitable().resolve_table("base1", "任务", true).await;
    assert_eq!(r.error_code.as_deref(), Some("target_ambiguous"));
    assert_eq!(r.data.unwrap()["candidates"].as_array().unwrap().len(), 2);
    let r = b.aitable().resolve_table("base1", "任务a", false).await;
    assert_eq!(r.data.unwrap()["tableId"], "t1");
    assert!(!b.aitable().resolve_table("a/b", "x", false).await.ok, "非法 baseId 不调用");
}

#[tokio::test]
async fn aitable_list_tables_and_find_record() {
    let (b, calls) = bot(false, |t, _| Ok(if t == "get_tables" { json!({ "result": { "tables": [{ "tableId": 5, "name": "任务" }] } }) } else { json!({ "records": [] }) }));
    assert_eq!(b.aitable().list_tables("b").await.data.unwrap(), json!({ "tables": [{ "tableId": "5", "tableName": "任务" }] }));
    b.aitable().find_record("b", "t", Some(" 张三 ")).await;
    assert_eq!(args_of(&calls, "query_records"), json!({ "baseId": "b", "tableId": "t", "keyword": "张三" }));
}

#[tokio::test]
async fn aitable_record_share_links_batches_by_20() {
    let (b, calls) = bot(false, |_, a| {
        let ids = a["recordIds"].as_array().unwrap().clone();
        if ids.len() < 20 {
            return Err(DtError::api("boom"));
        }
        Ok(json!({ "items": ids.iter().map(|i| json!({ "recordId": i, "shareUrl": format!("u/{}", i.as_str().unwrap()) })).collect::<Vec<_>>() }))
    });
    let ids: Vec<String> = (0..25).map(|i| format!("r{i}")).chain(["r0".to_string()]).collect();
    let r = b.aitable().get_record_share_links("b", "t", &ids, Some("v")).await;
    let c = calls.lock().unwrap();
    assert_eq!(c.len(), 2);
    assert!(c.iter().all(|x| x.0 == "aitable-helper" && x.2["viewId"] == "v"));
    drop(c);
    assert!(!r.ok, "第二批失败");
    let d = r.data.unwrap();
    assert_eq!((d["total"].as_u64(), d["batches"].as_u64(), d["items"].as_array().unwrap().len()), (Some(25), Some(2), 20));
    assert_eq!(d["errors"][0]["recordIds"].as_array().unwrap().len(), 5);
}
