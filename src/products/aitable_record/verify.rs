//! 写后读回的单元格比较（dws `verifyRecordCells` / `recordCellValueEqual` / `recordFieldTypeResolver` /
//! `recordDateValueEqual` / `recordAttachmentValueEqual`）。只有字段类型被 `get_fields` 证明后才接受
//! 数值、日期、URL、选项和附件的投影差异。

use std::collections::HashMap;

use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, TimeZone, Timelike};
use serde_json::Value;

use super::common::*;
use super::query::load_fields;
use crate::bot::Client;
use crate::dingtalk::{DtError, DtResult};

fn mismatch(field: &str) -> DtError {
    rerr(
        "record_readback_mismatch",
        format!("read-back value for field {field} does not match the requested cell"),
    )
}

fn is_multi(t: &str) -> bool {
    t.eq_ignore_ascii_case("multipleSelect") || t.eq_ignore_ascii_case("multiSelect")
}

fn empty_list(v: &Value) -> bool {
    v.as_array().is_some_and(|a| a.is_empty())
}

fn empty_text(v: &Value) -> bool {
    v.as_str() == Some("")
}

/// 请求中带附件身份（fileToken / resourceId / url）的字段。
pub(crate) fn attachment_fields(records: &[Obj]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for r in records {
        let Some(cells) = r.get("cells").and_then(Value::as_object) else {
            continue;
        };
        for (f, v) in cells {
            let has = v.as_array().is_some_and(|items| {
                items.iter().any(|it| {
                    ["fileToken", "resourceId", "url"].iter().any(|k| {
                        it.get(*k)
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.is_empty())
                    })
                })
            });
            if has && !out.contains(f) {
                out.push(f.clone());
            }
        }
    }
    out.sort();
    out
}

pub(crate) fn verify_cells(
    record: &Obj,
    expected: &Obj,
    types: Option<&HashMap<String, String>>,
) -> DtResult<()> {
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
        let t = types
            .and_then(|m| m.get(field))
            .map(String::as_str)
            .unwrap_or("");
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
            Some(got) => {
                if !cell_equal(got, want, t) {
                    return Err(mismatch(field));
                }
            }
        }
    }
    Ok(())
}

fn cell_equal(got: &Value, want: &Value, t: &str) -> bool {
    if t.eq_ignore_ascii_case("attachment") {
        return attachment_equal(got, want);
    }
    if got == want {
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
        let Some(i) =
            (0..g.len()).find(|&i| !used[i] && (g[i] == *wi || selection_matches(&g[i], wi)))
        else {
            return false;
        };
        used[i] = true;
    }
    true
}

/// JSON 数字或数字字符串（十进制文本比较前先规范化为 f64）。
fn numeric(v: &Value) -> Option<f64> {
    let text = match v {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        _ => return None,
    };
    if text.len() > 128 || serde_json::from_str::<serde_json::Number>(text.trim()).is_err() {
        return None;
    }
    text.trim().parse::<f64>().ok().filter(|f| f.is_finite())
}

fn cst() -> FixedOffset {
    FixedOffset::east_opt(8 * 3600).unwrap()
}

fn trunc_minute(t: DateTime<FixedOffset>) -> DateTime<FixedOffset> {
    t.with_second(0)
        .and_then(|t| t.with_nanosecond(0))
        .unwrap_or(t)
}

/// 标准 MCP 日期写入投影：整数毫秒 / 日期 / 日期时间（东八区）/ RFC3339，截到分钟。
fn date_write_time(v: &Value) -> Option<DateTime<FixedOffset>> {
    if let Some(n) = v.as_i64().or_else(|| int64(v)) {
        let t = cst().timestamp_millis_opt(n).single()?;
        return Some(trunc_minute(t));
    }
    let text = v.as_str()?.trim();
    if let Ok(d) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        return cst().from_local_datetime(&d.and_hms_opt(0, 0, 0)?).single();
    }
    if let Ok(d) = NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M") {
        return cst().from_local_datetime(&d).single();
    }
    if let Ok(t) = DateTime::parse_from_rfc3339(text) {
        return Some(trunc_minute(t.with_timezone(&cst())));
    }
    if let Ok(t) = DateTime::parse_from_str(text, "%Y-%m-%dT%H:%M%:z") {
        return Some(trunc_minute(t.with_timezone(&cst())));
    }
    None
}

fn date_equal(got: &Value, want: &Value) -> bool {
    let Some(g) = got
        .as_str()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
    else {
        return false;
    };
    date_write_time(want).is_some_and(|w| w == g)
}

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
        if g.get("id").and_then(Value::as_str) != Some(id) {
            return false;
        }
        return w.keys().all(|k| k == "id" || k == "name");
    }
    let (Some(g), Some(s)) = (got.as_object(), want.as_str()) else {
        return false;
    };
    ["id", "name", "optionId", "optionName"]
        .iter()
        .any(|k| g.get(*k).and_then(Value::as_str) == Some(s))
}

fn selection_like(values: &[Value]) -> bool {
    values.iter().all(|v| match v {
        Value::String(_) => true,
        Value::Object(m) => ["id", "name", "optionId", "optionName"]
            .iter()
            .any(|k| m.contains_key(*k)),
        _ => false,
    })
}

/// 附件：两侧都要有稳定身份（fileToken / resourceId），按多重集合匹配。
pub(crate) fn attachment_equal(got: &Value, want: &Value) -> bool {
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
        let mut matched = false;
        for (i, cand) in g.iter().enumerate() {
            let Some(cand) = cand.as_object() else {
                continue;
            };
            if used[i] {
                continue;
            }
            let (mut identity, mut conflict) = (false, false);
            for k in ["fileToken", "resourceId"] {
                let req = item.get(k).and_then(Value::as_str).unwrap_or_default();
                let ret = cand.get(k).and_then(Value::as_str).unwrap_or_default();
                if !req.trim().is_empty() {
                    identity |= req == ret;
                    conflict |= req != ret;
                }
            }
            if identity && !conflict {
                used[i] = true;
                matched = true;
                break;
            }
        }
        if !matched {
            return false;
        }
    }
    true
}

fn may_need_fields(record: &Obj, expected: &Obj) -> bool {
    let Some(actual) = record.get("cells").and_then(Value::as_object) else {
        return false;
    };
    let mut cells = Obj::new();
    cells.insert("cells".into(), Value::Object(expected.clone()));
    if !attachment_fields(&[cells]).is_empty() {
        return true;
    }
    for (f, want) in expected {
        let Some(got) = actual.get(f) else {
            return true;
        };
        if (empty_list(want) && got.is_null()) || (got.is_null() && empty_text(want)) {
            return true;
        }
        if got != want && (selection_shapes(got, want) || scalar_shapes(got, want)) {
            return true;
        }
    }
    false
}

fn scalar_shapes(got: &Value, want: &Value) -> bool {
    let Some(s) = got.as_str() else {
        return false;
    };
    if numeric(got).is_some() {
        return numeric(want).is_some();
    }
    DateTime::parse_from_rfc3339(s).is_ok() && date_write_time(want).is_some()
}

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

/// 字段类型解析器：首次需要时读取一次 `get_fields`。
pub(crate) struct FieldResolver {
    base: String,
    table: String,
    loaded: bool,
    fields: Vec<Obj>,
    types: HashMap<String, String>,
    err: Option<DtError>,
}

impl FieldResolver {
    pub fn new(base: &str, table: &str) -> Self {
        FieldResolver {
            base: base.into(),
            table: table.into(),
            loaded: false,
            fields: Vec::new(),
            types: HashMap::new(),
            err: None,
        }
    }

    pub async fn resolve(&mut self, bot: &Client) -> DtResult<&HashMap<String, String>> {
        if !self.loaded {
            self.loaded = true;
            match load_fields(bot, &self.base, &self.table).await {
                Ok(f) if !f.is_empty() => {
                    for x in &f {
                        let id = string_value(x, &["fieldId", "id"]).trim().to_string();
                        let t = string_value(x, &["type", "fieldType"]).trim().to_string();
                        if !id.is_empty() && !t.is_empty() {
                            self.types.insert(id, t);
                        }
                    }
                    self.fields = f;
                }
                Ok(_) => {
                    self.err = Some(rerr(
                        "target_invalid_response",
                        "get_fields response is missing a non-empty fields collection",
                    ))
                }
                Err(e) => self.err = Some(e),
            }
        }
        match &self.err {
            Some(e) => Err(e.clone()),
            None => Ok(&self.types),
        }
    }

    pub fn fields(&self) -> &[Obj] {
        &self.fields
    }

    /// 读回一条记录是否满足期望 cells；字段类型缺失或字段名不唯一时返回 pending。
    pub async fn verify(
        &mut self,
        bot: &Client,
        record: &Obj,
        expected: &Obj,
    ) -> DtResult<()> {
        let exact = verify_cells(record, expected, None);
        let mut wrapped = Obj::new();
        wrapped.insert("cells".into(), Value::Object(expected.clone()));
        let attachment = !attachment_fields(std::slice::from_ref(&wrapped)).is_empty();
        if (exact.is_ok() && !attachment) || !may_need_fields(record, expected) {
            return exact;
        }
        let types = match self.resolve(bot).await {
            Ok(t) => t.clone(),
            Err(e) => {
                return Err(pending(format!(
                    "cannot load fields for record verification: {}",
                    e.message
                )))
            }
        };
        let actual = record
            .get("cells")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let canonical = verification_cells(expected, &actual, &self.fields).map_err(pending)?;
        let mut wrapped = Obj::new();
        wrapped.insert("cells".into(), Value::Object(canonical.clone()));
        for f in attachment_fields(&[wrapped]) {
            if !types
                .get(&f)
                .is_some_and(|t| t.eq_ignore_ascii_case("attachment"))
            {
                return Err(pending(format!(
                    "cannot establish attachment type for field {f}"
                )));
            }
        }
        verify_cells(record, &canonical, Some(&types))
    }
}

/// 把按字段名寻址的期望改写为 fieldId（只改核验期望，不改写入）。
pub(crate) fn verification_cells(
    expected: &Obj,
    actual: &Obj,
    fields: &[Obj],
) -> Result<Obj, String> {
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
        if let Some(prev) = out.get(&id) {
            if prev != want {
                return Err(format!(
                    "conflicting expectations for field {id:?}; record verification is incomplete"
                ));
            }
        }
        out.insert(id, want.clone());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn o(v: Value) -> Obj {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn typed_equality() {
        assert!(cell_equal(&json!("5"), &json!(5), "number"));
        assert!(!cell_equal(&json!("5"), &json!(5), ""));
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
            &json!({"text":"https://a","link":"https://a"}),
            &json!("https://a"),
            "url"
        ));
        assert!(cell_equal(
            &json!({"id":"o1","name":"进行中"}),
            &json!("进行中"),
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
        let fields = vec![o(json!({"fieldId":"f1","fieldName":"标题"}))];
        let c = verification_cells(&o(json!({"标题":"x"})), &Obj::new(), &fields).unwrap();
        assert_eq!(Value::Object(c), json!({"f1":"x"}));
    }
}
