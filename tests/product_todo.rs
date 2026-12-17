//! dws `todo` 移植的离线测试：假 ToolCaller（+ 本机 PUT 服务），不访问钉钉。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::todo::*;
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
    bot(false, |_, _| Ok(json!({ "success": true, "result": {} })))
}

fn tools(c: &Calls) -> Vec<String> {
    c.lock().unwrap().iter().map(|x| x.1.clone()).collect()
}

/// 唯一一次调用：断言 product = todo、工具名，返回参数。
fn only(c: &Calls, tool: &str) -> Value {
    let v = c.lock().unwrap();
    assert_eq!(v.len(), 1, "calls: {:?}", *v);
    assert_eq!(v[0].0, "todo");
    assert_eq!(v[0].1, tool);
    v[0].2.clone()
}

fn arg(c: &Calls, tool: &str, n: usize) -> Value {
    c.lock()
        .unwrap()
        .iter()
        .filter(|x| x.1 == tool)
        .nth(n)
        .unwrap()
        .2
        .clone()
}

fn detail(id: &str, extra: Value) -> Value {
    let mut d = json!({ "taskId": id });
    if let (Value::Object(a), Value::Object(b)) = (&mut d, extra) {
        a.extend(b);
    }
    json!({ "success": true, "result": { "todoDetailModel": d } })
}

/* ---------------- todo task ---------------- */

#[tokio::test]
async fn task_create_builds_vo() {
    let (b, c) = ok_bot();
    let r = b
        .todo().create_task_atomic(TodoTaskCreateOptions {
            title: "修复Bug".into(),
            executors: vec!["u1, u2".into(), " ".into()],
            due: Some("2026-03-10T18:00:00+08:00".into()),
            priority: Some(40),
            recurrence: Some("RRULE:FREQ=DAILY".into()),
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        only(&c, "create_personal_todo"),
        json!({ "PersonalTodoCreateVO": {
            "subject": "修复Bug", "executorIds": ["u1", "u2"], "dueTime": 1773136800000i64,
            "priority": 40, "recurrence": "RRULE:FREQ=DAILY"
        } })
    );
}

#[tokio::test]
async fn task_create_validates_and_flex_time() {
    let (b, c) = ok_bot();
    let r = b
        .todo().create_task_atomic(TodoTaskCreateOptions {
            title: "x".into(),
            executors: vec![" , ".into()],
            ..Default::default()
        })
        .await;
    assert!(!r.ok && r.error.unwrap().contains("executors"));
    assert!(tools(&c).is_empty());
    // 无时区按东八区
    let r = b
        .todo().create_task_atomic(TodoTaskCreateOptions {
            title: "x".into(),
            executors: vec!["u".into()],
            due: Some("2026-03-10 18:00".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    assert_eq!(
        arg(&c, "create_personal_todo", 0)["PersonalTodoCreateVO"]["dueTime"],
        json!(1773136800000i64)
    );
}

#[tokio::test]
async fn task_create_sub_requires_numeric_parent() {
    let (b, c) = ok_bot();
    let o = TodoTaskCreateOptions {
        title: "子".into(),
        executors: vec!["u1".into()],
        ..Default::default()
    };
    let r = b.todo().create_subtask("abc", o.clone()).await;
    assert!(!r.ok && r.error.unwrap().contains("纯数字"));
    let r = b.todo().create_subtask("123", o).await;
    assert!(r.ok);
    assert_eq!(
        only(&c, "create_personal_sub_todo"),
        json!({ "PersonalTodoCreateVO": { "subject": "子", "executorIds": ["u1"], "parentId": "123" } })
    );
}

#[tokio::test]
async fn task_list_single_page_and_query_all() {
    let (b, c) = ok_bot();
    let r = b
        .todo().list_tasks(TodoTaskListOptions {
            status: Some(false),
            priority: vec![40, 30],
            role_types: vec!["creator,executor".into()],
            plan_finish_date_start: Some("1773136800000".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    assert_eq!(
        only(&c, "get_user_todos_in_current_org"),
        json!({ "pageNum": "1", "pageSize": "20", "todoStatus": "false", "priorityList": [40, 30],
                "roleTypes": ["creator", "executor"], "planFinishDateStart": 1773136800000i64 })
    );
    let (b, c) = ok_bot();
    b.todo().list_tasks(TodoTaskListOptions {
        query_all: true,
        ..Default::default()
    })
    .await;
    assert_eq!(
        only(&c, "get_user_todos"),
        json!({ "pageNum": "1", "pageSize": "20", "roleTypes": ["executor"] })
    );
    let r = b
        .todo().list_tasks(TodoTaskListOptions {
            role_types: vec!["boss".into()],
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
}

#[tokio::test]
async fn task_list_auto_pages_over_20() {
    let (b, c) = bot(false, |_, a| {
        let page: usize = a["pageNum"].as_str().unwrap().parse().unwrap();
        let n = if page < 3 { 20 } else { 5 };
        let cards: Vec<Value> = (0..n)
            .map(|i| json!({ "taskId": format!("{page}-{i}") }))
            .collect();
        Ok(json!({ "result": { "todoCards": cards } }))
    });
    let r = b
        .todo().list_tasks(TodoTaskListOptions {
            size: Some(50),
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    assert_eq!(
        r.data.unwrap()["result"]["todoCards"]
            .as_array()
            .unwrap()
            .len(),
        45
    );
    assert_eq!(tools(&c).len(), 3);
    assert_eq!(
        arg(&c, "get_user_todos_in_current_org", 2)["pageNum"],
        json!("3")
    );
    assert_eq!(
        arg(&c, "get_user_todos_in_current_org", 2)["pageSize"],
        json!("20")
    );
}

#[tokio::test]
async fn task_list_sub_get_delete() {
    let (b, c) = ok_bot();
    b.todo().list_subtasks_atomic("t1").await;
    assert_eq!(
        only(&c, "list_sub_tasks"),
        json!({ "todoSubTaskListRequest": { "taskId": "t1" } })
    );
    let (b, c) = ok_bot();
    b.todo().delete_task("t1").await;
    assert_eq!(only(&c, "delete_todo"), json!({ "taskId": "t1" }));

    let (b, c) = bot(false, |_, _| {
        Ok(json!({ "result": { "todoDetailModel": { "taskId": "t1",
            "detailUrl": { "appUrl": "https://a.b/c?x=1 2", "pcUrl": "" } } } }))
    });
    let r = b.todo().get_task_atomic("t1").await;
    assert_eq!(only(&c, "get_todo_detail"), json!({ "taskId": "t1" }));
    let du = &r.data.unwrap()["result"]["todoDetailModel"]["detailUrl"];
    assert_eq!(
        du["appUrl"],
        json!(
            "dingtalk://dingtalkclient/page/link?pc_slide=true&url=https%3A%2F%2Fa.b%2Fc%3Fx%3D1+2"
        )
    );
    assert_eq!(du["pcUrl"], json!(""));
}

#[tokio::test]
async fn task_update_sends_given_fields() {
    let (b, c) = ok_bot();
    let r = b
        .todo().update_task_atomic(
            "t1",
            TodoTaskUpdateOptions {
                title: Some("新".into()),
                priority: Some(20),
                done: Some(true),
                ..Default::default()
            },
        )
        .await;
    assert!(r.ok);
    assert_eq!(
        only(&c, "update_todo_task"),
        json!({ "TodoUpdateRequest": { "taskId": "t1", "subject": "新", "priority": 20, "isDone": true } })
    );
}

#[tokio::test]
async fn task_done_checks_existence_first() {
    let (b, c) = bot(false, |tool, _| {
        Ok(match tool {
            "get_todo_detail" => detail("t1", json!({})),
            _ => json!({ "success": true }),
        })
    });
    let r = b.todo().set_task_done("t1", true).await;
    assert!(r.ok);
    assert_eq!(
        tools(&c),
        vec!["get_todo_detail", "update_todo_done_status"]
    );
    assert_eq!(
        arg(&c, "update_todo_done_status", 0),
        json!({ "taskId": "t1", "isDone": "true" })
    );
    // 详情 taskId 不匹配 → 不写
    let (b, c) = bot(false, |_, _| Ok(detail("other", json!({}))));
    let r = b.todo().set_task_done("t1", false).await;
    assert!(!r.ok);
    assert_eq!(tools(&c), vec!["get_todo_detail"]);
    // dry_run 不读不写
    let (b, c) = bot(true, |_, _| Ok(json!({})));
    let r = b.todo().set_task_done("t1", false).await;
    assert!(r.ok && r.dry_run);
    assert_eq!(
        r.arguments.unwrap(),
        json!({ "taskId": "t1", "isDone": "false" })
    );
    assert!(tools(&c).is_empty());
}

#[tokio::test]
async fn task_executors_and_participants() {
    let (b, c) = ok_bot();
    b.todo().add_task_executor("t1", ["u1", "u2"]).await;
    assert_eq!(
        only(&c, "add_task_executors"),
        json!({ "todoExecutorsAddRequest": { "taskId": "t1", "executorIds": ["u1", "u2"] } })
    );
    let (b, c) = ok_bot();
    b.todo().remove_task_executor("t1", ["u1"]).await;
    assert_eq!(
        only(&c, "remove_task_executors"),
        json!({ "todoExecutorsRemoveRequest": { "taskId": "t1", "executorIds": ["u1"] } })
    );
    let (b, c) = ok_bot();
    b.todo().add_task_participant("t1", ["p1,p2"]).await;
    assert_eq!(
        only(&c, "add_task_participants"),
        json!({ "todoParticipantsAddRequest": { "taskId": "t1", "participantIds": ["p1", "p2"] } })
    );
    let (b, c) = ok_bot();
    b.todo().remove_task_participant("t1", ["p1"]).await;
    assert_eq!(
        only(&c, "remove_task_participants"),
        json!({ "todoParticipantsRemoveRequest": { "taskId": "t1", "participantIds": ["p1"] } })
    );
    let r = b.todo().add_task_executor("t1", Vec::<String>::new()).await;
    assert!(!r.ok);
}

#[tokio::test]
async fn task_add_reminder_modes() {
    let (b, c) = ok_bot();
    b.todo().add_task_reminder(
        "t1",
        TodoAddReminderOptions {
            base_time: "dueTime".into(),
            due_date_offset: Some(-30),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        only(&c, "add_todo_reminder"),
        json!({ "todoReminderAddRequest": { "taskId": "t1", "baseTime": "dueTime",
            "dueDateOffset": "-30", "reminderTimeStamp": null } })
    );
    let (b, c) = ok_bot();
    b.todo().add_task_reminder(
        "t1",
        TodoAddReminderOptions {
            base_time: "customTime".into(),
            reminder_time_stamp: Some("2026-03-10T18:00:00+08:00".into()),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        only(&c, "add_todo_reminder")["todoReminderAddRequest"]["reminderTimeStamp"],
        json!(1773136800000i64)
    );
    let r = b
        .todo().add_task_reminder(
            "t1",
            TodoAddReminderOptions {
                base_time: "dueTime".into(),
                ..Default::default()
            },
        )
        .await;
    assert!(!r.ok);
}

#[tokio::test]
async fn task_reset_reminder_rules() {
    let (b, c) = ok_bot();
    b.todo().reset_task_reminder("t1", None).await;
    assert_eq!(
        only(&c, "reset_todo_reminder"),
        json!({ "todoReminderUpdateRequest": { "taskId": "t1", "reminderRules": null } })
    );
    let (b, c) = ok_bot();
    b.todo().reset_task_reminder(
        "t1",
        Some(json!(r#"[{"dueDateOffset":-30,"baseTime":"dueTime"},{"reminderTimeStamp":"2026-03-10T18:00:00+08:00","baseTime":" customTime "}]"#)),
    )
    .await;
    assert_eq!(
        only(&c, "reset_todo_reminder")["todoReminderUpdateRequest"]["reminderRules"],
        json!([{ "dueDateOffset": -30, "baseTime": "dueTime" },
               { "reminderTimeStamp": 1773136800000i64, "baseTime": "customTime" }])
    );
    for bad in [
        json!("  "),
        json!(null),
        json!([{ "baseTime": "dueTime", "dueDateOffset": 1.5 }]),
        json!([{ "baseTime": "x" }]),
    ] {
        let (b, c) = ok_bot();
        let r = b.todo().reset_task_reminder("t1", Some(bad)).await;
        assert!(!r.ok);
        assert!(tools(&c).is_empty());
    }
}

/// 本机 HTTP 服务：记录收到的 PUT 字节数，返回 200。
async fn put_server() -> (String, Arc<Mutex<Vec<usize>>>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let got: Arc<Mutex<Vec<usize>>> = Default::default();
    let g = got.clone();
    tokio::spawn(async move {
        loop {
            let (mut s, _) = l.accept().await.unwrap();
            let g = g.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let (head_end, len) = loop {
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
                        break (i + 4, len);
                    }
                };
                while buf.len() < head_end + len {
                    let n = s.read(&mut tmp).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                g.lock().unwrap().push(buf.len() - head_end);
                let _ = s
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
            });
        }
    });
    (format!("http://{addr}/upload"), got)
}

fn tmpdir() -> PathBuf {
    let d = std::env::temp_dir().join(format!("dingtalk-bot-todo-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[tokio::test]
async fn task_add_attachment_uploads_then_attaches() {
    let dir = tmpdir();
    std::fs::write(dir.join("report.pdf"), vec![1u8; 1234]).unwrap();
    let (url, got) = put_server().await;
    let (b, c) = bot_in(dir.clone(), false, move |tool, _| {
        Ok(match tool {
            "init_todo_file_upload" => {
                json!({ "result": { "resourceUrl": url, "uploadKey": "K" } })
            }
            "commit_todo_file_upload" => json!({ "result": { "dentryId": 11, "spaceId": 22 } }),
            _ => json!({ "success": true }),
        })
    });
    let r = b.todo().add_task_attachment("t1", "report.pdf").await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(*got.lock().unwrap(), vec![1234]);
    assert_eq!(
        tools(&c),
        vec![
            "init_todo_file_upload",
            "commit_todo_file_upload",
            "add_todo_attachment"
        ]
    );
    let init = arg(&c, "init_todo_file_upload", 0)["todoAttachmentInitUploadInfoRequest"].clone();
    assert_eq!(init["fileName"], json!("report.pdf"));
    assert_eq!(init["fileSize"], json!(1234));
    assert_eq!(
        arg(&c, "commit_todo_file_upload", 0)["todoAttachmentCommitUploadInfoRequest"]["uploadKey"],
        json!("K")
    );
    assert_eq!(
        arg(&c, "add_todo_attachment", 0),
        json!({ "todoAttachmentAddRequest": { "taskId": "t1", "attachmentList": [{
            "fileId": "11", "fileName": "report.pdf", "fileSize": 1234, "spaceId": "22", "fileType": "pdf"
        }] } })
    );
    // dry_run：只校验文件
    let (b, c) = bot_in(dir.clone(), true, |_, _| Ok(json!({})));
    let r = b.todo().add_task_attachment("t1", "report.pdf").await;
    assert!(r.ok && r.dry_run);
    assert_eq!(r.data.unwrap()["fileSize"], json!(1234));
    assert!(tools(&c).is_empty());
    let r = b.todo().add_task_attachment("t1", "../x.pdf").await;
    assert!(!r.ok);
}

#[tokio::test]
async fn task_list_and_remove_attachment() {
    let (b, c) = bot(false, |tool, _| {
        Ok(match tool {
            "get_todo_detail" => detail("t1", json!({})),
            _ => json!({ "result": { "list": [] } }),
        })
    });
    let r = b.todo().list_attachments_atomic("t1").await;
    assert!(r.ok);
    assert_eq!(tools(&c), vec!["get_todo_detail", "list_todo_attachment"]);
    assert_eq!(
        arg(&c, "list_todo_attachment", 0),
        json!({ "todoAttachmentListRequest": { "taskId": "t1" } })
    );
    let (b, c) = ok_bot();
    b.todo().remove_task_attachment("t1", "a1").await;
    assert_eq!(
        only(&c, "remove_todo_attachment"),
        json!({ "todoAttachmentRemoveRequest": { "taskId": "t1", "attachmentId": "a1" } })
    );
}

/* ---------------- todo comment / tag ---------------- */

#[tokio::test]
async fn comment_add_list_delete() {
    let (b, c) = ok_bot();
    b.todo().add_comment_atomic("t1", "已处理").await;
    assert_eq!(
        only(&c, "add_todo_comment"),
        json!({ "taskId": "t1", "content": "已处理" })
    );
    let (b, c) = ok_bot();
    b.todo().list_comments_atomic("t1", None, Some(5)).await;
    assert_eq!(
        only(&c, "list_todo_comment"),
        json!({ "taskId": "t1", "page": "1", "pageSize": "5" })
    );
    let (b, c) = ok_bot();
    b.todo().delete_comment("t1", "c1").await;
    assert_eq!(
        only(&c, "delete_todo_comment"),
        json!({ "taskId": "t1", "commentId": "c1" })
    );
}

#[tokio::test]
async fn tag_commands() {
    let (b, c) = ok_bot();
    b.todo().add_tag_to_task("t1", ["a,b"]).await;
    assert_eq!(
        only(&c, "tag_todo"),
        json!({ "TodoTagRequest": { "taskId": "t1", "tagCodes": ["a", "b"] } })
    );
    let (b, c) = ok_bot();
    b.todo().delete_tag(["a"]).await;
    assert_eq!(
        only(&c, "delete_todo_tag"),
        json!({ "UserTagDeleteRequest": { "tagCodes": ["a"] } })
    );
    let (b, c) = ok_bot();
    b.todo().update_tag(json!(r#"[{"code":"a","name":"新"}]"#))
        .await;
    assert_eq!(
        only(&c, "update_todo_tag"),
        json!({ "UserTagAddRequest": { "userTags": [{ "code": "a", "name": "新" }] } })
    );
    let r = b.todo().update_tag(json!({ "code": "a" })).await;
    assert!(!r.ok);
    let (b, c) = ok_bot();
    b.todo().list_tags().await;
    assert_eq!(only(&c, "list_todo_tags"), json!({}));
    let (b, c) = ok_bot();
    b.todo().create_tag("  项目 ").await;
    assert_eq!(
        only(&c, "create_todo_tag"),
        json!({ "UserTagAddRequest": { "userTags": [{ "name": "项目" }] } })
    );
}

/* ---------------- 快捷命令 ---------------- */

#[tokio::test]
async fn get_my_tasks_page_projection() {
    let (b, c) = bot(false, |_, _| {
        Ok(
            json!({ "success": true, "result": { "hasMore": true, "todoCards": [
            { "taskId": 1, "subject": "A", "priority": 40, "noise": 1 }
        ] } }),
        )
    });
    let r = b
        .todo().list_my_tasks(TodoGetMyTasksOptions {
            status: Some(false),
            priority: vec![40, 30],
            plan_finish_end: Some(99),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        only(&c, "get_user_todos_in_current_org"),
        json!({ "pageNum": "1", "pageSize": "20", "todoStatus": "false", "priorityList": [40, 30],
                "roleTypes": ["executor"], "planFinishDateEnd": 99 })
    );
    assert_eq!(
        r.data.unwrap(),
        json!({ "count": 1, "todos": [{ "taskId": "1", "subject": "A", "priority": 40 }],
                "page": 1, "size": 20, "hasMore": true })
    );
}

#[tokio::test]
async fn get_my_tasks_validation_and_all() {
    let (b, c) = ok_bot();
    for o in [
        TodoGetMyTasksOptions {
            size: Some(21),
            ..Default::default()
        },
        TodoGetMyTasksOptions {
            page: Some(0),
            ..Default::default()
        },
        TodoGetMyTasksOptions {
            priority: vec![15],
            ..Default::default()
        },
        TodoGetMyTasksOptions {
            role_types: vec!["x".into()],
            ..Default::default()
        },
        TodoGetMyTasksOptions {
            max_pages: Some(3),
            ..Default::default()
        },
        TodoGetMyTasksOptions {
            all: true,
            max_pages: Some(41),
            ..Default::default()
        },
    ] {
        assert!(!b.todo().list_my_tasks(o).await.ok);
    }
    assert!(tools(&c).is_empty());

    let (b, c) = bot(false, |_, a| {
        let p = a["pageNum"].as_str().unwrap();
        Ok(
            json!({ "result": { "hasMore": p == "1", "todoCards": [{ "taskId": format!("t{p}") }] } }),
        )
    });
    let r = b
        .todo().list_my_tasks(TodoGetMyTasksOptions {
            all: true,
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    assert_eq!(r.data.unwrap()["count"], json!(2));
    assert_eq!(
        arg(&c, "get_user_todos_in_current_org", 1)["pageNum"],
        json!("2")
    );
    // hasMore 一直为 true → 达到页数上限报错
    let (b, _) = bot(false, |_, _| {
        Ok(json!({ "hasMore": true, "todoCards": [] }))
    });
    let r = b
        .todo().list_my_tasks(TodoGetMyTasksOptions {
            all: true,
            max_pages: Some(2),
            ..Default::default()
        })
        .await;
    assert_eq!(r.error_code.as_deref(), Some("pagination_limit_reached"));
}

#[tokio::test]
async fn shortcut_list_sub_attachment_comment_get() {
    let (b, c) = bot(false, |_, _| {
        Ok(json!({ "result": { "list": [{ "id": "s1", "title": "子", "deadline": 5 }] } }))
    });
    let r = b.todo().list_subtasks("t1").await;
    assert_eq!(
        only(&c, "list_sub_tasks"),
        json!({ "todoSubTaskListRequest": { "taskId": "t1" } })
    );
    assert_eq!(
        r.data.unwrap(),
        json!({ "count": 1, "subTasks": [{ "taskId": "s1", "subject": "子", "dueTime": 5 }] })
    );

    let (b, c) = bot(false, |_, _| {
        Ok(
            json!({ "result": { "attachmentList": [{ "fileId": "f1", "name": "a.pdf", "size": 3 }] } }),
        )
    });
    let r = b.todo().list_attachments("t1").await;
    assert_eq!(
        only(&c, "list_todo_attachment"),
        json!({ "todoAttachmentListRequest": { "taskId": "t1" } })
    );
    assert_eq!(
        r.data.unwrap()["attachments"],
        json!([{ "attachmentId": "f1", "fileName": "a.pdf", "fileSize": 3 }])
    );

    let (b, c) = bot(false, |_, _| {
        Ok(json!({ "result": { "comments": [{ "commentId": 7, "text": "hi", "userId": "u" }] } }))
    });
    let r = b.todo().list_comments("t1", Some(2), Some(10)).await;
    assert_eq!(
        only(&c, "list_todo_comment"),
        json!({ "taskId": "t1", "page": "2", "pageSize": "10" })
    );
    assert_eq!(
        r.data.unwrap()["comments"],
        json!([{ "commentId": "7", "content": "hi", "creatorId": "u" }])
    );
    assert!(!b.todo().list_comments("t1", None, Some(21)).await.ok);

    let (b, c) = bot(false, |_, _| Ok(detail("t1", json!({ "subject": "S" }))));
    let r = b.todo().get_task("t1").await;
    assert_eq!(only(&c, "get_todo_detail"), json!({ "taskId": "t1" }));
    assert_eq!(r.data.unwrap(), json!({ "taskId": "t1", "subject": "S" }));
    let (b, _) = bot(false, |_, _| Ok(detail("t2", json!({}))));
    assert_eq!(
        b.todo().get_task("t1").await.error_code.as_deref(),
        Some("identity_mismatch")
    );
}

#[tokio::test]
async fn shortcut_create_verifies_readback() {
    let (b, c) = bot(false, |tool, _| {
        Ok(match tool {
            "create_personal_todo" => json!({ "success": true, "result": { "taskId": "99" } }),
            _ => detail("99", json!({ "subject": "提交报告" })),
        })
    });
    let r = b
        .todo().create_task(TodoWriteOptions {
            title: Some("提交报告".into()),
            executors: vec!["u1".into()],
            due: Some("2026-03-10T18:00:00+08:00".into()),
            priority: Some(30),
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(tools(&c), vec!["create_personal_todo", "get_todo_detail"]);
    assert_eq!(
        arg(&c, "create_personal_todo", 0),
        json!({ "PersonalTodoCreateVO": { "subject": "提交报告", "executorIds": ["u1"],
            "dueTime": 1773136800000i64, "priority": 30 } })
    );
    assert_eq!(arg(&c, "get_todo_detail", 0), json!({ "taskId": "99" }));
    let d = r.data.unwrap();
    assert_eq!(d["taskId"], json!("99"));
    assert_eq!(d["verified"], json!(true));

    // 没有 success 回执 → 失败
    let (b, _) = bot(false, |_, _| Ok(json!({ "result": { "taskId": "1" } })));
    let r = b
        .todo().create_task(TodoWriteOptions {
            title: Some("x".into()),
            executors: vec!["u".into()],
            ..Default::default()
        })
        .await;
    assert_eq!(r.error_code.as_deref(), Some("missing_success_receipt"));
    // 严格 RFC3339、priority 只接受 10/20/30/40
    let (b, c) = ok_bot();
    for o in [
        TodoWriteOptions {
            title: Some("x".into()),
            executors: vec!["u".into()],
            due: Some("2026-03-10".into()),
            ..Default::default()
        },
        TodoWriteOptions {
            title: Some("x".into()),
            executors: vec!["u".into()],
            priority: Some(5),
            ..Default::default()
        },
        TodoWriteOptions {
            title: Some("x".into()),
            ..Default::default()
        },
    ] {
        assert!(!b.todo().create_task(o).await.ok);
    }
    assert!(tools(&c).is_empty());
}

#[tokio::test]
async fn shortcut_update_verifies_fields() {
    let (b, c) = bot(false, |tool, _| {
        Ok(match tool {
            "update_todo_task" => json!({ "success": true }),
            _ => detail("t1", json!({ "subject": "新", "priority": "40" })),
        })
    });
    let r = b
        .todo().update_task(
            "t1",
            TodoWriteOptions {
                title: Some("新".into()),
                priority: Some(40),
                ..Default::default()
            },
        )
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        arg(&c, "update_todo_task", 0),
        json!({ "TodoUpdateRequest": { "taskId": "t1", "subject": "新", "priority": 40 } })
    );
    let (b, _) = bot(false, |tool, _| {
        Ok(match tool {
            "update_todo_task" => json!({ "success": true }),
            _ => detail("t1", json!({ "subject": "旧" })),
        })
    });
    let r = b
        .todo().update_task(
            "t1",
            TodoWriteOptions {
                title: Some("新".into()),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(r.error_code.as_deref(), Some("verification_mismatch"));
    assert!(!b.todo().update_task("t1", TodoWriteOptions::default()).await.ok);
}

#[tokio::test]
async fn shortcut_complete_and_reopen() {
    let state = Arc::new(Mutex::new(false));
    let s = state.clone();
    let (b, c) = bot(false, move |tool, a| {
        Ok(match tool {
            "update_todo_done_status" => {
                *s.lock().unwrap() = a["isDone"] == json!("true");
                json!({ "success": true })
            }
            _ => detail("t1", json!({ "isDone": *s.lock().unwrap() })),
        })
    });
    let r = b.todo().complete_task("t1").await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        tools(&c),
        vec![
            "get_todo_detail",
            "update_todo_done_status",
            "get_todo_detail"
        ]
    );
    assert_eq!(
        arg(&c, "update_todo_done_status", 0),
        json!({ "taskId": "t1", "isDone": "true" })
    );
    assert_eq!(r.data.unwrap()["alreadyInTargetState"], json!(false));
    // 已经是完成状态 → 不写
    let r = b.todo().complete_task("t1").await;
    assert_eq!(r.data.unwrap()["alreadyInTargetState"], json!(true));
    assert_eq!(tools(&c).len(), 4);
    let r = b.todo().reopen_task("t1").await;
    assert!(r.ok);
    assert_eq!(
        arg(&c, "update_todo_done_status", 1),
        json!({ "taskId": "t1", "isDone": "false" })
    );
    // dry_run：只预览
    let (b, c) = bot(true, |_, _| Ok(json!({})));
    let r = b.todo().reopen_task("t1").await;
    assert!(r.dry_run);
    assert!(tools(&c).is_empty());
}

#[tokio::test]
async fn shortcut_search_filters_subject() {
    let (b, c) = bot(false, |_, a| {
        let p = a["pageNum"].as_str().unwrap();
        let cards = if p == "1" {
            json!([{ "taskId": "1", "subject": "写周报" }, { "taskId": "2", "subject": "开会" }])
        } else {
            json!([{ "taskId": "3", "subject": "WEEKLY 周报" }])
        };
        Ok(json!({ "result": { "hasMore": p == "1", "todoCards": cards } }))
    });
    let r = b.todo().search_tasks("周报", Some(false), None).await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        arg(&c, "get_user_todos_in_current_org", 0),
        json!({ "roleTypes": ["creator", "executor", "participant"], "todoStatus": "false",
                "pageNum": "1", "pageSize": "20" })
    );
    let d = r.data.unwrap();
    assert_eq!(d["count"], json!(2));
    assert_eq!(d["complete"], json!(true));
    assert!(!b.todo().search_tasks("", None, None).await.ok);
}

#[tokio::test]
async fn shortcut_comment_identifies_new_comment() {
    let added = Arc::new(Mutex::new(false));
    let a2 = added.clone();
    let (b, c) = bot(false, move |tool, _| {
        Ok(match tool {
            "add_todo_comment" => {
                *a2.lock().unwrap() = true;
                json!({ "success": true })
            }
            _ => {
                let mut list = vec![json!({ "commentId": "c1", "content": "已处理" })];
                if *a2.lock().unwrap() {
                    list.push(json!({ "commentId": "c2", "content": "已处理" }));
                }
                json!({ "result": { "hasMore": false, "list": list } })
            }
        })
    });
    let r = b.todo().add_comment("t1", "已处理").await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        tools(&c),
        vec!["list_todo_comment", "add_todo_comment", "list_todo_comment"]
    );
    assert_eq!(
        arg(&c, "add_todo_comment", 0),
        json!({ "taskId": "t1", "content": "已处理" })
    );
    assert_eq!(
        arg(&c, "list_todo_comment", 0),
        json!({ "taskId": "t1", "page": "1", "pageSize": "20" })
    );
    assert_eq!(r.data.unwrap()["commentId"], json!("c2"));
}

#[tokio::test]
async fn shortcut_reminder_set_and_clear() {
    let (b, c) = ok_bot();
    let r = b
        .todo().set_reminder(
            "t1",
            TodoReminderOptions {
                base_time: Some("dueTime".into()),
                due_date_offset: Some(-30),
                ..Default::default()
            },
        )
        .await;
    assert!(r.ok);
    assert_eq!(
        only(&c, "add_todo_reminder"),
        json!({ "todoReminderAddRequest": { "taskId": "t1", "baseTime": "dueTime", "dueDateOffset": "-30" } })
    );
    assert_eq!(
        r.data.unwrap(),
        json!({ "taskId": "t1", "action": "set", "terminalReceipt": true, "verified": false })
    );
    let (b, c) = ok_bot();
    let r = b
        .todo().set_reminder(
            "t1",
            TodoReminderOptions {
                clear: true,
                ..Default::default()
            },
        )
        .await;
    assert!(r.ok);
    assert_eq!(
        only(&c, "reset_todo_reminder"),
        json!({ "todoReminderUpdateRequest": { "taskId": "t1", "reminderRules": [] } })
    );
    let (b, c) = ok_bot();
    b.todo().set_reminder(
        "t1",
        TodoReminderOptions {
            base_time: Some("customTime".into()),
            at: Some("2026-03-10T18:00:00+08:00".into()),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        only(&c, "add_todo_reminder")["todoReminderAddRequest"]["reminderTimeStamp"],
        json!(1773136800000i64)
    );
    for o in [
        TodoReminderOptions::default(),
        TodoReminderOptions {
            clear: true,
            base_time: Some("dueTime".into()),
            ..Default::default()
        },
        TodoReminderOptions {
            base_time: Some("customTime".into()),
            ..Default::default()
        },
    ] {
        assert!(!b.todo().set_reminder("t1", o).await.ok);
    }
}
