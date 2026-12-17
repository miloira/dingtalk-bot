//! AI 表格 URL 解析与只读验证（dws `aitabletarget.ParseURL`、`+url-resolve`、`url_verify.go`）。
use serde_json::{json, Map, Value};

use super::util::*;
use crate::bot::{ApiResult, DingTalkBot};
use crate::dingtalk::{DtError, DtResult};

/// 多值查询参数（Go `url.Values`，保持插入顺序）。
#[derive(Default)]
struct Values(Vec<(String, String)>);

impl Values {
    fn all(&self, key: &str) -> Vec<&str> {
        self.0
            .iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
            .collect()
    }
    fn has(&self, key: &str) -> bool {
        self.0.iter().any(|(k, _)| k == key)
    }
    fn add(&mut self, k: &str, v: &str) {
        self.0.push((k.into(), v.into()));
    }
}

fn invalid_url(raw: &str, reason: &str) -> DtError {
    let _ = raw;
    DtError::validation(format!("无法解析 AI 表格 URL：{reason}")).with_code("invalid_aitable_url")
}

/// 百分号解码；`plus` 为 true 时 `+` 视为空格（Go `QueryUnescape`，否则 `PathUnescape`）。
fn unescape(s: &str, plus: bool) -> Result<String, String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let hex = b
                    .get(i + 1..i + 3)
                    .ok_or_else(|| format!("invalid URL escape {:?}", &s[i..]))?;
                let h = std::str::from_utf8(hex)
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok());
                let Some(h) = h else {
                    return Err(format!(
                        "invalid URL escape {:?}",
                        &s[i..(i + 3).min(s.len())]
                    ));
                };
                out.push(h);
                i += 3;
            }
            b'+' if plus => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| "URL 解码结果不是 UTF-8".to_string())
}

/// Go `url.ParseQuery`。
fn parse_query(raw: &str) -> Result<Values, String> {
    let mut v = Values::default();
    for part in raw.split('&') {
        if part.is_empty() {
            continue;
        }
        if part.contains(';') {
            return Err("invalid semicolon separator in query".into());
        }
        let (k, val) = part.split_once('=').unwrap_or((part, ""));
        v.add(&unescape(k, true)?, &unescape(val, true)?);
    }
    Ok(v)
}

/// dws `validID`。
fn valid_id(v: &str) -> bool {
    let v = v.trim();
    !v.is_empty()
        && v.len() <= 512
        && !v.contains(['/', '?', '#'])
        && !v.chars().any(|c| (c as u32) <= 0x20 || c as u32 == 0x7f)
}

/// dws `uniqueQueryID`。
fn unique_id(values: &Values, keys: &[&str]) -> Result<String, String> {
    let mut unique: Vec<String> = Vec::new();
    for k in keys {
        for raw in values.all(k) {
            let v = raw.trim();
            if v.is_empty() {
                continue;
            }
            if !valid_id(v) {
                return Err(format!("{k} 包含无效 ID"));
            }
            if !unique.iter().any(|u| u == v) {
                unique.push(v.to_string());
            }
        }
    }
    if unique.len() > 1 {
        return Err(format!("{} 出现互相冲突的多个值", keys.join("/")));
    }
    Ok(unique.pop().unwrap_or_default())
}

fn add_record_navigation(values: &mut Values) -> Result<(), String> {
    if values.all("record").iter().any(|v| v.trim().is_empty()) {
        return Err("record 不可为空".into());
    }
    let record = unique_id(values, &["record"])?;
    if record.is_empty() {
        return Ok(());
    }
    let parts: Vec<&str> = record.split('_').collect();
    if (parts.len() != 3 && parts.len() != 4) || parts[0].is_empty() || parts[2].is_empty() {
        return Err("record 必须是 sheet_view_row 或 sheet_view_row_tab".into());
    }
    if parts.len() == 4 && parts[3].parse::<u64>().is_err() {
        return Err("record tab 必须是非负整数".into());
    }
    let (sheet, view, row) = (
        parts[0].to_string(),
        parts[1].to_string(),
        parts[2].to_string(),
    );
    values.add("sheetId", &sheet);
    if !view.is_empty() {
        values.add("viewId", &view);
    }
    values.add("recordId", &row);
    Ok(())
}

/// 严格本地解析 AI 表格链接，返回 `aitable.target.v1` 目标对象（dws `aitabletarget.ParseURL`）。
pub(super) fn parse_url(raw: &str) -> DtResult<Value> {
    let raw = raw.trim();
    let parsed =
        url::Url::parse(raw).map_err(|e| invalid_url(raw, &format!("URL 解析失败: {e}")))?;
    let host = parsed.host_str().unwrap_or("");
    if !parsed.scheme().eq_ignore_ascii_case("https")
        || !(host.eq_ignore_ascii_case("alidocs.dingtalk.com")
            || host.eq_ignore_ascii_case("docs.dingtalk.com"))
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(invalid_url(
            raw,
            "仅接受 https://alidocs.dingtalk.com 或 https://docs.dingtalk.com 的无凭据 URL",
        ));
    }
    let mut values = parse_query(parsed.query().unwrap_or(""))
        .map_err(|_| invalid_url(raw, "URL 查询串编码无效"))?;
    let iframes = values.all("iframeQuery");
    if iframes.len() > 1 {
        return Err(invalid_url(raw, "iframeQuery 不可重复"));
    }
    let iframe = iframes.first().map(|s| s.to_string()).unwrap_or_default();
    let nested = parse_iframe(&iframe).map_err(|e| invalid_url(raw, &e))?;
    if nested.has("iframeQuery") {
        return Err(invalid_url(raw, "iframeQuery 不可递归嵌套"));
    }
    for (k, v) in nested.0 {
        values.add(&k, &v);
    }
    parse_navigation(&parsed, values).map_err(|e| invalid_url(raw, &e))
}

fn parse_iframe(raw: &str) -> Result<Values, String> {
    if raw.trim().is_empty() {
        return Ok(Values::default());
    }
    let mut value = raw.to_string();
    for _ in 0..2 {
        if value.contains('=') {
            break;
        }
        let decoded = unescape(&value, true).map_err(|e| format!("iframeQuery 解码失败: {e}"))?;
        if decoded == value {
            break;
        }
        value = decoded;
    }
    parse_query(&value).map_err(|e| format!("iframeQuery 不是合法查询串: {e}"))
}

fn parse_navigation(parsed: &url::Url, mut values: Values) -> Result<Value, String> {
    if values
        .0
        .iter()
        .any(|(k, _)| k.to_lowercase().starts_with("target"))
    {
        return Err("不支持已移除的 target* 定位参数；请使用当前对象链接".into());
    }
    let path = parsed.path();
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    let standalone = path == "/notable/record";
    if segments.len() == 3 && segments[0] == "i" && segments[1] == "nodes" {
        let base =
            unescape(segments[2], false).map_err(|_| "URL 路径中的 baseId 无效".to_string())?;
        if !valid_id(&base) {
            return Err("URL 路径中的 baseId 无效".into());
        }
        values.add("dentryUuid", &base);
    } else if !standalone {
        return Err("路径必须是 /i/nodes/{baseId} 或 /notable/record".into());
    }
    add_record_navigation(&mut values)?;
    let bindings: [(&str, &[&str]); 10] = [
        ("baseId", &["dentryUuid"]),
        ("entrance", &["entrance"]),
        ("tableId", &["sheetId", "tableId"]),
        ("viewId", &["viewId"]),
        ("recordId", &["recordId", "rowId"]),
        ("fieldId", &["fieldId"]),
        ("appId", &["appId"]),
        ("pageId", &["pageId"]),
        ("applicationId", &["applicationId"]),
        ("flowId", &["flowId"]),
    ];
    let mut t: std::collections::HashMap<&str, String> = Default::default();
    for (out, keys) in bindings {
        for k in keys {
            if values.all(k).iter().any(|v| v.trim().is_empty()) {
                return Err(format!("{k} 不可为空"));
            }
        }
        t.insert(out, unique_id(&values, keys)?);
    }
    let g = |k: &str| t.get(k).cloned().unwrap_or_default();
    let (base, entrance) = (g("baseId"), g("entrance"));
    let (mut table, mut view, record, field) =
        (g("tableId"), g("viewId"), g("recordId"), g("fieldId"));
    let (app, page, mut application, flow) =
        (g("appId"), g("pageId"), g("applicationId"), g("flowId"));
    if base.is_empty() {
        return Err("独立记录链接缺少 dentryUuid".into());
    }
    if standalone && (table.is_empty() || record.is_empty()) {
        return Err("独立记录链接缺少 sheetId 或 rowId".into());
    }
    if (!view.is_empty() || !field.is_empty() || !record.is_empty()) && table.is_empty() {
        return Err("视图、字段或记录缺少所属 sheetId/tableId".into());
    }
    if !page.is_empty() && app.is_empty() {
        return Err("pageId 缺少所属 appId".into());
    }
    if !record.is_empty() && !field.is_empty() {
        return Err("记录和字段定位不可混用".into());
    }
    if !standalone && entrance == "automation" && record.is_empty() && field.is_empty() {
        table.clear();
        view.clear();
        application.clear();
    }
    let families = [
        !table.is_empty(),
        !app.is_empty(),
        !application.is_empty(),
        !flow.is_empty(),
    ]
    .iter()
    .filter(|b| **b)
    .count();
    if families > 1 {
        return Err("数据对象、应用模式、Application 和流程定位不可混用".into());
    }
    let mut kind = if !record.is_empty() {
        "record"
    } else if !field.is_empty() {
        "field"
    } else if !view.is_empty() {
        "view"
    } else if !table.is_empty() {
        "table"
    } else if !page.is_empty() {
        "app_page"
    } else if !app.is_empty() {
        "app"
    } else if !application.is_empty() {
        "application"
    } else if !flow.is_empty() {
        "workflow"
    } else {
        "base"
    };
    let mut expected = match kind {
        "app" | "app_page" => "apps",
        "workflow" => "automation",
        _ => "data",
    };
    if entrance == "form" && kind == "view" {
        kind = "form";
        expected = "form";
    }
    if !entrance.is_empty() {
        if !matches!(entrance.as_str(), "data" | "form" | "apps" | "automation") {
            return Err("entrance 必须是 data/form/apps/automation".into());
        }
        if kind != "base" && entrance != expected {
            return Err("entrance 与目标对象类型不一致".into());
        }
    }
    let mut m = Map::new();
    m.insert("schemaVersion".into(), json!("aitable.target.v1"));
    m.insert("source".into(), json!("url"));
    m.insert("kind".into(), json!(kind));
    m.insert("baseId".into(), json!(base));
    for (k, v) in [
        ("tableId", &table),
        ("viewId", &view),
        ("recordId", &record),
        ("entrance", &entrance),
        ("fieldId", &field),
        ("appId", &app),
        ("pageId", &page),
        ("applicationId", &application),
        ("flowId", &flow),
    ] {
        if !v.is_empty() {
            m.insert(k.into(), json!(v));
        }
    }
    Ok(Value::Object(m))
}

/* ------------------------------------------------------------------ */
/* 只读验证                                                            */
/* ------------------------------------------------------------------ */

/// dws `urlObjectIDMatches`：有任一键存在且全部存在的键等于期望值。
fn object_id_matches(obj: &Value, expected: &str, keys: &[&str]) -> bool {
    let mut found = false;
    for k in keys {
        let Some(v) = obj.get(*k) else {
            continue;
        };
        let id = match v {
            Value::String(s) => s.trim().to_string(),
            Value::Number(n) => {
                if let Some(u) = n.as_u64() {
                    u.to_string()
                } else if let Some(f) = n.as_f64() {
                    if !(0.0..=9007199254740991.0).contains(&f) || f.trunc() != f {
                        return false;
                    }
                    (f as u64).to_string()
                } else {
                    return false;
                }
            }
            _ => return false,
        };
        if id != expected {
            return false;
        }
        found = true;
    }
    found
}

fn parent_matches(obj: &Value, t: &Value) -> bool {
    for (key, id_key) in [
        ("baseId", "baseId"),
        ("base_id", "baseId"),
        ("tableId", "tableId"),
        ("table_id", "tableId"),
        ("sheetId", "tableId"),
        ("appId", "appId"),
    ] {
        let id = sv(t, &[id_key]);
        if obj.get(key).is_some() && !id.is_empty() && !object_id_matches(obj, &id, &[key]) {
            return false;
        }
    }
    true
}

fn response_body(mut data: Value, t: &Value) -> Option<Value> {
    for _ in 0..4 {
        if !parent_matches(&data, t) {
            return None;
        }
        if let Some(n @ Value::Object(_)) = data.get("data") {
            data = n.clone();
            continue;
        }
        if let Some(n @ Value::Object(_)) = data.get("result") {
            data = n.clone();
            continue;
        }
        return Some(data);
    }
    None
}

fn find_object(body: &Value, collection: &str, id: &str, keys: &[&str]) -> Option<Value> {
    if !collection.is_empty() {
        if let Some(v) = body.get(collection) {
            let items = v.as_array()?;
            let mut found: Option<Value> = None;
            for item in items {
                if !item.is_object() {
                    return None;
                }
                if object_id_matches(item, id, keys) {
                    if found.is_some() {
                        return None;
                    }
                    found = Some(item.clone());
                }
            }
            return found;
        }
    }
    object_id_matches(body, id, keys).then(|| body.clone())
}

fn verification_failed(tool: &str, t: &Value) -> DtError {
    aerr(
        "target_verification_failed",
        format!(
            "{tool} 未证明目标 {} 及所属关系存在（请核对原链接及读取权限；本次未修改对象）",
            sv(t, &["kind"])
        ),
    )
}

/// dws `verifyURLTarget`。
async fn verify_target(bot: &DingTalkBot, t: &Value) -> DtResult<Value> {
    let kind = sv(t, &["kind"]);
    let g = |k: &str| sv(t, &[k]);
    let mut params = json!({"baseId": g("baseId")});
    let (mut tool, mut helper, mut collection, mut id, mut keys): (
        &str,
        bool,
        &str,
        String,
        Vec<&str>,
    ) = (
        "get_base",
        false,
        "",
        g("baseId"),
        vec!["baseId", "base_id", "id"],
    );
    match kind.as_str() {
        "app" => return Err(verr(
            "仅 App 链接暂无只读验证入口；请提供含 appId/pageId 的页面链接，或不传 verify 仅解析",
        )
        .with_code("target_verification_unsupported")),
        "record" => {
            (tool, collection, id, keys) = (
                "query_records",
                "records",
                g("recordId"),
                vec!["recordId", "record_id", "id"],
            );
            params["tableId"] = json!(g("tableId"));
            params["recordIds"] = json!([g("recordId")]);
        }
        "field" => {
            (tool, collection, id, keys) = (
                "get_fields",
                "fields",
                g("fieldId"),
                vec!["fieldId", "field_id", "id"],
            );
            params["tableId"] = json!(g("tableId"));
            params["fieldIds"] = json!([g("fieldId")]);
        }
        "view" | "form" => {
            (tool, collection, id, keys) = (
                "get_views",
                "views",
                g("viewId"),
                vec!["viewId", "view_id", "id"],
            );
            params["tableId"] = json!(g("tableId"));
            params["viewIds"] = json!([g("viewId")]);
        }
        "table" => {
            (tool, collection, id, keys) = (
                "get_tables",
                "tables",
                g("tableId"),
                vec!["tableId", "table_id", "id"],
            );
            params["tableIds"] = json!([g("tableId")]);
        }
        "app_page" => {
            (tool, id, keys) = ("get_app_page", g("pageId"), vec!["pageId"]);
            params["pageId"] = json!(g("pageId"));
        }
        "workflow" => {
            (tool, helper, id, keys) = (
                "get_workflow",
                true,
                g("flowId"),
                vec!["flowId", "workflowId"],
            );
            params["workflowId"] = json!(g("flowId"));
        }
        "application" => {
            (tool, helper, collection, id, keys) = (
                "list_nsheet_nodes",
                true,
                "items",
                g("applicationId"),
                vec!["nodeId"],
            );
        }
        "base" => {}
        _ => {
            return Err(verr("不支持验证该目标类型").with_code("target_verification_unsupported"));
        }
    }
    let data = if helper {
        rd_helper(bot, tool, params).await.1?
    } else {
        rd(bot, MAIN, tool, params).await?
    };
    let body = response_body(data, t);
    let object = body
        .as_ref()
        .and_then(|b| find_object(b, collection, &id, &keys));
    let mut entity = kind.clone();
    let mut matched = match (&body, &object) {
        (Some(b), Some(o)) => parent_matches(b, t) && parent_matches(o, t),
        _ => false,
    };
    match kind.as_str() {
        "application" => {
            entity = object
                .as_ref()
                .map(|o| sv(o, &["nodeType"]))
                .unwrap_or_default();
            let directory = body
                .as_ref()
                .is_some_and(|b| b.get("items").is_some_and(Value::is_array));
            matched = matched && directory && (entity == "dashboard" || entity == "document");
        }
        "form" => {
            matched = matched
                && object
                    .as_ref()
                    .is_some_and(|o| object_id_matches(o, "FormDesigner", &["viewType", "type"]));
        }
        "app_page" => {
            matched = matched
                && object
                    .as_ref()
                    .is_some_and(|o| object_id_matches(o, &g("appId"), &["appId"]));
        }
        _ => {}
    }
    if !matched {
        return Err(verification_failed(tool, t));
    }
    let mut tool_name = tool.to_string();
    if (kind == "field" || kind == "record") && !g("viewId").is_empty() {
        let mut view = t.clone();
        view["kind"] = json!("view");
        if let Some(m) = view.as_object_mut() {
            m.remove("fieldId");
            m.remove("recordId");
        }
        Box::pin(verify_target(bot, &view)).await?;
        tool_name.push_str("+get_views");
    }
    Ok(json!({"tool": tool_name, "entityType": entity, "id": id, "status": "verified"}))
}

impl crate::products::AitableApi<'_> {
    /// 解析 AI 表格表 / 视图 / 记录 / 字段 / 表单 / App Page / Application / 流程 URL（dws `aitable +url-resolve`）。
    ///
    /// 默认只做严格本地解析；`verify=true` 时调用对应只读接口确认最深层目标及所属关系
    /// （仅 App 链接没有只读验证入口，明确拒绝）。返回 `{status, target, verified, verificationStatus, verification?}`。
    pub async fn resolve_url(&self, url: &str, verify: bool) -> ApiResult {
        let target = match parse_url(url) {
            Ok(t) => t,
            Err(e) => return ApiResult::err(&e),
        };
        let mut out = json!({
            "status": "resolved",
            "target": target,
            "verified": false,
            "verificationStatus": "not_requested",
        });
        if verify {
            match verify_target(self, &target).await {
                Ok(v) => {
                    out["verified"] = json!(true);
                    out["verificationStatus"] = json!("verified");
                    out["verification"] = v;
                }
                Err(e) => {
                    return ApiResult {
                        data: Some(json!({"target": target})),
                        ..ApiResult::err(&e)
                    }
                }
            }
        }
        ApiResult {
            ok: true,
            data: Some(out),
            ..Default::default()
        }
    }
}
