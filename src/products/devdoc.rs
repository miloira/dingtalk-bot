//! dws `devdoc` 产品：钉钉开放平台开发文档搜索。
//!
//! 移植自 dws `internal/shortcut/devdoc/devdoc.go`（`devdoc +search-docs`）与
//! `internal/helpers/devdoc.go`（`devdoc article search`，以及同一实现的兼容入口 `dev doc search`）。
//! 两边调用同一个 MCP 工具 `devdoc/search_open_platform_docs`，合并成 [`crate::products::DevdocApi::search_docs`]，
//! 按快捷命令的严格校验实现（参数校验、分页证据校验、文档投影）。
//!
//! `rc` 模块是 dws `internal/shortcut/responsecheck` 的移植，devdoc / live / hrbrain / pat / sheet /
//! calendar_smart 共用。
use std::collections::HashSet;

use serde_json::{json, Map, Value};

use crate::bot::ApiResult;
use crate::dingtalk::DtResult;
use crate::products::oa::common::{done, fail, verr};

/// dws `responsecheck`：失败即关闭的响应校验（错误的 `error_code` 是 dws 的 reason）。
pub(crate) mod rc {
    use serde_json::{Map, Value};

    use crate::dingtalk::{DtError, DtResult};

    pub(crate) type Obj = Map<String, Value>;

    /// dws `responsecheck.Error`：响应校验失败（请求已完成，但响应不足以证明成功）。
    pub(crate) fn error(_op: &str, reason: &str, msg: impl Into<String>) -> DtError {
        DtError::api(msg).with_code(reason)
    }

    /// Go `%T` 的近似写法（错误信息用）。
    pub(crate) fn type_name(v: &Value) -> &'static str {
        match v {
            Value::Null => "<nil>",
            Value::Bool(_) => "bool",
            Value::Number(_) => "float64",
            Value::String(_) => "string",
            Value::Array(_) => "[]interface {}",
            Value::Object(_) => "map[string]interface {}",
        }
    }

    /// 第一个非空（去空白后）字符串字段。
    pub(crate) fn first_string(o: &Obj, keys: &[&str]) -> String {
        for k in keys {
            if let Some(Value::String(s)) = o.get(*k) {
                if !s.trim().is_empty() {
                    return s.trim().to_string();
                }
            }
        }
        String::new()
    }

    /// dws `responsecheck.RequireSuccess`：返回信封（`content` 对象优先）。
    pub(crate) fn require_success<'a>(data: &'a Value, op: &str) -> DtResult<&'a Obj> {
        let obj = match data {
            Value::Object(m) if !m.is_empty() => m,
            _ => {
                return Err(error(
                    op,
                    "empty_tool_response",
                    "服务返回空响应，无法证明调用成功或结果确实为空",
                ))
            }
        };
        let env = match obj.get("content") {
            Some(Value::Object(c)) => c,
            _ => obj,
        };
        match env.get("success") {
            None => Err(error(
                op,
                "missing_success",
                "响应缺少 success 业务状态，无法证明调用成功",
            )),
            Some(Value::Bool(true)) => Ok(env),
            Some(Value::Bool(false)) => {
                let m = first_string(env, &["errorMessage", "errorMsg", "message", "error"]);
                Err(error(
                    op,
                    "remote_failure",
                    if m.is_empty() {
                        "服务明确返回 success=false".to_string()
                    } else {
                        m
                    },
                ))
            }
            Some(_) => Err(error(
                op,
                "malformed_success",
                "响应 success 字段不是布尔值",
            )),
        }
    }

    /// dws `responsecheck.RequireResult`：显式非 null 的 `result`。
    pub(crate) fn require_result<'a>(data: &'a Value, op: &str) -> DtResult<&'a Value> {
        let env = require_success(data, op)?;
        match env.get("result") {
            None | Some(Value::Null) => {
                Err(error(op, "missing_result", "成功响应缺少非空 result 字段"))
            }
            Some(v) => Ok(v),
        }
    }

    /// dws `responsecheck.RequireObjectResult`。
    pub(crate) fn require_object_result<'a>(data: &'a Value, op: &str) -> DtResult<&'a Obj> {
        let r = require_result(data, op)?;
        r.as_object().ok_or_else(|| {
            error(
                op,
                "malformed_result",
                format!("响应 result 应为对象，实际为 {}", type_name(r)),
            )
        })
    }

    /// dws `responsecheck.RequireSingleObjectResult`：`result={...}` 或 `result=[{...}]`。
    pub(crate) fn require_single_object_result<'a>(data: &'a Value, op: &str) -> DtResult<&'a Obj> {
        let r = require_result(data, op)?;
        let o = match r {
            Value::Object(m) => m,
            Value::Array(a) => {
                if a.len() != 1 {
                    return Err(error(
                        op,
                        "unexpected_detail_count",
                        format!("详情响应应唯一，实际返回 {} 项", a.len()),
                    ));
                }
                a[0].as_object().ok_or_else(|| {
                    error(
                        op,
                        "malformed_result",
                        format!("详情响应 result[0] 应为对象，实际为 {}", type_name(&a[0])),
                    )
                })?
            }
            other => {
                return Err(error(
                    op,
                    "malformed_result",
                    format!(
                        "详情响应 result 应为对象或单元素对象数组，实际为 {}",
                        type_name(other)
                    ),
                ))
            }
        };
        if o.is_empty() {
            return Err(error(
                op,
                "empty_result_object",
                "成功响应的详情对象为空，无法证明资源读取成功",
            ));
        }
        Ok(o)
    }

    /// 按点分路径查找。
    pub(crate) fn lookup<'a>(o: &'a Obj, path: &str) -> Option<&'a Value> {
        let mut segs = path.split('.');
        let mut cur = o.get(segs.next()?)?;
        for s in segs {
            cur = cur.as_object()?.get(s)?;
        }
        Some(cur)
    }

    /// dws `responsecheck.RequireObjectCollection`：第一个出现的路径必须是非空对象数组。
    pub(crate) fn require_object_collection<'a>(
        data: &'a Value,
        op: &str,
        paths: &[&str],
    ) -> DtResult<Vec<&'a Obj>> {
        let env = require_success(data, op)?;
        for path in paths {
            let Some(v) = lookup(env, path) else { continue };
            let Value::Array(a) = v else {
                return Err(error(
                    op,
                    "malformed_collection",
                    format!("响应 {path} 应为数组，实际为 {}", type_name(v)),
                ));
            };
            let mut out = Vec::with_capacity(a.len());
            for (i, it) in a.iter().enumerate() {
                match it {
                    Value::Object(m) if !m.is_empty() => out.push(m),
                    _ => {
                        return Err(error(
                            op,
                            "malformed_item",
                            format!("响应 {path}[{i}] 不是非空对象"),
                        ))
                    }
                }
            }
            return Ok(out);
        }
        Err(error(
            op,
            "missing_collection",
            "成功响应缺少已审核的结果数组；不能把未知响应结构当作空结果",
        ))
    }

    /// JSON 整数（含整数值的浮点数）。
    pub(crate) fn integer(v: Option<&Value>) -> Option<i64> {
        match v? {
            Value::Number(n) => n.as_i64().or_else(|| {
                n.as_f64()
                    .filter(|f| f.is_finite() && f.fract() == 0.0 && f.abs() < 9.0e18)
                    .map(|f| f as i64)
            }),
            _ => None,
        }
    }

    /// 非空（去空白）字符串。
    pub(crate) fn non_empty_string(v: Option<&Value>) -> Option<String> {
        match v {
            Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
            _ => None,
        }
    }

    /// dws `*FailureValue`：success=true 信封里是否带了表示失败的字段值。
    pub(crate) fn failure_value(v: &Value) -> bool {
        match v {
            Value::Null => false,
            Value::String(s) => {
                let t = s.trim();
                !t.is_empty() && t != "0" && !t.eq_ignore_ascii_case("success")
            }
            Value::Number(n) => n.as_f64() != Some(0.0),
            Value::Bool(b) => *b,
            Value::Object(m) => !m.is_empty(),
            Value::Array(a) => !a.is_empty(),
        }
    }
}

const P: &str = "devdoc";
const TOOL: &str = "search_open_platform_docs";
const OP: &str = "devdoc/search_open_platform_docs";

/// `search_docs` 选项（`devdoc +search-docs` / `devdoc article search` / `dev doc search`）。
#[derive(Debug, Clone, Default)]
pub struct DevdocSearchOptions {
    /// 搜索关键词（必填，去空白后不能为空）
    pub query: String,
    /// 页码，必须大于 0（默认 1）
    pub page: Option<i64>,
    /// 每页数量 1-50（默认 10）
    pub size: Option<i64>,
}

struct PageEvidence {
    current_page: i64,
    page_size: i64,
    total_count: i64,
    has_more: bool,
}

fn parse_page(
    result: &Map<String, Value>,
    page: i64,
    size: i64,
    count: usize,
) -> DtResult<PageEvidence> {
    let count = count as i64;
    let current_page = rc::integer(result.get("currentPage"))
        .filter(|p| *p >= 1 && *p == page)
        .ok_or_else(|| {
            rc::error(
                OP,
                "pagination_page_mismatch",
                "响应 currentPage 缺失、错型或与请求页码不一致",
            )
        })?;
    let page_size = rc::integer(result.get("pageSize"))
        .filter(|s| *s >= 1 && *s == size)
        .ok_or_else(|| {
            rc::error(
                OP,
                "pagination_size_mismatch",
                "响应 pageSize 缺失、错型或与请求分页大小不一致",
            )
        })?;
    let total_count = rc::integer(result.get("totalCount"))
        .filter(|t| *t >= 0 && *t >= count)
        .ok_or_else(|| {
            rc::error(
                OP,
                "invalid_total_count",
                "响应 totalCount 缺失、错型、为负数或小于当前页条数",
            )
        })?;
    if count > page_size {
        return Err(rc::error(
            OP,
            "page_size_exceeded",
            "当前页结果数量超过服务端 pageSize",
        ));
    }
    let has_more = result
        .get("hasMore")
        .and_then(Value::as_bool)
        .ok_or_else(|| rc::error(OP, "malformed_pagination", "响应 hasMore 缺失或不是布尔值"))?;
    let end = current_page * page_size;
    if has_more && end >= total_count {
        return Err(rc::error(
            OP,
            "conflicting_pagination",
            "hasMore=true 但 currentPage/pageSize/totalCount 已到达末页",
        ));
    }
    if !has_more && end < total_count {
        return Err(rc::error(
            OP,
            "conflicting_pagination",
            "hasMore=false 但 totalCount 表明仍有下一页",
        ));
    }
    Ok(PageEvidence {
        current_page,
        page_size,
        total_count,
        has_more,
    })
}

/// dws `devdocProjectSearch`。
fn project_search(data: &Value, page: i64, size: i64) -> DtResult<Value> {
    let items = rc::require_object_collection(data, OP, &["result.items"])?;
    let env = rc::require_success(data, OP)?;
    let empty = Map::new();
    let result = env
        .get("result")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let ev = parse_page(result, page, size, items.len())?;
    let mut docs = Vec::with_capacity(items.len());
    let mut seen = HashSet::new();
    for (i, it) in items.iter().enumerate() {
        let (Some(title), Some(url)) = (
            rc::non_empty_string(it.get("title")),
            rc::non_empty_string(it.get("url")),
        ) else {
            return Err(rc::error(
                OP,
                "malformed_item",
                format!("文档结果第 {i} 项缺少非空 title 或 url"),
            ));
        };
        if !seen.insert(url.clone()) {
            return Err(rc::error(
                OP,
                "duplicate_item_identity",
                format!("文档结果第 {i} 项 URL 重复"),
            ));
        }
        let mut d = Map::new();
        d.insert("title".into(), json!(title));
        d.insert("url".into(), json!(url));
        if let Some(desc) = rc::non_empty_string(it.get("desc")) {
            d.insert("description".into(), json!(desc));
        }
        docs.push(Value::Object(d));
    }
    let next = if ev.has_more {
        Value::String((ev.current_page + 1).to_string())
    } else {
        Value::Null
    };
    Ok(json!({
        "count": docs.len(),
        "documents": docs,
        "currentPage": ev.current_page,
        "pageSize": ev.page_size,
        "totalCount": ev.total_count,
        "complete": !ev.has_more,
        "matchSemantics": "semantic",
        "zeroMatchProven": false,
        "nextCursor": next,
    }))
}

impl crate::products::DevdocApi<'_> {
    /// 搜索钉钉开放平台开发文档（dws `devdoc +search-docs` / `devdoc article search` / `dev doc search`）。
    ///
    /// 参数 `{keyword, page, size}`；严格校验分页证据（currentPage / pageSize 与请求一致、totalCount、
    /// hasMore 自洽），文档投影为 `{title, url, description?}` 并按 URL 去重校验。
    /// 返回 `{count, documents, currentPage, pageSize, totalCount, complete, matchSemantics:"semantic",
    /// zeroMatchProven:false, nextCursor}`（`nextCursor` = 下一页页码字符串，末页为 null）。
    pub async fn search_docs(&self, o: DevdocSearchOptions) -> ApiResult {
        let query = o.query.trim().to_string();
        if query.is_empty() {
            return ApiResult::err(&verr("--query 不能为空"));
        }
        let page = o.page.unwrap_or(1);
        if page < 1 {
            return ApiResult::err(&verr("--page 必须大于 0"));
        }
        let size = o.size.unwrap_or(10);
        if !(1..=50).contains(&size) {
            return ApiResult::err(&verr("--size 必须在 1 到 50 之间"));
        }
        let r = self
            .read(
                P,
                TOOL,
                json!({ "keyword": query, "page": page, "size": size }),
            )
            .await;
        if !r.ok {
            return r;
        }
        match project_search(r.data.as_ref().unwrap_or(&Value::Null), page, size) {
            Ok(v) => done(P, TOOL, v),
            Err(e) => fail(P, TOOL, e),
        }
    }
}
