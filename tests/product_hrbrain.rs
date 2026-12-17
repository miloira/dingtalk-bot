//! `hrbrain` 产品（组织大脑）移植的离线测试：假 ToolCaller，不访问钉钉。
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::hrbrain::*;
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

fn bot_dry(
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

fn bot(
    respond: impl Fn(&str, &Value) -> Result<Value, DtError> + Send + Sync + 'static,
) -> (DingTalkBot, Calls) {
    bot_dry(false, respond)
}

fn last(c: &Calls) -> (String, String, Value) {
    c.lock().unwrap().last().cloned().expect("no call")
}

fn page(items: Value, total: i64, has_more: bool) -> Value {
    json!({ "success": true, "result": { "currentPage": 1, "pageSize": 20, "totalCount": total, "hasMore": has_more, "items": items } })
}

#[tokio::test]
async fn list_pools_accepts_both_page_shapes() {
    let (b, c) = bot(|_, _| {
        Ok(
            json!({ "success": true, "content": { "pools": [{ "poolCode": "P1" }], "currentPage": 1, "pageSize": 20, "totalCount": 1 } }),
        )
    });
    let r = b
        .hrbrain().list_pools(HrbrainListPoolsOptions {
            keyword: Some(" 储备 ".into()),
            labels: Some(vec!["a, b".into()]),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let (p, t, a) = last(&c);
    assert_eq!((p.as_str(), t.as_str()), ("hrbrain", "list_talent_pools"));
    assert_eq!(
        a,
        json!({ "currentPage": 1, "pageSize": 20, "keyword": "储备", "labels": ["a", "b"] })
    );
    let d = r.data.unwrap();
    assert_eq!(d["items"][0]["poolCode"], "P1");
    assert_eq!(d["complete"], true);

    let (b, _) = bot(|_, _| {
        Ok(page(
            json!([{ "poolCode": "P1" }, { "poolCode": "P1" }]),
            2,
            false,
        ))
    });
    let r = b
        .hrbrain().list_pools(HrbrainListPoolsOptions::default())
        .await;
    assert_eq!(r.error_code.as_deref(), Some("duplicate_item_identity"));
    let r = b
        .hrbrain().list_pools(HrbrainListPoolsOptions {
            page_size: Some(101),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
}

#[tokio::test]
async fn get_pool_checks_identity() {
    let (b, c) = bot(|_, _| {
        Ok(json!({ "success": true, "result": [{ "poolCode": "P1", "poolName": "x" }] }))
    });
    let r = b.hrbrain().get_pool("P1").await;
    assert!(r.ok, "{r:?}");
    assert_eq!(last(&c).2, json!({ "poolCode": "P1" }));
    assert_eq!(last(&c).1, "get_talent_pool_detail");
    assert_eq!(r.data.unwrap()["value"]["poolName"], "x");
    let r = b.hrbrain().get_pool("P2").await;
    assert_eq!(r.error_code.as_deref(), Some("identity_mismatch"));
}

#[tokio::test]
async fn pool_employees_and_searches() {
    let (b, c) = bot(|_, _| Ok(page(json!([{ "workNo": "W1" }]), 1, false)));
    assert!(b.hrbrain().list_pool_employees("P1", Some(1), None).await.ok);
    assert_eq!(last(&c).1, "list_pool_employees");
    assert_eq!(
        last(&c).2,
        json!({ "poolCode": "P1", "currentPage": 1, "pageSize": 20 })
    );

    let r = b
        .hrbrain().search_employees(HrbrainSearchEmployeesOptions::default())
        .await;
    assert!(!r.ok, "必须至少一个过滤条件");
    let r = b
        .hrbrain().search_employees(HrbrainSearchEmployeesOptions {
            dept_name: Some("技术部".into()),
            job_level: Some("P7".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(last(&c).1, "search_employees");
    assert_eq!(
        last(&c).2,
        json!({ "currentPage": 1, "pageSize": 20, "deptName": "技术部", "jobLevel": "P7" })
    );

    let r = b
        .hrbrain().search_employees_structured(HrbrainSearchStructuredOptions {
            origin_json: r#"{"rules":[],"combinator":"and"}"#.into(),
            fields: r#"[{"label":"姓名","value":"name"}]"#.into(),
            order_by: Some(vec!["name".into()]),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let (_, t, a) = last(&c);
    assert_eq!(t, "search_employees_structured");
    assert_eq!(a["originJson"], r#"{"combinator":"and","rules":[]}"#);
    assert_eq!(a["fields"], json!([{ "label": "姓名", "value": "name" }]));
    assert_eq!(a["orderByClauses"], json!(["name"]));
    let r = b
        .hrbrain().search_employees_structured(HrbrainSearchStructuredOptions {
            origin_json: "{}".into(),
            fields: "[{}]".into(),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
}

#[tokio::test]
async fn profile_collections() {
    let (b, c) = bot(|tool, _| {
        Ok(match tool {
            "get_profile_metadata" => {
                json!({ "success": true, "result": [{ "modelCode": "basic" }] })
            }
            "query_profile_data" => {
                json!({ "success": true, "result": [{ "modelCode": "basic", "name": "张三" }] })
            }
            "get_profile_label" => json!({ "success": true, "result": [{ "workNo": "W1" }] }),
            "get_employee_career" => json!({ "success": true, "result": [{ "careerId": "C1" }] }),
            "get_employee_performance" => json!({ "success": true, "result": [{ "id": 7 }] }),
            "get_search_fields" => json!({ "success": true, "result": [{ "fieldCode": "name" }] }),
            _ => json!({}),
        })
    });
    let r = b.hrbrain().get_profile_metadata("W1").await;
    assert_eq!(r.data.unwrap()["count"], 1);
    assert_eq!(last(&c).2, json!({ "workNo": "W1" }));
    assert!(
        b.hrbrain().query_profiles("W1", r#"[{"modelCode":"basic","fields":["name"]}]"#)
            .await
            .ok
    );
    assert_eq!(last(&c).2["dataQueries"][0]["modelCode"], "basic");
    assert!(!b.hrbrain().query_profiles("W1", "[]").await.ok);
    assert!(
        b.hrbrain().list_profile_labels(&["W1,W2".into()], Some(true))
            .await
            .ok
    );
    assert_eq!(
        last(&c).2,
        json!({ "staffIds": ["W1", "W2"], "allLabel": true })
    );
    assert!(b.hrbrain().get_profile_career("W1").await.ok);
    assert_eq!(last(&c).1, "get_employee_career");
    assert!(b.hrbrain().list_profile_performance("W1").await.ok);
    assert_eq!(last(&c).1, "get_employee_performance");
    assert!(b.hrbrain().search_fields().await.ok);
    assert_eq!(
        (last(&c).1, last(&c).2),
        ("get_search_fields".to_string(), json!({}))
    );

    let (b, _) = bot(|_, _| Ok(json!({ "success": true, "result": null })));
    let r = b.hrbrain().list_profile_labels(&["W1".into()], None).await;
    assert_eq!(r.error_code.as_deref(), Some("missing_result"));
}

#[tokio::test]
async fn pool_writes() {
    let (b, c) = bot(|_, _| Ok(json!({ "success": true })));
    let r = b
        .hrbrain().save_pool(HrbrainPoolSaveOptions {
            pool_name: "储备干部池".into(),
            rule_json: Some(r#"{"a":1}"#.into()),
            pool_tags: Some(r#"[{"label":"x"}]"#.into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(last(&c).1, "create_or_update_pool");
    assert_eq!(
        last(&c).2,
        json!({ "poolName": "储备干部池", "ruleJson": "{\"a\":1}", "poolTags": [{ "label": "x" }] })
    );

    let r = b
        .hrbrain().move_pool_members(HrbrainPoolMoveMembersOptions {
            pool_code: "P1".into(),
            opt_type: "LEAVING".into(),
            staff_ids: vec!["W1, W2".into()],
            remark: Some("转岗".into()),
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(last(&c).1, "entering_or_leaving_pool");
    assert_eq!(
        last(&c).2,
        json!({ "poolCode": "P1", "optType": "LEAVING", "staffIds": ["W1", "W2"], "remark": "转岗" })
    );
    let r = b
        .hrbrain().move_pool_members(HrbrainPoolMoveMembersOptions {
            pool_code: "P1".into(),
            opt_type: "IN".into(),
            staff_ids: vec!["W1".into()],
            remark: None,
        })
        .await;
    assert!(!r.ok);

    let (b, c) = bot_dry(true, |_, _| Ok(json!({})));
    let r = b
        .hrbrain().save_pool(HrbrainPoolSaveOptions {
            pool_name: "x".into(),
            ..Default::default()
        })
        .await;
    assert!(r.ok && r.dry_run);
    assert!(c.lock().unwrap().is_empty());
}
