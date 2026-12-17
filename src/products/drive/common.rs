//! drive / wiki 共用：严格响应校验（dws `requireDriveResponse` / `requireDriveObject` / `requireDriveWrite` /
//! `requireDriveCollection` 及 wiki 同名函数）、行投影、分页收集与带 details 的失败结果。

use serde_json::{json, Map, Value};

use crate::bot::ApiResult;
use crate::dingtalk::{DtError, DtResult, ToolCaller};

pub(crate) type Obj = Map<String, Value>;

/// 失败：错误 + 可选 details（dws `apperrors.WithDetails`，放进 `ApiResult.data`）。
#[derive(Debug)]
pub(crate) struct Fail {
    pub e: DtError,
    pub details: Option<Value>,
}

impl From<DtError> for Fail {
    fn from(e: DtError) -> Self {
        Fail { e, details: None }
    }
}

pub(crate) type FResult<T> = Result<T, Fail>;

impl Fail {
    pub fn with(e: DtError, details: Value) -> Self {
        Fail {
            e,
            details: Some(details),
        }
    }
}

/// 响应校验错误（`error_code` = dws reason）。
pub(crate) fn rerr(_op: &str, reason: &str, msg: impl Into<String>) -> DtError {
    DtError::api(msg).with_code(reason)
}

pub(crate) use crate::products::common::verr;

/// 把流程结果变成 `ApiResult`（`tool` = `op`，如 `drive/list_files`）。
pub(crate) fn finish(op: &str, r: FResult<Value>) -> ApiResult {
    match r {
        Ok(v) => ApiResult {
            ok: true,
            data: Some(v),
            tool: Some(op.to_string()),
            ..Default::default()
        },
        Err(f) => ApiResult {
            tool: Some(op.to_string()),
            data: f.details,
            ..ApiResult::err(&f.e)
        },
    }
}

/// 写操作已执行（非 dry_run / 非重复）后才继续核验。
pub(crate) fn proceed(r: &ApiResult) -> bool {
    r.ok && !r.dry_run && !r.already_sent
}

/// 写后核验结果合并进写回执：成功替换 `data`；失败 `ok=false`，`data` 为 details 或 `{ "receipt": 原回执 }`。
pub(crate) fn settle(mut r: ApiResult, v: FResult<Value>) -> ApiResult {
    match v {
        Ok(d) => r.data = Some(d),
        Err(f) => {
            let receipt = r.data.take().unwrap_or(Value::Null);
            r.ok = false;
            r.error = Some(f.e.message.clone());
            r.error_code = f.e.code.clone();
            r.data = Some(match f.details {
                Some(Value::Object(mut m)) => {
                    m.entry("receipt").or_insert(receipt);
                    Value::Object(m)
                }
                Some(d) => json!({ "details": d, "receipt": receipt }),
                None => json!({ "receipt": receipt }),
            });
        }
    }
    r
}

pub(crate) fn obj(v: &Value) -> Obj {
    v.as_object().cloned().unwrap_or_default()
}

pub(crate) use crate::products::common::first_str as first_string;

/// 先本层，再 `result` / `data` 一层。dws `nestedString`。
pub(crate) fn nested_string(m: &Obj, keys: &[&str]) -> String {
    let v = first_string(m, keys);
    if !v.is_empty() {
        return v;
    }
    for w in ["result", "data"] {
        if let Some(Value::Object(inner)) = m.get(w) {
            let v = first_string(inner, keys);
            if !v.is_empty() {
                return v;
            }
        }
    }
    String::new()
}

/// 布尔字段（只认 JSON 布尔）。dws `boolField`。
pub(crate) fn bool_field(m: &Obj, keys: &[&str]) -> Option<bool> {
    keys.iter().find_map(|k| m.get(*k).and_then(Value::as_bool))
}

/// 整数字段：整数、无小数的浮点数、可解析的字符串。dws `firstInt64`。
pub(crate) fn first_int64(m: &Obj, keys: &[&str]) -> Option<i64> {
    for k in keys {
        match m.get(*k) {
            Some(Value::Number(n)) => {
                if let Some(i) = n.as_i64() {
                    return Some(i);
                }
                if let Some(f) = n.as_f64() {
                    if f.is_finite() && f.fract() == 0.0 && f.abs() < 9.2e18 {
                        return Some(f as i64);
                    }
                }
            }
            Some(Value::String(s)) => {
                if let Ok(i) = s.trim().parse::<i64>() {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// dws `requireDriveResponse`：空响应、`success` 非布尔、`success=false` 都失败。
pub(crate) fn require_response(data: &Value, op: &str) -> DtResult<Obj> {
    let m = obj(data);
    if m.is_empty() {
        return Err(rerr(
            op,
            "empty_tool_response",
            "服务返回空响应，无法证明操作成功",
        ));
    }
    if let Some(s) = m.get("success") {
        let Some(b) = s.as_bool() else {
            return Err(rerr(op, "malformed_success", "响应 success 字段不是布尔值"));
        };
        if !b {
            let mut msg = first_string(&m, &["errorMsg", "message", "error"]);
            if msg.is_empty() {
                msg = "服务明确返回 success=false".into();
            }
            return Err(rerr(op, "remote_failure", msg));
        }
    }
    Ok(m)
}

/// dws `requireDriveObject`：取 `result` / `data` 对象；都没有时整体（但不能只有一个字段）。
pub(crate) fn require_object(data: &Value, op: &str) -> DtResult<Obj> {
    let m = require_response(data, op)?;
    for (w, reason, msg) in [
        ("result", "malformed_result", "响应 result 缺失有效对象"),
        ("data", "malformed_data", "响应 data 缺失有效对象"),
    ] {
        if let Some(v) = m.get(w) {
            return match v {
                Value::Object(o) if !o.is_empty() => Ok(o.clone()),
                _ => Err(rerr(op, reason, msg)),
            };
        }
    }
    if m.len() == 1 {
        return Err(rerr(
            op,
            "missing_business_result",
            "响应没有可验证的业务对象",
        ));
    }
    Ok(m)
}

/// dws `requireDriveWrite`：必须有 `success=true`。
pub(crate) fn require_write(data: &Value, op: &str) -> DtResult<Obj> {
    let m = require_response(data, op)?;
    if m.get("success").and_then(Value::as_bool) != Some(true) {
        return Err(rerr(
            op,
            "missing_terminal_success",
            "写操作响应没有 success=true 终态证据",
        ));
    }
    Ok(m)
}

/// dws `requireDriveCollection`：在顶层 / `result` / `data` 里找第一个声明的数组键，元素必须都是对象。
/// 返回 (元素, 所在容器)。
pub(crate) fn require_collection(
    data: &Value,
    op: &str,
    keys: &[&str],
) -> DtResult<(Vec<Value>, Obj)> {
    let m = require_response(data, op)?;
    let mut containers = vec![m.clone()];
    for w in ["result", "data"] {
        if let Some(v) = m.get(w) {
            let Value::Object(inner) = v else {
                return Err(rerr(
                    op,
                    "malformed_envelope",
                    format!("响应 {w} 字段不是对象"),
                ));
            };
            containers.push(inner.clone());
        }
    }
    for c in &containers {
        for k in keys {
            let Some(v) = c.get(*k) else { continue };
            let Value::Array(items) = v else {
                return Err(rerr(
                    op,
                    "malformed_collection",
                    format!("响应 {k} 字段不是数组"),
                ));
            };
            if let Some(i) = items.iter().position(|x| !x.is_object()) {
                return Err(rerr(
                    op,
                    "malformed_collection_item",
                    format!("响应 {k}[{i}] 不是对象"),
                ));
            }
            return Ok((items.clone(), c.clone()));
        }
    }
    Err(rerr(
        op,
        "missing_collection",
        "响应缺少声明的业务数组；不能把缺字段投影成空结果",
    ))
}

pub(crate) type Aliases<'a> = &'a [(&'a str, &'a [&'a str])];

/// dws `projectDriveRows`：每个规范字段取第一个非 null 的候选字段。
pub(crate) fn project_rows(items: &[Value], aliases: Aliases) -> Vec<Value> {
    items
        .iter()
        .map(|it| {
            let mut row = Map::new();
            for (canon, cands) in aliases {
                if let Some(v) = cands
                    .iter()
                    .find_map(|c| it.get(*c).filter(|v| !v.is_null()))
                {
                    row.insert((*canon).to_string(), v.clone());
                }
            }
            Value::Object(row)
        })
        .collect()
}

/// dws `projectWikiRowsPreservingSource`：保留原字段，缺失的规范字段再按候选补齐。
pub(crate) fn project_rows_keep(items: &[Value], aliases: Aliases) -> Vec<Value> {
    items
        .iter()
        .map(|it| {
            let mut row = obj(it);
            for (canon, cands) in aliases {
                if row.get(*canon).is_some_and(|v| !v.is_null()) {
                    continue;
                }
                if let Some(v) = cands
                    .iter()
                    .find_map(|c| it.get(*c).filter(|v| !v.is_null()))
                {
                    row.insert((*canon).to_string(), v.clone());
                }
            }
            Value::Object(row)
        })
        .collect()
}

/// dws `addDrivePagination`。
pub(crate) fn add_pagination(out: &mut Obj, c: &Obj) {
    for (src, dst) in [
        ("nextCursor", "nextCursor"),
        ("nextToken", "nextCursor"),
        ("nextPageToken", "nextCursor"),
        ("hasMore", "hasMore"),
    ] {
        if let Some(v) = c.get(src).filter(|v| !v.is_null()) {
            out.insert(dst.into(), v.clone());
        }
    }
}

/// dws `drivePageOptions`。
pub(crate) struct PageOpts<'a> {
    pub page_all: bool,
    pub page_size: i64,
    pub max_pages: i64,
    pub max_items: i64,
    pub cursor: String,
    pub server: &'a str,
    pub tool: &'a str,
    pub output_key: &'a str,
    pub size_param: &'a str,
    pub cursor_param: &'a str,
    pub keys: &'a [&'a str],
    pub aliases: Aliases<'a>,
}

fn page_item_key(item: &Value) -> String {
    for k in ["nodeId", "dentryId", "id", "docUrl", "url"] {
        if let Some(Value::String(s)) = item.get(k) {
            if !s.trim().is_empty() {
                return format!("{k}:{}", s.trim());
            }
        }
    }
    String::new()
}

fn page_error(
    o: &PageOpts,
    reason: &str,
    cause: Option<&DtError>,
    page: usize,
    items: &[Value],
    request: &str,
    retry: bool,
) -> Fail {
    let mut msg = format!("{} 分页未完成，已在第 {page} 页停止", o.tool);
    if let Some(c) = cause {
        msg.push_str(": ");
        msg.push_str(&c.message);
    }
    let mut d = Map::new();
    d.insert("status".into(), json!("partial_success"));
    d.insert("complete".into(), json!(false));
    d.insert("reason".into(), json!(reason));
    d.insert("page".into(), json!(page));
    d.insert("count".into(), json!(items.len()));
    d.insert(o.output_key.into(), json!(items));
    if !request.is_empty() {
        d.insert("requestCursor".into(), json!(request));
        if retry {
            d.insert("retryCursor".into(), json!(request));
        }
    }
    let mut e = DtError::api(msg).with_code(format!("drive_pagination_{reason}"));
    if let Some(s) = cause.and_then(|c| c.http_status) {
        e = e.with_status(s);
    }
    Fail::with(e, Value::Object(d))
}

/// dws `collectDrivePages` + `outputDrivePageResult`：严格分页，返回 `{<key>: [...], count, hasMore, nextCursor?}`。
pub(crate) async fn collect_pages(
    caller: &dyn ToolCaller,
    base: Obj,
    mut o: PageOpts<'_>,
) -> FResult<Value> {
    if o.max_pages <= 0 {
        o.max_pages = 20;
    }
    if o.max_items <= 0 {
        o.max_items = 500;
    }
    let page_limit = if o.page_all { o.max_pages } else { 1 };
    let mut items: Vec<Value> = Vec::new();
    let mut seen_items = std::collections::HashSet::new();
    let mut seen_cursors = std::collections::HashSet::new();
    let mut cursor = o.cursor.trim().to_string();
    if !cursor.is_empty() {
        seen_cursors.insert(cursor.clone());
    }
    let mut pages = 0usize;
    let mut page = 1i64;
    loop {
        let remaining = o.max_items - items.len() as i64;
        let req = o.page_size.min(remaining);
        let mut params = base.clone();
        params.insert(o.size_param.into(), json!(req));
        if !cursor.is_empty() {
            params.insert(o.cursor_param.into(), json!(cursor));
        }
        let data = match caller.call(o.server, o.tool, Value::Object(params)).await {
            Ok(d) => d,
            Err(e) => {
                return Err(page_error(
                    &o,
                    "page_read_failed",
                    Some(&e),
                    page as usize,
                    &items,
                    &cursor,
                    true,
                ))
            }
        };
        pages += 1;
        let op = format!("{}/{}", o.server, o.tool);
        let (raw, state) = match require_collection(&data, &op, o.keys) {
            Ok(x) => x,
            Err(e) => {
                return Err(page_error(
                    &o,
                    "invalid_page",
                    Some(&e),
                    page as usize,
                    &items,
                    &cursor,
                    false,
                ))
            }
        };
        let projected = project_rows(&raw, o.aliases);
        let mut page_items = Vec::new();
        let mut page_seen = std::collections::HashSet::new();
        for it in &projected {
            let k = page_item_key(it);
            if !k.is_empty() && (seen_items.contains(&k) || page_seen.contains(&k)) {
                continue;
            }
            if !k.is_empty() {
                page_seen.insert(k);
            }
            page_items.push(it.clone());
        }
        if page_items.len() as i64 > remaining {
            return Err(page_error(
                &o,
                "page_size_exceeded",
                None,
                page as usize,
                &items,
                &cursor,
                false,
            ));
        }
        for it in page_items {
            let k = page_item_key(&it);
            if !k.is_empty() {
                seen_items.insert(k);
            }
            items.push(it);
        }
        let has_more = bool_field(&state, &["hasMore", "has_more"]);
        let next = first_string(
            &state,
            &[
                "nextCursor",
                "nextToken",
                "nextPageToken",
                "next_page_token",
            ],
        );
        if has_more == Some(false) && !next.is_empty() {
            return Err(page_error(
                &o,
                "inconsistent_state",
                None,
                page as usize,
                &items,
                &cursor,
                false,
            ));
        }
        let exhausted = match (has_more, next.is_empty()) {
            (Some(false), _) => true,
            (Some(true), true) => {
                return Err(page_error(
                    &o,
                    "missing_next_cursor",
                    None,
                    page as usize,
                    &items,
                    &cursor,
                    false,
                ))
            }
            (_, false) => false,
            (None, true) if (projected.len() as i64) < req => true,
            (None, true) => {
                return Err(page_error(
                    &o,
                    "pagination_unproven",
                    None,
                    page as usize,
                    &items,
                    &cursor,
                    false,
                ))
            }
        };
        if !exhausted && seen_cursors.contains(&next) {
            return Err(page_error(
                &o,
                "stalled_cursor",
                None,
                page as usize,
                &items,
                &cursor,
                false,
            ));
        }
        if exhausted || !o.page_all || items.len() as i64 >= o.max_items || page == page_limit {
            let mut out = Map::new();
            let n = items.len();
            out.insert(o.output_key.into(), Value::Array(items));
            out.insert("count".into(), json!(n));
            out.insert("hasMore".into(), json!(!exhausted));
            if !next.is_empty() {
                out.insert("nextCursor".into(), json!(next));
            }
            out.insert("pages".into(), json!(pages));
            return Ok(Value::Object(out));
        }
        seen_cursors.insert(next.clone());
        cursor = next;
        page += 1;
    }
}

/// dws `--page-all` 校验（`validateDriveAutoPagination`）。
pub(crate) fn validate_auto_page(
    page_all: bool,
    max_pages: Option<i64>,
    max_items: Option<i64>,
) -> DtResult<(i64, i64)> {
    if !page_all {
        if max_pages.is_some() || max_items.is_some() {
            return Err(verr("--max-pages/--max-items 仅与 --page-all 一起使用"));
        }
        return Ok((20, 500));
    }
    let p = max_pages.unwrap_or(20);
    let i = max_items.unwrap_or(500);
    if p <= 0 {
        return Err(verr("--max-pages 必须大于 0"));
    }
    if i <= 0 {
        return Err(verr("--max-items 必须大于 0"));
    }
    Ok((p, i))
}

/// `Option<String>` 去空白后非空。
pub(crate) fn some(v: &Option<String>) -> Option<String> {
    v.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub(crate) fn required(v: &str, flag: &str) -> DtResult<String> {
    let t = v.trim();
    if t.is_empty() {
        Err(verr(format!("flag --{flag} is required")))
    } else {
        Ok(t.to_string())
    }
}

/// 结果里的 `result` 对象（没有时整体）。
pub(crate) fn unwrap_result(v: &Value) -> Obj {
    match v.get("result") {
        Some(Value::Object(m)) => m.clone(),
        _ => obj(v),
    }
}

/// dws `normalizePermissionRole`。
pub(crate) fn role(raw: &str) -> String {
    raw.trim().to_uppercase()
}

/// dws `parseRoleList`。
pub(crate) fn role_list(raw: &str) -> Vec<String> {
    raw.split(',').map(role).filter(|s| !s.is_empty()).collect()
}

/// dws `collectUserIDs`（`--users` 逗号分隔）。
pub(crate) fn user_ids(raw: &str) -> DtResult<Vec<String>> {
    let v: Vec<String> = raw
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if v.is_empty() {
        return Err(verr("--users is required (at least one userId)"));
    }
    Ok(v)
}

/// dws `collectMembers`：`--members` JSON 数组（新格式），1-30 个；USER/DEPT/TAG 需 corpId；
/// `only_type_id=false` 时每项需 roleId（转大写）。
pub(crate) fn members(raw: &str, only_type_id: bool) -> DtResult<Vec<Value>> {
    if raw.is_empty() {
        return Ok(vec![]);
    }
    let parsed: Value =
        serde_json::from_str(raw).map_err(|e| verr(format!("--members JSON 解析失败: {e}")))?;
    let Value::Array(arr) = parsed else {
        return Err(verr("--members JSON 解析失败: 不是数组"));
    };
    if arr.is_empty() {
        return Err(verr("--members 不能为空数组"));
    }
    if arr.len() > 30 {
        return Err(verr("--members 单次最多 30 个成员，超出请分批调用"));
    }
    let mut out = Vec::new();
    for (i, m) in arr.into_iter().enumerate() {
        let Value::Object(mut m) = m else {
            return Err(verr(format!("--members JSON 解析失败: 第 {i} 项不是对象")));
        };
        let Some(t) = m.get("type").and_then(Value::as_str).map(str::to_string) else {
            return Err(verr(format!("--members[{i}] 缺少必填字段 type")));
        };
        if !m.get("id").is_some_and(Value::is_string) {
            return Err(verr(format!("--members[{i}] 缺少必填字段 id")));
        }
        if matches!(t.as_str(), "USER" | "DEPT" | "TAG")
            && m.get("corpId").is_none_or(Value::is_null)
        {
            return Err(verr(format!(
                "--members[{i}] 类型 {t} 需携带 corpId 以确定所属组织"
            )));
        }
        if !only_type_id {
            let Some(r) = m.get("roleId").and_then(Value::as_str).map(role) else {
                return Err(verr(format!("--members[{i}] 缺少必填字段 roleId")));
            };
            m.insert("roleId".into(), json!(r));
        }
        out.push(Value::Object(m));
    }
    Ok(out)
}

/// dws `validateMembersExclusivity`。
pub(crate) fn members_exclusive(members: &str, users: &str, role: &str) -> DtResult<()> {
    let (hm, hu) = (!members.is_empty(), !users.is_empty());
    if hm && hu {
        return Err(verr("--members 与 --users 互斥，不可同时传递"));
    }
    if !hm && !hu {
        return Err(verr("必须指定 --members（新格式）或 --users（旧格式）之一"));
    }
    if hm && !role.is_empty() {
        return Err(verr(
            "--members 新格式下不需要 --role，每个 member 携带独立 roleId",
        ));
    }
    Ok(())
}

/// dws `permissionPageSizeFromFlags`：1..50。
pub(crate) fn perm_page_size(limit: Option<i64>) -> DtResult<Option<i64>> {
    match limit {
        None => Ok(None),
        Some(n) if (1..=50).contains(&n) => Ok(Some(n)),
        Some(n) => Err(verr(format!(
            "--limit 取值范围为 1..50（服务端 pageSize 上限 50），当前值 {n}"
        ))),
    }
}

/// dws `validateDocFolderID`：纯数字通常是钉盘 dentryId，不是文档 folder nodeId。
pub(crate) fn validate_doc_folder(folder: &str) -> DtResult<()> {
    let v = folder.trim();
    if v.is_empty() || v.contains("alidocs.dingtalk.com") || !v.bytes().all(|b| b.is_ascii_digit())
    {
        return Ok(());
    }
    Err(verr(format!(
        "invalid doc --folder {folder:?}: pure numeric IDs are usually drive dentryId/parent-id values, not DingTalk doc folder nodeId values; use a doc folder nodeId or alidocs folder URL, or omit --folder to use the default doc root"
    )))
}

/// dws `validateDriveParentID`：纯数字通常是 dentryId，不是钉盘父目录 dentryUuid。
pub(crate) fn validate_drive_parent(parent: &str) -> DtResult<()> {
    let v = parent.trim();
    if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(());
    }
    Err(verr(format!(
        "invalid drive --folder {parent:?}: pure numeric IDs are usually dentryId values for chat --dentry-id, not drive parent dentryUuid values; use a parent folder dentryUuid from drive list or omit --folder to use the space root"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_strictness() {
        let op = "x/y";
        assert!(require_collection(&json!({}), op, &["items"]).is_err());
        assert_eq!(
            require_collection(&json!({ "result": { "items": [] } }), op, &["items"])
                .unwrap()
                .0
                .len(),
            0
        );
        let e =
            require_collection(&json!({ "result": { "items": [1] } }), op, &["items"]).unwrap_err();
        assert_eq!(e.code.as_deref(), Some("malformed_collection_item"));
        let e = require_collection(&json!({ "a": 1 }), op, &["items"]).unwrap_err();
        assert_eq!(e.code.as_deref(), Some("missing_collection"));
        let e = require_object(&json!({ "success": false, "message": "no" }), op).unwrap_err();
        assert_eq!(e.message, "no");
        assert!(require_object(&json!({ "only": 1 }), op).is_err());
        assert!(require_write(&json!({ "result": {} }), op).is_err());
    }

    #[test]
    fn members_parse() {
        assert!(members(r#"[{"type":"USER","id":"u"}]"#, true).is_err());
        let m = members(
            r#"[{"type":"USER","id":"u","corpId":"c","roleId":"reader"}]"#,
            false,
        )
        .unwrap();
        assert_eq!(m[0]["roleId"], "READER");
        assert!(members("[]", true).is_err());
        assert!(validate_doc_folder("123").is_err());
        assert!(validate_doc_folder("abc").is_ok());
        assert!(validate_drive_parent("123").is_err());
    }
}
