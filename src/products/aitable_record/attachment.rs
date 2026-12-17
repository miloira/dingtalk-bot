//! 附件：`attachment upload / remove`、`+attachment-upload`、`+attachment-put`（申请凭证 → PUT 本地文件 →
//! 写单元格 → 读回）、`+attachment-remove`（按 resourceId 或替换路径删除并读回）、`+record-download-attachment`
//! （dws `attachment_composite.go` / `attachment_removal.go` / `parity_attachment_download.go`）。
//! 本地文件读写限制在 `options().cwd` 内。

use std::path::Path;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::common::*;
use super::write::read_exact;
use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::{files, DtError, DtResult};

const MAX_ATTACHMENT: u64 = 100 * 1024 * 1024;

/// `+attachment-put` 参数。
#[derive(Debug, Clone, Default)]
pub struct AitableAttachmentPutOptions {
    pub base_id: String,
    pub table_id: String,
    pub record_id: String,
    /// attachment 字段 ID
    pub field_id: String,
    /// 第一个本地文件（工作目录内相对路径）
    pub file: String,
    /// 同次上传的其他文件（合计最多 10 个，文件名须不同）
    pub additional_files: Vec<String>,
    /// `append`（默认，保留现有附件）| `replace`
    pub mode: Option<String>,
    /// 覆盖自动推断的 MIME type
    pub mime_type: Option<String>,
}

/// `+attachment-remove` 参数（三选一：remove_name / resource_ids / clear_all）。
#[derive(Debug, Clone, Default)]
pub struct AitableAttachmentRemoveOptions {
    pub base_id: String,
    pub table_id: String,
    pub record_id: String,
    pub field_id: String,
    /// 移除精确文件名的所有匹配项
    pub remove_name: Option<String>,
    /// 精确 resourceId 列表
    pub resource_ids: Option<Vec<String>>,
    /// 清空该字段全部附件
    pub clear_all: bool,
}

/// 读取一个附件单元格（记录必须按 ID 精确返回；缺失或 null 视为空列表）。
async fn read_cell(
    bot: &DingTalkBot,
    base: &str,
    table: &str,
    record: &str,
    field: &str,
) -> DtResult<Vec<Obj>> {
    let rec = read_exact(bot, base, table, record).await?;
    let cells = rec.get("cells").and_then(Value::as_object).ok_or_else(|| {
        rerr(
            "record_readback_mismatch",
            format!("record {record} is missing cells"),
        )
    })?;
    let raw = match cells.get(field) {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(v) => v,
    };
    let list = raw.as_array().ok_or_else(|| {
        rerr(
            "record_readback_mismatch",
            format!("attachment field {field} is not an array"),
        )
    })?;
    let mut out = Vec::new();
    for (i, it) in list.iter().enumerate() {
        out.push(it.as_object().cloned().ok_or_else(|| {
            rerr(
                "record_readback_mismatch",
                format!("attachment field {field} item {i} is not an object"),
            )
        })?);
    }
    Ok(out)
}

fn token_of(m: &Obj) -> String {
    string_value(m, &["fileToken", "file_token"])
}

fn name_of(m: &Obj) -> String {
    string_value(m, &["fileName", "filename", "name"])
}

fn resource_of(m: &Obj) -> String {
    string_value(m, &["resourceId"]).trim().to_string()
}

/// 扩展名 → MIME（dws `mime.TypeByExtension` 的常见子集；未知为 application/octet-stream）。
fn guess_mime(name: &str) -> String {
    let ext = Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "txt" => "text/plain; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "md" => "text/markdown; charset=utf-8",
        "html" | "htm" => "text/html; charset=utf-8",
        "json" => "application/json",
        "xml" => "text/xml; charset=utf-8",
        "zip" => "application/zip",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "mp4" => "video/mp4",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        _ => "application/octet-stream",
    }
    .to_string()
}

struct Upload {
    path: std::path::PathBuf,
    name: String,
    size: u64,
    mime: String,
    token: String,
}

fn open_attachment(cwd: &Path, raw: &str, mime: Option<&str>) -> DtResult<Upload> {
    let path = files::safe_input_path(cwd, raw)
        .map_err(|e| verr(format!("无法打开 --file: {}", e.message)))?;
    let md = std::fs::metadata(&path).map_err(|e| verr(format!("无法打开 --file: {e}")))?;
    if !md.is_file() || md.len() == 0 || md.len() > MAX_ATTACHMENT {
        return Err(verr(format!(
            "--file 必须是 1..{MAX_ATTACHMENT} 字节的普通文件"
        )));
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let mime = mime
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(String::from)
        .unwrap_or_else(|| guess_mime(&name));
    Ok(Upload {
        path,
        name,
        size: md.len(),
        mime,
        token: String::new(),
    })
}

/// https，或仅限回环测试服务器的 http；不含凭据。
fn validate_upload_url(raw: &str) -> DtResult<url::Url> {
    let u = url::Url::parse(raw).map_err(|_| {
        rerr(
            "invalid_upload_url",
            "prepare_attachment_upload returned an invalid uploadUrl",
        )
    })?;
    if u.host_str().is_none_or(str::is_empty)
        || !u.username().is_empty()
        || u.password().is_some()
        || (u.scheme() != "https" && u.scheme() != "http")
    {
        return Err(rerr(
            "invalid_upload_url",
            "prepare_attachment_upload returned an invalid uploadUrl",
        ));
    }
    if u.scheme() == "http" && !loopback(&u) {
        return Err(rerr(
            "invalid_upload_url",
            "plaintext attachment uploadUrl is allowed only for loopback test servers",
        ));
    }
    Ok(u)
}

fn loopback(u: &url::Url) -> bool {
    match u.host() {
        Some(url::Host::Domain(d)) => d == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// 解析签名请求头（只展开 data / result 信封；名称为 HTTP token、值无控制字符、不重复）。
fn upload_headers(data: &Value, fallback_mime: &str) -> DtResult<Vec<(String, String)>> {
    let mut d = data;
    for _ in 0..4 {
        if d.get("uploadHeaders").is_some() {
            break;
        }
        match d
            .get("data")
            .filter(|v| v.is_object())
            .or_else(|| d.get("result").filter(|v| v.is_object()))
        {
            Some(n) => d = n,
            None => break,
        }
    }
    let mut headers = vec![("Content-Type".to_string(), fallback_mime.to_string())];
    let raw = match d.get("uploadHeaders") {
        None | Some(Value::Null) => return Ok(headers),
        Some(v) => v,
    };
    let bad = || {
        rerr(
            "invalid_upload_headers",
            "prepare_attachment_upload returned invalid uploadHeaders",
        )
    };
    let map = raw.as_object().ok_or_else(bad)?;
    let mut seen: Vec<String> = Vec::new();
    for (k, v) in map {
        let v = v
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(bad)?;
        if k.is_empty()
            || !k
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c))
        {
            return Err(bad());
        }
        if v.chars().any(|c| (c < ' ' && c != '\t') || c == '\u{7f}') {
            return Err(bad());
        }
        let lower = k.to_lowercase();
        if seen.contains(&lower) {
            return Err(rerr(
                "invalid_upload_headers",
                "prepare_attachment_upload returned duplicate uploadHeaders",
            ));
        }
        seen.push(lower);
        headers.retain(|(x, _)| !x.eq_ignore_ascii_case(k));
        headers.push((k.clone(), v.to_string()));
    }
    Ok(headers)
}

/// PUT 原始字节（不跟随重定向，2xx 视为成功）。
pub(crate) async fn put_bytes(
    url: &str,
    path: &Path,
    size: u64,
    headers: &[(String, String)],
) -> DtResult<u16> {
    let client = files::transfer_http()?;
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|e| verr(format!("打开文件失败: {e}")))?;
    let body = reqwest::Body::wrap_stream(tokio_util::io::ReaderStream::new(file));
    let mut req = client
        .put(url)
        .timeout(files::FILE_PUT_TIMEOUT)
        .header("Content-Length", size.to_string());
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let resp = req
        .body(body)
        .send()
        .await
        .map_err(|_| DtError::network("HTTP PUT failed before a response was received"))?;
    let status = resp.status().as_u16();
    let _ = resp.bytes().await;
    Ok(status)
}

struct RemovalPlan {
    tool: &'static str,
    resource_ids: Vec<String>,
    remaining: Vec<Obj>,
    replacement: Vec<Value>,
    removed: usize,
}

fn plan_by_name(existing: &[Obj], name: &str, clear_all: bool) -> DtResult<RemovalPlan> {
    let mut p = RemovalPlan {
        tool: "remove_attachments",
        resource_ids: vec![],
        remaining: vec![],
        replacement: vec![],
        removed: 0,
    };
    if clear_all {
        p.removed = existing.len();
        return Ok(p);
    }
    let mut all_ids = true;
    for it in existing {
        if name_of(it) != name {
            p.remaining.push(it.clone());
            continue;
        }
        p.removed += 1;
        let id = resource_of(it);
        if id.is_empty() {
            all_ids = false;
        } else if !p.resource_ids.contains(&id) {
            p.resource_ids.push(id);
        }
    }
    if p.removed == 0 {
        return Ok(p);
    }
    if all_ids {
        if p.remaining
            .iter()
            .any(|it| p.resource_ids.contains(&resource_of(it)))
        {
            return Err(verr(
                "目标附件 resourceId 同时出现在不同文件名下，无法按名称唯一确定删除范围",
            )
            .with_code("attachment_identity_ambiguous"));
        }
        return Ok(p);
    }
    p.tool = "update_records";
    p.resource_ids.clear();
    for (i, it) in p.remaining.iter().enumerate() {
        let t = token_of(it);
        if t.is_empty() {
            return Err(verr(format!("待删除附件缺少 resourceId，且剩余附件[{i}]缺少 fileToken，当前命令无法可靠保留后删除；取得真实 resourceId 后可用 aitable attachment remove --resource-ids")).with_code("attachment_tokens_unavailable"));
        }
        p.replacement.push(json!({ "fileToken": t }));
    }
    Ok(p)
}

fn plan_by_ids(existing: &[Obj], requested: &[String]) -> DtResult<RemovalPlan> {
    let mut p = RemovalPlan {
        tool: "remove_attachments",
        resource_ids: vec![],
        remaining: vec![],
        replacement: vec![],
        removed: 0,
    };
    let mut found: Vec<String> = Vec::new();
    for it in existing {
        let id = resource_of(it);
        if !requested.contains(&id) {
            p.remaining.push(it.clone());
            continue;
        }
        if found.contains(&id) {
            return Err(
                verr("单元格附件 ID 重复，无法唯一选择").with_code("attachment_identity_ambiguous")
            );
        }
        found.push(id.clone());
        p.removed += 1;
        p.resource_ids.push(id);
    }
    if found.len() != requested.len() {
        return Err(
            verr("部分附件 ID 不属于目标单元格，未执行删除").with_code("attachment_not_found")
        );
    }
    Ok(p)
}

fn verify_removal(actual: &[Obj], p: &RemovalPlan, name: &str) -> DtResult<()> {
    let bad = |m: String| rerr("record_readback_mismatch", m);
    if actual.len() != p.remaining.len() {
        return Err(bad(format!(
            "attachment read-back count is {}, want {}",
            actual.len(),
            p.remaining.len()
        )));
    }
    for it in actual {
        if !name.is_empty() && name_of(it) == name {
            return Err(bad(format!(
                "attachment {name:?} is still present after removal"
            )));
        }
        let id = resource_of(it);
        if !id.is_empty() && p.resource_ids.contains(&id) {
            return Err(bad(format!(
                "removed attachment resourceId {id} is still present"
            )));
        }
    }
    let mut used = vec![false; actual.len()];
    for want in &p.remaining {
        let (id, tok) = (resource_of(want), token_of(want));
        let hit = (0..actual.len()).find(|&i| {
            !used[i]
                && ((!id.is_empty() && resource_of(&actual[i]) == id)
                    || (id.is_empty() && !tok.is_empty() && token_of(&actual[i]) == tok))
        });
        match hit {
            Some(i) => used[i] = true,
            None => {
                return Err(bad(format!(
                    "retained attachment {:?} identity could not be verified",
                    name_of(want)
                )))
            }
        }
    }
    Ok(())
}

impl DingTalkBot {
    /// 为 attachment 字段申请 OSS 直传地址（dws `aitable attachment upload` / `+attachment-upload` →
    /// `prepare_attachment_upload`）：返回 uploadUrl / uploadHeaders / fileToken；`size` 须 > 0。
    pub async fn aitable_attachment_upload(
        &self,
        base_id: &str,
        file_name: &str,
        size: i64,
        mime_type: Option<&str>,
    ) -> ApiResult {
        let mut a = json!({ "baseId": base_id, "fileName": file_name, "size": size });
        if let Some(m) = mime_type.filter(|m| !m.is_empty()) {
            a["mimeType"] = json!(m);
        }
        let args = if base_id.trim().is_empty() || file_name.trim().is_empty() {
            Err(verr("missing required flag --base-id / --file-name"))
        } else if size <= 0 {
            Err(verr("--size 文件大小（字节）须 > 0"))
        } else {
            Ok(a.clone())
        };
        self.write(
            WriteMeta::new("aitableAttachmentUpload").to(a),
            P,
            "prepare_attachment_upload",
            args,
        )
        .await
    }

    /// 删除记录附件（dws `aitable attachment remove` → `remove_attachments`）：至少指定 field_id 或 resource_ids；
    /// 仅 field_id 清空该字段，仅 resource_ids 在全部附件字段中删除匹配项。
    pub async fn aitable_attachment_remove(
        &self,
        base_id: &str,
        table_id: &str,
        record_id: &str,
        field_id: Option<&str>,
        resource_ids: Option<&[String]>,
    ) -> ApiResult {
        let mut a = json!({ "baseId": base_id, "tableId": table_id, "recordId": record_id });
        let field = field_id.map(str::trim).filter(|f| !f.is_empty());
        let ids = resource_ids.map(csv);
        if let Some(f) = field {
            a["fieldId"] = json!(f);
        }
        let args = if base_id.trim().is_empty()
            || table_id.trim().is_empty()
            || record_id.trim().is_empty()
        {
            Err(verr("--base-id / --table-id / --record-id 不能为空"))
        } else if field.is_none() && ids.as_ref().is_none_or(|i| i.is_empty()) {
            Err(verr(
                "必须至少指定 --field-id 或 --resource-ids；不允许无范围删除",
            ))
        } else if ids.as_ref().is_some_and(|i| i.is_empty()) {
            Err(verr("--resource-ids 必须包含至少一个附件 resourceId"))
        } else {
            if let Some(i) = &ids {
                a["resourceIds"] = json!(i);
            }
            Ok(a.clone())
        };
        self.write(
            WriteMeta::new("aitableAttachmentRemove").to(a),
            P,
            "remove_attachments",
            args,
        )
        .await
    }

    /// 上传本地文件并落到附件单元格（dws `aitable +attachment-put`）：读现有单元格（append 要求现有项都有
    /// fileToken）→ 逐个 `prepare_attachment_upload` + HTTP PUT（携带 uploadHeaders）→ 一次 `update_records`
    /// → 读回按 fileToken 或 文件名+大小 验证。
    pub async fn aitable_attachment_put(&self, o: AitableAttachmentPutOptions) -> ApiResult {
        const OP: &str = "prepare_attachment_upload";
        let cwd = self.options().cwd.clone();
        let mode = o.mode.clone().unwrap_or_else(|| "append".into());
        if mode != "append" && mode != "replace" {
            return fail(P, OP, verr("--mode 必须是 append 或 replace"));
        }
        let mut uploads = match open_attachment(&cwd, &o.file, o.mime_type.as_deref()) {
            Ok(u) => vec![u],
            Err(e) => return fail(P, OP, e),
        };
        if o.additional_files.len() > 9 {
            return fail(P, OP, verr("最多同次上传 10 个文件"));
        }
        for p in &o.additional_files {
            let u = match open_attachment(&cwd, p, o.mime_type.as_deref()) {
                Ok(u) => u,
                Err(e) => return fail(P, OP, e),
            };
            if uploads.iter().any(|x| x.name == u.name) {
                return fail(P, OP, verr("同批附件文件名必须不同，以便独立读回验证"));
            }
            uploads.push(u);
        }
        let (base, table, rec, field) = (
            o.base_id.as_str(),
            o.table_id.as_str(),
            o.record_id.as_str(),
            o.field_id.as_str(),
        );
        let existing = match read_cell(self, base, table, rec, field).await {
            Ok(e) => e,
            Err(e) => return fail(P, "query_records", e),
        };
        let mut desired: Vec<Value> = Vec::new();
        if mode == "append" {
            for (i, it) in existing.iter().enumerate() {
                let t = token_of(it);
                if t.is_empty() {
                    return fail(P, OP, verr(format!("现有附件[{i}]读回缺少 fileToken，覆盖式写接口无法安全 append；请用 --mode replace 或保留原数据后人工处理")).with_code("attachment_tokens_unavailable"));
                }
                desired.push(json!({ "fileToken": t }));
            }
        }
        let first = (uploads[0].name.clone(), uploads[0].size);
        let mut c = Composite::new("attachment_put");
        c.resolved = Some(obj(
            json!({ "baseId": base, "tableId": table, "recordId": rec, "fieldId": field,
            "fileName": first.0, "size": first.1, "mode": mode }),
        ));
        c.plan = vec![
            step(
                1,
                "prepare attachment upload",
                "prepare_attachment_upload",
                "planned",
                0,
                0,
            ),
            step(2, "PUT file bytes", "HTTP PUT", "planned", 0, 0),
            step(
                3,
                "write and verify attachment cell",
                "update_records",
                "planned",
                0,
                0,
            ),
        ];
        if self.options().dry_run {
            c.status = "planned".into();
            c.executed = false;
            return c.done();
        }
        for u in uploads.iter_mut() {
            let prep = match mutate(
                self,
                "aitableAttachmentPut",
                P,
                OP,
                json!({ "baseId": base, "fileName": u.name, "size": u.size, "mimeType": u.mime }),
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
            let token = find_string(&prep, &["fileToken"]);
            if url.is_empty() || token.is_empty() {
                c.status = "unknown".into();
                return c.error(
                    &rerr(
                        "invalid_upload_response",
                        "prepare_attachment_upload response is missing uploadUrl or fileToken",
                    ),
                    false,
                );
            }
            if let Err(e) = validate_upload_url(&url) {
                c.status = "unknown".into();
                return c.error(&e, false);
            }
            let headers = match upload_headers(&prep, &u.mime) {
                Ok(h) => h,
                Err(e) => {
                    c.status = "partial_success".into();
                    c.known_effects
                        .push(json!({ "tool": OP, "fileToken": token }));
                    return c.error(&e, false);
                }
            };
            match put_bytes(&url, &u.path, u.size, &headers).await {
                Err(e) => {
                    c.status = "partial_success".into();
                    c.known_effects
                        .push(json!({ "tool": OP, "fileToken": token }));
                    return c.error(
                        &DtError::network(format!("attachment HTTP PUT failed: {}", e.message)),
                        false,
                    );
                }
                Ok(s) if !(200..300).contains(&s) => {
                    c.status = "partial_success".into();
                    c.known_effects
                        .push(json!({ "tool": OP, "fileToken": token, "httpStatus": s }));
                    return c.error(
                        &DtError::api(format!("attachment HTTP PUT returned status {s}"))
                            .with_status(s),
                        false,
                    );
                }
                Ok(_) => {}
            }
            u.mime = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                .map(|(_, v)| v.clone())
                .unwrap_or_default();
            u.token = token.clone();
            desired.push(json!({ "fileToken": token }));
            c.known_effects.push(json!({ "tool": "HTTP PUT", "fileToken": token, "fileName": u.name, "size": u.size }));
        }
        let w = mutate(
            self,
            "aitableAttachmentPut",
            P,
            "update_records",
            json!({ "baseId": base, "tableId": table,
            "records": [{ "recordId": rec, "cells": { field: desired } }] }),
        )
        .await;
        let verify = async {
            let back = read_cell(self, base, table, rec, field).await?;
            for u in &uploads {
                if back.len() != desired.len() {
                    return Err(rerr(
                        "record_readback_mismatch",
                        format!(
                            "attachment read-back count is {}, want {}",
                            back.len(),
                            desired.len()
                        ),
                    ));
                }
                let hit = back.iter().any(|it| {
                    token_of(it) == u.token
                        || (name_of(it) == u.name
                            && it.get("size").and_then(int64) == Some(u.size as i64))
                });
                if !hit {
                    return Err(rerr(
                        "record_readback_mismatch",
                        format!(
                            "attachment read-back does not identify uploaded token or file {}/{}",
                            u.name, u.size
                        ),
                    ));
                }
            }
            Ok::<Vec<Obj>, DtError>(back)
        }
        .await;
        let back = match verify {
            Ok(b) => b,
            Err(ve) => {
                c.status = "partial_success".into();
                c.known_effects
                    .push(json!({ "tool": "update_records", "recordId": rec, "fieldId": field }));
                if let Err(e) = &w {
                    c.warnings.push(format!("record write response error: {e}"));
                }
                return c.error(&ve, false);
            }
        };
        c.completed_count = uploads.len();
        c.verification = Some(obj(
            json!({ "status": "verified", "attachmentCount": back.len(), "fileName": first.0, "size": first.1 }),
        ));
        let mut r = obj(
            json!({ "fileToken": uploads[0].token, "fileName": first.0, "size": first.1,
            "mimeType": uploads[0].mime, "attachmentCount": back.len() }),
        );
        if uploads.len() > 1 {
            r.insert(
                "files".into(),
                json!(uploads
                    .iter()
                    .map(|u| json!({ "fileToken": u.token, "fileName": u.name, "size": u.size }))
                    .collect::<Vec<_>>()),
            );
        }
        c.result = Some(r);
        if w.is_err() {
            c.status = "recovered".into();
            c.warnings.push("record write response was an error, but the attachment cell was proven by read-back".into());
        }
        c.done()
    }

    /// 清空附件字段或按文件名 / resourceId 删除并读回（dws `aitable +attachment-remove`）：优先
    /// `remove_attachments`（按 resourceId）；目标缺 resourceId 时仅在剩余项都有 fileToken 时走 `update_records`
    /// 替换路径；读回验证目标已移除、其余附件身份保留。
    pub async fn aitable_attachment_remove_verified(
        &self,
        o: AitableAttachmentRemoveOptions,
    ) -> ApiResult {
        const T: &str = "remove_attachments";
        let name = o.remove_name.clone().unwrap_or_default().trim().to_string();
        let mut selectors = (!name.is_empty()) as u8 + o.clear_all as u8;
        let mut requested: Vec<String> = Vec::new();
        if let Some(ids) = &o.resource_ids {
            selectors += 1;
            requested = match parse_record_ids(ids) {
                Ok(i) => i,
                Err(e) => return fail(P, T, e),
            };
        }
        if selectors != 1 {
            return fail(
                P,
                T,
                verr("--remove-name、--clear-all、--resource-ids 必须且只能提供一种"),
            );
        }
        let (base, table, rec, field) = (
            o.base_id.as_str(),
            o.table_id.as_str(),
            o.record_id.as_str(),
            o.field_id.as_str(),
        );
        let existing = match read_cell(self, base, table, rec, field).await {
            Ok(e) => e,
            Err(e) => return fail(P, "query_records", e),
        };
        let plan = if requested.is_empty() {
            plan_by_name(&existing, &name, o.clear_all)
        } else {
            plan_by_ids(&existing, &requested)
        };
        let plan = match plan {
            Ok(p) => p,
            Err(e) => return fail(P, T, e),
        };
        let mut c = Composite::new("attachment_remove");
        c.requested_count = plan.removed;
        c.resolved = Some(obj(
            json!({ "baseId": base, "tableId": table, "recordId": rec, "fieldId": field,
            "removeName": name, "clearAll": o.clear_all }),
        ));
        if plan.removed == 0 {
            c.status = "unchanged".into();
            c.executed = false;
            c.verification = Some(obj(
                json!({ "status": "verified", "attachmentCount": existing.len(), "removedCount": 0 }),
            ));
            return c.done();
        }
        let args = if plan.tool == "remove_attachments" {
            let mut a =
                json!({ "baseId": base, "tableId": table, "recordId": rec, "fieldId": field });
            if !o.clear_all {
                a["resourceIds"] = json!(plan.resource_ids);
            }
            a
        } else {
            json!({ "baseId": base, "tableId": table, "records": [{ "recordId": rec, "cells": { field: plan.replacement } }] })
        };
        c.plan = vec![step(
            1,
            "remove selected attachments",
            plan.tool,
            "planned",
            0,
            plan.removed,
        )];
        if self.options().dry_run {
            c.status = "planned".into();
            c.executed = false;
            return c.done();
        }
        let w = mutate(self, "aitableAttachmentRemove", P, plan.tool, args).await;
        if let Err(e) = &w {
            if input_rejection(e) {
                c.status = "failed".into();
                return c.error(e, false);
            }
        }
        let back = read_cell(self, base, table, rec, field)
            .await
            .and_then(|b| verify_removal(&b, &plan, &name).map(|_| b));
        let back = match back {
            Ok(b) => b,
            Err(ve) => {
                c.status = "unknown".into();
                if let Err(e) = &w {
                    c.warnings.push(format!("record write response error: {e}"));
                }
                return c.error(&ve, true);
            }
        };
        c.completed_count = plan.removed;
        c.verification = Some(obj(
            json!({ "status": "verified", "removedCount": plan.removed, "attachmentCount": back.len() }),
        ));
        c.result = Some(obj(
            json!({ "removedCount": plan.removed, "attachmentCount": back.len() }),
        ));
        if w.is_err() {
            c.status = "recovered".into();
            c.warnings.push(
                "record write response was an error, but removal was proven by read-back".into(),
            );
        }
        c.done()
    }

    /// 按单元格中的准确 resourceId 下载附件（dws `aitable +record-download-attachment`）：重新读取该附件的
    /// 签名地址，下载到工作目录内（不覆盖），校验字节数并返回 SHA256。
    pub async fn aitable_record_download_attachment(
        &self,
        base_id: &str,
        table_id: &str,
        record_id: &str,
        field_id: &str,
        resource_id: &str,
        output: &str,
    ) -> ApiResult {
        const T: &str = "query_records";
        let r: DtResult<Value> = async {
            let cwd = self.options().cwd.clone();
            files::validate_output(output)?;
            let items = read_cell(self, base_id, table_id, record_id, field_id).await?;
            let mut sel: Option<&Obj> = None;
            for it in &items {
                if resource_of(it) == resource_id {
                    if sel.is_some() {
                        return Err(rerr("attachment_identity_ambiguous", "attachment resourceId is ambiguous"));
                    }
                    sel = Some(it);
                }
            }
            let it = sel.ok_or_else(|| rerr("attachment_not_found", "attachment resourceId is absent from the selected cell"))?;
            let size = it
                .get("size")
                .and_then(int64)
                .filter(|s| *s >= 0)
                .ok_or_else(|| rerr("invalid_attachment", "attachment lacks valid byte size"))?;
            let url = string_value(it, &["url"]);
            let parsed = url::Url::parse(&url).ok().filter(|u| u.scheme() == "https" || (u.scheme() == "http" && loopback(u)));
            if parsed.is_none() {
                return Err(rerr("invalid_attachment", "attachment lacks a usable HTTPS download URL"));
            }
            if self.options().dry_run {
                return Ok(json!({ "executed": false, "resourceId": resource_id, "sizeBytes": size }));
            }
            let dest = files::resolve_output_path(&cwd, output, &url, false, &name_of(it))?;
            let info = files::DownloadInfo { url: url.clone(), headers: vec![], preferred_name: name_of(it) };
            let n = files::download_atomically(&info, &dest, false).await?;
            if n != size as u64 {
                let _ = std::fs::remove_file(&dest);
                return Err(rerr("attachment_size_mismatch", format!("downloaded {n} bytes, attachment declares {size}")));
            }
            let bytes = std::fs::read(&dest).map_err(|e| DtError::api(format!("读取下载文件失败: {e}")))?;
            Ok(json!({ "resourceId": resource_id, "output": files::rel_path(&cwd, &dest), "sizeBytes": n,
                "sha256": hex::encode(Sha256::digest(&bytes)) }))
        }
        .await;
        match r {
            Ok(v) => ok(P, T, v),
            Err(e) => fail(P, T, e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn o(v: Value) -> Obj {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn removal_plans() {
        let ex = vec![
            o(json!({"name":"a.txt","resourceId":"r1"})),
            o(json!({"name":"b.txt","resourceId":"r2","fileToken":"t2"})),
        ];
        let p = plan_by_name(&ex, "a.txt", false).unwrap();
        assert_eq!(p.tool, "remove_attachments");
        assert_eq!(p.resource_ids, vec!["r1"]);
        let ex2 = vec![
            o(json!({"name":"a.txt"})),
            o(json!({"name":"b.txt","fileToken":"t2"})),
        ];
        let p = plan_by_name(&ex2, "a.txt", false).unwrap();
        assert_eq!(p.tool, "update_records");
        assert!(plan_by_ids(&ex, &["zz".into()]).is_err());
    }

    #[test]
    fn headers_and_urls() {
        let h = upload_headers(
            &json!({"data":{"uploadHeaders":{"Content-Type":"image/png","X-Sig":"s"}}}),
            "x/y",
        )
        .unwrap();
        assert!(h.contains(&("Content-Type".into(), "image/png".into())));
        assert_eq!(h.len(), 2);
        assert!(validate_upload_url("http://example.com/x").is_err());
        assert!(validate_upload_url("http://127.0.0.1:8080/x").is_ok());
    }
}
