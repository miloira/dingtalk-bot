//! 图表（chart）：配置示例、读取、创建（单个 / 批量）、更新、删除、分享、按类型模板。
use std::collections::HashSet;

use serde_json::{json, Value};

use super::common::*;
use super::protocol::*;
use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::{DtError, DtResult};
use crate::products::oa::common::{done, fail, verr};

/// `+chart-update` / `chart update` 参数。
#[derive(Debug, Clone, Default)]
pub struct ChartUpdateOptions {
    /// Base ID（必填）。
    pub base_id: String,
    /// Dashboard ID（必填）。
    pub dashboard_id: String,
    /// Chart ID（必填）。
    pub chart_id: String,
    /// 图表完整配置 JSON 对象字符串（必填，整体替换）。
    pub config: String,
    /// 布局 JSON（可选；提供时先读 Dashboard 并按 12/48 列根网格校验）。
    pub layout: Option<String>,
    /// 只读应用模式上下文；仅已确认应用模式且更新 layout 时传 true。
    pub is_app_mode: bool,
    /// 显式绑定的组件契约版本（原子命令参数）：写前读取契约确认支持，写后要求回执确认同一版本。
    pub component_contract_version: Option<String>,
}

/// `+chart-share-update` 参数。
#[derive(Debug, Clone, Default)]
pub struct ChartShareUpdateOptions {
    /// Base ID（必填）。
    pub base_id: String,
    /// Dashboard ID（必填）。
    pub dashboard_id: String,
    /// Chart ID（必填）。
    pub chart_id: String,
    /// 是否开启分享（必填）。
    pub enabled: bool,
    /// 分享类型 `PUBLIC` / `ORG`（仅开启时生效）。
    pub share_type: Option<String>,
    /// 是否允许回到文档。
    pub allow_back_to_doc: Option<bool>,
}

/// `+chart-create` 参数（创建后独立读回核对）。
#[derive(Debug, Clone, Default)]
pub struct ChartCreateOptions {
    /// Base ID（必填）。
    pub base_id: String,
    /// Dashboard ID（必填）。
    pub dashboard_id: String,
    /// 含 chartType 的完整图表配置 JSON 对象字符串（必填）。
    pub config: String,
    /// 根布局 JSON（必填，x/y/w/h；按真实 Dashboard 选择 12/48 列）。
    pub layout: String,
    /// 已知应用模式时按 48 列校验（只读上下文）。
    pub is_app_mode: bool,
}

/// 原子命令 `chart create` 参数（不读回核对）。
#[derive(Debug, Clone, Default)]
pub struct ChartCreateRawOptions {
    /// Base ID（必填）。
    pub base_id: String,
    /// Dashboard ID（必填）。
    pub dashboard_id: String,
    /// 完整图表配置 JSON 对象字符串（必填，非空）。
    pub config: String,
    /// 布局 JSON 对象字符串（必填，非空）。
    pub layout: String,
    /// 已确认应用模式时传 true（48 列）。
    pub is_app_mode: bool,
    /// 显式绑定的组件契约版本。
    pub component_contract_version: Option<String>,
}

/// `+charts-create` 参数。
#[derive(Debug, Clone, Default)]
pub struct ChartsCreateOptions {
    /// Base ID（必填）。
    pub base_id: String,
    /// Dashboard ID（必填）。
    pub dashboard_id: String,
    /// 1～20 个 `{config, layout}` 的 JSON 数组字符串；chartType 大写，布局显式声明。
    pub charts: String,
    /// true = 一次调用 `create_charts`；false = 串行 `create_chart`。
    /// None 时 dws 会做能力发现；本库的 ToolCaller 不支持能力发现，按 dws 无发现能力时的行为走串行。
    pub server_batch: Option<bool>,
    /// 已确认目标为应用模式时开启（核准根网格列数）。
    pub is_app_mode: bool,
    /// 显式绑定组件契约版本到整批（需要服务端批建）。
    pub component_contract_version: Option<String>,
}

/// 原子命令 `chart batch-create` 参数。
#[derive(Debug, Clone, Default)]
pub struct ChartBatchCreateOptions {
    /// Base ID（必填）。
    pub base_id: String,
    /// Dashboard ID（必填）。
    pub dashboard_id: String,
    /// 1～20 项 `{config, layout}` JSON 数组字符串。
    pub charts: String,
    /// 已确认的应用模式只读上下文（仅 Some 时下发）。
    pub is_app_mode: Option<bool>,
}

/// `+chart-templates` 参数。
#[derive(Debug, Clone, Default)]
pub struct ChartTemplatesOptions {
    /// 需要的大写 chartType 列表（必填）。
    pub chart_types: Vec<String>,
    /// true = 服务端按类型读取（`get_dashboard_widget_templates`）；false = 全量 JSONC 客户端投影。
    /// None 时 dws 会做能力发现；本库不支持能力发现，按 dws 无发现能力时的行为走全量投影。
    pub server_filter: Option<bool>,
    /// 同时读取指定类型的 Schema 和可绑定版本（需要服务端按类型读取）。
    pub include_schema: bool,
}

/// dws `verifyChartConfiguration`。
pub(crate) fn verify_chart_configuration(body: &Obj, cfg: &Obj, layout: &Obj) -> bool {
    let empty = Obj::new();
    let widget = body
        .get("widget")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let actual = body
        .get("config")
        .and_then(Value::as_object)
        .or_else(|| widget.get("config").and_then(Value::as_object))
        .unwrap_or(&empty);
    let chart_type = str_val(cfg, &["chartType"]);
    for (k, v) in cfg {
        if k == "name" {
            let mut name = str_val(body, &["chartName", "name"]);
            if name.is_empty() {
                name = str_val(widget, &["name"]);
            }
            if name.is_empty() {
                name = str_val(actual, &["name"]);
            }
            if !is_str(Some(v), &name) {
                return false;
            }
            continue;
        }
        let got = actual.get(k).unwrap_or(&Value::Null);
        let ok = if chart_type == "GRID_VIEW" && (k == "viewSort" || k == "viewGroup") {
            declared_matches(&normalize_directions(got), &normalize_directions(v))
        } else {
            declared_matches(got, v)
        };
        if !ok {
            return false;
        }
    }
    let pos = body
        .get("layout")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    map_contains(pos, layout)
}

/// dws `normalizeFieldOrderDirections`：只把合法的 asc/desc 方向统一为小写。
fn normalize_directions(v: &Value) -> Value {
    let Value::Array(rules) = v else {
        return v.clone();
    };
    Value::Array(
        rules
            .iter()
            .map(|r| match r {
                Value::Object(m) => match m.get("direction") {
                    Some(Value::String(d))
                        if d.eq_ignore_ascii_case("asc") || d.eq_ignore_ascii_case("desc") =>
                    {
                        let mut c = m.clone();
                        c.insert("direction".into(), json!(d.to_lowercase()));
                        Value::Object(c)
                    }
                    _ => r.clone(),
                },
                _ => r.clone(),
            })
            .collect(),
    )
}

/// dws `parseChartBatch`（快捷命令）。
pub(crate) fn parse_chart_batch(raw: &str) -> DtResult<Vec<(Obj, Obj)>> {
    let arr = match serde_json::from_str::<Value>(raw) {
        Ok(Value::Array(a)) => a,
        _ => return Err(verr("charts 必须是 JSON 数组")),
    };
    if arr.is_empty() || arr.len() > 20 {
        return Err(verr("charts 必须包含 1～20 项"));
    }
    let mut out = Vec::with_capacity(arr.len());
    for (i, it) in arr.iter().enumerate() {
        let item = match it {
            Value::Object(m) => m.clone(),
            Value::Null => Obj::new(),
            _ => return Err(verr("charts 必须是 JSON 数组")),
        };
        let cfg = item.get("config").and_then(Value::as_object);
        let kind = cfg.map(|c| str_val(c, &["chartType"])).unwrap_or_default();
        let Some(cfg) = cfg.filter(|_| !kind.is_empty() && kind == kind.to_uppercase()) else {
            return Err(verr(format!("charts[{i}].config.chartType 必须为大写类型")));
        };
        let Some(layout) = item.get("layout").and_then(Value::as_object) else {
            return Err(verr(format!("charts[{i}].layout 必须为完整对象")));
        };
        check_metadata("config", cfg)?;
        validate_root_layout(layout, GRID_V2).map_err(verr)?;
        out.push((cfg.clone(), layout.clone()));
    }
    Ok(out)
}

fn contract_unavailable(msg: &str) -> DtError {
    DtError::api(msg).with_code("component_contract_unavailable")
}

impl DingTalkBot {
    /// 获取所有图表类型的 widget config 示例（dws `aitable +chart-widgets-example` / `aitable chart widgets-example`）。
    ///
    /// 调用 `aitable/get_dashboard_widgets_example`（参数 `{}`），原样返回（JSONC 文本在 data 中）。
    pub async fn aitable_chart_widgets_example(&self) -> ApiResult {
        self.read(P_MAIN, "get_dashboard_widgets_example", json!({}))
            .await
    }

    /// 获取图表详情（dws `aitable +chart-get` / `aitable chart get`）。
    ///
    /// 调用 `aitable/get_chart {baseId, dashboardId, chartId}`。
    pub async fn aitable_chart_get(
        &self,
        base_id: &str,
        dashboard_id: &str,
        chart_id: &str,
    ) -> ApiResult {
        self.read(
            P_MAIN,
            "get_chart",
            json!({ "baseId": base_id, "dashboardId": dashboard_id, "chartId": chart_id }),
        )
        .await
    }

    /// 读取 Dashboard 并按根网格校验布局（dws `validateAitableChartLayout`）。
    async fn aitable_dash_check_layout(
        &self,
        base_id: &str,
        dashboard_id: &str,
        layout: &Obj,
        is_app_mode: bool,
        tool: &str,
    ) -> DtResult<()> {
        let r = self
            .read(
                P_MAIN,
                "get_dashboard",
                json!({ "baseId": base_id, "dashboardId": dashboard_id }),
            )
            .await;
        if !r.ok {
            let mut e = DtError::api(err_text(&r));
            e.code = r.error_code;
            return Err(e);
        }
        let raw = r.data.unwrap_or(Value::Null);
        let cols = resolve_root_columns(&raw, base_id, dashboard_id, is_app_mode).map_err(|e| {
            DtError::api(format!("Chart 布局写前验证失败：{e}；未执行 {tool}"))
                .with_code("dashboard_protocol_evidence_invalid")
        })?;
        validate_root_layout(layout, cols).map_err(|e| {
            verr(format!("Chart 布局写前验证失败：{e}；未执行 {tool}"))
                .with_code("invalid_chart_layout")
        })
    }

    /// 显式组件契约版本的写前确认（dws `prepareAitableComponentContract`）。dry_run 时只写入参数不确认。
    async fn aitable_dash_prepare_contract(
        &self,
        version: &Option<String>,
        args: &mut Value,
    ) -> DtResult<()> {
        let Some(v) = version else {
            return Ok(());
        };
        if v.trim().is_empty() {
            return Err(verr("--component-contract-version 不能为空白"));
        }
        if !self.options().dry_run {
            let chart_type = str_of(args.get("config"), &["chartType"]);
            let types = vec![chart_type];
            let r = self
                .read(
                    P_MAIN,
                    "get_dashboard_widget_templates",
                    json!({ "chartTypes": types, "includeSchema": true }),
                )
                .await;
            if !r.ok {
                let mut e = DtError::api(err_text(&r));
                e.code = r.error_code;
                return Err(e);
            }
            let data = response_object(r.data.as_ref().unwrap_or(&Value::Null));
            if !supports_component_contract(&data, v, &types) {
                return Err(contract_unavailable(
                    "组件契约不可用或已变化，请刷新后再写入（未提交写操作）",
                ));
            }
        }
        args["componentContractVersion"] = json!(v);
        Ok(())
    }

    /// 写 chart；绑定组件契约版本时要求回执 status=success 且 data.componentContractVersion 一致
    /// （dws `callAitableChartWriteWithContract`）。
    async fn aitable_dash_chart_write(&self, label: &str, tool: &str, args: Value) -> ApiResult {
        let version = args.get("componentContractVersion").cloned();
        let to = json!({
            "baseId": args.get("baseId"), "dashboardId": args.get("dashboardId"), "chartId": args.get("chartId"),
        });
        let r = self
            .write(WriteMeta::new(label).to(to), P_MAIN, tool, Ok(args.clone()))
            .await;
        let Some(version) = version else {
            return r;
        };
        if !r.ok || r.dry_run || r.already_sent {
            return r;
        }
        let receipt = r.data.clone().unwrap_or(Value::Null);
        let data = response_object(&receipt);
        if is_str(receipt.get("status"), "success")
            && data.get("componentContractVersion") == Some(&version)
        {
            return r;
        }
        let mut details = json!({ "deliveryStatus": "unknown", "receipt": receipt });
        for k in ["baseId", "dashboardId", "chartId"] {
            if let Some(Value::String(s)) = args.get(k) {
                if !s.is_empty() {
                    details[k] = json!(s);
                }
            }
        }
        if details.get("chartId").is_none() {
            let id = str_val(&data, &["chartId"]);
            if !id.is_empty() {
                details["chartId"] = json!(id);
            }
        }
        ApiResult {
            ok: false,
            error: Some("Chart 写入缺少组件版本确认；请按已知 ID 核对，不要重放".into()),
            error_code: Some("component_contract_acknowledgement_missing".into()),
            data: Some(details),
            ..r
        }
    }

    /// 更新图表配置或布局（dws `aitable +chart-update` / `aitable chart update`）。
    ///
    /// `config` 必须是 JSON 对象（整体替换），拒绝只读 metadata；可选 `component_contract_version`
    /// 先读取契约确认；提供 `layout` 时先 `get_dashboard` 解析 12/48 列并校验根布局，再下发 layout 与 isAppMode。
    /// 调用 `aitable/update_chart {baseId, dashboardId, chartId, config, layout?, isAppMode?, componentContractVersion?}`。
    pub async fn aitable_chart_update(&self, o: ChartUpdateOptions) -> ApiResult {
        const T: &str = "update_chart";
        let cfg = match parse_obj("config", &o.config).and_then(|c| {
            check_metadata("config", &c)?;
            Ok(c)
        }) {
            Ok(c) => c,
            Err(e) => return fail(P_MAIN, T, e),
        };
        let mut args = json!({
            "baseId": o.base_id, "dashboardId": o.dashboard_id, "chartId": o.chart_id, "config": cfg,
        });
        if let Err(e) = self
            .aitable_dash_prepare_contract(&o.component_contract_version, &mut args)
            .await
        {
            return fail(P_MAIN, T, e);
        }
        if let Some(l) = &o.layout {
            let layout = match parse_obj("layout", l).and_then(|m| {
                check_metadata("layout", &m)?;
                Ok(m)
            }) {
                Ok(m) => m,
                Err(e) => return fail(P_MAIN, T, e),
            };
            if let Err(e) = self
                .aitable_dash_check_layout(&o.base_id, &o.dashboard_id, &layout, o.is_app_mode, T)
                .await
            {
                return fail(P_MAIN, T, e);
            }
            args["layout"] = Value::Object(layout);
            args["isAppMode"] = json!(o.is_app_mode);
        }
        self.aitable_dash_chart_write("更新图表", T, args).await
    }

    /// 删除图表及其布局项（不可逆）（dws `aitable +chart-delete` / `aitable chart delete`）。
    ///
    /// 调用 `aitable/delete_chart {baseId, dashboardId, chartId, confirm:true, reason?}`。
    pub async fn aitable_chart_delete(
        &self,
        base_id: &str,
        dashboard_id: &str,
        chart_id: &str,
        reason: Option<&str>,
    ) -> ApiResult {
        let mut args = json!({ "baseId": base_id, "dashboardId": dashboard_id, "chartId": chart_id, "confirm": true });
        if let Some(r) = reason {
            args["reason"] = json!(r);
        }
        self.write(
            WriteMeta::new("删除图表")
                .to(json!({ "baseId": base_id, "dashboardId": dashboard_id, "chartId": chart_id })),
            P_MAIN,
            "delete_chart",
            Ok(args),
        )
        .await
    }

    /// 查询图表分享配置（dws `aitable +chart-share-get` / `aitable chart share get`）。
    ///
    /// 调用 `aitable/get_chart_share {baseId, dashboardId, chartId}`。
    pub async fn aitable_chart_share_get(
        &self,
        base_id: &str,
        dashboard_id: &str,
        chart_id: &str,
    ) -> ApiResult {
        self.read(
            P_MAIN,
            "get_chart_share",
            json!({ "baseId": base_id, "dashboardId": dashboard_id, "chartId": chart_id }),
        )
        .await
    }

    /// 开启 / 关闭图表分享并可设置分享类型（dws `aitable +chart-share-update` / `aitable chart share update`）。
    ///
    /// 调用 `aitable/update_chart_share {baseId, dashboardId, chartId, enabled, shareType?, allowBackToDoc?}`；
    /// `share_type` 只能是 PUBLIC / ORG。
    pub async fn aitable_chart_share_update(&self, o: ChartShareUpdateOptions) -> ApiResult {
        let args = match o.share_type.as_deref() {
            None | Some("PUBLIC") | Some("ORG") => {
                let mut a = json!({ "baseId": o.base_id, "dashboardId": o.dashboard_id, "chartId": o.chart_id, "enabled": o.enabled });
                if let Some(t) = &o.share_type {
                    a["shareType"] = json!(t);
                }
                if let Some(b) = o.allow_back_to_doc {
                    a["allowBackToDoc"] = json!(b);
                }
                Ok(a)
            }
            Some(x) => Err(verr(format!(
                "--share-type 只能是 PUBLIC 或 ORG，收到 {x:?}"
            ))),
        };
        self.write(
            WriteMeta::new("更新图表分享").to(
                json!({ "baseId": o.base_id, "dashboardId": o.dashboard_id, "chartId": o.chart_id }),
            ),
            P_MAIN,
            "update_chart_share",
            args,
        )
        .await
    }

    /// 创建图表并独立核对配置和布局（dws `aitable +chart-create`）。
    ///
    /// 写前校验：config 含 chartType、拒绝只读 metadata，layout 先按 48 列预检；dry_run 时返回计划。
    /// 执行时先 `get_dashboard` 解析真实 12/48 列再校验，调用 `aitable/create_chart {baseId, dashboardId,
    /// config, layout, isAppMode}`，按回执 chartId `get_chart` 读回并核对父仪表盘、配置与布局。
    /// 返回 `aitable.composite.v1` 回执。
    pub async fn aitable_chart_create(&self, o: ChartCreateOptions) -> ApiResult {
        const T: &str = "create_chart";
        let prep = (|| {
            let cfg = parse_obj("config", &o.config)?;
            if str_val(&cfg, &["chartType"]).is_empty() {
                return Err(verr("config.chartType 必填"));
            }
            let layout = parse_obj("layout", &o.layout)?;
            check_metadata("layout", &layout)?;
            validate_root_layout(&layout, GRID_V2).map_err(verr)?;
            check_metadata("config", &cfg)?;
            Ok((cfg, layout))
        })();
        let (cfg, layout) = match prep {
            Ok(p) => p,
            Err(e) => return fail(P_MAIN, T, e),
        };
        let args = json!({
            "baseId": o.base_id, "config": cfg, "dashboardId": o.dashboard_id,
            "layout": layout, "isAppMode": o.is_app_mode,
        });
        let mut c = Composite::new(T);
        c.resolved.insert("baseId".into(), json!(o.base_id));
        c.plan_step(T, T, &args);
        if self.options().dry_run {
            return c.planned(P_MAIN, T, args);
        }
        let snap = self
            .read(
                P_MAIN,
                "get_dashboard",
                json!({ "baseId": o.base_id, "dashboardId": o.dashboard_id }),
            )
            .await;
        if !snap.ok {
            return snap;
        }
        let cols = match resolve_root_columns(
            snap.data.as_ref().unwrap_or(&Value::Null),
            &o.base_id,
            &o.dashboard_id,
            o.is_app_mode,
        ) {
            Ok(c) => c,
            Err(e) => {
                return fail(
                    P_MAIN,
                    "get_dashboard",
                    DtError::api(e).with_code("dashboard_protocol_evidence_invalid"),
                )
            }
        };
        if let Err(e) = validate_root_layout(&layout, cols) {
            return fail(P_MAIN, T, verr(e));
        }
        let w = self
            .write(
                WriteMeta::new("创建图表")
                    .to(json!({ "baseId": o.base_id, "dashboardId": o.dashboard_id })),
                P_MAIN,
                T,
                Ok(args.clone()),
            )
            .await;
        let raw = w.data.clone().unwrap_or(Value::Null);
        let id = find_string_by_keys(&raw, &["chartId"]);
        if !id.is_empty() {
            c.resolved.insert("chartId".into(), json!(id));
            c.known_effects.push(json!({ "tool": T, "chartId": id }));
        }
        if !w.ok {
            return c.error(P_MAIN, T, err_text(&w));
        }
        if id.is_empty() {
            return c.error(P_MAIN, T, "创建回执缺少 chartId");
        }
        let rd = self
            .read(
                P_MAIN,
                "get_chart",
                json!({ "baseId": o.base_id, "chartId": id, "dashboardId": o.dashboard_id }),
            )
            .await;
        if !rd.ok {
            return c.error(P_MAIN, T, err_text(&rd));
        }
        let mut body = response_object(rd.data.as_ref().unwrap_or(&Value::Null));
        if str_val(&body, &["chartId"]) != id {
            return c.error(P_MAIN, T, "创建后读回的 ID 不一致");
        }
        if !is_str(body.get("dashboardId"), &o.dashboard_id) {
            return c.error(P_MAIN, T, "图表所属仪表盘不一致");
        }
        if !verify_chart_configuration(&body, &cfg, &layout) {
            return c.error(P_MAIN, T, "图表配置或布局读回不一致");
        }
        preserve_navigation(&mut body, &response_object(&raw));
        c.completed_count = 1;
        c.result = Some(body);
        c.verification = Some(json!({ "status": "verified", "chartId": id }));
        c.success(P_MAIN, T)
    }

    /// 创建图表，不读回核对（dws 原子命令 `aitable chart create`）。
    ///
    /// config / layout 必须是非空 JSON 对象且不含只读 metadata；可选组件契约版本写前确认；写前读取 Dashboard
    /// 校验根布局。调用 `aitable/create_chart {baseId, dashboardId, config, layout, isAppMode, componentContractVersion?}`。
    pub async fn aitable_chart_create_raw(&self, o: ChartCreateRawOptions) -> ApiResult {
        const T: &str = "create_chart";
        let prep = (|| {
            let cfg = parse_obj_strict("config", &o.config, true)?;
            check_metadata("config", &cfg)?;
            let layout = parse_obj_strict("layout", &o.layout, true)?;
            check_metadata("layout", &layout)?;
            Ok((cfg, layout))
        })();
        let (cfg, layout) = match prep {
            Ok(p) => p,
            Err(e) => return fail(P_MAIN, T, e),
        };
        let mut args = json!({
            "baseId": o.base_id, "dashboardId": o.dashboard_id, "config": cfg, "layout": layout,
        });
        if let Err(e) = self
            .aitable_dash_prepare_contract(&o.component_contract_version, &mut args)
            .await
        {
            return fail(P_MAIN, T, e);
        }
        if let Err(e) = self
            .aitable_dash_check_layout(&o.base_id, &o.dashboard_id, &layout, o.is_app_mode, T)
            .await
        {
            return fail(P_MAIN, T, e);
        }
        args["isAppMode"] = json!(o.is_app_mode);
        self.aitable_dash_chart_write("创建图表", T, args).await
    }

    /// 一次编排 1～20 张图表并按真实 ID 验证完整配置与显式布局（dws `aitable +charts-create`）。
    ///
    /// 解析 `charts`（每项 config 大写 chartType、layout 完整对象并按 48 列预检）；dry_run 时返回逐项 planned。
    /// 执行时 `get_dashboard` 解析真实列数并校验每项布局；`server_batch=true` 时一次调用
    /// `aitable/create_charts {baseId, dashboardId, charts, isAppMode, componentContractVersion?}`，否则逐项
    /// `aitable/create_chart`；之后按每个 chartId `get_chart` 独立读回核对。返回 `{baseId, dashboardId, items,
    /// verifiedCount, writeSubmissions, componentContractVersion?, receipt?}`；未完整核实时 ok=false，
    /// 逐项进度保留在 data，不要重放创建。
    pub async fn aitable_charts_create(&self, o: ChartsCreateOptions) -> ApiResult {
        const T: &str = "create_charts";
        let charts = match parse_chart_batch(&o.charts) {
            Ok(c) => c,
            Err(e) => return fail(P_MAIN, T, e),
        };
        let version = o.component_contract_version.clone().unwrap_or_default();
        if o.component_contract_version.is_some() && version.trim().is_empty() {
            return fail(P_MAIN, T, verr("--component-contract-version 不能为空白"));
        }
        if !version.is_empty() && o.server_batch == Some(false) {
            return fail(
                P_MAIN,
                T,
                verr(
                    "--component-contract-version 需要服务端批量创建（server_batch 不能为 false）",
                ),
            );
        }
        let (b, d) = (o.base_id.clone(), o.dashboard_id.clone());
        let mut items: Vec<Obj> = (0..charts.len())
            .map(|i| {
                json!({ "index": i, "status": "planned" })
                    .as_object()
                    .unwrap()
                    .clone()
            })
            .collect();
        let mut result = json!({ "baseId": b, "dashboardId": d, "items": [], "verifiedCount": 0, "writeSubmissions": 0 });
        if self.options().dry_run {
            result["items"] = json!(items);
            if !version.is_empty() {
                result["componentContractVersion"] = json!(version);
            }
            return ApiResult {
                ok: true,
                dry_run: true,
                data: Some(result),
                tool: label(P_MAIN, T),
                ..Default::default()
            };
        }
        let use_server = o.server_batch.unwrap_or(false);
        if !version.is_empty() {
            if !use_server {
                return fail(
                    P_MAIN,
                    T,
                    contract_unavailable("服务端批建不可用，无法绑定组件契约版本（未提交写操作）"),
                );
            }
            let mut types: Vec<String> = Vec::new();
            for (cfg, _) in &charts {
                let t = str_val(cfg, &["chartType"]);
                if !types.contains(&t) {
                    types.push(t);
                }
            }
            let r = self
                .read(
                    P_MAIN,
                    "get_dashboard_widget_templates",
                    json!({ "chartTypes": types, "includeSchema": true }),
                )
                .await;
            if !r.ok {
                return r;
            }
            let data = response_object(r.data.as_ref().unwrap_or(&Value::Null));
            if !supports_component_contract(&data, &version, &types) {
                return fail(
                    P_MAIN,
                    "get_dashboard_widget_templates",
                    contract_unavailable(
                        "组件契约版本、绑定能力或批次内图表 Schema 无法确认；请刷新契约（未提交写操作）",
                    ),
                );
            }
        }
        let snap = self
            .read(
                P_MAIN,
                "get_dashboard",
                json!({ "baseId": b, "dashboardId": d }),
            )
            .await;
        if !snap.ok {
            return snap;
        }
        let cols = match resolve_root_columns(
            snap.data.as_ref().unwrap_or(&Value::Null),
            &b,
            &d,
            o.is_app_mode,
        ) {
            Ok(c) => c,
            Err(e) => {
                return fail(
                    P_MAIN,
                    "get_dashboard",
                    DtError::api(e).with_code("dashboard_protocol_evidence_invalid"),
                )
            }
        };
        for (_, layout) in &charts {
            if let Err(e) = validate_root_layout(layout, cols) {
                return fail(P_MAIN, T, verr(e));
            }
        }
        let batch_err = |result: &mut Value, items: &[Obj], cause: String| -> ApiResult {
            result["items"] = json!(items);
            ApiResult {
                ok: false,
                error: Some(format!(
                    "整组图表未完整核实；保留逐项 ID，只读核验后继续：{cause}"
                )),
                error_code: Some("aitable_charts_unverified".into()),
                data: Some(result.clone()),
                tool: label(P_MAIN, T),
                ..Default::default()
            }
        };
        if use_server {
            result["writeSubmissions"] = json!(1);
            let charts_v: Vec<Value> = charts
                .iter()
                .map(|(c, l)| json!({ "config": c, "layout": l }))
                .collect();
            let charts_in = match serde_json::from_str::<Value>(&o.charts) {
                Ok(v) => v,
                Err(_) => json!(charts_v),
            };
            let mut params = json!({ "baseId": b, "dashboardId": d, "charts": charts_in, "isAppMode": o.is_app_mode });
            if !version.is_empty() {
                params["componentContractVersion"] = json!(version);
            }
            let w = self
                .write(
                    WriteMeta::new("批量创建图表").to(json!({ "baseId": b, "dashboardId": d })),
                    P_MAIN,
                    T,
                    Ok(params),
                )
                .await;
            for it in items.iter_mut() {
                it.insert("status".into(), json!("unknown"));
            }
            let raw = w.data.clone().unwrap_or(Value::Null);
            result["receipt"] = raw.clone();
            let body = response_object(&raw);
            if !is_str(body.get("baseId"), &b) || !is_str(body.get("dashboardId"), &d) {
                let cause = if w.ok {
                    "批量回执目标不匹配；只读核验原 Dashboard，不重建".to_string()
                } else {
                    err_text(&w)
                };
                return batch_err(&mut result, &items, cause);
            }
            let entries = match find_named_object_list(&raw, &["results"]) {
                Some(e) if e.len() == charts.len() => e,
                _ => {
                    return batch_err(
                        &mut result,
                        &items,
                        "批量回执缺少完整逐项结果；禁止重新创建".into(),
                    )
                }
            };
            let mut seen = HashSet::new();
            let mut invalid = false;
            for e in entries {
                let idx = match e.get("index") {
                    Some(Value::Number(n)) => n.as_f64().unwrap_or(-1.0),
                    _ => -1.0,
                };
                if idx < 0.0
                    || idx.fract() != 0.0
                    || idx as usize >= charts.len()
                    || !seen.insert(idx as usize)
                {
                    return batch_err(&mut result, &items, "批量回执 index 不完整或重复".into());
                }
                let mut item = e.clone();
                let accepted = w.ok
                    && item.get("success") == Some(&Value::Bool(true))
                    && (is_str(item.get("status"), "accepted")
                        || is_str(item.get("status"), "verified"));
                if accepted {
                    item.insert("status".into(), json!("accepted"));
                } else {
                    invalid = true;
                    if !is_str(item.get("status"), "failed") {
                        item.insert("status".into(), json!("unknown"));
                    }
                    item.insert("success".into(), json!(false));
                }
                items[idx as usize] = item;
            }
            if !w.ok {
                return batch_err(&mut result, &items, err_text(&w));
            }
            if invalid {
                return batch_err(
                    &mut result,
                    &items,
                    "批量存在拒绝、缺少受理证据或投递未知项；保留候选 ID，只读核验，不重放创建"
                        .into(),
                );
            }
            if !version.is_empty() {
                if !is_str(body.get("componentContractVersion"), &version) {
                    result["items"] = json!(items);
                    return ApiResult {
                        ok: false,
                        error: Some(
                            "批量回执缺少匹配的组件契约版本确认；保留候选 ID，只读核验，不重放创建"
                                .into(),
                        ),
                        error_code: Some("component_contract_acknowledgement_missing".into()),
                        data: Some(json!({ "result": result, "deliveryStatus": "unknown" })),
                        tool: label(P_MAIN, T),
                        ..Default::default()
                    };
                }
                result["componentContractVersion"] = json!(version);
            }
        } else {
            for (i, (cfg, layout)) in charts.iter().enumerate() {
                result["writeSubmissions"] = json!(i + 1);
                let params = json!({ "baseId": b, "dashboardId": d, "config": cfg, "layout": layout, "isAppMode": o.is_app_mode });
                let w = self
                    .write(
                        WriteMeta::new("创建图表").to(json!({ "baseId": b, "dashboardId": d })),
                        P_MAIN,
                        "create_chart",
                        Ok(params),
                    )
                    .await;
                let raw = w.data.clone().unwrap_or(Value::Null);
                let id = find_string_by_keys(&raw, &["chartId"]);
                items[i].insert("receipt".into(), raw);
                items[i].insert("chartId".into(), json!(id));
                items[i].insert("status".into(), json!("accepted"));
                if !w.ok || id.is_empty() {
                    items[i].insert("status".into(), json!("unknown"));
                    let cause = if w.ok {
                        "创建回执没有 chartId".to_string()
                    } else {
                        err_text(&w)
                    };
                    return batch_err(&mut result, &items, cause);
                }
            }
        }
        let mut seen_ids = HashSet::new();
        for (i, it) in items.iter().enumerate() {
            let id = str_val(it, &["chartId"]);
            if id.is_empty() || !seen_ids.insert(id) {
                return batch_err(
                    &mut result,
                    &items,
                    format!("图表 {i} 的候选 ID 缺失或重复；保留回执，不重建"),
                );
            }
        }
        let mut verified = 0;
        for i in 0..items.len() {
            let id = str_val(&items[i], &["chartId"]);
            let r = self
                .read(
                    P_MAIN,
                    "get_chart",
                    json!({ "baseId": b, "dashboardId": d, "chartId": id }),
                )
                .await;
            let body = response_object(r.data.as_ref().unwrap_or(&Value::Null));
            let (cfg, layout) = &charts[i];
            if !r.ok
                || !is_str(body.get("baseId"), &b)
                || str_val(&body, &["chartId"]) != id
                || !is_str(body.get("dashboardId"), &d)
                || !verify_chart_configuration(&body, cfg, layout)
            {
                items[i].insert("status".into(), json!("accepted"));
                let cause = if r.ok {
                    format!("图表 {id} 的配置或布局未核实")
                } else {
                    err_text(&r)
                };
                return batch_err(&mut result, &items, cause);
            }
            items[i].insert("status".into(), json!("verified"));
            verified += 1;
            result["verifiedCount"] = json!(verified);
        }
        result["items"] = json!(items);
        done(P_MAIN, T, result)
    }

    /// 批量提交图表，保留逐项状态，不读回（dws 原子命令 `aitable chart batch-create`）。
    ///
    /// `charts` 为 1～20 项对象数组，每项 config.chartType 大写、config / layout 不含只读 metadata、layout 按 48 列预检。
    /// 调用 `aitable/create_charts {baseId, dashboardId, charts, isAppMode?}`，返回响应 data（必须非空）。
    pub async fn aitable_chart_batch_create(&self, o: ChartBatchCreateOptions) -> ApiResult {
        const T: &str = "create_charts";
        let args = (|| {
            let arr = match serde_json::from_str::<Value>(&o.charts) {
                Ok(Value::Array(a)) if !a.is_empty() && a.len() <= 20 => a,
                _ => return Err(verr("--charts 必须为 1～20 项对象数组")),
            };
            for (i, it) in arr.iter().enumerate() {
                let Value::Object(item) = it else {
                    return Err(verr(if it.is_null() {
                        "数组项不能为 null".to_string()
                    } else {
                        "--charts 必须为 1～20 项对象数组".to_string()
                    }));
                };
                let empty = Obj::new();
                let cfg = item
                    .get("config")
                    .and_then(Value::as_object)
                    .unwrap_or(&empty);
                let kind = str_val(cfg, &["chartType"]);
                let layout = item
                    .get("layout")
                    .and_then(Value::as_object)
                    .unwrap_or(&empty);
                if kind.is_empty() || kind != kind.to_uppercase() {
                    return Err(verr(format!("charts[{i}].config.chartType 必须为大写类型")));
                }
                check_metadata("config", cfg)?;
                check_metadata("layout", layout)?;
                validate_root_layout(layout, GRID_V2)
                    .map_err(|e| verr(format!("charts[{i}]: {e}")))?;
            }
            let mut a = json!({ "baseId": o.base_id.trim(), "dashboardId": o.dashboard_id.trim(), "charts": arr });
            if let Some(v) = o.is_app_mode {
                a["isAppMode"] = json!(v);
            }
            Ok(a)
        })();
        let r = self
            .write(
                WriteMeta::new("批量创建图表")
                    .to(json!({ "baseId": o.base_id, "dashboardId": o.dashboard_id })),
                P_MAIN,
                T,
                args,
            )
            .await;
        crate::products::oa::common::post_write(r, |raw| match raw.get("data") {
            Some(d) if !d.is_null() => Ok(d.clone()),
            _ => Err(DtError::api("aitable/create_charts 返回值缺少非空 data")),
        })
    }

    /// 按类型读取结构化图表模板及服务端原文说明（dws `aitable +chart-templates`）。
    ///
    /// `server_filter=true`：调用 `aitable/get_dashboard_widget_templates {chartTypes, includeSchema?}` 并投影
    /// `{templates, contracts?, documentation?}`；`include_schema` 时要求完整的可绑定组件契约。
    /// 否则调用 `aitable/get_dashboard_widgets_example {}`，解析 data 中的 JSONC 文本并只保留请求类型，返回 `{templates}`。
    /// documentation 异常时整体丢弃并写一条 `dir=warn` 日志（dws 写 stderr）。
    pub async fn aitable_chart_templates(&self, o: ChartTemplatesOptions) -> ApiResult {
        let types = o.chart_types.clone();
        if o.server_filter.unwrap_or(false) {
            const T: &str = "get_dashboard_widget_templates";
            let mut params = json!({ "chartTypes": types });
            if o.include_schema {
                params["includeSchema"] = json!(true);
            }
            let r = self.read(P_MAIN, T, params).await;
            if !r.ok {
                return r;
            }
            let body = response_object(r.data.as_ref().unwrap_or(&Value::Null));
            let (result, diag) = match project_template_response(&body, &types, o.include_schema) {
                Ok(p) => p,
                Err(e) => return fail(P_MAIN, T, DtError::api(e)),
            };
            if o.include_schema {
                let version = str_of(result.get("contracts"), &["version"]);
                let norm: Vec<String> = types.iter().map(|t| t.trim().to_string()).collect();
                if version.is_empty() || !supports_component_contract(&result, &version, &norm) {
                    return fail(
                        P_MAIN,
                        T,
                        contract_unavailable("服务端未返回完整的可绑定组件契约；请核对服务端版本"),
                    );
                }
            }
            if !diag.is_empty() {
                self.log(json!({ "dir": "warn", "action": "aitable_chart_templates",
                    "warning": format!("图表模板说明已整体丢弃，已保留合法 templates: {diag}") }));
            }
            return done(P_MAIN, T, Value::Object(result));
        }
        const T: &str = "get_dashboard_widgets_example";
        if o.include_schema {
            return fail(
                P_MAIN,
                T,
                verr("--include-schema 需要服务端按类型读取模板（server_filter=true）"),
            );
        }
        let r = self.read(P_MAIN, T, json!({})).await;
        if !r.ok {
            return r;
        }
        let Some(Value::String(text)) = r.data.as_ref().and_then(|d| d.get("data")) else {
            return fail(P_MAIN, T, DtError::api("图表模板返回缺少 JSONC data 文本"));
        };
        match project_templates(text, &types) {
            Ok(t) => done(P_MAIN, T, json!({ "templates": t })),
            Err(e) => fail(P_MAIN, T, verr(e)),
        }
    }

    /// 按类型读取图表模板（dws 原子命令 `aitable chart templates`）。
    ///
    /// `chart_types` 为 1～20 个不同的非空大写类型（每项去空白）；调用
    /// `aitable/get_dashboard_widget_templates {chartTypes, includeSchema?}`，响应 data 必须是对象，
    /// 投影 `{templates, contracts?, documentation?}`。
    pub async fn aitable_chart_templates_raw(
        &self,
        chart_types: &[String],
        include_schema: Option<bool>,
    ) -> ApiResult {
        const T: &str = "get_dashboard_widget_templates";
        if chart_types.len() > 20 {
            return fail(P_MAIN, T, verr("chart-types 上限为 20"));
        }
        let mut types: Vec<String> = Vec::new();
        for t in chart_types {
            let t = t.trim().to_string();
            if t.is_empty() || t != t.to_uppercase() || types.contains(&t) {
                return fail(P_MAIN, T, verr("chart-types 必须为不同的非空大写类型"));
            }
            types.push(t);
        }
        if types.is_empty() {
            return fail(P_MAIN, T, verr("chart-types 必须为不同的非空大写类型"));
        }
        let mut params = json!({ "chartTypes": types });
        if let Some(v) = include_schema {
            params["includeSchema"] = json!(v);
        }
        let r = self.read(P_MAIN, T, params).await;
        if !r.ok {
            return r;
        }
        let body = match r.data.as_ref().and_then(|d| d.get("data")) {
            Some(Value::Object(m)) => m.clone(),
            Some(v) if !v.is_null() => {
                return fail(P_MAIN, T, DtError::api("图表模板返回值必须是对象"))
            }
            _ => {
                return fail(
                    P_MAIN,
                    T,
                    DtError::api("aitable/get_dashboard_widget_templates 返回值缺少非空 data"),
                )
            }
        };
        match project_template_response(&body, &types, include_schema == Some(true)) {
            Ok((result, diag)) => {
                if !diag.is_empty() {
                    self.log(json!({ "dir": "warn", "action": "aitable_chart_templates_raw",
                        "warning": format!("图表模板说明已整体丢弃，已保留合法 templates: {diag}") }));
                }
                done(P_MAIN, T, Value::Object(result))
            }
            Err(e) => fail(P_MAIN, T, DtError::api(e)),
        }
    }
}
