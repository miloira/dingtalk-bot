//! 导入导出：`export data` / `+export-data`（网关安全的 5s 单跳等待 + taskId 续等）、`import upload` /
//! `+import-upload`、`import data` / `+import-data`（区分 pending / 成功 / 失败）、`+import-file`
//! （申请上传 → PUT 本地 CSV/XLS/XLSX → 同一 importId 触发导入，或只续等）
//! （dws `helpers/aitable_export.go` / `aitable_import_result.go` / `shortcut/aitable/import_file.go`）。

use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::attachment::put_bytes;
use super::common::*;
use super::query::unified_data;
use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::{files, DtError, DtResult};

const EXPORT_HOP_MS: i64 = 5000;
const EXPORT_MIN_MS: i64 = 200;

/// `export data` / `+export-data` 参数。
#[derive(Debug, Clone, Default)]
pub struct AitableExportDataOptions {
    pub base_id: String,
    /// 已有导出任务 ID（续等，不重新创建；与 scope / format / table / view 互斥）
    pub task_id: Option<String>,
    /// all | table | view
    pub scope: Option<String>,
    /// excel | attachment | excel_and_attachment | excel_with_inline_images（dws `--export-format`）
    pub format: Option<String>,
    /// scope=table / view 时必填
    pub table_id: Option<String>,
    /// scope=view 时必填
    pub view_id: Option<String>,
    /// 显式单次等待毫秒（> 0 时只调用一次，不自动续等）
    pub timeout_ms: Option<i64>,
    /// 自动续等的总预算秒数（dws `--timeout`，默认 45）
    pub timeout: Option<u64>,
}

/// `import data` 参数。
#[derive(Debug, Clone, Default)]
pub struct AitableImportDataOptions {
    /// import upload 返回的 importId（必填）
    pub import_id: String,
    /// 追加导入的目标表；不传则每个 Sheet 新建表
    pub table_id: Option<String>,
    /// 服务端等待超时（> 0）
    pub timeout: Option<i64>,
    /// 表头行号（> 0）
    pub header_row: Option<i64>,
    /// 源 Sheet 名
    pub src_sheet_name: Option<String>,
    /// 字段映射：目标字段名 → 源列名
    pub field_mapping: Option<Value>,
}

/// `+import-file` 参数（首次导入：base_id + file；续等：resume_import_id，二者互斥）。
#[derive(Debug, Clone, Default)]
pub struct AitableImportFileOptions {
    pub base_id: Option<String>,
    /// 工作目录内的非空 CSV / XLS / XLSX
    pub file: Option<String>,
    /// 只续等已有 importId
    pub resume_import_id: Option<String>,
    pub table_id: Option<String>,
    /// 服务端等待超时（> 0）
    pub timeout: Option<i64>,
    /// XLS/XLSX 表头行号（> 0；CSV 不支持）
    pub header_row: Option<i64>,
    /// XLS/XLSX 源 Sheet 名（CSV 不支持）
    pub src_sheet_name: Option<String>,
    /// 字段映射：非空目标字段名 → 非空源列名
    pub field_mapping: Option<Value>,
}

/// 导出仍在进行：返回 taskId。
fn export_pending_task(v: &Value) -> Option<String> {
    let p = match v.get("data") {
        Some(d) if d.is_object() => d,
        _ => v,
    };
    let pending = p
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("pending"));
    let url = p
        .get("downloadUrl")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let task = p
        .get("taskId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    (pending && url.trim().is_empty() && !task.is_empty()).then(|| task.to_string())
}

fn import_status_outcome(v: Option<&Value>) -> &'static str {
    match v.and_then(Value::as_str) {
        Some("success") => "success",
        Some("pending") => "pending",
        Some("partial_failure") => "partial_failure",
        Some("error" | "failed" | "failure" | "all_fail" | "timeout") => "failure",
        _ => "unknown",
    }
}

fn import_objects(v: &Value) -> Vec<Obj> {
    let mut out = Vec::new();
    let mut q = vec![v.clone()];
    while !q.is_empty() {
        let cur = q.remove(0);
        let Some(m) = cur.as_object() else { continue };
        out.push(m.clone());
        for k in ["data", "result"] {
            if let Some(n) = m.get(k).filter(|n| n.is_object()) {
                q.push(n.clone());
            }
        }
    }
    out
}

/// dws `importFileOutcome`：统一信封 ok/outcome 与任务 status 必须一致，否则 invalid。
fn import_outcome(v: &Value) -> &'static str {
    let objs = import_objects(v);
    let many = objs.len() > 1;
    let mut unified: Option<&'static str> = None;
    for (i, o) in objs.iter().enumerate() {
        if !o.contains_key("outcome") && !(i == 0 && o.contains_key("ok")) {
            continue;
        }
        let (Some(outcome), Some(okv)) = (
            o.get("outcome").and_then(Value::as_str),
            o.get("ok").and_then(Value::as_bool),
        ) else {
            return "invalid";
        };
        let oc: &'static str = match outcome {
            "success" if okv => "success",
            "pending" if okv => "pending",
            "partial_failure" if !okv => "partial_failure",
            "failure" if !okv => "failure",
            _ => return "invalid",
        };
        if unified.is_some_and(|u| u != oc) {
            return "invalid";
        }
        unified = Some(oc);
    }
    let skip = |i: usize, o: &Obj| i == 0 && many && o.get("status") == Some(&json!("success"));
    if let Some(u) = unified {
        for (i, o) in objs.iter().enumerate() {
            if !o.contains_key("status") || skip(i, o) {
                continue;
            }
            if import_status_outcome(o.get("status")) != u {
                return "invalid";
            }
        }
        return u;
    }
    for (i, o) in objs.iter().enumerate() {
        if o.contains_key("status")
            && !skip(i, o)
            && import_status_outcome(o.get("status")) == "unknown"
        {
            return "unknown";
        }
    }
    for want in ["failure", "partial_failure", "pending", "success"] {
        for (i, o) in objs.iter().enumerate() {
            if skip(i, o) {
                continue;
            }
            if import_status_outcome(o.get("status")) == want {
                return want;
            }
        }
    }
    let (mut s, mut f) = (false, false);
    for o in &objs {
        if let Some(b) = o.get("success").and_then(Value::as_bool) {
            s |= b;
            f |= !b;
        }
    }
    match (s, f) {
        (true, true) => "invalid",
        (_, true) => "failure",
        (true, _) => "success",
        _ => "unknown",
    }
}

/// 移除上传签名 URL / 凭据类字段（dws `sanitizeImportOutput`）。
fn sanitize(v: &Value, key: &str) -> Value {
    let n = key.replace(['_', '-'], "").to_lowercase();
    if n.contains("uploadurl")
        || n.contains("authorization")
        || [
            "token",
            "secret",
            "signature",
            "password",
            "credential",
            "apikey",
        ]
        .iter()
        .any(|s| n.ends_with(s))
    {
        return json!("<redacted>");
    }
    match v {
        Value::Object(m) => {
            Value::Object(m.iter().map(|(k, c)| (k.clone(), sanitize(c, k))).collect())
        }
        Value::Array(a) => Value::Array(a.iter().map(|c| sanitize(c, key)).collect()),
        Value::String(s) => {
            if key == "url" && navigation_url(s) {
                return v.clone();
            }
            let l = s.to_lowercase();
            if l.contains("http://")
                || l.contains("https://")
                || l.contains("authorization:")
                || l.contains("x-oss-signature")
                || l.contains("x-amz-signature")
                || l.contains("signature=")
            {
                return json!("<redacted>");
            }
            v.clone()
        }
        _ => v.clone(),
    }
}

fn opaque_id(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 512
        && !v.contains(['/', '?', '#'])
        && !v.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn navigation_url(raw: &str) -> bool {
    let Ok(u) = url::Url::parse(raw) else {
        return false;
    };
    if u.scheme() != "https"
        || !matches!(
            u.host_str(),
            Some("alidocs.dingtalk.com" | "docs.dingtalk.com")
        )
        || !u.username().is_empty()
        || u.fragment().is_some()
    {
        return false;
    }
    let Some(base) = u.path().strip_prefix("/i/nodes/") else {
        return false;
    };
    if !opaque_id(base) {
        return false;
    }
    let Some(q) = u.query() else { return true };
    let pairs: Vec<(String, String)> = url::form_urlencoded::parse(q.as_bytes())
        .into_owned()
        .collect();
    if pairs.len() != 1 || pairs[0].0 != "iframeQuery" {
        return false;
    }
    let inner: Vec<(String, String)> = url::form_urlencoded::parse(pairs[0].1.as_bytes())
        .into_owned()
        .collect();
    let get = |k: &str| {
        inner
            .iter()
            .filter(|(x, _)| x == k)
            .map(|(_, v)| v.clone())
            .collect::<Vec<_>>()
    };
    inner.len() == 2
        && get("entrance") == vec!["data".to_string()]
        && get("sheetId").len() == 1
        && opaque_id(&get("sheetId")[0])
}

/// 导入上传地址只接受审阅过的 OSS bucket 主机与对象路径（dws `validateImportUploadURL`）。
fn validate_import_url(raw: &str) -> DtResult<()> {
    let bad = || {
        rerr(
            "invalid_upload_url",
            "prepare_import_upload returned an invalid uploadUrl",
        )
    };
    let u = url::Url::parse(raw).map_err(|_| bad())?;
    let host = u.host_str().unwrap_or_default().to_lowercase();
    let trusted = matches!(
        host.as_str(),
        "alidocs-notable.cn-zhangjiakou.oss.aliyuncs.com"
            | "alidocs-notable-sg.ap-southeast-1.oss.aliyuncs.com"
            | "alidocs-notable-test.cn-zhangjiakou.oss.aliyuncs.com"
    );
    let path_ok = crate::util::static_regex!(r"^/notable/mcp_import_temp/[0-9a-f]{32}/[^/]+$")
        .is_match(u.path());
    let last = u.path().rsplit('/').next().unwrap_or_default();
    if u.scheme() != "https"
        || !u.username().is_empty()
        || u.password().is_some()
        || u.port().is_some_and(|p| p != 443)
        || !trusted
        || u.fragment().is_some()
        || !path_ok
        || last == "."
        || last == ".."
    {
        return Err(bad());
    }
    Ok(())
}

impl DingTalkBot {
    /// 导出 AI 表格数据（dws `aitable export data` / `+export-data` → `export_data`）：不传 task_id 时按 scope /
    /// format 创建任务；未显式 `timeout_ms` 时每跳等待 5000ms，返回 pending + taskId 则在 `timeout`（默认 45s）
    /// 预算内按 taskId 续等，预算将尽时返回最后的 pending 回执。
    pub async fn aitable_export_data(&self, o: AitableExportDataOptions) -> ApiResult {
        const T: &str = "export_data";
        let mut a = obj(json!({ "baseId": o.base_id }));
        let check = (|| {
            if o.base_id.trim().is_empty() {
                return Err(verr("--base-id 不能为空"));
            }
            let task = o.task_id.clone().unwrap_or_default().trim().to_string();
            let format = o.format.clone().unwrap_or_default().trim().to_string();
            if !task.is_empty() {
                if !format.is_empty()
                    || o.scope.is_some()
                    || o.table_id.is_some()
                    || o.view_id.is_some()
                {
                    return Err(verr("--task-id is mutually exclusive with --scope, --export-format, --table-id, and --view-id"));
                }
                a.insert("taskId".into(), json!(task));
                return Ok(());
            }
            let scope = o.scope.clone().unwrap_or_default().trim().to_lowercase();
            if scope.is_empty() {
                return Err(verr("需指定 --task-id，或同时指定 --scope 和 --format"));
            }
            if format.is_empty() {
                return Err(verr("missing required flag(s): --export-format"));
            }
            let nonempty = |v: &Option<String>| v.as_ref().is_some_and(|s| !s.trim().is_empty());
            match scope.as_str() {
                "all" if o.table_id.is_some() || o.view_id.is_some() => {
                    return Err(verr("--scope=all does not accept --table-id or --view-id"))
                }
                "all" => {}
                "table" if !nonempty(&o.table_id) => {
                    return Err(verr("missing required flag(s): --table-id"))
                }
                "table" if o.view_id.is_some() => {
                    return Err(verr("--scope=table does not accept --view-id"))
                }
                "table" => {}
                "view" if !nonempty(&o.table_id) || !nonempty(&o.view_id) => {
                    return Err(verr("missing required flag(s): --table-id, --view-id"))
                }
                "view" => {}
                _ => {
                    return Err(verr(format!(
                        "--scope must be one of all, table, or view, got {scope:?}"
                    )))
                }
            }
            let format = format.to_lowercase();
            if ![
                "excel",
                "attachment",
                "excel_and_attachment",
                "excel_with_inline_images",
            ]
            .contains(&format.as_str())
            {
                return Err(verr(format!("--export-format must be one of excel, attachment, excel_and_attachment, or excel_with_inline_images, got {format:?}")));
            }
            a.insert("scope".into(), json!(scope));
            a.insert("format".into(), json!(format));
            if let Some(t) = o.table_id.as_ref().filter(|t| !t.is_empty()) {
                a.insert("tableId".into(), json!(t));
            }
            if let Some(v) = o.view_id.as_ref().filter(|v| !v.is_empty()) {
                a.insert("viewId".into(), json!(v));
            }
            Ok(())
        })();
        if let Err(e) = check {
            return fail(P, T, e);
        }
        if let Some(ms) = o.timeout_ms.filter(|m| *m > 0) {
            a.insert("timeoutMs".into(), json!(ms));
            return self.read(P, T, Value::Object(a)).await;
        }
        let budget = Duration::from_secs(o.timeout.filter(|t| *t > 0).unwrap_or(45));
        let deadline = Instant::now() + budget;
        a.insert("timeoutMs".into(), json!(EXPORT_HOP_MS));
        let mut last_pending: Option<Value> = None;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if let Some(p) = last_pending
                .as_ref()
                .filter(|_| remaining < Duration::from_secs(2))
            {
                return ok(P, T, p.clone());
            }
            let data = match call(self, P, T, Value::Object(a.clone())).await {
                Ok(d) => d,
                Err(e) => {
                    if let (Some(p), true) = (
                        &last_pending,
                        Instant::now() >= deadline && e.kind == crate::dingtalk::ErrorKind::Network,
                    ) {
                        return ok(P, T, p.clone());
                    }
                    return fail(P, T, e);
                }
            };
            let Some(task) = export_pending_task(&data) else {
                return ok(P, T, data);
            };
            last_pending = Some(data);
            let left = deadline.saturating_duration_since(Instant::now());
            let ms = if left <= Duration::from_secs(4) {
                EXPORT_MIN_MS
            } else {
                EXPORT_HOP_MS
            };
            a = obj(json!({ "baseId": o.base_id, "taskId": task, "timeoutMs": ms }));
        }
    }

    /// 为导入任务申请 OSS 直传地址（dws `aitable import upload` / `+import-upload` → `prepare_import_upload`）：
    /// `file_size` 必须 > 0；可选 tableNames。
    pub async fn aitable_import_upload(
        &self,
        base_id: &str,
        file_name: &str,
        file_size: i64,
        table_names: Option<&[String]>,
    ) -> ApiResult {
        let mut a = json!({ "baseId": base_id, "fileName": file_name, "fileSize": file_size });
        if let Some(n) = table_names.filter(|n| !n.is_empty()) {
            a["tableNames"] = json!(n);
        }
        let args = if base_id.trim().is_empty() || file_name.trim().is_empty() {
            Err(verr("--base-id 与 --file-name 不能为空"))
        } else if file_size <= 0 {
            Err(verr(
                "flag --file-size is required and must be a positive integer",
            ))
        } else {
            Ok(a.clone())
        };
        self.write(
            WriteMeta::new("aitableImportUpload").to(a),
            P,
            "prepare_import_upload",
            args,
        )
        .await
    }

    /// 将已上传文件导入（dws `aitable import data` / `+import-data` → `import_data`）：status=success 成功；
    /// pending 返回 `ok=true`、`error_code=pending`（用同一 importId 续等）；partial_failure / 失败状态返回 `ok=false`
    /// 且回执保留在 `data`，不自动重放。
    pub async fn aitable_import_data(&self, o: AitableImportDataOptions) -> ApiResult {
        const T: &str = "import_data";
        let mut a = obj(json!({ "importId": o.import_id }));
        let args = (|| {
            if o.import_id.trim().is_empty() {
                return Err(verr("--import-id 不能为空"));
            }
            if let Some(t) = o.table_id.as_ref().filter(|t| !t.is_empty()) {
                a.insert("tableId".into(), json!(t));
            }
            if let Some(t) = o.timeout.filter(|t| *t > 0) {
                a.insert("timeout".into(), json!(t));
            }
            if let Some(h) = o.header_row.filter(|h| *h > 0) {
                a.insert("headerRow".into(), json!(h));
            }
            if let Some(s) = o.src_sheet_name.as_ref().filter(|s| !s.is_empty()) {
                a.insert("srcSheetName".into(), json!(s));
            }
            if let Some(m) = &o.field_mapping {
                let mm = m
                    .as_object()
                    .ok_or_else(|| verr("--field-mapping must be valid JSON object"))?;
                if mm.values().any(|v| !v.is_string()) {
                    return Err(verr("--field-mapping must be valid JSON object of strings"));
                }
                a.insert("fieldMapping".into(), m.clone());
            }
            Ok(Value::Object(a.clone()))
        })();
        let mut r = self
            .write(
                WriteMeta::new("aitableImportData").to(json!({ "importId": o.import_id })),
                P,
                T,
                args,
            )
            .await;
        if !r.ok || r.dry_run {
            return r;
        }
        let data = unified_data(r.data.as_ref().unwrap_or(&Value::Null));
        r.data = Some(data.clone());
        match data.get("status").and_then(Value::as_str) {
            Some("success") => {}
            Some("pending") => {
                r.error_code = Some("pending".into());
                r.data = Some(
                    json!({ "result": data, "importId": o.import_id, "state": "pending",
                    "nextCommand": recovery_command(&["dws", "aitable", "import", "data", "--import-id", &o.import_id]) }),
                );
            }
            Some("partial_failure") => {
                r.ok = false;
                r.error = Some("服务端报告导入任务部分失败，请保留原 importId 和回执，核对失败项及目标数据，不要自动重放导入".into());
                r.error_code = Some("import_task_partial_failure".into());
            }
            Some("all_fail" | "timeout" | "failed" | "failure") => {
                r.ok = false;
                r.error = Some("服务端报告导入任务失败，请核对目标数据后再决定是否重试".into());
                r.error_code = Some("import_task_failed".into());
            }
            _ => {
                r.ok = false;
                r.error = Some("导入未返回成功或等待状态，请保留 importId 并核对目标数据".into());
                r.error_code = Some("projection_unknown".into());
            }
        }
        r
    }

    /// 本地文件导入闭环（dws `aitable +import-file`）：`prepare_import_upload` → PUT 文件（只接受审阅过的 OSS
    /// 主机与对象路径，不跟随重定向）→ 同一 importId `import_data`；`resume_import_id` 只续等。结果中的签名 URL /
    /// 凭据字段被脱敏；pending 时 `status=pending` 并给出续等命令。dws 的 DNS 固定公网 IP 拨号未移植。
    pub async fn aitable_import_file(&self, o: AitableImportFileOptions) -> ApiResult {
        const T: &str = "import_data";
        let resume = o
            .resume_import_id
            .clone()
            .unwrap_or_default()
            .trim()
            .to_string();
        if !resume.is_empty() {
            if o.base_id.is_some()
                || o.file.is_some()
                || o.table_id.is_some()
                || o.header_row.is_some()
                || o.src_sheet_name.is_some()
                || o.field_mapping.is_some()
            {
                return fail(P, T, verr("--resume-import-id 与首次导入参数（base-id / file / table-id / header-row / src-sheet-name / field-mapping）互斥"));
            }
            if o.timeout.is_some_and(|t| t <= 0) {
                return fail(P, T, verr("--timeout 必须大于 0"));
            }
            return self.aitable_rec_import_resume(&resume, o.timeout).await;
        }
        let base = o.base_id.clone().unwrap_or_default().trim().to_string();
        let file = o.file.clone().unwrap_or_default().trim().to_string();
        if base.is_empty() || file.is_empty() {
            return fail(
                P,
                T,
                verr("首次导入必须同时提供 --base-id 和 --file；续等使用 --resume-import-id"),
            );
        }
        if o.timeout.is_some_and(|t| t <= 0) {
            return fail(P, T, verr("--timeout 必须大于 0"));
        }
        if o.header_row.is_some_and(|t| t <= 0) {
            return fail(P, T, verr("--header-row 必须大于 0"));
        }
        let cwd = self.options().cwd.clone();
        let opened = (|| {
            let path = files::safe_input_path(&cwd, &file)
                .map_err(|e| verr(format!("无法打开 --file: {}", e.message)))?;
            let md = std::fs::metadata(&path).map_err(|e| verr(format!("无法打开 --file: {e}")))?;
            if !md.is_file() || md.len() == 0 {
                return Err(verr("--file 必须是非空普通文件"));
            }
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let ext = std::path::Path::new(&name)
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if !["csv", "xls", "xlsx"].contains(&ext.as_str()) {
                return Err(verr("--file 仅支持 CSV、XLS 或 XLSX"));
            }
            if ext == "csv" && o.header_row.is_some() {
                return Err(verr("CSV 表头固定为第一行，不支持 --header-row"));
            }
            if ext == "csv" && o.src_sheet_name.is_some() {
                return Err(verr("CSV 没有 Sheet，不支持 --src-sheet-name"));
            }
            Ok((path, name, md.len()))
        })();
        let (path, name, size) = match opened {
            Ok(x) => x,
            Err(e) => return fail(P, T, e),
        };
        let mut params = Obj::new();
        if let Some(t) = &o.table_id {
            params.insert("tableId".into(), json!(t));
        }
        if let Some(s) = &o.src_sheet_name {
            params.insert("srcSheetName".into(), json!(s));
        }
        if let Some(t) = o.timeout {
            params.insert("timeout".into(), json!(t));
        }
        if let Some(h) = o.header_row {
            params.insert("headerRow".into(), json!(h));
        }
        if let Some(m) = &o.field_mapping {
            let Some(mm) = m.as_object() else {
                return fail(P, T, verr("--field-mapping 必须是 JSON 对象"));
            };
            if mm.iter().any(|(k, v)| {
                k.trim().is_empty() || !v.as_str().is_some_and(|s| !s.trim().is_empty())
            }) {
                return fail(
                    P,
                    T,
                    verr("--field-mapping 的目标字段名和源列名必须是非空字符串"),
                );
            }
            params.insert("fieldMapping".into(), m.clone());
        }
        let mut c = Composite::new("import_file");
        c.resolved = Some(obj(
            json!({ "mode": "initial", "baseId": base, "fileName": name, "fileSize": size }),
        ));
        c.plan = vec![
            step(
                1,
                "prepare import upload",
                "prepare_import_upload",
                "planned",
                0,
                0,
            ),
            step(2, "PUT file bytes", "HTTP PUT", "planned", 0, 0),
            step(3, "trigger and wait import", "import_data", "planned", 0, 0),
        ];
        if self.options().dry_run {
            c.status = "planned".into();
            c.executed = false;
            return c.done();
        }
        let prep = match mutate(
            self,
            "aitableImportFile",
            P,
            "prepare_import_upload",
            json!({ "baseId": base, "fileName": name, "fileSize": size }),
        )
        .await
        {
            Ok(d) => d,
            Err(e) => {
                c.status = "unknown".into();
                return c.error(&e, false);
            }
        };
        let url = find_string(&prep, &["uploadUrl"]);
        let import_id = find_string(&prep, &["importId"]);
        if url.is_empty() || import_id.is_empty() {
            c.status = "unknown".into();
            return c.error(
                &rerr(
                    "invalid_upload_response",
                    "prepare_import_upload response is missing uploadUrl or importId",
                ),
                false,
            );
        }
        if let Some(r) = c.resolved.as_mut() {
            r.insert("importId".into(), json!(import_id));
        }
        c.known_effects
            .push(json!({ "tool": "prepare_import_upload", "importId": import_id }));
        if let Err(e) = validate_import_url(&url) {
            c.status = "partial_success".into();
            return c.error(&e, false);
        }
        let inspect = "inspect upload state; do not start a new import blindly";
        match put_bytes(&url, &path, size, &[]).await {
            Err(_) => {
                c.status = "partial_success".into();
                c.checkpoint = obj(json!({ "importId": import_id, "nextStep": inspect }));
                return c.error(
                    &DtError::network("import HTTP PUT failed before a response was received"),
                    false,
                );
            }
            Ok(s) if !(200..300).contains(&s) => {
                c.status = "partial_success".into();
                c.checkpoint =
                    obj(json!({ "importId": import_id, "httpStatus": s, "nextStep": inspect }));
                return c.error(
                    &DtError::api(format!("import HTTP PUT returned status {s}")),
                    false,
                );
            }
            Ok(_) => {}
        }
        c.known_effects.push(
            json!({ "tool": "HTTP PUT", "importId": import_id, "fileName": name, "size": size }),
        );
        params.insert("importId".into(), json!(import_id));
        match mutate(
            self,
            "aitableImportFile",
            P,
            "import_data",
            Value::Object(params),
        )
        .await
        {
            Ok(d) => finish_import(c, "initial", &import_id, &d, 3),
            Err(e) => {
                c.status = "unknown".into();
                c.checkpoint = obj(
                    json!({ "importId": import_id, "nextStep": "check target data, then continue waiting with the same importId" }),
                );
                c.next_command = recovery_command(&[
                    "dws",
                    "aitable",
                    "+import-file",
                    "--resume-import-id",
                    &import_id,
                ]);
                c.error(&e, false)
            }
        }
    }

    async fn aitable_rec_import_resume(&self, import_id: &str, timeout: Option<i64>) -> ApiResult {
        let mut c = Composite::new("import_file");
        c.resolved = Some(obj(json!({ "mode": "resume", "importId": import_id })));
        c.plan = vec![step(
            1,
            "continue waiting import",
            "import_data",
            "planned",
            0,
            0,
        )];
        if self.options().dry_run {
            c.status = "planned".into();
            c.executed = false;
            return c.done();
        }
        let mut a = json!({ "importId": import_id });
        if let Some(t) = timeout {
            a["timeout"] = json!(t);
        }
        match mutate(self, "aitableImportFile", P, "import_data", a).await {
            Ok(d) => finish_import(c, "resume", import_id, &d, 1),
            Err(e) => {
                c.status = "unknown".into();
                c.checkpoint = obj(
                    json!({ "importId": import_id, "nextStep": "check target data before continuing to wait again" }),
                );
                c.next_command = recovery_command(&[
                    "dws",
                    "aitable",
                    "+import-file",
                    "--resume-import-id",
                    import_id,
                ]);
                c.error(&e, false)
            }
        }
    }
}

fn finish_import(
    mut c: Composite,
    mode: &str,
    import_id: &str,
    data: &Value,
    completed: usize,
) -> ApiResult {
    let mut r = obj(json!({ "mode": mode, "importId": import_id, "response": sanitize(data, "") }));
    let s = sanitize(&Value::Object(response_object(data)), "");
    for k in ["url", "links", "baseId", "tableId", "tableIds"] {
        if let Some(v) = s.get(k) {
            r.insert(k.into(), v.clone());
        }
    }
    c.result = Some(r);
    let resume = recovery_command(&[
        "dws",
        "aitable",
        "+import-file",
        "--resume-import-id",
        import_id,
    ]);
    match import_outcome(data) {
        "success" => {
            c.completed_count = completed;
            c.verification = Some(obj(
                json!({ "status": "service_confirmed", "importId": import_id }),
            ));
            c.done()
        }
        "pending" => {
            c.status = "pending".into();
            c.checkpoint = obj(
                json!({ "importId": import_id, "nextStep": "check target data or continue waiting with the same importId" }),
            );
            c.next_command = resume;
            let mut r = c.done();
            r.error_code = Some("pending".into());
            r
        }
        "partial_failure" | "failure" => {
            c.status = "partial_success".into();
            c.checkpoint = obj(
                json!({ "importId": import_id, "nextStep": "inspect failed items and target data before any retry" }),
            );
            c.error(
                &DtError::api("import_data returned a non-success terminal outcome"),
                false,
            )
        }
        _ => {
            c.status = "unknown".into();
            c.checkpoint = obj(
                json!({ "importId": import_id, "nextStep": "inspect target data; the import response outcome is not trustworthy" }),
            );
            c.error(
                &DtError::api(
                    "import_data response has no consistent success/pending/failure outcome",
                ),
                false,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcomes() {
        assert_eq!(
            import_outcome(&json!({"success":true,"status":"success","data":{"status":"pending"}})),
            "pending"
        );
        assert_eq!(
            import_outcome(&json!({"success":true,"data":{"status":"success"}})),
            "success"
        );
        assert_eq!(
            import_outcome(&json!({"data":{"status":"weird"}})),
            "unknown"
        );
        assert_eq!(
            import_outcome(&json!({"ok":true,"outcome":"success","data":{"status":"failed"}})),
            "invalid"
        );
    }

    #[test]
    fn sanitizes_and_validates() {
        let s = sanitize(
            &json!({"uploadUrl":"https://x","msg":"see https://y","url":"https://alidocs.dingtalk.com/i/nodes/abc"}),
            "",
        );
        assert_eq!(s["uploadUrl"], "<redacted>");
        assert_eq!(s["msg"], "<redacted>");
        assert_eq!(s["url"], "https://alidocs.dingtalk.com/i/nodes/abc");
        assert!(validate_import_url("https://alidocs-notable.cn-zhangjiakou.oss.aliyuncs.com/notable/mcp_import_temp/0123456789abcdef0123456789abcdef/a.csv?sig=1").is_ok());
        assert!(validate_import_url("https://evil.example.com/notable/mcp_import_temp/0123456789abcdef0123456789abcdef/a.csv").is_err());
        assert_eq!(
            export_pending_task(&json!({"data":{"status":"pending","taskId":"t1"}})).as_deref(),
            Some("t1")
        );
        assert!(
            export_pending_task(&json!({"data":{"status":"done","downloadUrl":"u"}})).is_none()
        );
    }
}
