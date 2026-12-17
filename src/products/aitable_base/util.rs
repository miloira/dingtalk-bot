//! aitable_base 私有工具：调用路由、响应定位、组合命令回执、字段声明校验等。
//!
//! 对应 dws `internal/shortcut/aitable/{aitable,base_composite,composite_output,primary_doc}.go`、
//! `internal/aitablenavigation`、`internal/aitableprotocol/validation.go` 与
//! `internal/helpers/aitable{,_navigation,_create_wait}.go` 里的同名函数。
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::{DtError, DtResult};

/// aitable 主服务。
pub(super) const MAIN: &str = "aitable";
/// 历史拆分服务（dws `serverHelper`）。
pub(super) const HELPER: &str = "aitable-helper";
/// 组合命令回执版本（dws `aitableCompositeContractVersion`）。
pub(super) const COMPOSITE_VERSION: &str = "aitable.composite.v1";

/* ------------------------------------------------------------------ */
/* 错误与参数                                                          */
/* ------------------------------------------------------------------ */

pub(super) use crate::products::common::verr;

/// 响应 / 写后校验错误，`reason` 写进 `error_code`。
pub(super) fn aerr(reason: &str, msg: impl Into<String>) -> DtError {
    DtError::api(msg).with_code(reason)
}

/// 必填参数：去空白后不能为空。
pub(super) fn req(v: &str, flag: &str) -> DtResult<String> {
    let t = v.trim();
    if t.is_empty() {
        return Err(verr(format!("--{flag} 不能为空")));
    }
    Ok(t.to_string())
}

/// 逗号分隔 / 多值列表：拆分、去空白、丢弃空项（dws StringSlice + `trimNonEmpty` / `parseCSVValues`）。
pub(super) fn id_list(v: &[String]) -> Vec<String> {
    v.iter()
        .flat_map(|s| s.split(','))
        .map(|s| s.trim().trim_matches(|c| c == '"' || c == '\''))
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// dws `parseRecordIDs`：去空白、去重、排序；至少一个。
pub(super) fn unique_sorted_ids(v: &[String], flag: &str) -> DtResult<Vec<String>> {
    let mut ids = id_list(v);
    ids.sort();
    ids.dedup();
    if ids.is_empty() {
        return Err(verr(format!("--{flag} 必须至少包含一个非空 ID")));
    }
    Ok(ids)
}

/// JSON 参数：字符串按 JSON 解析，其他值原样使用。
pub(super) fn json_arg(v: &Value, flag: &str) -> DtResult<Value> {
    match v {
        Value::String(s) => {
            serde_json::from_str(s).map_err(|e| verr(format!("--{flag} JSON 解析失败: {e}")))
        }
        other => Ok(other.clone()),
    }
}

/// dws `parseJSONObject`。
pub(super) fn json_object(v: &Value, flag: &str) -> DtResult<Map<String, Value>> {
    match json_arg(v, flag)? {
        Value::Object(m) => Ok(m),
        other => Err(verr(format!(
            "--{flag} 必须是 JSON 对象，got {}",
            type_name(&other)
        ))),
    }
}

/// dws `parseJSONArray`。
pub(super) fn json_array(v: &Value, flag: &str) -> DtResult<Vec<Value>> {
    match json_arg(v, flag)? {
        Value::Array(a) => Ok(a),
        other => Err(verr(format!(
            "--{flag} 必须是 JSON 数组，got {}",
            type_name(&other)
        ))),
    }
}

pub(super) fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

pub(super) use crate::products::common::utf16_len;

/// dws `aitableprotocol.ValidateFieldName`。
pub(super) fn validate_field_name(v: &str) -> Result<(), String> {
    if v.trim().is_empty() {
        return Err("字段名称不能为空".into());
    }
    let n = utf16_len(v);
    if n > 150 {
        return Err(format!("字段名称最多 150 个 UTF-16 字符，当前为 {n}"));
    }
    Ok(())
}

/// dws `apperrors.IsMCPToolNotFound` 的标记词。
pub(super) fn tool_not_found(text: &str) -> bool {
    let m = text.to_lowercase();
    [
        "tool_not_found",
        "mcp_tool_not_found",
        "tool not found",
        "tool not registered",
        "tool not exist",
        "tool does not exist",
        "unknown tool",
        "no such tool",
        "未找到指定工具",
        "未找到工具",
        "工具不存在",
    ]
    .iter()
    .any(|k| m.contains(k))
}

fn err_text(e: &DtError) -> String {
    format!("{} {}", e.message, e.code.clone().unwrap_or_default())
}

fn result_text(r: &ApiResult) -> String {
    format!(
        "{} {}",
        r.error.clone().unwrap_or_default(),
        r.error_code.clone().unwrap_or_default()
    )
}

/* ------------------------------------------------------------------ */
/* ApiResult 构造                                                      */
/* ------------------------------------------------------------------ */

pub(super) fn ok_result(product: &str, tool: &str, data: Value) -> ApiResult {
    ApiResult {
        ok: true,
        data: Some(data),
        tool: Some(format!("{product}/{tool}")),
        ..Default::default()
    }
}

pub(super) fn err_result(product: &str, tool: &str, e: &DtError) -> ApiResult {
    ApiResult {
        tool: Some(format!("{product}/{tool}")),
        ..ApiResult::err(e)
    }
}

/// 失败但保留数据（dws `WithDetails(result)`）。
pub(super) fn err_with_data(product: &str, tool: &str, e: &DtError, data: Value) -> ApiResult {
    ApiResult {
        data: Some(data),
        ..err_result(product, tool, e)
    }
}

/// 写操作回执转 `DtResult`（失败时保留错误码）。
pub(super) fn write_value(r: &ApiResult) -> DtResult<Value> {
    if r.ok {
        return Ok(r.data.clone().unwrap_or(Value::Null));
    }
    let mut e = DtError::api(r.error.clone().unwrap_or_else(|| "写操作失败".into()));
    if let Some(c) = &r.error_code {
        e = e.with_code(c.clone());
    }
    Err(e)
}

/* ------------------------------------------------------------------ */
/* 调用                                                                */
/* ------------------------------------------------------------------ */

/// 只读调用，返回原始数据。
pub(super) async fn rd(
    bot: &DingTalkBot,
    product: &str,
    tool: &str,
    args: Value,
) -> DtResult<Value> {
    bot.caller().call(product, tool, args).await
}

/// 历史 `aitable-helper` 路由：先走 helper，若报“工具不存在”再走统一服务 `aitable`
/// （dws 由能力发现在两者之间选路；dingtalk-bot 没有 tools/list，用未找到工具的错误回退，未执行写入）。
pub(super) async fn rd_helper(
    bot: &DingTalkBot,
    tool: &str,
    args: Value,
) -> (String, DtResult<Value>) {
    match rd(bot, HELPER, tool, args.clone()).await {
        Err(e) if tool_not_found(&err_text(&e)) => (MAIN.into(), rd(bot, MAIN, tool, args).await),
        other => (HELPER.into(), other),
    }
}

/// helper 路由只读，包装成 `ApiResult`。
pub(super) async fn read_helper(bot: &DingTalkBot, tool: &str, args: Value) -> ApiResult {
    let (product, r) = rd_helper(bot, tool, args).await;
    match r {
        Ok(v) => ok_result(&product, tool, v),
        Err(e) => err_result(&product, tool, &e),
    }
}

/// helper 路由写入：helper 报“工具不存在”（未执行）时改走 `aitable`。
pub(super) async fn write_helper(
    bot: &DingTalkBot,
    meta: WriteMeta,
    tool: &str,
    args: DtResult<Value>,
) -> ApiResult {
    let retry = (meta.clone(), args.as_ref().ok().cloned());
    let r = bot.write(meta, HELPER, tool, args).await;
    if !r.ok && !r.dry_run && tool_not_found(&result_text(&r)) {
        if let (m, Some(a)) = retry {
            return bot.write(m, MAIN, tool, Ok(a)).await;
        }
    }
    r
}

/// dws `callCompatibleAITableRead`：首选工具不存在时才回退到旧工具名。
pub(super) async fn read_compat(
    bot: &DingTalkBot,
    preferred: &str,
    legacy: &str,
    args: Value,
) -> ApiResult {
    let r = bot.read(MAIN, preferred, args.clone()).await;
    if !r.ok && tool_not_found(&result_text(&r)) {
        return bot.read(MAIN, legacy, args).await;
    }
    r
}

/// 组合命令里的单次写入（受 dry_run 控制、写日志）。
pub(super) async fn wr(
    bot: &DingTalkBot,
    label: &str,
    tool: &str,
    to: Value,
    args: Value,
) -> DtResult<Value> {
    let r = bot
        .write(WriteMeta::new(label).to(to), MAIN, tool, Ok(args))
        .await;
    write_value(&r)
}

/// dws `callAitableUnifiedDataContext`：取 MCP 信封里非空的 `data`。
pub(super) fn unwrap_data(product: &str, tool: &str, raw: &Value) -> DtResult<Value> {
    let Some(env) = raw.as_object() else {
        return Err(aerr(
            "invalid_response",
            format!("{product}/{tool} 返回值不是 JSON 对象"),
        ));
    };
    match env.get("data") {
        Some(d) if !d.is_null() => Ok(d.clone()),
        _ => Err(aerr(
            "invalid_response",
            format!("{product}/{tool} 返回值缺少非空 data"),
        )),
    }
}

/// 只读 + 取 data。
pub(super) async fn read_data(
    bot: &DingTalkBot,
    product: &str,
    tool: &str,
    args: Value,
) -> ApiResult {
    match rd(bot, product, tool, args).await {
        Ok(v) => match unwrap_data(product, tool, &v) {
            Ok(d) => ok_result(product, tool, d),
            Err(e) => err_with_data(product, tool, &e, v),
        },
        Err(e) => err_result(product, tool, &e),
    }
}

/// 写入 + 取 data（dws `CallMCPWriteDataStrict` + data 校验）。
pub(super) async fn write_data(
    bot: &DingTalkBot,
    meta: WriteMeta,
    tool: &str,
    args: DtResult<Value>,
) -> ApiResult {
    let r = bot.write(meta, MAIN, tool, args).await;
    crate::products::oa::common::post_write(r, |v| unwrap_data(MAIN, tool, v))
}

/// dws `ExecuteAitableNavigationResult`：取 data，并按 `verificationStatus` 判定。
/// `verified` 成功；`pending` 且能给出恢复 ID 时成功（data 保留 pending，需只读核对）；
/// create/copy/update_base 允许缺少该字段；其余失败（`projection_unknown`）。
pub(super) fn navigation_result(tool: &str, args: &Value, r: ApiResult) -> ApiResult {
    let args = args.clone();
    let tool = tool.to_string();
    crate::products::oa::common::post_write(r, move |v| {
        let data = unwrap_data(MAIN, &tool, v)?;
        let Some(obj) = data.as_object() else {
            return Err(aerr(
                "invalid_response",
                format!("aitable/{tool} 返回的 data 不是 JSON 对象"),
            ));
        };
        let status = obj.get("verificationStatus");
        if status.is_none() && matches!(tool.as_str(), "create_base" | "copy_base" | "update_base")
        {
            return Ok(data);
        }
        match status.and_then(Value::as_str) {
            Some("verified") => return Ok(data),
            Some("pending") => {
                let mut base = sv(&args, &["baseId"]);
                let id = match tool.as_str() {
                    "create_base" | "copy_base" => {
                        base = sv(&data, &["baseId"]);
                        base.clone()
                    }
                    "update_base" => base.clone(),
                    "update_table" => sv(&args, &["tableId"]),
                    _ => String::new(),
                };
                if !base.trim().is_empty() && !id.trim().is_empty() {
                    return Ok(data);
                }
            }
            _ => {}
        }
        Err(aerr(
            "projection_unknown",
            "服务端核验状态无效或缺少恢复 ID，请保留回执并只读核对目标，不要自动重放写入",
        ))
    })
}

/* ------------------------------------------------------------------ */
/* 响应定位                                                            */
/* ------------------------------------------------------------------ */

/// dws `stringValue`：按顺序取第一个字符串值。
pub(super) fn sv(v: &Value, keys: &[&str]) -> String {
    for k in keys {
        if let Some(s) = v.get(*k).and_then(Value::as_str) {
            return s.to_string();
        }
    }
    String::new()
}

/// dws `parityResponseObject`：有 `data` 对象时取 `data`。
pub(super) fn response_object(v: &Value) -> &Value {
    match v.get("data") {
        Some(d @ Value::Object(_)) => d,
        _ => v,
    }
}

/// dws `findNamedObjectList`：递归找名字匹配（不区分大小写）的对象数组。
pub(super) fn find_named_list(v: &Value, names: &[&str]) -> Option<Vec<Value>> {
    let set: Vec<String> = names.iter().map(|n| n.to_lowercase()).collect();
    fn walk(cur: &Value, set: &[String]) -> Option<Vec<Value>> {
        let obj = cur.as_object()?;
        for (k, child) in obj {
            if set.contains(&k.to_lowercase()) {
                let items = child.as_array()?;
                if items.iter().all(Value::is_object) {
                    return Some(items.clone());
                }
                return None;
            }
        }
        for child in obj.values() {
            if let Some(found) = walk(child, set) {
                return Some(found);
            }
        }
        None
    }
    walk(v, &set)
}

/// dws `findStringByKeys`：递归找第一个非空字符串值（去空白）。
pub(super) fn find_string(v: &Value, keys: &[&str]) -> String {
    let set: Vec<String> = keys.iter().map(|n| n.to_lowercase()).collect();
    fn walk(cur: &Value, set: &[String]) -> String {
        match cur {
            Value::Object(m) => {
                for (k, child) in m {
                    if set.contains(&k.to_lowercase()) {
                        if let Some(s) = child.as_str().filter(|s| !s.trim().is_empty()) {
                            return s.trim().to_string();
                        }
                    }
                }
                for child in m.values() {
                    let f = walk(child, set);
                    if !f.is_empty() {
                        return f;
                    }
                }
                String::new()
            }
            Value::Array(a) => {
                for child in a {
                    let f = walk(child, set);
                    if !f.is_empty() {
                        return f;
                    }
                }
                String::new()
            }
            _ => String::new(),
        }
    }
    walk(v, &set)
}

/// dws `deepContainsString`。
pub(super) fn deep_contains(v: &Value, expected: &str) -> bool {
    match v {
        Value::Object(m) => m.values().any(|c| deep_contains(c, expected)),
        Value::Array(a) => a.iter().any(|c| deep_contains(c, expected)),
        Value::String(s) => s == expected,
        _ => false,
    }
}

pub(super) use crate::products::common::json_eq;

/// dws `declaredValueMatches`：对象按声明的键子集匹配，数组等长逐项匹配。
pub(super) fn declared_matches(actual: &Value, expected: &Value) -> bool {
    match expected {
        Value::Object(want) => {
            let Some(got) = actual.as_object() else {
                return false;
            };
            want.iter()
                .all(|(k, w)| got.get(k).is_some_and(|g| declared_matches(g, w)))
        }
        Value::Array(want) => {
            let Some(got) = actual.as_array() else {
                return false;
            };
            got.len() == want.len() && got.iter().zip(want).all(|(g, w)| declared_matches(g, w))
        }
        _ => json_eq(actual, expected),
    }
}

/// dws `resolveNamedList`：显式数组才算结果；缺失 / 形状错误是协议错误。
pub(super) fn resolve_named_list(
    op: &str,
    data: &Value,
    outer: &[&str],
    inner: &[&str],
) -> DtResult<Vec<Value>> {
    let Some(obj) = data.as_object() else {
        return Err(aerr(
            "invalid_response",
            format!("{op} response is nil and does not establish a list result"),
        ));
    };
    let mut invalid = Vec::new();
    for key in outer {
        let Some(value) = obj.get(*key) else {
            continue;
        };
        if let Some(list) = value.as_array() {
            return Ok(list.clone());
        }
        let Some(env) = value.as_object() else {
            invalid.push(format!("{key}={}", type_name(value)));
            continue;
        };
        let mut found_inner = false;
        for ik in inner {
            let Some(iv) = env.get(*ik) else {
                continue;
            };
            found_inner = true;
            if let Some(list) = iv.as_array() {
                return Ok(list.clone());
            }
            invalid.push(format!("{key}.{ik}={}", type_name(iv)));
        }
        if !found_inner {
            invalid.push(format!("{key} has no recognized collection"));
        }
    }
    if !invalid.is_empty() {
        return Err(aerr(
            "invalid_response",
            format!(
                "{op} response has no valid list collection ({})",
                invalid.join(", ")
            ),
        ));
    }
    Err(aerr(
        "invalid_response",
        format!("{op} response is missing its list collection"),
    ))
}

/// 列表项投影：按候选键取 id / name，保留 url / links（dws `baseListProject` / `templateSearchProject`）。
pub(super) fn project_list(
    op: &str,
    raw: Vec<Value>,
    id_key: &str,
    id_keys: &[&str],
    name_key: &str,
    name_keys: &[&str],
    keep_links: bool,
) -> DtResult<Vec<Value>> {
    let mut out = Vec::with_capacity(raw.len());
    for (i, item) in raw.into_iter().enumerate() {
        let Some(m) = item.as_object() else {
            return Err(aerr(
                "invalid_response",
                format!(
                    "{op} response item {i} must be an object, got {}",
                    type_name(&item)
                ),
            ));
        };
        let mut row = Map::new();
        if let Some(v) = id_keys.iter().find_map(|k| m.get(*k)) {
            row.insert(id_key.into(), v.clone());
        }
        if let Some(v) = name_keys.iter().find_map(|k| m.get(*k)) {
            row.insert(name_key.into(), v.clone());
        }
        if keep_links {
            for k in ["url", "links"] {
                if let Some(v) = m.get(k) {
                    row.insert(k.into(), v.clone());
                }
            }
        }
        if !row.contains_key(id_key) {
            return Err(aerr(
                "invalid_response",
                format!("{op} response item {i} is missing {id_key}"),
            ));
        }
        out.push(Value::Object(row));
    }
    Ok(out)
}

/// dws `aitabletarget.Pagination`：(游标, hasMore, hasMore 是否已知)。
pub(super) fn pagination(data: &Value) -> (String, bool, bool) {
    let Some(obj) = data.as_object() else {
        return (String::new(), false, false);
    };
    let mut cursor = String::new();
    for k in ["nextCursor", "cursor"] {
        if let Some(s) = obj
            .get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            cursor = s.trim().to_string();
            break;
        }
    }
    let (mut more, mut known) = (false, false);
    if let Some(b) = obj.get("hasMore").and_then(Value::as_bool) {
        more = b;
        known = true;
    }
    for k in ["data", "result", "page", "pagination", "meta"] {
        if let Some(nested @ Value::Object(_)) = obj.get(k) {
            let (n, m, kn) = pagination(nested);
            if cursor.is_empty() {
                cursor = n;
            }
            if !known && kn {
                more = m;
                known = true;
            }
        }
    }
    (cursor, more, known)
}

/// dws `validCompositeOpaqueID`。
pub(super) fn valid_opaque_id(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 512
        && !v.contains(['/', '?', '#'])
        && !v.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// dws `aitablenavigation.Preserve`：把回执里的 url / links / appId 补到目标（已有的不覆盖）。
pub(super) fn preserve_nav(target: &mut Map<String, Value>, receipt: &Value) {
    for k in ["url", "links", "appId"] {
        if !target.contains_key(k) {
            if let Some(v) = receipt.get(k) {
                target.insert(k.into(), v.clone());
            }
        }
    }
}

fn path_escape(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        let c = b as char;
        if c.is_ascii_alphanumeric() || "-_.~$&+,;=:@".contains(c) {
            out.push(c);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Go `url.Values.Encode`：键排序后 `k=v&...`，按查询串规则编码。
fn query_encode(pairs: &[(&str, &str)]) -> String {
    let mut sorted: Vec<&(&str, &str)> = pairs.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(sorted.iter().map(|(k, v)| (*k, *v)))
        .finish()
}

/// dws `aitablenavigation.Fields`：为新字段生成访问链接（`fields` / `links`）。
pub(super) fn field_navigation(base: &str, table: &str, ids: &[String], defs: &[Value]) -> Value {
    let mut fields = Vec::new();
    let mut links = Vec::new();
    for (i, id) in ids.iter().enumerate() {
        if base.trim().is_empty() || table.trim().is_empty() || id.trim().is_empty() {
            continue;
        }
        let inner = query_encode(&[("entrance", "data"), ("sheetId", table), ("fieldId", id)]);
        let url = format!(
            "https://alidocs.dingtalk.com/i/nodes/{}?{}",
            path_escape(base),
            query_encode(&[("iframeQuery", &inner)])
        );
        let mut field = json!({"baseId": base, "tableId": table, "fieldId": id, "url": url});
        let mut link =
            json!({"objectType": "field", "objectId": id, "relation": "target", "url": url});
        if let Some(name) = defs
            .get(i)
            .and_then(|d| d.get("fieldName"))
            .and_then(Value::as_str)
        {
            field["fieldName"] = json!(name);
            link["name"] = json!(name);
        }
        field["links"] = json!([link.clone()]);
        fields.push(field);
        links.push(link);
    }
    if !fields.is_empty() {
        let base_url = format!("https://alidocs.dingtalk.com/i/nodes/{}", path_escape(base));
        let inner = query_encode(&[("entrance", "data"), ("sheetId", table)]);
        let table_url = format!("{base_url}?{}", query_encode(&[("iframeQuery", &inner)]));
        links.push(json!({"objectType": "table", "objectId": table, "relation": "parent", "url": table_url}));
        links.push(
            json!({"objectType": "base", "objectId": base, "relation": "parent", "url": base_url}),
        );
    }
    json!({"fields": fields, "links": links})
}

/* ------------------------------------------------------------------ */
/* 字段声明（bootstrap / field create / table copy）                    */
/* ------------------------------------------------------------------ */

const BOOTSTRAP_FIELD_KEYS: [&str; 5] = ["fieldName", "type", "config", "description", "aiConfig"];

/// dws `validateBootstrapField`：返回去空白后的字段名。
pub(super) fn validate_bootstrap_field(raw: &Value, path: &str) -> Result<String, String> {
    let Some(field) = raw.as_object() else {
        return Err(format!("{path} 必须是 JSON 对象"));
    };
    let mut unknown: Vec<&String> = field
        .keys()
        .filter(|k| !BOOTSTRAP_FIELD_KEYS.contains(&k.as_str()))
        .collect();
    if !unknown.is_empty() {
        unknown.sort();
        return Err(format!(
            "{path} 包含未知属性 {:?}；只允许 fieldName、type、config、description、aiConfig",
            unknown[0]
        ));
    }
    let name = field.get("fieldName").and_then(Value::as_str);
    let ty = field.get("type").and_then(Value::as_str);
    let (Some(name), Some(ty)) = (name, ty) else {
        return Err(format!("{path} 必须包含非空字符串 fieldName 和 type"));
    };
    if name.trim().is_empty() || ty.trim().is_empty() {
        return Err(format!("{path} 必须包含非空字符串 fieldName 和 type"));
    }
    validate_field_name(name).map_err(|e| format!("{path}.fieldName: {e}"))?;
    if let Some(c) = field.get("config") {
        if !c.is_object() {
            return Err(format!("{path}.config 必须是 JSON 对象"));
        }
    }
    if let Some(raw) = field.get("aiConfig") {
        let Some(cfg) = raw.as_object() else {
            return Err(format!("{path}.aiConfig 必须是 JSON 对象"));
        };
        if cfg.get("type").and_then(Value::as_str) != Some("builtin") {
            let prompt = cfg.get("prompt").and_then(Value::as_array);
            let Some(prompt) = prompt.filter(|p| !p.is_empty()) else {
                return Err(format!("{path}.aiConfig.prompt 必须是非空片段数组"));
            };
            for part in prompt {
                let Some(p) = part.as_object() else {
                    return Err(format!("{path}.aiConfig.prompt 片段必须是对象"));
                };
                match p.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if sv(part, &["value"]).is_empty() {
                            return Err("prompt text 片段需要 value".into());
                        }
                    }
                    Some("fieldRef") => {
                        if sv(part, &["fieldId"]).is_empty() {
                            return Err("prompt fieldRef 片段需要 fieldId".into());
                        }
                    }
                    _ => return Err("prompt 片段 type 只支持 text/fieldRef".into()),
                }
            }
            let expected = match cfg.get("outputType").and_then(Value::as_str).unwrap_or("") {
                "text" => "text",
                "select" => "singleSelect",
                "multiSelect" => "multipleSelect",
                "number" => "number",
                "currency" => "currency",
                "image" | "video" => "attachment",
                _ => "",
            };
            if expected.is_empty() || expected != ty {
                return Err(format!("{path}.aiConfig.outputType 与字段 type 不匹配"));
            }
        }
    }
    if let Some(d) = field.get("description") {
        if !d.is_string() {
            return Err(format!("{path}.description 必须是字符串"));
        }
    }
    Ok(name.trim().to_string())
}

/// dws `validateCreateTableCapabilities`。
pub(super) fn validate_create_table_capabilities(
    fields: &[Value],
    path: &str,
) -> Result<(), String> {
    for (i, f) in fields.iter().enumerate() {
        let ai_builtin = f.pointer("/aiConfig/type").and_then(Value::as_str) == Some("builtin");
        let config = f.get("config").filter(|c| c.is_object());
        let deco_builtin = config
            .and_then(|c| c.pointer("/decoratorConfigs/type"))
            .and_then(Value::as_str)
            == Some("builtin");
        let ty = f.get("type").and_then(Value::as_str).unwrap_or("");
        if ty == "object" || ai_builtin || deco_builtin {
            return Err(format!(
                "{path}[{i}] 的 builtin 配置或 object 字段不支持组合建表；请先创建普通表，再用 field create 或 field update 配置内置 AI 字段"
            ));
        }
        if let Some(c) = config {
            if !matches!(ty, "number" | "currency" | "date" | "progress" | "formula")
                && c.get("formatter").is_some()
            {
                return Err(format!(
                    "{path}[{i}].config.formatter 不适用于 type={ty}；只有 number、currency、date、progress、formula 支持 formatter，createdTime 等系统字段不传 config"
                ));
            }
        }
    }
    Ok(())
}

/// dws `parseBootstrapFields`：≤100 个、逐项校验、不重名。
pub(super) fn parse_bootstrap_fields(v: &Value) -> DtResult<Vec<Value>> {
    let fields = match json_arg(v, "fields") {
        Ok(Value::Array(a)) => a,
        Ok(_) => return Err(verr("--fields 必须是 JSON 数组")),
        Err(e) => return Err(verr(format!("--fields 不是合法 JSON 数组：{}", e.message))),
    };
    if fields.len() > 100 {
        return Err(verr("--fields 最多接受 100 个字段"));
    }
    let mut seen = std::collections::HashSet::new();
    for (i, f) in fields.iter().enumerate() {
        let name = validate_bootstrap_field(f, &format!("--fields[{i}]")).map_err(verr)?;
        if !seen.insert(name.clone()) {
            return Err(verr(format!("--fields[{i}].fieldName {name:?} 不能重复")));
        }
    }
    Ok(fields)
}

/// dws `verifyDeclaredFieldStructures`：按名称唯一匹配，核对 type 与声明的 config / aiConfig / description。
pub(super) fn verify_declared_fields(actual: &[Value], expected: &[Value]) -> Result<(), String> {
    for (i, raw) in expected.iter().enumerate() {
        if !raw.is_object() {
            return Err(format!("declared field at index {i} is not an object"));
        }
        let name = sv(raw, &["fieldName", "name"]).trim().to_string();
        let matches: Vec<&Value> = actual
            .iter()
            .filter(|f| {
                let n = sv(f, &["fieldName", "name"]);
                !n.trim().is_empty() && n.trim() == name
            })
            .collect();
        if matches.is_empty() {
            return Err(format!(
                "field read-back is missing declared field {name:?}"
            ));
        }
        if matches.len() != 1 {
            return Err(format!(
                "field read-back contains {} fields named {name:?}",
                matches.len()
            ));
        }
        let got = matches[0];
        let want_type = sv(raw, &["type"]).trim().to_string();
        let got_type = sv(got, &["type", "fieldType"]).trim().to_string();
        if got_type != want_type {
            return Err(format!(
                "field {name:?} type mismatch: got {got_type:?}, want {want_type:?}"
            ));
        }
        for k in ["config", "aiConfig", "description"] {
            let Some(w) = raw.get(k) else {
                continue;
            };
            match got.get(k) {
                Some(g) if declared_matches(g, w) => {}
                _ => return Err(format!("field {name:?} {k} mismatch")),
            }
        }
    }
    Ok(())
}

/* ------------------------------------------------------------------ */
/* 组合命令回执                                                        */
/* ------------------------------------------------------------------ */

/// dws `compositeResult`（`aitable.composite.v1`）。
#[derive(Debug, Clone)]
pub(super) struct Composite {
    pub operation: String,
    pub status: String,
    pub executed: bool,
    pub retryable: bool,
    pub requested: usize,
    pub completed: usize,
    pub failed: usize,
    pub resolved: Map<String, Value>,
    pub plan: Vec<Value>,
    pub steps: Vec<Value>,
    pub verification: Option<Value>,
    pub checkpoint: Option<Value>,
    pub next: String,
    pub effects: Vec<Value>,
    pub warnings: Vec<String>,
    pub result: Option<Map<String, Value>>,
}

impl Composite {
    pub fn new(operation: &str) -> Self {
        Composite {
            operation: operation.into(),
            status: "success".into(),
            executed: true,
            retryable: false,
            requested: 0,
            completed: 0,
            failed: 0,
            resolved: Map::new(),
            plan: Vec::new(),
            steps: Vec::new(),
            verification: None,
            checkpoint: None,
            next: String::new(),
            effects: Vec::new(),
            warnings: Vec::new(),
            result: None,
        }
    }

    pub fn result_mut(&mut self) -> &mut Map<String, Value> {
        self.result.get_or_insert_with(Map::new)
    }

    pub fn to_value(&self) -> Value {
        let mut m = Map::new();
        m.insert("contractVersion".into(), json!(COMPOSITE_VERSION));
        m.insert("operation".into(), json!(self.operation));
        m.insert("status".into(), json!(self.status));
        m.insert("executed".into(), json!(self.executed));
        m.insert("retryable".into(), json!(self.retryable));
        for (k, n) in [
            ("requestedCount", self.requested),
            ("completedCount", self.completed),
            ("failedCount", self.failed),
        ] {
            if n > 0 {
                m.insert(k.into(), json!(n));
            }
        }
        if !self.resolved.is_empty() {
            m.insert("resolved".into(), Value::Object(self.resolved.clone()));
        }
        if !self.plan.is_empty() {
            m.insert("plan".into(), json!(self.plan));
        }
        if !self.steps.is_empty() {
            m.insert("completedSteps".into(), json!(self.steps));
        }
        if let Some(v) = &self.verification {
            m.insert("verification".into(), v.clone());
        }
        if let Some(v) = &self.checkpoint {
            m.insert("checkpoint".into(), v.clone());
        }
        if !self.next.is_empty() {
            m.insert("nextCommand".into(), json!(self.next));
        }
        if !self.effects.is_empty() {
            m.insert("knownSideEffects".into(), json!(self.effects));
        }
        if !self.warnings.is_empty() {
            m.insert("warnings".into(), json!(self.warnings));
        }
        if let Some(r) = &self.result {
            if !r.is_empty() {
                m.insert("result".into(), Value::Object(r.clone()));
            }
        }
        Value::Object(m)
    }

    /// 成功。
    pub fn success(&self, tool: &str) -> ApiResult {
        ok_result(MAIN, tool, self.to_value())
    }

    /// dry_run：只返回计划。
    pub fn planned(mut self, tool: &str) -> ApiResult {
        self.status = "planned".into();
        self.executed = false;
        ApiResult {
            dry_run: true,
            ..ok_result(MAIN, tool, self.to_value())
        }
    }

    /// dws `compositeError`：`ok=false`，`error_code=aitable_composite_<status>`，data 保留完整回执。
    pub fn fail(mut self, tool: &str, cause: impl std::fmt::Display, retryable: bool) -> ApiResult {
        self.retryable = retryable;
        if self.status == "success" {
            self.status = "unknown".into();
        }
        let e = aerr(
            &format!("aitable_composite_{}", self.status),
            format!(
                "AI Table composite {} ended with status {}: {cause}（检查 data 后再决定是否重试；unknown 表示远端效果无法证明）",
                self.operation, self.status
            ),
        );
        err_with_data(MAIN, tool, &e, self.to_value())
    }
}

/// 组合命令步骤（dws `compositeStep`）。
pub(super) fn step(index: usize, name: &str, tool: &str, status: &str) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("index".into(), json!(index));
    m.insert("name".into(), json!(name));
    if !tool.is_empty() {
        m.insert("tool".into(), json!(tool));
    }
    m.insert("status".into(), json!(status));
    m
}

/// 带 count 的步骤。
pub(super) fn step_n(
    index: usize,
    name: &str,
    tool: &str,
    status: &str,
    offset: usize,
    count: usize,
) -> Map<String, Value> {
    let mut m = step(index, name, tool, status);
    if offset > 0 {
        m.insert("offset".into(), json!(offset));
    }
    if count > 0 {
        m.insert("count".into(), json!(count));
    }
    m
}

/// 只读回读等待（dws `bootstrapReadbackWait` 等）。
pub(super) async fn sleep(d: Duration) {
    tokio::time::sleep(d).await;
}

/// 只读查询记录 ID（dws `recordID`）。
pub(super) fn record_id(r: &Value) -> String {
    for k in ["recordId", "record_id", "id"] {
        if let Some(s) = r
            .get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return s.trim().to_string();
        }
    }
    String::new()
}
