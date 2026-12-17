//! 导出 / 导入、正文媒体（列表 / 插入 / 上传 / 下载 / 预览）、封面（设置 / 下载）、覆盖下载。
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

use super::*;
use crate::bot::{ApiResult, DingTalkBot};
use crate::dingtalk::{files, DtError, DtResult};
use crate::products::oa::common::verr;

/// 导入文件上限 20MB；封面图片上限 20MiB。
const IMPORT_MAX_BYTES: u64 = 20 * 1024 * 1024;
const COVER_MAX_BYTES: u64 = 20 << 20;
/// 内联图片上限 20MB（超过按附件插入）。
const INLINE_IMAGE_MAX: u64 = 20 * 1024 * 1024;

/* ------------------------------------------------------------------ */
/* 选项                                                                */
/* ------------------------------------------------------------------ */

/// `doc_export` 选项（`doc +export`）。
#[derive(Debug, Clone, Default)]
pub struct DocExportOptions {
    /// 文档 ID 或 URL（必填）
    pub node: String,
    /// 导出格式：docx（默认）/ markdown / pdf
    pub export_format: Option<String>,
    /// 工作目录内相对路径（文件或目录，默认 `.`）；默认不覆盖
    pub output: Option<String>,
    /// 最大轮询次数（默认 30）
    pub max_polls: Option<i64>,
}

/// `doc_import` 选项（`doc +import`）。
#[derive(Debug, Clone, Default)]
pub struct DocImportOptions {
    /// 工作目录内已存在文件的相对路径（必填）
    pub file: String,
    /// 目标文件夹 ID；与 workspace 互斥；都省略时解析当前组织唯一 orgSpace 根目录
    pub folder: Option<String>,
    /// 目标知识库 ID；与 folder 互斥
    pub workspace: Option<String>,
    /// 导入后名称（默认文件名去扩展名）
    pub name: Option<String>,
}

/// 媒体插入位置（`doc +media-insert` 的 index / where / ref-block）。
#[derive(Debug, Clone, Default)]
pub struct MediaPosition {
    /// 顶层插入索引
    pub index: Option<i64>,
    /// 相对参考块的位置：before / after
    pub where_: Option<String>,
    /// 参考 block ID
    pub ref_block: Option<String>,
}

/// `doc_media_insert` 选项（`doc +media-insert`）。
#[derive(Debug, Clone, Default)]
pub struct DocMediaInsertOptions {
    /// 文档 ID 或 URL（必填）
    pub node: String,
    /// 工作目录内已存在的相对文件路径（必填）
    pub file: String,
    /// 显示名称（无扩展名时补文件扩展名）
    pub name: Option<String>,
    /// MIME 类型（默认按扩展名推断）
    pub mime_type: Option<String>,
    /// 附件展示方式：preview / summary（仅附件；图片拒绝）
    pub file_view: Option<String>,
    /// 插入位置
    pub position: MediaPosition,
}

/// `doc_media_upload` 选项（`doc +media-upload`）。
#[derive(Debug, Clone, Default)]
pub struct DocMediaUploadOptions {
    /// 资源所属文档 ID 或 URL（必填）
    pub node: String,
    /// 工作目录内的相对文件路径（必填）
    pub file: String,
    /// 资源文件名
    pub name: Option<String>,
    /// MIME 类型
    pub mime_type: Option<String>,
}

/// `doc_download_overwrite` 选项（`doc +download-overwrite`）。
#[derive(Debug, Clone, Default)]
pub struct DocDownloadOverwriteOptions {
    /// 文档 ID 或 URL（必填）
    pub node: String,
    /// media（默认，正文媒体，需 resource_id）/ cover（当前封面，不能给 resource_id）
    pub source: Option<String>,
    /// 正文媒体 resourceId（UUID）
    pub resource_id: Option<String>,
    /// 工作目录内相对路径（必填）；允许原子覆盖普通文件
    pub output: String,
}

/// `doc_resource_update` 选项（`doc +resource-update`）。`image` 与 `file` 必须且只能提供一个。
#[derive(Debug, Clone, Default)]
pub struct DocResourceUpdateOptions {
    /// 文档 ID 或 URL（必填）
    pub node: String,
    /// HTTPS 封面图片 URL（服务端转存）
    pub image: Option<String>,
    /// 工作目录内封面图片的相对路径（先上传）
    pub file: Option<String>,
    /// 封面竖直位置 0～1（0 顶部、1 底部）；不传不发送
    pub position: Option<f64>,
}

use crate::products::common::sha256_file;

/// dws `extractNodeIDFromDocURL`：URL 路径最后一段。
fn node_from_doc_url(raw: &str) -> String {
    url::Url::parse(raw)
        .ok()
        .and_then(|u| {
            u.path()
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_default()
}

/// dws `canonicalImportTargetID`：URL 形态的目标取 query / 路径里的 ID。
fn canonical_target_id(raw: &str) -> String {
    let raw = raw.trim();
    let Ok(u) = url::Url::parse(raw) else {
        return raw.to_string();
    };
    if u.host_str().is_none() {
        return raw.to_string();
    }
    for k in ["workspaceId", "spaceId", "folderId", "nodeId"] {
        if let Some((_, v)) = u
            .query_pairs()
            .find(|(q, v)| q == k && !v.trim().is_empty())
        {
            return v.trim().to_string();
        }
    }
    let segs: Vec<&str> = u.path().trim_matches('/').split('/').collect();
    for (i, s) in segs.iter().enumerate() {
        if i + 1 < segs.len()
            && matches!(*s, "nodes" | "spaces" | "folders")
            && !segs[i + 1].trim().is_empty()
        {
            return segs[i + 1].trim().to_string();
        }
    }
    raw.to_string()
}

/// 本地待导入文件。
struct ImportFile {
    path: PathBuf,
    rel: String,
    name: String,
    ext: String,
    size: u64,
    folder: String,
    workspace: String,
    source: String,
}

fn target_summary(f: &ImportFile) -> Value {
    let mut s = json!({ "source": f.source });
    if !f.folder.is_empty() {
        s["folderId"] = json!(canonical_target_id(&f.folder));
    }
    if !f.workspace.is_empty() {
        s["workspaceId"] = json!(canonical_target_id(&f.workspace));
    }
    s
}

fn add_target_receipt(r: &mut Value, f: &ImportFile, deferred: &str) {
    if !f.folder.is_empty() {
        r["targetFolderId"] = json!(f.folder);
    }
    if !f.workspace.is_empty() {
        r["workspaceId"] = json!(f.workspace);
    }
    if !f.source.is_empty() {
        r["targetSource"] = json!(f.source);
    } else if !deferred.is_empty() {
        r["targetSource"] = json!(deferred);
        r["targetResolution"] = json!("deferred");
    }
}

const IMPORT_FORMATS: [&str; 8] = ["docx", "doc", "xlsx", "xls", "md", "txt", "xmind", "mark"];

fn import_target_error(msg: &str) -> Fail {
    fail_with(
        verr(msg).with_code("import_target_unresolved"),
        json!({ "actions": ["显式提供 folder（目标文件夹ID）或 workspace（目标知识库ID）后重新执行"] }),
    )
}

/// dws `parseDefaultDocImportTarget`：当前组织必须恰好一个 orgSpace 且有 rootFolderId。
#[allow(clippy::result_large_err)]
fn parse_default_import_target(v: &Value) -> R<String> {
    let more_err =
        "当前组织空间列表仍有下一页，无法证明默认导入位置唯一；请显式提供 --folder 或 --workspace";
    let check = |m: &Value| -> R<()> {
        match m.get("nextToken") {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) if s.trim().is_empty() => {}
            _ => return Err(import_target_error(more_err)),
        }
        match m.get("hasMore") {
            None | Some(Value::Null) | Some(Value::Bool(false)) => {}
            _ => return Err(import_target_error(more_err)),
        }
        Ok(())
    };
    check(v)?;
    let p = v.get("result").filter(|x| x.is_object()).unwrap_or(v);
    check(p)?;
    let items = p.get("items").and_then(Value::as_array).ok_or_else(|| {
        import_target_error(
            "当前组织空间响应缺少 items，无法确定默认导入位置；请显式提供 --folder 或 --workspace",
        )
    })?;
    if items.len() != 1 {
        return Err(import_target_error(&format!(
            "当前组织返回 {} 个 orgSpace，无法唯一确定默认导入位置；请显式提供 --folder 或 --workspace",
            items.len()
        )));
    }
    let item = items[0].as_object().ok_or_else(|| {
        import_target_error(
            "当前组织唯一 orgSpace 的返回结构无效；请显式提供 --folder 或 --workspace",
        )
    })?;
    if let Some(t) = item.get("spaceType").and_then(Value::as_str) {
        if !t.is_empty() && t != "orgSpace" {
            return Err(import_target_error(&format!(
                "默认空间类型为 {t:?}，不是 orgSpace；请显式提供 --folder 或 --workspace"
            )));
        }
    }
    let root = item
        .get("rootFolderId")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if root.is_empty() {
        return Err(import_target_error(
            "当前组织唯一 orgSpace 未返回 rootFolderId；请显式提供 --folder 或 --workspace",
        ));
    }
    Ok(root.to_string())
}

impl DingTalkBot {
    /// 提交导出任务（dws `doc +export-submit`，`submit_export_job`），返回 jobId。只能用 [`Self::doc_export_get`] 恢复。
    pub async fn doc_export_submit(&self, node: &str, export_format: Option<&str>) -> ApiResult {
        let r = async {
            let node = req(node, "node")?;
            let format = export_format_of(export_format)?;
            let args = json!({ "nodeId": node, "exportFormat": format });
            if self.options().dry_run {
                return Err(dry(self, "提交文档导出", "submit_export_job",
                    json!({ "dry_run": true, "executed": false, "tool": "submit_export_job", "arguments": args })));
            }
            let to = json!({ "nodeId": node });
            let result = self
                .doc_wcall("提交文档导出", &to, P, "submit_export_job", args)
                .await
                .map_err(|e| unknown_write("doc.export_submit", "submit_export_job", &node, e))?;
            Ok(envelope(
                "doc.export_submit",
                json!({ "nodeId": node, "result": result }),
                vec![step("submit_export_job", "success")],
            ))
        }
        .await;
        finish(P, "submit_export_job", r)
    }

    /// 按 jobId 查询导出任务（dws `doc +export-get`，`query_export_job`）；给 `output` 且已完成时安全下载到工作目录。只读。
    pub async fn doc_export_get(&self, job_id: &str, output: Option<&str>) -> ApiResult {
        let r = async {
            let job = req(job_id, "job-id")?;
            let output = output.map(str::trim).unwrap_or_default().to_string();
            if !output.is_empty() {
                files::validate_output(&output)?;
            }
            let q = self
                .doc_rcall(P, "query_export_job", json!({ "jobId": job }))
                .await
                .map_err(|e| export_recovery("doc_export_query_failed", "query", "查询导出任务失败；保留 jobId 后停止", &job, Some(&e)))?;
            let mut status = nested_string(&q, &["status"]).to_uppercase();
            if status.is_empty() {
                status = "UNKNOWN".into();
            }
            if status == "FAILED" || status == "CANCELLED" {
                return Err(export_recovery(
                    "doc_export_job_failed",
                    "query",
                    &format!("导出任务状态为 {status}: {}", nested_string(&q, &["message"])),
                    &job,
                    None,
                ));
            }
            if output.is_empty() || status != "SUCCESS" {
                return Ok(json!({ "contractVersion": "doc.operation.v1", "ok": true, "status": status.to_lowercase(),
                                  "complete": status == "SUCCESS", "operation": "doc.export_get",
                                  "data": { "jobId": job, "result": q } }));
            }
            let url = nested_string(&q, &["downloadUrl", "resourceUrl"]);
            if url.is_empty() {
                return Err(export_recovery("doc_export_missing_download_url", "download", "导出任务已完成但响应缺少下载地址", &job, None));
            }
            let (rel, n, _) = self
                .doc_download(&json!({ "downloadUrl": url, "fileName": "document" }), &self.options().cwd, &output, false)
                .await
                .map_err(|e| export_recovery("doc_export_download_failed", "download",
                    &format!("导出任务已完成但安全下载失败（output={output}）"), &job, Some(&e)))?;
            Ok(envelope(
                "doc.export_get",
                json!({ "jobId": job, "localPath": rel, "sizeBytes": n, "verified": n > 0 }),
                vec![step("query", "success"), step("download", "success")],
            ))
        }
        .await;
        finish(P, "query_export_job", r)
    }

    /// 提交、轮询并安全下载导出文件（dws `doc +export`）。
    ///
    /// `submit_export_job` → 轮询 `query_export_job`（INIT/PROCESSING 继续，间隔 min(n,5) 秒）→ 下载到 `output`（no-clobber）。
    /// 失败时 `data.jobId` 可交给 [`Self::doc_export_get`] 恢复。
    pub async fn doc_export(&self, o: DocExportOptions) -> ApiResult {
        let r = async {
            let node = req(&o.node, "node")?;
            let format = export_format_of(o.export_format.as_deref())?;
            let output = opt(&o.output);
            let output = if output.is_empty() { ".".to_string() } else { output };
            files::validate_output(&output)?;
            if self.options().dry_run {
                return Err(dry(self, "导出文档", "submit_export_job", envelope("doc.export",
                    json!({ "nodeId": node, "exportFormat": format, "output": output, "executed": false,
                            "steps": ["submit_export_job", "query_export_job", "safe_atomic_download"] }), vec![])));
            }
            let to = json!({ "nodeId": node });
            let submit = self
                .doc_wcall("提交文档导出", &to, P, "submit_export_job", json!({ "nodeId": node, "exportFormat": format }))
                .await
                .map_err(|e| unknown_write("doc.export", "submit_export_job", &node, e))?;
            let job = nested_string(&submit, &["jobId", "jobID"]);
            if job.is_empty() {
                return Err(export_recovery("doc_export_missing_job_id", "submit", "导出任务已提交但响应缺少 jobId；禁止重新提交", "", None));
            }
            let max = o.max_polls.filter(|m| *m > 0).unwrap_or(30);
            let mut q = Value::Null;
            for attempt in 1..=max {
                q = self
                    .doc_rcall(P, "query_export_job", json!({ "jobId": job }))
                    .await
                    .map_err(|e| export_recovery("doc_export_poll_failed", "poll", "导出任务轮询失败；请使用现有 jobId 恢复查询，不要重新提交", &job, Some(&e)))?;
                let status = nested_string(&q, &["status"]).to_uppercase();
                if status == "SUCCESS" {
                    break;
                }
                if status != "INIT" && status != "PROCESSING" {
                    return Err(export_recovery("doc_export_job_failed", "poll",
                        &format!("导出任务失败 (status={status}): {}", nested_string(&q, &["message"])), &job, None));
                }
                if attempt == max {
                    return Err(export_recovery("doc_export_poll_timeout", "poll", "导出任务仍在处理中；请使用现有 jobId 恢复查询，不要重新提交", &job, None));
                }
                tokio::time::sleep(Duration::from_secs(attempt.min(5) as u64)).await;
            }
            let url = nested_string(&q, &["downloadUrl", "resourceUrl"]);
            if url.is_empty() {
                return Err(export_recovery("doc_export_missing_download_url", "download", "导出任务已完成但响应缺少下载地址；请使用现有 jobId 重新查询", &job, None));
            }
            let ext = match format.as_str() {
                "markdown" => ".md",
                "pdf" => ".pdf",
                _ => ".docx",
            };
            let (rel, n, _) = self
                .doc_download(&json!({ "downloadUrl": url, "fileName": format!("document{ext}") }), &self.options().cwd, &output, false)
                .await
                .map_err(|e| export_recovery("doc_export_download_failed", "download",
                    &format!("导出任务已完成但安全下载失败（output={output}）"), &job, Some(&e)))?;
            Ok(envelope(
                "doc.export",
                json!({ "jobId": job, "localPath": rel, "sizeBytes": n }),
                vec![step("submit", "success"), step("poll", "success"), step("download", "success")],
            ))
        }
        .await;
        finish(P, "submit_export_job", r)
    }

    /// 上传本地文件并等待转换成在线文档（dws `doc +import`）。
    ///
    /// docx/doc/xlsx/xls/md/txt/xmind/mark：`create_import_session` → PUT uploadUrl → `confirm_import` → 轮询
    /// `query_import_task` → `get_document_info` 校验落点。其他格式按原文件上传（`get_file_upload_info` → PUT →
    /// `commit_uploaded_file`，结果带 `fallback=upload, converted=false`）。都没给目标时先用 `drive/list_spaces`
    /// 解析唯一 orgSpace 根目录。写操作。
    pub async fn doc_import(&self, o: DocImportOptions) -> ApiResult {
        let r = self.doc_import_impl(o).await;
        finish(P, "create_import_session", r)
    }

    async fn doc_import_impl(&self, o: DocImportOptions) -> R<Value> {
        let abs = self.doc_input_file(&o.file, "file")?;
        let md = std::fs::metadata(&abs)
            .map_err(|e| verr(format!("cannot read file {}: {e}", o.file)))?;
        if md.is_dir() {
            return Err(verr(format!("{} is a directory, not a file", o.file)).into());
        }
        if md.len() > IMPORT_MAX_BYTES {
            return Err(verr(format!("file size {} bytes exceeds 20MB limit", md.len())).into());
        }
        if md.len() == 0 {
            return Err(verr(format!("file is empty: {}", o.file)).into());
        }
        let file_name = abs
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let ext = Path::new(&file_name)
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let mut name = opt(&o.name);
        if name.is_empty() {
            name = Path::new(&file_name)
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
        }
        let (folder, workspace) = (opt(&o.folder), opt(&o.workspace));
        if !folder.is_empty() && !workspace.is_empty() {
            return Err(import_target_error(
                "--folder 与 --workspace 不能同时提供；请选择一个明确的导入目标",
            ));
        }
        let source = if !folder.is_empty() {
            "explicit_folder"
        } else if !workspace.is_empty() {
            "explicit_workspace"
        } else {
            ""
        };
        let mut f = ImportFile {
            path: abs,
            rel: o.file.trim().to_string(),
            name,
            ext: ext.clone(),
            size: md.len(),
            folder,
            workspace,
            source: source.into(),
        };
        let fallback = !IMPORT_FORMATS.contains(&ext.as_str());
        if self.options().dry_run {
            let mut r = if fallback {
                let mut upload_name = f.name.clone();
                if Path::new(&upload_name).extension().is_none() && !f.ext.is_empty() {
                    upload_name = format!("{upload_name}.{}", f.ext);
                }
                json!({ "dry_run": true, "executed": false, "preview_kind": "plan", "operation": "上传文件到钉钉文档",
                        "requested_operation": "导入本地文件为在线文档", "fallback": "upload", "converted": false,
                        "file": f.rel, "name": upload_name, "format": f.ext, "size": f.size })
            } else {
                json!({ "dry_run": true, "executed": false, "preview_kind": "plan", "operation": "导入本地文件为在线文档",
                        "file": f.rel, "name": f.name, "format": f.ext, "size": f.size })
            };
            add_target_receipt(&mut r, &f, "default_org_root");
            return Err(dry(self, "导入文档", "create_import_session", r));
        }
        if f.folder.is_empty() && f.workspace.is_empty() {
            let spaces = self
                .doc_rcall("drive", "list_spaces", json!({ "spaceType": "orgSpace" }))
                .await
                .map_err(|e| {
                    let mut x = import_target_error(
                        "无法读取当前组织的默认文档根目录；请显式提供 --folder 或 --workspace",
                    );
                    if let Some(d) = x.details.as_mut() {
                        d["cause"] = json!(e.message);
                    }
                    x
                })?;
            f.folder = parse_default_import_target(&spaces)?;
            f.source = "default_org_root".into();
        }
        if fallback {
            return self.doc_import_upload_fallback(&f).await;
        }
        let mut session_args = json!({ "fileName": f.name, "suffix": f.ext, "fileSize": f.size });
        put_str_v(&mut session_args, "targetFolderId", &f.folder);
        put_str_v(&mut session_args, "workspaceId", &f.workspace);
        let to = json!({ "file": f.rel });
        let session = self
            .doc_wcall(
                "创建导入会话",
                &to,
                P,
                "create_import_session",
                session_args,
            )
            .await
            .map_err(|e| DtError::api(format!("创建导入会话失败: {}", e.message)))?;
        let session_id = session
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let upload_url = session
            .get("uploadUrl")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if session_id.is_empty() || upload_url.is_empty() {
            return Err(fail_with(
                DtError::api("创建导入会话成功但缺少 sessionId 或 uploadUrl"),
                json!({ "session": session }),
            ));
        }
        let lf = files::local_file_meta(&f.path)?;
        let info = files::UploadInfo {
            resource_url: upload_url,
            upload_key: String::new(),
            headers: vec![],
        };
        files::put_file(
            &info,
            &lf,
            files::FILE_PUT_TIMEOUT.max(self.options().timeout),
        )
        .await
        .map_err(|e| {
            DtError::api(format!(
                "文件上传失败 (sessionId={session_id}): {}",
                e.message
            ))
        })?;
        let confirm = self
            .doc_wcall(
                "确认导入",
                &to,
                P,
                "confirm_import",
                json!({ "sessionId": session_id }),
            )
            .await
            .map_err(|e| {
                DtError::api(format!(
                    "确认导入失败 (sessionId={session_id}): {}",
                    e.message
                ))
            })?;
        let task = confirm
            .get("taskId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if task.is_empty() {
            return Err(fail_with(
                DtError::api("确认导入成功但未返回 taskId"),
                json!({ "confirm": confirm }),
            ));
        }
        let recovery = |f: &ImportFile| {
            let mut s = format!("doc_import_get(task_id={task}");
            if !f.folder.is_empty() {
                s.push_str(&format!(", folder={}", f.folder));
            }
            if !f.workspace.is_empty() {
                s.push_str(&format!(", workspace={}", f.workspace));
            }
            s + ")"
        };
        let mut result = Value::Null;
        let mut done = false;
        for attempt in 1..=30 {
            let wait = match attempt {
                1..=5 => 2,
                6..=10 => 5,
                11..=20 => 10,
                _ => 15,
            };
            tokio::time::sleep(Duration::from_secs(wait)).await;
            result = self
                .doc_rcall(P, "query_import_task", json!({ "taskId": task }))
                .await
                .map_err(|e| fail_with(
                    DtError::api(format!("查询导入任务失败 (taskId={task}): {}；任务已经提交，可使用 {} 继续查询", e.message, recovery(&f))),
                    json!({ "taskId": task }),
                ))?;
            match result
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_lowercase()
                .as_str()
            {
                "completed" => {
                    done = true;
                    break;
                }
                "processing" => continue,
                "failed" => {
                    let m = result
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    return Err(fail_with(
                        DtError::api(if m.is_empty() {
                            format!("导入任务失败 (taskId={task})")
                        } else {
                            format!("导入任务失败 (taskId={task}): {m}")
                        }),
                        json!({ "taskId": task, "result": result }),
                    ));
                }
                _ => {}
            }
        }
        if !done {
            return Err(fail_with(
                DtError::api(format!(
                    "导入任务 {task} 轮询 30 次仍未完成，请稍后使用 {} 手动查询",
                    recovery(&f)
                )),
                json!({ "taskId": task, "timed_out": true }),
            ));
        }
        let doc_url = result
            .get("documentUrl")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let node = node_from_doc_url(&doc_url);
        if node.is_empty() {
            return Err(placement_error(
                &f,
                &task,
                "",
                None,
                "导入结果缺少可解析的 documentUrl",
            ));
        }
        let verification = self.doc_verify_placement(&f, &task, &node).await?;
        let mut out = json!({
            "success": true, "taskId": task, "documentUrl": doc_url,
            "documentName": result.get("documentName").cloned().unwrap_or(json!("")),
            "documentType": result.get("documentType").cloned().unwrap_or(json!("")),
        });
        add_target_receipt(&mut out, &f, "");
        out["nodeId"] = json!(node);
        out["verified"] = json!(true);
        out["target"] = target_summary(&f);
        out["verification"] = verification;
        Ok(out)
    }

    /// dws `runImportUploadFallback`：白名单外格式按原文件上传到文档空间。
    async fn doc_import_upload_fallback(&self, f: &ImportFile) -> R<Value> {
        let mut upload_name = f.name.clone();
        if Path::new(&upload_name).extension().is_none() && !f.ext.is_empty() {
            upload_name = format!("{upload_name}.{}", f.ext);
        }
        let mut info_args = json!({ "fileSize": f.size, "name": upload_name });
        put_str_v(&mut info_args, "workspaceId", &f.workspace);
        put_str_v(&mut info_args, "folderId", &f.folder);
        let to = json!({ "file": f.rel });
        let info = self
            .doc_wcall(
                "获取文件上传凭证",
                &to,
                P,
                "get_file_upload_info",
                info_args,
            )
            .await?;
        let up = files::parse_upload_info(&info)?;
        let lf = files::local_file_meta(&f.path)?;
        files::put_file(
            &up,
            &lf,
            files::FILE_PUT_TIMEOUT.max(self.options().timeout),
        )
        .await?;
        let mut commit_args =
            json!({ "uploadKey": up.upload_key, "name": upload_name, "fileSize": f.size });
        put_str_v(&mut commit_args, "folderId", &f.folder);
        put_str_v(&mut commit_args, "workspaceId", &f.workspace);
        let commit = self
            .doc_wcall("提交上传文件", &to, P, "commit_uploaded_file", commit_args)
            .await?;
        let payload = commit
            .get("result")
            .filter(|x| x.is_object())
            .unwrap_or(&commit);
        let dentry = ["dentryUuid", "dentryId", "nodeId", "fileId", "id"]
            .iter()
            .find_map(|k| payload.get(*k).and_then(Value::as_str).filter(|s| !s.trim().is_empty()))
            .map(str::to_string)
            .ok_or_else(|| DtError::api(format!(
                "上传入库响应缺少文件标识（dentryUuid/dentryId/nodeId/fileId/id 均为空），无法确认文件已入库；原始响应: {commit}"
            )))?;
        let verification = self.doc_verify_placement(f, "", &dentry).await?;
        let mut out = json!({
            "success": true, "operation": "上传文件到钉钉文档", "requested_operation": "导入本地文件为在线文档",
            "fallback": "upload", "converted": false, "name": upload_name, "format": f.ext,
            "dentry_id": dentry, "result": commit,
        });
        add_target_receipt(&mut out, f, "");
        out["verified"] = json!(true);
        out["target"] = target_summary(f);
        out["verification"] = verification;
        Ok(out)
    }

    /// dws `verifyImportedNodePlacement`：`get_document_info` 回读，nodeId / folderId / workspaceId 必须与目标一致。
    async fn doc_verify_placement(&self, f: &ImportFile, task: &str, node: &str) -> R<Value> {
        let info = self
            .doc_rcall(P, "get_document_info", json!({ "nodeId": node }))
            .await
            .map_err(|e| placement_error(f, task, node, None, &e.message))?;
        let info = find_document_info(&info).unwrap_or(info);
        let s =
            |k: &[&str]| nested_string(&json!(info.as_object().cloned().unwrap_or_default()), k);
        let observed = s(&["nodeId", "fileId", "dentryUuid", "id"]);
        if !observed.is_empty() && observed != node {
            return Err(placement_error(
                f,
                task,
                node,
                Some(&info),
                &format!("回读 nodeId={observed}，与导入结果 nodeId={node} 不一致"),
            ));
        }
        if !f.folder.is_empty() {
            let (exp, obs) = (canonical_target_id(&f.folder), s(&["folderId"]));
            if obs.is_empty() || obs != exp {
                return Err(placement_error(
                    f,
                    task,
                    node,
                    Some(&info),
                    &format!("目标文件夹验证失败：expected={exp} observed={obs}"),
                ));
            }
        }
        if !f.workspace.is_empty() {
            let (exp, obs) = (canonical_target_id(&f.workspace), s(&["workspaceId"]));
            if obs.is_empty() || obs != exp {
                return Err(placement_error(
                    f,
                    task,
                    node,
                    Some(&info),
                    &format!("目标知识库验证失败：expected={exp} observed={obs}"),
                ));
            }
        }
        Ok(compact_info(&info, node))
    }

    /// 按 taskId 查询导入任务（dws `doc import get`，`query_import_task`）。
    ///
    /// completed 时从 documentUrl 解析 nodeId；给了 folder / workspace 时再 `get_document_info` 校验落点。
    /// 状态为失败时 `ok=false`，`data` 带原始结果。只读。
    pub async fn doc_import_get(
        &self,
        task_id: &str,
        folder: Option<&str>,
        workspace: Option<&str>,
    ) -> ApiResult {
        let r = async {
            let task = req(task_id, "task-id")?;
            let (folder, workspace) = (
                folder.unwrap_or_default().trim().to_string(),
                workspace.unwrap_or_default().trim().to_string(),
            );
            let source = if !folder.is_empty() {
                "explicit_folder"
            } else if !workspace.is_empty() {
                "explicit_workspace"
            } else {
                ""
            };
            let target = ImportFile {
                path: PathBuf::new(),
                rel: String::new(),
                name: String::new(),
                ext: String::new(),
                size: 0,
                folder,
                workspace,
                source: source.into(),
            };
            let mut result = self
                .doc_rcall(P, "query_import_task", json!({ "taskId": task }))
                .await?;
            let status = result
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if status.eq_ignore_ascii_case("completed") {
                let url = result
                    .get("documentUrl")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let mut node = node_from_doc_url(&url);
                if target.folder.is_empty() && target.workspace.is_empty() {
                    result["verified"] = json!(false);
                } else {
                    if node.is_empty() {
                        return Err(placement_error(
                            &target,
                            &task,
                            "",
                            None,
                            "导入结果缺少可解析的 documentUrl",
                        ));
                    }
                    let v = self.doc_verify_placement(&target, &task, &node).await?;
                    node = v["nodeId"].as_str().unwrap_or(&node).to_string();
                    result["verified"] = json!(true);
                    result["target"] = target_summary(&target);
                    result["verification"] = v;
                }
                result["nodeId"] = json!(node);
                return Ok(result);
            }
            if status.eq_ignore_ascii_case("processing") {
                return Ok(result);
            }
            let msg = result
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let text = if msg.is_empty() {
                format!("导入任务失败 (status={status})")
            } else {
                format!("导入任务失败 (status={status}): {msg}")
            };
            Err(fail_with(DtError::api(text), result))
        }
        .await;
        finish(P, "query_import_task", r)
    }

    /// 列出正文中的图片和附件（dws `doc +media-list`，`list_document_blocks` element）。返回 blockId / resourceId。只读。
    pub async fn doc_media_list(&self, node: &str) -> ApiResult {
        let r = async {
            let node = req(node, "node")?;
            let data = self
                .doc_rcall(
                    P,
                    "list_document_blocks",
                    json!({ "nodeId": node, "format": "element" }),
                )
                .await?;
            let items = collect_media_items(&data);
            Ok(envelope(
                "doc.media_list",
                json!({ "nodeId": node, "count": items.len(), "media": items }),
                vec![],
            ))
        }
        .await;
        finish(P, "list_document_blocks", r)
    }

    /// 上传本地图片 / 文件并插入正文（dws `doc +media-insert`）。
    ///
    /// `get_doc_attachment_upload_info` → PUT 上传地址 → `insert_document_block`（≤20MB 图片内联，其他为附件块）→
    /// 全量回读 `list_document_blocks`（jsonml）确认资源可见。写操作。
    pub async fn doc_media_insert(&self, o: DocMediaInsertOptions) -> ApiResult {
        let r = async {
            let node = req(&o.node, "node")?;
            let abs = self.doc_input_file(&o.file, "file")?;
            self.doc_insert_media_file(
                &node,
                &abs,
                o.name.clone(),
                o.mime_type.clone(),
                o.file_view.clone(),
                o.position.clone(),
            )
            .await
        }
        .await;
        finish(P, "insert_document_block", r)
    }

    /// dws `insertDocMediaFile`：上传并插入一个媒体文件，返回回执。
    pub(super) async fn doc_insert_media_file(
        &self,
        node: &str,
        abs: &Path,
        name: Option<String>,
        mime: Option<String>,
        file_view: Option<String>,
        pos: MediaPosition,
    ) -> R<Value> {
        let md = std::fs::metadata(abs)
            .map_err(|e| verr(format!("cannot read file {}: {e}", abs.display())))?;
        if md.is_dir() {
            return Err(verr(format!("{} is a directory, not a file", abs.display())).into());
        }
        let base = abs
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let mut file_name = opt(&name);
        if file_name.is_empty() {
            file_name = base.clone();
        } else if Path::new(&file_name).extension().is_none() {
            if let Some(ext) = Path::new(&base).extension() {
                file_name = format!("{file_name}.{}", ext.to_string_lossy());
            }
        }
        let mut mime = opt(&mime);
        if mime.is_empty() {
            mime = infer_mime(&file_name).to_string();
        }
        let size = md.len();
        let view = opt(&file_view);
        if !view.is_empty() {
            if view != "preview" && view != "summary" {
                return Err(verr("file-view仅支持preview/summary").into());
            }
            if mime.starts_with("image/") {
                return Err(verr("file-view仅适用于附件，不支持图片").into());
            }
        }
        if self.options().dry_run {
            return Err(dry(
                self,
                "插入文档媒体",
                "insert_document_block",
                json!({
                    "contractVersion": "doc.operation.v1", "dry_run": true, "preview_kind": "plan", "ok": true,
                    "status": "success", "complete": true, "operation": "doc.media_insert",
                    "data": { "executed": false, "nodeId": node, "file": abs.display().to_string(),
                              "fileName": file_name, "mimeType": mime, "sizeBytes": size },
                    "steps": [step("validate_local_file", "success")],
                }),
            ));
        }
        let to = json!({ "nodeId": node, "file": file_name });
        let cred = self
            .doc_wcall("获取附件上传凭证", &to, P, "get_doc_attachment_upload_info",
                json!({ "nodeId": node, "fileName": file_name, "fileSize": size, "mimeType": mime }))
            .await?;
        let c = cred
            .get("result")
            .filter(|x| x.is_object())
            .unwrap_or(&cred);
        let gs = |k: &str| {
            c.get(k)
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or_default()
                .to_string()
        };
        let (upload_url, resource_id, resource_url) =
            (gs("uploadUrl"), gs("resourceId"), gs("resourceUrl"));
        if upload_url.is_empty() {
            return Err(DtError::api(format!("incomplete attachment upload info: uploadUrl={upload_url:?}, resourceId={resource_id:?}")).into());
        }
        let inline =
            mime.starts_with("image/") && !resource_url.is_empty() && size <= INLINE_IMAGE_MAX;
        if !inline && resource_id.is_empty() {
            return Err(DtError::api(format!("incomplete attachment upload info: uploadUrl={upload_url:?}, resourceId={resource_id:?}")).into());
        }
        let lf = files::local_file_meta(abs)?;
        let info = files::UploadInfo {
            resource_url: upload_url,
            upload_key: String::new(),
            headers: vec![("Content-Type".into(), mime.clone())],
        };
        if let Err(e) = files::put_file(
            &info,
            &lf,
            files::FILE_PUT_TIMEOUT.max(self.options().timeout),
        )
        .await
        {
            return Err(fail_with(
                DtError::api("附件上传结果未知；尚未确认正文 block 已插入，请先检查文档媒体列表，禁止改用手写 HTTP")
                    .with_code("doc_media_upload_unknown"),
                json!({ "contractVersion": "doc.operation.v1", "status": "unknown", "nodeId": node,
                        "resourceId": resource_id, "fileName": file_name, "stage": "upload_oss", "cause": e.message }),
            ));
        }
        let element = if inline {
            let mut props = json!({ "src": resource_url });
            if !resource_id.is_empty() {
                props["extraData"] = json!({ "resourceId": resource_id });
            }
            json!({ "blockType": "paragraph", "paragraph": { "text": "" },
                    "children": [{ "elementType": "image", "properties": props }] })
        } else {
            let mut vt = if mime == "text/markdown" {
                "summary".to_string()
            } else {
                "preview".to_string()
            };
            if !view.is_empty() {
                vt = view.clone();
            }
            json!({ "blockType": "attachment",
                    "attachment": { "resourceId": resource_id, "type": mime, "name": file_name, "viewType": vt } })
        };
        let mut args = json!({ "nodeId": node, "element": element });
        if let Some(i) = pos.index {
            args["index"] = json!(i);
        }
        put_str_v(&mut args, "where", &opt(&pos.where_));
        put_str_v(&mut args, "referenceBlockId", &opt(&pos.ref_block));
        let inserted = match self
            .doc_wcall("插入文档媒体", &to, P, "insert_document_block", args)
            .await
        {
            Ok(v) => v,
            Err(e) => return Err(fail_with(
                DtError::api(
                    "附件已上传，但正文 block 插入结果未知；请先检查媒体列表，不要重复上传或插入",
                )
                .with_code("doc_media_insert_partial"),
                json!({ "contractVersion": "doc.operation.v1", "status": "partial_success", "nodeId": node,
                            "resourceId": resource_id, "resourceUrl": resource_url, "fileName": file_name, "cause": e.message,
                            "steps": [step("resolve_upload", "success"), step("upload_oss", "success"), step("insert_block", "unknown")] }),
            )),
        };
        let mut block_id = nested_string(&inserted, &["blockId", "elementId", "id"]);
        let verify_err = |cause: String| {
            fail_with(
                DtError::api(
                    "附件已上传且插块请求已执行，但回读未能证明媒体块落库；不要直接重试上传或插入",
                )
                .with_code("doc_media_insert_verification_failed"),
                json!({ "contractVersion": "doc.operation.v1", "status": "partial_success", "nodeId": node,
                        "resourceId": resource_id, "resourceUrl": resource_url, "fileName": file_name, "verified": false,
                        "cause": cause,
                        "steps": [step("resolve_upload", "success"), step("upload_oss", "success"),
                                  step("insert_block", "success"), step("verify", "failed")] }),
            )
        };
        let (bid, rid, rurl, v) = (
            block_id.clone(),
            resource_id.clone(),
            resource_url.clone(),
            view.clone(),
        );
        let found = |d: &Value| {
            find_media_block(d, &bid, &rid, &rurl).filter(|f| media_view_matches(d, f, &v))
        };
        let readback = self
            .doc_read_verification(
                "list_document_blocks",
                json!({ "nodeId": node, "format": "jsonml" }),
                true,
                |d| found(d).is_some(),
            )
            .await
            .map_err(|e| {
                verify_err(format!("媒体资源在有界回读窗口内仍无法读取: {}", e.message))
            })?;
        let Some(vid) = found(&readback) else {
            return Err(verify_err("媒体资源在有界回读窗口内仍不可见".into()));
        };
        if block_id.is_empty() {
            block_id = vid;
        }
        let warning = if inline {
            "图片已插入文档并通过服务端回读；若网页端不显示，通常是本地网络/代理拦截了 OSS/alidocs 预览域名，请调整网络后刷新，不要重复插入"
        } else {
            "附件已插入文档并通过服务端回读；若网页端显示「插入资料」空模块，通常是本地网络/代理拦截了 OSS/alidocs 预览域名，请调整网络后刷新，不要重复插入"
        };
        Ok(json!({
            "contractVersion": "doc.operation.v1", "ok": true, "status": "success", "complete": true,
            "operation": "doc.media_insert",
            "data": { "nodeId": node, "resourceId": resource_id, "resourceUrl": resource_url, "blockId": block_id,
                      "fileName": file_name, "mimeType": mime, "sizeBytes": size, "inserted": true, "verified": true,
                      "verificationScope": "structural", "clientVisibility": "unknown",
                      "clientVisibilityNote": "回执 verified 仅表示服务端已回读到该媒体块；网页/客户端能否渲染展示取决于本地网络能否访问 OSS/alidocs 预览域名，无法验证" },
            "warnings": [warning],
            "steps": [step("resolve_upload", "success"), step("upload_oss", "success"), step("insert_block", "success"),
                      json!({ "name": "verify", "status": "success", "scope": "structural" })],
        }))
    }

    /// 上传同文档可复用媒体并下载校验 SHA256，不插入正文（dws `doc +media-upload`）。
    ///
    /// `get_doc_attachment_upload_info` → PUT → `download_doc_attachment` → 下载到临时目录比对 SHA256。写操作。
    pub async fn doc_media_upload(&self, o: DocMediaUploadOptions) -> ApiResult {
        let r = async {
            let node = req(&o.node, "node")?;
            let abs = self.doc_input_file(&o.file, "file")?;
            if self.options().dry_run {
                return Err(dry(self, "上传文档媒体", "get_doc_attachment_upload_info",
                    json!({ "nodeId": node, "executed": false, "preview_kind": "plan", "inserted": false, "verified": false })));
            }
            let expected = sha256_file(&abs).await?;
            let md = std::fs::metadata(&abs).map_err(|e| verr(format!("cannot read file {}: {e}", o.file)))?;
            if md.is_dir() {
                return Err(verr(format!("{} is a directory, not a file", o.file)).into());
            }
            let base = abs.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let mut file_name = opt(&o.name);
            if file_name.is_empty() {
                file_name = base.clone();
            } else if Path::new(&file_name).extension().is_none() {
                if let Some(ext) = Path::new(&base).extension() {
                    file_name = format!("{file_name}.{}", ext.to_string_lossy());
                }
            }
            let mut mime = opt(&o.mime_type);
            if mime.is_empty() {
                mime = infer_mime(&file_name).to_string();
            }
            let to = json!({ "nodeId": node, "file": file_name });
            let cred = self
                .doc_wcall("获取附件上传凭证", &to, P, "get_doc_attachment_upload_info",
                    json!({ "nodeId": node, "fileName": file_name, "fileSize": md.len(), "mimeType": mime }))
                .await?;
            let c = cred.get("result").filter(|x| x.is_object()).unwrap_or(&cred);
            let gs = |k: &str| c.get(k).and_then(Value::as_str).map(str::trim).unwrap_or_default().to_string();
            let (upload_url, resource_id, resource_url) = (gs("uploadUrl"), gs("resourceId"), gs("resourceUrl"));
            if upload_url.is_empty() || resource_id.is_empty() {
                return Err(DtError::api(format!("incomplete attachment upload info: uploadUrl={:?}, resourceId={resource_id:?}", !upload_url.is_empty())).into());
            }
            if resource_url.is_empty() {
                return Err(DtError::api("incomplete attachment upload info: missing resourceUrl").into());
            }
            let lf = files::local_file_meta(&abs)?;
            let info = files::UploadInfo {
                resource_url: upload_url.clone(),
                upload_key: String::new(),
                headers: vec![("Content-Type".into(), mime.clone())],
            };
            files::put_file(&info, &lf, files::FILE_PUT_TIMEOUT.max(self.options().timeout))
                .await
                .map_err(|e| DtError::api(format!("document media upload failed: {}", e.message.replace(&upload_url, "<redacted upload URL>"))))?;
            let mut data = json!({ "nodeId": node, "resourceId": resource_id, "resourceUrl": resource_url,
                                   "fileName": file_name, "mimeType": mime, "size": md.len() });
            let vfail = |data: &Value, cause: &DtError| {
                partial("doc.media_upload", "doc_media_upload_verification_failed", "verify",
                    "资源可能已上传，但独立字节验证未通过；不要直接重试上传", Some(cause), data.clone(), vec![],
                    json!({ "available": false, "reason": "verify resource under the same document before retrying" }))
            };
            if let Err(e) = validate_resource_id(&resource_id) {
                return Err(vfail(&data, &e));
            }
            let receipt = self
                .doc_rcall(P, "download_doc_attachment", json!({ "nodeId": node, "resourceId": resource_id }))
                .await
                .map_err(|e| vfail(&data, &e))?;
            let dir = std::env::temp_dir().join(format!("dws-doc-upload-verify-{}", uuid::Uuid::new_v4().simple()));
            std::fs::create_dir_all(&dir).map_err(|e| vfail(&data, &DtError::api(e.to_string())))?;
            let dl = self.doc_download(&receipt, &dir, ".", false).await;
            let got = match dl {
                Ok((_, _, p)) => sha256_file(&p).await,
                Err(e) => Err(e),
            };
            let _ = std::fs::remove_dir_all(&dir);
            let got = got.map_err(|e| vfail(&data, &e))?;
            if got != expected {
                return Err(vfail(&data, &DtError::api("上传资源SHA256与原文件不一致")));
            }
            data["sha256"] = json!(got);
            data["verified"] = json!(true);
            data["executed"] = json!(true);
            data["inserted"] = json!(false);
            Ok(data)
        }
        .await;
        finish(P, "get_doc_attachment_upload_info", r)
    }

    /// 安全下载正文附件到工作目录（dws `doc +media-download`，`download_doc_attachment`）。默认不覆盖。只读。
    pub async fn doc_media_download(
        &self,
        node: &str,
        resource_id: &str,
        output: Option<&str>,
    ) -> ApiResult {
        let r = self
            .doc_media_download_impl(node, resource_id, output, false)
            .await;
        finish(P, "download_doc_attachment", r)
    }

    async fn doc_media_download_impl(
        &self,
        node: &str,
        resource_id: &str,
        output: Option<&str>,
        overwrite: bool,
    ) -> R<Value> {
        let node = req(node, "node")?;
        let rid = validate_resource_id(resource_id)?;
        let output = output
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(".")
            .to_string();
        files::validate_output(&output)?;
        if self.options().dry_run {
            return Err(dry(
                self,
                "下载文档附件",
                "download_doc_attachment",
                envelope(
                    "doc.media_download",
                    json!({ "executed": false, "nodeId": node, "resourceId": rid, "output": output }),
                    vec![],
                ),
            ));
        }
        let data = self
            .doc_rcall(
                P,
                "download_doc_attachment",
                json!({ "nodeId": node, "resourceId": rid }),
            )
            .await
            .map_err(|e| {
                media_recovery(
                    "doc_media_resolve_failed",
                    "resolve_download",
                    &node,
                    &rid,
                    &e,
                )
            })?;
        let (rel, n, _) = self
            .doc_download(&data, &self.options().cwd, &output, overwrite)
            .await
            .map_err(|e| {
                media_recovery("doc_media_download_failed", "download", &node, &rid, &e)
            })?;
        if n == 0 {
            return Err(media_recovery(
                "doc_media_empty_download",
                "verify",
                &node,
                &rid,
                &DtError::api("下载结果为空"),
            ));
        }
        let d = json!({ "nodeId": node, "resourceId": rid, "localPath": rel, "sizeBytes": n, "verified": true });
        Ok(if overwrite {
            d
        } else {
            envelope("doc.media_download", d, vec![])
        })
    }

    /// 把正文媒体下载到受控临时目录并返回本地预览路径（dws `doc +media-preview`）；给 `output` 时等同 [`Self::doc_media_download`]。只读。
    pub async fn doc_media_preview(
        &self,
        node: &str,
        resource_id: &str,
        output: Option<&str>,
    ) -> ApiResult {
        if output.is_some() {
            return self.doc_media_download(node, resource_id, output).await;
        }
        let r = async {
            let node = req(node, "node")?;
            let rid = validate_resource_id(resource_id)?;
            if self.options().dry_run {
                return Err(dry(self, "预览文档附件", "download_doc_attachment", envelope("doc.media_preview",
                    json!({ "executed": false, "nodeId": node, "resourceId": rid, "output": "managed_temp_dir" }), vec![])));
            }
            let data = self
                .doc_rcall(P, "download_doc_attachment", json!({ "nodeId": node, "resourceId": rid }))
                .await
                .map_err(|e| media_recovery("doc_media_resolve_failed", "resolve_download", &node, &rid, &e))?;
            let dir = std::env::temp_dir().join(format!("dws-doc-preview-{}", uuid::Uuid::new_v4().simple()));
            std::fs::create_dir_all(&dir).map_err(|e| DtError::api(format!("创建临时目录失败: {e}")))?;
            let (_, n, abs) = match self.doc_download(&data, &dir, ".", false).await {
                Ok(x) => x,
                Err(e) => {
                    let _ = std::fs::remove_dir_all(&dir);
                    return Err(media_recovery("doc_media_preview_failed", "download", &node, &rid, &e));
                }
            };
            if n == 0 {
                let _ = std::fs::remove_dir_all(&dir);
                return Err(media_recovery("doc_media_empty_download", "verify", &node, &rid, &DtError::api("下载结果为空")));
            }
            Ok(envelope("doc.media_preview",
                json!({ "nodeId": node, "resourceId": rid, "previewPath": abs.display().to_string(), "sizeBytes": n, "verified": true }),
                vec![]))
        }
        .await;
        finish(P, "download_doc_attachment", r)
    }

    /// 下载正文媒体或封面，允许原子覆盖已有普通文件（dws `doc +download-overwrite`）。写操作（本地文件）。
    pub async fn doc_download_overwrite(&self, o: DocDownloadOverwriteOptions) -> ApiResult {
        let r = async {
            let node = req(&o.node, "node")?;
            let source = opt(&o.source);
            let source = if source.is_empty() { "media".to_string() } else { source };
            if source != "media" && source != "cover" {
                return Err(verr("--source 必须是 media 或 cover").into());
            }
            let rid = if source == "media" {
                validate_resource_id(&opt(&o.resource_id))?
            } else {
                if o.resource_id.is_some() {
                    return Err(verr("source=cover不能提供resource-id").into());
                }
                String::new()
            };
            let output = req(&o.output, "output")?;
            files::validate_output(&output)?;
            if self.options().dry_run {
                return Err(dry(self, "覆盖下载文档资源", "download_doc_attachment",
                    json!({ "executed": false, "preview_kind": "plan", "nodeId": node, "source": source, "localPath": output })));
            }
            let mut d = if source == "cover" {
                self.doc_resource_download_impl(&node, &output, true).await?
            } else {
                self.doc_media_download_impl(&node, &rid, Some(&output), true).await?
            };
            d["executed"] = json!(true);
            d["nodeId"] = json!(node);
            d["source"] = json!(source);
            Ok(d)
        }
        .await;
        finish(P, "download_doc_attachment", r)
    }

    /// 从本地图片或 HTTPS URL 设置文档封面（dws `doc +resource-update`，`update_document_style` cover set）。
    ///
    /// `file` 时先 `get_doc_attachment_upload_info` + PUT 拿 resourceId（dry_run 不上传）。写操作。
    pub async fn doc_resource_update(&self, o: DocResourceUpdateOptions) -> ApiResult {
        let tool = "update_document_style";
        let prep = async {
            let node = req(&o.node, "node")?;
            let (image, file) = (opt(&o.image), opt(&o.file));
            if image.is_empty() == file.is_empty() {
                return Err(verr("image/file 必须且只能提供一个"));
            }
            let mut cover = json!({ "action": "set" });
            if let Some(p) = o.position {
                if !p.is_finite() || !(0.0..=1.0).contains(&p) {
                    return Err(verr(format!("--position must be within [0,1], got {p}")));
                }
                cover["position"] = json!(p);
            }
            if !image.is_empty() {
                cover["imageUrl"] = json!(image);
            } else {
                let abs = self.doc_input_file(&file, "file")?;
                let md = std::fs::metadata(&abs).map_err(|e| verr(format!("cannot read file {file}: {e}")))?;
                if md.is_dir() {
                    return Err(verr(format!("{file} is a directory, not a file")));
                }
                if md.len() > COVER_MAX_BYTES {
                    return Err(verr(format!(
                        "封面图片文件过大：上限 {COVER_MAX_BYTES} 字节 (20 MiB)，实际 {} 字节",
                        md.len()
                    )));
                }
                let name = abs.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                let mime = infer_mime(&name);
                if !mime.starts_with("image/") {
                    return Err(verr(format!("cover --file must be an image (png/jpg/jpeg/gif/svg/webp), got {name}")));
                }
                if self.options().dry_run {
                    cover["resourceId"] = json!(format!("(pending upload from --file {file})"));
                } else {
                    let to = json!({ "nodeId": node, "file": name });
                    let cred = self
                        .doc_wcall("获取封面上传凭证", &to, P, "get_doc_attachment_upload_info",
                            json!({ "nodeId": node, "fileName": name, "fileSize": md.len(), "mimeType": mime }))
                        .await?;
                    let c = cred.get("result").filter(|x| x.is_object()).unwrap_or(&cred);
                    let gs = |k: &str| c.get(k).and_then(Value::as_str).map(str::trim).unwrap_or_default().to_string();
                    let (url, rid) = (gs("uploadUrl"), gs("resourceId"));
                    if url.is_empty() || rid.is_empty() {
                        return Err(DtError::api(format!("incomplete attachment upload info: uploadUrl={:?}, resourceId={rid:?}", !url.is_empty())));
                    }
                    let lf = files::local_file_meta(&abs)?;
                    let info = files::UploadInfo { resource_url: url, upload_key: String::new(), headers: vec![("Content-Type".into(), mime.to_string())] };
                    files::put_file(&info, &lf, files::FILE_PUT_TIMEOUT.max(self.options().timeout)).await?;
                    cover["resourceId"] = json!(rid);
                }
            }
            Ok(json!({ "nodeId": node, "cover": cover }))
        }
        .await;
        self.doc_write("设置文档封面", P, tool, prep).await
    }

    /// 读取并安全下载当前文档封面（dws `doc +resource-download`）。
    ///
    /// `get_document_style` 取图片地址；只有 resourceId 时再 `download_doc_attachment` 换临时链接。默认不覆盖。只读。
    pub async fn doc_resource_download(&self, node: &str, output: Option<&str>) -> ApiResult {
        let r = async {
            let node = req(node, "node")?;
            let output = output
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(".")
                .to_string();
            files::validate_output(&output)?;
            let d = self
                .doc_resource_download_impl(&node, &output, false)
                .await?;
            Ok(if d.get("contractVersion").is_some() {
                d
            } else {
                envelope("doc.resource_download", d, vec![])
            })
        }
        .await;
        finish(P, "get_document_style", r)
    }

    async fn doc_resource_download_impl(
        &self,
        node: &str,
        output: &str,
        overwrite: bool,
    ) -> R<Value> {
        let style = self
            .doc_rcall(P, "get_document_style", json!({ "nodeId": node }))
            .await?;
        if self.options().dry_run {
            return Err(dry(
                self,
                "下载文档封面",
                "get_document_style",
                envelope(
                    "doc.resource_download",
                    json!({ "executed": false, "styleResolved": true, "output": output }),
                    vec![],
                ),
            ));
        }
        let url = nested_string_deep(&style, &["imageUrl", "resourceUrl", "downloadUrl", "url"]);
        let rid = nested_string_deep(&style, &["resourceId"]);
        let data = if url.is_empty() && !rid.is_empty() {
            self.doc_rcall(
                P,
                "download_doc_attachment",
                json!({ "nodeId": node, "resourceId": rid }),
            )
            .await?
        } else if !url.is_empty() {
            json!({ "downloadUrl": url })
        } else {
            style
        };
        if nested_string_deep(&data, &["downloadUrl", "resourceUrl", "imageUrl", "url"]).is_empty()
        {
            return Err(DtError::api("当前文档没有可下载的封面，或 style 响应缺少资源地址").into());
        }
        let (rel, n, _) = self
            .doc_download(&data, &self.options().cwd, output, overwrite)
            .await?;
        Ok(json!({ "localPath": rel, "sizeBytes": n }))
    }
}

fn put_str_v(a: &mut Value, key: &str, v: &str) {
    if !v.is_empty() {
        a[key] = json!(v);
    }
}

fn export_format_of(v: Option<&str>) -> DtResult<String> {
    let f = v.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("docx");
    if !["docx", "markdown", "pdf"].contains(&f) {
        return Err(verr("--export-format 必须是 docx / markdown / pdf"));
    }
    Ok(f.to_string())
}

/// dws `docExportRecoveryError`。
fn export_recovery(
    reason: &str,
    stage: &str,
    message: &str,
    job: &str,
    cause: Option<&DtError>,
) -> Fail {
    let mut d = json!({
        "contractVersion": "doc.operation.v1",
        "status": if job.is_empty() { "unknown" } else { "incomplete" },
        "jobId": job, "stage": stage, "executionStarted": true, "retryable": false,
        "actions": if job.is_empty() {
            json!(["先检查文档空间中是否已有导出任务；不要直接重新提交"])
        } else {
            json!([format!("doc_export_get(job_id={job})"), "需要保存文件时给 doc_export_get 传工作目录内的 output 相对路径", "不要重新提交导出"])
        },
    });
    if let Some(c) = cause {
        d["cause"] = json!(c.message);
    }
    fail_with(DtError::api(message).with_code(reason), d)
}

/// dws `docMediaRecoveryError`。
fn media_recovery(reason: &str, stage: &str, node: &str, rid: &str, cause: &DtError) -> Fail {
    fail_with(
        DtError::api("文档媒体操作未完成；已保留 nodeId/resourceId，请稍后重试同一方法，禁止改用临时 URL 或手写 HTTP")
            .with_code(reason),
        json!({ "contractVersion": "doc.operation.v1", "status": "incomplete", "nodeId": node, "resourceId": rid,
                "stage": stage, "retryable": true, "cause": cause.message }),
    )
}

fn placement_error(
    f: &ImportFile,
    task: &str,
    node: &str,
    observed: Option<&Value>,
    cause: &str,
) -> Fail {
    let mut d = json!({ "status": "partial_success", "nodeId": node, "target": target_summary(f), "verified": false, "cause": cause });
    if !task.is_empty() {
        d["taskId"] = json!(task);
    }
    if let Some(o) = observed {
        d["observed"] = compact_info(o, node);
    }
    fail_with(
        DtError::api(
            "导入或上传已经完成，但目标落点回读验证失败；为避免重复创建，请先按 nodeId 检查文档",
        )
        .with_code("doc_import_placement_unverified"),
        d,
    )
}

/// dws `findImportedDocumentInfo`：找到带身份字段的那一层。
fn find_document_info(v: &Value) -> Option<Value> {
    match v {
        Value::Object(m) => {
            if ["nodeId", "fileId", "dentryUuid", "folderId", "workspaceId"]
                .iter()
                .any(|k| m.contains_key(*k))
            {
                return Some(v.clone());
            }
            ["result", "data", "content"]
                .iter()
                .find_map(|k| m.get(*k).and_then(find_document_info))
        }
        _ => None,
    }
}

fn compact_info(info: &Value, node: &str) -> Value {
    let mut r = json!({ "nodeId": node });
    for k in ["folderId", "workspaceId", "name", "contentType"] {
        if let Some(s) = info
            .get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            r[k] = json!(s);
        }
    }
    r
}

/// dws `collectMediaItems`。
fn collect_media_items(v: &Value) -> Vec<Value> {
    fn walk(v: &Value, inherited: &str, out: &mut Vec<Value>) {
        match v {
            Value::Object(m) => {
                let id = block_identity(m, inherited);
                let rid = match m.get("resourceId") {
                    None | Some(Value::Null) => String::new(),
                    Some(Value::String(s)) => s.clone(),
                    Some(other) => other.to_string(),
                };
                let url = ["resourceUrl", "src", "imageUrl", "downloadUrl"]
                    .iter()
                    .find_map(|k| m.get(*k).and_then(Value::as_str).filter(|s| !s.is_empty()))
                    .unwrap_or_default();
                if !rid.is_empty() || !url.is_empty() {
                    let mut row = json!({ "blockId": id });
                    if !rid.is_empty() {
                        row["resourceId"] = json!(rid);
                    }
                    if !url.is_empty() {
                        row["resourceUrl"] = json!(url);
                    }
                    for k in ["name", "type", "mimeType", "viewType"] {
                        if let Some(x) = m.get(k) {
                            row[k] = x.clone();
                        }
                    }
                    out.push(row);
                }
                m.values().for_each(|c| walk(c, &id, out));
            }
            Value::Array(a) => a.iter().for_each(|c| walk(c, inherited, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(v, "", &mut out);
    out
}

fn media_readback_value(v: &Value) -> Value {
    if let Some(s) = v.get("jsonml").and_then(Value::as_str) {
        if let Ok(d) = serde_json::from_str::<Value>(s) {
            return d;
        }
    }
    v.clone()
}

/// 递归找字符串字段（对象任意深度，也看 JSONML 属性对象）。
fn deep_str(v: &Value, keys: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    fn walk(v: &Value, keys: &[&str], out: &mut Vec<String>) {
        match v {
            Value::Object(m) => {
                for k in keys {
                    if let Some(s) = m.get(*k).and_then(Value::as_str) {
                        out.push(s.trim().to_string());
                    }
                }
                m.values().for_each(|c| walk(c, keys, out));
            }
            Value::Array(a) => a.iter().for_each(|c| walk(c, keys, out)),
            _ => {}
        }
    }
    walk(v, keys, &mut out);
    out
}

/// dws `findVerifiedMediaBlock`：回读块里 resourceId / resourceUrl 匹配的块 ID。
fn find_media_block(data: &Value, block_id: &str, rid: &str, rurl: &str) -> Option<String> {
    let blocks = document_block_entries(data).unwrap_or_default();
    for b in &blocks {
        let cid = match b {
            Value::Object(m) => {
                let id = block_identity(m, "");
                if id.is_empty() {
                    nested_string(b, &["blockId", "id", "uuid"])
                } else {
                    id
                }
            }
            Value::Array(a) => jsonml_identity(a),
            _ => String::new(),
        };
        if cid.is_empty() || (!block_id.is_empty() && cid != block_id) {
            continue;
        }
        let mv = media_readback_value(b);
        if !rid.is_empty() && deep_str(&mv, &["resourceId"]).iter().any(|s| s == rid) {
            return Some(cid);
        }
        if !rurl.is_empty()
            && deep_str(&mv, &["resourceUrl", "src"])
                .iter()
                .any(|s| s == rurl)
        {
            return Some(cid);
        }
    }
    None
}

/// dws `docMediaViewMatches`：summary 在编辑器里存为 wideCard。
fn media_view_matches(data: &Value, block_id: &str, requested: &str) -> bool {
    if requested.is_empty() {
        return true;
    }
    let expected = if requested == "summary" {
        "wideCard"
    } else {
        requested
    };
    fn walk(v: &Value, block_id: &str, expected: &str) -> bool {
        match v {
            Value::Array(a) => {
                if a.len() > 1 && a[0].is_string() {
                    if let Some(attrs) = a[1].as_object() {
                        if block_identity(attrs, "") == block_id
                            || attrs.get("uuid").and_then(Value::as_str) == Some(block_id)
                        {
                            return attrs.get("viewType").and_then(Value::as_str) == Some(expected);
                        }
                    }
                }
                a.iter().any(|c| walk(c, block_id, expected))
            }
            Value::Object(m) => {
                if let Some(s) = m.get("jsonml").and_then(Value::as_str) {
                    if let Ok(d @ Value::Array(_)) = serde_json::from_str::<Value>(s) {
                        if walk(&d, block_id, expected) {
                            return true;
                        }
                    }
                }
                m.values().any(|c| walk(c, block_id, expected))
            }
            _ => false,
        }
    }
    walk(data, block_id, expected)
}
