//! 仪表盘（dashboard）：配置示例、读取、创建、更新、删除、重排、分享、列表、布局诊断与重排预览。
use serde_json::{json, Value};

use super::common::*;
use super::protocol::*;
use crate::bot::{ApiResult, WriteMeta};
use crate::dingtalk::DtError;
use crate::products::oa::common::{done, fail, verr};

/// `+dashboard-update` 参数。
#[derive(Debug, Clone, Default)]
pub struct DashboardUpdateOptions {
    /// Base ID（必填）。
    pub base_id: String,
    /// Dashboard ID（必填）。
    pub dashboard_id: String,
    /// dashboard 配置 JSON 对象字符串（可选，与 `name` 至少一个）。
    pub config: Option<String>,
    /// dashboard 名称（可选；提供时覆盖 config.name）。
    pub name: Option<String>,
}

/// `+dashboard-arrange` / `dashboard arrange` 参数。
#[derive(Debug, Clone, Default)]
pub struct DashboardArrangeOptions {
    /// Base ID（必填）。
    pub base_id: String,
    /// Dashboard ID（必填）。
    pub dashboard_id: String,
    /// 已确认的应用模式只读上下文（原子命令参数；仅 Some 时下发 isAppMode）。
    pub is_app_mode: Option<bool>,
    /// 提交前布局指纹（原子命令参数，来自 `+dashboard-preview` 的 layoutFingerprint；仅 Some 时下发）。
    pub expected_layout_fingerprint: Option<String>,
}

/// `+dashboard-share-update` 参数。
#[derive(Debug, Clone, Default)]
pub struct DashboardShareUpdateOptions {
    /// Base ID（必填）。
    pub base_id: String,
    /// Dashboard ID（必填）。
    pub dashboard_id: String,
    /// 是否开启分享（必填）。
    pub enabled: bool,
    /// 分享类型 `PUBLIC` / `ORG`（仅开启时生效）。
    pub share_type: Option<String>,
    /// 是否允许回到文档。
    pub allow_back_to_doc: Option<bool>,
}

/// `+dashboard-diagnose` 参数。
#[derive(Debug, Clone, Default)]
pub struct DashboardDiagnoseOptions {
    /// Base ID（必填）。
    pub base_id: String,
    /// Dashboard ID（必填）。
    pub dashboard_id: String,
    /// 可选完整设计 JSON 数组（每项 i/x/y/w/h，最多 500 项）；提供时比较全部根卡片。
    pub expected_layout: Option<String>,
    /// 可选区域 JSON 数组（每项 id/x/y/w/h，chartIds 可选，1～20 项）；核验选中根卡片的并集覆盖。
    pub regions: Option<String>,
    /// 仅已确认应用模式时传 true（使用 48 列）。
    pub is_app_mode: bool,
}

/// `+dashboard-create` 参数（创建后独立读回核对）。
#[derive(Debug, Clone, Default)]
pub struct DashboardCreateOptions {
    /// Base ID（必填）。
    pub base_id: String,
    /// 仪表盘名称（必填，覆盖 config.name）。
    pub name: String,
    /// 可选完整 Dashboard config JSON 对象字符串。
    pub config: Option<String>,
}

/// 原子命令 `dashboard create` 参数（不读回核对）。
#[derive(Debug, Clone, Default)]
pub struct DashboardCreateRawOptions {
    /// Base ID（必填）。
    pub base_id: String,
    /// 仪表盘名称（与 config 至少一个；非空时覆盖 config.name）。
    pub name: Option<String>,
    /// Dashboard config JSON 对象字符串。
    pub config: Option<String>,
}

fn share_type_ok(v: &Option<String>) -> Result<(), DtError> {
    match v.as_deref() {
        None | Some("PUBLIC") | Some("ORG") => Ok(()),
        Some(x) => Err(verr(format!(
            "--share-type 只能是 PUBLIC 或 ORG，收到 {x:?}"
        ))),
    }
}

impl crate::products::AitableApi<'_> {
    /// 获取 dashboard config 的结构示例（dws `aitable +dashboard-config-example` / `aitable dashboard config-example`）。
    ///
    /// 调用 `aitable/get_dashboard_config_example`（参数 `{}`），原样返回响应。
    pub async fn get_dashboard_config_example(&self) -> ApiResult {
        self.read(P_MAIN, "get_dashboard_config_example", json!({}))
            .await
    }

    /// 获取仪表盘详情（dws `aitable +dashboard-get` / `aitable dashboard get`）。
    ///
    /// 调用 `aitable/get_dashboard {baseId, dashboardId}`，原样返回 MCP 响应
    /// （保留 `data.meta.schemaVersion` 的原始 JSON 类型与 `schemaVersionTypeVerified`、charts 摘要）。
    pub async fn get_dashboard(&self, base_id: &str, dashboard_id: &str) -> ApiResult {
        self.read(
            P_MAIN,
            "get_dashboard",
            json!({ "baseId": base_id, "dashboardId": dashboard_id }),
        )
        .await
    }

    /// 更新仪表盘配置（dws `aitable +dashboard-update` / `aitable dashboard update`）。
    ///
    /// `config` 解析为 JSON 对象，`name` 提供时写入 `config.name`；两者都没有时报错。
    /// 拒绝 schemaVersion / isAppMode 等只读字段（原子命令的校验）。调用 `aitable/update_dashboard
    /// {baseId, dashboardId, config}`。
    pub async fn update_dashboard(&self, o: DashboardUpdateOptions) -> ApiResult {
        let args = (|| {
            let mut cfg = match &o.config {
                Some(c) => parse_obj("config", c)?,
                None => Obj::new(),
            };
            if let Some(n) = &o.name {
                cfg.insert("name".into(), json!(n));
            }
            if cfg.is_empty() {
                return Err(verr("必须指定 --config 或 --name"));
            }
            check_metadata("config", &cfg)?;
            Ok(json!({ "baseId": o.base_id, "dashboardId": o.dashboard_id, "config": cfg }))
        })();
        self.write(
            WriteMeta::new("更新仪表盘")
                .to(json!({ "baseId": o.base_id, "dashboardId": o.dashboard_id })),
            P_MAIN,
            "update_dashboard",
            args,
        )
        .await
    }

    /// 删除仪表盘（级联删除其 chart，不可逆）（dws `aitable +dashboard-delete` / `aitable dashboard delete`）。
    ///
    /// 调用 `aitable/delete_dashboard {baseId, dashboardId, confirm:true, reason?}`。
    pub async fn delete_dashboard(
        &self,
        base_id: &str,
        dashboard_id: &str,
        reason: Option<&str>,
    ) -> ApiResult {
        let mut args = json!({ "baseId": base_id, "dashboardId": dashboard_id, "confirm": true });
        if let Some(r) = reason {
            args["reason"] = json!(r);
        }
        self.write(
            WriteMeta::new("删除仪表盘")
                .to(json!({ "baseId": base_id, "dashboardId": dashboard_id })),
            P_MAIN,
            "delete_dashboard",
            Ok(args),
        )
        .await
    }

    /// 统一按行重排仪表盘图表位置和尺寸（dws `aitable +dashboard-arrange` / `aitable dashboard arrange`）。
    ///
    /// 仅在用户明确要求统一按行重排时使用：会改变图表位置、宽高及叠放关系。
    /// 调用 `aitable-helper/align_dashboard {baseId, dashboardId, isAppMode?, expectedLayoutFingerprint?}`。
    pub async fn arrange_dashboard(&self, o: DashboardArrangeOptions) -> ApiResult {
        let mut args = json!({ "baseId": o.base_id, "dashboardId": o.dashboard_id });
        if let Some(v) = o.is_app_mode {
            args["isAppMode"] = json!(v);
        }
        if let Some(v) = &o.expected_layout_fingerprint {
            args["expectedLayoutFingerprint"] = json!(v);
        }
        self.write(
            WriteMeta::new("重排仪表盘")
                .to(json!({ "baseId": o.base_id, "dashboardId": o.dashboard_id })),
            P_HELPER,
            "align_dashboard",
            Ok(args),
        )
        .await
    }

    /// 查询仪表盘分享配置（dws `aitable +dashboard-share-get` / `aitable dashboard share get`）。
    ///
    /// 调用 `aitable/get_dashboard_share {baseId, dashboardId}`。
    pub async fn get_dashboard_share(
        &self,
        base_id: &str,
        dashboard_id: &str,
    ) -> ApiResult {
        self.read(
            P_MAIN,
            "get_dashboard_share",
            json!({ "baseId": base_id, "dashboardId": dashboard_id }),
        )
        .await
    }

    /// 开启 / 关闭仪表盘分享并可设置分享类型（dws `aitable +dashboard-share-update` / `aitable dashboard share update`）。
    ///
    /// 调用 `aitable/update_dashboard_share {baseId, dashboardId, enabled, shareType?, allowBackToDoc?}`；
    /// `share_type` 只能是 PUBLIC / ORG。
    pub async fn update_dashboard_share(
        &self,
        o: DashboardShareUpdateOptions,
    ) -> ApiResult {
        let args = share_type_ok(&o.share_type).map(|_| {
            let mut a =
                json!({ "baseId": o.base_id, "dashboardId": o.dashboard_id, "enabled": o.enabled });
            if let Some(t) = &o.share_type {
                a["shareType"] = json!(t);
            }
            if let Some(b) = o.allow_back_to_doc {
                a["allowBackToDoc"] = json!(b);
            }
            a
        });
        self.write(
            WriteMeta::new("更新仪表盘分享")
                .to(json!({ "baseId": o.base_id, "dashboardId": o.dashboard_id })),
            P_MAIN,
            "update_dashboard_share",
            args,
        )
        .await
    }

    /// 从完整 Base 目录读取仪表盘列表并验证每项 ID（dws `aitable +dashboard-list`）。
    ///
    /// 调用 `aitable/get_base {baseId}`；要求返回的 baseId 与请求一致、`dashboards` 是数组且每项有唯一
    /// dashboardId。返回 `{baseId, count, dashboards}`。
    pub async fn list_dashboards(&self, base_id: &str) -> ApiResult {
        const T: &str = "get_base";
        let r = self.read(P_MAIN, T, json!({ "baseId": base_id })).await;
        if !r.ok {
            return r;
        }
        let body = response_object(r.data.as_ref().unwrap_or(&Value::Null));
        if !is_str(body.get("baseId"), base_id) {
            return fail(
                P_MAIN,
                T,
                DtError::api("get_base 返回的 baseId 与请求不一致"),
            );
        }
        let Some(Value::Array(list)) = body.get("dashboards") else {
            return fail(P_MAIN, T, DtError::api("get_base 缺少 dashboards 集合"));
        };
        let mut seen = std::collections::HashSet::new();
        for v in list {
            let id = str_of(Some(v), &["dashboardId"]);
            if !v.is_object() || id.is_empty() || !seen.insert(id) {
                return fail(
                    P_MAIN,
                    T,
                    DtError::api("dashboards 集合中有缺失或重复的 dashboardId"),
                );
            }
        }
        done(
            P_MAIN,
            T,
            json!({ "baseId": base_id, "count": list.len(), "dashboards": list }),
        )
    }

    /// 只读检查根布局几何、指定区域覆盖及声明设计差异（dws `aitable +dashboard-diagnose`）。
    ///
    /// 调用 `aitable/get_dashboard`，按 Base/Dashboard 身份与 schemaVersion 类型证据确定 12/48 列，
    /// 只检查根布局项（parentId 为空或 `root-responsive-layout`）的越界、重叠、已声明 minW/minH、
    /// 已核实类型最小尺寸；可选比较完整设计（`expected_layout`）与区域覆盖（`regions`）。
    /// 返回 `{baseId, dashboardId, totalColumns, geometryVerified, pageReadableVerified:false, issues,
    /// excludedChildItems, sizeIssues, sizeCheckedChartIds, designVerified?, designIssues?,
    /// regionCoverageVerified?, regions?}`。不修改布局。
    pub async fn diagnose_dashboard(&self, o: DashboardDiagnoseOptions) -> ApiResult {
        const T: &str = "get_dashboard";
        let (b, d) = (o.base_id.as_str(), o.dashboard_id.as_str());
        let r = self
            .read(P_MAIN, T, json!({ "baseId": b, "dashboardId": d }))
            .await;
        if !r.ok {
            return r;
        }
        let raw = r.data.unwrap_or(Value::Null);
        let columns = match resolve_root_columns(&raw, b, d, o.is_app_mode) {
            Ok(c) => c,
            Err(e) => {
                return fail(
                    P_MAIN,
                    T,
                    DtError::api(e).with_code("dashboard_protocol_evidence_invalid"),
                )
            }
        };
        let Some(all) = find_named_object_list(&raw, &["layout"]) else {
            return fail(
                P_MAIN,
                T,
                DtError::api("get_dashboard 未返回完整 layout，不能诊断"),
            );
        };
        let items: Vec<Obj> = all
            .iter()
            .filter(|it| {
                let p = match it.get("parentId") {
                    Some(Value::String(s)) => s.as_str(),
                    _ => "",
                };
                p.is_empty() || p == ROOT_PARENT
            })
            .cloned()
            .collect();
        let excluded = all.len() - items.len();
        let issues = diagnose_root_layout(&items, columns);
        let mut result = json!({
            "baseId": b, "dashboardId": d, "totalColumns": columns,
            "geometryVerified": issues.is_empty(), "pageReadableVerified": false, "issues": issues,
            "excludedChildItems": excluded,
        });
        let charts = find_named_object_list(
            &json!({ "charts": raw["data"].get("charts").cloned().unwrap_or(Value::Null) }),
            &["charts"],
        )
        .unwrap_or_default();
        let (size_issues, checked) = diagnose_chart_minimum_sizes(&items, &charts, columns);
        result["sizeIssues"] = json!(size_issues);
        result["sizeCheckedChartIds"] = json!(checked);
        if let Some(raw_expected) = &o.expected_layout {
            let bad = || verr("expected-layout 必须为最多 500 项的完整设计数组");
            let expected = match serde_json::from_str::<Value>(raw_expected) {
                Ok(Value::Array(a)) if a.len() <= 500 => {
                    let mut out = Vec::with_capacity(a.len());
                    for it in a {
                        match it {
                            Value::Object(m) => out.push(m),
                            Value::Null => out.push(Obj::new()),
                            _ => return fail(P_MAIN, T, bad()),
                        }
                    }
                    out
                }
                _ => return fail(P_MAIN, T, bad()),
            };
            match compare_root_layout(&items, &expected, columns) {
                Ok(diff) => {
                    result["designVerified"] = json!(diff.is_empty());
                    result["designIssues"] = json!(diff);
                }
                Err(e) => return fail(P_MAIN, T, verr(e)),
            }
        }
        if let Some(raw_regions) = &o.regions {
            let input: Vec<Value> = match serde_json::from_str::<Value>(raw_regions) {
                Ok(Value::Array(a)) if !a.is_empty() && a.len() <= 20 => a,
                _ => return fail(P_MAIN, T, verr("regions 必须为 1～20 项区域数组")),
            };
            for region in &input {
                let m = match region {
                    Value::Object(m) => m.clone(),
                    Value::Null => Obj::new(),
                    _ => return fail(P_MAIN, T, verr("regions 必须为 1～20 项区域数组")),
                };
                if let Err(e) = validate_root_layout(&m, columns) {
                    return fail(P_MAIN, T, verr(e));
                }
            }
            let regions: Vec<LayoutRegion> = match serde_json::from_str(raw_regions) {
                Ok(r) => r,
                Err(_) => return fail(P_MAIN, T, verr("regions 字段类型无效")),
            };
            match check_layout_regions(&items, &regions, columns) {
                Ok(cov) => {
                    let covered = cov.iter().all(|c| c["covered"] == json!(true));
                    result["regionCoverageVerified"] = json!(covered);
                    result["regions"] = json!(cov);
                }
                Err(e) => return fail(P_MAIN, T, verr(e)),
            }
        }
        done(P_MAIN, T, result)
    }

    /// 读取真实布局，预览服务端按行重排的逐卡位置和尺寸变化（dws `aitable +dashboard-preview` /
    /// `aitable dashboard preview`）。
    ///
    /// 调用 `aitable-helper/preview_dashboard_layout {baseId, dashboardId, isAppMode}`；要求返回目标一致、
    /// `preview=true`、非空 `layoutFingerprint`，并含对象数组 `beforeLayout` 与 `layout`。返回响应 data。
    /// 只读，不写入；预览不能证明页面可读或原子 CAS。
    pub async fn preview_dashboard(
        &self,
        base_id: &str,
        dashboard_id: &str,
        is_app_mode: bool,
    ) -> ApiResult {
        const T: &str = "preview_dashboard_layout";
        let r = self
            .read(
                P_HELPER,
                T,
                json!({ "baseId": base_id, "dashboardId": dashboard_id, "isAppMode": is_app_mode }),
            )
            .await;
        if !r.ok {
            return r;
        }
        let body = response_object(r.data.as_ref().unwrap_or(&Value::Null));
        if !is_str(body.get("baseId"), base_id)
            || !is_str(body.get("dashboardId"), dashboard_id)
            || body.get("preview") != Some(&Value::Bool(true))
            || str_val(&body, &["layoutFingerprint"]).is_empty()
        {
            return fail(
                P_HELPER,
                T,
                DtError::api("预览缺少真实 source 证据或目标不匹配"),
            );
        }
        let bv = Value::Object(body);
        if find_named_object_list(&bv, &["beforeLayout"]).is_none() {
            return fail(P_HELPER, T, DtError::api("预览缺少逐卡 beforeLayout"));
        }
        if find_named_object_list(&bv, &["layout"]).is_none() {
            return fail(P_HELPER, T, DtError::api("预览缺少计算后的 layout"));
        }
        done(P_HELPER, T, bv)
    }

    /// 创建仪表盘并独立核对新 ID 与名称（dws `aitable +dashboard-create`）。
    ///
    /// `config`（可选）解析为对象，`name` 写入 `config.name`；拒绝只读 metadata。调用
    /// `aitable/create_dashboard {baseId, config}`，取回执中的 dashboardId 后 `get_dashboard` 读回，核对 ID、
    /// 名称（dashboardName / name）以及 config 其它声明键。返回 `aitable.composite.v1` 回执；
    /// dry_run 时只返回计划。
    pub async fn create_dashboard(&self, o: DashboardCreateOptions) -> ApiResult {
        const T: &str = "create_dashboard";
        let mut cfg = match &o.config {
            Some(c) => match parse_obj("config", c) {
                Ok(m) => m,
                Err(e) => return fail(P_MAIN, T, e),
            },
            None => Obj::new(),
        };
        cfg.insert("name".into(), json!(o.name));
        if o.name.is_empty() {
            return fail(P_MAIN, T, verr("--name 不能为空"));
        }
        if let Err(e) = check_metadata("config", &cfg) {
            return fail(P_MAIN, T, e);
        }
        let args = json!({ "baseId": o.base_id, "config": cfg });
        let mut c = Composite::new(T);
        c.resolved.insert("baseId".into(), json!(o.base_id));
        c.plan_step(T, T, &args);
        if self.options().dry_run {
            return c.planned(P_MAIN, T, args);
        }
        let w = self
            .write(
                WriteMeta::new("创建仪表盘")
                    .to(json!({ "baseId": o.base_id }))
                    .input(&o.name),
                P_MAIN,
                T,
                Ok(args.clone()),
            )
            .await;
        let raw = w.data.clone().unwrap_or(Value::Null);
        let id = find_string_by_keys(&raw, &["dashboardId"]);
        if !id.is_empty() {
            c.resolved.insert("dashboardId".into(), json!(id));
            c.known_effects
                .push(json!({ "tool": T, "dashboardId": id }));
        }
        if !w.ok {
            return c.error(P_MAIN, T, err_text(&w));
        }
        if id.is_empty() {
            return c.error(P_MAIN, T, "创建回执缺少 dashboardId");
        }
        let rd = self
            .read(
                P_MAIN,
                "get_dashboard",
                json!({ "baseId": o.base_id, "dashboardId": id }),
            )
            .await;
        if !rd.ok {
            return c.error(P_MAIN, T, err_text(&rd));
        }
        let mut body = response_object(rd.data.as_ref().unwrap_or(&Value::Null));
        if str_val(&body, &["dashboardId"]) != id {
            return c.error(P_MAIN, T, "创建后读回的 ID 不一致");
        }
        if str_val(&body, &["dashboardName", "name"]) != o.name {
            return c.error(P_MAIN, T, "创建后读回的仪表盘名称不一致");
        }
        for (k, v) in &cfg {
            if k == "name" {
                continue;
            }
            if !declared_matches(body.get(k).unwrap_or(&Value::Null), v) {
                return c.error(P_MAIN, T, format!("创建后读回的仪表盘 {k} 不一致"));
            }
        }
        preserve_navigation(&mut body, &response_object(&raw));
        c.completed_count = 1;
        c.result = Some(body);
        c.verification = Some(json!({ "status": "verified", "dashboardId": id }));
        c.success(P_MAIN, T)
    }

    /// 创建仪表盘，不读回核对（dws 原子命令 `aitable dashboard create`）。
    ///
    /// `config` 非空时解析为对象，`name` 非空时写入 `config.name`；两者都为空时报错；拒绝只读 metadata。
    /// 调用 `aitable/create_dashboard {baseId, config}`，原样返回回执。
    pub async fn create_dashboard_raw(&self, o: DashboardCreateRawOptions) -> ApiResult {
        let args = (|| {
            let mut cfg = match o.config.as_deref().filter(|c| !c.is_empty()) {
                Some(c) => parse_obj_strict("config", c, false)?,
                None => Obj::new(),
            };
            if let Some(n) = o.name.as_deref().filter(|n| !n.is_empty()) {
                cfg.insert("name".into(), json!(n));
            }
            if cfg.is_empty() {
                return Err(verr("必须指定 --config 或 --name"));
            }
            check_metadata("config", &cfg)?;
            Ok(json!({ "baseId": o.base_id, "config": cfg }))
        })();
        self.write(
            WriteMeta::new("创建仪表盘").to(json!({ "baseId": o.base_id })),
            P_MAIN,
            "create_dashboard",
            args,
        )
        .await
    }
}
