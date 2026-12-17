//! 写后读回的单元格比较（`+form-submit` 用）。
//!
//! 移植自 dws `internal/shortcut/aitable/record_upsert_by_key.go`（`verifyRecordCells`、
//! `recordCellValueEqual`、`recordNumericValue`、`recordCellsMayNeedFields`、`recordFieldTypeResolver`、
//! `recordVerificationCells`、`loadRecordFields`）、`record_date_projection.go`、
//! `record_attachment_verification.go`。只有 `get_fields` 证明字段类型后才接受数值、日期、URL、
//! 选项与附件的投影差异；数值按十进制精确比较（dws 用 `big.Rat`）。

use std::collections::HashMap;

use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, TimeZone, Timelike};
use serde_json::{json, Value};

use super::common::*;
use crate::bot::Client;
use crate::dingtalk::{DtError, DtResult};
use crate::products::oa::common::rerr;

type Types = HashMap<String, String>;

/// dws `recordReadbackMismatchError`。
fn mismatch(field: &str) -> DtError {
    rerr(
        "record_readback_mismatch",
        format!("read-back mismatch for field {field}: requested value is unconfirmed"),
    )
}

/// dws `pendingRecordReadback`。
fn pending(msg: impl Into<String>) -> DtError {
    rerr("record_readback_pending", msg)
}

fn is_multi(t: &str) -> bool {
    t.eq_ignore_ascii_case("multipleSelect") || t.eq_ignore_ascii_case("multiSelect")
}

fn empty_list(v: &Value) -> bool {
    v.as_array().is_some_and(Vec::is_empty)
}

fn empty_text(v: &Value) -> bool {
    v.as_str() == Some("")
}

/// dws `recordID`。
pub(super) fn record_id(r: &Obj) -> String {
    first_string(r, &["recordId", "record_id", "id"])
}

/// dws `recordAttachmentFields`：期望 cells 中带附件身份（fileToken / resourceId / url）的字段。
fn attachment_fields(cells: &Obj) -> Vec<String> {
    let mut out: Vec<String> = cells
        .iter()
        .filter(|(_, v)| {
            v.as_array().is_some_and(|items| {
                items.iter().any(|it| {
                    ["fileToken", "resourceId", "url"].iter().any(|k| {
                        it.get(*k)
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.is_empty())
                    })
                })
            })
        })
        .map(|(k, _)| k.clone())
        .collect();
    out.sort();
    out
}

/// 十进制数的规范形式：(负号, 去掉首尾零的有效数字, 十进制指数)。零为 (false, "", 0)。
#[derive(Debug, PartialEq, Eq)]
struct Decimal(bool, String, i64);

/// dws `recordNumericValue`：JSON 数字或内容是 JSON 数字的字符串；超过 128 字符或指数超出 ±1000 时不视为数字。
fn numeric(v: &Value) -> Option<Decimal> {
    let text = match v {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.trim().to_string(),
        _ => return None,
    };
    if text.len() > 128 || serde_json::from_str::<serde_json::Number>(&text).is_err() {
        return None;
    }
    let (neg, rest) = match text.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, text.as_str()),
    };
    let (mant, exp) = match rest.find(['e', 'E']) {
        Some(i) => {
            let e: i64 = rest[i + 1..].parse().ok()?;
            if !(-1000..=1000).contains(&e) {
                return None;
            }
            (&rest[..i], e)
        }
        None => (rest, 0),
    };
    let (int, frac) = mant.split_once('.').unwrap_or((mant, ""));
    let digits = format!("{int}{frac}");
    let mut exp = exp - frac.len() as i64;
    let trimmed = digits.trim_start_matches('0');
    let no_trailing = trimmed.trim_end_matches('0');
    exp += (trimmed.len() - no_trailing.len()) as i64;
    if no_trailing.is_empty() {
        return Some(Decimal(false, String::new(), 0));
    }
    Some(Decimal(neg, no_trailing.to_string(), exp))
}

fn cst() -> FixedOffset {
    FixedOffset::east_opt(8 * 3600).unwrap()
}

fn trunc_minute(t: DateTime<FixedOffset>) -> DateTime<FixedOffset> {
    t.with_second(0)
        .and_then(|t| t.with_nanosecond(0))
        .unwrap_or(t)
}

fn year_ok(t: &DateTime<FixedOffset>) -> bool {
    use chrono::Datelike;
    (1..=9999).contains(&t.year())
}

/// dws `recordDateWriteTime`：整数毫秒 / `YYYY-MM-DD` / `YYYY-MM-DD HH:MM`（东八区）/ RFC3339，截到分钟。
fn date_write_time(v: &Value) -> Option<DateTime<FixedOffset>> {
    if let Some(d) = numeric(v) {
        // 只接受整数毫秒。
        if d.2 < 0 || d.1.len() as i64 + d.2 > 19 {
            return None;
        }
        let mut s = d.1.clone();
        s.push_str(&"0".repeat(d.2 as usize));
        let mut ms: i64 = if s.is_empty() { 0 } else { s.parse().ok()? };
        if d.0 {
            ms = -ms;
        }
        let t = cst().timestamp_millis_opt(ms).single()?;
        return year_ok(&t).then(|| trunc_minute(t));
    }
    let text = v.as_str()?.trim();
    if let Ok(d) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        return cst().from_local_datetime(&d.and_hms_opt(0, 0, 0)?).single();
    }
    if let Ok(d) = NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M") {
        return cst().from_local_datetime(&d).single();
    }
    let parsed = DateTime::parse_from_rfc3339(text).ok().or_else(|| {
        let s = text
            .strip_suffix('Z')
            .map(|p| format!("{p}+00:00"))
            .unwrap_or_else(|| text.to_string());
        DateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M%:z").ok()
    })?;
    let t = parsed.with_timezone(&cst());
    year_ok(&t).then(|| trunc_minute(t))
}

/// dws `recordDateValueEqual`：读回必须是 RFC3339 字符串，只截断请求值。
fn date_equal(got: &Value, want: &Value) -> bool {
    let Some(g) = got
        .as_str()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
    else {
        return false;
    };
    date_write_time(want).is_some_and(|w| w == g)
}

/// dws `selectionObjectMatchesValue` / `selectionObjectMatchesScalar`。
fn selection_matches(got: &Value, want: &Value) -> bool {
    if let Some(w) = want.as_object() {
        let Some(g) = got.as_object() else {
            return false;
        };
        let Some(id) = w
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        else {
            return false;
        };
        return g.get("id").and_then(Value::as_str) == Some(id)
            && w.keys().all(|k| k == "id" || k == "name");
    }
    let (Some(g), Some(s)) = (got.as_object(), want.as_str()) else {
        return false;
    };
    ["id", "name", "optionId", "optionName"]
        .iter()
        .any(|k| g.get(*k).and_then(Value::as_str) == Some(s))
}

/// dws `selectionLikeList`。
fn selection_like(values: &[Value]) -> bool {
    values.iter().all(|v| match v {
        Value::String(_) => true,
        Value::Object(m) => ["id", "name", "optionId", "optionName"]
            .iter()
            .any(|k| m.contains_key(*k)),
        _ => false,
    })
}

/// dws `recordAttachmentValueEqual`：两侧都要有稳定身份（fileToken / resourceId），按多重集合匹配。
fn attachment_equal(got: &Value, want: &Value) -> bool {
    if got.is_null() && empty_list(want) {
        return true;
    }
    let (Some(g), Some(w)) = (got.as_array(), want.as_array()) else {
        return false;
    };
    if g.len() != w.len() {
        return false;
    }
    let mut used = vec![false; g.len()];
    for item in w {
        let Some(item) = item.as_object() else {
            return false;
        };
        let hit = g.iter().enumerate().position(|(i, cand)| {
            let Some(cand) = cand.as_object().filter(|_| !used[i]) else {
                return false;
            };
            let (mut identity, mut conflict) = (false, false);
            for k in ["fileToken", "resourceId"] {
                let req = item.get(k).and_then(Value::as_str).unwrap_or_default();
                let ret = cand.get(k).and_then(Value::as_str).unwrap_or_default();
                if !req.trim().is_empty() {
                    identity |= req == ret;
                    conflict |= req != ret;
                }
            }
            identity && !conflict
        });
        match hit {
            Some(i) => used[i] = true,
            None => return false,
        }
    }
    true
}

/// dws `recordCellValueEqual`：比较不对称，只有类型被证明后才接受投影。
fn cell_equal(got: &Value, want: &Value, t: &str) -> bool {
    if t.eq_ignore_ascii_case("attachment") {
        return attachment_equal(got, want);
    }
    if json_eq(got, want) {
        return true;
    }
    if got.is_null() && t.eq_ignore_ascii_case("text") && empty_text(want) {
        return true;
    }
    if is_multi(t) && got.is_null() && empty_list(want) {
        return true;
    }
    match t.to_lowercase().as_str() {
        "number" | "currency" | "progress" | "rating" => {
            return matches!((numeric(got), numeric(want)), (Some(a), Some(b)) if a == b)
        }
        "date" => return date_equal(got, want),
        "url" => {
            return want.as_str().is_some_and(|w| {
                got.get("text").and_then(Value::as_str) == Some(w)
                    && got.get("link").and_then(Value::as_str) == Some(w)
            })
        }
        _ => {}
    }
    if t.eq_ignore_ascii_case("singleSelect") {
        return selection_matches(got, want);
    }
    if !is_multi(t) {
        return false;
    }
    let (Some(g), Some(w)) = (got.as_array(), want.as_array()) else {
        return false;
    };
    if g.len() != w.len() || !selection_like(g) || !selection_like(w) {
        return false;
    }
    let mut used = vec![false; g.len()];
    for wi in w {
        let Some(i) = (0..g.len())
            .find(|&i| !used[i] && (json_eq(&g[i], wi) || selection_matches(&g[i], wi)))
        else {
            return false;
        };
        used[i] = true;
    }
    true
}

/// dws `verifyRecordCells`。
fn verify_cells(record: &Obj, expected: &Obj, types: &Types) -> DtResult<()> {
    let actual = record
        .get("cells")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            rerr(
                "record_readback_mismatch",
                format!("read-back record {:?} is missing cells", record_id(record)),
            )
        })?;
    for (field, want) in expected {
        let t = types.get(field).map(String::as_str).unwrap_or("");
        match actual.get(field) {
            None => {
                if (is_multi(t) || t.eq_ignore_ascii_case("attachment")) && empty_list(want) {
                    continue;
                }
                if t.eq_ignore_ascii_case("text") && empty_text(want) {
                    continue;
                }
                return Err(mismatch(field));
            }
            Some(got) if !cell_equal(got, want, t) => return Err(mismatch(field)),
            Some(_) => {}
        }
    }
    Ok(())
}

/// dws `scalarProjectionShapes`。
fn scalar_shapes(got: &Value, want: &Value) -> bool {
    let Some(s) = got.as_str() else {
        return false;
    };
    if numeric(got).is_some() {
        return numeric(want).is_some();
    }
    DateTime::parse_from_rfc3339(s).is_ok() && date_write_time(want).is_some()
}

/// dws `selectionProjectionShapes`。
fn selection_shapes(got: &Value, want: &Value) -> bool {
    if let Some(g) = got.as_object() {
        if let Some(w) = want.as_object() {
            return g.get("id").is_some_and(Value::is_string)
                && w.get("id").is_some_and(Value::is_string);
        }
        return want.is_string();
    }
    if want.is_object() {
        return got.is_string();
    }
    match (got.as_array(), want.as_array()) {
        (Some(g), Some(w)) => selection_like(g) && selection_like(w),
        _ => false,
    }
}

/// dws `recordCellsMayNeedFields`：差异可能只是类型投影时才读字段目录。
fn may_need_fields(record: &Obj, expected: &Obj) -> bool {
    let Some(actual) = record.get("cells").and_then(Value::as_object) else {
        return false;
    };
    if !attachment_fields(expected).is_empty() {
        return true;
    }
    expected.iter().any(|(f, want)| match actual.get(f) {
        None => true,
        Some(got) => {
            (empty_list(want) && got.is_null())
                || (got.is_null() && empty_text(want))
                || (!json_eq(got, want)
                    && (selection_shapes(got, want) || scalar_shapes(got, want)))
        }
    })
}

/// dws `recordVerificationCells`：把按字段名寻址的期望改写为 fieldId（只改核验期望）。
fn verification_cells(expected: &Obj, actual: &Obj, fields: &[Obj]) -> Result<Obj, String> {
    let mut by_id: HashMap<String, usize> = HashMap::new();
    let mut by_name: HashMap<String, Vec<String>> = HashMap::new();
    let mut names_complete = true;
    for f in fields {
        let id = string_value(f, &["fieldId", "id"]);
        let name = string_value(f, &["fieldName", "name"]);
        *by_id.entry(id.clone()).or_default() += 1;
        if name.is_empty() {
            names_complete = false;
        }
        by_name.entry(name).or_default().push(id);
    }
    let mut out = Obj::new();
    for (sel, want) in expected {
        let mut id = sel.clone();
        if !by_id.contains_key(&id) && !actual.contains_key(sel) {
            let m = by_name.get(sel).cloned().unwrap_or_default();
            if !names_complete || m.len() != 1 {
                return Err(format!(
                    "cannot uniquely resolve field {sel:?} for record verification"
                ));
            }
            id = m[0].clone();
        }
        if id.is_empty() || by_id.get(&id).is_some_and(|n| *n > 1) {
            return Err(format!(
                "invalid field ID for record verification of {sel:?}"
            ));
        }
        if out.get(&id).is_some_and(|prev| !json_eq(prev, want)) {
            return Err(format!(
                "conflicting expectations for field {id:?}; record verification is incomplete"
            ));
        }
        out.insert(id, want.clone());
    }
    Ok(out)
}

/// dws `loadRecordFields`：`get_fields` 必须给出非空、完整（无续页）的字段目录。
async fn load_fields(bot: &Client, base: &str, table: &str) -> DtResult<Vec<Obj>> {
    let data = call(
        bot,
        MAIN,
        "get_fields",
        json!({ "baseId": base, "tableId": table }),
    )
    .await?;
    let empty = Obj::new();
    let fields = find_object_list(data.as_object().unwrap_or(&empty), &["fields", "fieldList"])
        .map_err(|e| rerr("target_invalid_response", e))?
        .unwrap_or_default();
    if fields.is_empty() {
        return Err(rerr(
            "target_invalid_response",
            "get_fields response is missing a non-empty fields collection",
        ));
    }
    let (next, more, known) = pagination(&data);
    if more || (!next.is_empty() && !known) {
        return Err(rerr(
            "target_invalid_response",
            "get_fields response is incomplete; record verification is pending",
        ));
    }
    Ok(fields)
}

/// dws `recordFieldTypeResolver.verify`：先精确比较；只有可能是类型投影差异时才读字段目录再比较。
pub(super) async fn verify_record(
    bot: &Client,
    base: &str,
    table: &str,
    record: &Obj,
    expected: &Obj,
) -> DtResult<()> {
    let exact = verify_cells(record, expected, &Types::new());
    let attachment = !attachment_fields(expected).is_empty();
    if (exact.is_ok() && !attachment) || !may_need_fields(record, expected) {
        return exact;
    }
    let fields = load_fields(bot, base, table).await.map_err(|e| {
        pending(format!(
            "cannot load fields for record verification: {}",
            e.message
        ))
    })?;
    let mut types = Types::new();
    for f in &fields {
        let id = string_value(f, &["fieldId", "id"]).trim().to_string();
        let t = string_value(f, &["type", "fieldType"]).trim().to_string();
        if !id.is_empty() && !t.is_empty() {
            types.insert(id, t);
        }
    }
    let actual = record
        .get("cells")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let canonical = verification_cells(expected, &actual, &fields).map_err(pending)?;
    for f in attachment_fields(&canonical) {
        if !types
            .get(&f)
            .is_some_and(|t| t.eq_ignore_ascii_case("attachment"))
        {
            return Err(pending(format!(
                "cannot establish attachment type for field {f}"
            )));
        }
    }
    verify_cells(record, &canonical, &types)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimals() {
        assert_eq!(numeric(&json!("5")), numeric(&json!(5)));
        assert_eq!(numeric(&json!("1.50")), numeric(&json!(1.5)));
        assert_eq!(numeric(&json!("1e2")), numeric(&json!(100)));
        assert_eq!(numeric(&json!("-0")), numeric(&json!(0)));
        assert_ne!(
            numeric(&json!("0.1")),
            numeric(&json!("0.10000000000000001"))
        );
        assert!(numeric(&json!("abc")).is_none());
        assert!(numeric(&json!("1e5000")).is_none());
        assert!(numeric(&json!(true)).is_none());
    }

    #[test]
    fn typed_equality() {
        assert!(cell_equal(&json!("5"), &json!(5), "number"));
        assert!(!cell_equal(&json!("5"), &json!(5), ""));
        assert!(cell_equal(&json!(5.0), &json!(5), ""));
        assert!(cell_equal(
            &json!("2026-09-09T00:00:00+08:00"),
            &json!(1788883200000i64),
            "date"
        ));
        assert!(cell_equal(
            &json!("2026-03-15T00:00:00+08:00"),
            &json!("2026-03-15"),
            "date"
        ));
        assert!(cell_equal(
            &json!("2026-03-15T01:02:00Z"),
            &json!("2026-03-15T09:02+08:00"),
            "date"
        ));
        assert!(cell_equal(
            &json!({"text":"https://a","link":"https://a"}),
            &json!("https://a"),
            "url"
        ));
        assert!(cell_equal(
            &json!({"id":"o1","name":"进行中"}),
            &json!("进行中"),
            "singleSelect"
        ));
        assert!(!cell_equal(
            &json!("o1"),
            &json!({"id":"o1"}),
            "singleSelect"
        ));
        assert!(cell_equal(
            &json!([{"id":"a","name":"A"},{"id":"b","name":"B"}]),
            &json!(["B", "A"]),
            "multipleSelect"
        ));
        assert!(attachment_equal(
            &json!([{"fileToken":"t","name":"x"}]),
            &json!([{"fileToken":"t"}])
        ));
        assert!(!attachment_equal(
            &json!([{"name":"x"}]),
            &json!([{"fileToken":"t"}])
        ));
    }

    #[test]
    fn names_resolve() {
        let f = vec![json!({"fieldId":"f1","fieldName":"标题"})
            .as_object()
            .unwrap()
            .clone()];
        let e = json!({"标题":"x"}).as_object().unwrap().clone();
        let c = verification_cells(&e, &Obj::new(), &f).unwrap();
        assert_eq!(Value::Object(c), json!({"f1":"x"}));
    }
}
