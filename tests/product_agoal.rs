//! `agoal` 产品移植的离线测试：假 ToolCaller，不访问钉钉。
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::agoal::*;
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

fn bot(
    respond: impl Fn(&str, &Value) -> Result<Value, DtError> + Send + Sync + 'static,
) -> (DingTalkBot, Calls) {
    bot_with(false, respond)
}

fn last(c: &Calls) -> (String, String, Value) {
    c.lock().unwrap().last().cloned().unwrap()
}

#[tokio::test]
async fn report_statistics_validates_and_projects() {
    let (b, c) = bot(|_, _| {
        Ok(json!({ "success": true, "content": [ { "templateId": "t1", "title": "周报" } ] }))
    });
    let r = b.agoal().get_report_statistics(Some("周")).await;
    assert!(r.ok, "{r:?}");
    let (p, t, a) = last(&c);
    assert_eq!(
        (p.as_str(), t.as_str()),
        ("agoal", "list_report_statistics")
    );
    assert_eq!(a, json!({ "keyword": "周" }));
    assert_eq!(r.data.unwrap()["count"], 1);

    let (b, c) = bot(|_, _| Ok(json!({ "success": true, "content": [ { "title": "x" } ] })));
    let r = b.agoal().get_report_statistics(None).await;
    assert_eq!(r.error_code.as_deref(), Some("missing_item_id"));
    assert_eq!(last(&c).2, json!({}));

    let (b, _) = bot(|_, _| Ok(json!({ "success": true, "errorCode": "E1", "content": [] })));
    let r = b.agoal().get_report_statistics(None).await;
    assert_eq!(r.error_code.as_deref(), Some("conflicting_error"));
    let (b, _) = bot(|_, _| Ok(json!({ "content": [] })));
    assert_eq!(
        b.agoal().get_report_statistics(None).await.error_code.as_deref(),
        Some("missing_success")
    );
}

#[tokio::test]
async fn obj_templates_checks_page_echo() {
    let (b, c) = bot(|_, a| {
        Ok(json!({ "success": true, "content": {
            "page": a["page"], "pageSize": a["pageSize"], "totalCount": 3,
            "result": [ { "id": "m1" } ]
        } }))
    });
    let r = b
        .agoal().list_obj_templates(AgoalObjTemplateListOptions {
            keyword: Some("业绩".into()),
            page: Some(2),
            page_size: Some(1),
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        last(&c).2,
        json!({ "page": 2, "pageSize": 1, "keyword": "业绩" })
    );
    let d = r.data.unwrap();
    assert_eq!(
        (d["page"].clone(), d["totalCount"].clone()),
        (json!(2), json!(3))
    );

    let r = b
        .agoal().list_obj_templates(AgoalObjTemplateListOptions {
            page_size: Some(101),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(c.lock().unwrap().len(), 1);

    let (b, _) = bot(|_, _| {
        Ok(
            json!({ "success": true, "content": { "page": 1, "pageSize": 10, "totalCount": 0, "result": [] } }),
        )
    });
    let r = b.agoal().list_obj_templates(Default::default()).await;
    assert_eq!(r.error_code.as_deref(), Some("pagination_mismatch"));
}

#[tokio::test]
async fn contract_fields_and_user_rules_filter_locally() {
    let (b, c) = bot(|t, _| match t {
        "list_op_contract_fields" => Ok(json!({ "success": true, "content": [
            { "id": "f1", "title": "营收" }, { "id": "f2", "code": "COST" } ] })),
        _ => Ok(
            json!({ "success": true, "content": { "rules": [ { "id": "r1" }, { "id": "r2" } ] } }),
        ),
    });
    let r = b.agoal().list_contract_fields(Some("cost")).await;
    assert_eq!(
        r.data.unwrap()["fields"],
        json!([{ "id": "f2", "code": "COST" }])
    );
    assert_eq!(last(&c).2, json!({}));
    let r = b.agoal().list_user_rules(Some("u1"), Some("r2")).await;
    let (_, t, a) = last(&c);
    assert_eq!(
        (t.as_str(), a),
        ("get_user_rules", json!({ "dingUserId": "u1" }))
    );
    assert_eq!(r.data.unwrap()["count"], 1);
}

#[tokio::test]
async fn submit_detail_single_page_and_keyword_traversal() {
    let (b, c) = bot(|_, a| {
        let page = a["page"].as_i64().unwrap();
        let size = a["pageSize"].as_i64().unwrap();
        let rows: Vec<Value> = if size == 100 && page == 1 {
            (0..100)
                .map(|i| json!({ "reportId": format!("r{i}"), "user": { "dingUserId": format!("u{i}"), "name": if i % 2 == 0 { "张三" } else { "李四" }, "phone": "x" } }))
                .collect()
        } else if size == 100 && page == 2 {
            vec![json!({ "user": { "id": "u100", "name": "张三丰" } })]
        } else {
            vec![
                json!({ "user": { "dingUserId": "u1", "name": "张三", "mobile": "secret" }, "reportId": "r1", "x": 1 }),
            ]
        };
        Ok(
            json!({ "success": true, "content": { "page": page, "pageSize": size, "totalCount": 101, "result": rows } }),
        )
    });
    let r = b
        .agoal().get_report_submit_detail(AgoalSubmitDetailOptions {
            template_id: "t1".into(),
            submit_state: "late".into(),
            query_date: Some("2026-06-17T20:00:00Z".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        last(&c).2,
        json!({ "templateId": "t1", "submitState": "LATE", "queryDate": "2026-06-18", "page": 1, "pageSize": 20 })
    );
    let d = r.data.unwrap();
    assert_eq!(
        d["submissions"][0],
        json!({ "user": { "dingUserId": "u1", "name": "张三" }, "reportId": "r1" })
    );

    c.lock().unwrap().clear();
    let r = b
        .agoal().get_report_submit_detail(AgoalSubmitDetailOptions {
            template_id: "t1".into(),
            submit_state: "ON_TIME".into(),
            keyword: Some("张三".into()),
            page: Some(2),
            page_size: Some(50),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(c.lock().unwrap().len(), 2);
    let d = r.data.unwrap();
    assert_eq!(d["totalCount"], 51);
    assert_eq!(d["count"], 1);
    assert_eq!(d["submissions"][0]["user"]["id"], "u100");

    let r = b
        .agoal().get_report_submit_detail(AgoalSubmitDetailOptions {
            template_id: "t1".into(),
            submit_state: "BAD".into(),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
}

#[tokio::test]
async fn atomic_reads_map_flags() {
    let (b, c) = bot(|_, _| Ok(json!({ "ok": 1 })));
    let r = b.agoal().list_strategies("PERSONAL", "u1", Some("rq")).await;
    assert!(r.ok);
    assert_eq!(
        last(&c),
        (
            "agoal".into(),
            "list_strategy_decodings".into(),
            json!({ "scopeType": "PERSONAL", "openId": "u1", "requestId": "rq" })
        )
    );
    assert!(!b.agoal().list_strategies("", "u1", None).await.ok);
    b.agoal().get_strategy("p1", None).await;
    assert_eq!(last(&c).2, json!({ "profileId": "p1" }));
    b.agoal().list_contracts("DEPT", "d1", None).await;
    assert_eq!(last(&c).1, "list_op_contracts");
    b.agoal().get_contract("c1", None).await;
    assert_eq!(last(&c).2, json!({ "contractId": "c1" }));
    b.agoal().list_contract_fields_atomic(Some("r")).await;
    assert_eq!(last(&c).2, json!({ "requestId": "r" }));
    b.agoal().get_scorecard("2026-01-01", "d1", None).await;
    assert_eq!(
        last(&c).2,
        json!({ "selectedTime": 1767196800000i64, "deptId": "d1" })
    );
    b.agoal().get_scorecard_entity("s1", "e1", None).await;
    assert_eq!(last(&c).2, json!({ "scId": "s1", "entityId": "e1" }));
    b.agoal().search_scorecard_entities(AgoalPageOptions {
        keyword: Some("业绩".into()),
        page: Some(0),
        page_size: Some(20),
        ..Default::default()
    })
    .await;
    assert_eq!(
        last(&c),
        (
            "agoal".into(),
            "search_score_card_entities".into(),
            json!({ "keyword": "业绩", "pageSize": 20 })
        )
    );
    b.agoal().list_user_rules_atomic(None, None).await;
    assert_eq!(last(&c).2, json!({}));
    b.agoal().list_user_objectives("u1", "r1", "p1, p2", None).await;
    assert_eq!(
        last(&c).2,
        json!({ "dingUserId": "u1", "objectiveRuleId": "r1", "periodIds": ["p1", "p2"] })
    );
    b.agoal().get_report_statistics_atomic(AgoalPageOptions {
        keyword: Some("k".into()),
        ..Default::default()
    })
    .await;
    assert_eq!(last(&c).2, json!({ "keyword": "k" }));
    b.agoal().get_report_submit_detail_atomic(AgoalSubmitDetailAtomicOptions {
        template_id: "t".into(),
        submit_state: "LATE".into(),
        query_date: Some("2026-06-18T00:00:00+08:00".into()),
        page: Some(1),
        ..Default::default()
    })
    .await;
    assert_eq!(
        last(&c).2,
        json!({ "templateId": "t", "submitState": "LATE", "queryDate": "2026-06-18", "page": 1 })
    );
    b.agoal().list_obj_templates_atomic(AgoalPageOptions::default())
        .await;
    assert_eq!(
        last(&c),
        ("agoal".into(), "list_obj_template".into(), json!({}))
    );
}

#[tokio::test]
async fn atomic_writes_respect_dry_run_and_validate_json() {
    let (b, c) = bot_with(true, |_, _| Ok(json!({})));
    let r = b
        .agoal().update_strategy("p1", "[{\"id\":\"e\"}]", None)
        .await;
    assert!(r.ok && r.dry_run);
    assert_eq!(
        r.arguments.unwrap(),
        json!({ "profileId": "p1", "content": [{ "id": "e" }] })
    );
    assert!(!b.agoal().update_strategy("p1", "{}", None).await.ok);
    let r = b
        .agoal().update_contract(AgoalContractUpdateOptions {
            contract_id: "c1".into(),
            dimensions: "[]".into(),
            audit_config: Some("{\"needAudit\":true}".into()),
            ..Default::default()
        })
        .await;
    assert_eq!(
        r.arguments.unwrap(),
        json!({ "contractId": "c1", "dimensions": [], "auditConfig": "{\"needAudit\":true}" })
    );
    let r = b
        .agoal().update_scorecard(AgoalScorecardUpdateOptions {
            dept_id: "d".into(),
            selected_time: "2026-01-01T00:00:00+08:00".into(),
            id: "s".into(),
            tracking_period_type: "MONTHLY".into(),
            content: "[]".into(),
            request_id: None,
        })
        .await;
    assert_eq!(r.tool.as_deref(), Some("agoal/update_score_card"));
    assert_eq!(r.arguments.unwrap()["selectedTime"], 1767196800000i64);
    let r = b
        .agoal().upsert_obj_template(AgoalObjTemplateUpsertOptions {
            dimensions: "[{}]".into(),
            title: Some("T".into()),
            objective_weight: Some(false),
            ..Default::default()
        })
        .await;
    assert_eq!(
        r.arguments.unwrap(),
        json!({ "title": "T", "objectiveWeight": false, "dimensions": "[{}]" })
    );
    assert!(c.lock().unwrap().is_empty());

    let (b, c) = bot(|_, _| Ok(json!({ "success": true })));
    let r = b.agoal().update_strategy("p1", "[]", Some("rq")).await;
    assert!(r.ok && !r.dry_run);
    assert_eq!(
        last(&c),
        (
            "agoal".into(),
            "update_strategy_decoding".into(),
            json!({ "profileId": "p1", "content": [], "requestId": "rq" })
        )
    );
}
