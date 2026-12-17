//! aitable 视图 / 表单 / 自动化（`products::aitable_view`）的离线测试：假 ToolCaller，不访问钉钉。
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::aitable_view::*;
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

/// respond(product, tool, args)
fn bot(
    dry_run: bool,
    respond: impl Fn(&str, &str, &Value) -> Result<Value, DtError> + Send + Sync + 'static,
) -> (DingTalkBot, Calls) {
    let calls: Calls = Default::default();
    let b = DingTalkBot::with_caller(
        BotOptions {
            dry_run,
            cwd: std::env::temp_dir(),
            ..Default::default()
        },
        Arc::new(Mock {
            calls: calls.clone(),
            respond: Box::new(respond),
        }),
    );
    (b, calls)
}

/// 所有调用的 "product/tool"。
fn tools(c: &Calls) -> Vec<String> {
    c.lock()
        .unwrap()
        .iter()
        .map(|x| format!("{}/{}", x.0, x.1))
        .collect()
}

/// 第 n 次调用 tool 的参数（tool 只写工具名）。
fn arg(c: &Calls, tool: &str, n: usize) -> Value {
    c.lock()
        .unwrap()
        .iter()
        .filter(|x| x.1 == tool)
        .nth(n)
        .unwrap_or_else(|| panic!("no call #{n} to {tool}"))
        .2
        .clone()
}

fn ok(data: Value) -> Result<Value, DtError> {
    Ok(json!({ "success": true, "data": data }))
}

/* ---------------- 视图（view.rs） ---------------- */

fn grid_view(vt: &str) -> Result<Value, DtError> {
    ok(json!({ "views": [{
        "viewId": "v1", "viewType": vt,
        "kanbanCard": {"coverFieldId": "fc"},
        "ganttTimebar": {"startField": "fs"},
        "aggregate": {"f1": "SUM"},
        "filter": [{"operator": "eq", "operands": ["f1", "x"]}],
        "sort": [{"fieldId": "f1", "direction": "asc"}],
        "group": [],
        "columns": ["f1", "f2"],
        "custom": {"widthMap": {"f1": 120}},
        "conditionalFormats": []
    }]}))
}

#[tokio::test]
async fn view_get_projects_and_raw() {
    let (b, c) = bot(false, |_, _, _| {
        ok(json!({"views": [{"id": "v1", "name": "表格", "type": "Grid", "filter": []}]}))
    });
    let r = b
        .aitable().get_view(" B ", "T", &["v1,v2".into(), "v3".into()])
        .await;
    assert!(r.ok, "{:?}", r.error);
    let d = r.data.unwrap();
    assert_eq!(d["count"], 1);
    assert_eq!(d["views"][0]["viewId"], "v1");
    assert_eq!(d["views"][0]["viewName"], "表格");
    assert_eq!(d["views"][0]["viewType"], "Grid");
    assert_eq!(tools(&c), vec!["aitable/get_views"]);
    assert_eq!(
        arg(&c, "get_views", 0),
        json!({"baseId": "B", "tableId": "T", "viewIds": ["v1", "v2", "v3"]})
    );

    let r = b.aitable().get_view_raw("B", "T", &[]).await;
    assert!(r.ok);
    assert_eq!(
        arg(&c, "get_views", 1),
        json!({"baseId": "B", "tableId": "T"})
    );
    assert_eq!(r.data.unwrap()["data"]["views"][0]["id"], "v1");

    // 缺少列表 / 缺少 viewId 都是错误，不是空结果
    let (b, _) = bot(false, |_, _, _| {
        ok(json!({"views": [{"viewName": "orphan"}]}))
    });
    assert!(!b.aitable().get_view("B", "T", &[]).await.ok);
    let (b, c) = bot(false, |_, _, _| ok(json!({})));
    assert!(!b.aitable().get_view("B", "", &[]).await.ok);
    assert!(tools(&c).is_empty());
}

#[tokio::test]
async fn view_get_attrs() {
    let (b, c) = bot(false, |_, _, _| grid_view("Grid"));
    assert_eq!(
        b.aitable().get_view_aggregate("B", "T", "v1")
            .await
            .data
            .unwrap(),
        json!({"f1": "SUM"})
    );
    assert_eq!(
        arg(&c, "get_views", 0),
        json!({"baseId": "B", "tableId": "T", "viewIds": ["v1"]})
    );
    assert_eq!(
        b.aitable().get_view_field_widths("B", "T", "v1")
            .await
            .data
            .unwrap(),
        json!({"f1": 120})
    );
    assert_eq!(
        b.aitable().get_view_filter("B", "T", "v1")
            .await
            .data
            .unwrap()[0]["operator"],
        "eq"
    );
    assert_eq!(
        b.aitable().get_view_sort("B", "T", "v1").await.data.unwrap()[0]["fieldId"],
        "f1"
    );
    assert_eq!(
        b.aitable().get_view_group("B", "T", "v1").await.data.unwrap(),
        json!([])
    );
    assert_eq!(
        b.aitable().get_view_visible_fields("B", "T", "v1")
            .await
            .data
            .unwrap(),
        json!(["f1", "f2"])
    );
    assert_eq!(
        b.aitable().get_view_fill_color_rule("B", "T", "v1")
            .await
            .data
            .unwrap(),
        json!([])
    );
    // Grid 不支持 card / timebar
    let r = b.aitable().get_view_card("B", "T", "v1").await;
    assert!(!r.ok);
    assert!(r.error.unwrap().contains("card"));
    assert!(!b.aitable().get_view_timebar("B", "T", "v1").await.ok);
    assert!(tools(&c).iter().all(|t| t == "aitable/get_views"));

    let (b, _) = bot(false, |_, _, _| grid_view("Kanban"));
    assert_eq!(
        b.aitable().get_view_card("B", "T", "v1").await.data.unwrap(),
        json!({"coverFieldId": "fc"})
    );
    let (b, _) = bot(false, |_, _, _| grid_view("Gantt"));
    assert_eq!(
        b.aitable().get_view_timebar("B", "T", "v1")
            .await
            .data
            .unwrap(),
        json!({"startField": "fs"})
    );
    // 视图不存在
    let (b, _) = bot(false, |_, _, _| ok(json!({"views": []})));
    assert!(b
        .aitable().get_view_sort("B", "T", "v9")
        .await
        .error
        .unwrap()
        .contains("not found"));
}

#[tokio::test]
async fn view_simple_reads() {
    let (b, c) = bot(false, |_, _, _| ok(json!({"locked": true})));
    assert!(b.aitable().get_view_hidden_fields("B", "T", "V").await.ok);
    assert!(b.aitable().get_view_lock("B", "T", "V").await.ok);
    assert!(b.aitable().get_view_frozen_cols("B", "T", "V").await.ok);
    assert!(b.aitable().get_view_row_height("B", "T", "V").await.ok);
    assert_eq!(
        tools(&c),
        vec![
            "aitable/get_hidden_fields_of_view",
            "aitable-helper/get_view_lock_status",
            "aitable-helper/get_frozen_columns_of_view",
            "aitable-helper/get_cell_height_of_view"
        ]
    );
    let want = json!({"baseId": "B", "tableId": "T", "viewId": "V"});
    for t in [
        "get_hidden_fields_of_view",
        "get_view_lock_status",
        "get_frozen_columns_of_view",
        "get_cell_height_of_view",
    ] {
        assert_eq!(arg(&c, t, 0), want);
    }
    assert!(!b.aitable().get_view_lock("B", "T", " ").await.ok);
    assert_eq!(c.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn view_create_validates_and_sends() {
    let (b, c) = bot(false, |_, tool, _| match tool {
        "create_view" => ok(json!({"viewId": "vNew"})),
        _ => ok(json!({})),
    });
    let r = b
        .aitable().create_view(AitableViewCreateOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            view_type: "Kanban".into(),
            name: Some("看板".into()),
            desc: Some(r#"{"text":"说明"}"#.into()),
            config: Some(r#"{"visibleFieldIds":["f1"]}"#.into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(tools(&c), vec!["aitable/create_view"]);
    let a = arg(&c, "create_view", 0);
    assert_eq!(a["viewType"], "Kanban");
    assert_eq!(a["viewName"], "看板");
    assert_eq!(a["viewDescription"], json!({"text": "说明"}));
    assert_eq!(a["config"]["visibleFieldIds"], json!(["f1"]));

    let bad = b
        .aitable().create_view(AitableViewCreateOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            view_type: "grid".into(),
            ..Default::default()
        })
        .await;
    assert!(bad.error.unwrap().contains("case-sensitive"));
    assert_eq!(c.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn view_update_plain_and_dry_run() {
    let (b, c) = bot(false, |_, _, _| ok(json!({"viewId": "V"})));
    let r = b
        .aitable().update_view(AitableViewUpdateOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            view_id: "V".into(),
            name: Some("新名".into()),
            config: Some(r#"{"visibleFieldIds":["f1","f2"]}"#.into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    assert_eq!(
        arg(&c, "update_view", 0),
        json!({"baseId": "B", "tableId": "T", "viewId": "V", "newViewName": "新名",
               "config": {"visibleFieldIds": ["f1", "f2"]}})
    );
    // config 不是对象
    let r = b
        .aitable().update_view(AitableViewUpdateOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            view_id: "V".into(),
            config: Some("[]".into()),
            ..Default::default()
        })
        .await;
    assert!(r.error.unwrap().contains("JSON 对象"));

    let (b, c) = bot(true, |_, _, _| ok(json!({})));
    let r = b
        .aitable().update_view(AitableViewUpdateOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            view_id: "V".into(),
            name: Some("x".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok && r.dry_run);
    assert!(tools(&c).is_empty());
}

#[tokio::test]
async fn view_update_with_filter_reads_back() {
    let (b, c) = bot(false, |_, tool, _| match tool {
        "get_fields" => ok(json!({"fields": [{"fieldId": "f1", "type": "text"}]})),
        "get_views" => ok(json!({"views": [{
            "viewId": "V", "viewType": "Grid", "baseId": "B", "tableId": "T",
            "filter": [{"operator": "eq", "operands": ["f1", "x"]}]
        }]})),
        "update_view" => ok(json!({"viewId": "V"})),
        t => panic!("unexpected {t}"),
    });
    let r = b
        .aitable().update_view(AitableViewUpdateOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            view_id: "V".into(),
            config: Some(r#"{"filter":[{"operator":"eq","operands":["f1","x"]}]}"#.into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    let t = tools(&c);
    assert!(t.contains(&"aitable/get_fields".to_string()));
    assert_eq!(t.iter().filter(|x| *x == "aitable/get_views").count(), 2);
    assert_eq!(
        arg(&c, "update_view", 0)["config"]["filter"][0]["operands"],
        json!(["f1", "x"])
    );
}

#[tokio::test]
async fn view_update_blocks() {
    let (b, c) = bot(false, |_, tool, _| match tool {
        "get_views" => grid_view("Gallery"),
        _ => ok(json!({"viewId": "V"})),
    });
    let r = b
        .aitable().update_view_card(AitableViewUpdateCardOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            view_id: "V".into(),
            no_cover: true,
            cover_mode: Some("auto".into()),
            json: Some(r#"{"coverFieldId":"x","displayFieldName":true}"#.into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(tools(&c), vec!["aitable/get_views", "aitable/update_view"]);
    assert_eq!(
        arg(&c, "update_view", 0),
        json!({"baseId": "B", "tableId": "T", "viewId": "V",
               "config": {"galleryCard": {"coverFieldId": "NONE", "displayFieldName": true, "coverMode": "auto"}}})
    );
    // 互斥：不发任何请求
    let n = c.lock().unwrap().len();
    let r = b
        .aitable().update_view_card(AitableViewUpdateCardOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            view_id: "V".into(),
            no_cover: true,
            cover_field_id: Some("f".into()),
            ..Default::default()
        })
        .await;
    assert!(r.error.unwrap().contains("互斥"));
    assert_eq!(c.lock().unwrap().len(), n);

    // Gallery 不支持 timebar / aggregate
    let r = b
        .aitable().update_view_timebar(AitableViewUpdateTimebarOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            view_id: "V".into(),
            start_field: Some("fs".into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(
        tools(&c)
            .iter()
            .filter(|t| t.ends_with("update_view"))
            .count(),
        1
    );
}

#[tokio::test]
async fn view_update_grid_and_gantt_blocks() {
    let (b, c) = bot(false, |_, tool, _| match tool {
        "get_views" => grid_view("Grid"),
        _ => ok(json!({})),
    });
    let r = b
        .aitable().update_view_aggregate(AitableViewUpdateAggregateOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            view_id: "V".into(),
            field_id: Some("f1".into()),
            action: Some("SUM".into()),
            clear_field_ids: vec!["f2,f3".into()],
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        arg(&c, "update_view", 0)["config"],
        json!({"aggregate": {"f1": "SUM", "f2": null, "f3": null}})
    );
    let r = b
        .aitable().update_view_field_widths(AitableViewUpdateFieldWidthsOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            view_id: "V".into(),
            field_id: Some("f1".into()),
            width: Some(200),
            json: Some(r#"{"f2":80}"#.into()),
        })
        .await;
    assert!(r.ok);
    assert_eq!(
        arg(&c, "update_view", 1)["config"],
        json!({"fieldWidths": {"f2": 80, "f1": 200}})
    );
    let r = b
        .aitable().update_view_field_widths(AitableViewUpdateFieldWidthsOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            view_id: "V".into(),
            field_id: Some("f1".into()),
            ..Default::default()
        })
        .await;
    assert!(r.error.unwrap().contains("--width"));
    assert!(
        !b.aitable().update_view_aggregate(AitableViewUpdateAggregateOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            view_id: "V".into(),
            field_id: Some("f1".into()),
            ..Default::default()
        })
        .await
        .ok
    );

    let (b, c) = bot(false, |_, tool, _| match tool {
        "get_views" => grid_view("Gantt"),
        _ => ok(json!({})),
    });
    let r = b
        .aitable().update_view_timebar(AitableViewUpdateTimebarOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            view_id: "V".into(),
            start_field: Some("fs".into()),
            timeline_scale: Some("month".into()),
            official_holiday: Some(true),
            color_configs: Some("[]".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        arg(&c, "update_view", 0)["config"],
        json!({"ganttTimebar": {"startField": "fs", "timelineScale": "month", "officialHoliday": true, "colorConfigs": []}})
    );
}

#[tokio::test]
async fn view_update_arrays_and_name() {
    let (b, c) = bot(false, |_, _, _| ok(json!({})));
    let r = b
        .aitable().update_view_visible_fields("B", "T", "V", &["a,b".into()], None)
        .await;
    assert!(r.ok);
    assert_eq!(
        arg(&c, "update_view", 0),
        json!({"baseId": "B", "tableId": "T", "viewId": "V", "config": {"visibleFieldIds": ["a", "b"]}})
    );
    // --json 优先
    b.aitable().update_view_visible_fields("B", "T", "V", &["a".into()], Some(r#"["z"]"#))
        .await;
    assert_eq!(
        arg(&c, "update_view", 1)["config"]["visibleFieldIds"],
        json!(["z"])
    );
    assert!(
        !b.aitable().update_view_visible_fields("B", "T", "V", &[], None)
            .await
            .ok
    );
    assert!(
        !b.aitable().update_view_visible_fields("B", "T", "V", &[], Some("[1]"))
            .await
            .ok
    );

    let r = b
        .aitable().update_view_sort("B", "T", "V", r#"{"fieldId":"f1","direction":"asc"}"#)
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        arg(&c, "update_view", 2)["config"]["sort"],
        json!([{"fieldId": "f1", "direction": "asc"}])
    );
    let r = b
        .aitable().update_view_group("B", "T", "V", r#"[{"fieldId":"f2","direction":"desc"}]"#)
        .await;
    assert!(r.ok);
    assert_eq!(
        arg(&c, "update_view", 3)["config"]["group"][0]["fieldId"],
        "f2"
    );
    assert!(!b.aitable().update_view_sort("B", "T", "V", "").await.ok);

    let r = b.aitable().update_view_name("B", "T", "V", "新名字").await;
    assert!(r.ok);
    assert_eq!(
        arg(&c, "update_view", 4),
        json!({"baseId": "B", "tableId": "T", "viewId": "V", "newViewName": "新名字"})
    );
    assert!(tools(&c).iter().all(|t| t == "aitable/update_view"));
}

#[tokio::test]
async fn view_lock_frozen_height_color_duplicate_delete() {
    let (b, c) = bot(false, |_, _, _| ok(json!({})));
    assert!(b.aitable().lock_view("B", "T", "V", false).await.ok);
    assert!(b.aitable().lock_view("B", "T", "V", true).await.ok);
    assert_eq!(arg(&c, "lock_or_unlock_view", 0)["action"], "lock");
    assert_eq!(arg(&c, "lock_or_unlock_view", 1)["action"], "unlock");

    assert!(b.aitable().set_view_frozen_cols("B", "T", "V", 0).await.ok);
    assert_eq!(
        arg(&c, "set_frozen_columns_of_view", 0),
        json!({"baseId": "B", "tableId": "T", "viewId": "V", "count": 0})
    );
    assert!(!b.aitable().set_view_frozen_cols("B", "T", "V", -1).await.ok);

    assert!(b.aitable().set_view_row_height("B", "T", "V", 56).await.ok);
    assert_eq!(arg(&c, "set_cell_height_of_view", 0)["cellHeight"], 56);
    assert!(!b.aitable().set_view_row_height("B", "T", "V", 0).await.ok);

    let rule = r#"[{"type":"cell","formatFieldId":"f","format":{"color":"red_light"},"filters":[{"fieldId":"f","symbol":"EQ","value":true}]}]"#;
    assert!(
        b.aitable().set_view_fill_color_rule("B", "T", "V", rule)
            .await
            .ok
    );
    assert_eq!(
        arg(&c, "set_view_fill_color_rule", 0)["conditionalFormats"][0]["filters"][0]["value"],
        true
    );
    assert!(
        !b.aitable().set_view_fill_color_rule("B", "T", "V", "{}")
            .await
            .ok
    );

    assert!(
        b.aitable().duplicate_view("B", "T", "V", Some("副本"))
            .await
            .ok
    );
    assert_eq!(
        arg(&c, "duplicate_view", 0),
        json!({"baseId": "B", "tableId": "T", "sourceViewId": "V", "newViewName": "副本"})
    );
    assert!(b.aitable().delete_view("B", "T", "V").await.ok);
    assert_eq!(
        arg(&c, "delete_view", 0),
        json!({"baseId": "B", "tableId": "T", "viewId": "V", "confirm": true})
    );
    assert_eq!(
        tools(&c),
        vec![
            "aitable-helper/lock_or_unlock_view",
            "aitable-helper/lock_or_unlock_view",
            "aitable-helper/set_frozen_columns_of_view",
            "aitable-helper/set_cell_height_of_view",
            "aitable/set_view_fill_color_rule",
            "aitable-helper/duplicate_view",
            "aitable/delete_view"
        ]
    );

    let (b, c) = bot(true, |_, _, _| ok(json!({})));
    let r = b.aitable().delete_view("B", "T", "V").await;
    assert!(r.dry_run && r.ok);
    assert_eq!(r.arguments.unwrap()["confirm"], true);
    assert!(tools(&c).is_empty());
}

/* ---------------- 表单（form.rs） ---------------- */

#[tokio::test]
async fn form_list_get_and_raw() {
    let (b, c) = bot(false, |_, _, _| {
        ok(json!({"formViews": [
            {"viewId": "f1", "name": "报名", "type": "FormDesigner", "shareFormUuid": "u"},
            {"viewId": "f2", "title": "调研"}
        ]}))
    });
    let r = b.aitable().list_forms("B", "T").await;
    assert!(r.ok, "{:?}", r.error);
    let d = r.data.unwrap();
    assert_eq!(d["count"], 2);
    assert_eq!(
        d["forms"][0],
        json!({"viewId": "f1", "viewName": "报名", "viewType": "FormDesigner"})
    );
    assert_eq!(
        arg(&c, "list_form_views", 0),
        json!({"baseId": "B", "tableId": "T"})
    );

    let r = b.aitable().list_forms_raw("B", "T").await;
    assert_eq!(
        r.data.unwrap()["data"]["formViews"][0]["shareFormUuid"],
        "u"
    );

    let r = b.aitable().get_form("B", "T", "f2").await;
    assert_eq!(r.data.unwrap()["title"], "调研");
    assert_eq!(
        arg(&c, "list_form_views", 2),
        json!({"baseId": "B", "tableId": "T"})
    );
    assert!(!b.aitable().get_form("B", "T", "nope").await.ok);
    assert!(tools(&c)
        .iter()
        .all(|t| t == "aitable-helper/list_form_views"));
}

#[tokio::test]
async fn form_writes() {
    let (b, c) = bot(false, |_, _, _| ok(json!({"viewId": "f9"})));
    let r = b
        .aitable().create_form(AitableFormCreateOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            name: "员工信息".into(),
            description: Some("  ".into()),
            allow_many_times: Some(false),
            submit_message: Some("谢谢".into()),
        })
        .await;
    assert!(r.ok);
    assert_eq!(
        arg(&c, "create_form_view", 0),
        json!({"baseId": "B", "tableId": "T", "name": "员工信息", "allowManyTimes": false, "submitMessage": "谢谢"})
    );
    assert!(b.aitable().delete_form("B", "T", "f1").await.ok);
    assert_eq!(
        arg(&c, "delete_form_view", 0),
        json!({"baseId": "B", "tableId": "T", "viewId": "f1"})
    );
    let r = b
        .aitable().update_form(AitableFormUpdateOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            view_id: "f1".into(),
            name: Some("新标题".into()),
            description: Some("说明".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    assert_eq!(
        arg(&c, "update_form_info", 0),
        json!({"baseId": "B", "tableId": "T", "viewId": "f1", "title": "新标题", "description": "说明"})
    );
    let r = b
        .aitable().update_form(AitableFormUpdateOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            view_id: "f1".into(),
            ..Default::default()
        })
        .await;
    assert!(r.error.unwrap().contains("at least one"));

    assert!(b.aitable().list_form_fields("B", "T", "f1").await.ok);
    assert_eq!(
        arg(&c, "list_form_fields", 0),
        json!({"baseId": "B", "tableId": "T", "viewId": "f1"})
    );
    assert!(
        b.aitable().hide_form_field("B", "T", "f1", "fld", true)
            .await
            .ok
    );
    assert_eq!(
        arg(&c, "update_form_field_hidden", 0),
        json!({"baseId": "B", "tableId": "T", "viewId": "f1", "fieldId": "fld", "hidden": true})
    );
    assert!(
        b.aitable().submit_form("B", "T", "f1", r#"{"fldName":"张三"}"#)
            .await
            .ok
    );
    assert_eq!(
        arg(&c, "submit_form", 0),
        json!({"baseId": "B", "tableId": "T", "viewId": "f1", "value": "{\"fldName\":\"张三\"}"})
    );
    assert!(!b.aitable().submit_form("B", "T", "f1", "{}").await.ok);
    assert_eq!(
        tools(&c),
        vec![
            "aitable/create_form_view",
            "aitable-helper/delete_form_view",
            "aitable-helper/update_form_info",
            "aitable-helper/list_form_fields",
            "aitable-helper/update_form_field_hidden",
            "aitable/submit_form"
        ]
    );
}

#[tokio::test]
async fn form_parity_create_get_questions_remove() {
    let (b, c) = bot(false, |_, tool, _| match tool {
        "create_form_view" => ok(json!({"viewId": "fNew", "url": "https://x/form"})),
        "list_form_views" => ok(
            json!({"forms": [{"viewId": "fNew", "name": "调研"}, {"viewId": "f1", "name": "旧"}]}),
        ),
        "list_form_fields" => ok(json!({"fields": [{"fieldId": "fldA"}]})),
        "get_fields" => ok(json!({"fields": [{"fieldId": "fldA"}, {"fieldId": "fldB"}]})),
        "update_form_field_hidden" => ok(json!({"viewId": "f1"})),
        t => panic!("unexpected {t}"),
    });
    let r = b.aitable().create_form_verified("B", "T", "调研").await;
    assert!(r.ok, "{:?}", r.error);
    let d = r.data.unwrap();
    assert_eq!(d["operation"], "form_create");
    assert_eq!(d["resolved"]["viewId"], "fNew");
    assert_eq!(d["result"]["form"]["name"], "调研");
    assert_eq!(d["result"]["url"], "https://x/form");
    assert_eq!(d["verification"]["status"], "verified");
    assert_eq!(
        tools(&c),
        vec![
            "aitable/create_form_view",
            "aitable-helper/list_form_views",
            "aitable-helper/list_form_fields"
        ]
    );
    assert_eq!(
        arg(&c, "create_form_view", 0),
        json!({"baseId": "B", "tableId": "T", "name": "调研"})
    );
    assert_eq!(
        arg(&c, "list_form_fields", 0),
        json!({"baseId": "B", "tableId": "T", "viewId": "fNew"})
    );

    let r = b.aitable().get_form_verified("B", "T", "f1").await;
    assert!(r.ok);
    assert_eq!(
        r.data.unwrap()["result"]["visibleFields"]["data"]["fields"][0]["fieldId"],
        "fldA"
    );

    let r = b
        .aitable().remove_form_questions("B", "T", "f1", "fldB")
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        arg(&c, "update_form_field_hidden", 0),
        json!({"baseId": "B", "tableId": "T", "viewId": "f1", "fieldId": "fldB", "hidden": true})
    );
    // 题目仍可见 → 失败
    let r = b
        .aitable().remove_form_questions("B", "T", "f1", "fldA")
        .await;
    assert!(!r.ok);
    assert_eq!(r.data.unwrap()["status"], "unknown");
    // 目标表单不存在：不写
    let n = tools(&c)
        .iter()
        .filter(|t| t.ends_with("update_form_field_hidden"))
        .count();
    assert!(
        !b.aitable().remove_form_questions("B", "T", "zz", "fldB")
            .await
            .ok
    );
    assert_eq!(
        tools(&c)
            .iter()
            .filter(|t| t.ends_with("update_form_field_hidden"))
            .count(),
        n
    );

    let (b, c) = bot(true, |_, _, _| ok(json!({})));
    let r = b.aitable().create_form_verified("B", "T", "调研").await;
    assert!(r.dry_run);
    assert_eq!(r.data.unwrap()["status"], "planned");
    assert!(tools(&c).is_empty());
}

/* ---------------- 工作流（workflow.rs） ---------------- */

#[tokio::test]
async fn workflow_simple_commands() {
    let (b, c) = bot(false, |_, _, _| ok(json!({"workflowId": "W"})));
    assert!(b.aitable().enable_workflow("B", "W").await.ok);
    assert!(b.aitable().disable_workflow("B", "W").await.ok);
    assert!(b.aitable().get_workflow("B", "W").await.ok);
    let want = json!({"baseId": "B", "workflowId": "W"});
    for t in ["enable_workflow", "disable_workflow", "get_workflow"] {
        assert_eq!(arg(&c, t, 0), want);
    }
    assert!(
        b.aitable().list_workflows_raw("B", Some(50), Some(100))
            .await
            .ok
    );
    assert_eq!(
        arg(&c, "list_workflows", 0),
        json!({"baseId": "B", "limit": 50, "offset": 100})
    );
    assert!(!b.aitable().list_workflows_raw("B", Some(101), None).await.ok);
    assert_eq!(
        tools(&c),
        vec![
            "aitable-helper/enable_workflow",
            "aitable-helper/disable_workflow",
            "aitable-helper/get_workflow",
            "aitable-helper/list_workflows"
        ]
    );
    let (b, c) = bot(true, |_, _, _| ok(json!({})));
    assert!(b.aitable().disable_workflow("B", "W").await.dry_run);
    assert!(tools(&c).is_empty());
}

#[tokio::test]
async fn workflow_list_paging_and_filter() {
    let (b, c) = bot(false, |_, _, args| {
        let off = args["offset"].as_i64().unwrap();
        if off == 0 {
            ok(json!({"list": [
                {"flowId": "w1", "name": "A", "status": "RUNNING"},
                {"flowId": "w2", "name": "B", "status": "STOP"}
            ], "hasMore": true}))
        } else {
            ok(
                json!({"list": [{"flowId": "w3", "name": "C", "status": "enabled"}], "hasMore": false}),
            )
        }
    });
    let r = b
        .aitable().list_workflows(AitableWorkflowListOptions {
            base_id: "B".into(),
            limit: Some(2),
            ..Default::default()
        })
        .await;
    let d = r.data.unwrap();
    assert_eq!(d["count"], 2);
    assert_eq!(d["hasMore"], true);
    assert_eq!(d["nextOffset"], 2);
    assert_eq!(
        d["workflows"][0],
        json!({"workflowId": "w1", "name": "A", "status": "RUNNING"})
    );
    assert_eq!(
        arg(&c, "list_workflows", 0),
        json!({"baseId": "B", "limit": 2, "offset": 0})
    );

    let r = b
        .aitable().list_workflows(AitableWorkflowListOptions {
            base_id: "B".into(),
            limit: Some(2),
            all: true,
            status: Some("enabled".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    let d = r.data.unwrap();
    assert_eq!(d["count"], 2);
    assert_eq!(d["scannedCount"], 3);
    assert_eq!(d["complete"], true);
    assert_eq!(d["hasMore"], false);
    assert_eq!(arg(&c, "list_workflows", 2)["offset"], 2);

    // status 需要 all
    let r = b
        .aitable().list_workflows(AitableWorkflowListOptions {
            base_id: "B".into(),
            status: Some("enabled".into()),
            ..Default::default()
        })
        .await;
    assert!(r.error.unwrap().contains("--all"));
    // 默认 limit 20、未知 hasMore 时按满页推断
    let (b, c) = bot(false, |_, _, _| {
        ok(json!({"workflows": [{"workflowId": "w1"}]}))
    });
    let r = b
        .aitable().list_workflows(AitableWorkflowListOptions {
            base_id: "B".into(),
            ..Default::default()
        })
        .await;
    assert_eq!(r.data.unwrap()["hasMore"], false);
    assert_eq!(arg(&c, "list_workflows", 0)["limit"], 20);
    // 重复 ID → 不完整
    let (b, _) = bot(false, |_, _, _| {
        ok(json!({"workflows": [{"workflowId": "w1"}, {"workflowId": "w1"}]}))
    });
    assert!(
        !b.aitable().list_workflows(AitableWorkflowListOptions {
            base_id: "B".into(),
            ..Default::default()
        })
        .await
        .ok
    );
}

#[tokio::test]
async fn workflow_run_history_example() {
    let (b, c) = bot(false, |_, tool, _| match tool {
        "get_workflow_dsl_docs" => Err(DtError::api("tool not found: get_workflow_dsl_docs")),
        _ => ok(json!({"ok": 1})),
    });
    let r = b
        .aitable().run_workflow(AitableWorkflowRunOptions {
            base_id: "B".into(),
            workflow_id: "W".into(),
            table_id: Some("T".into()),
            record_ids: vec!["r1, r2".into()],
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    // record_ids 与 cobra StringSlice 一样按逗号拆开
    assert_eq!(
        arg(&c, "run_workflow", 0),
        json!({"baseId": "B", "workflowId": "W", "tableId": "T", "recordIds": ["r1", "r2"]})
    );
    assert!(
        !b.aitable().run_workflow(AitableWorkflowRunOptions {
            base_id: "B".into(),
            workflow_id: "W".into(),
            record_ids: vec!["r1".into()],
            ..Default::default()
        })
        .await
        .ok
    );

    let r = b
        .aitable().list_workflow_history(AitableWorkflowHistoryOptions {
            base_id: "B".into(),
            workflow_id: "W".into(),
            status: Some("failed".into()),
            after_time: Some(1),
            before_time: Some(2),
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    assert_eq!(
        arg(&c, "get_flow_record_list", 0),
        json!({"baseId": "B", "flowId": "W", "page": 0, "size": 20, "status": "failed", "afterTime": 1, "beforeTime": 2})
    );
    assert!(
        !b.aitable().list_workflow_history(AitableWorkflowHistoryOptions {
            base_id: "B".into(),
            workflow_id: "W".into(),
            size: Some(0),
            ..Default::default()
        })
        .await
        .ok
    );

    let r = b.aitable().get_workflow_edit_example().await;
    assert!(r.ok);
    assert_eq!(
        tools(&c),
        vec![
            "aitable/run_workflow",
            "aitable/get_flow_record_list",
            "aitable/get_workflow_dsl_docs",
            "aitable/edit_workflow_example"
        ]
    );
}

/* ---------------- view update filter（view_filter.rs） ---------------- */

const FIELDS: &str = r#"[
    {"fieldId": "fldText", "type": "text"},
    {"fieldId": "fldDept", "type": "department"},
    {"fieldId": "fldDate", "type": "date"}
]"#;

fn fields() -> Value {
    serde_json::from_str(FIELDS).unwrap()
}

/// 成功路径：MCP 简写叶子 + 部门 entityName 解析 + 读回把部门字符串投影成 departmentId 后匹配。
#[tokio::test]
async fn view_update_filter_verified() {
    let (b, c) = bot(false, |_, tool, args| match tool {
        "get_fields" => ok(json!({ "fields": fields() })),
        "search_entities" => ok(json!({
            "candidates": [
                {"name": "<em>客户成功部</em>", "description": "总部", "department": {"departmentId": "d1"}},
                {"name": "客户成功部二组", "department": {"departmentId": "d2"}}
            ],
            "hasMore": false
        })),
        "update_view" => ok(json!({ "viewId": "v1" })),
        "get_views" => {
            assert_eq!(args["viewIds"], json!(["v1"]));
            ok(json!({ "views": [{
                "viewId": "v1",
                "filter": {"operator": "and", "operands": [
                    {"operator": "contain", "operands": ["fldText", "abc"]},
                    {"operator": "eq", "operands": ["fldDept", "d1"]}
                ]}
            }]}))
        }
        _ => panic!("unexpected tool {tool}"),
    });
    let r = b
        .aitable().update_view_filter(
            "base1",
            "tbl1",
            "v1",
            r#"{"operator":"and","operands":[
                {"fieldId":"fldText","operator":"contain","value":"abc"},
                {"operator":"eq","operands":["fldDept",{"entityName":"客户成功部"}]}
            ]}"#,
        )
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        tools(&c),
        vec![
            "aitable/get_fields",
            "aitable/search_entities",
            "aitable/update_view",
            "aitable/get_views"
        ]
    );
    assert_eq!(
        arg(&c, "get_fields", 0),
        json!({"baseId": "base1", "tableId": "tbl1"})
    );
    assert_eq!(
        arg(&c, "search_entities", 0),
        json!({"entityType": "DEPARTMENT", "keyword": "客户成功部", "limit": 50})
    );
    let expected_filter = json!([{"operator": "and", "operands": [
        {"operator": "contain", "operands": ["fldText", "abc"]},
        {"operator": "eq", "operands": ["fldDept", {"departmentId": "d1"}]}
    ]}]);
    assert_eq!(
        arg(&c, "update_view", 0),
        json!({"baseId": "base1", "tableId": "tbl1", "viewId": "v1", "config": {"filter": expected_filter}})
    );
    assert_eq!(
        arg(&c, "get_views", 0),
        json!({"baseId": "base1", "tableId": "tbl1", "viewIds": ["v1"]})
    );
    let d = r.data.unwrap();
    assert_eq!(d["verified"], true);
    assert_eq!(d["resolutionPerformed"], true);
    assert_eq!(d["filter"], expected_filter);
    assert_eq!(d["viewId"], "v1");
    assert_eq!(r.tool.as_deref(), Some("aitable/update_view"));
}

/// 清空筛选：`[]`，不搜索实体；读回缺失 filter 也算空。
#[tokio::test]
async fn view_update_filter_clear() {
    let (b, c) = bot(false, |_, tool, _| match tool {
        "get_fields" => ok(json!({ "fields": fields() })),
        "update_view" => ok(json!({ "viewId": "v1", "filter": [] })),
        "get_views" => ok(json!({ "views": [{ "viewId": "v1", "filter": [] }] })),
        _ => panic!("unexpected tool {tool}"),
    });
    let r = b.aitable().update_view_filter("b", "t", "v1", "[]").await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(arg(&c, "update_view", 0)["config"], json!({"filter": []}));
    assert_eq!(r.data.unwrap()["resolutionPerformed"], false);
}

/// 校验失败不发写：结构错误连 get_fields 都不调；字段类型错误只调 get_fields。
#[tokio::test]
async fn view_update_filter_validation_no_write() {
    let (b, c) = bot(false, |_, tool, _| match tool {
        "get_fields" => ok(json!({ "fields": fields() })),
        _ => panic!("unexpected tool {tool}"),
    });
    let r = b
        .aitable().update_view_filter(
            "b",
            "t",
            "v",
            r#"{"operator":"and","operands":[{"operator":"or","operands":[]}]}"#,
        )
        .await;
    assert!(!r.ok);
    assert!(r.error.unwrap().contains("不支持嵌套逻辑组"));
    assert_eq!(r.error_code.as_deref(), Some("invalid_view_filter"));
    assert!(tools(&c).is_empty());

    let r = b
        .aitable().update_view_filter(
            "b",
            "t",
            "v",
            r#"[{"operator":"eq","operands":["fldDate","2026-01-01"]}]"#,
        )
        .await;
    assert!(!r.ok);
    assert!(r
        .error
        .unwrap()
        .contains("operator eq is invalid for date field fldDate"));
    assert_eq!(tools(&c), vec!["aitable/get_fields"]);

    // 部门字段不接受裸字符串
    let r = b
        .aitable().update_view_filter(
            "b",
            "t",
            "v",
            r#"[{"operator":"eq","operands":["fldDept","客户成功部"]}]"#,
        )
        .await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("invalid_entity_reference"));
    assert!(r
        .error
        .unwrap()
        .starts_with("filter[0]: AI 表格实体筛选值无效"));

    let r = b.aitable().update_view_filter("b", "t", "v", "").await;
    assert_eq!(
        r.error.as_deref(),
        Some("必须指定 --json 传入 filter JSON 数组")
    );
    let r = b.aitable().update_view_filter("b", "", "v", "[]").await;
    assert!(r.error.unwrap().contains("--table-id"));
    assert!(!tools(&c).iter().any(|t| t.ends_with("update_view")));
}

/// 实体名称有歧义：只读搜索，不发写。
#[tokio::test]
async fn view_update_filter_ambiguous_entity() {
    let (b, c) = bot(false, |_, tool, _| match tool {
        "get_fields" => ok(json!({ "fields": fields() })),
        "search_entities" => ok(json!({
            "candidates": [
                {"name": "销售部", "department": {"departmentId": "d1"}},
                {"name": "销售部", "department": {"departmentId": "d2"}}
            ],
            "hasMore": false
        })),
        _ => panic!("unexpected tool {tool}"),
    });
    let r = b
        .aitable().update_view_filter(
            "b",
            "t",
            "v",
            r#"[{"operator":"eq","operands":["fldDept",{"entityName":"销售部"}]}]"#,
        )
        .await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("resolution_ambiguous"));
    assert_eq!(
        tools(&c),
        vec!["aitable/get_fields", "aitable/search_entities"]
    );
}

/// dry_run：读照常（get_fields / search_entities），不发 update_view，返回 dws dry_run JSON。
#[tokio::test]
async fn view_update_filter_dry_run() {
    let (b, c) = bot(true, |_, tool, _| match tool {
        "get_fields" => ok(json!({ "fields": fields() })),
        "search_entities" => ok(json!({
            "data": {"candidates": [{"name": "客户成功部", "department": {"departmentKey": "k1"}}], "hasMore": false}
        })),
        _ => panic!("unexpected tool {tool}"),
    });
    let r = b
        .aitable().update_view_filter(
            "b",
            "t",
            "v",
            r#"[{"operator":"eq","operands":["fldDept",[{"entityName":"客户成功部"},{"departmentKey":"k1"}]]}]"#,
        )
        .await;
    assert!(r.ok && r.dry_run, "{:?}", r.error);
    assert_eq!(
        tools(&c),
        vec!["aitable/get_fields", "aitable/search_entities"]
    );
    let args = json!({"baseId": "b", "tableId": "t", "viewId": "v", "config": {"filter": [
        {"operator": "eq", "operands": ["fldDept", [{"departmentKey": "k1"}]]}
    ]}});
    assert_eq!(r.arguments.unwrap(), args);
    assert_eq!(
        r.data.unwrap(),
        json!({"dry_run": true, "executed": false, "resolutionPerformed": true, "tool": "update_view", "arguments": args})
    );
}

/* ------------------------------------------------------------------ */
/* 表单分享 / 表单字段（form_share.rs / form_field.rs）                  */
/* ------------------------------------------------------------------ */

fn share_state(enabled: bool, status: i64, cp: bool) -> Value {
    json!({"baseId":"b","tableId":"t","viewId":"v","enabled":enabled,"status":status,
        "cpSynced":cp,"shareFormUuid":"uuid1","formName":"活动"})
}

fn png_file(name: &str) -> String {
    let mut bytes = Vec::new();
    image::RgbImage::new(2, 2)
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    let file = format!("formshare-{}-{name}.png", std::process::id());
    std::fs::write(std::env::temp_dir().join(&file), bytes).unwrap();
    file
}

fn share_update_opts() -> AitableFormShareUpdateOptions {
    AitableFormShareUpdateOptions {
        base_id: "b".into(),
        table_id: "t".into(),
        view_id: "v".into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn form_share_get_projects_warnings() {
    let (b, c) = bot(true, |_, _, _| {
        Ok(
            json!({"success":true,"data":{"baseId":"b","enabled":false,"status":0},
            "meta":{"suggestions":[{"action":" 重新授权 ","reason":"成员不可用","debug":"x"},{"priority":"high"}]}}),
        )
    });
    let r = b.aitable().get_form_share(" b ", "t", "v").await;
    assert!(r.ok, "{r:?}");
    assert_eq!(tools(&c), vec!["aitable-helper/get_share_form_config"]);
    assert_eq!(
        arg(&c, "get_share_form_config", 0),
        json!({"baseId":"b","tableId":"t","viewId":"v"})
    );
    let d = r.data.unwrap();
    assert_eq!(d["enabled"], false);
    assert_eq!(
        d["warnings"],
        json!([{"action":"重新授权","reason":"成员不可用"}])
    );
}

#[tokio::test]
async fn form_share_get_requires_data_object_and_ids() {
    let (b, _) = bot(false, |_, _, _| Ok(json!({"success":true})));
    let r = b.aitable().get_form_share("b", "t", "v").await;
    assert!(!r.ok);
    assert!(r.error.unwrap().contains("缺少 JSON 对象 data"));
    let (b, c) = bot(false, |_, _, _| ok(json!({})));
    assert!(!b.aitable().get_form_share("b", "", "v").await.ok);
    assert!(tools(&c).is_empty());
}

#[tokio::test]
async fn form_share_update_sends_args_and_verifies() {
    let (b, c) = bot(false, |_, _, args| {
        let mut s = share_state(true, 1, true);
        s["formStartTime"] = args["formStartTime"].clone();
        s["authData"] = json!("");
        ok(s)
    });
    let r = b
        .aitable().update_form_share(AitableFormShareUpdateOptions {
            enabled: Some(true),
            form_name: Some(" 活动 ".into()),
            form_start_at: Some("2026-09-22T09:00:00+08:00".into()),
            auth_data: Some(String::new()),
            ..share_update_opts()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(tools(&c), vec!["aitable-helper/update_share_form"]);
    assert_eq!(
        arg(&c, "update_share_form", 0),
        json!({"baseId":"b","tableId":"t","viewId":"v","enabled":true,
            "formStartTime":1_790_038_800_000i64,"authData":"","formName":"活动"})
    );
    let d = r.data.unwrap();
    assert_eq!(d["verified"], true);
    assert!(d.get("unverified").is_none());
}

#[tokio::test]
async fn form_share_update_unverified_fields_listed() {
    let (b, _) = bot(false, |_, _, _| ok(share_state(true, 1, true)));
    let r = b
        .aitable().update_form_share(AitableFormShareUpdateOptions {
            reply_notice: Some(true),
            submit_record_view_mode: Some(1),
            ..share_update_opts()
        })
        .await;
    assert!(r.ok);
    let d = r.data.unwrap();
    assert_eq!(d["verified"], false);
    assert_eq!(
        d["unverified"],
        json!(["replyNotice", "submitRecordViewMode"])
    );
}

#[tokio::test]
async fn form_share_update_partial_failure() {
    let (b, _) = bot(false, |_, _, _| ok(share_state(true, 0, false)));
    let r = b
        .aitable().update_form_share(AitableFormShareUpdateOptions {
            form_name: Some("别的".into()),
            form_cover_resource_id: Some("res9".into()),
            ..share_update_opts()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("form_share_state_unverified"));
    let d = r.data.unwrap();
    assert_eq!(d["total"], 2);
    assert_eq!(d["succeeded"][0]["id"], "remote_response");
    assert_eq!(d["succeeded"][0]["response"]["status"], 0);
    let e = &d["failed"][0]["error"];
    assert_eq!(e["execution_started"], true);
    assert_eq!(
        e["details"]["invalid_fields"],
        json!(["enabled", "status", "cpSynced", "formName"])
    );
    assert_eq!(e["details"]["formCoverResourceId"], "res9");
    assert!(r
        .error
        .unwrap()
        .contains("enabled, status, cpSynced, formName"));
}

#[tokio::test]
async fn form_share_update_validation() {
    let (b, c) = bot(false, |_, _, _| ok(json!({})));
    let r = b.aitable().update_form_share(share_update_opts()).await;
    assert_eq!(r.error.as_deref(), Some("至少需要传入一个分享表单更新参数"));
    let r = b
        .aitable().update_form_share(AitableFormShareUpdateOptions {
            form_cover: Some("https://img.alicdn.com/a.png".into()),
            form_cover_resource_id: Some("r".into()),
            ..share_update_opts()
        })
        .await;
    assert!(r
        .error
        .unwrap()
        .contains("[form-cover form-cover-file form-cover-resource-id]"));
    let r = b
        .aitable().update_form_share(AitableFormShareUpdateOptions {
            form_start_time: Some(1),
            form_start_at: Some("1".into()),
            ..share_update_opts()
        })
        .await;
    assert!(r
        .error
        .unwrap()
        .contains("[form-start-at form-start-time] were all set"));
    let r = b
        .aitable().update_form_share(AitableFormShareUpdateOptions {
            form_end_time: Some(1),
            form_end_at: Some("1".into()),
            ..share_update_opts()
        })
        .await;
    assert!(r.error.unwrap().contains("[form-end-time form-end-at]"));
    let r = b
        .aitable().update_form_share(AitableFormShareUpdateOptions {
            submit_record_view_mode: Some(3),
            ..share_update_opts()
        })
        .await;
    assert!(r.error.unwrap().contains("--submit-record-view-mode"));
    let r = b
        .aitable().update_form_share(AitableFormShareUpdateOptions {
            form_cover: Some("https://example.com/a.png".into()),
            ..share_update_opts()
        })
        .await;
    assert!(r.error.unwrap().contains("可信域名"));
    let r = b
        .aitable().update_form_share(AitableFormShareUpdateOptions {
            form_cover_resource_id: Some(" r".into()),
            ..share_update_opts()
        })
        .await;
    assert_eq!(
        r.error.as_deref(),
        Some("--form-cover-resource-id 必须非空且不含首尾空白")
    );
    let r = b
        .aitable().update_form_share(AitableFormShareUpdateOptions {
            form_end_at: Some("明天".into()),
            ..share_update_opts()
        })
        .await;
    assert!(r.error.unwrap().contains("--form-end-at 只接受"));
    assert!(tools(&c).is_empty());
}

#[tokio::test]
async fn form_share_update_dry_run_does_not_write() {
    let (b, c) = bot(true, |_, _, _| ok(json!({})));
    let r = b
        .aitable().update_form_share(AitableFormShareUpdateOptions {
            enabled: Some(false),
            ..share_update_opts()
        })
        .await;
    assert!(r.ok && r.dry_run);
    assert_eq!(r.arguments.unwrap()["enabled"], false);
    let file = png_file("dry");
    let r = b
        .aitable().update_form_share(AitableFormShareUpdateOptions {
            form_cover_file: Some(file),
            ..share_update_opts()
        })
        .await;
    assert!(r.ok && r.dry_run, "{r:?}");
    assert_eq!(
        r.arguments.unwrap()["formCoverResourceId"],
        "<uploaded-image-resource-id>"
    );
    assert!(tools(&c).is_empty());
}

#[tokio::test]
async fn form_share_update_rejects_bad_cover_file() {
    let file = format!("formshare-{}-bad.png", std::process::id());
    std::fs::write(std::env::temp_dir().join(&file), b"not an image").unwrap();
    let (b, c) = bot(false, |_, _, _| ok(json!({})));
    let r = b
        .aitable().update_form_share(AitableFormShareUpdateOptions {
            form_cover_file: Some(file),
            ..share_update_opts()
        })
        .await;
    assert_eq!(
        r.error.as_deref(),
        Some("封面必须是有效的 PNG/JPEG/GIF 图片")
    );
    let r = b
        .aitable().update_form_share(AitableFormShareUpdateOptions {
            form_cover_file: Some("formshare-missing.png".into()),
            ..share_update_opts()
        })
        .await;
    assert!(r.error.unwrap().contains("无法读取 --form-cover-file"));
    assert!(tools(&c).is_empty());
}

fn find_crlf2(b: &[u8]) -> Option<usize> {
    b.windows(4).position(|w| w == b"\r\n\r\n")
}

#[tokio::test]
async fn form_share_update_uploads_cover_file() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    std::env::set_var("DWS_ALLOW_HTTP_ENDPOINTS", "1");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        let (mut buf, mut tmp) = (Vec::new(), [0u8; 4096]);
        loop {
            let n = s.read(&mut tmp).await.unwrap();
            if n == 0 {
                return (String::new(), 0);
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = find_crlf2(&buf) {
                let head = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                let len: usize = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .map(|v| v.trim().parse().unwrap())
                    .unwrap_or(0);
                if buf.len() >= pos + 4 + len {
                    s.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await
                    .unwrap();
                    return (head, buf.len() - pos - 4);
                }
            }
        }
    });
    let file = png_file("up");
    let size = std::fs::metadata(std::env::temp_dir().join(&file))
        .unwrap()
        .len();
    let (b, c) = bot(false, move |product, tool, _| match (product, tool) {
        ("doc", "get_doc_attachment_upload_info") => Ok(json!({"success":true,"result":{
            "uploadUrl": format!("http://127.0.0.1:{port}/up"),
            "resourceId":"res1","resourceUrl":"/core/api/resources/res1"}})),
        _ => ok(share_state(true, 1, true)),
    });
    let r = b
        .aitable().update_form_share(AitableFormShareUpdateOptions {
            form_cover_file: Some(file.clone()),
            ..share_update_opts()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        tools(&c),
        vec![
            "doc/get_doc_attachment_upload_info",
            "aitable-helper/update_share_form"
        ]
    );
    let stem = file.trim_end_matches(".png");
    assert_eq!(
        arg(&c, "get_doc_attachment_upload_info", 0),
        json!({"nodeId":"b","fileName":format!("{stem}.png"),"fileSize":size,"mimeType":"image/png"})
    );
    assert_eq!(
        arg(&c, "update_share_form", 0)["formCoverResourceId"],
        "res1"
    );
    let d = r.data.unwrap();
    assert_eq!(d["verified"], false);
    assert_eq!(d["unverified"], json!(["formCoverResourceId"]));
    let (head, body_len) = server.await.unwrap();
    assert!(head.starts_with("put /up"));
    assert!(head.contains("content-type: image/png"));
    assert_eq!(body_len as u64, size);
}

#[tokio::test]
async fn form_share_update_cover_failure_keeps_resource_id() {
    let file = png_file("fail");
    let (b, _) = bot(false, |product, _, _| match product {
        "doc" => Ok(json!({"uploadUrl":"ftp://x/y","resourceId":"r","resourceUrl":"/r"})),
        _ => ok(json!({})),
    });
    let r = b
        .aitable().update_form_share(AitableFormShareUpdateOptions {
            form_cover_file: Some(file),
            ..share_update_opts()
        })
        .await;
    assert_eq!(r.error.as_deref(), Some("浮动图片上传地址无效或不受信任"));
}

#[tokio::test]
async fn form_share_url_projects_link() {
    let (b, c) = bot(false, |_, _, _| {
        ok(json!({"shareFormUuid":"a/b","enabled":true,"punished":false}))
    });
    let r = b.aitable().get_form_share_url("b", "t", "v").await;
    assert!(r.ok, "{r:?}");
    assert_eq!(tools(&c), vec!["aitable-helper/get_share_form_config"]);
    assert_eq!(
        arg(&c, "get_share_form_config", 0),
        json!({"baseId":"b","tableId":"t","viewId":"v"})
    );
    let d = r.data.unwrap();
    assert_eq!(
        d["shareUrl"],
        "https://alidocs.dingtalk.com/notable/share/form/a%2Fb"
    );
    assert_eq!(d["copyableUrl"], d["shareUrl"]);
    let (b, _) = bot(false, |_, _, _| {
        ok(json!({"shareFormUuid":"u","enabled":false}))
    });
    let r = b.aitable().get_form_share_url("b", "t", "v").await;
    assert_eq!(
        r.error.as_deref(),
        Some("表单分享未开启、被处罚或缺少 shareFormUuid，无法交付填写链接")
    );
}

#[tokio::test]
async fn form_share_notify_dedupes_recipients() {
    let (b, c) = bot(false, |_, _, _| ok(json!({"recipients":["u1","u2"]})));
    let r = b
        .aitable().notify_form_fillers(AitableFormShareNotifyOptions {
            base_id: "b".into(),
            table_id: "t".into(),
            view_id: "v".into(),
            recipients: vec!["u1, u1".into(), "u2".into()],
            send_chat: Some(true),
            send_todo: Some(false),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(tools(&c), vec!["aitable/notify_share_form_recipients"]);
    assert_eq!(
        arg(&c, "notify_share_form_recipients", 0),
        json!({"baseId":"b","tableId":"t","viewId":"v","recipients":["u1","u2"],
            "enableSendChat":true,"enableSendTodoTask":false})
    );
    let r = b
        .aitable().notify_form_fillers(AitableFormShareNotifyOptions {
            base_id: "b".into(),
            table_id: "t".into(),
            view_id: "v".into(),
            recipients: vec![" , ".into()],
            ..Default::default()
        })
        .await;
    assert_eq!(
        r.error.as_deref(),
        Some("--recipients 至少需要一个非空用户 ID")
    );
    let (b, c) = bot(true, |_, _, _| ok(json!({})));
    let r = b
        .aitable().notify_form_fillers(AitableFormShareNotifyOptions {
            base_id: "b".into(),
            table_id: "t".into(),
            view_id: "v".into(),
            recipients: vec!["u1".into()],
            ..Default::default()
        })
        .await;
    assert!(r.dry_run);
    assert!(tools(&c).is_empty());
}

fn field_opts() -> AitableFormFieldUpdateOptions {
    AitableFormFieldUpdateOptions {
        base_id: "b".into(),
        table_id: "t".into(),
        view_id: "v".into(),
        field_id: "f".into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn form_field_update_verified() {
    let cond = json!({"operator":"and","operands":[{"operator":"eq","operands":["F1","O1"]}]});
    let cond2 = cond.clone();
    let (b, c) = bot(false, move |_, _, _| {
        ok(
            json!({"baseId":"b","tableId":"t","viewId":"v","fieldId":"f","verificationStatus":"verified",
            "completedOperations":["required","displayCondition"],
            "actual":{"fieldId":"f","required":true,"hidden":false,"description":"说明",
                "displayCondition":cond2,"displayConditionStatus":"available"}}),
        )
    });
    let r = b
        .aitable().update_form_field(AitableFormFieldUpdateOptions {
            required: Some(true),
            field_description: Some("说明".into()),
            display_condition: Some(cond.to_string()),
            ..field_opts()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(tools(&c), vec!["aitable-helper/update_form_field"]);
    assert_eq!(
        arg(&c, "update_form_field", 0),
        json!({"baseId":"b","tableId":"t","viewId":"v","fieldId":"f","required":true,
            "fieldDescription":"说明","displayCondition":cond})
    );
    assert_eq!(
        r.data.unwrap()["completedOperations"],
        json!(["required", "displayCondition"])
    );
}

#[tokio::test]
async fn form_field_update_partial_failure() {
    let (b, _) = bot(false, |_, _, _| {
        ok(
            json!({"baseId":"b","tableId":"t","viewId":"v","fieldId":"f","verificationStatus":"pending",
            "completedOperations":["required"],"actual":{"fieldId":"f","required":false,"hidden":false}}),
        )
    });
    let r = b
        .aitable().update_form_field(AitableFormFieldUpdateOptions {
            required: Some(false),
            clear_display_condition: Some(true),
            ..field_opts()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(
        r.error_code.as_deref(),
        Some("form_field_update_unverified")
    );
    let d = r.data.unwrap();
    assert_eq!(d["failed"][0]["id"], "verification");
    assert_eq!(
        d["succeeded"][0]["response"]["data"]["completedOperations"],
        json!(["required"])
    );
}

#[tokio::test]
async fn form_field_update_validation_dry_run_and_org_error() {
    let (b, c) = bot(true, |_, _, _| ok(json!({})));
    let r = b
        .aitable().update_form_field(AitableFormFieldUpdateOptions {
            clear_display_condition: Some(false),
            ..field_opts()
        })
        .await;
    assert!(r.error.unwrap().starts_with("至少传入 required"));
    let r = b
        .aitable().update_form_field(AitableFormFieldUpdateOptions {
            display_condition: Some(r#"{"operator":"and","operands":[]}"#.into()),
            ..field_opts()
        })
        .await;
    assert!(r.error.unwrap().starts_with("显示条件须为单层"));
    let r = b
        .aitable().update_form_field(AitableFormFieldUpdateOptions {
            display_condition: Some("[1]".into()),
            ..field_opts()
        })
        .await;
    assert!(r
        .error
        .unwrap()
        .contains("--display-condition must be a valid JSON object"));
    let r = b
        .aitable().update_form_field(AitableFormFieldUpdateOptions {
            clear_display_condition: Some(true),
            ..field_opts()
        })
        .await;
    assert!(r.ok && r.dry_run);
    assert_eq!(r.arguments.unwrap()["clearDisplayCondition"], true);
    assert!(tools(&c).is_empty());

    let (b, _) = bot(false, |_, _, _| {
        Err(DtError::business("org").with_code("ORG_NOT_MATCH"))
    });
    let r = b
        .aitable().update_form_field(AitableFormFieldUpdateOptions {
            required: Some(true),
            ..field_opts()
        })
        .await;
    assert_eq!(r.error.as_deref(), Some("请求组织与文档所属组织不匹配"));
    assert_eq!(r.error_code.as_deref(), Some("organization_mismatch"));
}

/* ================================================================== */
/* +view-preset-apply / +workflow-deploy / workflow create|update     */
/* ================================================================== */

use std::sync::atomic::{AtomicUsize, Ordering};

fn preset(name: &str, view_type: &str, config: Value) -> AitableViewPresetApplyOptions {
    AitableViewPresetApplyOptions {
        base_id: "B".into(),
        table_id: "T".into(),
        name: name.into(),
        view_type: view_type.into(),
        config: config.to_string(),
        readback_base_delay_ms: Some(0),
        ..Default::default()
    }
}

#[tokio::test]
async fn view_preset_create_then_verify() {
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = n.clone();
    let (b, c) = bot(false, move |_, tool, _| match tool {
        "get_views" => {
            if n2.fetch_add(1, Ordering::SeqCst) == 0 {
                ok(json!({"views": [{"viewId": "v0", "viewName": "其他"}]}))
            } else {
                ok(
                    json!({"views": [{"viewId": "v1", "viewName": "待处理", "viewType": "Grid",
                    "url": "https://x/v1",
                    "config": {"sort": [{"fieldId": "f1", "direction": "asc"}]}}]}),
                )
            }
        }
        "create_view" => ok(json!({"viewId": "v1", "links": [1]})),
        _ => panic!("unexpected {tool}"),
    });
    let r = b
        .aitable().apply_view_preset(preset(
            "待处理",
            "Grid",
            json!({"sort": [{"fieldId": "f1", "direction": "ASC"}]}),
        ))
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        tools(&c),
        [
            "aitable/get_views",
            "aitable/create_view",
            "aitable/get_views"
        ]
    );
    assert_eq!(
        arg(&c, "get_views", 0),
        json!({"baseId": "B", "tableId": "T"})
    );
    let a = arg(&c, "create_view", 0);
    assert_eq!(a["viewName"], "待处理");
    assert_eq!(a["viewType"], "Grid");
    assert_eq!(a["config"]["sort"][0]["direction"], "ASC");
    let d = r.data.unwrap();
    assert_eq!(d["contractVersion"], "aitable.composite.v1");
    assert_eq!(d["operation"], "view_preset_apply");
    assert_eq!(d["status"], "success");
    assert_eq!(d["result"]["action"], "create");
    assert_eq!(d["result"]["viewId"], "v1");
    // 读回的 url 优先；写回执只补缺失的 links
    assert_eq!(d["result"]["url"], "https://x/v1");
    assert_eq!(d["result"]["links"], json!([1]));
    assert_eq!(d["verification"]["timebarVerified"], false);
    assert_eq!(d["completedCount"], 1);
}

#[tokio::test]
async fn view_preset_unchanged_and_update() {
    // 现有视图已满足预设：不写
    let (b, c) = bot(false, |_, _, _| {
        ok(
            json!({"views": [{"viewId": "v1", "viewName": "看板", "viewType": "Kanban",
            "columns": ["f1", "f2"], "custom": {"hiddenFields": {"f1": false, "f2": true}}}]}),
        )
    });
    let r = b
        .aitable().apply_view_preset(preset("看板", "Kanban", json!({"visibleFieldIds": ["f1"]})))
        .await;
    assert!(r.ok);
    assert_eq!(tools(&c), ["aitable/get_views"]);
    let d = r.data.unwrap();
    assert_eq!(d["status"], "unchanged");
    assert_eq!(d["executed"], false);
    assert_eq!(d["resolved"]["action"], "unchanged");

    // 配置不同：update_view，用 newViewName
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = n.clone();
    let (b, c) = bot(false, move |_, tool, _| match tool {
        "get_views" => {
            let rows = if n2.fetch_add(1, Ordering::SeqCst) == 0 {
                50
            } else {
                20
            };
            ok(
                json!({"data": {"viewList": [{"id": "v1", "name": "表格", "type": "Grid", "rowHeight": rows}]}}),
            )
        }
        "update_view" => ok(json!({"ok": true})),
        _ => panic!("unexpected {tool}"),
    });
    let r = b
        .aitable().apply_view_preset(preset("表格", "Grid", json!({"rowHeight": 20})))
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        tools(&c),
        [
            "aitable/get_views",
            "aitable/update_view",
            "aitable/get_views"
        ]
    );
    assert_eq!(
        arg(&c, "update_view", 0),
        json!({"baseId": "B", "tableId": "T", "viewId": "v1", "newViewName": "表格", "config": {"rowHeight": 20}})
    );
    assert_eq!(r.data.unwrap()["result"]["action"], "update");
}

#[tokio::test]
async fn view_preset_dry_run_does_not_write() {
    let (b, c) = bot(true, |_, _, _| ok(json!({"views": []})));
    let r = b
        .aitable().apply_view_preset(preset("新视图", "Grid", json!({"rowHeight": 1})))
        .await;
    assert!(r.ok && r.dry_run);
    assert_eq!(tools(&c), ["aitable/get_views"]);
    let d = r.data.unwrap();
    assert_eq!(d["status"], "planned");
    assert_eq!(d["executed"], false);
    assert_eq!(d["plan"][0]["tool"], "create_view");
    assert_eq!(d["plan"][0]["arguments"]["viewName"], "新视图");
}

#[tokio::test]
async fn view_preset_readback_mismatch_fails() {
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = n.clone();
    let (b, c) = bot(false, move |_, tool, _| match tool {
        "get_views" => {
            if n2.fetch_add(1, Ordering::SeqCst) == 0 {
                ok(json!({"views": []}))
            } else {
                // 读回出现两个同名视图：立即停止重试
                ok(
                    json!({"views": [{"viewId": "v1", "viewName": "X"}, {"viewId": "v2", "viewName": "X"}]}),
                )
            }
        }
        "create_view" => ok(json!({"viewId": "v1"})),
        _ => panic!("unexpected {tool}"),
    });
    let r = b
        .aitable().apply_view_preset(preset("X", "Grid", json!({"rowHeight": 1})))
        .await;
    assert!(!r.ok);
    assert_eq!(tools(&c).len(), 3);
    assert_eq!(
        r.error_code.as_deref(),
        Some("aitable_composite_partial_success")
    );
    assert!(r.error.unwrap().contains("matched 2 exact-name views"));
    let d = r.data.unwrap();
    assert_eq!(d["knownSideEffects"][0]["viewId"], "v1");
    assert_eq!(d["retryable"], false);

    // 读回配置一直不一致：重试 8 次后报错
    let (b, c) = bot(false, move |_, tool, _| match tool {
        "get_views" => ok(
            json!({"views": [{"viewId": "v1", "viewName": "X", "viewType": "Grid", "rowHeight": 5}]}),
        ),
        "update_view" => ok(json!({"ok": true})),
        _ => panic!("unexpected {tool}"),
    });
    let r = b
        .aitable().apply_view_preset(preset("X", "Grid", json!({"rowHeight": 1})))
        .await;
    assert!(!r.ok);
    assert_eq!(tools(&c).len(), 1 + 1 + 8);
    assert!(r
        .error
        .unwrap()
        .contains("does not contain the declared type/config"));
    assert_eq!(r.data.unwrap()["retryable"], true);
}

#[tokio::test]
async fn view_preset_validation() {
    let (b, c) = bot(false, |_, _, _| {
        ok(json!({"views": [{"viewId": "a", "viewName": "X"}, {"viewId": "b", "viewName": "X"}]}))
    });
    let r = b
        .aitable().apply_view_preset(preset("X", "Grid", json!({"a": 1})))
        .await;
    assert_eq!(r.error_code.as_deref(), Some("target_ambiguous"));
    assert!(r.error.unwrap().contains("匹配到 2 个视图"));
    let r = b
        .aitable().apply_view_preset(preset("X", "Grid", json!({"ganttTimebar": {}})))
        .await;
    assert!(r
        .error
        .unwrap()
        .contains("ganttTimebar 不能放入通用 --config"));
    let r = b
        .aitable().apply_view_preset(preset("X", "Grid", json!({})))
        .await;
    assert_eq!(r.error.as_deref(), Some("--config 必须是非空 JSON 对象"));
    let r = b
        .aitable().apply_view_preset(preset("X", "Table", json!({"a": 1})))
        .await;
    assert!(r.error.unwrap().contains("参数 --view-type 取值"));
    let mut o = preset("X", "Grid", json!({"a": 1}));
    o.timebar = Some(r#"{"startField":"f"}"#.into());
    let r = b.aitable().apply_view_preset(o).await;
    assert_eq!(
        r.error.as_deref(),
        Some("--timebar 仅适用于 --view-type Gantt")
    );
    let mut o = preset("X", "Gantt", json!({"a": 1}));
    o.timebar = Some(r#"{"endField":"f"}"#.into());
    let r = b.aitable().apply_view_preset(o).await;
    assert_eq!(
        r.error.as_deref(),
        Some("--timebar 必须是包含非空 startField 的 JSON 对象")
    );
    assert_eq!(tools(&c), ["aitable/get_views"]);
}

#[tokio::test]
async fn view_preset_gantt_timebar_two_steps() {
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = n.clone();
    let (b, c) = bot(false, move |_, tool, _| match tool {
        "get_views" => {
            let i = n2.fetch_add(1, Ordering::SeqCst);
            if i == 0 {
                ok(json!({"views": []}))
            } else if i == 1 {
                ok(
                    json!({"views": [{"viewId": "g1", "viewName": "甘特", "viewType": "Gantt", "config": {"a": 1}}]}),
                )
            } else {
                ok(
                    json!({"views": [{"viewId": "g1", "viewName": "甘特", "viewType": "Gantt", "config": {"a": 1},
                    "custom": {"ganttTimebar": {"startField": "fs", "endField": "fe"}}}]}),
                )
            }
        }
        "create_view" => ok(json!({"viewId": "g1"})),
        "update_view" => ok(json!({"ok": true})),
        _ => panic!("unexpected {tool}"),
    });
    let mut o = preset("甘特", "Gantt", json!({"a": 1}));
    o.timebar = Some(r#"{"startField":"fs"}"#.into());
    let r = b.aitable().apply_view_preset(o).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        tools(&c),
        [
            "aitable/get_views",
            "aitable/create_view",
            "aitable/get_views",
            "aitable/update_view",
            "aitable/get_views"
        ]
    );
    assert_eq!(
        arg(&c, "update_view", 0),
        json!({"baseId": "B", "tableId": "T", "viewId": "g1", "config": {"ganttTimebar": {"startField": "fs"}}})
    );
    let d = r.data.unwrap();
    assert_eq!(d["verification"]["timebarVerified"], true);
    assert_eq!(d["completedCount"], 2);
}

/* ---------------- workflow create / update ---------------- */

fn dsl() -> String {
    json!({"version": "workflow-dsl/v1", "name": "提醒", "nodes": []}).to_string()
}

#[tokio::test]
async fn workflow_create_publishes_and_checks_valid() {
    let (b, c) = bot(false, |_, _, _| {
        ok(json!({"valid": true, "flowId": "F1", "issues": []}))
    });
    let r = b
        .aitable().create_workflow(AitableWorkflowCreateOptions {
            base_id: "B".into(),
            dsl: dsl(),
            locale: Some("zh-CN".into()),
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(tools(&c), ["aitable/create_workflow"]);
    let a = arg(&c, "create_workflow", 0);
    assert_eq!(a["baseId"], "B");
    assert_eq!(a["locale"], "zh-CN");
    assert_eq!(a["dsl"]["version"], "workflow-dsl/v1");
    assert_eq!(r.data.unwrap()["data"]["flowId"], "F1");

    // valid=false：失败，但保留回包
    let (b, _) = bot(false, |_, _, _| {
        ok(json!({"valid": false, "flowId": "F1", "issues": ["x"]}))
    });
    let r = b
        .aitable().create_workflow(AitableWorkflowCreateOptions {
            base_id: "B".into(),
            dsl: dsl(),
            locale: None,
        })
        .await;
    assert!(!r.ok);
    assert!(r
        .error
        .unwrap()
        .contains("create_workflow returned valid=false"));
    assert_eq!(r.data.unwrap()["data"]["issues"][0], "x");

    // 缺 flowId
    let (b, _) = bot(false, |_, _, _| ok(json!({"valid": true})));
    let r = b
        .aitable().create_workflow(AitableWorkflowCreateOptions {
            base_id: "B".into(),
            dsl: dsl(),
            locale: None,
        })
        .await;
    assert_eq!(
        r.error.as_deref(),
        Some("create_workflow response is missing a non-empty flowId")
    );
}

#[tokio::test]
async fn workflow_create_dry_run_and_file() {
    let (b, c) = bot(true, |_, _, _| panic!("must not call"));
    let r = b
        .aitable().create_workflow(AitableWorkflowCreateOptions {
            base_id: "B".into(),
            dsl: dsl(),
            locale: None,
        })
        .await;
    assert!(r.ok && r.dry_run);
    assert!(tools(&c).is_empty());
    assert!(r.arguments.unwrap().get("locale").is_none());

    let name = format!("dingbot_wf_{}.json", std::process::id());
    std::fs::write(std::env::temp_dir().join(&name), dsl()).unwrap();
    let (b, c) = bot(false, |_, _, _| {
        ok(json!({"data": {"valid": true, "flowId": "F2"}}))
    });
    let r = b
        .aitable().create_workflow(AitableWorkflowCreateOptions {
            base_id: "B".into(),
            dsl: format!("@{name}"),
            locale: None,
        })
        .await;
    let _ = std::fs::remove_file(std::env::temp_dir().join(&name));
    assert!(r.ok, "{r:?}");
    assert_eq!(arg(&c, "create_workflow", 0)["dsl"]["name"], "提醒");

    let r = b
        .aitable().create_workflow(AitableWorkflowCreateOptions {
            base_id: "B".into(),
            dsl: "-".into(),
            locale: None,
        })
        .await;
    assert!(!r.ok);
    let r = b
        .aitable().create_workflow(AitableWorkflowCreateOptions {
            base_id: "B".into(),
            dsl: "[1]".into(),
            locale: None,
        })
        .await;
    assert!(r.error.unwrap().starts_with("--dsl JSON parse failed"));
    let r = b
        .aitable().create_workflow(AitableWorkflowCreateOptions {
            base_id: "".into(),
            dsl: dsl(),
            locale: None,
        })
        .await;
    assert_eq!(r.error.as_deref(), Some("flag --base-id is required"));
}

#[tokio::test]
async fn workflow_update_publishes() {
    let (b, c) = bot(false, |_, _, _| {
        ok(json!({"result": {"valid": true, "workflowId": "W1"}}))
    });
    let r = b
        .aitable().update_workflow(AitableWorkflowUpdateOptions {
            base_id: "B".into(),
            workflow_id: "W1".into(),
            dsl: dsl(),
            locale: Some(" ".into()),
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(tools(&c), ["aitable/update_workflow"]);
    let a = arg(&c, "update_workflow", 0);
    assert_eq!(a["workflowId"], "W1");
    assert!(a.get("locale").is_none());
    let r = b
        .aitable().update_workflow(AitableWorkflowUpdateOptions {
            base_id: "B".into(),
            ..Default::default()
        })
        .await;
    assert!(r
        .error
        .unwrap()
        .starts_with("missing required flag(s): --workflow-id, --dsl"));
}

/* ---------------- +workflow-deploy ---------------- */

fn deploy(workflow_id: Option<&str>, enable: bool) -> AitableWorkflowDeployOptions {
    AitableWorkflowDeployOptions {
        base_id: "B".into(),
        workflow_id: workflow_id.map(Into::into),
        dsl: dsl(),
        locale: None,
        enable,
    }
}

#[tokio::test]
async fn workflow_deploy_create_verifies_stop() {
    let (b, c) = bot(false, |_, tool, _| match tool {
        "create_workflow" => ok(json!({"valid": true, "flowId": "F1", "url": "https://x/F1"})),
        "get_workflow" => ok(json!({"flowId": "F1", "flowSchema": {}})),
        "list_workflows" => {
            ok(json!({"workflows": [{"flowId": "F0"}, {"flowId": "F1", "status": "STOP"}]}))
        }
        _ => panic!("unexpected {tool}"),
    });
    let r = b.aitable().deploy_workflow(deploy(None, false)).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        tools(&c),
        [
            "aitable/create_workflow",
            "aitable-helper/get_workflow",
            "aitable-helper/list_workflows"
        ]
    );
    let a = arg(&c, "create_workflow", 0);
    assert_eq!(a["locale"], "zh-CN");
    assert_eq!(a["baseId"], "B");
    assert!(a.get("workflowId").is_none());
    assert_eq!(
        arg(&c, "get_workflow", 0),
        json!({"baseId": "B", "workflowId": "F1"})
    );
    assert_eq!(
        arg(&c, "list_workflows", 0),
        json!({"baseId": "B", "limit": 100, "offset": 0})
    );
    let d = r.data.unwrap();
    assert_eq!(d["operation"], "workflow_deploy");
    assert_eq!(d["verification"]["deliveryStatus"], "STOP");
    assert_eq!(d["result"]["workflowId"], "F1");
    assert_eq!(d["result"]["running"], false);
    assert_eq!(d["result"]["url"], "https://x/F1");
    assert_eq!(d["completedCount"], 2);
}

#[tokio::test]
async fn workflow_deploy_create_disables_unexpected_running() {
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = n.clone();
    let (b, c) = bot(false, move |_, tool, _| match tool {
        "create_workflow" => ok(json!({"valid": true, "flowId": "F1"})),
        "get_workflow" => ok(json!({"flowId": "F1"})),
        "list_workflows" => {
            let s = if n2.fetch_add(1, Ordering::SeqCst) == 0 {
                "RUNNING"
            } else {
                "STOP"
            };
            ok(json!({"list": [{"flowId": "F1", "status": s}]}))
        }
        "disable_workflow" => ok(json!({"enabled": false})),
        _ => panic!("unexpected {tool}"),
    });
    let r = b.aitable().deploy_workflow(deploy(None, false)).await;
    assert!(r.ok, "{r:?}");
    assert!(tools(&c).contains(&"aitable-helper/disable_workflow".to_string()));
    assert_eq!(
        arg(&c, "disable_workflow", 0),
        json!({"baseId": "B", "workflowId": "F1"})
    );
}

#[tokio::test]
async fn workflow_deploy_update_enable() {
    let (b, c) = bot(false, |_, tool, _| match tool {
        "get_workflow" => ok(json!({"data": {"flowId": "W1"}})),
        "update_workflow" => ok(json!({"data": {"valid": true, "flowId": "W1"}})),
        "enable_workflow" => ok(json!({"workflowId": "W1", "enabled": true})),
        "list_workflows" => ok(json!({"items": [{"workflowId": "W1", "status": "RUNNING"}]})),
        _ => panic!("unexpected {tool}"),
    });
    let r = b.aitable().deploy_workflow(deploy(Some("W1"), true)).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        tools(&c),
        [
            "aitable-helper/get_workflow",
            "aitable/update_workflow",
            "aitable-helper/get_workflow",
            "aitable-helper/enable_workflow",
            "aitable-helper/list_workflows"
        ]
    );
    assert_eq!(arg(&c, "update_workflow", 0)["workflowId"], "W1");
    let d = r.data.unwrap();
    assert_eq!(d["verification"]["deliveryStatus"], "RUNNING");
    assert_eq!(d["verification"]["workflowStatus"], "RUNNING");
    assert_eq!(d["result"]["running"], true);
}

#[tokio::test]
async fn workflow_deploy_rejects_invalid_publish() {
    let (b, c) = bot(false, |_, tool, _| match tool {
        "create_workflow" => ok(json!({"valid": false, "flowId": "F1", "issues": ["bad"]})),
        _ => panic!("unexpected {tool}"),
    });
    let r = b.aitable().deploy_workflow(deploy(None, false)).await;
    assert!(!r.ok);
    assert_eq!(tools(&c), ["aitable/create_workflow"]);
    assert_eq!(r.error_code.as_deref(), Some("aitable_composite_rejected"));
    let d = r.data.unwrap();
    assert_eq!(d["status"], "rejected");
    assert_eq!(d["result"]["data"]["issues"][0], "bad");

    // flowId 与目标不一致
    let (b, _) = bot(false, |_, tool, _| match tool {
        "get_workflow" => ok(json!({"flowId": "W1"})),
        "update_workflow" => ok(json!({"valid": true, "flowId": "W2"})),
        _ => panic!("unexpected {tool}"),
    });
    let r = b.aitable().deploy_workflow(deploy(Some("W1"), false)).await;
    assert!(r
        .error
        .unwrap()
        .contains("must contain valid=true and the expected flowId"));
}

#[tokio::test]
async fn workflow_deploy_dry_run_and_validation() {
    let (b, c) = bot(true, |_, tool, _| match tool {
        "get_workflow" => ok(json!({"flowId": "W1"})),
        _ => panic!("unexpected {tool}"),
    });
    let r = b.aitable().deploy_workflow(deploy(None, true)).await;
    assert!(r.ok && r.dry_run);
    assert!(tools(&c).is_empty());
    let d = r.data.unwrap();
    assert_eq!(d["status"], "planned");
    assert_eq!(d["plan"][1]["tool"], "enable_workflow");
    let r = b.aitable().deploy_workflow(deploy(Some("W1"), false)).await;
    assert!(r.ok && r.dry_run);
    assert_eq!(tools(&c), ["aitable-helper/get_workflow"]);
    assert_eq!(r.arguments.unwrap()["workflowId"], "W1");

    // 预检 ID 不匹配
    let (b, _) = bot(false, |_, _, _| ok(json!({"flowId": "OTHER"})));
    let r = b.aitable().deploy_workflow(deploy(Some("W1"), false)).await;
    assert_eq!(r.error_code.as_deref(), Some("target_not_found"));
    let mut o = deploy(None, false);
    o.dsl = r#"{"version":"v0"}"#.into();
    let r = b.aitable().deploy_workflow(o).await;
    assert_eq!(
        r.error.as_deref(),
        Some("--dsl.version 必须是 workflow-dsl/v1")
    );
}
