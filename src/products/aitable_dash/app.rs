//! 应用模式（App / Page / Widget）：dws `+app-*` 快捷命令（写后独立核对）与 `aitable app ...` 原子命令。
use serde_json::{json, Value};

use super::common::*;
use super::protocol::{validate_root_layout, GRID_V2};
use crate::bot::{ApiResult, WriteMeta};
use crate::dingtalk::{DtError, DtResult};
use crate::products::oa::common::{done, fail, post_write, verr};

/// `+app-block-create` 参数。
#[derive(Debug, Clone, Default)]
pub struct AppBlockCreateOptions {
    /// 所属 Base ID（必填；不是 Lark app-token）。
    pub base_id: String,
    /// 应用模式 Page ID（必填）。
    pub page_id: String,
    /// 组件名称（可选；提供时不能为空）。
    pub name: Option<String>,
    /// 含 chartType 的完整 Widget 配置 JSON 对象字符串（必填）。
    pub config: String,
    /// 48 列根布局 JSON（x/y/w/h，必填）。
    pub layout: String,
}

/// `+app-block-update` 参数（name / config / layout 至少一项）。
#[derive(Debug, Clone, Default)]
pub struct AppBlockUpdateOptions {
    /// 所属 Base ID（必填）。
    pub base_id: String,
    /// 应用模式 Page ID（必填）。
    pub page_id: String,
    /// Widget ID（必填）。
    pub widget_id: String,
    /// 新名称。
    pub name: Option<String>,
    /// 完整 Widget 配置 JSON（含 chartType），省略保留。
    pub config: Option<String>,
    /// 完整 48 列根布局 JSON，省略保留。
    pub layout: Option<String>,
}

/// 原子命令 `app update` 参数（除 base_id 外至少一项）。
#[derive(Debug, Clone, Default)]
pub struct AppUpdateOptions {
    /// 所属 Base ID（必填）。
    pub base_id: String,
    /// 新的 App 名称。
    pub name: Option<String>,
    /// App 外观模式（按 MCP 枚举原样传递）。
    pub appearance: Option<String>,
    /// 新的 App 图标 JSON 对象字符串，整体替换且 type 必填。
    pub icon: Option<String>,
    /// 导航主题类型。
    pub nav_theme_type: Option<String>,
    /// 导航布局（按 MCP 枚举原样传递）。
    pub navigation_layout: Option<String>,
    /// 主题类型。
    pub theme_type: Option<String>,
}

/// 原子命令 `app page create` 参数。
#[derive(Debug, Clone, Default)]
pub struct AppPageCreateRawOptions {
    /// 所属 Base ID（必填）。
    pub base_id: String,
    /// 页面名称（必填）。
    pub name: String,
    /// 插入到此页面之前；省略或空值表示追加到末尾。
    pub before_page_id: Option<String>,
    /// 页面图标 JSON 对象字符串（type 必填）。
    pub icon: Option<String>,
    /// 页面背景 JSON 对象字符串（type 必填）。
    pub background: Option<String>,
}

/// 原子命令 `app page update` 参数（name / background / icon / hidden_menu 至少一项）。
#[derive(Debug, Clone, Default)]
pub struct AppPageUpdateRawOptions {
    /// 所属 Base ID（必填）。
    pub base_id: String,
    /// 应用页面 ID（必填）。
    pub page_id: String,
    /// 新的页面名称。
    pub name: Option<String>,
    /// 页面背景 JSON 对象字符串，整体替换且 type 必填。
    pub background: Option<String>,
    /// 页面图标 JSON 对象字符串，整体替换且 type 必填。
    pub icon: Option<String>,
    /// 是否在导航菜单中隐藏；Some(false) 会明确发送。
    pub hidden_menu: Option<bool>,
}

/// 原子命令 `app widget create` 参数（非根 parentId 使用容器自己的坐标系，不做 48 列校验）。
#[derive(Debug, Clone, Default)]
pub struct AppWidgetCreateOptions {
    /// 所属 Base ID（必填）。
    pub base_id: String,
    /// 应用页面 ID（必填）。
    pub page_id: String,
    /// Widget 名称；省略时使用服务端默认名称。
    pub name: Option<String>,
    /// Widget 完整配置 JSON 对象字符串（chartType 必填）。
    pub config: String,
    /// Widget 布局 JSON 对象字符串（x/y/w/h 必填，parentId 可选）。
    pub layout: String,
}

/// 原子命令 `app widget update` 参数（name / config / layout 至少一项）。
#[derive(Debug, Clone, Default)]
pub struct AppWidgetUpdateOptions {
    /// 所属 Base ID（必填）。
    pub base_id: String,
    /// 应用页面 ID（必填）。
    pub page_id: String,
    /// Widget ID（必填）。
    pub widget_id: String,
    /// 新的 Widget 名称。
    pub name: Option<String>,
    /// 新的完整配置 JSON（整体替换，chartType 必填）。
    pub config: Option<String>,
    /// 新的布局 JSON（x/y/w/h 必填）。
    pub layout: Option<String>,
}

/// dws `parityAppOperation`。
struct Op {
    command: &'static str,
    tool: &'static str,
    description: &'static str,
    id_key: &'static str,
    read_tool: Option<&'static str>,
    collection: Option<&'static str>,
    write: bool,
    create: bool,
}

const APP_GET: Op = Op {
    command: "+app-get",
    tool: "get_app",
    description: "获取 Base 唯一应用模式 App；不存在时可能初始化默认 App",
    id_key: "",
    read_tool: None,
    collection: None,
    write: true,
    create: false,
};
const PAGE_LIST: Op = Op {
    command: "+app-page-list",
    tool: "list_app_pages",
    description: "列出 Base 应用页面；不存在时可能初始化默认 App",
    id_key: "pageId",
    read_tool: None,
    collection: Some("pages"),
    write: true,
    create: false,
};
const PAGE_GET: Op = Op {
    command: "+app-page-get",
    tool: "get_app_page",
    description: "读取准确应用页面及组件摘要",
    id_key: "pageId",
    read_tool: None,
    collection: None,
    write: false,
    create: false,
};
const PAGE_CREATE: Op = Op {
    command: "+app-page-create",
    tool: "create_app_page",
    description: "新建应用仪表盘页面并按返回 ID 读回名称",
    id_key: "pageId",
    read_tool: Some("get_app_page"),
    collection: None,
    write: true,
    create: true,
};
const PAGE_UPDATE: Op = Op {
    command: "+app-page-update",
    tool: "update_app_page",
    description: "重命名应用页面并按准确 ID 读回",
    id_key: "pageId",
    read_tool: Some("get_app_page"),
    collection: None,
    write: true,
    create: false,
};
const PAGE_DELETE: Op = Op {
    command: "+app-page-delete",
    tool: "delete_app_page",
    description: "删除应用页面并核对完整页面目录中已不存在",
    id_key: "deletedPageId",
    read_tool: None,
    collection: None,
    write: true,
    create: false,
};
const BLOCK_DELETE: Op = Op {
    command: "+app-block-delete",
    tool: "delete_app_widget",
    description: "删除应用 Widget 并核对其所属页面列表",
    id_key: "deletedWidgetId",
    read_tool: None,
    collection: None,
    write: true,
    create: false,
};
const BLOCK_LIST: Op = Op {
    command: "+app-block-list",
    tool: "list_page_widgets",
    description: "列出准确应用页面中的全部 Widget",
    id_key: "widgetId",
    read_tool: None,
    collection: Some("widgets"),
    write: false,
    create: false,
};
const BLOCK_GET: Op = Op {
    command: "+app-block-get",
    tool: "get_app_widget",
    description: "读取准确应用 Widget 配置与布局",
    id_key: "widgetId",
    read_tool: None,
    collection: None,
    write: false,
    create: false,
};
const BLOCK_CREATE: Op = Op {
    command: "+app-block-create",
    tool: "create_app_widget",
    description: "创建应用 Widget 并独立核对配置和 48 列布局",
    id_key: "widgetId",
    read_tool: Some("get_app_widget"),
    collection: None,
    write: true,
    create: true,
};
const BLOCK_UPDATE: Op = Op {
    command: "+app-block-update",
    tool: "update_app_widget",
    description: "更新应用 Widget 并独立核对名称、配置或布局",
    id_key: "widgetId",
    read_tool: Some("get_app_widget"),
    collection: None,
    write: true,
    create: false,
};

fn non_empty(flag: &str, v: &str) -> DtResult<Value> {
    if v.is_empty() {
        Err(verr(format!("--{flag} 不能为空")))
    } else {
        Ok(json!(v))
    }
}

/// 快捷命令的 config：JSON 对象、无只读 metadata、chartType 必填。
fn block_config(v: &str) -> DtResult<Value> {
    let m = parse_obj("config", v)?;
    check_metadata("config", &m)?;
    if str_val(&m, &["chartType"]).is_empty() {
        return Err(verr("config.chartType 必填"));
    }
    Ok(Value::Object(m))
}

/// 快捷命令的 layout：JSON 对象、无只读 metadata、48 列根布局。
fn block_layout(v: &str) -> DtResult<Value> {
    let m = parse_obj("layout", v)?;
    check_metadata("layout", &m)?;
    validate_root_layout(&m, GRID_V2).map_err(verr)?;
    Ok(Value::Object(m))
}

fn trimmed(v: &Option<String>) -> Option<String> {
    v.as_ref()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn required_trim(flag: &str, v: &str) -> DtResult<String> {
    let t = v.trim();
    if t.is_empty() {
        Err(verr(format!("--{flag} 不能为空")))
    } else {
        Ok(t.to_string())
    }
}

/// dws `parseAitableObjectFlag`：单个 JSON 对象，不能是 null。
fn leaf_obj(flag: &str, raw: &str) -> DtResult<Obj> {
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(Value::Null) => Err(verr(format!("--{flag} 必须是 JSON 对象，不能是 null"))),
        Ok(other) => Err(verr(format!(
            "--{flag} 必须是 JSON 对象: 收到 {}",
            go_type(&other)
        ))),
        Err(e) => Err(verr(format!("--{flag} 必须是 JSON 对象: {e}"))),
    }
}

fn require_app_string(v: &Obj, field: &str, flag: &str) -> DtResult<()> {
    match v.get(field) {
        None => Err(verr(format!("{flag}.{field} 为必填字符串字段"))),
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(()),
        Some(_) => Err(verr(format!("{flag}.{field} 必须是非空字符串"))),
    }
}

/// dws `validateAitableAppTypedObject`（icon / background）。
fn typed_obj(flag: &str, raw: &Option<String>) -> DtResult<Option<Value>> {
    let Some(raw) = trimmed(raw) else {
        return Ok(None);
    };
    let m = leaf_obj(flag, &raw)?;
    require_app_string(&m, "type", &format!("--{flag}"))?;
    for f in ["id", "url", "image", "value"] {
        if let Some(v) = m.get(f) {
            if !v.is_string() {
                return Err(verr(format!("--{flag}.{f} 必须是字符串")));
            }
        }
    }
    Ok(Some(Value::Object(m)))
}

/// dws `validateAitableAppWidgetConfig`。
fn widget_config(raw: &str) -> DtResult<Value> {
    let m = leaf_obj("config", raw)?;
    require_app_string(&m, "chartType", "--config")?;
    Ok(Value::Object(m))
}

/// dws `validateAitableAppWidgetLayout`。
fn widget_layout(raw: &str) -> DtResult<Value> {
    let m = leaf_obj("layout", raw)?;
    for f in ["x", "y", "w", "h"] {
        match m.get(f) {
            None => return Err(verr(format!("--layout.{f} 为必填数字字段"))),
            Some(Value::Number(_)) => {}
            Some(_) => return Err(verr(format!("--layout.{f} 必须是数字"))),
        }
    }
    if let Some(p) = m.get("parentId") {
        if !p.is_string() {
            return Err(verr("--layout.parentId 必须是字符串"));
        }
    }
    Ok(Value::Object(m))
}

/// dws `callAitableAppResult`：响应必须含 data 对象，返回 data。
fn app_data(tool: &str, raw: &Value) -> DtResult<Value> {
    let Some(env) = raw.as_object() else {
        return Err(DtError::api(format!("aitable/{tool} 返回值不是 JSON 对象")));
    };
    match env.get("data") {
        Some(Value::Object(d)) => Ok(Value::Object(d.clone())),
        Some(_) => Err(DtError::api(format!(
            "aitable/{tool} 返回值 data 不是 JSON 对象"
        ))),
        None => Err(DtError::api(format!("aitable/{tool} 返回值缺少 data"))),
    }
}

fn readonly_violation() -> DtError {
    DtError::api("App 只读响应不符合协议，未自动重试").with_code("app_readonly_contract_violation")
}

/// dws `validateAitableAppReadonlyResult`。
fn validate_readonly(tool: &str, data: &Obj) -> Result<(), Box<(DtError, Option<Value>)>> {
    let raw_pages = if tool == "get_app" {
        let created = data.get("created").and_then(Value::as_bool);
        let id = str_of(data.get("app"), &["appId"]);
        if created == Some(true) {
            let mut details = json!({ "observed_initialization": true });
            if !id.trim().is_empty() {
                details["app_id"] = json!(id);
            }
            return Err(Box::new((
                DtError::api(
                    "autoCreate=false 请求却观测到 App 初始化；停止并保留回执，禁止自动重放",
                )
                .with_code("app_readonly_initialization_observed"),
                Some(details),
            )));
        }
        if created.is_none() || id.trim().is_empty() {
            return Err(Box::new((readonly_violation(), None)));
        }
        data.get("app").and_then(|a| a.get("pages"))
    } else {
        data.get("pages")
    };
    let Some(Value::Array(pages)) = raw_pages else {
        return Err(Box::new((readonly_violation(), None)));
    };
    if pages.len() > 100 {
        return Err(Box::new((readonly_violation(), None)));
    }
    let mut ids = std::collections::HashSet::new();
    for p in pages {
        let id = str_of(Some(p), &["pageId"]);
        if id.trim().is_empty() || !ids.insert(id) {
            return Err(Box::new((readonly_violation(), None)));
        }
        if tool == "list_app_pages" {
            let named = matches!(p.get("pageName"), Some(Value::String(s)) if !s.trim().is_empty());
            if !is_str(p.get("type"), "page") || !named {
                return Err(Box::new((readonly_violation(), None)));
            }
        }
    }
    if tool == "list_app_pages" {
        let total = data.get("total").and_then(Value::as_f64);
        if total != Some(pages.len() as f64) {
            return Err(Box::new((readonly_violation(), None)));
        }
    }
    Ok(())
}

impl crate::products::AitableApi<'_> {
    /// dws `executeParityApp`：执行一个应用模式快捷命令并按协议独立核对。
    async fn aitable_dash_app(
        &self,
        op: &Op,
        args: DtResult<Obj>,
        id_flag_value: &str,
    ) -> ApiResult {
        let args = match args {
            Ok(a) => a,
            Err(e) => return fail(P_MAIN, op.tool, e),
        };
        let operation = op.command[1..].replace('-', "_");
        let mut c = Composite::new(&operation);
        c.resolved.insert("baseId".into(), args["baseId"].clone());
        for k in ["pageId", "widgetId"] {
            if let Some(v) = args.get(k) {
                c.resolved.insert(k.into(), v.clone());
            }
        }
        let args_v = Value::Object(args.clone());
        c.plan_step(op.description, op.tool, &args_v);
        if self.options().dry_run {
            return c.planned(P_MAIN, op.tool, args_v);
        }
        if op.command == "+app-block-delete" {
            let r = self
                .read(
                    P_MAIN,
                    "get_app_widget",
                    json!({ "baseId": args["baseId"], "pageId": args["pageId"], "widgetId": args["widgetId"] }),
                )
                .await;
            if !r.ok {
                return r;
            }
            let b = response_object(r.data.as_ref().unwrap_or(&Value::Null));
            if b.get("widgetId") != args.get("widgetId") || b.get("pageId") != args.get("pageId") {
                return fail(
                    P_MAIN,
                    "get_app_widget",
                    DtError::api("删除前核对 Widget 身份不一致（widgetId / pageId）"),
                );
            }
        }
        let r = if op.write {
            self.write(
                WriteMeta::new(op.description).to(Value::Object(c.resolved.clone())),
                P_MAIN,
                op.tool,
                Ok(args_v.clone()),
            )
            .await
        } else {
            self.read(P_MAIN, op.tool, args_v.clone()).await
        };
        let mut body = response_object(r.data.as_ref().unwrap_or(&Value::Null));
        if op.write && !op.id_key.is_empty() {
            let id = str_val(&body, &[op.id_key]);
            if !id.is_empty() {
                c.resolved.insert(op.id_key.into(), json!(id));
                c.known_effects
                    .push(json!({ "tool": op.tool, "returnedId": id, "status": "receipt_only" }));
            }
        }
        if !r.ok {
            return c.error(P_MAIN, op.tool, err_text(&r));
        }
        if op.command == "+app-get" {
            let app = body.get("app").and_then(Value::as_object);
            let created = body.get("created").and_then(Value::as_bool);
            let id = app.map(|a| str_val(a, &["appId"])).unwrap_or_default();
            let (Some(_), Some(created)) = (app, created) else {
                return c.error(P_MAIN, op.tool, "get_app 缺少 created / app.appId");
            };
            if id.is_empty() {
                return c.error(P_MAIN, op.tool, "get_app 缺少 created / app.appId");
            }
            c.resolved.insert("appId".into(), json!(id));
            if created {
                c.known_effects
                    .push(json!({ "appId": id, "created": true }));
                let again = self.read(P_MAIN, "get_app", args_v.clone()).await;
                if !again.ok {
                    return c.error(P_MAIN, op.tool, err_text(&again));
                }
                let a = response_object(again.data.as_ref().unwrap_or(&Value::Null));
                if str_of(a.get("app"), &["appId"]) != id
                    || a.get("created") != Some(&Value::Bool(false))
                {
                    return c.error(P_MAIN, op.tool, "新建的 App 无法独立核实");
                }
            }
        } else if let Some(coll) = op.collection {
            let Some(Value::Array(list)) = body.get(coll) else {
                return c.error(P_MAIN, op.tool, format!("响应缺少 {coll} 集合"));
            };
            let mut seen = std::collections::HashSet::new();
            for it in list {
                let id = str_of(Some(it), &[op.id_key]);
                if !it.is_object() || id.is_empty() || !seen.insert(id) {
                    return c.error(P_MAIN, op.tool, "集合中有缺失或重复的 ID");
                }
            }
            if coll == "widgets" && body.get("pageId") != args.get("pageId") {
                return c.error(P_MAIN, op.tool, "Widget 集合所属页面不一致");
            }
        } else {
            let id = str_val(&body, &[op.id_key]);
            if id.is_empty() || (!op.create && id != id_flag_value) {
                return c.error(P_MAIN, op.tool, "响应对象 ID 不一致");
            }
            if op.command == "+app-page-delete" || op.command == "+app-block-delete" {
                let (tool, key, item_key) = if op.command == "+app-block-delete" {
                    ("list_page_widgets", "widgets", "widgetId")
                } else {
                    ("list_app_pages", "pages", "pageId")
                };
                let mut params = json!({ "baseId": args["baseId"] });
                if op.command == "+app-block-delete" {
                    params["pageId"] = args["pageId"].clone();
                }
                let lr = self.read(P_MAIN, tool, params).await;
                if !lr.ok {
                    return c.error(P_MAIN, op.tool, err_text(&lr));
                }
                let lb = response_object(lr.data.as_ref().unwrap_or(&Value::Null));
                let Some(Value::Array(list)) = lb.get(key) else {
                    return c.error(P_MAIN, op.tool, "删除核对缺少集合");
                };
                for it in list {
                    let iid = str_of(Some(it), &[item_key]);
                    if !it.is_object() || iid.is_empty() {
                        return c.error(P_MAIN, op.tool, "删除核对的集合项缺少 ID");
                    }
                    if iid == id {
                        return c.error(P_MAIN, op.tool, "已删除的对象仍然存在");
                    }
                }
            }
            if let Some(read_tool) = op.read_tool {
                let mut read_args = json!({ "baseId": args["baseId"] });
                read_args[op.id_key] = json!(id);
                if let Some(p) = args.get("pageId") {
                    read_args["pageId"] = p.clone();
                }
                let again = self.read(P_MAIN, read_tool, read_args).await;
                let mut actual = response_object(again.data.as_ref().unwrap_or(&Value::Null));
                if !again.ok {
                    return c.error(P_MAIN, op.tool, err_text(&again));
                }
                if str_val(&actual, &[op.id_key]) != id {
                    return c.error(P_MAIN, op.tool, "写后读回 ID 不一致");
                }
                for key in ["name", "config", "layout"] {
                    let Some(expected) = args.get(key) else {
                        continue;
                    };
                    if key == "name" {
                        let read_key = if op.id_key == "widgetId" {
                            "widgetName"
                        } else {
                            "pageName"
                        };
                        if actual.get(read_key) != Some(expected) {
                            return c.error(P_MAIN, op.tool, "读回名称不一致");
                        }
                    } else {
                        let want = expected.as_object().cloned().unwrap_or_default();
                        match actual.get(key) {
                            Some(Value::Object(got)) if map_contains(got, &want) => {}
                            _ => return c.error(P_MAIN, op.tool, format!("读回 {key} 不一致")),
                        }
                    }
                }
                preserve_navigation(&mut actual, &body);
                body = actual;
            }
            if op.id_key == "widgetId" && body.get("pageId") != args.get("pageId") {
                return c.error(P_MAIN, op.tool, "Widget 属于其它页面");
            }
        }
        c.completed_count = 1;
        c.verification = Some(json!({ "status": "verified" }));
        c.result = Some(body);
        c.success(P_MAIN, op.tool)
    }

    /// 获取 Base 唯一应用模式 App（dws `aitable +app-get` / `aitable app get`）。
    ///
    /// 调用 `aitable/get_app {baseId}`。**不存在 App 时会初始化默认 App**（按写操作处理，受 dry_run 控制）；
    /// 要求回执有 created 与 app.appId，created=true 时再读一次确认 created=false 且 appId 一致。
    /// 返回 `aitable.composite.v1` 回执（result 为 App 数据）。只查看请用 [`Self::inspect_app`]。
    pub async fn get_app(&self, base_id: &str) -> ApiResult {
        let mut a = Obj::new();
        a.insert("baseId".into(), json!(base_id));
        self.aitable_dash_app(&APP_GET, Ok(a), "").await
    }

    /// 列出 Base 应用页面（dws `aitable +app-page-list` / `aitable app page list`）。
    ///
    /// 调用 `aitable/list_app_pages {baseId}`。**不存在 App 时会初始化默认 App**（按写操作处理）；
    /// 要求 pages 是数组且每项 pageId 唯一。只查看请用 [`Self::list_app_pages_readonly`]。
    pub async fn list_app_pages(&self, base_id: &str) -> ApiResult {
        let mut a = Obj::new();
        a.insert("baseId".into(), json!(base_id));
        self.aitable_dash_app(&PAGE_LIST, Ok(a), "").await
    }

    /// 读取准确应用页面及组件摘要（dws `aitable +app-page-get` / `aitable app page get`）。
    ///
    /// 调用 `aitable/get_app_page {baseId, pageId}`，核对返回 pageId 一致。
    pub async fn get_app_page(&self, base_id: &str, page_id: &str) -> ApiResult {
        let args = (|| {
            let mut a = Obj::new();
            a.insert("baseId".into(), json!(base_id));
            a.insert("pageId".into(), non_empty("page-id", page_id)?);
            Ok(a)
        })();
        self.aitable_dash_app(&PAGE_GET, args, page_id).await
    }

    /// 新建应用仪表盘页面并按返回 ID 读回名称（dws `aitable +app-page-create`）。
    ///
    /// 调用 `aitable/create_app_page {baseId, name}`，再 `get_app_page` 读回核对 pageName。
    pub async fn create_app_page(&self, base_id: &str, name: &str) -> ApiResult {
        let args = (|| {
            let mut a = Obj::new();
            a.insert("baseId".into(), json!(base_id));
            a.insert("name".into(), non_empty("name", name)?);
            Ok(a)
        })();
        self.aitable_dash_app(&PAGE_CREATE, args, "").await
    }

    /// 重命名应用页面并按准确 ID 读回（dws `aitable +app-page-update`）。
    ///
    /// 调用 `aitable/update_app_page {baseId, pageId, name}`，再 `get_app_page` 读回核对 pageName。
    pub async fn update_app_page(
        &self,
        base_id: &str,
        page_id: &str,
        name: &str,
    ) -> ApiResult {
        let args = (|| {
            let mut a = Obj::new();
            a.insert("baseId".into(), json!(base_id));
            a.insert("pageId".into(), non_empty("page-id", page_id)?);
            a.insert("name".into(), non_empty("name", name)?);
            Ok(a)
        })();
        self.aitable_dash_app(&PAGE_UPDATE, args, page_id).await
    }

    /// 删除应用页面并核对完整页面目录中已不存在（dws `aitable +app-page-delete` / `aitable app page delete`）。
    ///
    /// 调用 `aitable/delete_app_page {baseId, pageId}`（级联删除其全部 Widget，不可逆），要求回执 deletedPageId
    /// 一致，再 `list_app_pages` 核对已不存在。
    pub async fn delete_app_page(&self, base_id: &str, page_id: &str) -> ApiResult {
        let args = (|| {
            let mut a = Obj::new();
            a.insert("baseId".into(), json!(base_id));
            a.insert("pageId".into(), non_empty("page-id", page_id)?);
            Ok(a)
        })();
        self.aitable_dash_app(&PAGE_DELETE, args, page_id).await
    }

    /// 删除应用 Widget 并核对其所属页面列表（dws `aitable +app-block-delete` / `aitable app widget delete`）。
    ///
    /// 先 `get_app_widget` 核对 widgetId / pageId，再调用 `aitable/delete_app_widget {baseId, pageId, widgetId}`，
    /// 要求回执 deletedWidgetId 一致，最后 `list_page_widgets` 核对已不存在。
    pub async fn delete_app_block(
        &self,
        base_id: &str,
        page_id: &str,
        widget_id: &str,
    ) -> ApiResult {
        let args = (|| {
            let mut a = Obj::new();
            a.insert("baseId".into(), json!(base_id));
            a.insert("pageId".into(), non_empty("page-id", page_id)?);
            a.insert("widgetId".into(), non_empty("widget-id", widget_id)?);
            Ok(a)
        })();
        self.aitable_dash_app(&BLOCK_DELETE, args, widget_id).await
    }

    /// 列出准确应用页面中的全部 Widget（dws `aitable +app-block-list` / `aitable app widget list`）。
    ///
    /// 调用 `aitable/list_page_widgets {baseId, pageId}`，要求 widgets 每项 widgetId 唯一且 pageId 一致。
    pub async fn list_app_blocks(&self, base_id: &str, page_id: &str) -> ApiResult {
        let args = (|| {
            let mut a = Obj::new();
            a.insert("baseId".into(), json!(base_id));
            a.insert("pageId".into(), non_empty("page-id", page_id)?);
            Ok(a)
        })();
        self.aitable_dash_app(&BLOCK_LIST, args, page_id).await
    }

    /// 读取准确应用 Widget 配置与布局（dws `aitable +app-block-get` / `aitable app widget get`）。
    ///
    /// 调用 `aitable/get_app_widget {baseId, pageId, widgetId}`，核对 widgetId 与 pageId。
    pub async fn get_app_block(
        &self,
        base_id: &str,
        page_id: &str,
        widget_id: &str,
    ) -> ApiResult {
        let args = (|| {
            let mut a = Obj::new();
            a.insert("baseId".into(), json!(base_id));
            a.insert("pageId".into(), non_empty("page-id", page_id)?);
            a.insert("widgetId".into(), non_empty("widget-id", widget_id)?);
            Ok(a)
        })();
        self.aitable_dash_app(&BLOCK_GET, args, widget_id).await
    }

    /// 创建应用 Widget 并独立核对配置和 48 列布局（dws `aitable +app-block-create`）。
    ///
    /// config 含 chartType、无只读 metadata；layout 按 48 列根布局校验。调用
    /// `aitable/create_app_widget {baseId, pageId, name?, config, layout}`，再 `get_app_widget` 读回核对
    /// widgetName / config / layout 与所属页面。
    pub async fn create_app_block(&self, o: AppBlockCreateOptions) -> ApiResult {
        let args = (|| {
            let mut a = Obj::new();
            a.insert("baseId".into(), json!(o.base_id));
            a.insert("pageId".into(), non_empty("page-id", &o.page_id)?);
            if let Some(n) = &o.name {
                a.insert("name".into(), non_empty("name", n)?);
            }
            a.insert("config".into(), block_config(&o.config)?);
            a.insert("layout".into(), block_layout(&o.layout)?);
            Ok(a)
        })();
        self.aitable_dash_app(&BLOCK_CREATE, args, "").await
    }

    /// 更新应用 Widget 并独立核对名称、配置或布局（dws `aitable +app-block-update`）。
    ///
    /// name / config / layout 至少一项；config 含 chartType，layout 按 48 列根布局校验。调用
    /// `aitable/update_app_widget {baseId, pageId, widgetId, ...}`，再 `get_app_widget` 读回核对。
    pub async fn update_app_block(&self, o: AppBlockUpdateOptions) -> ApiResult {
        let args = (|| {
            let mut a = Obj::new();
            a.insert("baseId".into(), json!(o.base_id));
            a.insert("pageId".into(), non_empty("page-id", &o.page_id)?);
            a.insert("widgetId".into(), non_empty("widget-id", &o.widget_id)?);
            if let Some(n) = &o.name {
                a.insert("name".into(), non_empty("name", n)?);
            }
            if let Some(cfg) = &o.config {
                a.insert("config".into(), block_config(cfg)?);
            }
            if let Some(l) = &o.layout {
                a.insert("layout".into(), block_layout(l)?);
            }
            if a.len() == 3 {
                return Err(verr("必须提供 name/config/layout 至少一项"));
            }
            Ok(a)
        })();
        let wid = o.widget_id.clone();
        self.aitable_dash_app(&BLOCK_UPDATE, args, &wid).await
    }

    /// 原子命令的写调用：受 dry_run 控制，成功后取响应 data 对象（dws `callAitableAppResult`）。
    async fn aitable_dash_app_leaf_write(
        &self,
        label: &str,
        tool: &'static str,
        args: DtResult<Value>,
    ) -> ApiResult {
        let to = args
            .as_ref()
            .ok()
            .map(|a| json!({ "baseId": a.get("baseId"), "pageId": a.get("pageId"), "widgetId": a.get("widgetId") }))
            .unwrap_or(Value::Null);
        let r = self
            .write(WriteMeta::new(label).to(to), P_MAIN, tool, args)
            .await;
        post_write(r, |raw| app_data(tool, raw))
    }

    /// 更新应用外观配置（dws 原子命令 `aitable app update`）。
    ///
    /// name / appearance / icon / nav_theme_type / navigation_layout / theme_type 至少一项（去空白，空值不下发）；
    /// icon 为完整 JSON 对象且 type 必填。调用 `aitable/update_app`（无 App 时服务端先初始化），返回 data。
    pub async fn update_app(&self, o: AppUpdateOptions) -> ApiResult {
        let args = (|| {
            if o.name.is_none()
                && o.appearance.is_none()
                && o.icon.is_none()
                && o.nav_theme_type.is_none()
                && o.navigation_layout.is_none()
                && o.theme_type.is_none()
            {
                return Err(verr(
                    "--name、--appearance、--icon、--nav-theme-type、--navigation-layout、--theme-type 至少提供一个",
                ));
            }
            let mut a = json!({ "baseId": required_trim("base-id", &o.base_id)? });
            if let Some(v) = trimmed(&o.name) {
                a["name"] = json!(v);
            }
            if let Some(v) = trimmed(&o.appearance) {
                a["appearance"] = json!(v);
            }
            if let Some(v) = typed_obj("icon", &o.icon)? {
                a["icon"] = v;
            }
            if let Some(v) = trimmed(&o.nav_theme_type) {
                a["navThemeType"] = json!(v);
            }
            if let Some(v) = trimmed(&o.navigation_layout) {
                a["navigationLayout"] = json!(v);
            }
            if let Some(v) = trimmed(&o.theme_type) {
                a["themeType"] = json!(v);
            }
            Ok(a)
        })();
        self.aitable_dash_app_leaf_write("更新应用外观", "update_app", args)
            .await
    }

    /// 创建应用页面（dws 原子命令 `aitable app page create`，不读回核对）。
    ///
    /// 调用 `aitable/create_app_page {baseId, name, beforePageId?, icon?, background?}`（同时创建同 ID 的
    /// Dashboard；无 App 时服务端先初始化），返回 data。
    pub async fn create_app_page_raw(&self, o: AppPageCreateRawOptions) -> ApiResult {
        let args = (|| {
            let mut a = json!({
                "baseId": required_trim("base-id", &o.base_id)?,
                "name": required_trim("name", &o.name)?,
            });
            if let Some(v) = trimmed(&o.before_page_id) {
                a["beforePageId"] = json!(v);
            }
            if let Some(v) = typed_obj("icon", &o.icon)? {
                a["icon"] = v;
            }
            if let Some(v) = typed_obj("background", &o.background)? {
                a["background"] = v;
            }
            Ok(a)
        })();
        self.aitable_dash_app_leaf_write("创建应用页面", "create_app_page", args)
            .await
    }

    /// 更新应用页面（dws 原子命令 `aitable app page update`）。
    ///
    /// name / background / icon / hidden_menu 至少一项；background、icon 是完整 JSON 对象（type 必填）；
    /// hidden_menu=false 会明确发送。调用 `aitable/update_app_page`，返回 data。
    pub async fn update_app_page_raw(&self, o: AppPageUpdateRawOptions) -> ApiResult {
        let args = (|| {
            if o.name.is_none()
                && o.background.is_none()
                && o.icon.is_none()
                && o.hidden_menu.is_none()
            {
                return Err(verr(
                    "--name、--background、--icon、--hidden-menu 至少提供一个",
                ));
            }
            let mut a = json!({
                "baseId": required_trim("base-id", &o.base_id)?,
                "pageId": required_trim("page-id", &o.page_id)?,
            });
            if let Some(v) = trimmed(&o.name) {
                a["name"] = json!(v);
            }
            if let Some(v) = typed_obj("background", &o.background)? {
                a["background"] = v;
            }
            if let Some(v) = typed_obj("icon", &o.icon)? {
                a["icon"] = v;
            }
            if let Some(v) = o.hidden_menu {
                a["hiddenMenu"] = json!(v);
            }
            Ok(a)
        })();
        self.aitable_dash_app_leaf_write("更新应用页面", "update_app_page", args)
            .await
    }

    /// 调整应用页面导航顺序（dws 原子命令 `aitable app page move`）。
    ///
    /// 调用 `aitable/move_app_page {baseId, pageId, beforePageId?}`；before_page_id 省略或空值时移到末尾。返回 data。
    pub async fn move_app_page(
        &self,
        base_id: &str,
        page_id: &str,
        before_page_id: Option<&str>,
    ) -> ApiResult {
        let args = (|| {
            let mut a = json!({
                "baseId": required_trim("base-id", base_id)?,
                "pageId": required_trim("page-id", page_id)?,
            });
            if let Some(v) = trimmed(&before_page_id.map(str::to_string)) {
                a["beforePageId"] = json!(v);
            }
            Ok(a)
        })();
        self.aitable_dash_app_leaf_write("调整应用页面顺序", "move_app_page", args)
            .await
    }

    /// 创建应用页面 Widget（dws 原子命令 `aitable app widget create`，不读回核对）。
    ///
    /// config 为对象且 chartType 为非空字符串；layout 的 x/y/w/h 为数字、parentId 为字符串（非根容器使用自己的坐标系，
    /// 不做 48 列校验）。调用 `aitable/create_app_widget {baseId, pageId, name?, config, layout}`，返回 data。
    pub async fn create_app_widget(&self, o: AppWidgetCreateOptions) -> ApiResult {
        let args = (|| {
            let mut a = json!({
                "baseId": required_trim("base-id", &o.base_id)?,
                "pageId": required_trim("page-id", &o.page_id)?,
            });
            if let Some(v) = trimmed(&o.name) {
                a["name"] = json!(v);
            }
            a["config"] = widget_config(&required_trim("config", &o.config)?)?;
            a["layout"] = widget_layout(&required_trim("layout", &o.layout)?)?;
            Ok(a)
        })();
        self.aitable_dash_app_leaf_write("创建应用 Widget", "create_app_widget", args)
            .await
    }

    /// 更新应用页面 Widget（dws 原子命令 `aitable app widget update`，不读回核对）。
    ///
    /// name / config / layout 至少一项；config 整体替换且 chartType 必填，layout 必须含 x/y/w/h。
    /// 调用 `aitable/update_app_widget`，返回 data。
    pub async fn update_app_widget(&self, o: AppWidgetUpdateOptions) -> ApiResult {
        let args = (|| {
            if o.name.is_none() && o.config.is_none() && o.layout.is_none() {
                return Err(verr("--name、--config、--layout 至少提供一个"));
            }
            let mut a = json!({
                "baseId": required_trim("base-id", &o.base_id)?,
                "pageId": required_trim("page-id", &o.page_id)?,
                "widgetId": required_trim("widget-id", &o.widget_id)?,
            });
            if let Some(v) = trimmed(&o.name) {
                a["name"] = json!(v);
            }
            if let Some(v) = trimmed(&o.config) {
                a["config"] = widget_config(&v)?;
            }
            if let Some(v) = trimmed(&o.layout) {
                a["layout"] = widget_layout(&v)?;
            }
            Ok(a)
        })();
        self.aitable_dash_app_leaf_write("更新应用 Widget", "update_app_widget", args)
            .await
    }

    /// 只读入口公共流程（dws `callAitableAppReadonlyResult`）。
    async fn aitable_dash_app_readonly(
        &self,
        tool: &'static str,
        base_id: &str,
        capability_confirmed: bool,
    ) -> ApiResult {
        let base = match required_trim("base-id", base_id) {
            Ok(b) => b,
            Err(e) => return fail(P_MAIN, tool, e),
        };
        let args = json!({ "baseId": base, "autoCreate": false });
        if !capability_confirmed {
            return fail(
                P_MAIN,
                tool,
                DtError::api(format!(
                    "MCP 未明确支持 {tool} 的 autoCreate:boolean，无法保证只读；未调用 App 业务接口。\
                     确认上游 tools/list 的 inputSchema.autoCreate 支持 JSON boolean false 且全部 Provider 已发布后，\
                     传 capability_confirmed=true"
                ))
                .with_code("app_readonly_capability_unavailable"),
            );
        }
        let r = self.read(P_MAIN, tool, args).await;
        if !r.ok {
            return r;
        }
        let data = r
            .data
            .as_ref()
            .and_then(|d| d.get("data"))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        match validate_readonly(tool, &data) {
            Ok(()) => done(P_MAIN, tool, Value::Object(data)),
            Err(b) => {
                let (e, details) = *b;
                fail_with(P_MAIN, tool, e, details.or(r.data))
            }
        }
    }

    /// 只读查看已初始化 App（dws 原子命令 `aitable app inspect`）。
    ///
    /// 固定发送 `aitable/get_app {baseId, autoCreate:false}`，不初始化；无 App 时服务端返回 APP_NOT_FOUND。
    /// dws 会先做 MCP 能力发现确认 autoCreate 支持 boolean false；本库的 ToolCaller 不支持能力发现，
    /// 需要调用方确认后传 `capability_confirmed=true`，否则直接失败（`app_readonly_capability_unavailable`）。
    /// 校验 created=false（观测到初始化时报 `app_readonly_initialization_observed`）、appId 非空、pages ≤100 且 pageId 唯一。
    pub async fn inspect_app(
        &self,
        base_id: &str,
        capability_confirmed: bool,
    ) -> ApiResult {
        self.aitable_dash_app_readonly("get_app", base_id, capability_confirmed)
            .await
    }

    /// 只读列出应用页面（dws 原子命令 `aitable app page list-readonly`）。
    ///
    /// 固定发送 `aitable/list_app_pages {baseId, autoCreate:false}`；前置条件同 [`Self::inspect_app`]。
    /// 校验 pages ≤100、pageId 唯一、type=page、pageName 非空、total 等于页数。
    pub async fn list_app_pages_readonly(
        &self,
        base_id: &str,
        capability_confirmed: bool,
    ) -> ApiResult {
        self.aitable_dash_app_readonly("list_app_pages", base_id, capability_confirmed)
            .await
    }
}
