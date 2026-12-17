//! `internal/helpers/whiteboard*.go` 的原子命令：`whiteboard query / update / export / export-get /
//! create-with-content / template {personal,team,public} {save,list,create}`。
//!
//! 与快捷命令相比：`query / update` 结果原样透传（`update` 不做读回）；其余命令按 dws 做回执校验。
//! dws 的模板 save / create 在 dry-run 时会请求服务端 `dryRun=true` 预览，这里 dry_run 不访问网络，
//! 只返回将要发送的参数。
use std::time::Duration;

use serde_json::{json, Value};

use super::core::{self, non_empty_str, Obj, SERVER};
use super::shortcuts::set_err;
use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::files::{safe_filename, safe_input_path};
use crate::dingtalk::{DtError, DtResult};
use crate::products::oa::common::{done, fail, rerr, verr};

/// 模板范围。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateScope {
    Personal,
    Team,
    Public,
}

impl TemplateScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Personal => "personal",
            Self::Team => "team",
            Self::Public => "public",
        }
    }
}

/// `whiteboard create-with-content`
#[derive(Debug, Clone, Default)]
pub struct WhiteboardCreateOptions {
    /// 白板名称（必填）
    pub name: String,
    /// OpenNodes V1 JSON（`{"source":{...}}` 或直接 `{schemaVersion,catalogVersion,nodes}`），
    /// 不以 `{` 开头时按 cwd 内相对文件读取
    pub source: String,
    /// `whiteboard render` 给出的 sourceDigest
    pub expected_source_digest: Option<String>,
    /// 目标文件夹
    pub folder: Option<String>,
    /// 目标空间
    pub workspace: Option<String>,
    /// 1-128 字符幂等请求 ID（必填）
    pub request_id: String,
}

/// `whiteboard template <scope> list`
#[derive(Debug, Clone, Default)]
pub struct WhiteboardTemplateListOptions {
    /// 团队模板空间（team 必填）
    pub template_workspace: Option<String>,
    pub query: Option<String>,
    /// 每页 1-50（默认 20）
    pub limit: Option<i64>,
    pub cursor: Option<String>,
    /// 自动翻页
    pub page_all: bool,
    /// 最多页数 1-100（默认 10，仅 page_all）
    pub max_pages: Option<i64>,
}

/// `whiteboard template <scope> create`
#[derive(Debug, Clone, Default)]
pub struct WhiteboardTemplateCreateOptions {
    /// 团队模板空间（team 必填）
    pub template_workspace: Option<String>,
    pub template_id: String,
    pub name: Option<String>,
    pub folder: Option<String>,
    pub workspace: Option<String>,
    pub request_id: String,
}

fn put_t(a: &mut Obj, k: &str, v: Option<&str>) {
    if let Some(s) = v.map(str::trim).filter(|s| !s.is_empty()) {
        a.insert(k.into(), json!(s));
    }
}

fn req_t(v: &str, flag: &str) -> DtResult<String> {
    let t = v.trim();
    if t.is_empty() {
        return Err(verr(format!("--{flag} 为必填")));
    }
    Ok(t.to_string())
}

/// dws `unwrapWhiteboardResult` / `unwrapWhiteboardExportResult`。
fn unwrap_result(v: &Value) -> Obj {
    for k in ["result", "resultJson", "data"] {
        if let Some(Value::Object(m)) = v.get(k) {
            return m.clone();
        }
        if let Some(Value::String(s)) = v.get(k) {
            if let Ok(Value::Object(m)) = serde_json::from_str::<Value>(s) {
                return m;
            }
        }
    }
    v.as_object().cloned().unwrap_or_default()
}

fn s_of(m: &Obj, k: &str) -> String {
    match m.get(k) {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

impl DingTalkBot {
    /// 读取白板原始结果（dws `whiteboard query`，原子命令，透传）。参数语义同 [`Self::whiteboard_query`]。
    pub async fn whiteboard_query_atomic(
        &self,
        node: &str,
        part_id: Option<&str>,
        view: Option<&str>,
        page_id: Option<&str>,
    ) -> ApiResult {
        match core::build_query_call(node, part_id, view, page_id) {
            Ok(c) => self.read(SERVER, c.tool, Value::Object(c.args)).await,
            Err(e) => fail(SERVER, core::STANDALONE_QUERY_TOOL, e),
        }
    }

    /// 更新白板（dws `whiteboard update`，原子命令：本地校验 source 后写入，不读回）。
    pub async fn whiteboard_update_atomic(
        &self,
        target: core::UpdateTarget,
        source: &str,
    ) -> ApiResult {
        let call = (|| {
            let text = self.wb_source_text(source)?;
            let p = core::parse_source(&text)?;
            let mode = if p.overwrite { "overwrite" } else { "append" };
            core::build_update_call(&target, mode, &p.nodes_json)
        })();
        match call {
            Ok(c) => {
                self.write(
                    WriteMeta::new("更新白板").to(json!({ "nodeId": c.args["nodeId"] })),
                    SERVER,
                    c.tool,
                    Ok(Value::Object(c.args)),
                )
                .await
            }
            Err(e) => fail(SERVER, core::STANDALONE_UPDATE_TOOL, e),
        }
    }

    /// 导出独立白板并下载（dws `whiteboard export`）。
    ///
    /// `export_format`：`png`（默认）| `pdf`；`output` 为 cwd 内的目录。提交导出任务后轮询
    /// `query_export_job`（最多 30 次），成功后下载并校验文件签名。返回
    /// `{success, jobId, status, exportFormat, fileName, outputPath, size, logId}`。
    pub async fn whiteboard_export(
        &self,
        node: &str,
        export_format: Option<&str>,
        output: &str,
    ) -> ApiResult {
        let tool = core::STANDALONE_EXPORT_TOOL;
        let fmt = export_format.unwrap_or("png").trim().to_lowercase();
        if node.trim().is_empty() || output.trim().is_empty() {
            return fail(SERVER, tool, verr("flags --node and --output are required"));
        }
        if fmt != "png" && fmt != "pdf" {
            return fail(SERVER, tool, verr("--export-format must be png or pdf"));
        }
        let r = self
            .write(
                WriteMeta::new("导出白板").to(json!({ "nodeId": node.trim() })),
                SERVER,
                tool,
                Ok(json!({ "nodeId": node.trim(), "exportFormat": fmt })),
            )
            .await;
        if !r.ok || r.dry_run {
            return r;
        }
        let res = unwrap_result(r.data.as_ref().unwrap_or(&Value::Null));
        let job = s_of(&res, "jobId");
        if job.is_empty() {
            return set_err(
                r,
                rerr("invalid_tool_result", "export_whiteboard 响应缺少 jobId"),
                None,
            );
        }
        match self.wb_poll_download(&job, &fmt, output).await {
            Ok(v) => ApiResult { data: Some(v), ..r },
            Err(e) => {
                let hint = format!(
                    "{}（可用 whiteboard_export_get(jobId={job}) 恢复）",
                    e.message
                );
                set_err(
                    r,
                    DtError { message: hint, ..e },
                    Some(json!({ "jobId": job })),
                )
            }
        }
    }

    /// 查询导出任务并下载（dws `whiteboard export-get`，用于恢复）。
    pub async fn whiteboard_export_get(
        &self,
        job_id: &str,
        export_format: Option<&str>,
        output: &str,
    ) -> ApiResult {
        let tool = core::STANDALONE_EXPORT_QUERY_TOOL;
        let fmt = export_format.unwrap_or("png").trim().to_lowercase();
        if job_id.trim().is_empty() || output.trim().is_empty() {
            return fail(
                SERVER,
                tool,
                verr("flags --job-id and --output are required"),
            );
        }
        if fmt != "png" && fmt != "pdf" {
            return fail(SERVER, tool, verr("--export-format must be png or pdf"));
        }
        if self.options().dry_run {
            return ApiResult {
                ok: true,
                dry_run: true,
                tool: Some(format!("{SERVER}/{tool}")),
                arguments: Some(json!({ "jobId": job_id.trim() })),
                ..Default::default()
            };
        }
        match self.wb_poll_download(job_id.trim(), &fmt, output).await {
            Ok(v) => done(SERVER, tool, v),
            Err(e) => fail(SERVER, tool, e),
        }
    }

    async fn wb_poll_download(&self, job: &str, fmt: &str, output: &str) -> DtResult<Value> {
        let tool = core::STANDALONE_EXPORT_QUERY_TOOL;
        for attempt in 1..=30u32 {
            if attempt > 1 {
                let ms = (500u64 * u64::from(attempt)).min(3000);
                tokio::time::sleep(Duration::from_millis(ms)).await;
            }
            let resp = self
                .caller()
                .call(SERVER, tool, json!({ "jobId": job }))
                .await
                .map_err(|e| DtError {
                    message: format!("查询白板导出任务失败 (jobId={job}): {}", e.message),
                    ..e
                })?;
            let res = unwrap_result(&resp);
            let rj = s_of(&res, "jobId");
            if !rj.is_empty() && rj != job {
                return Err(rerr("invalid_tool_result", "response jobId mismatch"));
            }
            let status = s_of(&res, "status").to_uppercase();
            match status.as_str() {
                "SUCCESS" => {
                    let url = s_of(&res, "downloadUrl");
                    if url.is_empty() {
                        return Err(rerr(
                            "invalid_tool_result",
                            "SUCCESS response missing downloadUrl",
                        ));
                    }
                    return self.wb_download(job, fmt, output, &url, &res).await;
                }
                "INIT" | "PENDING" | "PROCESSING" => continue,
                "FAILED" | "CANCELLED" | "TIMEOUT" | "PARTIAL_FAILED" => {
                    return Err(DtError::api(format!(
                        "白板导出任务失败 (jobId={job}, status={status}): {}",
                        s_of(&res, "message")
                    )))
                }
                _ => {
                    return Err(DtError::api(format!(
                        "白板导出任务返回未知状态 (jobId={job}, status={status})"
                    )))
                }
            }
        }
        Err(DtError::api(format!(
            "白板导出任务仍在处理中 (jobId={job})；请使用 whiteboard export-get 恢复查询"
        )))
    }

    async fn wb_download(
        &self,
        job: &str,
        fmt: &str,
        output: &str,
        url: &str,
        res: &Obj,
    ) -> DtResult<Value> {
        let parsed = url::Url::parse(url).map_err(|_| DtError::api("白板下载地址无效"))?;
        let path = parsed.path().replace('\\', "/");
        let raw = path.rsplit('/').next().unwrap_or("");
        if raw.is_empty() || path.ends_with('/') {
            return Err(rerr(
                "invalid_tool_result",
                "downloadUrl missing standard filename",
            ));
        }
        let decoded = url::form_urlencoded::parse(format!("x={raw}").as_bytes())
            .next()
            .map(|(_, v)| v.to_string())
            .unwrap_or_else(|| raw.to_string());
        let mut name = safe_filename(&decoded);
        if name.is_empty() || name == "unnamed" {
            return Err(rerr(
                "invalid_tool_result",
                "downloadUrl missing standard filename",
            ));
        }
        match std::path::Path::new(&name)
            .extension()
            .and_then(|e| e.to_str())
        {
            None => name = format!("{name}.{fmt}"),
            Some(e) if e.eq_ignore_ascii_case(fmt) => {}
            Some(e) => {
                return Err(rerr(
                    "export_format_mismatch",
                    format!(
                        "白板导出格式不一致 (jobId={job})：请求 {fmt}，实际 {}",
                        e.to_lowercase()
                    ),
                ))
            }
        }
        let dir = safe_input_path(&self.options().cwd, output.trim())?;
        std::fs::create_dir_all(&dir)
            .map_err(|e| DtError::api(format!("创建白板导出目录失败: {e}")))?;
        let target = dir.join(&name);
        if target.exists() {
            return Err(verr(format!("目标文件已存在：{}", target.display())));
        }
        let bytes = reqwest::get(url)
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| DtError::api(format!("下载白板导出文件失败: {e}")))?
            .bytes()
            .await
            .map_err(|e| DtError::api(format!("下载白板导出文件失败: {e}")))?;
        let sig: &[u8] = if fmt == "pdf" {
            b"%PDF-"
        } else {
            b"\x89PNG\r\n\x1a\n"
        };
        if !bytes.starts_with(sig) {
            return Err(DtError::api(format!(
                "下载白板导出文件失败: 白板导出文件为空、截断或不是有效的 {fmt} 文件"
            )));
        }
        let tmp = dir.join(format!(".{name}.part"));
        std::fs::write(&tmp, &bytes)
            .map_err(|e| DtError::api(format!("写入白板导出文件失败: {e}")))?;
        std::fs::rename(&tmp, &target)
            .map_err(|e| DtError::api(format!("写入白板导出文件失败: {e}")))?;
        Ok(json!({
            "success": true, "jobId": job, "status": "SUCCESS", "exportFormat": fmt,
            "fileName": name, "outputPath": target.display().to_string(), "size": bytes.len(),
            "logId": s_of(res, "logId"),
        }))
    }

    /// 用 OpenNodes 内容创建独立白板（dws `whiteboard create-with-content`）。
    ///
    /// dws 要求先 `whiteboard render` 预览并获用户确认；`expected_source_digest` 锁定确认过的内容。
    /// dry_run 返回 `{name, requestId, sourceBytes, nodeCount, sourceDigest, executed:false, dryRun:true}`。
    pub async fn whiteboard_create_with_content(&self, o: WhiteboardCreateOptions) -> ApiResult {
        let tool = core::STANDALONE_CREATE_TOOL;
        let prep = (|| {
            let name = req_t(&o.name, "name")?;
            let rid = o.request_id.trim().to_string();
            core::validate_create_request_id(&rid)?;
            let raw = o.source.trim();
            if raw.is_empty() {
                return Err(verr("source is required"));
            }
            let text = if raw.starts_with('{') {
                raw.to_string()
            } else {
                let p = safe_input_path(&self.options().cwd, raw)?;
                std::fs::read_to_string(&p).map_err(|_| {
                    verr(format!(
                        "--source 既不是 OpenNodes JSON，也无法读取为文件 {raw:?}"
                    ))
                })?
            };
            let v: Value = serde_json::from_str(&text)
                .map_err(|e| verr(format!("--source 不是合法 OpenNodes V1 JSON: {e}")))?;
            let wrapped = if v.get("source").is_some() {
                text
            } else {
                format!("{{\"source\":{text}}}")
            };
            let parsed = core::parse_source(&wrapped)?;
            let src = json!({
                "schemaVersion": "1.0", "catalogVersion": "dml-v1",
                "nodes": parsed.nodes.iter().cloned().map(Value::Object).collect::<Vec<_>>(),
            });
            let src_json = src.to_string();
            let digest = core::canonical_source_digest(&parsed.nodes);
            if let Some(e) = o
                .expected_source_digest
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if !crate::util::static_regex!(r"^sha256:[0-9a-fA-F]{64}$").is_match(e)
                {
                    return Err(verr(
                        "--expected-source-digest 必须是 sha256:<64位十六进制> 格式",
                    ));
                }
                if !e.eq_ignore_ascii_case(&digest) {
                    return Err(verr("--source 已不同于 whiteboard render 预览时的内容"));
                }
            }
            let mut a = Obj::new();
            a.insert("name".into(), json!(name));
            a.insert("source".into(), json!(src_json));
            put_t(&mut a, "folderId", o.folder.as_deref());
            put_t(&mut a, "workspaceId", o.workspace.as_deref());
            a.insert("requestId".into(), json!(rid));
            Ok((a, digest, parsed.nodes.len(), src_json.len()))
        })();
        let (args, digest, count, bytes) = match prep {
            Ok(x) => x,
            Err(e) => return fail(SERVER, tool, e),
        };
        let rid = s_of(&args, "requestId");
        let mut r = self
            .write(
                WriteMeta::new("创建白板").to(json!({ "name": args["name"] })),
                SERVER,
                tool,
                Ok(Value::Object(args.clone())),
            )
            .await;
        if r.dry_run {
            let mut p = Obj::new();
            p.insert("name".into(), args["name"].clone());
            p.insert("requestId".into(), json!(rid));
            p.insert("sourceBytes".into(), json!(bytes));
            p.insert("nodeCount".into(), json!(count));
            p.insert("sourceDigest".into(), json!(digest));
            p.insert("executed".into(), json!(false));
            p.insert("dryRun".into(), json!(true));
            for k in ["folderId", "workspaceId"] {
                if let Some(v) = args.get(k) {
                    p.insert(k.into(), v.clone());
                }
            }
            r.data = Some(Value::Object(p));
            return r;
        }
        if !r.ok || r.already_sent {
            return r;
        }
        let resp = r.data.clone().unwrap_or(Value::Null);
        let res = (|| {
            if let Some(s) = resp.get("success") {
                if s != &Value::Bool(true) {
                    return Err("success must be true".to_string());
                }
            }
            let mut m = unwrap_result(&resp);
            if s_of(&m, "nodeId").is_empty() {
                return Err("response missing nodeId".into());
            }
            let got = s_of(&m, "requestId");
            if got.is_empty() {
                return Err("response missing requestId".into());
            }
            if got != rid {
                return Err(format!(
                    "response requestId {got:?} does not match request {rid:?}"
                ));
            }
            let rev = match m.get("revision") {
                None => return Err("response missing revision".into()),
                Some(Value::Number(n)) => n.to_string(),
                Some(Value::String(s)) => s.trim().to_string(),
                Some(_) => return Err("revision must be a non-negative integer".into()),
            };
            match rev.parse::<i64>() {
                Ok(n) if n >= 0 => {
                    m.insert("revision".into(), json!(n));
                }
                _ => {
                    return Err(format!(
                        "revision must be a non-negative integer, got {rev:?}"
                    ))
                }
            }
            if let Some(ct) = m.get("contentType") {
                if ct.as_str().is_none_or(|c| c.trim().to_uppercase() != "WBD") {
                    return Err(format!("unexpected contentType {ct}"));
                }
            }
            for f in ["requestedContentApplied", "requestMatched"] {
                if m.get(f).is_some_and(|v| v != &Value::Bool(true)) {
                    return Err(format!("{f} must be true when present"));
                }
            }
            m.insert("sourceDigest".into(), json!(digest));
            Ok(Value::Object(m))
        })();
        match res {
            Ok(v) => {
                r.data = Some(v);
                r
            }
            Err(m) => set_err(
                r,
                rerr(
                    "invalid_create_receipt",
                    format!("独立白板创建回执无效：{m}"),
                ),
                None,
            ),
        }
    }

    /* ---------------- 模板 ---------------- */

    /// 把独立白板保存为模板（dws `whiteboard template personal|team save`）。
    /// `language` 默认 `zh_CN`；team 可选 `template_workspace`。public 不支持保存。
    pub async fn whiteboard_template_save(
        &self,
        scope: TemplateScope,
        node: &str,
        name: &str,
        language: Option<&str>,
        request_id: &str,
        template_workspace: Option<&str>,
    ) -> ApiResult {
        let tool = match scope {
            TemplateScope::Personal => "save_personal_whiteboard_tpl",
            TemplateScope::Team => "save_team_whiteboard_tpl",
            TemplateScope::Public => {
                return fail(
                    SERVER,
                    "save_team_whiteboard_tpl",
                    verr("公共模板不支持保存"),
                )
            }
        };
        let args = (|| {
            let mut a = Obj::new();
            a.insert("sourceNodeId".into(), json!(req_t(node, "node")?));
            a.insert("name".into(), json!(req_t(name, "name")?));
            let lang = language
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("zh_CN");
            a.insert("language".into(), json!(lang));
            core::validate_create_request_id(request_id)?;
            a.insert("requestId".into(), json!(request_id.trim()));
            if scope == TemplateScope::Team {
                put_t(&mut a, "templateWorkspaceId", template_workspace);
            }
            Ok(a)
        })();
        let args = match args {
            Ok(a) => a,
            Err(e) => return fail(SERVER, tool, e),
        };
        let mut r = self
            .write(
                WriteMeta::new("保存白板模板").to(json!({ "nodeId": args["sourceNodeId"] })),
                SERVER,
                tool,
                Ok(Value::Object(args.clone())),
            )
            .await;
        if !r.ok || r.dry_run || r.already_sent {
            return r;
        }
        let m = unwrap_result(r.data.as_ref().unwrap_or(&Value::Null));
        let check = (|| {
            if s_of(&m, "templateId").is_empty() {
                return Err("response missing templateId".to_string());
            }
            let got = s_of(&m, "requestId");
            if !got.is_empty() && got != s_of(&args, "requestId") {
                return Err(format!("response requestId {got:?} does not match request"));
            }
            let sc = s_of(&m, "scope");
            if !sc.is_empty() && sc != scope.as_str() {
                return Err(format!(
                    "response scope {sc:?} does not match {:?}",
                    scope.as_str()
                ));
            }
            if scope == TemplateScope::Team {
                let tw = s_of(&m, "templateWorkspaceId");
                if tw.is_empty() {
                    return Err("team save response missing templateWorkspaceId".into());
                }
                let want = s_of(&args, "templateWorkspaceId");
                if !want.is_empty() && tw != want {
                    return Err("response templateWorkspaceId does not match request".into());
                }
            }
            Ok(())
        })();
        match check {
            Ok(()) => {
                r.data = Some(Value::Object(m));
                r
            }
            Err(e) => set_err(
                r,
                rerr("invalid_template_result", format!("{tool}: {e}")),
                None,
            ),
        }
    }

    /// 查询白板模板（dws `whiteboard template personal|team|public list`）。
    /// 返回 `{scope, templates, query?, nextCursor?, hasMore}`；`page_all` 时按 `nextCursor` 翻页直到耗尽。
    pub async fn whiteboard_template_list(
        &self,
        scope: TemplateScope,
        o: WhiteboardTemplateListOptions,
    ) -> ApiResult {
        let tool = match scope {
            TemplateScope::Personal => "list_personal_whiteboard_tpls",
            TemplateScope::Team => "list_team_whiteboard_tpls",
            TemplateScope::Public => "list_public_whiteboard_tpls",
        };
        match self.wb_template_list(scope, tool, o).await {
            Ok(v) => done(SERVER, tool, v),
            Err(e) => fail(SERVER, tool, e),
        }
    }

    async fn wb_template_list(
        &self,
        scope: TemplateScope,
        tool: &str,
        o: WhiteboardTemplateListOptions,
    ) -> DtResult<Value> {
        let limit = o.limit.unwrap_or(20);
        if !(1..=50).contains(&limit) {
            return Err(verr("--limit 必须在 1 到 50 之间"));
        }
        if let Some(c) = o.cursor.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if c.parse::<i64>().map_or(true, |n| n < 0) {
                return Err(verr(format!("--cursor {c:?} 必须是非负十进制整数")));
            }
        }
        if o.max_pages.is_some() && !o.page_all {
            return Err(verr("--max-pages 只能与 --page-all 一起使用"));
        }
        let max_pages = o.max_pages.unwrap_or(10);
        if !(1..=100).contains(&max_pages) {
            return Err(verr("--max-pages 必须在 1 到 100 之间"));
        }
        let mut base = Obj::new();
        if scope == TemplateScope::Team {
            base.insert(
                "templateWorkspaceId".into(),
                json!(req_t(
                    o.template_workspace.as_deref().unwrap_or(""),
                    "template-workspace"
                )?),
            );
        }
        let query = o.query.as_deref().unwrap_or("").trim().to_string();
        base.insert("query".into(), json!(query));
        base.insert("maxResults".into(), json!(limit));
        let mut cursor = o.cursor.clone().unwrap_or_default().trim().to_string();
        let mut all: Vec<Value> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let pages = if o.page_all { max_pages } else { 1 };
        let mut next = String::new();
        let mut has_more = false;
        for _ in 0..pages {
            let mut a = base.clone();
            if !cursor.is_empty() {
                a.insert("nextCursor".into(), json!(cursor));
            }
            let resp = self.caller().call(SERVER, tool, Value::Object(a)).await?;
            let m = unwrap_result(&resp);
            let Some(Value::Array(items)) = m.get("templates") else {
                return Err(rerr(
                    "invalid_template_result",
                    format!("{tool}: response templates must be an array"),
                ));
            };
            for (i, it) in items.iter().enumerate() {
                let Some(t) = it.as_object() else {
                    return Err(rerr(
                        "invalid_template_result",
                        format!("{tool}: templates[{i}] must be an object"),
                    ));
                };
                if s_of(t, "templateId").is_empty() {
                    return Err(rerr(
                        "invalid_template_result",
                        format!("{tool}: templates[{i}] missing templateId"),
                    ));
                }
                let sc = s_of(t, "scope");
                if !sc.is_empty() && sc != scope.as_str() {
                    return Err(rerr(
                        "invalid_template_result",
                        format!(
                            "{tool}: templates[{i}] scope {sc:?} does not match {:?}",
                            scope.as_str()
                        ),
                    ));
                }
            }
            all.extend(items.iter().cloned());
            next = non_empty_str(m.get("nextCursor")).unwrap_or_else(|| s_of(&m, "nextCursor"));
            has_more = m.get("hasMore") == Some(&Value::Bool(true));
            if has_more && next.is_empty() {
                return Err(rerr(
                    "invalid_template_result",
                    format!("{tool}: hasMore=true requires nextCursor"),
                ));
            }
            if !has_more || !o.page_all {
                break;
            }
            if next == cursor || !seen.insert(next.clone()) {
                return Err(rerr(
                    "invalid_template_result",
                    format!("{tool}: pagination did not advance"),
                ));
            }
            cursor = next.clone();
        }
        if o.page_all && has_more {
            return Err(rerr(
                "invalid_template_result",
                format!("{tool}: 分页在 --max-pages={max_pages} 内未耗尽，nextCursor={next}"),
            ));
        }
        let mut out = Obj::new();
        out.insert("scope".into(), json!(scope.as_str()));
        out.insert("templates".into(), Value::Array(all));
        if !query.is_empty() {
            out.insert("query".into(), json!(query));
        }
        out.insert("hasMore".into(), json!(has_more));
        if !next.is_empty() {
            out.insert("nextCursor".into(), json!(next));
        }
        Ok(Value::Object(out))
    }

    /// 从模板创建独立白板（dws `whiteboard template personal|team|public create`）。
    pub async fn whiteboard_template_create(
        &self,
        scope: TemplateScope,
        o: WhiteboardTemplateCreateOptions,
    ) -> ApiResult {
        let tool = match scope {
            TemplateScope::Personal => "apply_personal_whiteboard_tpl",
            TemplateScope::Team => "apply_team_whiteboard_tpl",
            TemplateScope::Public => "apply_public_whiteboard_tpl",
        };
        let args = (|| {
            let mut a = Obj::new();
            if scope == TemplateScope::Team {
                a.insert(
                    "templateWorkspaceId".into(),
                    json!(req_t(
                        o.template_workspace.as_deref().unwrap_or(""),
                        "template-workspace"
                    )?),
                );
            }
            a.insert(
                "templateId".into(),
                json!(req_t(&o.template_id, "template-id")?),
            );
            put_t(&mut a, "name", o.name.as_deref());
            put_t(&mut a, "folderId", o.folder.as_deref());
            put_t(&mut a, "workspaceId", o.workspace.as_deref());
            core::validate_create_request_id(&o.request_id)?;
            a.insert("requestId".into(), json!(o.request_id.trim()));
            Ok(a)
        })();
        let args = match args {
            Ok(a) => a,
            Err(e) => return fail(SERVER, tool, e),
        };
        let mut r = self
            .write(
                WriteMeta::new("从模板创建白板").to(json!({ "templateId": args["templateId"] })),
                SERVER,
                tool,
                Ok(Value::Object(args.clone())),
            )
            .await;
        if !r.ok || r.dry_run || r.already_sent {
            return r;
        }
        let m = unwrap_result(r.data.as_ref().unwrap_or(&Value::Null));
        let check = (|| {
            let got = s_of(&m, "templateId");
            if !got.is_empty() && got != s_of(&args, "templateId") {
                return Err(format!(
                    "response templateId {got:?} does not match request"
                ));
            }
            let sc = s_of(&m, "templateScope");
            if !sc.is_empty() && sc != scope.as_str() {
                return Err(format!(
                    "response templateScope {sc:?} does not match {:?}",
                    scope.as_str()
                ));
            }
            let tw = s_of(&m, "templateWorkspaceId");
            if !tw.is_empty()
                && args.contains_key("templateWorkspaceId")
                && tw != s_of(&args, "templateWorkspaceId")
            {
                return Err("response templateWorkspaceId does not match request".into());
            }
            if m.get("verified").is_some_and(|v| v != &Value::Bool(true)) {
                return Err("verified must be true when present".into());
            }
            Ok(())
        })();
        match check {
            Ok(()) => {
                r.data = Some(Value::Object(m));
                r
            }
            Err(e) => set_err(
                r,
                rerr("invalid_template_result", format!("{tool}: {e}")),
                None,
            ),
        }
    }
}
