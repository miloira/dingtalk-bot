//! oa / report / ding 共用的小工具：严格响应校验的错误、整数判定、时间解析、写后校验。

use chrono::{NaiveDate, NaiveDateTime, TimeZone};
use serde_json::{Map, Value};

use crate::bot::ApiResult;
use crate::dingtalk::{DtError, DtResult};

/// 东八区（dws 的 `Asia/Shanghai`）。
pub(crate) fn cst() -> chrono::FixedOffset {
    chrono::FixedOffset::east_opt(8 * 3600).unwrap()
}

/// 响应校验失败：`error_code` 填 dws 的 reason（如 `missing_pagination`）。
pub(crate) fn rerr(reason: &str, msg: impl Into<String>) -> DtError {
    DtError::api(msg).with_code(reason)
}

pub(crate) use crate::products::common::verr;

pub(crate) fn fail(product: &str, tool: &str, e: DtError) -> ApiResult {
    ApiResult {
        tool: Some(format!("{product}/{tool}")),
        ..ApiResult::err(&e)
    }
}

pub(crate) fn done(product: &str, tool: &str, data: Value) -> ApiResult {
    ApiResult {
        ok: true,
        data: Some(data),
        tool: Some(format!("{product}/{tool}")),
        ..Default::default()
    }
}

/// 写操作成功（非 dry_run、非重复）后校验 / 投影回执；失败时 `ok=false`，原始回执保留在 `data`。
pub(crate) fn post_write(
    mut r: ApiResult,
    f: impl FnOnce(&Value) -> DtResult<Value>,
) -> ApiResult {
    if !r.ok || r.dry_run || r.already_sent {
        return r;
    }
    let raw = r.data.clone().unwrap_or(Value::Null);
    match f(&raw) {
        Ok(v) => r.data = Some(v),
        Err(e) => {
            r.ok = false;
            r.error = Some(e.message.clone());
            r.error_code = e.code.clone();
        }
    }
    r
}

/// JSON 整数（数字且无小数部分；不接受字符串）。dws `dingInteger` / `reportInteger`。
pub(crate) fn as_int(v: &Value) -> Option<i64> {
    let Value::Number(n) = v else { return None };
    if let Some(i) = n.as_i64() {
        return Some(i);
    }
    let f = n.as_f64()?;
    (f.is_finite() && f.fract() == 0.0 && f.abs() < 9.2e18).then_some(f as i64)
}

/// 标量转字符串（dws `oaScalarString`）：字符串去空白、数字原样；其他为空。
pub(crate) fn scalar(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => match as_int(&Value::Number(n.clone())) {
            Some(i) => i.to_string(),
            None => n.to_string(),
        },
        _ => String::new(),
    }
}

pub(crate) use crate::products::common::first_str;

/// 去空白、去空项、去重（保持顺序）。
pub(crate) fn clean_list(v: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in v {
        let s = s.trim();
        if !s.is_empty() && !out.iter().any(|x| x == s) {
            out.push(s.to_string());
        }
    }
    out
}

/// 去空白、去空项（不去重，dws `strings.Split` + trim）。
pub(crate) fn trim_list(v: &[String]) -> Vec<String> {
    v.iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

pub(crate) fn required(v: &str, flag: &str) -> DtResult<String> {
    let t = v.trim();
    if t.is_empty() {
        Err(verr(format!("--{flag} 不能为空")))
    } else {
        Ok(t.to_string())
    }
}

/// dws `cmdutil.ParseISOTimeToMillis`：13 位毫秒 / 10 位秒 / RFC3339 / 多种无时区格式（按东八区）。
pub(crate) fn parse_flex_millis(flag: &str, value: &str) -> DtResult<i64> {
    let v = value.trim().trim_matches(|c| c == '"' || c == '\'');
    if v.is_empty() {
        return Err(verr(format!(
            "--{flag} 不能为空（示例：2026-03-10T14:00:00+08:00）"
        )));
    }
    if v.bytes().all(|b| b.is_ascii_digit()) {
        match v.len() {
            13 => {
                if let Ok(ms) = v.parse::<i64>() {
                    return Ok(ms);
                }
            }
            10 => {
                if let Ok(s) = v.parse::<i64>() {
                    return Ok(s * 1000);
                }
            }
            _ => {}
        }
    }
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(v) {
        return Ok(t.timestamp_millis());
    }
    let tz = cst();
    for f in [
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M",
        "%Y/%m/%d %H:%M:%S",
    ] {
        if let Ok(n) = NaiveDateTime::parse_from_str(v, f) {
            if let Some(t) = tz.from_local_datetime(&n).single() {
                return Ok(t.timestamp_millis());
            }
        }
    }
    for f in ["%Y-%m-%d", "%Y/%m/%d", "%Y%m%d"] {
        if let Ok(d) = NaiveDate::parse_from_str(v, f) {
            if let Some(t) = tz
                .from_local_datetime(&d.and_hms_opt(0, 0, 0).unwrap())
                .single()
            {
                return Ok(t.timestamp_millis());
            }
        }
    }
    Err(verr(format!(
        "无法解析 --{flag} 的时间 {v:?}（支持 2026-03-23T14:00:00+08:00、2026-03-23 14:00:00、2026-03-23）"
    )))
}

/// dws `cmdutil.ValidateTimeRange`。
pub(crate) fn check_range(start: i64, end: i64) -> DtResult<()> {
    if end <= start {
        return Err(verr("--end 必须晚于 --start"));
    }
    Ok(())
}

/// 毫秒 → 东八区格式化。
pub(crate) fn fmt_ms(ms: i64, fmt: &str) -> String {
    cst()
        .timestamp_millis_opt(ms)
        .single()
        .map(|t| t.format(fmt).to_string())
        .unwrap_or_default()
}

/// 数字型 ID（如 taskId）：整数原样，否则按浮点数（dws `strconv.ParseFloat`）。
pub(crate) fn numeric_id(flag: &str, v: &str) -> DtResult<Value> {
    let t = v.trim();
    if let Ok(i) = t.parse::<i64>() {
        return Ok(Value::from(i));
    }
    match t.parse::<f64>() {
        Ok(f) if f.is_finite() => Ok(serde_json::Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null)),
        _ => Err(verr(format!("--{flag} 必须是数字，收到 {t:?}"))),
    }
}

/// 结果对象里的 `result`（dws leaf 命令的统一投影：取 result 字段）。
pub(crate) fn take_result(product: &str, tool: &str, data: &Value) -> DtResult<Value> {
    let Some(m) = data.as_object() else {
        return Err(rerr(
            "malformed_response",
            format!("{product}/{tool} 返回值不是 JSON 对象"),
        ));
    };
    m.get("result")
        .cloned()
        .ok_or_else(|| rerr("missing_result", format!("{product}/{tool} 返回值缺少 result")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flex_time() {
        assert_eq!(parse_flex_millis("s", "1773100800000").unwrap(), 1773100800000);
        assert_eq!(parse_flex_millis("s", "1773100800").unwrap(), 1773100800000);
        let a = parse_flex_millis("s", "2026-03-10T00:00:00+08:00").unwrap();
        assert_eq!(parse_flex_millis("s", "2026-03-10").unwrap(), a);
        assert_eq!(parse_flex_millis("s", "2026-03-10 00:00:00").unwrap(), a);
        assert_eq!(parse_flex_millis("s", "20260310").unwrap(), a);
        assert!(parse_flex_millis("s", "x").is_err());
        assert_eq!(fmt_ms(a, "%Y-%m-%d %H:%M:%S"), "2026-03-10 00:00:00");
    }

    #[test]
    fn ints() {
        assert_eq!(as_int(&serde_json::json!(5.0)), Some(5));
        assert_eq!(as_int(&serde_json::json!(5.5)), None);
        assert_eq!(as_int(&serde_json::json!("5")), None);
        assert_eq!(numeric_id("t", "123").unwrap(), serde_json::json!(123));
        assert!(numeric_id("t", "abc").is_err());
    }
}
