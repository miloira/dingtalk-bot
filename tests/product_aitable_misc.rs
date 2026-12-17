//! dws `aitable` 杂项命令（entity search / ask / supabase api-key / +form-submit / form questions /
//! +resolve-field / +resolve-view / record get）移植的离线测试：假 ToolCaller，不访问钉钉。
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::aitable_misc::*;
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

fn bot(
    dry_run: bool,
    f: impl Fn(&str, &str, &Value) -> Result<Value, DtError> + Send + Sync + 'static,
) -> (DingTalkBot, Calls) {
    let calls: Calls = Default::default();
    let b = DingTalkBot::with_caller(
        BotOptions {
            dry_run,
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

fn calls(c: &Calls) -> Vec<(String, String, Value)> {
    c.lock().unwrap().clone()
}

fn pt(c: &Calls) -> Vec<String> {
    calls(c)
        .iter()
        .map(|(p, t, _)| format!("{p}/{t}"))
        .collect()
}

const KEY: &str = "3f2c1d4e-5a6b-4c7d-8e9f-0a1b2c3d4e5f";

/* ---------------- entity search ---------------- */

#[tokio::test]
async fn entity_search_reads_all_pages_and_dedupes() {
    let (b, c) = bot(false, |_, _, a| {
        Ok(if a.get("cursor").is_none() {
            json!({"success":true,"data":{"candidates":[
                {"name":"<em>客户成功部</em>","description":"总部","department":{"departmentId":"d1"}}
            ],"hasMore":true,"nextCursor":"c2"}})
        } else {
            json!({"success":true,"data":{"candidates":[
                {"name":"客户成功部","department":{"departmentId":"d1"}},
                {"name":"客户成功二部","department":{"departmentKey":"k2"}}
            ],"hasMore":false}})
        })
    });
    let r = b
        .aitable().search_entities(" department ", " 客户成功部 ")
        .await;
    assert!(r.ok, "{r:?}");
    let v = calls(&c);
    assert_eq!(v.len(), 2);
    assert_eq!(v[0].0, "aitable");
    assert_eq!(v[0].1, "search_entities");
    assert_eq!(
        v[0].2,
        json!({"entityType":"DEPARTMENT","keyword":"客户成功部","limit":50})
    );
    assert_eq!(
        v[1].2,
        json!({"entityType":"DEPARTMENT","keyword":"客户成功部","limit":50,"cursor":"c2"})
    );
    let d = r.data.unwrap();
    assert_eq!(d["entityType"], "DEPARTMENT");
    assert_eq!(d["keyword"], "客户成功部");
    assert_eq!(
        d["candidates"],
        json!([
            {"name":"客户成功部","description":"总部","reference":{"departmentId":"d1"}},
            {"name":"客户成功二部","reference":{"departmentKey":"k2"}}
        ])
    );
}

#[tokio::test]
async fn entity_search_validates_and_fails_closed() {
    let (b, c) = bot(false, |_, _, _| {
        Ok(
            json!({"success":true,"candidates":[{"name":"张三","person":{"userId":"u","corpId":"c"}}]}),
        )
    });
    assert!(!b.aitable().search_entities("USER", "张三").await.ok);
    let long = "字".repeat(101);
    let r = b.aitable().search_entities("PERSON", &long).await;
    assert_eq!(r.error_code.as_deref(), Some("invalid_entity_reference"));
    assert!(calls(&c).is_empty());
    // 缺少 hasMore：候选集不完整，不返回部分结果。
    let r = b.aitable().search_entities("PERSON", "张三").await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("resolution_incomplete"));
    assert_eq!(pt(&c), vec!["aitable/search_entities"]);
}

/* ---------------- ask ---------------- */

fn ask_data(status: &str) -> Value {
    json!({"success":true,"status":"success","data":{
        "status":status,"askId":"ask1","claims":[{"text":"共 3 家"}],"queries":[],"markdown":"**3**"
    }})
}

#[tokio::test]
async fn ask_calls_main_and_returns_data() {
    let (b, c) = bot(false, |_, _, _| Ok(ask_data("done")));
    let r = b
        .aitable().ask_question(AitableAskOptions {
            base_id: " base1 ".into(),
            question: Some(" 10月拜访了多少家门店 ".into()),
            table_ids: vec!["t1,t2".into()],
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let v = calls(&c);
    assert_eq!(v.len(), 1);
    assert_eq!(
        (v[0].0.as_str(), v[0].1.as_str()),
        ("aitable", "otable_ask")
    );
    assert_eq!(
        v[0].2,
        json!({"baseId":"base1","question":"10月拜访了多少家门店","tableIds":["t1","t2"]})
    );
    assert_eq!(r.data.unwrap()["markdown"], "**3**");
}

#[tokio::test]
async fn ask_falls_back_to_helper_and_continues_pending() {
    let (b, c) = bot(false, |p, _, _| {
        if p == "aitable" {
            Err(DtError::api("otable_ask: tool not found"))
        } else {
            Ok(ask_data("pending"))
        }
    });
    let r = b
        .aitable().ask_question(AitableAskOptions {
            base_id: "base1".into(),
            ask_id: Some("ask1".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.tool.as_deref(), Some("aitable-helper/otable_ask"));
    assert_eq!(r.data.unwrap()["status"], "pending");
    assert_eq!(
        pt(&c),
        vec!["aitable/otable_ask", "aitable-helper/otable_ask"]
    );
    assert_eq!(calls(&c)[1].2, json!({"baseId":"base1","askId":"ask1"}));
}

#[tokio::test]
async fn ask_validates_flags_and_response() {
    let (b, c) = bot(false, |_, _, _| {
        Ok(json!({"success":true,"status":"success","data":{"claims":[]}}))
    });
    let both = b
        .aitable().ask_question(AitableAskOptions {
            base_id: "b".into(),
            question: Some("q".into()),
            ask_id: Some("a".into()),
            ..Default::default()
        })
        .await;
    assert!(!both.ok);
    let tables = b
        .aitable().ask_question(AitableAskOptions {
            base_id: "b".into(),
            question: Some("q".into()),
            table_ids: (1..=7).map(|i| format!("t{i}")).collect(),
            ..Default::default()
        })
        .await;
    assert!(tables.error.unwrap().contains("at most 6"));
    assert!(calls(&c).is_empty());
    let missing_md = b
        .aitable().ask_question(AitableAskOptions {
            base_id: "b".into(),
            question: Some("q".into()),
            ..Default::default()
        })
        .await;
    assert!(!missing_md.ok);
    assert!(missing_md.error.unwrap().contains("missing markdown"));
}

/* ---------------- supabase api-key ---------------- */

#[tokio::test]
async fn api_key_create_list_revoke() {
    let (b, c) = bot(false, |_, t, a| {
        Ok(match t {
            "create_sql_sheet_api_key" => json!({"success":true,"status":"success","error":null,
                "data":{"keyId":KEY,"status":"ACTIVE","createdAt":1700000000000i64,"apiKey":"sk-1"}}),
            "list_sql_sheet_api_keys" => json!({"success":true,"status":"success",
                "data":{"keys":[{"keyId":KEY,"status":"ACTIVE","createdAt":1,"createdBy":{"userId":"u","corpId":"c"}}]}}),
            _ => {
                json!({"success":true,"status":"success","data":{"keyId":a["keyId"],"revoked":true}})
            }
        })
    });
    let r = b.aitable().create_api_key(" base1 ").await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        r.data.unwrap(),
        json!({"keyId":KEY,"status":"ACTIVE","createdAt":1700000000000i64,"apiKey":"sk-1"})
    );
    let r = b.aitable().list_api_keys("base1").await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        r.data.unwrap()["keys"][0]["createdBy"],
        json!({"userId":"u","corpId":"c"})
    );
    let r = b.aitable().revoke_api_key("base1", KEY).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.data.unwrap(), json!({"keyId":KEY,"revoked":true}));
    let v = calls(&c);
    assert_eq!(
        pt(&c),
        vec![
            "aitable/create_sql_sheet_api_key",
            "aitable/list_sql_sheet_api_keys",
            "aitable/revoke_sql_sheet_api_key"
        ]
    );
    assert_eq!(v[0].2, json!({"baseId":"base1"}));
    assert_eq!(v[1].2, json!({"baseId":"base1"}));
    assert_eq!(v[2].2, json!({"baseId":"base1","keyId":KEY}));
}

#[tokio::test]
async fn api_key_errors_are_projected() {
    let (b, c) = bot(false, |_, t, _| {
        if t == "create_sql_sheet_api_key" {
            Err(DtError::business("upstream secret text")
                .with_code("SQL_SHEET_API_KEY_ALREADY_EXISTS"))
        } else {
            // 未声明字段：结果不可信。
            Ok(json!({"success":true,"status":"success","data":{"keys":[],"extra":1}}))
        }
    });
    let r = b.aitable().create_api_key("base1").await;
    assert!(!r.ok);
    assert_eq!(
        r.error_code.as_deref(),
        Some("SQL_SHEET_API_KEY_ALREADY_EXISTS")
    );
    assert!(!r.error.unwrap().contains("secret"));
    let r = b.aitable().list_api_keys("base1").await;
    assert_eq!(
        r.error_code.as_deref(),
        Some("SQL_SHEET_API_KEY_OPERATION_FAILED")
    );
    // 非规范 UUID 不发请求。
    let r = b.aitable().revoke_api_key("base1", &KEY.to_uppercase()).await;
    assert!(r.error.unwrap().contains("UUID"));
    assert_eq!(calls(&c).len(), 2);
}

#[tokio::test]
async fn api_key_writes_respect_dry_run() {
    let (b, c) = bot(true, |_, _, _| Ok(json!({})));
    let r = b.aitable().create_api_key("base1").await;
    assert!(r.ok && r.dry_run);
    assert_eq!(r.arguments.unwrap(), json!({"baseId":"base1"}));
    let r = b.aitable().revoke_api_key("base1", KEY).await;
    assert!(r.ok && r.dry_run);
    assert!(calls(&c).is_empty());
}

/* ---------------- +form-submit ---------------- */

fn form_mock(read_back: Value) -> impl Fn(&str, &str, &Value) -> Result<Value, DtError> {
    move |p, t, _| {
        Ok(match (p, t) {
            ("aitable-helper", "list_form_views") => {
                json!({"success":true,"data":{"forms":[{"viewId":"viwF","name":"报名"}]}})
            }
            ("aitable", "submit_form") => json!({"success":true,"data":{"rowId":"rec1"}}),
            ("aitable", "query_records") => {
                json!({"success":true,"data":{"records":[{"recordId":"rec1","cells":read_back.clone()}],"hasMore":false}})
            }
            ("aitable", "get_fields") => json!({"success":true,"data":{"fields":[
                {"fieldId":"fldName","fieldName":"姓名","type":"text"},
                {"fieldId":"fldAge","fieldName":"年龄","type":"number"}
            ]}}),
            other => panic!("unexpected call {other:?}"),
        })
    }
}

#[tokio::test]
async fn form_submit_verified_reads_back_typed_cells() {
    let (b, c) = bot(false, form_mock(json!({"fldName":"张三","fldAge":"18"})));
    let r = b
        .aitable().submit_form_verified(AitableFormSubmitOptions {
            base_id: "base1".into(),
            table_id: "tbl1".into(),
            view_id: "viwF".into(),
            value: json!({"fldName":"张三","fldAge":18}),
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        pt(&c),
        vec![
            "aitable-helper/list_form_views",
            "aitable/submit_form",
            "aitable/query_records",
            "aitable/get_fields"
        ]
    );
    let v = calls(&c);
    assert_eq!(v[0].2, json!({"baseId":"base1","tableId":"tbl1"}));
    // value 以 Go json.Marshal 的形式（键排序）作为字符串发送。
    assert_eq!(
        v[1].2,
        json!({"baseId":"base1","tableId":"tbl1","viewId":"viwF","value":"{\"fldAge\":18,\"fldName\":\"张三\"}"})
    );
    assert_eq!(
        v[2].2,
        json!({"baseId":"base1","tableId":"tbl1","recordIds":["rec1"],"limit":1})
    );
    let d = r.data.unwrap();
    assert_eq!(d["contractVersion"], "aitable.composite.v1");
    assert_eq!(d["operation"], "form_submit");
    assert_eq!(d["status"], "success");
    assert_eq!(d["verification"]["status"], "verified");
    assert_eq!(d["result"]["recordId"], "rec1");
    assert_eq!(d["resolved"]["recordId"], "rec1");
    assert_eq!(
        d["knownSideEffects"],
        json!([{"recordId":"rec1","tool":"submit_form"}])
    );
}

#[tokio::test]
async fn form_submit_verified_mismatch_keeps_receipt() {
    let (b, c) = bot(false, form_mock(json!({"fldName":"李四"})));
    let r = b
        .aitable().submit_form_verified(AitableFormSubmitOptions {
            base_id: "base1".into(),
            table_id: "tbl1".into(),
            view_id: "viwF".into(),
            value: json!("{\"fldName\":\"张三\"}"),
        })
        .await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("aitable_composite_unknown"));
    let d = r.data.unwrap();
    assert_eq!(d["status"], "unknown");
    assert_eq!(d["retryable"], false);
    assert_eq!(d["knownSideEffects"][0]["recordId"], "rec1");
    assert!(d["error"].as_str().unwrap().contains("fldName"));
    // 精确比较即失败且不是类型投影形状：不读字段目录。
    assert_eq!(pt(&c).len(), 3);
}

#[tokio::test]
async fn form_submit_verified_unknown_form_and_dry_run() {
    let (b, c) = bot(false, form_mock(json!({})));
    let r = b
        .aitable().submit_form_verified(AitableFormSubmitOptions {
            base_id: "base1".into(),
            table_id: "tbl1".into(),
            view_id: "viwOther".into(),
            value: json!({"f":1}),
        })
        .await;
    assert!(!r.ok);
    assert!(r.error.unwrap().contains("absent"));
    assert_eq!(pt(&c), vec!["aitable-helper/list_form_views"]);
    let empty = b
        .aitable().submit_form_verified(AitableFormSubmitOptions {
            base_id: "base1".into(),
            table_id: "tbl1".into(),
            view_id: "viwF".into(),
            value: json!({}),
        })
        .await;
    assert!(empty.error.unwrap().contains("不能为空对象"));

    let (b, c) = bot(true, form_mock(json!({})));
    let r = b
        .aitable().submit_form_verified(AitableFormSubmitOptions {
            base_id: "base1".into(),
            table_id: "tbl1".into(),
            view_id: "viwF".into(),
            value: json!({"f":1}),
        })
        .await;
    assert!(r.ok && r.dry_run);
    assert_eq!(r.data.unwrap()["status"], "planned");
    assert!(calls(&c).is_empty());
}

/* ---------------- form questions ---------------- */

#[tokio::test]
async fn form_questions_create_and_delete_reuse_field_tools() {
    let (b, c) = bot(false, |_, t, _| {
        Ok(match t {
            "create_fields" => {
                json!({"success":true,"data":{"results":[{"fieldId":"fld1","fieldName":"电话","success":true}]}})
            }
            _ => json!({"success":true}),
        })
    });
    let r = b
        .aitable().create_form_questions(AitableFormQuestionsCreateOptions {
            base_id: "base1".into(),
            table_id: "tbl1".into(),
            name: Some("电话".into()),
            field_type: Some("text".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let r = b
        .aitable().delete_form_questions("base1", "tbl1", "fld1")
        .await;
    assert!(r.ok, "{r:?}");
    let v = calls(&c);
    assert_eq!(
        pt(&c),
        vec!["aitable/create_fields", "aitable/delete_field"]
    );
    assert_eq!(
        v[0].2,
        json!({"baseId":"base1","tableId":"tbl1","fields":[{"fieldName":"电话","type":"text"}]})
    );
    assert_eq!(
        v[1].2,
        json!({"baseId":"base1","tableId":"tbl1","fieldId":"fld1","confirm":true})
    );
}

/* ---------------- +resolve-field / +resolve-view ---------------- */

#[tokio::test]
async fn resolve_child_names_exactly() {
    let (b, c) = bot(false, |_, t, _| {
        Ok(match t {
            "get_fields" => json!({"success":true,"data":{"fields":[
                {"fieldId":"f1","fieldName":"标题"},{"fieldId":"f2","fieldName":"标题2"}
            ]}}),
            _ => json!({"success":true,"data":{"views":[
                {"viewId":"v1","viewName":"看板"},{"viewId":"v2","viewName":"看板"}
            ]}}),
        })
    });
    let r = b.aitable().resolve_field("base1", "tbl1", " 标题 ").await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        r.data.unwrap(),
        json!({"status":"resolved","entityType":"field","query":"标题","matchType":"exact","selected":{"id":"f1","name":"标题"}})
    );
    let r = b.aitable().resolve_view("base1", "tbl1", "看板").await;
    assert_eq!(r.error_code.as_deref(), Some("target_ambiguous"));
    let r = b.aitable().resolve_field("base1", "tbl1", "不存在").await;
    assert_eq!(r.error_code.as_deref(), Some("target_not_found"));
    let r = b.aitable().resolve_field("base/1", "tbl1", "标题").await;
    assert!(!r.ok);
    let v = calls(&c);
    assert_eq!(
        pt(&c),
        vec![
            "aitable/get_fields",
            "aitable/get_views",
            "aitable/get_fields"
        ]
    );
    assert_eq!(v[0].2, json!({"baseId":"base1","tableId":"tbl1"}));
}

#[tokio::test]
async fn resolve_refuses_incomplete_directory() {
    let (b, _) = bot(false, |_, _, _| {
        Ok(
            json!({"success":true,"data":{"fields":[{"fieldId":"f1","fieldName":"标题"}],"hasMore":true,"nextCursor":"n"}}),
        )
    });
    let r = b.aitable().resolve_field("base1", "tbl1", "标题").await;
    assert_eq!(r.error_code.as_deref(), Some("target_incomplete"));
}

/* ---------------- record get ---------------- */

#[tokio::test]
async fn record_get_queries_by_ids() {
    let (b, c) = bot(false, |_, _, _| {
        Ok(
            json!({"success":true,"data":{"records":[{"recordId":"rec1","cells":{}}],"hasMore":false}}),
        )
    });
    let missing = b
        .aitable().get_record(AitableRecordGetOptions {
            base_id: "base1".into(),
            table_id: "tbl1".into(),
            ..Default::default()
        })
        .await;
    assert!(missing.error.unwrap().contains("record-ids"));
    assert!(calls(&c).is_empty());
    let r = b
        .aitable().get_record(AitableRecordGetOptions {
            base_id: "base1".into(),
            table_id: "tbl1".into(),
            record_ids: vec!["rec1, rec2".into()],
            field_ids: vec!["fldA".into()],
        })
        .await;
    assert!(r.ok, "{r:?}");
    let v = calls(&c);
    assert_eq!(v.len(), 1);
    assert_eq!(
        (v[0].0.as_str(), v[0].1.as_str()),
        ("aitable", "query_records")
    );
    assert_eq!(v[0].2["baseId"], "base1");
    assert_eq!(v[0].2["tableId"], "tbl1");
    assert_eq!(v[0].2["recordIds"], json!(["rec1", "rec2"]));
    assert_eq!(v[0].2["fieldIds"], json!(["fldA"]));
}
