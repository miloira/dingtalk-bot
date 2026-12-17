//! dws `sheet` 产品（钉钉在线电子表格）：工作簿 / 工作表、单元格区域读写、查找替换、CSV、行列、下拉、
//! 合并、样式、批量更新、浮动图片与图表、条件格式、筛选与筛选视图、透视表、评论、模板、版本、
//! revision / changeset、公式校验、导入导出、建表带数据。
//!
//! 移植自 dws：
//! - `internal/shortcut/sheet/sheet.go`：快捷命令 `sheet +list-sheets`、`sheet +read`（严格校验、投影、
//!   截断即失败）→ [`crate::products::SheetApi::list_sheets`]、[`crate::products::SheetApi::read_range_strict`]。
//! - `internal/helpers/sheet*.go`（及共用的 `comment_base.go`、`import_flow.go`）：原子命令
//!   （`sheet create|list|info|range ...|filter ...` 等），参数键名、默认值、校验与 dws 一致。
//!   快捷命令和原子命令语义不同（原子命令返回原始数据），所以 `+list-sheets` / `list`、`+read` / `range read`
//!   分别是两个方法。
//!
//! 写操作走 [`crate::DingTalkBot::write`]（受 dry_run 控制、写日志）；读操作不受 dry_run 影响。
//! dws 对删除类命令要求 `--yes` 的交互确认没有移植（调用即视为已确认）。
//!
//! 本地文件：`@文件路径`（CSV、JSON 配置、图表 / 透视表配置等）和上传文件都相对 [`crate::BotOptions::cwd`]，
//! 且不能越出该目录；dws 里用 `-` 表示从 stdin 读取，dingtalk-bot 不支持（返回参数错误）。
use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, WriteMeta};
use crate::dingtalk::{files, DtError, DtResult};
use crate::products::devdoc::rc;
use crate::products::oa::common::{done, fail};

mod basic;
mod builders;
mod extra;
mod flows;

pub use self::basic::*;
pub use self::extra::*;
pub use self::flows::*;

pub(crate) const P: &str = "sheet";

/* ------------------------------------------------------------------ */
/* 共用工具                                                            */
/* ------------------------------------------------------------------ */

pub(crate) use crate::products::common::verr;

/// 必填参数：去空白后不能为空；返回原值（dws `validateRequiredFlags` + `mustGetFlag`）。
pub(crate) fn req<'a>(v: &'a str, flag: &str) -> DtResult<&'a str> {
    if v.trim().is_empty() {
        return Err(verr(format!("--{flag} 不能为空")));
    }
    Ok(v)
}

/// 可选字符串：非空才返回。
pub(crate) fn opt(v: &Option<String>) -> Option<&str> {
    v.as_deref().filter(|s| !s.is_empty())
}

/// 读取 `@文件路径`（相对 cwd）或原文；`-`（stdin）不支持。
pub(crate) fn read_at_file(
    cwd: &std::path::Path,
    raw: &str,
    flag: &str,
    what: &str,
) -> DtResult<String> {
    if raw == "-" {
        return Err(verr(format!(
            "--{flag} 不支持 - (stdin)；请直接传内容或 @文件路径"
        )));
    }
    if let Some(p) = raw.strip_prefix('@') {
        let path = files::safe_input_path(cwd, p)?;
        return std::fs::read_to_string(&path).map_err(|e| verr(format!("读取{what}失败: {e}")));
    }
    Ok(raw.to_string())
}

/// dws `inferMimeType`。
pub(crate) fn infer_mime(name: &str) -> &'static str {
    let ext = std::path::Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "pdf" => "application/pdf",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "mp4" => "video/mp4",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "tar" => "application/x-tar",
        "json" => "application/json",
        "xml" => "application/xml",
        "csv" => "text/csv",
        "txt" => "text/plain",
        "html" => "text/html",
        "md" => "text/markdown",
        _ => "application/octet-stream",
    }
}

/// 把本地文件 PUT 到预签名地址；`content_type` 为空时不带 Content-Type。`ok_200_only`=true 只认 200。
pub(crate) async fn put_file(
    url: &str,
    path: &std::path::Path,
    size: u64,
    content_type: Option<&str>,
    ok_200_only: bool,
) -> DtResult<()> {
    // 流式上传，不把整个文件读进内存
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|e| verr(format!("无法读取本地文件 {}: {e}", path.display())))?;
    let body = reqwest::Body::wrap_stream(tokio_util::io::ReaderStream::new(file));
    let mut req = files::transfer_http()?
        .put(url)
        .timeout(files::FILE_PUT_TIMEOUT)
        .header("Content-Length", size.to_string())
        .body(body);
    if let Some(ct) = content_type {
        req = req.header("Content-Type", ct);
    }
    // without_url：reqwest 的错误文本带完整 URL，预签名地址里有签名参数
    let resp = req.send().await.map_err(|e| {
        DtError::network(format!("文件上传失败：网络请求失败: {}", e.without_url()))
    })?;
    let st = resp.status().as_u16();
    let ok = if ok_200_only {
        st == 200
    } else {
        (200..300).contains(&st)
    };
    if !ok {
        return Err(DtError::api(format!("文件上传失败：HTTP {st}")).with_status(st));
    }
    Ok(())
}

impl crate::products::SheetApi<'_> {
    /// sheet 写操作：受 dry_run 控制；日志 `to` 带上 nodeId / sheetId。
    pub(crate) async fn sheet_write(
        &self,
        label: &str,
        tool: &str,
        args: DtResult<Value>,
    ) -> ApiResult {
        self.sheet_write_on(label, P, tool, args).await
    }

    pub(crate) async fn sheet_write_on(
        &self,
        label: &str,
        product: &str,
        tool: &str,
        args: DtResult<Value>,
    ) -> ApiResult {
        let to = match &args {
            Ok(a) => json!({ "nodeId": a.get("nodeId"), "sheetId": a.get("sheetId") }),
            Err(_) => Value::Null,
        };
        self.write(WriteMeta::new(label).to(to), product, tool, args)
            .await
    }

    /// sheet 读操作（参数校验失败时不发请求）。
    pub(crate) async fn sheet_read_on(
        &self,
        product: &str,
        tool: &str,
        args: DtResult<Value>,
    ) -> ApiResult {
        match args {
            Ok(a) => self.read(product, tool, a).await,
            Err(e) => fail(product, tool, e),
        }
    }

    pub(crate) async fn sheet_read_raw(&self, tool: &str, args: DtResult<Value>) -> ApiResult {
        self.sheet_read_on(P, tool, args).await
    }
}

/* ------------------------------------------------------------------ */
/* 快捷命令 +list-sheets / +read                                       */
/* ------------------------------------------------------------------ */

/// `read_range_strict` 选项（`sheet +read`）。
#[derive(Debug, Clone, Default)]
pub struct SheetReadOptions {
    /// 表格文档 ID 或 URL（必填）
    pub node: String,
    /// 工作表 ID 或名称（不传则第一个工作表；传了不能为空白）
    pub sheet_id: Option<String>,
    /// 读取范围 A1 表示法（不传则全部数据；传了不能为空白）
    pub range: Option<String>,
    /// 取值模式：`formatted_value` / `raw_value` / `formula`
    pub value_render_option: Option<String>,
}

const OP_ALL: &str = "sheet/get_all_sheets";
const OP_CELLS: &str = "sheet/get_cell_infos";

fn sheet_string(item: &rc::Obj, i: usize, key: &str) -> DtResult<String> {
    match item.get(key) {
        None => Err(rc::error(
            OP_ALL,
            "missing_sheet_identity",
            format!("响应 sheets[{i}] 缺少 {key}"),
        )),
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(s.trim().to_string()),
        Some(_) => Err(rc::error(
            OP_ALL,
            "malformed_sheet_identity",
            format!("响应 sheets[{i}].{key} 必须是非空字符串"),
        )),
    }
}

/// dws `projectSheetList`。
fn project_sheet_list(data: &Value, exact: &str) -> DtResult<Vec<Value>> {
    let items = rc::require_object_collection(data, OP_ALL, &["sheets"])?;
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for (i, it) in items.iter().enumerate() {
        let id = sheet_string(it, i, "sheetId")?;
        if !seen.insert(id.clone()) {
            return Err(rc::error(
                OP_ALL,
                "duplicate_sheet_id",
                format!("响应 sheets[{i}] 的 sheetId 重复"),
            ));
        }
        let title = match ["name", "title"].iter().find(|k| it.contains_key(**k)) {
            Some(k) => sheet_string(it, i, k)?,
            None => {
                return Err(rc::error(
                    OP_ALL,
                    "missing_sheet_title",
                    format!("响应 sheets[{i}] 缺少工作表标题"),
                ))
            }
        };
        if !exact.is_empty() && title != exact {
            continue;
        }
        let mut row = Map::new();
        row.insert("sheetId".into(), json!(id));
        row.insert("title".into(), json!(title));
        let num = |row: &mut Map<String, Value>, target: &str, keys: &[&str]| -> DtResult<()> {
            if let Some(k) = keys.iter().find(|k| it.contains_key(**k)) {
                let v = &it[*k];
                let ok = v.as_f64().is_some_and(|f| f >= 0.0 && f.fract() == 0.0);
                if !ok {
                    return Err(rc::error(
                        OP_ALL,
                        "malformed_sheet_field",
                        format!("响应 sheets[{i}].{k} 必须是非负整数"),
                    ));
                }
                row.insert(target.into(), v.clone());
            }
            Ok(())
        };
        num(&mut row, "index", &["index", "sheetIndex"])?;
        if let Some(k) = ["visibility", "hidden", "visible"]
            .iter()
            .find(|k| it.contains_key(**k))
        {
            match &it[*k] {
                Value::Bool(b) => {
                    row.insert("visibility".into(), json!(b));
                }
                Value::String(s) if !s.trim().is_empty() => {
                    row.insert("visibility".into(), json!(s.trim()));
                }
                Value::String(_) => {
                    return Err(rc::error(
                        OP_ALL,
                        "malformed_sheet_field",
                        format!("响应 sheets[{i}].{k} 不能为空字符串"),
                    ))
                }
                _ => {
                    return Err(rc::error(
                        OP_ALL,
                        "malformed_sheet_field",
                        format!("响应 sheets[{i}].{k} 必须是布尔值或字符串"),
                    ))
                }
            }
        }
        num(&mut row, "rowCount", &["rowCount", "row_count", "rows"])?;
        num(
            &mut row,
            "columnCount",
            &["columnCount", "column_count", "columns", "colCount"],
        )?;
        out.push(Value::Object(row));
    }
    Ok(out)
}

fn cells_array<'a>(env: &'a rc::Obj, key: &str) -> DtResult<&'a Vec<Value>> {
    match env.get(key) {
        None => Err(rc::error(
            OP_CELLS,
            &format!("missing_{key}"),
            format!("响应缺少 {key} 数组"),
        )),
        Some(Value::Array(a)) => Ok(a),
        Some(_) => Err(rc::error(
            OP_CELLS,
            &format!("malformed_{key}"),
            format!("响应 {key} 必须是数组"),
        )),
    }
}

/// dws `projectSheetRead`：hasMore=true（被截断）时失败。
fn project_sheet_read(data: &Value) -> DtResult<Value> {
    let env = rc::require_success(data, OP_CELLS)?;
    let cells_raw = cells_array(env, "cells")?;
    let cols_raw = cells_array(env, "colIndices")?;
    let rows_raw = cells_array(env, "rowIndices")?;
    let mut cols = Vec::with_capacity(cols_raw.len());
    for (i, v) in cols_raw.iter().enumerate() {
        match v.as_str().map(str::trim) {
            Some(s) if !s.is_empty() => cols.push(json!(s)),
            _ => {
                return Err(rc::error(
                    OP_CELLS,
                    "malformed_column_index",
                    format!("响应 colIndices[{i}] 必须是非空字符串"),
                ))
            }
        }
    }
    let mut rows = Vec::with_capacity(rows_raw.len());
    for (i, v) in rows_raw.iter().enumerate() {
        match v.as_f64() {
            Some(f) if f >= 1.0 && f.fract() == 0.0 => rows.push(json!(f as i64)),
            _ => {
                return Err(rc::error(
                    OP_CELLS,
                    "malformed_row_index",
                    format!("响应 rowIndices[{i}] 必须是正整数"),
                ))
            }
        }
    }
    if cells_raw.len() != rows.len() {
        return Err(rc::error(
            OP_CELLS,
            "row_count_mismatch",
            "响应 cells 行数与 rowIndices 数量不一致",
        ));
    }
    for (ri, row) in cells_raw.iter().enumerate() {
        let Value::Array(r) = row else {
            return Err(rc::error(
                OP_CELLS,
                "malformed_cell_row",
                format!("响应 cells[{ri}] 必须是数组"),
            ));
        };
        if r.len() != cols.len() {
            return Err(rc::error(
                OP_CELLS,
                "column_count_mismatch",
                format!("响应 cells[{ri}] 列数与 colIndices 数量不一致"),
            ));
        }
        for (ci, c) in r.iter().enumerate() {
            if !c.is_object() {
                return Err(rc::error(
                    OP_CELLS,
                    "malformed_cell",
                    format!("响应 cells[{ri}][{ci}] 必须是对象"),
                ));
            }
        }
    }
    let has_more = match env.get("hasMore") {
        None => {
            return Err(rc::error(
                OP_CELLS,
                "missing_completion_evidence",
                "响应缺少 hasMore，无法证明读取完整",
            ))
        }
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            return Err(rc::error(
                OP_CELLS,
                "malformed_completion_evidence",
                "响应 hasMore 必须是布尔值",
            ))
        }
    };
    let reasons_raw = cells_array(env, "truncationReasons")?;
    let mut reasons = Vec::new();
    for (i, v) in reasons_raw.iter().enumerate() {
        match v.as_str().map(str::trim) {
            Some(s) if !s.is_empty() => reasons.push(json!(s)),
            _ => {
                return Err(rc::error(
                    OP_CELLS,
                    "malformed_truncation_reason",
                    format!("响应 truncationReasons[{i}] 必须是非空字符串"),
                ))
            }
        }
    }
    if has_more {
        if reasons.is_empty() {
            return Err(rc::error(
                OP_CELLS,
                "missing_truncation_reason",
                "响应 hasMore=true 但缺少截断原因",
            ));
        }
        return Err(rc::error(
            OP_CELLS,
            "incomplete_result",
            "工作表读取结果被服务端截断；请缩小 --range 后重试，不能把部分数据当作完整成功",
        ));
    }
    if !reasons.is_empty() {
        return Err(rc::error(
            OP_CELLS,
            "conflicting_completion_evidence",
            "响应 hasMore=false 但仍声明截断原因",
        ));
    }
    let mut out = Map::new();
    out.insert("cells".into(), Value::Array(cells_raw.clone()));
    out.insert("colIndices".into(), Value::Array(cols));
    out.insert("rowIndices".into(), Value::Array(rows));
    out.insert("complete".into(), json!(true));
    out.insert("hasMore".into(), json!(false));
    out.insert("truncationReasons".into(), Value::Array(reasons));
    for k in ["resolvedRange", "returnedRange", "message"] {
        if let Some(v) = env.get(k) {
            let s = v.as_str().ok_or_else(|| {
                rc::error(
                    OP_CELLS,
                    "malformed_optional_field",
                    format!("响应 {k} 必须是字符串"),
                )
            })?;
            out.insert(k.into(), json!(s));
        }
    }
    Ok(Value::Object(out))
}

fn optional_nonblank(v: &Option<String>, flag: &str) -> DtResult<()> {
    if v.as_deref().is_some_and(|s| s.trim().is_empty()) {
        return Err(verr(format!("--{flag} 显式传入时去除空白后不能为空")));
    }
    Ok(())
}

impl crate::products::SheetApi<'_> {
    /// 严格列出工作表，可按完整标题精确筛选（dws `sheet +list-sheets`）。
    ///
    /// `get_all_sheets {nodeId}`；每项需有唯一 sheetId 和标题（name / title），投影为
    /// `{sheetId, title, index?, visibility?, rowCount?, columnCount?}`。返回 `{count, sheets}`。
    pub async fn list_sheets(&self, node: &str, title: Option<&str>) -> ApiResult {
        if node.trim().is_empty() {
            return ApiResult::err(&verr("--node 去除空白后不能为空"));
        }
        if title.is_some_and(|t| t.trim().is_empty()) {
            return ApiResult::err(&verr("--title 显式传入时去除空白后不能为空"));
        }
        let tool = "get_all_sheets";
        let r = self.read(P, tool, json!({ "nodeId": node })).await;
        if !r.ok {
            return r;
        }
        match project_sheet_list(
            r.data.as_ref().unwrap_or(&Value::Null),
            title.unwrap_or_default(),
        ) {
            Ok(s) => done(P, tool, json!({ "count": s.len(), "sheets": s })),
            Err(e) => fail(P, tool, e),
        }
    }

    /// 完整读取并严格校验工作表范围（dws `sheet +read`）；结果被截断时失败。
    ///
    /// `get_cell_infos {nodeId, sheetId?, range?, valueRenderOption?}`。返回
    /// `{cells, colIndices, rowIndices, complete:true, hasMore:false, truncationReasons:[], resolvedRange?, returnedRange?, message?}`。
    pub async fn read_range_strict(&self, o: SheetReadOptions) -> ApiResult {
        if o.node.trim().is_empty() {
            return ApiResult::err(&verr("--node 去除空白后不能为空"));
        }
        for (v, f) in [(&o.sheet_id, "sheet-id"), (&o.range, "range")] {
            if let Err(e) = optional_nonblank(v, f) {
                return ApiResult::err(&e);
            }
        }
        if let Some(v) = &o.value_render_option {
            if !["formatted_value", "raw_value", "formula"].contains(&v.as_str()) {
                return ApiResult::err(&verr(
                    "--value-render-option 必须是 formatted_value / raw_value / formula",
                ));
            }
        }
        let mut a = Map::new();
        a.insert("nodeId".into(), json!(o.node));
        if let Some(v) = &o.sheet_id {
            a.insert("sheetId".into(), json!(v));
        }
        if let Some(v) = &o.range {
            a.insert("range".into(), json!(v));
        }
        if let Some(v) = &o.value_render_option {
            a.insert("valueRenderOption".into(), json!(v));
        }
        let tool = "get_cell_infos";
        let r = self.read(P, tool, Value::Object(a)).await;
        if !r.ok {
            return r;
        }
        match project_sheet_read(r.data.as_ref().unwrap_or(&Value::Null)) {
            Ok(v) => done(P, tool, v),
            Err(e) => fail(P, tool, e),
        }
    }
}
