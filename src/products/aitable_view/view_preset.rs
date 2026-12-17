//! dws `aitable +view-preset-apply`：按视图精确名称幂等创建或更新预设（Gantt 时间条单独两步写入）。
//!
//! 移植自 dws `internal/shortcut/aitable/view_preset.go`。这里还放了本文件与
//! `workflow_deploy.rs` 共用的复合结果骨架（dws `compositeResult` / `compositeStep`）、
//! 严格写调用（dws `CallMCPWriteDataStrict`）与 `aitablenavigation.Preserve`。
use std::time::Duration;

use serde_json::{json, Map, Value};

use super::common::{
    call, composite, composite_fail, dry_preview, fail_at, find_named_object_list,
    find_string_by_keys, into_result, need, ok_at, parse_json_object, string_value, write, MAIN,
};
use crate::bot::{ApiResult, DingTalkBot};
use crate::dingtalk::{DtError, DtResult};
use crate::products::oa::common::{rerr, verr};

/// dws `viewPresetReadbackAttempts`。
const READBACK_ATTEMPTS: usize = 8;

/// `apply_view_preset` 选项（dws `aitable +view-preset-apply`）。
#[derive(Debug, Clone, Default)]
pub struct AitableViewPresetApplyOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Table ID（必填）
    pub table_id: String,
    /// 预设视图精确名称（必填）
    pub name: String,
    /// 视图类型（必填）：Grid / Kanban / Gantt / Calendar / Gallery
    pub view_type: String,
    /// 目标 config JSON 对象（必填，非空；不能含 ganttTimebar）
    pub config: String,
    /// Gantt 专用 ganttTimebar JSON 对象（可选，需含非空 startField；与通用 config 分两步写入）
    pub timebar: Option<String>,
    /// 读回重试的基础间隔（毫秒）。不传为 1000，与 dws 一致：第 n 次重试前等待
    /// `base × 2^(n-1)`，封顶 `12 × base`，最多读 8 次。测试可传 0。
    pub readback_base_delay_ms: Option<u64>,
}

const VIEW_TYPES: [&str; 5] = ["Grid", "Kanban", "Gantt", "Calendar", "Gallery"];

/* ------------------------------------------------------------------ */
/* 复合结果骨架（与 workflow_deploy.rs 共用）                          */
/* ------------------------------------------------------------------ */

/// dws `compositeResult`（`omitempty` 字段为空时不输出）。
#[derive(Debug, Clone, Default)]
pub(super) struct Comp {
    pub operation: String,
    pub status: String,
    pub executed: bool,
    pub completed_count: usize,
    pub resolved: Map<String, Value>,
    pub plan: Vec<Value>,
    pub completed_steps: Vec<Value>,
    pub verification: Map<String, Value>,
    pub checkpoint: Map<String, Value>,
    pub known_effects: Vec<Value>,
    pub warnings: Vec<String>,
    pub result: Map<String, Value>,
}

impl Comp {
    /// dws `newCompositeResult`。
    pub fn new(operation: &str) -> Self {
        Comp {
            operation: operation.into(),
            status: "success".into(),
            executed: true,
            ..Default::default()
        }
    }

    pub fn to_map(&self) -> Map<String, Value> {
        let mut m = composite(&self.operation);
        m.insert("status".into(), json!(self.status));
        m.insert("executed".into(), json!(self.executed));
        if self.completed_count > 0 {
            m.insert("completedCount".into(), json!(self.completed_count));
        }
        let maps = [
            ("resolved", &self.resolved),
            ("verification", &self.verification),
            ("checkpoint", &self.checkpoint),
        ];
        for (k, v) in maps {
            if !v.is_empty() {
                m.insert(k.into(), Value::Object(v.clone()));
            }
        }
        let lists = [
            ("plan", &self.plan),
            ("completedSteps", &self.completed_steps),
            ("knownSideEffects", &self.known_effects),
        ];
        for (k, v) in lists {
            if !v.is_empty() {
                m.insert(k.into(), Value::Array(v.clone()));
            }
        }
        if !self.warnings.is_empty() {
            m.insert("warnings".into(), json!(self.warnings));
        }
        if !self.result.is_empty() {
            m.insert("result".into(), Value::Object(self.result.clone()));
        }
        m
    }

    /// dws `compositeError`。
    pub fn fail(&self, product: &str, tool: &str, cause: &DtError, retryable: bool) -> ApiResult {
        composite_fail(product, tool, self.to_map(), cause, retryable)
    }
}

/// dws `compositeStep`（`tool` / `arguments` / `result` 为空时不输出）。
pub(super) fn step(
    index: usize,
    name: &str,
    tool: &str,
    status: &str,
    arguments: Option<&Map<String, Value>>,
    result: Option<&Map<String, Value>>,
) -> Value {
    let mut m = Map::new();
    m.insert("index".into(), json!(index));
    m.insert("name".into(), json!(name));
    if !tool.is_empty() {
        m.insert("tool".into(), json!(tool));
    }
    m.insert("status".into(), json!(status));
    if let Some(a) = arguments.filter(|a| !a.is_empty()) {
        m.insert("arguments".into(), Value::Object(a.clone()));
    }
    if let Some(r) = result.filter(|r| !r.is_empty()) {
        m.insert("result".into(), Value::Object(r.clone()));
    }
    Value::Object(m)
}

/// 普通 API 错误。
pub(super) fn api_err(msg: impl Into<String>) -> DtError {
    DtError::api(msg)
}

/// dws `rt.CallMCPData`：只读调用，响应必须是 JSON 对象（保留 `success/data` 信封）。
pub(super) async fn read_obj(
    bot: &DingTalkBot,
    product: &str,
    tool: &str,
    args: Value,
) -> DtResult<Value> {
    let v = call(bot, product, tool, args).await?;
    if v.is_object() {
        Ok(v)
    } else {
        Err(api_err(format!(
            "解析 {tool} 返回失败: 返回值不是 JSON 对象"
        )))
    }
}

/// dws `rt.CallMCPWriteDataStrict`：写调用（经 `write`，写日志），响应必须是非空 JSON 对象。
pub(super) async fn write_strict(
    bot: &DingTalkBot,
    label: &str,
    product: &str,
    tool: &str,
    args: Value,
) -> DtResult<Value> {
    let r = write(bot, label, product, tool, Ok(args)).await;
    let v = into_result(&r)?;
    match &v {
        Value::Object(m) if !m.is_empty() => Ok(v),
        Value::Null | Value::Object(_) => Err(rerr(
            "empty_tool_response",
            "MCP write tool returned no business result; the remote effect is unknown",
        )),
        _ => Err(rerr(
            "malformed_tool_response",
            format!("解析 {tool} 写响应失败；远端效果未知"),
        )),
    }
}

/// dws `parityResponseObject`：信封里的 `data` 对象（没有就返回整个对象）。
pub(super) fn response_object(raw: &Value) -> Map<String, Value> {
    if let Some(Value::Object(d)) = raw.get("data") {
        return d.clone();
    }
    raw.as_object().cloned().unwrap_or_default()
}

/// dws `aitablenavigation.Preserve`：只在目标缺少时从回执复制 url / links / appId。
pub(super) fn preserve_navigation(target: &mut Map<String, Value>, receipt: &Map<String, Value>) {
    for k in ["url", "links", "appId"] {
        if !target.contains_key(k) {
            if let Some(v) = receipt.get(k) {
                target.insert(k.into(), v.clone());
            }
        }
    }
}

/// Go `reflect.DeepEqual` 作用在 JSON 解码值上的语义（数字一律按 float64 比较）。
pub(super) fn go_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| go_equal(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|w| go_equal(v, w)))
        }
        _ => a == b,
    }
}

/// dws `mapContains`：expected 的每个键都在 actual 里；对象递归包含，其余深比较。
pub(super) fn map_contains(actual: &Map<String, Value>, expected: &Map<String, Value>) -> bool {
    expected.iter().all(|(k, want)| {
        let Some(got) = actual.get(k) else {
            return false;
        };
        match want {
            Value::Object(wm) => matches!(got, Value::Object(gm) if map_contains(gm, wm)),
            _ => go_equal(got, want),
        }
    })
}

/* ------------------------------------------------------------------ */
/* 预设比对（纯逻辑）                                                   */
/* ------------------------------------------------------------------ */

fn views_by_exact_name(views: &[Map<String, Value>], name: &str) -> Vec<Map<String, Value>> {
    views
        .iter()
        .filter(|v| string_value(v, &["viewName", "name", "title"]) == name)
        .cloned()
        .collect()
}

/// dws `normalizeFieldOrderDirections`：ASC/DESC 统一成小写。
fn normalize_field_order_directions(value: &Value) -> Value {
    let Value::Array(rules) = value else {
        return value.clone();
    };
    Value::Array(
        rules
            .iter()
            .map(|raw| {
                let Value::Object(rule) = raw else {
                    return raw.clone();
                };
                match rule.get("direction").and_then(Value::as_str) {
                    Some(d) if d.eq_ignore_ascii_case("asc") || d.eq_ignore_ascii_case("desc") => {
                        let mut c = rule.clone();
                        c.insert("direction".into(), json!(d.to_lowercase()));
                        Value::Object(c)
                    }
                    _ => raw.clone(),
                }
            })
            .collect(),
    )
}

fn empty_filter_group() -> Value {
    json!({"operator": "and", "operands": []})
}

/// dws `normalizePresetViewFilter`。
fn normalize_preset_view_filter(value: &Value) -> Value {
    match value {
        Value::Null => empty_filter_group(),
        Value::Array(a) if a.is_empty() => empty_filter_group(),
        Value::Array(a) if a.len() == 1 && a[0].is_object() => a[0].clone(),
        _ => value.clone(),
    }
}

/// dws `normalizePresetViewConfig`。
fn normalize_preset_view_config(config: &Map<String, Value>) -> Map<String, Value> {
    config
        .iter()
        .map(|(k, v)| {
            let nv = match k.as_str() {
                "filter" => normalize_preset_view_filter(v),
                "sort" | "group" => {
                    if v.is_null() {
                        json!([])
                    } else {
                        normalize_field_order_directions(v)
                    }
                }
                _ => v.clone(),
            };
            (k.clone(), nv)
        })
        .collect()
}

/// dws `emptyPresetViewConfigValue`。
fn empty_preset_view_config_value(key: &str, value: &Value) -> bool {
    match key {
        "sort" | "group" => matches!(value, Value::Array(a) if a.is_empty()),
        "filter" => {
            let Value::Object(g) = value else {
                return false;
            };
            if !string_value(g, &["operator"]).eq_ignore_ascii_case("and") {
                return false;
            }
            matches!(g.get("operands"), Some(Value::Array(a)) if a.is_empty())
        }
        _ => false,
    }
}

/// dws `projectedVisibleFieldIDs`：get_views 用 columns + custom.hiddenFields 表示可见字段。
fn projected_visible_field_ids(view: &Map<String, Value>) -> Option<Vec<Value>> {
    let Some(Value::Array(columns)) = view.get("columns") else {
        return None;
    };
    let Some(Value::Object(custom)) = view.get("custom") else {
        return None;
    };
    match custom.get("hiddenFields") {
        Some(Value::Object(hidden)) => {
            let mut visible = Vec::with_capacity(columns.len());
            for c in columns {
                let id = c.as_str()?;
                let flag = hidden.get(id)?.as_bool()?;
                if !flag {
                    visible.push(json!(id));
                }
            }
            Some(visible)
        }
        Some(Value::Array(hidden)) if hidden.len() == columns.len() => {
            let mut visible = Vec::with_capacity(columns.len());
            for (c, h) in columns.iter().zip(hidden) {
                let id = c.as_str()?;
                let flag = h.as_bool()?;
                if !flag {
                    visible.push(json!(id));
                }
            }
            Some(visible)
        }
        _ => None,
    }
}

/// dws `presetViewMatches`：现有视图是否已包含声明的类型与 config。
pub(crate) fn preset_view_matches(
    view: &Map<String, Value>,
    view_type: &str,
    config: &Map<String, Value>,
) -> bool {
    let actual_type = string_value(view, &["viewType", "type"]);
    if !actual_type.is_empty() && actual_type != view_type {
        return false;
    }
    let mut actual_config: Map<String, Value> = Map::new();
    if let Some(Value::Object(nested)) = view.get("config") {
        for (k, v) in nested {
            actual_config.insert(k.clone(), v.clone());
        }
    }
    for k in config.keys() {
        if let Some(v) = view.get(k) {
            actual_config.insert(k.clone(), v.clone());
        }
    }
    if config.contains_key("visibleFieldIds") {
        if let Some(visible) = projected_visible_field_ids(view) {
            actual_config.insert("visibleFieldIds".into(), Value::Array(visible));
        }
    }
    let expected = normalize_preset_view_config(config);
    let mut actual = normalize_preset_view_config(&actual_config);
    for k in ["filter", "sort", "group"] {
        let Some(want) = expected.get(k) else {
            continue;
        };
        if !actual.contains_key(k) && empty_preset_view_config_value(k, want) {
            actual.insert(k.into(), want.clone());
        }
    }
    map_contains(&actual, &expected)
}

/// dws `viewTimebarMatches`：视图顶层 / config / custom 中的 ganttTimebar 包含期望值。
fn view_timebar_matches(view: &Map<String, Value>, expected: &Map<String, Value>) -> bool {
    let empty = Map::new();
    let obj_at = |k: &str| match view.get(k) {
        Some(Value::Object(m)) => m,
        _ => &empty,
    };
    [view, obj_at("config"), obj_at("custom")].iter().any(
        |c| matches!(c.get("ganttTimebar"), Some(Value::Object(a)) if map_contains(a, expected)),
    )
}

/// dws `waitViewPresetReadback`：第 n 次（n≥1）前等待 base × 2^(n-1)，封顶 12 × base。
async fn wait_readback(attempt: usize, base_ms: u64) {
    if attempt == 0 || base_ms == 0 {
        return;
    }
    let factor = 1u64 << (attempt - 1).min(16);
    let ms = base_ms
        .saturating_mul(factor)
        .min(base_ms.saturating_mul(12));
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

/// dws `readBackViewPreset`：重新读 get_views，返回精确同名的视图。
async fn read_back_view_preset(
    bot: &DingTalkBot,
    base_id: &str,
    table_id: &str,
    name: &str,
) -> DtResult<Vec<Map<String, Value>>> {
    let data = read_obj(
        bot,
        MAIN,
        "get_views",
        json!({"baseId": base_id, "tableId": table_id}),
    )
    .await?;
    let Some(views) = find_named_object_list(&data, &["views", "viewList"]) else {
        return Err(api_err(
            "get_views read-back is missing the views collection",
        ));
    };
    Ok(views_by_exact_name(&views, name))
}

struct PresetInput {
    base_id: String,
    table_id: String,
    name: String,
    view_type: String,
    config: Map<String, Value>,
    timebar: Option<Map<String, Value>>,
}

/// 框架必填 / 枚举校验 + dws `executeViewPresetApply` 开头的本地校验（不访问网络）。
fn prepare(o: &AitableViewPresetApplyOptions) -> DtResult<PresetInput> {
    let base_id = need(&o.base_id, "base-id")?;
    let table_id = need(&o.table_id, "table-id")?;
    let name = need(&o.name, "name")?;
    let view_type = need(&o.view_type, "view-type")?;
    if !VIEW_TYPES.contains(&view_type.as_str()) {
        return Err(verr(format!(
            "参数 --view-type 取值 {view_type:?} 不合法，允许值：{}",
            VIEW_TYPES.join(", ")
        )));
    }
    need(&o.config, "config")?;
    let config = parse_json_object("config", &o.config)?;
    if config.is_empty() {
        return Err(verr("--config 必须是非空 JSON 对象"));
    }
    if config.contains_key("ganttTimebar") {
        return Err(verr(
            "ganttTimebar 不能放入通用 --config；Gantt 请使用独立 --timebar",
        ));
    }
    let timebar = match &o.timebar {
        None => None,
        Some(raw) => {
            if view_type != "Gantt" {
                return Err(verr("--timebar 仅适用于 --view-type Gantt"));
            }
            let t = parse_json_object("timebar", raw)?;
            if t.is_empty() || string_value(&t, &["startField"]).trim().is_empty() {
                return Err(verr("--timebar 必须是包含非空 startField 的 JSON 对象"));
            }
            Some(t)
        }
    };
    Ok(PresetInput {
        base_id,
        table_id,
        name,
        view_type,
        config,
        timebar,
    })
}

impl crate::products::AitableApi<'_> {
    /// 按视图精确名称幂等创建或更新预设（dws `aitable +view-preset-apply`）。
    ///
    /// 同名唯一则 `update_view`、无同名则 `create_view`，写后反复读 `get_views` 核对类型 / config；
    /// Gantt 传 `timebar` 时另调一次 `update_view`（`config.ganttTimebar`）并回读核对。
    /// 已满足预设时返回 `status=unchanged` 不写。成功时 `data` 是 dws `aitable.composite.v1` 结果；
    /// 中途失败返回 `ok=false`，`data` 里保留复合结果（status 为 partial_success / unknown 等）。
    /// dry_run：照常读 `get_views`，返回 `status=planned` 的计划，不写。
    pub async fn apply_view_preset(&self, o: AitableViewPresetApplyOptions) -> ApiResult {
        let input = match prepare(&o) {
            Ok(i) => i,
            Err(e) => return fail_at(MAIN, "get_views", &e),
        };
        let base_ms = o.readback_base_delay_ms.unwrap_or(1000);
        let PresetInput {
            base_id,
            table_id,
            name,
            view_type,
            config,
            timebar,
        } = input;

        let preflight = match read_obj(
            self,
            MAIN,
            "get_views",
            json!({"baseId": base_id, "tableId": table_id}),
        )
        .await
        {
            Ok(v) => v,
            Err(e) => return fail_at(MAIN, "get_views", &e),
        };
        let Some(views) = find_named_object_list(&preflight, &["views", "viewList"]) else {
            return fail_at(
                MAIN,
                "get_views",
                &api_err("get_views preflight is missing the views collection"),
            );
        };
        let matches = views_by_exact_name(&views, &name);
        if matches.len() > 1 {
            return fail_at(
                MAIN,
                "get_views",
                &verr(format!(
                    "精确名称 {name:?} 匹配到 {} 个视图，拒绝选择",
                    matches.len()
                ))
                .with_code("target_ambiguous"),
            );
        }

        let (mut action, mut tool) = ("create", "create_view");
        let mut params = json!({
            "baseId": base_id, "tableId": table_id, "viewName": name,
            "viewType": view_type, "config": config,
        });
        let mut view_id = String::new();
        let mut needs_preset_write = true;
        let mut needs_timebar_write = timebar.is_some();
        if let Some(existing) = matches.first() {
            (action, tool) = ("update", "update_view");
            view_id = string_value(existing, &["viewId", "id"]);
            if view_id.is_empty() {
                return fail_at(
                    MAIN,
                    "get_views",
                    &api_err("matched view is missing viewId"),
                );
            }
            let actual_type = string_value(existing, &["viewType", "type"]);
            if !actual_type.is_empty() && actual_type != view_type {
                return fail_at(
                    MAIN,
                    "get_views",
                    &verr(format!(
                        "同名视图类型为 {actual_type}，不能原地改为 {view_type}"
                    ))
                    .with_code("target_type_conflict"),
                );
            }
            params = json!({
                "baseId": base_id, "tableId": table_id, "viewId": view_id,
                "newViewName": name, "config": config,
            });
            needs_preset_write = !preset_view_matches(existing, &view_type, &config);
            needs_timebar_write = timebar
                .as_ref()
                .is_some_and(|t| !view_timebar_matches(existing, t));
            if !needs_preset_write && !needs_timebar_write {
                let mut r = Comp::new("view_preset_apply");
                r.status = "unchanged".into();
                r.executed = false;
                r.resolved = obj(json!({"action": "unchanged", "viewId": view_id, "name": name}));
                r.verification = obj(json!({"status": "verified", "viewId": view_id}));
                return ok_at(MAIN, "get_views", Value::Object(r.to_map()));
            }
        }

        let mut result = Comp::new("view_preset_apply");
        result.resolved = obj(json!({"action": action, "name": name, "viewId": view_id}));
        let (mut view_step, mut timebar_step) = (0usize, 0usize);
        let preset_step_name = format!("{action} view preset");
        let params_map = params.as_object().cloned().unwrap_or_default();
        if needs_preset_write {
            view_step = result.plan.len() + 1;
            result.plan.push(step(
                view_step,
                &preset_step_name,
                tool,
                "planned",
                Some(&params_map),
                None,
            ));
        }
        if needs_timebar_write {
            timebar_step = result.plan.len() + 1;
            let a = obj(json!({"ganttTimebar": timebar}));
            result.plan.push(step(
                timebar_step,
                "update and verify Gantt timebar",
                "update_view",
                "planned",
                Some(&a),
                None,
            ));
        }
        if self.options().dry_run {
            result.status = "planned".into();
            result.executed = false;
            return dry_preview(MAIN, tool, params, Value::Object(result.to_map()));
        }

        let mut verified = matches.clone();
        let mut write_data = Value::Null;
        let mut timebar_write_data = Value::Null;
        let mut write_err: Option<DtError> = None;
        if needs_preset_write {
            match write_strict(self, "aitable 应用视图预设", MAIN, tool, params.clone()).await
            {
                Ok(v) => write_data = v,
                Err(e) => write_err = Some(e),
            }
            if action == "create" {
                view_id = find_string_by_keys(&write_data, &["viewId"]);
                if !view_id.is_empty() {
                    result.resolved.insert("viewId".into(), json!(view_id));
                }
            }
            let mut verify_err: Option<DtError> = None;
            for attempt in 0..READBACK_ATTEMPTS {
                wait_readback(attempt, base_ms).await;
                let got = match read_back_view_preset(self, &base_id, &table_id, &name).await {
                    Ok(m) => m,
                    Err(e) => {
                        verified = Vec::new();
                        verify_err = Some(e);
                        continue;
                    }
                };
                verified = got;
                if verified.len() != 1 {
                    verify_err = Some(api_err(format!(
                        "view read-back matched {} exact-name views, want 1",
                        verified.len()
                    )));
                    if verified.len() > 1 {
                        break;
                    }
                    continue;
                }
                let actual_id = string_value(&verified[0], &["viewId", "id"]);
                if actual_id.is_empty() || (!view_id.is_empty() && actual_id != view_id) {
                    verify_err = Some(api_err(format!(
                        "view read-back identity mismatch: got {actual_id:?}, response {view_id:?}"
                    )));
                    continue;
                }
                view_id = actual_id;
                result.resolved.insert("viewId".into(), json!(view_id));
                if !preset_view_matches(&verified[0], &view_type, &config) {
                    verify_err = Some(api_err(
                        "view read-back does not contain the declared type/config",
                    ));
                } else if timebar
                    .as_ref()
                    .is_some_and(|t| !needs_timebar_write && !view_timebar_matches(&verified[0], t))
                {
                    verify_err = Some(api_err(
                        "view read-back does not preserve the requested Gantt timebar",
                    ));
                } else {
                    verify_err = None;
                    break;
                }
            }
            if let Some(err) = verify_err {
                let confirmed = (action == "create" && !view_id.is_empty())
                    || (action == "update" && write_err.is_none());
                if confirmed {
                    result.status = "partial_success".into();
                    result
                        .known_effects
                        .push(json!({"tool": tool, "viewId": view_id, "name": name}));
                } else {
                    result.status = "unknown".into();
                }
                if let Some(we) = &write_err {
                    result
                        .warnings
                        .push(format!("write response error: {}", we.message));
                }
                return result.fail(MAIN, tool, &err, action == "update");
            }
            result.resolved.insert("viewId".into(), json!(view_id));
            result.completed_steps.push(step(
                view_step,
                &preset_step_name,
                tool,
                "completed",
                None,
                Some(&verified[0]),
            ));
        }

        if let (true, Some(tb)) = (needs_timebar_write, timebar.as_ref()) {
            let mut timebar_write_err: Option<DtError> = None;
            match write_strict(
                self,
                "aitable 写入 Gantt 时间条",
                MAIN,
                "update_view",
                json!({
                    "baseId": base_id, "tableId": table_id, "viewId": view_id,
                    "config": {"ganttTimebar": tb},
                }),
            )
            .await
            {
                Ok(v) => timebar_write_data = v,
                Err(e) => timebar_write_err = Some(e),
            }
            let mut verify_err: Option<DtError> = None;
            for attempt in 0..READBACK_ATTEMPTS {
                wait_readback(attempt, base_ms).await;
                match read_back_view_preset(self, &base_id, &table_id, &name).await {
                    Err(e) => {
                        verified = Vec::new();
                        verify_err = Some(e);
                    }
                    Ok(m) => {
                        verified = m;
                        if verified.len() == 1
                            && string_value(&verified[0], &["viewId", "id"]) == view_id
                            && view_timebar_matches(&verified[0], tb)
                        {
                            verify_err = None;
                            break;
                        }
                        verify_err = Some(api_err(
                            "gantt timebar read-back does not match the requested configuration",
                        ));
                    }
                }
            }
            if let Some(err) = verify_err {
                result.status = "partial_success".into();
                match &timebar_write_err {
                    None => result.known_effects.push(
                        json!({"tool": "update_view", "viewId": view_id, "configKey": "ganttTimebar"}),
                    ),
                    Some(we) => result
                        .warnings
                        .push(format!("timebar write response error: {}", we.message)),
                }
                result.checkpoint = obj(json!({
                    "viewId": view_id,
                    "nextStep": "read and verify Gantt timebar before retrying",
                }));
                return result.fail(MAIN, "update_view", &err, false);
            }
            result.completed_steps.push(step(
                timebar_step,
                "update and verify Gantt timebar",
                "update_view",
                "completed",
                None,
                Some(tb),
            ));
            if timebar_write_err.is_some() {
                result.status = "recovered".into();
                result.warnings.push(
                    "timebar write response was an error, but the requested timebar was proven by read-back"
                        .into(),
                );
            }
        }

        let Some(final_view) = verified.first().cloned() else {
            // 正常流程走不到这里（两段读回都要求恰好 1 个同名视图）。
            return result.fail(
                MAIN,
                tool,
                &api_err("view read-back matched 0 exact-name views, want 1"),
                false,
            );
        };
        result.completed_count = result.completed_steps.len();
        let timebar_verified = timebar
            .as_ref()
            .is_some_and(|t| verified.len() == 1 && view_timebar_matches(&final_view, t));
        result.verification = obj(json!({
            "status": "verified", "viewId": view_id, "viewType": view_type,
            "timebarVerified": timebar_verified,
        }));
        let mut out = obj(json!({"action": action, "viewId": view_id, "view": final_view}));
        preserve_navigation(&mut out, &final_view);
        preserve_navigation(&mut out, &response_object(&timebar_write_data));
        preserve_navigation(&mut out, &response_object(&write_data));
        result.result = out;
        if write_err.is_some() {
            result.status = "recovered".into();
            result.warnings.push(
                "write response was an error, but the exact view preset was proven by read-back"
                    .into(),
            );
        }
        ok_at(MAIN, tool, Value::Object(result.to_map()))
    }
}

/// `json!({...})` → Map。
pub(super) fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(v: Value) -> Map<String, Value> {
        obj(v)
    }

    #[test]
    fn preset_matches_nested_and_projected() {
        let cfg =
            m(json!({"visibleFieldIds": ["f1"], "sort": [{"fieldId": "f1", "direction": "ASC"}]}));
        let view = m(json!({
            "viewType": "Grid",
            "columns": ["f1", "f2"],
            "custom": {"hiddenFields": {"f1": false, "f2": true}},
            "config": {"sort": [{"fieldId": "f1", "direction": "asc"}]},
        }));
        assert!(preset_view_matches(&view, "Grid", &cfg));
        assert!(!preset_view_matches(&view, "Kanban", &cfg));
        // 并行数组形式的 hiddenFields
        let view2 = m(json!({"columns": ["f1", "f2"], "custom": {"hiddenFields": [false, false]}}));
        assert!(!preset_view_matches(
            &view2,
            "Grid",
            &m(json!({"visibleFieldIds": ["f1"]}))
        ));
        assert!(preset_view_matches(
            &view2,
            "Grid",
            &m(json!({"visibleFieldIds": ["f1", "f2"]}))
        ));
    }

    #[test]
    fn preset_empty_filter_and_numbers() {
        // 期望空 filter / sort 而视图里没有，视为匹配
        let cfg = m(json!({"filter": [], "sort": null, "rowHeight": 1}));
        let view = m(json!({"type": "Grid", "config": {"rowHeight": 1.0}}));
        assert!(preset_view_matches(&view, "Grid", &cfg));
        let cfg2 = m(json!({"filter": [{"operator": "or", "operands": [1]}]}));
        let view2 = m(json!({"filter": {"operator": "or", "operands": [1]}}));
        assert!(preset_view_matches(&view2, "Grid", &cfg2));
        assert!(!preset_view_matches(&m(json!({})), "Grid", &cfg2));
    }

    #[test]
    fn timebar_containers() {
        let want = m(json!({"startField": "f1"}));
        assert!(view_timebar_matches(
            &m(json!({"custom": {"ganttTimebar": {"startField": "f1", "endField": "f2"}}})),
            &want
        ));
        assert!(view_timebar_matches(
            &m(json!({"ganttTimebar": {"startField": "f1"}})),
            &want
        ));
        assert!(!view_timebar_matches(
            &m(json!({"config": {"ganttTimebar": {"startField": "f9"}}})),
            &want
        ));
    }

    #[test]
    fn contains_semantics() {
        assert!(map_contains(
            &m(json!({"a": {"b": 1, "c": 2}})),
            &m(json!({"a": {"b": 1}}))
        ));
        assert!(!map_contains(
            &m(json!({"a": [{"b": 1, "c": 2}]})),
            &m(json!({"a": [{"b": 1}]}))
        ));
        assert!(go_equal(&json!([1, {"x": 2}]), &json!([1.0, {"x": 2.0}])));
    }

    #[test]
    fn comp_omits_empty() {
        let c = Comp::new("x");
        let mm = c.to_map();
        assert_eq!(mm["status"], "success");
        assert!(
            !mm.contains_key("plan")
                && !mm.contains_key("result")
                && !mm.contains_key("completedCount")
        );
    }
}
