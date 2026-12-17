//! `aitable` 仪表盘 / 图表 / 数据源 / 应用模式部分移植的离线测试：假 ToolCaller，不访问钉钉。
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::aitable_dash::*;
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

fn bot_opts(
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
    bot_opts(false, respond)
}

fn ok_bot() -> (DingTalkBot, Calls) {
    bot(|_, _| Ok(json!({ "status": "success", "data": {} })))
}

fn call(c: &Calls, i: usize) -> (String, String, Value) {
    c.lock().unwrap()[i].clone()
}

fn tools(c: &Calls) -> Vec<String> {
    c.lock().unwrap().iter().map(|x| x.1.clone()).collect()
}

fn dashboard_v2(base: &str, dash: &str) -> Value {
    json!({ "status": "success", "data": {
        "baseId": base, "dashboardId": dash,
        "meta": { "schemaVersion": 2, "schemaVersionTypeVerified": true },
        "layout": [], "charts": [] } })
}

fn dashboard_v1(base: &str, dash: &str) -> Value {
    json!({ "status": "success", "data": {
        "baseId": base, "dashboardId": dash,
        "meta": { "schemaVersion": "2", "schemaVersionTypeVerified": true } } })
}

/* ---------------- 简单只读 ---------------- */

#[tokio::test]
async fn simple_reads_send_exact_args() {
    let (b, c) = ok_bot();
    assert!(b.aitable().get_dashboard_config_example().await.ok);
    assert!(b.aitable().get_dashboard("B", "D").await.ok);
    assert!(b.aitable().get_dashboard_share("B", "D").await.ok);
    assert!(b.aitable().get_chart_widgets_example().await.ok);
    assert!(b.aitable().get_chart("B", "D", "C").await.ok);
    assert!(b.aitable().get_chart_share("B", "D", "C").await.ok);
    assert!(b.aitable().get_datasource_config("B", "T").await.ok);
    assert!(b.aitable().list_datasource_sources("B", "OA").await.ok);
    assert!(
        b.aitable().get_datasource_fields("B", "OA", r#"{"processCode":"P"}"#)
            .await
            .ok
    );
    assert!(
        b.aitable().get_datasource_sync_status("B", "T", &[" K1 ".into(), "".into()])
            .await
            .ok
    );
    let want = [
        ("aitable", "get_dashboard_config_example", json!({})),
        (
            "aitable",
            "get_dashboard",
            json!({"baseId":"B","dashboardId":"D"}),
        ),
        (
            "aitable",
            "get_dashboard_share",
            json!({"baseId":"B","dashboardId":"D"}),
        ),
        ("aitable", "get_dashboard_widgets_example", json!({})),
        (
            "aitable",
            "get_chart",
            json!({"baseId":"B","dashboardId":"D","chartId":"C"}),
        ),
        (
            "aitable",
            "get_chart_share",
            json!({"baseId":"B","dashboardId":"D","chartId":"C"}),
        ),
        (
            "aitable",
            "get_datasource_config",
            json!({"baseId":"B","tableId":"T"}),
        ),
        (
            "aitable",
            "list_datasource_sources",
            json!({"baseId":"B","datasourceType":"OA"}),
        ),
        (
            "aitable",
            "get_datasource_fields",
            json!({"baseId":"B","datasourceType":"OA","sourceConfig":"{\"processCode\":\"P\"}"}),
        ),
        (
            "aitable",
            "get_datasource_sync_status",
            json!({"baseId":"B","tableId":"T","taskIds":["K1"]}),
        ),
    ];
    for (i, (p, t, a)) in want.iter().enumerate() {
        let got = call(&c, i);
        assert_eq!(
            (got.0.as_str(), got.1.as_str(), &got.2),
            (*p, *t, a),
            "call {i}"
        );
    }
}

#[tokio::test]
async fn read_validations_stop_before_call() {
    let (b, c) = ok_bot();
    let r = b.aitable().get_datasource_fields("B", "OA", "[1]").await;
    assert!(!r.ok && r.error.unwrap().contains("必须是 JSON 对象"));
    let six: Vec<String> = (0..6).map(|i| format!("K{i}")).collect();
    assert!(!b.aitable().get_datasource_sync_status("B", "T", &six).await.ok);
    assert!(c.lock().unwrap().is_empty());
}

/* ---------------- 简单写 ---------------- */

#[tokio::test]
async fn dashboard_simple_writes() {
    let (b, c) = ok_bot();
    let r = b
        .aitable().update_dashboard(DashboardUpdateOptions {
            base_id: "B".into(),
            dashboard_id: "D".into(),
            config: Some(r#"{"filters":[]}"#.into()),
            name: Some("新名称".into()),
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert!(b.aitable().delete_dashboard("B", "D", Some("清理")).await.ok);
    assert!(
        b.aitable().arrange_dashboard(DashboardArrangeOptions {
            base_id: "B".into(),
            dashboard_id: "D".into(),
            is_app_mode: Some(true),
            expected_layout_fingerprint: Some("fp".into()),
        })
        .await
        .ok
    );
    assert!(
        b.aitable().update_dashboard_share(DashboardShareUpdateOptions {
            base_id: "B".into(),
            dashboard_id: "D".into(),
            enabled: true,
            share_type: Some("PUBLIC".into()),
            allow_back_to_doc: Some(false),
        })
        .await
        .ok
    );
    assert_eq!(
        call(&c, 0),
        (
            "aitable".into(),
            "update_dashboard".into(),
            json!({"baseId":"B","dashboardId":"D","config":{"filters":[],"name":"新名称"}})
        )
    );
    assert_eq!(
        call(&c, 1).2,
        json!({"baseId":"B","dashboardId":"D","confirm":true,"reason":"清理"})
    );
    assert_eq!(
        call(&c, 2),
        (
            "aitable-helper".into(),
            "align_dashboard".into(),
            json!({"baseId":"B","dashboardId":"D","isAppMode":true,"expectedLayoutFingerprint":"fp"})
        )
    );
    assert_eq!(
        call(&c, 3),
        (
            "aitable".into(),
            "update_dashboard_share".into(),
            json!({"baseId":"B","dashboardId":"D","enabled":true,"shareType":"PUBLIC","allowBackToDoc":false})
        )
    );
    // 校验：缺 config/name、只读 metadata、非法 shareType
    let r = b
        .aitable().update_dashboard(DashboardUpdateOptions {
            base_id: "B".into(),
            dashboard_id: "D".into(),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    let r = b
        .aitable().update_dashboard(DashboardUpdateOptions {
            base_id: "B".into(),
            dashboard_id: "D".into(),
            config: Some(r#"{"meta":{"schemaVersion":2}}"#.into()),
            name: None,
        })
        .await;
    assert!(!r.ok && r.error.unwrap().contains("只读运行时信息"));
    let r = b
        .aitable().update_dashboard_share(DashboardShareUpdateOptions {
            base_id: "B".into(),
            dashboard_id: "D".into(),
            enabled: true,
            share_type: Some("ALL".into()),
            allow_back_to_doc: None,
        })
        .await;
    assert!(!r.ok);
    assert_eq!(c.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn chart_simple_writes() {
    let (b, c) = ok_bot();
    assert!(b.aitable().delete_chart("B", "D", "C", None).await.ok);
    assert!(
        b.aitable().update_chart_share(ChartShareUpdateOptions {
            base_id: "B".into(),
            dashboard_id: "D".into(),
            chart_id: "C".into(),
            enabled: false,
            ..Default::default()
        })
        .await
        .ok
    );
    assert_eq!(
        call(&c, 0),
        (
            "aitable".into(),
            "delete_chart".into(),
            json!({"baseId":"B","dashboardId":"D","chartId":"C","confirm":true})
        )
    );
    assert_eq!(
        call(&c, 1),
        (
            "aitable".into(),
            "update_chart_share".into(),
            json!({"baseId":"B","dashboardId":"D","chartId":"C","enabled":false})
        )
    );
}

#[tokio::test]
async fn dry_run_blocks_writes() {
    let (b, c) = bot_opts(true, |_, _| Ok(json!({})));
    let r = b.aitable().delete_dashboard("B", "D", None).await;
    assert!(r.ok && r.dry_run);
    assert_eq!(
        r.arguments.unwrap(),
        json!({"baseId":"B","dashboardId":"D","confirm":true})
    );
    assert!(c.lock().unwrap().is_empty());
}

/* ---------------- 数据源 ---------------- */

#[tokio::test]
async fn datasource_create_and_sync() {
    let (b, c) = ok_bot();
    let sc = r#"{"processCode":"PROC","name":"采购","dataType":"recent_time"}"#;
    let r = b
        .aitable().create_datasource(DatasourceCreateOptions {
            base_id: "B".into(),
            datasource_type: "OA".into(),
            source_config: sc.into(),
            auto: true,
            field_ids: None,
            auto_sync_setting: Some(r#"{"syncType":"hourly","hourlyInterval":2}"#.into()),
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        call(&c, 0),
        (
            "aitable".into(),
            "create_datasource".into(),
            json!({"baseId":"B","datasourceType":"OA","sourceConfig":sc,"auto":true,
                "autoSyncSetting":"{\"syncType\":\"hourly\",\"hourlyInterval\":2}"})
        )
    );
    let r = b
        .aitable().sync_datasource("B", &["T1".into(), " T2 ".into()])
        .await;
    assert!(r.ok);
    assert_eq!(
        call(&c, 1),
        (
            "aitable".into(),
            "run_datasource_sync".into(),
            json!({"baseId":"B","tableIds":["T1","T2"]})
        )
    );
    // field-ids 不受支持；auto-sync-setting 不能为空
    let r = b
        .aitable().create_datasource(DatasourceCreateOptions {
            base_id: "B".into(),
            datasource_type: "OA".into(),
            source_config: sc.into(),
            field_ids: Some(vec!["F".into()]),
            ..Default::default()
        })
        .await;
    assert!(!r.ok && r.error.unwrap().contains("--field-ids"));
    let r = b
        .aitable().create_datasource(DatasourceCreateOptions {
            base_id: "B".into(),
            datasource_type: "OA".into(),
            source_config: sc.into(),
            auto_sync_setting: Some(String::new()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert!(!b.aitable().sync_datasource("B", &[]).await.ok);
    assert_eq!(c.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn datasource_update_reuses_current_config() {
    let stored = r#"{"processCode":"PROC","dataType":"recent_time"}"#;
    let (b, c) = bot(move |tool, _| match tool {
        "get_datasource_config" => Ok(json!({ "status": "success",
            "data": { "datasourceType": "OA", "sourceConfig": stored } })),
        _ => Ok(json!({ "status": "success", "data": { "taskId": "K" } })),
    });
    let r = b
        .aitable().update_datasource(DatasourceUpdateOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            auto: Some(true),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        tools(&c),
        ["get_datasource_config", "update_datasource_config"]
    );
    assert_eq!(
        call(&c, 1).2,
        json!({"baseId":"B","tableId":"T","auto":true,"sourceConfig":stored})
    );
    // 没有任何变更
    let r = b
        .aitable().update_datasource(DatasourceUpdateOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    // 读到的配置不是 OA：不更新
    let (b, c) = bot(|_, _| {
        Ok(
            json!({ "status": "success", "data": { "datasourceType": "X", "sourceConfig": "{\"a\":1}" } }),
        )
    });
    let r = b
        .aitable().update_datasource(DatasourceUpdateOptions {
            base_id: "B".into(),
            table_id: "T".into(),
            auto: Some(false),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(
        r.error_code.as_deref(),
        Some("datasource_config_unavailable")
    );
    assert_eq!(tools(&c), ["get_datasource_config"]);
}

/* ---------------- 仪表盘复合命令 ---------------- */

#[tokio::test]
async fn dashboard_list_verifies_identity() {
    let (b, c) = bot(|_, _| {
        Ok(json!({ "status": "success", "data": { "baseId": "B",
            "dashboards": [{ "dashboardId": "D1" }, { "dashboardId": "D2", "name": "x" }] } }))
    });
    let r = b.aitable().list_dashboards("B").await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        call(&c, 0),
        ("aitable".into(), "get_base".into(), json!({"baseId":"B"}))
    );
    let d = r.data.unwrap();
    assert_eq!(d["count"], 2);
    assert_eq!(d["dashboards"][1]["dashboardId"], "D2");
    let (b, _) = bot(|_, _| {
        Ok(
            json!({ "data": { "baseId": "B", "dashboards": [{ "dashboardId": "D1" }, { "dashboardId": "D1" }] } }),
        )
    });
    assert!(!b.aitable().list_dashboards("B").await.ok);
    let (b, _) = bot(|_, _| Ok(json!({ "data": { "baseId": "X", "dashboards": [] } })));
    assert!(!b.aitable().list_dashboards("B").await.ok);
}

#[tokio::test]
async fn dashboard_diagnose_reports_geometry() {
    let (b, c) = bot(|_, _| {
        Ok(json!({ "status": "success", "data": {
            "baseId": "B", "dashboardId": "D",
            "meta": { "schemaVersion": 1, "schemaVersionTypeVerified": true },
            "layout": [
                { "i": "c1", "x": 0, "y": 0, "w": 6, "h": 4 },
                { "i": "c2", "x": 3, "y": 2, "w": 6, "h": 4 },
                { "i": "c3", "x": 0, "y": 0, "w": 2, "h": 2, "parentId": "tab" },
                { "i": "c4", "x": 6, "y": 8, "w": 2, "h": 2 }
            ],
            "charts": [ { "chartId": "c4", "chartType": "PIE" } ] } }))
    });
    let r = b
        .aitable().diagnose_dashboard(DashboardDiagnoseOptions {
            base_id: "B".into(),
            dashboard_id: "D".into(),
            expected_layout: Some(
                r#"[{"i":"c1","x":0,"y":0,"w":6,"h":4},{"i":"c2","x":6,"y":0,"w":6,"h":4}]"#.into(),
            ),
            regions: Some(r#"[{"id":"top","x":0,"y":0,"w":6,"h":4}]"#.into()),
            is_app_mode: false,
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        call(&c, 0),
        (
            "aitable".into(),
            "get_dashboard".into(),
            json!({"baseId":"B","dashboardId":"D"})
        )
    );
    let d = r.data.unwrap();
    assert_eq!(d["totalColumns"], 12);
    assert_eq!(d["geometryVerified"], false);
    assert_eq!(d["pageReadableVerified"], false);
    assert_eq!(d["excludedChildItems"], 1);
    assert_eq!(d["issues"][0]["code"], "overlap");
    assert_eq!(d["sizeCheckedChartIds"], json!(["c4"]));
    assert_eq!(d["sizeIssues"][0]["code"], "below_type_minimum");
    assert_eq!(d["designVerified"], false);
    let codes: Vec<&str> = d["designIssues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&"design_geometry") && codes.contains(&"design_extra"));
    assert_eq!(d["regionCoverageVerified"], true);
    // 区域含未知字段
    let r = b
        .aitable().diagnose_dashboard(DashboardDiagnoseOptions {
            base_id: "B".into(),
            dashboard_id: "D".into(),
            regions: Some(r#"[{"id":"r","x":0,"y":0,"w":1,"h":1,"zz":1}]"#.into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok && r.error.unwrap().contains("regions 字段类型无效"));
}

#[tokio::test]
async fn dashboard_preview_requires_evidence() {
    let (b, c) = bot(|_, _| {
        Ok(
            json!({ "data": { "baseId": "B", "dashboardId": "D", "preview": true,
            "layoutFingerprint": "fp", "beforeLayout": [{"i":"c"}], "layout": [{"i":"c"}] } }),
        )
    });
    let r = b.aitable().preview_dashboard("B", "D", true).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        call(&c, 0),
        (
            "aitable-helper".into(),
            "preview_dashboard_layout".into(),
            json!({"baseId":"B","dashboardId":"D","isAppMode":true})
        )
    );
    assert_eq!(r.data.unwrap()["layoutFingerprint"], "fp");
    let (b, _) =
        bot(|_, _| Ok(json!({ "data": { "baseId": "B", "dashboardId": "D", "preview": true } })));
    assert!(!b.aitable().preview_dashboard("B", "D", false).await.ok);
}

#[tokio::test]
async fn dashboard_create_verifies_readback() {
    let (b, c) = bot(|tool, _| match tool {
        "create_dashboard" => {
            Ok(json!({ "status": "success", "data": { "dashboardId": "D9", "url": "https://x" } }))
        }
        _ => Ok(
            json!({ "status": "success", "data": { "dashboardId": "D9", "dashboardName": "经营看板", "theme": {"c":"blue","x":1} } }),
        ),
    });
    let r = b
        .aitable().create_dashboard(DashboardCreateOptions {
            base_id: "B".into(),
            name: "经营看板".into(),
            config: Some(r#"{"theme":{"c":"blue"}}"#.into()),
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        call(&c, 0),
        (
            "aitable".into(),
            "create_dashboard".into(),
            json!({"baseId":"B","config":{"theme":{"c":"blue"},"name":"经营看板"}})
        )
    );
    assert_eq!(
        call(&c, 1),
        (
            "aitable".into(),
            "get_dashboard".into(),
            json!({"baseId":"B","dashboardId":"D9"})
        )
    );
    let d = r.data.unwrap();
    assert_eq!(d["contractVersion"], "aitable.composite.v1");
    assert_eq!(d["verification"]["status"], "verified");
    assert_eq!(d["result"]["url"], "https://x");
    // 读回名称不一致
    let (b, _) = bot(|tool, _| match tool {
        "create_dashboard" => Ok(json!({ "data": { "dashboardId": "D9" } })),
        _ => Ok(json!({ "data": { "dashboardId": "D9", "dashboardName": "别的" } })),
    });
    let r = b
        .aitable().create_dashboard(DashboardCreateOptions {
            base_id: "B".into(),
            name: "经营看板".into(),
            config: None,
        })
        .await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("aitable_composite_unknown"));
    assert_eq!(r.data.unwrap()["resolved"]["dashboardId"], "D9");
    // dry_run 只返回计划
    let (b, c) = bot_opts(true, |_, _| Ok(json!({})));
    let r = b
        .aitable().create_dashboard(DashboardCreateOptions {
            base_id: "B".into(),
            name: "看板".into(),
            config: None,
        })
        .await;
    assert!(r.ok && r.dry_run);
    assert_eq!(r.data.unwrap()["status"], "planned");
    assert!(c.lock().unwrap().is_empty());
}

#[tokio::test]
async fn dashboard_create_raw_passthrough() {
    let (b, c) = ok_bot();
    let r = b
        .aitable().create_dashboard_raw(DashboardCreateRawOptions {
            base_id: "B".into(),
            name: None,
            config: Some(r#"{"name":"仅配置"}"#.into()),
        })
        .await;
    assert!(r.ok);
    assert_eq!(
        call(&c, 0),
        (
            "aitable".into(),
            "create_dashboard".into(),
            json!({"baseId":"B","config":{"name":"仅配置"}})
        )
    );
    assert!(
        !b.aitable().create_dashboard_raw(DashboardCreateRawOptions {
            base_id: "B".into(),
            ..Default::default()
        })
        .await
        .ok
    );
}

/* ---------------- 图表 ---------------- */

#[tokio::test]
async fn chart_update_checks_layout_grid() {
    let (b, c) = bot(|tool, _| match tool {
        "get_dashboard" => Ok(dashboard_v1("B", "D")),
        _ => Ok(json!({ "status": "success", "data": {} })),
    });
    let mut o = ChartUpdateOptions {
        base_id: "B".into(),
        dashboard_id: "D".into(),
        chart_id: "C".into(),
        config: r#"{"name":"柱图","chartType":"BAR"}"#.into(),
        layout: Some(r#"{"x":0,"y":0,"w":12,"h":4}"#.into()),
        ..Default::default()
    };
    let r = b.aitable().update_chart(o.clone()).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(tools(&c), ["get_dashboard", "update_chart"]);
    assert_eq!(
        call(&c, 1).2,
        json!({"baseId":"B","dashboardId":"D","chartId":"C",
            "config":{"name":"柱图","chartType":"BAR"},"layout":{"x":0,"y":0,"w":12,"h":4},"isAppMode":false})
    );
    // 字符串 "2" 不是 V2：w=24 超出 12 列
    o.layout = Some(r#"{"x":0,"y":0,"w":24,"h":4}"#.into());
    let r = b.aitable().update_chart(o.clone()).await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("invalid_chart_layout"));
    // 应用模式 48 列
    o.is_app_mode = true;
    assert!(b.aitable().update_chart(o.clone()).await.ok);
    // 只更新 config 不读 dashboard
    let n = c.lock().unwrap().len();
    o.layout = None;
    assert!(b.aitable().update_chart(o).await.ok);
    assert_eq!(tools(&c)[n..], ["update_chart"]);
}

#[tokio::test]
async fn chart_update_component_contract() {
    let contracts = json!({ "status": "success", "data": { "contracts": { "version": "v3",
        "validation": { "versionBinding": true },
        "byType": { "PIE": { "schema": { "type": "object" }, "schemaDigest": "sha" } } } } });
    let c2 = contracts.clone();
    let (b, c) = bot(move |tool, _| match tool {
        "get_dashboard_widget_templates" => Ok(c2.clone()),
        _ => Ok(json!({ "status": "success", "data": { "componentContractVersion": "v3" } })),
    });
    let o = ChartUpdateOptions {
        base_id: "B".into(),
        dashboard_id: "D".into(),
        chart_id: "C".into(),
        config: r#"{"chartType":"PIE"}"#.into(),
        component_contract_version: Some("v3".into()),
        ..Default::default()
    };
    assert!(b.aitable().update_chart(o.clone()).await.ok);
    assert_eq!(
        call(&c, 0).2,
        json!({"chartTypes":["PIE"],"includeSchema":true})
    );
    assert_eq!(call(&c, 1).2["componentContractVersion"], "v3");
    // 回执未确认版本
    let (b, _) = bot(move |tool, _| match tool {
        "get_dashboard_widget_templates" => Ok(contracts.clone()),
        _ => Ok(json!({ "status": "success", "data": {} })),
    });
    let r = b.aitable().update_chart(o).await;
    assert!(!r.ok);
    assert_eq!(
        r.error_code.as_deref(),
        Some("component_contract_acknowledgement_missing")
    );
}

#[tokio::test]
async fn chart_create_composite() {
    let (b, c) = bot(|tool, _| match tool {
        "get_dashboard" => Ok(dashboard_v2("B", "D")),
        "create_chart" => Ok(json!({ "status": "success", "data": { "chartId": "C1" } })),
        _ => Ok(
            json!({ "status": "success", "data": { "chartId": "C1", "dashboardId": "D",
            "chartName": "分析", "config": { "chartType": "AI_ANALYZE" },
            "layout": { "x": 0, "y": 0, "w": 24.0, "h": 8, "i": "C1" } } }),
        ),
    });
    let r = b
        .aitable().create_chart(ChartCreateOptions {
            base_id: "B".into(),
            dashboard_id: "D".into(),
            config: r#"{"name":"分析","chartType":"AI_ANALYZE"}"#.into(),
            layout: r#"{"x":0,"y":0,"w":24,"h":8}"#.into(),
            is_app_mode: false,
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(tools(&c), ["get_dashboard", "create_chart", "get_chart"]);
    assert_eq!(
        call(&c, 1).2,
        json!({"baseId":"B","config":{"name":"分析","chartType":"AI_ANALYZE"},"dashboardId":"D",
            "layout":{"x":0,"y":0,"w":24,"h":8},"isAppMode":false})
    );
    assert_eq!(
        call(&c, 2).2,
        json!({"baseId":"B","chartId":"C1","dashboardId":"D"})
    );
    assert_eq!(r.data.unwrap()["resolved"]["chartId"], "C1");
    // 缺 chartType
    let r = b
        .aitable().create_chart(ChartCreateOptions {
            base_id: "B".into(),
            dashboard_id: "D".into(),
            config: r#"{"name":"x"}"#.into(),
            layout: r#"{"x":0,"y":0,"w":1,"h":1}"#.into(),
            is_app_mode: false,
        })
        .await;
    assert!(!r.ok && r.error.unwrap().contains("chartType"));
}

#[tokio::test]
async fn chart_create_raw_leaf() {
    let (b, c) = bot(|tool, _| match tool {
        "get_dashboard" => Ok(dashboard_v2("B", "D")),
        _ => Ok(json!({ "status": "success", "data": { "chartId": "C1" } })),
    });
    let r = b
        .aitable().create_chart_raw(ChartCreateRawOptions {
            base_id: "B".into(),
            dashboard_id: "D".into(),
            config: r#"{"chartType":"PIE"}"#.into(),
            layout: r#"{"x":0,"y":0,"w":12,"h":12}"#.into(),
            is_app_mode: false,
            component_contract_version: None,
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(tools(&c), ["get_dashboard", "create_chart"]);
    assert_eq!(
        call(&c, 1).2,
        json!({"baseId":"B","dashboardId":"D","config":{"chartType":"PIE"},
            "layout":{"x":0,"y":0,"w":12,"h":12},"isAppMode":false})
    );
    let r = b
        .aitable().create_chart_raw(ChartCreateRawOptions {
            base_id: "B".into(),
            dashboard_id: "D".into(),
            config: "{}".into(),
            layout: r#"{"x":0}"#.into(),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
}

#[tokio::test]
async fn charts_create_serial_and_server() {
    let charts = r#"[{"config":{"name":"A","chartType":"PIE"},"layout":{"x":0,"y":0,"w":12,"h":12}},
                     {"config":{"name":"B","chartType":"BAR"},"layout":{"x":12,"y":0,"w":12,"h":12}}]"#;
    let counter = Arc::new(Mutex::new(0));
    let k = counter.clone();
    let (b, c) = bot(move |tool, args| match tool {
        "get_dashboard" => Ok(dashboard_v2("B", "D")),
        "create_chart" => {
            let mut n = k.lock().unwrap();
            *n += 1;
            Ok(json!({ "status": "success", "data": { "chartId": format!("C{n}") } }))
        }
        _ => {
            let id = args["chartId"].as_str().unwrap();
            let (name, kind, x) = if id == "C1" {
                ("A", "PIE", 0)
            } else {
                ("B", "BAR", 12)
            };
            Ok(
                json!({ "data": { "baseId": "B", "dashboardId": "D", "chartId": id, "chartName": name,
                "config": { "chartType": kind }, "layout": { "x": x, "y": 0, "w": 12, "h": 12 } } }),
            )
        }
    });
    let r = b
        .aitable().create_charts(ChartsCreateOptions {
            base_id: "B".into(),
            dashboard_id: "D".into(),
            charts: charts.into(),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        tools(&c),
        [
            "get_dashboard",
            "create_chart",
            "create_chart",
            "get_chart",
            "get_chart"
        ]
    );
    assert_eq!(call(&c, 1).2["config"]["name"], "A");
    assert_eq!(call(&c, 1).2["isAppMode"], false);
    let d = r.data.unwrap();
    assert_eq!(d["verifiedCount"], 2);
    assert_eq!(d["writeSubmissions"], 2);
    assert_eq!(d["items"][1]["status"], "verified");

    // 服务端批建：逐项回执缺失 → 未核实，不重放
    let (b, c) = bot(|tool, _| match tool {
        "get_dashboard" => Ok(dashboard_v2("B", "D")),
        _ => Ok(
            json!({ "status": "success", "data": { "baseId": "B", "dashboardId": "D",
            "results": [{ "index": 0, "success": true, "status": "accepted", "chartId": "C1" }] } }),
        ),
    });
    let r = b
        .aitable().create_charts(ChartsCreateOptions {
            base_id: "B".into(),
            dashboard_id: "D".into(),
            charts: charts.into(),
            server_batch: Some(true),
            is_app_mode: true,
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(tools(&c), ["get_dashboard", "create_charts"]);
    let a = call(&c, 1).2;
    assert_eq!(a["isAppMode"], true);
    assert_eq!(a["charts"].as_array().unwrap().len(), 2);
    assert_eq!(r.data.unwrap()["items"][0]["status"], "unknown");

    // 小写 chartType 被拒绝
    let r = b
        .aitable().create_charts(ChartsCreateOptions {
            base_id: "B".into(),
            dashboard_id: "D".into(),
            charts: r#"[{"config":{"chartType":"pie"},"layout":{"x":0,"y":0,"w":1,"h":1}}]"#.into(),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
}

#[tokio::test]
async fn chart_batch_create_leaf() {
    let (b, c) = bot(|_, _| Ok(json!({ "status": "success", "data": { "totalRequested": 1 } })));
    let r = b
        .aitable().batch_create_charts(ChartBatchCreateOptions {
            base_id: " B ".into(),
            dashboard_id: "D".into(),
            charts:
                r#"[{"config":{"chartType":"AI_ANALYZE"},"layout":{"x":0,"y":0,"w":12,"h":4}}]"#
                    .into(),
            is_app_mode: None,
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        call(&c, 0),
        (
            "aitable".into(),
            "create_charts".into(),
            json!({"baseId":"B","dashboardId":"D",
                "charts":[{"config":{"chartType":"AI_ANALYZE"},"layout":{"x":0,"y":0,"w":12,"h":4}}]})
        )
    );
    assert_eq!(r.data.unwrap(), json!({ "totalRequested": 1 }));
}

#[tokio::test]
async fn chart_templates_paths() {
    let jsonc = "{\n  // 折线\n  \"LINE\": {\"chartType\": \"LINE\", \"name\": \"x\",},\n  \"PIE\": {\"chartType\": \"PIE\"}\n}";
    let (b, c) = bot(move |_, _| Ok(json!({ "data": jsonc })));
    let r = b
        .aitable().list_chart_templates(ChartTemplatesOptions {
            chart_types: vec!["LINE".into()],
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        call(&c, 0),
        (
            "aitable".into(),
            "get_dashboard_widgets_example".into(),
            json!({})
        )
    );
    assert_eq!(
        r.data.unwrap(),
        json!({ "templates": { "LINE": { "chartType": "LINE", "name": "x" } } })
    );
    let r = b
        .aitable().list_chart_templates(ChartTemplatesOptions {
            chart_types: vec!["LINE".into()],
            include_schema: true,
            ..Default::default()
        })
        .await;
    assert!(!r.ok);

    let (b, c) = bot(|_, _| {
        Ok(
            json!({ "data": { "PIE": { "chartType": "PIE" }, "BAR": { "chartType": "BAR" },
            "documentation": { "common": "公共", "byType": { "PIE": "// pie" } } } }),
        )
    });
    let r = b
        .aitable().list_chart_templates(ChartTemplatesOptions {
            chart_types: vec!["PIE".into()],
            server_filter: Some(true),
            include_schema: false,
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        call(&c, 0),
        (
            "aitable".into(),
            "get_dashboard_widget_templates".into(),
            json!({"chartTypes":["PIE"]})
        )
    );
    let d = r.data.unwrap();
    assert_eq!(d["templates"], json!({ "PIE": { "chartType": "PIE" } }));
    assert_eq!(d["documentation"]["byType"]["PIE"], "// pie");

    let r = b
        .aitable().list_chart_templates_raw(&["PIE".into()], Some(false))
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        call(&c, 1).2,
        json!({"chartTypes":["PIE"],"includeSchema":false})
    );
    assert!(
        !b.aitable().list_chart_templates_raw(&["pie".into()], None)
            .await
            .ok
    );
    assert_eq!(c.lock().unwrap().len(), 2);
}

/* ---------------- 应用模式 ---------------- */

#[tokio::test]
async fn app_get_and_page_list() {
    let (b, c) = bot(|tool, _| match tool {
        "get_app" => {
            Ok(json!({ "data": { "created": false, "app": { "appId": "A1", "pages": [] } } }))
        }
        _ => {
            Ok(json!({ "data": { "pages": [{ "pageId": "P1" }, { "pageId": "P2" }], "total": 2 } }))
        }
    });
    let r = b.aitable().get_app("B").await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        call(&c, 0),
        ("aitable".into(), "get_app".into(), json!({"baseId":"B"}))
    );
    assert_eq!(r.data.unwrap()["resolved"]["appId"], "A1");
    let r = b.aitable().list_app_pages("B").await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        call(&c, 1),
        (
            "aitable".into(),
            "list_app_pages".into(),
            json!({"baseId":"B"})
        )
    );
    // 初始化后二次确认
    let (b, c) = bot(|_, _| {
        Ok(json!({ "data": { "created": true, "app": { "appId": "A1", "pages": [] } } }))
    });
    let r = b.aitable().get_app("B").await;
    assert!(!r.ok);
    assert_eq!(tools(&c), ["get_app", "get_app"]);
}

#[tokio::test]
async fn app_page_crud() {
    let (b, c) = bot(|tool, args| match tool {
        "create_app_page" => Ok(json!({ "data": { "pageId": "P9", "url": "https://app" } })),
        "update_app_page" => Ok(json!({ "data": { "pageId": "P1" } })),
        "get_app_page" => {
            let id = args["pageId"].as_str().unwrap();
            let name = if id == "P9" { "总览" } else { "改名" };
            Ok(json!({ "data": { "pageId": id, "pageName": name } }))
        }
        "delete_app_page" => {
            Ok(json!({ "data": { "deletedPageId": "P1", "deletedWidgetCount": 0 } }))
        }
        "list_app_pages" => Ok(json!({ "data": { "pages": [{ "pageId": "P9" }] } })),
        _ => Ok(json!({})),
    });
    let r = b.aitable().create_app_page("B", "总览").await;
    assert!(r.ok, "{r:?}");
    assert_eq!(call(&c, 0).2, json!({"baseId":"B","name":"总览"}));
    assert_eq!(
        call(&c, 1),
        (
            "aitable".into(),
            "get_app_page".into(),
            json!({"baseId":"B","pageId":"P9"})
        )
    );
    assert_eq!(r.data.unwrap()["result"]["url"], "https://app");
    let r = b.aitable().update_app_page("B", "P1", "改名").await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        call(&c, 2),
        (
            "aitable".into(),
            "update_app_page".into(),
            json!({"baseId":"B","pageId":"P1","name":"改名"})
        )
    );
    let r = b.aitable().get_app_page("B", "P1").await;
    assert!(r.ok, "{r:?}");
    let n = c.lock().unwrap().len();
    let r = b.aitable().delete_app_page("B", "P1").await;
    assert!(r.ok, "{r:?}");
    assert_eq!(tools(&c)[n..], ["delete_app_page", "list_app_pages"]);
    assert_eq!(call(&c, n).2, json!({"baseId":"B","pageId":"P1"}));
    assert!(!b.aitable().create_app_page("B", "").await.ok);
}

#[tokio::test]
async fn app_block_crud() {
    let (b, c) = bot(|tool, args| match tool {
        "get_app_widget" => Ok(
            json!({ "data": { "widgetId": args["widgetId"], "pageId": "P",
            "widgetName": "趋势", "config": { "chartType": "LINE", "x": 1 }, "layout": { "x": 0, "y": 0, "w": 48, "h": 8 } } }),
        ),
        "create_app_widget" => Ok(json!({ "data": { "widgetId": "W9", "pageId": "P" } })),
        "update_app_widget" => Ok(json!({ "data": { "widgetId": "W1", "pageId": "P" } })),
        "delete_app_widget" => Ok(json!({ "data": { "deletedWidgetId": "W1" } })),
        "list_page_widgets" => {
            Ok(json!({ "data": { "pageId": "P", "widgets": [{ "widgetId": "W9" }] } }))
        }
        _ => Ok(json!({})),
    });
    let r = b
        .aitable().create_app_block(AppBlockCreateOptions {
            base_id: "B".into(),
            page_id: "P".into(),
            name: Some("趋势".into()),
            config: r#"{"chartType":"LINE"}"#.into(),
            layout: r#"{"x":0,"y":0,"w":48,"h":8}"#.into(),
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        call(&c, 0),
        (
            "aitable".into(),
            "create_app_widget".into(),
            json!({"baseId":"B","pageId":"P","name":"趋势","config":{"chartType":"LINE"},"layout":{"x":0,"y":0,"w":48,"h":8}})
        )
    );
    assert_eq!(
        call(&c, 1).2,
        json!({"baseId":"B","widgetId":"W9","pageId":"P"})
    );
    let r = b
        .aitable().update_app_block(AppBlockUpdateOptions {
            base_id: "B".into(),
            page_id: "P".into(),
            widget_id: "W1".into(),
            name: Some("趋势".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        call(&c, 2).2,
        json!({"baseId":"B","pageId":"P","widgetId":"W1","name":"趋势"})
    );
    assert!(b.aitable().get_app_block("B", "P", "W1").await.ok);
    assert!(b.aitable().list_app_blocks("B", "P").await.ok);
    let n = c.lock().unwrap().len();
    let r = b.aitable().delete_app_block("B", "P", "W1").await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        tools(&c)[n..],
        ["get_app_widget", "delete_app_widget", "list_page_widgets"]
    );
    assert_eq!(call(&c, n + 2).2, json!({"baseId":"B","pageId":"P"}));
    // 校验：update 无变更、layout 越过 48 列
    assert!(
        !b.aitable().update_app_block(AppBlockUpdateOptions {
            base_id: "B".into(),
            page_id: "P".into(),
            widget_id: "W1".into(),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(
        !b.aitable().create_app_block(AppBlockCreateOptions {
            base_id: "B".into(),
            page_id: "P".into(),
            name: None,
            config: r#"{"chartType":"LINE"}"#.into(),
            layout: r#"{"x":40,"y":0,"w":12,"h":8}"#.into(),
        })
        .await
        .ok
    );
}

#[tokio::test]
async fn app_leaf_writes() {
    let (b, c) =
        bot(|_, _| Ok(json!({ "status": "success", "data": { "name": "应用", "pages": [] } })));
    let r = b
        .aitable().update_app(AppUpdateOptions {
            base_id: "B".into(),
            name: Some(" 销售应用 ".into()),
            icon: Some(r#"{"type":"emoji","value":"📈"}"#.into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.data.unwrap(), json!({ "name": "应用", "pages": [] }));
    assert_eq!(
        call(&c, 0),
        (
            "aitable".into(),
            "update_app".into(),
            json!({"baseId":"B","name":"销售应用","icon":{"type":"emoji","value":"📈"}})
        )
    );
    assert!(
        b.aitable().create_app_page_raw(AppPageCreateRawOptions {
            base_id: "B".into(),
            name: "总览".into(),
            before_page_id: Some("P2".into()),
            background: Some(r##"{"type":"color","value":"#fff"}"##.into()),
            icon: None,
        })
        .await
        .ok
    );
    assert_eq!(
        call(&c, 1).2,
        json!({"baseId":"B","name":"总览","beforePageId":"P2","background":{"type":"color","value":"#fff"}})
    );
    assert!(
        b.aitable().update_app_page_raw(AppPageUpdateRawOptions {
            base_id: "B".into(),
            page_id: "P1".into(),
            hidden_menu: Some(false),
            ..Default::default()
        })
        .await
        .ok
    );
    assert_eq!(
        call(&c, 2).2,
        json!({"baseId":"B","pageId":"P1","hiddenMenu":false})
    );
    assert!(b.aitable().move_app_page("B", "P1", Some("")).await.ok);
    assert_eq!(
        call(&c, 3),
        (
            "aitable".into(),
            "move_app_page".into(),
            json!({"baseId":"B","pageId":"P1"})
        )
    );
    assert!(
        b.aitable().create_app_widget(AppWidgetCreateOptions {
            base_id: "B".into(),
            page_id: "P1".into(),
            name: None,
            config: r#"{"chartType":"AI_ANALYZE"}"#.into(),
            layout: r#"{"x":0,"y":0,"w":6,"h":4,"parentId":"tab1"}"#.into(),
        })
        .await
        .ok
    );
    assert_eq!(
        call(&c, 4),
        (
            "aitable".into(),
            "create_app_widget".into(),
            json!({"baseId":"B","pageId":"P1","config":{"chartType":"AI_ANALYZE"},
                "layout":{"x":0,"y":0,"w":6,"h":4,"parentId":"tab1"}})
        )
    );
    assert!(
        b.aitable().update_app_widget(AppWidgetUpdateOptions {
            base_id: "B".into(),
            page_id: "P1".into(),
            widget_id: "W1".into(),
            layout: Some(r#"{"x":0,"y":1,"w":6,"h":4}"#.into()),
            ..Default::default()
        })
        .await
        .ok
    );
    assert_eq!(
        call(&c, 5),
        (
            "aitable".into(),
            "update_app_widget".into(),
            json!({"baseId":"B","pageId":"P1","widgetId":"W1","layout":{"x":0,"y":1,"w":6,"h":4}})
        )
    );
    // 校验失败不发请求
    let n = c.lock().unwrap().len();
    assert!(
        !b.aitable().update_app(AppUpdateOptions {
            base_id: "B".into(),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(
        !b.aitable().create_app_page_raw(AppPageCreateRawOptions {
            base_id: "B".into(),
            name: "x".into(),
            icon: Some(r#"{"id":"1"}"#.into()),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(
        !b.aitable().create_app_widget(AppWidgetCreateOptions {
            base_id: "B".into(),
            page_id: "P".into(),
            name: None,
            config: r#"{"chartType":"LINE"}"#.into(),
            layout: r#"{"x":"0","y":0,"w":6,"h":4}"#.into(),
        })
        .await
        .ok
    );
    assert_eq!(c.lock().unwrap().len(), n);
}

#[tokio::test]
async fn app_readonly_requires_capability() {
    let (b, c) = bot(|tool, _| match tool {
        "get_app" => Ok(
            json!({ "data": { "created": false, "app": { "appId": "A1", "pages": [{ "pageId": "P1" }] } } }),
        ),
        _ => Ok(
            json!({ "data": { "pages": [{ "pageId": "P1", "pageName": "总览", "type": "page" }], "total": 1 } }),
        ),
    });
    let r = b.aitable().inspect_app("B", false).await;
    assert!(!r.ok);
    assert_eq!(
        r.error_code.as_deref(),
        Some("app_readonly_capability_unavailable")
    );
    assert!(c.lock().unwrap().is_empty());
    let r = b.aitable().inspect_app("B", true).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        call(&c, 0),
        (
            "aitable".into(),
            "get_app".into(),
            json!({"baseId":"B","autoCreate":false})
        )
    );
    let r = b.aitable().list_app_pages_readonly("B", true).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        call(&c, 1),
        (
            "aitable".into(),
            "list_app_pages".into(),
            json!({"baseId":"B","autoCreate":false})
        )
    );
    assert_eq!(r.data.unwrap()["total"], 1);
    let (b, _) = bot(|_, _| {
        Ok(json!({ "data": { "created": true, "app": { "appId": "A1", "pages": [] } } }))
    });
    let r = b.aitable().inspect_app("B", true).await;
    assert!(!r.ok);
    assert_eq!(
        r.error_code.as_deref(),
        Some("app_readonly_initialization_observed")
    );
}
