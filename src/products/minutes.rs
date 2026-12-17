//! dws `minutes` 产品（AI 听记）的原生移植：列表 / 搜索、摘要、逐字稿、关键词、行动项、录音控制、
//! 上传、思维导图、发言人、热词、文字替换、成员权限、标签、语音备忘、纪要模板、下载与归档导出。
//!
//! 移植自 dws `internal/helpers/minutes.go`（原子命令 `minutes list mine`、`minutes get info` …）与
//! `internal/shortcut/minutes/*.go`、`internal/shortcut/minutesdata/*.go`（快捷命令 `minutes +xxx`，
//! 带严格响应校验、写后读回、分页完整性与恢复句柄）。两边语义相同的命令合并成一个方法
//! （按快捷命令的严格校验实现）；语义不同的（如 `update title` 与 `+update`）各自一个方法。
//! 每个方法注释第一行标了对应的 dws 命令。
//!
//! 写操作走 [`DingTalkBot::write`]（受 dry_run 控制、写日志）；读操作不受 dry_run 影响。
//! 快捷命令在 dry_run 下与 dws `--dry-run` 一样只返回执行计划（`data.executed=false`），不访问远端。
//! 本地文件（上传的音视频、下载 / 导出目标）都限制在 [`BotOptions::cwd`](crate::bot::BotOptions::cwd) 内。

mod data;
mod export;

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::{files, DtError, DtResult, ErrorKind};
use crate::products::oa::common::parse_flex_millis;
use data::{bad, result_obj, task_uuid, Page};

const P: &str = "minutes";
/// 听记指令工具在网关上的注册名（中文；旧英文名 `execute_listening_note_command` 已不存在）。
pub const RECORD_TOOL: &str = "执行听记指令-发起AI听记录音";
const LIST_TOOL: &str = "list_by_keyword_and_time_range";
/// dws `minutesWorkflowArtifacts`。
pub const ARTIFACTS: [&str; 5] = ["basic", "summary", "keywords", "transcript", "todos"];
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/* ------------------------------------------------------------------ */
/* 选项                                                                */
/* ------------------------------------------------------------------ */

/// `minutes list mine|shared|all` / `+list-mine|+list-shared|+list-all` 选项。
#[derive(Debug, Clone, Default)]
pub struct MinutesListOptions {
    /// 关键字筛选（`keyword`）
    pub query: Option<String>,
    /// 每页条数（`maxResults`，默认 10，必须 > 0）
    pub limit: Option<i64>,
    /// 分页 token（`nextToken`，首页留空）；`list_all` 时不能与 `page_all` 同用
    pub cursor: Option<String>,
    /// 创建时间下限（原子命令的 `--start`：ISO-8601 / 毫秒 / 秒等，无时区按东八区 → `createTimeStart`）
    pub start: Option<String>,
    /// 创建时间上限（`createTimeEnd`）
    pub end: Option<String>,
    /// 自动读取全部分页；`list_all` 时分别追完 mine / shared 并按 taskUuid 合并
    pub page_all: bool,
    /// 自动翻页安全上限（默认 100，必须 > 0）
    pub page_limit: Option<i64>,
}

/// `minutes +search` 选项。`query` / `start` / `end` 至少一个。
#[derive(Debug, Clone, Default)]
pub struct MinutesSearchOptions {
    /// 标题关键词；返回前会再做一次不区分大小写的包含过滤
    pub query: Option<String>,
    /// 范围：`mine` / `shared` / `all`（默认 all）
    pub scope: Option<String>,
    /// 开始时间，严格 RFC3339
    pub start: Option<String>,
    /// 结束时间，严格 RFC3339，不能早于 start
    pub end: Option<String>,
    /// 每页条数（默认 20）
    pub limit: Option<i64>,
    /// 起始 nextToken
    pub cursor: Option<String>,
    /// 自动读取全部页
    pub page_all: bool,
    /// 自动翻页安全上限（默认 100）
    pub page_limit: Option<i64>,
}

/// `minutes +download` 选项。
#[derive(Debug, Clone, Default)]
pub struct MinutesDownloadOptions {
    /// taskUuid 列表（逗号分隔也可），去重后 1..=50 个
    pub ids: Vec<String>,
    /// 只返回临时签名 URL，不下载
    pub url_only: bool,
    /// 单个目标的输出路径（工作目录内相对路径）；批量时不能用
    pub output: Option<String>,
    /// 批量下载目录（默认 `minutes-downloads`）
    pub output_dir: Option<String>,
}

/// `minutes upload create` / `upload create-and-notify` 选项（只建上传会话，不传文件）。
#[derive(Debug, Clone, Default)]
pub struct MinutesUploadCreateOptions {
    /// 文件名（含后缀，必填），如 `meeting.mp4`
    pub file_name: String,
    /// 文件大小（字节，必须 > 0）
    pub file_size: i64,
    /// 听记标题（不传时服务端用文件名去掉后缀）
    pub title: Option<String>,
    /// 纪要模板 ID（`minutesOption.templateId`）
    pub template_id: Option<String>,
    /// ASR 源语言（`minutesOption.inputLanguage`）
    pub input_language: Option<String>,
}

/// `minutes +upload` / `+upload-and-notify` 选项。
#[derive(Debug, Clone, Default)]
pub struct MinutesUploadOptions {
    /// 本地音视频文件（工作目录内相对路径，必填，非空普通文件）
    pub file: String,
    /// 听记标题
    pub title: Option<String>,
    /// 纪要模板 ID
    pub template_id: Option<String>,
    /// ASR 输入语言
    pub input_language: Option<String>,
    /// 兼容入口（仅 `+upload`）：上传后推送闪记卡片；`+upload-and-notify` 总是推送
    pub enable_message_card: Option<bool>,
    /// 等待服务端确认上传完成的秒数（默认 90）
    pub complete_timeout: Option<i64>,
    /// complete 重试间隔秒数（默认 2）
    pub poll_interval: Option<i64>,
}

/// `minutes +upload-and-analyze` 选项。`file` 与 `resume_id` 二选一。
#[derive(Debug, Clone, Default)]
pub struct MinutesUploadAndAnalyzeOptions {
    /// 本地音视频文件（工作目录内相对路径）
    pub file: Option<String>,
    /// 先前已成功上传的 taskUuid：只恢复分析、不重复上传
    pub resume_id: Option<String>,
    /// 听记标题
    pub title: Option<String>,
    /// 纪要模板 ID
    pub template_id: Option<String>,
    /// ASR 输入语言
    pub input_language: Option<String>,
    /// 兼容入口：上传后推送闪记卡片
    pub enable_message_card: Option<bool>,
    /// 上传 complete 超时秒数（默认 90）
    pub complete_timeout: Option<i64>,
    /// 轮询间隔秒数（默认 3）
    pub poll_interval: Option<i64>,
    /// 等待分析产物秒数（默认 180）
    pub wait_timeout: Option<i64>,
    /// 等待的产物（basic / summary / keywords / transcript / todos，默认全部）
    pub artifacts: Vec<String>,
    /// 逐字稿翻页上限（默认 100）
    pub page_limit: Option<i64>,
    /// 继续创建并等待思维导图
    pub mindmap: bool,
    /// 继续创建并等待发言人总结
    pub speaker_insights: bool,
}

/// `minutes +record-wrap-up` 选项。
#[derive(Debug, Clone, Default)]
pub struct MinutesRecordWrapUpOptions {
    /// 正在录制的听记 taskUuid（必填）
    pub id: String,
    /// 停止后等待的产物（默认全部）
    pub artifacts: Vec<String>,
    /// 等待产物秒数（默认 90）
    pub wait_timeout: Option<i64>,
    /// 轮询间隔秒数（默认 3）
    pub poll_interval: Option<i64>,
    /// 逐字稿翻页上限（默认 100）
    pub page_limit: Option<i64>,
}

/// `minutes +mindmap` / `+speaker-insights` 的轮询选项。
#[derive(Debug, Clone, Default)]
pub struct MinutesPollOptions {
    /// 听记 taskUuid（必填）
    pub id: String,
    /// 等待秒数（+mindmap 默认 90，+speaker-insights 默认 180）
    pub timeout: Option<i64>,
    /// 轮询间隔秒数（默认 3）
    pub interval: Option<i64>,
    /// 只继续轮询，不重复创建任务
    pub resume: bool,
    /// （仅 +speaker-insights）先前 create 返回的异步 taskId，恢复时用于追踪
    pub task_id: Option<String>,
}

/// `minutes speaker replace` / `+speaker-replace` 选项。
#[derive(Debug, Clone, Default)]
pub struct MinutesSpeakerReplaceOptions {
    /// 听记 taskUuid（必填）
    pub id: String,
    /// 源发言人昵称（必填）
    pub from: String,
    /// 目标发言人昵称（必填）
    pub to: String,
    /// 目标发言人钉钉 UID（可选）
    pub target_uid: Option<String>,
    /// （仅 +speaker-replace）逐字稿预检翻页上限（默认 100）
    pub page_limit: Option<i64>,
}

/// `minutes permission add` 选项。`member_uids` 与 `member_staff_ids` 必须且只能给一个。
#[derive(Debug, Clone, Default)]
pub struct MinutesPermissionAddOptions {
    /// 听记 taskUuid 列表（必填）
    pub ids: Vec<String>,
    /// 成员钉钉 UID 列表
    pub member_uids: Vec<String>,
    /// 组织内成员 staffId 列表（保留前导零）
    pub member_staff_ids: Vec<String>,
    /// 权限类型（必填）：0=管理员, 1=所有者, 2=可编辑, 3=可查看/下载, 4=仅查看
    pub policy: Option<i64>,
    /// 是否覆盖已有权限（`coverPermission`，以字符串 "true"/"false" 发送）
    pub cover: Option<bool>,
    /// 权限子模块：OrigContent / Summary / Analysis / Note
    pub sub_resources: Vec<String>,
}

/// `minutes +share` 选项。
#[derive(Debug, Clone, Default)]
pub struct MinutesShareOptions {
    /// 听记 taskUuid 列表，去重后 1..=50 个
    pub ids: Vec<String>,
    /// 成员钉钉 UID（与 `member_staff_ids` 二选一），去重后 1..=50 个
    pub member_uids: Vec<String>,
    /// 组织内成员 staffId（保留前导零）
    pub member_staff_ids: Vec<String>,
    /// 授予权限：`view` / `download` / `edit`（必填）
    pub permission: String,
    /// 覆盖已有权限
    pub cover: Option<bool>,
    /// 可选子资源：OrigContent / Summary / Analysis / Note
    pub sub_resources: Vec<String>,
    /// 成员失败策略：`stop`（默认，首错停止）/ `continue`
    pub failure_policy: Option<String>,
}

/// `minutes +unshare` 选项。
#[derive(Debug, Clone, Default)]
pub struct MinutesUnshareOptions {
    /// 听记 taskUuid 列表，去重后 1..=50 个
    pub ids: Vec<String>,
    /// 成员钉钉 UID，去重后 1..=50 个
    pub member_uids: Vec<String>,
    /// 成员失败策略：`stop`（默认）/ `continue`
    pub failure_policy: Option<String>,
}

/// `minutes +export-pack` 选项。
#[derive(Debug, Clone, Default)]
pub struct MinutesExportPackOptions {
    /// 听记 taskUuid（必填）
    pub id: String,
    /// 工作目录内的新归档目录（必填，已存在时拒绝）
    pub output: String,
    /// 要导出的产物（默认全部）
    pub artifacts: Vec<String>,
    /// 同时下载音视频到 `media/`
    pub include_media: bool,
    /// 逐字稿翻页上限（默认 100）
    pub page_limit: Option<i64>,
}

/// `minutes audio-memo list` 选项。
#[derive(Debug, Clone, Default)]
pub struct MinutesAudioMemoListOptions {
    /// 每页条数 1..=1000（`pageSize`，默认 200）
    pub max: Option<i64>,
    /// 翻页游标（上一页的 nextCursor，>= 0）
    pub cursor: Option<i64>,
    /// 开始时间（ISO-8601 等，发送为东八区 RFC3339；默认近一年由服务端决定）
    pub start: Option<String>,
    /// 结束时间
    pub end: Option<String>,
}

/// `minutes template update` 选项。`title` / `prompt` / `brief_intro` 至少一项。
#[derive(Debug, Clone, Default)]
pub struct MinutesTemplateUpdateOptions {
    /// 本人个人模板 templateKey（必填，不是系统 templateId）
    pub template_key: String,
    /// 新标题：非空白，最多 150 个 UTF-16 单元
    pub title: Option<String>,
    /// 新提示词：非空白，原样保留格式
    pub prompt: Option<String>,
    /// 新简介；显式空串也会发送（服务端保留旧值）
    pub brief_intro: Option<String>,
}

/// `minutes template set-default` 选项。`template_id` 与 `template_key` 必须且只能给一个。
#[derive(Debug, Clone, Default)]
pub struct MinutesSetDefaultTemplateOptions {
    /// 官方 templateId（不能是 `diy`）
    pub template_id: Option<String>,
    /// 本人个人模板 templateKey
    pub template_key: Option<String>,
    /// 校验系统模板目录时使用的语言区域（可选）
    pub locale: Option<String>,
}

/* ------------------------------------------------------------------ */
/* 工具函数                                                            */
/* ------------------------------------------------------------------ */

use crate::products::common::verr;

fn tool_at(tool: &str) -> Option<String> {
    Some(format!("{P}/{tool}"))
}

fn done(tool: &str, data: Value) -> ApiResult {
    ApiResult {
        ok: true,
        data: Some(data),
        tool: tool_at(tool),
        ..Default::default()
    }
}

fn fail(tool: &str, e: DtError) -> ApiResult {
    ApiResult {
        tool: tool_at(tool),
        ..ApiResult::err(&e)
    }
}

/// 失败但保留结构化结果（部分完成、恢复句柄等）。
fn fail_data(tool: &str, e: DtError, data: Value) -> ApiResult {
    ApiResult {
        data: Some(data),
        ..fail(tool, e)
    }
}

/// dws `minutesCompositeError`：快捷命令未完成，`error_code` = reason，`data` = 结构化结果。
fn composite_err(reason: &str) -> DtError {
    DtError::api("Minutes shortcut 未完成，详见结构化错误").with_code(reason)
}

fn composite(tool: &str, reason: &str, data: Value) -> ApiResult {
    fail_data(tool, composite_err(reason), data)
}

/// dws `minutesDryRunPayload`。
fn dry(tool: &str, operation: &str, mut plan: Map<String, Value>) -> ApiResult {
    plan.insert("operation".into(), json!(operation));
    plan.insert("dry_run".into(), json!(true));
    plan.insert("dryRun".into(), json!(true));
    plan.insert("preview_kind".into(), json!("preview_plan"));
    plan.insert("executed".into(), json!(false));
    ApiResult {
        ok: true,
        dry_run: true,
        data: Some(Value::Object(plan)),
        tool: tool_at(tool),
        ..Default::default()
    }
}

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

/// 写成功（非 dry_run、非重复）后校验 / 投影回执；失败时 `ok=false`，原始回执保留在 `data`。
fn post_write(mut r: ApiResult, f: impl FnOnce(&Value) -> DtResult<Value>) -> ApiResult {
    if !r.ok || r.dry_run || r.already_sent {
        return r;
    }
    let raw = r.data.clone().unwrap_or(Value::Null);
    match f(&raw) {
        Ok(v) => r.data = Some(v),
        Err(e) => {
            r.ok = false;
            r.error = Some(e.message.clone());
            r.error_code = e.code;
        }
    }
    r
}

fn required(v: &str, flag: &str) -> DtResult<String> {
    let t = v.trim();
    if t.is_empty() {
        Err(verr(format!("missing required flag: --{flag}")))
    } else {
        Ok(t.to_string())
    }
}

fn some_str(v: &Option<String>) -> Option<&str> {
    v.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

/// dws `parseCSVValues`：JSON 数组或逗号分隔；去空白、去引号、丢空项（不去重）。
fn csv_values(raw: &str) -> Vec<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return vec![];
    }
    let clean = |parts: Vec<String>| -> Vec<String> {
        parts
            .into_iter()
            .map(|p| p.trim().trim_matches(|c| c == '"' || c == '\'').to_string())
            .filter(|p| !p.is_empty())
            .collect()
    };
    let mut body = raw;
    if raw.starts_with('[') && raw.ends_with(']') {
        if let Ok(v) = serde_json::from_str::<Vec<String>>(raw) {
            return clean(v);
        }
        body = raw[1..raw.len() - 1].trim();
    }
    clean(body.split(',').map(str::to_string).collect())
}

fn csv_list(v: &[String]) -> Vec<String> {
    v.iter().flat_map(|s| csv_values(s)).collect()
}

/// dws `uniqueStrings` / `minutesIDs`：逗号拆分、去空白、去重（保持顺序）。
fn unique(v: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for s in v {
        for item in s.split(',') {
            let t = item.trim();
            if !t.is_empty() && seen.insert(t.to_string()) {
                out.push(t.to_string());
            }
        }
    }
    out
}

/// dws `stringDifference`：left - right，排序。
fn difference(left: &[String], right: &[String]) -> Vec<String> {
    let other: HashSet<&String> = right.iter().collect();
    let mut out: Vec<String> = left
        .iter()
        .filter(|x| !other.contains(x))
        .cloned()
        .collect();
    out.sort();
    out
}

fn positive(v: Option<i64>, default: i64) -> i64 {
    v.unwrap_or(default)
}

fn secs(n: i64) -> Duration {
    Duration::from_secs(n.max(0) as u64)
}

/// dws `minutesPollDeadlineReached`。
fn deadline_reached(deadline: Instant, interval: Duration) -> bool {
    Instant::now() + interval >= deadline
}

fn select_artifacts(v: &[String]) -> DtResult<Vec<String>> {
    if v.is_empty() {
        return Ok(ARTIFACTS.iter().map(|s| s.to_string()).collect());
    }
    let list = unique(v);
    if let Some(bad) = list.iter().find(|a| !ARTIFACTS.contains(&a.as_str())) {
        return Err(verr(format!(
            "--artifacts 取值 {bad:?} 无效，可选：{}",
            ARTIFACTS.join(", ")
        )));
    }
    Ok(list)
}

fn policy_of(permission: &str) -> Option<i64> {
    match permission {
        "edit" => Some(2),
        "download" => Some(3),
        "view" => Some(4),
        _ => None,
    }
}

use crate::products::common::utf16_len;

/// dws `minutesTimeRange`：严格 RFC3339；start 不能晚于 end。
fn rfc3339_range(start: &Option<String>, end: &Option<String>) -> DtResult<(i64, i64)> {
    let parse = |name: &str, raw: &Option<String>| -> DtResult<i64> {
        match raw.as_deref().filter(|s| !s.trim().is_empty()) {
            None => Ok(0),
            Some(s) => chrono::DateTime::parse_from_rfc3339(s)
                .map(|t| t.timestamp_millis())
                .map_err(|e| verr(format!("--{name} 必须是 RFC3339 时间: {e}"))),
        }
    };
    let s = parse("start", start)?;
    let e = parse("end", end)?;
    if s != 0 && e != 0 && s > e {
        return Err(verr("--start 不能晚于 --end"));
    }
    Ok((s, e))
}

/// 原子命令的时间范围（`parseISOTimeToMillis` + `validateTimeRange`）。
fn flex_range(
    start: &Option<String>,
    end: &Option<String>,
) -> DtResult<(Option<i64>, Option<i64>)> {
    let s = match some_str(start) {
        Some(v) => Some(parse_flex_millis("start", v)?),
        None => None,
    };
    let e = match some_str(end) {
        Some(v) => Some(parse_flex_millis("end", v)?),
        None => None,
    };
    if let (Some(a), Some(b)) = (s, e) {
        if b <= a {
            return Err(verr("--end must be after --start"));
        }
    }
    Ok((s, e))
}

/// dws `missingMarkdownImages`：原纪要里的 Markdown 图片引用在新纪要里必须仍然存在。
fn missing_markdown_images(before: &str, after: &str) -> Vec<String> {
    let re = crate::util::static_regex!(r"!\[[^\]]*\]\(([^)]+)\)");
    let remaining: HashSet<&str> = re
        .captures_iter(after)
        .map(|c| c.get(1).unwrap().as_str())
        .collect();
    let mut missing: Vec<String> = re
        .captures_iter(before)
        .map(|c| c.get(1).unwrap().as_str())
        .filter(|u| !remaining.contains(u))
        .map(str::to_string)
        .collect();
    missing.sort();
    missing
}

/// dws `speakerCounts`：每个段落里出现过的发言人昵称计数（递归查找昵称字段）。
fn speaker_counts(paragraphs: &[Value]) -> std::collections::HashMap<String, usize> {
    fn visit(v: &Value, seen: &mut HashSet<String>) {
        match v {
            Value::Object(m) => {
                for k in ["speakerNick", "nickName", "nickname", "subSpeakerNickname"] {
                    if let Some(Value::String(s)) = m.get(k) {
                        if !s.trim().is_empty() {
                            seen.insert(s.trim().to_string());
                        }
                    }
                }
                m.values().for_each(|c| visit(c, seen));
            }
            Value::Array(a) => a.iter().for_each(|c| visit(c, seen)),
            _ => {}
        }
    }
    let mut counts = std::collections::HashMap::new();
    for p in paragraphs {
        let mut seen = HashSet::new();
        visit(p, &mut seen);
        for n in seen {
            *counts.entry(n).or_insert(0) += 1;
        }
    }
    counts
}

/// dws `mediaExtension`：URL 路径的扩展名（小写，过长则空）。
fn media_extension(raw: &str) -> String {
    let Ok(u) = url::Url::parse(raw) else {
        return String::new();
    };
    let ext = Path::new(u.path())
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    if ext.len() > 10 {
        String::new()
    } else {
        ext
    }
}

/// dws `minutesTagIDs`：原始 1..=20 项、无空白项，去首尾 ASCII 空白后按首次出现顺序去重。
fn tag_ids(raw: &[String]) -> DtResult<Vec<String>> {
    let joined = raw.join(",");
    if joined.is_empty() {
        return Err(verr("--tag-ids须是有效的逗号分隔ID列表"));
    }
    if joined.contains('\n') || joined.contains('\r') {
        return Err(verr("--tag-ids只接受一行逗号分隔ID列表"));
    }
    let values: Vec<&str> = joined.split(',').collect();
    if values.is_empty() || values.len() > 20 {
        return Err(verr("--tag-ids原始数量必须在1-20项之间"));
    }
    let mut out: Vec<String> = Vec::new();
    for (i, v) in values.iter().enumerate() {
        if v.trim().is_empty() {
            return Err(verr("--tag-ids包含空白项"));
        }
        let t = v.trim_matches(|c: char| (c as u32) <= 0x20);
        if t.is_empty() {
            return Err(verr(format!("--tag-ids第{}项为空白", i + 1)));
        }
        if !out.iter().any(|x| x == t) {
            out.push(t.to_string());
        }
    }
    Ok(out)
}

fn template_title_ok(t: &str) -> DtResult<()> {
    if t.trim().is_empty() || utf16_len(t) > 150 {
        return Err(verr("--title必须非空白且不超过150个UTF-16单元"));
    }
    Ok(())
}

fn template_prompt_ok(p: &str) -> DtResult<()> {
    if p.trim().is_empty() {
        return Err(verr("--prompt必须非空白；内容不能截断"));
    }
    Ok(())
}

/* ---------------- 模板 / 标签 工具的 ServiceResult 校验 ---------------- */

/// dws `minutesMCPInvalidResult`。
fn mcp_invalid(tool: &str, msg: &str, receipt: Value, r: ApiResult) -> ApiResult {
    let code = if tool.starts_with("list_") {
        "malformed_tool_response"
    } else {
        "write_outcome_unknown"
    };
    ApiResult {
        ok: false,
        error: Some(msg.to_string()),
        error_code: Some(code.into()),
        data: Some(json!({ "receipt": receipt })),
        ..r
    }
}

fn nonblank(m: &Map<String, Value>, k: &str) -> bool {
    m.get(k)
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
}

fn version_ok(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::Number(n)) if n.as_u64().is_some() || n.as_i64().is_some_and(|i| i >= 0))
}

/// dws `callMinutesMCPResult`：模板 / 标签工具要求 `{success:true, result:{...}}`，并按工具校验回执。
fn mcp_project(tool: &str, args: &Value, r: ApiResult) -> ApiResult {
    if !r.ok || r.dry_run || r.already_sent {
        return r;
    }
    let env = r.data.clone().unwrap_or(Value::Null);
    if env.get("success") != Some(&Value::Bool(true)) {
        return mcp_invalid(tool, "响应缺少成功的ServiceResult", env, r);
    }
    let Some(d) = result_obj(&env).cloned() else {
        return mcp_invalid(tool, "ServiceResult缺少result对象", env, r);
    };
    let receipt = Value::Object(d.clone());
    if tool == "list_system_templates" || tool == "list_custom_templates" {
        let Some(items) = d.get("items").and_then(Value::as_array) else {
            return mcp_invalid(tool, "items必须为数组", receipt, r);
        };
        let Some(has_more) = d.get("hasMore").and_then(Value::as_bool) else {
            return mcp_invalid(tool, "hasMore必须为布尔值", receipt, r);
        };
        let next = match d.get("nextToken") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.clone(),
            Some(_) => return mcp_invalid(tool, "nextToken必须为字符串或null", receipt, r),
        };
        let prev = args.get("nextToken").and_then(Value::as_str);
        if (has_more && (next.trim().is_empty() || prev == Some(next.as_str())))
            || (!has_more && !next.is_empty())
        {
            return mcp_invalid(tool, "分页游标缺失、未前进或与hasMore矛盾", receipt, r);
        }
        for it in items {
            let Some(m) = it.as_object().filter(|m| nonblank(m, "title")) else {
                return mcp_invalid(tool, "模板条目或标题无效", receipt, r);
            };
            if tool == "list_system_templates" {
                if !nonblank(m, "templateId") || !m.get("brief").is_some_and(Value::is_string) {
                    return mcp_invalid(tool, "系统模板标识或简介无效", receipt, r);
                }
            } else if !nonblank(m, "templateKey")
                || !nonblank(m, "prompt")
                || !version_ok(m.get("version"))
            {
                return mcp_invalid(tool, "个人模板标识、提示词或版本无效", receipt, r);
            }
        }
        let mut out = json!({ "items": items, "count": items.len(), "hasMore": has_more });
        if !next.is_empty() {
            out["nextToken"] = json!(next);
        }
        return ApiResult {
            data: Some(out),
            ..r
        };
    }
    if tool == "add_tags_to_minutes" || tool == "remove_tags_from_minutes" {
        return tag_relation(tool, &d, args, r);
    }
    if let Err(msg) = validate_mcp_write(tool, &d, args) {
        return mcp_invalid(tool, &msg, receipt, r);
    }
    let mut d = d;
    if tool == "delete_custom_template" && !d.contains_key("wasDefault") {
        d.insert("wasDefault".into(), Value::Null);
    }
    if tool == "set_default_template" && !d.contains_key("templateKey") {
        d.insert("templateKey".into(), Value::Null);
    }
    ApiResult {
        data: Some(Value::Object(d)),
        ..r
    }
}

/// dws `validateMinutesMCPWrite`。
fn validate_mcp_write(tool: &str, d: &Map<String, Value>, args: &Value) -> Result<(), String> {
    if d.get("success") != Some(&Value::Bool(true)) {
        return Err("业务回执未确认success=true".into());
    }
    let same = |k: &str| d.get(k) == args.get(k);
    match tool {
        "create_custom_template" | "update_custom_template" => {
            if !nonblank(d, "templateKey") || !nonblank(d, "title") || !version_ok(d.get("version"))
            {
                return Err("模板标识、标题或版本无效".into());
            }
            if tool == "update_custom_template" && !same("templateKey") {
                return Err("返回模板与请求不一致".into());
            }
        }
        "delete_custom_template" => {
            if !nonblank(d, "templateKey") || !same("templateKey") {
                return Err("返回模板与请求不一致".into());
            }
            if !matches!(
                d.get("wasDefault"),
                None | Some(Value::Null) | Some(Value::Bool(_))
            ) {
                return Err("wasDefault必须为布尔值或null".into());
            }
        }
        "set_default_template" => {
            if let Some(key) = args.get("templateKey") {
                if d.get("templateId") != Some(&json!("diy")) || d.get("templateKey") != Some(key) {
                    return Err("个人默认模板与请求不一致".into());
                }
            } else if !matches!(d.get("templateKey"), None | Some(Value::Null))
                || !same("templateId")
            {
                return Err("系统默认模板回执无效，templateKey必须为null".into());
            }
        }
        "create_minutes_tag" => {
            if !nonblank(d, "tagId") || !nonblank(d, "displayName") {
                return Err("创建标签回执缺少tagId或实际displayName".into());
            }
        }
        "delete_minutes_tag" => {
            if !nonblank(d, "tagId") || !same("tagId") {
                return Err("返回标签与请求不一致".into());
            }
        }
        _ => return Err("未声明的听记写工具".into()),
    }
    Ok(())
}

/// dws `minutesMCPTagRelation`：逐项结果必须与去重请求同序；部分完成时 `ok=false`，`data` 为分项台账。
fn tag_relation(tool: &str, d: &Map<String, Value>, args: &Value, r: ApiResult) -> ApiResult {
    let receipt = Value::Object(d.clone());
    let ids: Vec<String> = args
        .get("tagIds")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let items = d.get("results").and_then(Value::as_array);
    let success = d.get("success").and_then(Value::as_bool);
    let (Some(items), Some(success)) = (items, success) else {
        return mcp_invalid(tool, "标签回执缺少逐项结果或目标不一致", receipt, r);
    };
    if d.get("taskUuid") != args.get("taskUuid") || items.len() != ids.len() {
        return mcp_invalid(tool, "标签回执缺少逐项结果或目标不一致", receipt, r);
    }
    let mut succeeded = Vec::new();
    let mut failed = Vec::new();
    let mut unknown = Vec::new();
    let mut seen_failure = false;
    for (i, it) in items.iter().enumerate() {
        let Some(m) = it
            .as_object()
            .filter(|m| m.get("tagId") == Some(&json!(ids[i])))
        else {
            return mcp_invalid(tool, "标签结果必须与去重请求同序且不重不漏", receipt, r);
        };
        match m.get("status").and_then(Value::as_str) {
            Some("APPLIED") | Some("UNCHANGED") => {
                if seen_failure {
                    return mcp_invalid(tool, "标签结果在首个失败之后仍声称执行成功", receipt, r);
                }
                let mut e = m.clone();
                e.insert("id".into(), json!(ids[i]));
                e.insert(
                    "taskUuid".into(),
                    d.get("taskUuid").cloned().unwrap_or(Value::Null),
                );
                succeeded.push(Value::Object(e));
            }
            Some("FAILED") => {
                if seen_failure || !nonblank(m, "errorCode") || !nonblank(m, "errorMessage") {
                    return mcp_invalid(tool, "FAILED条目重复或缺少诊断字段", receipt, r);
                }
                seen_failure = true;
                unknown.push(json!({ "id": ids[i], "reason": format!(
                    "FAILED ({}): {}；写入结果未知，请先核对。",
                    m["errorCode"].as_str().unwrap_or_default(),
                    m["errorMessage"].as_str().unwrap_or_default()) }));
            }
            Some("NOT_PROCESSED") => {
                if !seen_failure {
                    return mcp_invalid(tool, "NOT_PROCESSED之前缺少FAILED项", receipt, r);
                }
                failed.push(json!({ "id": ids[i], "error": {
                    "subtype": "not_processed", "message": "前序项失败，本项未执行",
                    "executionStarted": false, "rpc_data": it } }));
            }
            _ => return mcp_invalid(tool, "未知标签结果状态", receipt, r),
        }
    }
    if success == seen_failure {
        return mcp_invalid(tool, "业务success与逐项状态矛盾", receipt, r);
    }
    if success {
        return ApiResult {
            data: Some(receipt),
            ..r
        };
    }
    if succeeded.is_empty() {
        return mcp_invalid(
            tool,
            "没有标签项得到完成确认；FAILED可能已落库，后续项未执行",
            receipt,
            r,
        );
    }
    ApiResult {
        ok: false,
        error: Some("部分标签项未完成，详见逐项结果".into()),
        error_code: Some("partial_failure".into()),
        data: Some(
            json!({ "total": ids.len(), "succeeded": succeeded, "failed": failed, "unknown": unknown }),
        ),
        ..r
    }
}

/* ---------------- 列表聚合 ---------------- */

#[derive(Debug, Clone, Default)]
struct Collection {
    rows: Vec<Value>,
    pages: i64,
    complete: bool,
    exhausted: bool,
    next: String,
}

fn list_payload(scope: &str, c: &Collection) -> Map<String, Value> {
    let mut p = Map::new();
    p.insert("scope".into(), json!(scope));
    p.insert("count".into(), json!(c.rows.len()));
    p.insert("minutes".into(), Value::Array(c.rows.clone()));
    p.insert("pages".into(), json!(c.pages));
    p.insert("complete".into(), json!(c.complete));
    p.insert("endpointExhausted".into(), json!(c.exhausted));
    if !c.next.is_empty() {
        p.insert("nextToken".into(), json!(c.next));
    }
    p
}

/// dws `outputMinutesListResult`：读到一部分后失败 → `ok=false` + 已读结果 + 续读 token。
fn finish_list(
    tool: &str,
    mut payload: Map<String, Value>,
    c: &Collection,
    err: Option<DtError>,
) -> ApiResult {
    match err {
        None => done(tool, Value::Object(payload)),
        Some(e) if c.pages == 0 => fail(tool, e),
        Some(e) => {
            payload.insert("cause".into(), json!(e.message));
            fail_data(
                tool,
                DtError::api(format!(
                    "听记分页读取不完整：已读取 {} 页、{} 条听记",
                    c.pages,
                    c.rows.len()
                ))
                .with_code("minutes_pagination_incomplete"),
                Value::Object(payload),
            )
        }
    }
}

/// 逐字稿翻页结果（dws `TranscriptResult`）。
#[derive(Debug, Clone, Default)]
struct Transcript {
    paragraphs: Vec<Value>,
    pages: i64,
    duplicates: i64,
    complete: bool,
    next: String,
    failure_page: i64,
    failure: String,
}

fn transcript_payload(id: &str, direction: &str, t: &Transcript) -> Value {
    let mut p = json!({
        "taskUuid": id, "direction": direction, "complete": t.complete, "pages": t.pages,
        "paragraphCount": t.paragraphs.len(), "duplicateCount": t.duplicates,
        "paragraphList": t.paragraphs,
    });
    if !t.next.is_empty() {
        p["nextToken"] = json!(t.next);
    }
    if t.failure_page > 0 {
        p["failurePage"] = json!(t.failure_page);
    }
    if !t.failure.is_empty() {
        p["failure"] = json!(t.failure);
    }
    p
}

/// 上传流程的参数（+upload / +upload-and-notify / +upload-and-analyze 共用）。
struct UploadArgs<'a> {
    file: &'a str,
    title: &'a Option<String>,
    template_id: &'a Option<String>,
    input_language: &'a Option<String>,
    enable_message_card: Option<bool>,
    complete_timeout: i64,
    poll_interval: i64,
}

/* ------------------------------------------------------------------ */
/* 方法                                                                */
/* ------------------------------------------------------------------ */

impl DingTalkBot {
    /* ---------------- 内部 ---------------- */

    async fn mrd(&self, tool: &str, args: Value) -> DtResult<Value> {
        self.caller().call(P, tool, args).await
    }

    /// 组合流程里的一步写：受 dry_run 控制（调用方已在 dry_run 时提前返回）。
    async fn mwr(&self, label: &str, to: Value, tool: &str, args: Value) -> DtResult<Value> {
        let r = self
            .write(WriteMeta::new(label).to(to), P, tool, Ok(args))
            .await;
        if r.ok {
            Ok(r.data.unwrap_or_else(|| json!({})))
        } else {
            Err(DtError::api(r.error.unwrap_or_default())
                .with_code(r.error_code.unwrap_or_default()))
        }
    }

    async fn read_task(&self, tool: &str, id: &str) -> ApiResult {
        match required(id, "id") {
            Ok(id) => self.read(P, tool, json!({ "taskUuid": id })).await,
            Err(e) => fail(tool, e),
        }
    }

    /// dws `collectMinutesListScope`：单范围翻页，按 taskUuid 去重，游标停滞 / 循环即失败。
    async fn list_collect_scope(
        &self,
        base: &Map<String, Value>,
        cursor: &str,
        page_all: bool,
        page_limit: i64,
    ) -> (Collection, Option<DtError>) {
        let mut c = Collection::default();
        let mut seen_ids = HashSet::new();
        let mut seen_tokens = HashSet::new();
        let mut token = cursor.to_string();
        loop {
            if !seen_tokens.insert(token.clone()) {
                return (c, Some(bad("minutes list cursor stalled or cycled")));
            }
            let mut params = base.clone();
            if !token.is_empty() {
                params.insert("nextToken".into(), json!(token));
            }
            let page: Page = match self.mrd(LIST_TOOL, Value::Object(params)).await {
                Ok(d) => match data::parse_list_page(&d) {
                    Ok(p) => p,
                    Err(e) => return (c, Some(e)),
                },
                Err(e) => return (c, Some(e)),
            };
            if !page.has_more_known {
                return (
                    c,
                    Some(bad("minutes list response omits pagination completeness")),
                );
            }
            let rows = match data::project_list(&page) {
                Ok(r) => r,
                Err(e) => return (c, Some(e)),
            };
            for row in rows {
                let id = row["taskUuid"].as_str().unwrap_or_default().to_string();
                if seen_ids.insert(id) {
                    c.rows.push(row);
                }
            }
            c.pages += 1;
            c.exhausted = !page.has_more;
            c.next = page.next_token.clone();
            if !page.has_more {
                c.complete = true;
                c.next.clear();
                return (c, None);
            }
            if !page_all {
                return (c, None);
            }
            if c.pages >= page_limit {
                return (
                    c,
                    Some(bad(format!(
                        "minutes list exceeded page safety limit {page_limit}"
                    ))),
                );
            }
            token = page.next_token;
        }
    }

    /// dws `collectAccessibleMinutes`：分别追完 mine / shared，按 taskUuid 合并。
    async fn list_collect_accessible(
        &self,
        extra: &Map<String, Value>,
        limit: i64,
        query: &str,
        page_limit: i64,
    ) -> (Collection, Vec<Value>, Option<DtError>) {
        let mut rows: Vec<Value> = Vec::new();
        let mut seen = HashSet::new();
        let mut ledger = Vec::new();
        let mut pages = 0;
        for (scope, belonging) in [("mine", "created"), ("shared", "shared")] {
            let mut base = extra.clone();
            base.insert("belongingConditionId".into(), json!(belonging));
            base.insert("maxResults".into(), json!(limit));
            if !query.is_empty() {
                base.insert("keyword".into(), json!(query));
            }
            let (part, err) = self.list_collect_scope(&base, "", true, page_limit).await;
            pages += part.pages;
            for row in &part.rows {
                let id = row["taskUuid"].as_str().unwrap_or_default().to_string();
                if seen.insert(id) {
                    rows.push(row.clone());
                }
            }
            let mut entry = json!({ "scope": scope, "pages": part.pages, "count": part.rows.len(), "complete": part.complete });
            if !part.next.is_empty() {
                entry["nextToken"] = json!(part.next);
            }
            ledger.push(entry);
            if let Some(e) = err {
                let c = Collection {
                    rows,
                    pages,
                    complete: false,
                    exhausted: false,
                    next: part.next,
                };
                return (c, ledger, Some(e));
            }
        }
        let c = Collection {
            rows,
            pages,
            complete: true,
            exhausted: true,
            next: String::new(),
        };
        (c, ledger, None)
    }

    async fn list_scope(&self, scope: &str, belonging: &str, o: &MinutesListOptions) -> ApiResult {
        let tool = LIST_TOOL;
        let limit = positive(o.limit, 10);
        let page_limit = positive(o.page_limit, 100);
        if limit <= 0 || page_limit <= 0 {
            return fail(tool, verr("--limit 和 --page-limit 必须大于 0"));
        }
        let cursor = o.cursor.clone().unwrap_or_default();
        if scope == "all" && o.page_all && !cursor.trim().is_empty() {
            return fail(tool, verr("--cursor 与 --page-all 不能同时使用"));
        }
        let mut extra = Map::new();
        match flex_range(&o.start, &o.end) {
            Ok((s, e)) => {
                if let Some(s) = s {
                    extra.insert("createTimeStart".into(), json!(s));
                }
                if let Some(e) = e {
                    extra.insert("createTimeEnd".into(), json!(e));
                }
            }
            Err(e) => return fail(tool, e),
        }
        if scope == "all" && o.page_all {
            let q = o.query.clone().unwrap_or_default();
            let (c, ledger, err) = self
                .list_collect_accessible(&extra, limit, &q, page_limit)
                .await;
            let mut p = list_payload("all", &c);
            p.insert("scopeLedger".into(), Value::Array(ledger));
            if err.is_some() {
                p.insert(
                    "nextAction".into(),
                    json!("retry the incomplete scope with its reported nextToken"),
                );
            }
            return finish_list(tool, p, &c, err);
        }
        let mut base = extra;
        base.insert("belongingConditionId".into(), json!(belonging));
        base.insert("maxResults".into(), json!(limit));
        if let Some(q) = &o.query {
            base.insert("keyword".into(), json!(q));
        }
        let (mut c, err) = self
            .list_collect_scope(&base, &cursor, o.page_all, page_limit)
            .await;
        if scope == "all" {
            c.complete = false;
        }
        let mut p = list_payload(scope, &c);
        if scope == "all" && !o.page_all {
            p.insert(
                "nextAction".into(),
                json!("dws minutes +list-all --page-all"),
            );
        }
        finish_list(tool, p, &c, err)
    }

    /// dws `CollectTranscript`：跟随 hasNext/nextToken 全量拉取逐字稿，去重，游标漂移即失败。
    async fn collect_transcript(&self, id: &str, page_limit: i64) -> (Transcript, Option<DtError>) {
        self.collect_transcript_with(id, "0", "", false, page_limit).await
    }

    /// 同 [`Self::collect_transcript`]，可指定排序方向、起始 nextToken，以及只读一页（`single_page`）。
    async fn collect_transcript_with(
        &self,
        id: &str,
        direction: &str,
        cursor: &str,
        single_page: bool,
        page_limit: i64,
    ) -> (Transcript, Option<DtError>) {
        let max = if page_limit <= 0 { 1000 } else { page_limit };
        let mut t = Transcript { next: cursor.to_string(), ..Default::default() };
        let mut seen_tokens = HashSet::new();
        let mut seen_items = HashSet::new();
        let mut token = cursor.to_string();
        for page_index in 1..=max {
            if !seen_tokens.insert(token.clone()) {
                t.next = token;
                t.failure_page = page_index;
                t.failure = "cursor stalled or cycled".into();
                return (
                    t,
                    Some(bad(format!(
                        "minutes transcript cursor stalled or cycled at page {page_index}"
                    ))),
                );
            }
            let mut params = json!({ "taskUuid": id, "direction": direction });
            if !token.is_empty() {
                params["nextToken"] = json!(token);
            }
            let page = match self.mrd("get_minutes_transcription", params).await {
                Ok(d) => data::parse_transcript_page(&d).map_err(|e| (e, "validate")),
                Err(e) => Err((e, "fetch")),
            };
            let page = match page {
                Ok(p) => p,
                Err((e, stage)) => {
                    t.next = token;
                    t.failure_page = page_index;
                    t.failure = e.message.clone();
                    let msg = format!(
                        "{stage} minutes transcript page {page_index}: {}",
                        e.message
                    );
                    return (t, Some(DtError { message: msg, ..e }));
                }
            };
            t.pages += 1;
            for item in page.items {
                if seen_items.insert(data::stable_item_key(&item)) {
                    t.paragraphs.push(item);
                } else {
                    t.duplicates += 1;
                }
            }
            t.next = page.next_token.clone();
            if single_page {
                t.complete = !page.has_more;
                return (t, None);
            }
            if !page.has_more {
                t.complete = true;
                t.next.clear();
                return (t, None);
            }
            token = page.next_token;
        }
        t.failure_page = max + 1;
        t.failure = "page safety limit exceeded".into();
        (
            t,
            Some(bad(format!(
                "minutes transcript exceeded page safety limit {max}"
            ))),
        )
    }

    /// dws `collectMinutesArtifacts`：读取一次所选产物；`export=true` 时空摘要对象按空摘要导出。
    async fn collect_artifacts(
        &self,
        id: &str,
        artifacts: &[String],
        page_limit: i64,
        export: bool,
    ) -> (Map<String, Value>, Vec<Value>) {
        let mut bundle = Map::new();
        let mut failures = Vec::new();
        // 各产物互不依赖（就绪轮询里每轮都会重读）：并发读取，按原顺序写入 bundle / failures
        let results = futures_util::future::join_all(
            artifacts
                .iter()
                .map(|a| self.collect_artifact(id, a, page_limit, export)),
        )
        .await;
        for (a, (res, failure)) in artifacts.iter().zip(results) {
            match res {
                Ok(v) => {
                    bundle.insert(a.clone(), v);
                }
                Err(e) => failures
                    .push(failure.unwrap_or_else(|| json!({ "artifact": a, "error": e.message }))),
            }
        }
        (bundle, failures)
    }

    /// 读一个产物：返回 (结果, 失败时的自定义账本条目)。
    async fn collect_artifact(
        &self,
        id: &str,
        a: &str,
        page_limit: i64,
        export: bool,
    ) -> (DtResult<Value>, Option<Value>) {
        {
            let mut failure: Option<Value> = None;
            let res: DtResult<Value> = match a {
                "basic" => match self
                    .mrd("get_minutes_basic_info", json!({ "taskUuid": id }))
                    .await
                {
                    Ok(d) => data::basic(id, &d).map(Value::Object),
                    Err(e) => Err(e),
                },
                "summary" => match self
                    .mrd("get_minutes_ai_summary", json!({ "taskUuid": id }))
                    .await
                {
                    Ok(d) => if export {
                        data::export_summary_text(&d)
                    } else {
                        data::summary_text(&d)
                    }
                    .map(Value::String),
                    Err(e) => Err(e),
                },
                "keywords" => match self
                    .mrd("get_minutes_keywords", json!({ "taskUuid": id }))
                    .await
                {
                    Ok(d) => data::validate_artifact("keywords", id, &d)
                        .map(|_| d.get("result").cloned().unwrap_or(Value::Null)),
                    Err(e) => Err(e),
                },
                "transcript" => {
                    let (t, err) = self.collect_transcript(id, page_limit).await;
                    match err {
                        Some(e) => Err(e),
                        None if t.paragraphs.is_empty() => Err(bad(
                            "minutes transcript is explicitly empty; analysis readiness is not proven",
                        )),
                        None => Ok(transcript_payload(id, "0", &t)),
                    }
                }
                "todos" => {
                    let fact = match self
                        .mrd("list_minutes_todos", json!({ "taskUuid": id }))
                        .await
                    {
                        Ok(d) => data::inspect_todos(id, &d),
                        Err(e) => data::Todos::failed(id, &e),
                    };
                    match fact.err() {
                        Ok(()) => Ok(fact.payload()),
                        Err(e) => {
                            failure = Some(Value::Object(fact.ledger()));
                            Err(e)
                        }
                    }
                }
                other => Err(verr(format!("unsupported artifact {other:?}"))),
            };
            (res, failure)
        }
    }

    /// dws `waitMinutesArtifacts`：有界轮询直到所选产物都就绪（空摘要不算就绪）。
    async fn wait_artifacts(
        &self,
        id: &str,
        artifacts: &[String],
        page_limit: i64,
        timeout: Duration,
        interval: Duration,
    ) -> (Map<String, Value>, Vec<Value>, i64) {
        let deadline = Instant::now() + timeout;
        let mut attempts = 0;
        loop {
            attempts += 1;
            let (mut bundle, mut failures) = self
                .collect_artifacts(id, artifacts, page_limit, false)
                .await;
            if bundle
                .get("summary")
                .and_then(Value::as_str)
                .is_some_and(|s| s.trim().is_empty())
            {
                bundle.remove("summary");
                failures.push(json!({ "artifact": "summary",
                    "error": "minutes summary is explicitly empty; analysis readiness is not proven" }));
            }
            let terminal = failures
                .iter()
                .any(|f| f.get("state") == Some(&json!("unsupported_shape")));
            if failures.is_empty() || terminal || deadline_reached(deadline, interval) {
                return (bundle, failures, attempts);
            }
            tokio::time::sleep(interval).await;
        }
    }

    /// dws `runMinutesMindmap`：可选创建一次，随后只轮询 taskStatus。
    async fn run_mindmap(
        &self,
        id: &str,
        timeout: Duration,
        interval: Duration,
        create: bool,
    ) -> Result<Value, (Value, DtError)> {
        let mut acknowledged = false;
        if create {
            match self
                .mwr(
                    "听记创建思维导图",
                    json!({ "taskUuid": id }),
                    "create_mind_graph",
                    json!({ "taskUuid": id }),
                )
                .await
            {
                Ok(d) => acknowledged = data::require_ack("mind graph create", &d).is_ok(),
                Err(e) => {
                    return Err((
                        json!({ "operation": "minutes.mindmap", "complete": false, "taskUuid": id, "stage": "create" }),
                        e,
                    ))
                }
            }
        }
        let deadline = Instant::now() + timeout;
        let mut attempts = 0;
        let recovery = json!({ "taskUuid": id, "nextAction": "dws minutes mind-graph status --id <taskUuid>" });
        loop {
            attempts += 1;
            let d = match self
                .mrd("query_mind_graph_status", json!({ "taskUuid": id }))
                .await
            {
                Ok(d) => d,
                Err(e) => {
                    return Err((
                        json!({ "operation": "minutes.mindmap", "complete": false, "taskUuid": id,
                            "stage": "poll", "attempts": attempts, "recovery": recovery }),
                        e,
                    ))
                }
            };
            let (status, result) = match data::mind_graph_status(&d) {
                Ok(x) => x,
                Err(e) => {
                    return Err((
                        json!({ "operation": "minutes.mindmap", "complete": false, "taskUuid": id,
                            "stage": "poll", "attempts": attempts }),
                        e,
                    ))
                }
            };
            if status == 1 {
                return Ok(
                    json!({ "operation": "minutes.mindmap", "complete": true, "taskUuid": id,
                    "taskStatus": status, "attempts": attempts, "createAttempted": create,
                    "createAcknowledged": acknowledged, "verified": true, "result": result }),
                );
            }
            if status == 2 {
                let p = json!({ "operation": "minutes.mindmap", "complete": false, "taskUuid": id,
                    "taskStatus": status, "attempts": attempts, "result": result,
                    "recovery": { "taskUuid": id, "nextAction": "inspect source transcript; do not assume an empty mind map" } });
                return Err((p, composite_err("minutes_mindmap_failed")));
            }
            if deadline_reached(deadline, interval) {
                let p = json!({ "operation": "minutes.mindmap", "complete": false, "taskUuid": id,
                    "taskStatus": status, "attempts": attempts, "recovery": recovery });
                return Err((p, composite_err("minutes_mindmap_timeout")));
            }
            tokio::time::sleep(interval).await;
        }
    }

    /// dws `runMinutesSpeakerInsights`：可选创建一次，随后轮询结果；pending 只 resume 不重复 create。
    async fn run_speaker_insights(
        &self,
        id: &str,
        timeout: Duration,
        interval: Duration,
        create: bool,
        task_id: &str,
    ) -> Result<Value, (Value, DtError)> {
        let mut task_id = task_id.to_string();
        let mut create_status = "resume".to_string();
        let profile = self.options().profile.clone().unwrap_or_default();
        let payload_for = |task_id: &str,
                           create_status: &str,
                           attempts: i64,
                           state: &str,
                           stage: &str,
                           retryable: bool| {
            let mut argv = vec![
                "dws",
                "minutes",
                "+speaker-insights",
                "--id",
                id,
                "--resume",
            ]
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>();
            if !task_id.is_empty() {
                argv.push("--task-id".into());
                argv.push(task_id.into());
            }
            argv.extend([
                "--timeout".into(),
                timeout.as_secs().to_string(),
                "--interval".into(),
                interval.as_secs().to_string(),
            ]);
            if !profile.is_empty() {
                argv.push("--profile".into());
                argv.push(profile.clone());
            }
            json!({ "operation": "minutes.speaker_insights", "complete": state == "ready", "taskUuid": id,
                "taskId": task_id, "createStatus": create_status, "attempts": attempts, "state": state,
                "stage": stage, "retryable": retryable,
                "recovery": { "taskUuid": id, "taskId": task_id, "nextCommand": argv,
                    "nextAction": "Resume reads with the same profile; never repeat create. Confirmation is still required." } })
        };
        if create {
            create_status = "unknown".into();
            let created = self
                .mwr(
                    "听记创建发言人总结",
                    json!({ "taskUuid": id }),
                    "create_speaker_summary",
                    json!({ "uuids": [id] }),
                )
                .await;
            match created.and_then(|d| data::speaker_summary_task(&d)) {
                Ok((t, s)) => {
                    task_id = t;
                    create_status = s;
                }
                Err(e) => {
                    return Err((
                        payload_for(
                            &task_id,
                            &create_status,
                            0,
                            "unsupported_shape",
                            "create",
                            false,
                        ),
                        e,
                    ))
                }
            }
        }
        let deadline = Instant::now() + timeout;
        let mut attempts = 0;
        loop {
            attempts += 1;
            let res = self
                .mrd("get_speaker_summary", json!({ "uuids": [id] }))
                .await;
            let mut parsed = data::Speaker {
                state: "unsupported_shape",
                status: String::new(),
                task_id: String::new(),
                reason: "query_failed",
                result: None,
            };
            let mut call_err = None;
            match res {
                Ok(d) => {
                    parsed = data::parse_speaker_summary(&d);
                    if !parsed.task_id.is_empty() {
                        if !task_id.is_empty() && parsed.task_id != task_id {
                            parsed.state = "unsupported_shape";
                            parsed.reason = "task_id_mismatch";
                        } else {
                            task_id = parsed.task_id.clone();
                        }
                    }
                }
                Err(e) => {
                    if e.kind == ErrorKind::Business
                        && e.code.as_deref() == Some("000")
                        && e.message.ends_with("downstream query empty")
                    {
                        parsed.state = "pending";
                        parsed.reason = "result_unavailable";
                    }
                    call_err = Some(e);
                }
            }
            let mut p = payload_for(
                &task_id,
                &create_status,
                attempts,
                parsed.state,
                "poll",
                parsed.state == "pending",
            );
            p["reason"] = json!(parsed.reason);
            if !parsed.status.is_empty() {
                p["status"] = json!(parsed.status);
            }
            if parsed.state == "ready" {
                p["result"] = parsed.result.unwrap_or(Value::Null);
                if let Some(m) = p.as_object_mut() {
                    m.remove("recovery");
                }
                return Ok(p);
            }
            if parsed.state != "pending" {
                let e = call_err.unwrap_or_else(|| {
                    composite_err(&format!("minutes_speaker_insights_{}", parsed.state))
                });
                return Err((p, e));
            }
            if deadline_reached(deadline, interval) {
                return Err((p, composite_err("minutes_speaker_insights_timeout")));
            }
            tokio::time::sleep(interval).await;
        }
    }

    /// dws `performMinutesUpload`：create → 预签名 PUT → complete（有界重试）→ 读回详情。
    /// dry_run 时只返回计划（不访问远端）。
    async fn perform_upload(
        &self,
        a: &UploadArgs<'_>,
        notify: bool,
        tool: &str,
    ) -> Result<Value, ApiResult> {
        let cwd = self.options().cwd.clone();
        let abs = files::safe_input_path(&cwd, a.file).map_err(|e| fail(tool, e))?;
        let md = std::fs::metadata(&abs)
            .ok()
            .filter(|m| m.is_file() && m.len() > 0);
        let Some(md) = md else {
            return Err(fail(tool, verr("--file 必须是非空普通文件")));
        };
        let name = abs
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let size = md.len();
        let card_set = notify || a.enable_message_card.is_some();
        let card = notify || a.enable_message_card == Some(true);
        let title = a.title.as_deref().unwrap_or_default().trim().to_string();
        let mut plan = Map::new();
        plan.insert("operation".into(), json!("minutes.upload"));
        plan.insert("fileName".into(), json!(name));
        plan.insert("sizeBytes".into(), json!(size));
        plan.insert("title".into(), json!(title));
        plan.insert("messageCard".into(), json!(card));
        let mut params = json!({ "fileName": name, "fileSize": size });
        if !title.is_empty() {
            params["title"] = json!(title);
        }
        let mut option = Map::new();
        if let Some(v) = some_str(a.template_id) {
            option.insert("templateId".into(), json!(v));
        }
        if let Some(v) = some_str(a.input_language) {
            option.insert("inputLanguage".into(), json!(v));
        }
        if card_set {
            option.insert("enableMessageCard".into(), json!(card));
        }
        if !option.is_empty() {
            params["minutesOption"] = Value::Object(option.clone());
        }
        if self.options().dry_run {
            plan.insert("options".into(), Value::Object(option));
            plan.insert("completeTimeoutSeconds".into(), json!(a.complete_timeout));
            plan.insert("pollIntervalSeconds".into(), json!(a.poll_interval));
            return Ok(Value::Object(plan));
        }
        let to = json!({ "file": a.file });
        let created = self
            .mwr(
                "听记上传：创建会话",
                to.clone(),
                "create_upload_session",
                params,
            )
            .await
            .and_then(|d| data::upload_session(&d));
        let (sid, url) = created.map_err(|e| fail(tool, e))?;
        let info = files::UploadInfo {
            resource_url: url,
            upload_key: String::new(),
            headers: vec![],
        };
        let local = files::LocalFile {
            path: abs.clone(),
            file_type: Path::new(&name)
                .extension()
                .map(|e| e.to_string_lossy().to_string())
                .unwrap_or_default(),
            name: name.clone(),
            size,
            md5: String::new(),
        };
        if let Err(e) = files::put_file(&info, &local, UPLOAD_TIMEOUT).await {
            let cancel = self
                .mwr(
                    "听记上传：取消会话",
                    to.clone(),
                    "cancel_upload_session",
                    json!({ "sessionId": sid }),
                )
                .await
                .and_then(|d| data::require_ack("cancel upload", &d));
            return Err(upload_failure(
                tool,
                "put",
                &sid,
                cancel.is_ok(),
                cancel.err(),
                e,
            ));
        }
        let deadline = Instant::now() + secs(a.complete_timeout);
        let interval = secs(a.poll_interval);
        let mut attempts = 0;
        let completed = loop {
            attempts += 1;
            match self
                .mwr(
                    "听记上传：完成",
                    to.clone(),
                    "complete_upload_session",
                    json!({ "sessionId": sid }),
                )
                .await
            {
                Ok(d) => break d,
                Err(e) => {
                    let m = e.message.to_lowercase();
                    let retryable = m.contains("still uploading")
                        || m.contains("wait and retry")
                        || m.contains("正在上传");
                    if !retryable || deadline_reached(deadline, interval) {
                        return Err(completion_unknown(tool, &sid, attempts, e));
                    }
                    tokio::time::sleep(interval).await;
                }
            }
        };
        let task = data::completed_task_uuid(&completed)
            .map_err(|e| upload_failure(tool, "complete_response", &sid, false, None, e))?;
        let verified = match self
            .mrd("get_minutes_basic_info", json!({ "taskUuid": task }))
            .await
        {
            Ok(d) => data::basic(&task, &d).map(|_| ()),
            Err(e) => Err(e),
        };
        if let Err(e) = verified {
            return Err(upload_failure(tool, "verify", &sid, false, None, e));
        }
        Ok(
            json!({ "operation": "minutes.upload", "complete": true, "sessionId": sid, "taskUuid": task,
            "sizeBytes": size, "uploadAttempts": 1, "completeAttempts": attempts, "verified": true }),
        )
    }

    /* ================================================================ */
    /* 列表 / 搜索                                                       */
    /* ================================================================ */

    /// 查询我创建的听记（dws `minutes list mine` / `minutes +list-mine`）。
    ///
    /// `belongingConditionId=created`；校验分页完整性并投影为 taskUuid / title / creator / startTime /
    /// endTime / url / status；`page_all` 时自动翻页（上限 `page_limit`）。读到一部分后失败时 `ok=false`，
    /// `data` 保留已读结果与 nextToken。
    pub async fn minutes_list_mine(&self, opts: MinutesListOptions) -> ApiResult {
        self.list_scope("mine", "created", &opts).await
    }

    /// 查询他人共享给我的听记（dws `minutes list shared` / `minutes +list-shared`）。
    pub async fn minutes_list_shared(&self, opts: MinutesListOptions) -> ApiResult {
        self.list_scope("shared", "shared", &opts).await
    }

    /// 查询我有权限访问的全部听记（dws `minutes list all` / `minutes +list-all`）。
    ///
    /// 不带 `page_all` 时是 `belongingConditionId=noLimit` 的一页预览（`complete` 总是 false）；
    /// 带 `page_all` 时分别追完 mine / shared、按 taskUuid 去重，两个范围都耗尽后才 `complete=true`。
    pub async fn minutes_list_all(&self, opts: MinutesListOptions) -> ApiResult {
        self.list_scope("all", "noLimit", &opts).await
    }

    /// 按范围、标题关键词和时间搜索听记（dws `minutes +search`）。
    pub async fn minutes_search(&self, o: MinutesSearchOptions) -> ApiResult {
        let tool = "+search";
        let query = o.query.clone().unwrap_or_default();
        if some_str(&o.query).is_none()
            && some_str(&o.start).is_none()
            && some_str(&o.end).is_none()
        {
            return fail(tool, verr("--query、--start、--end 至少提供一个"));
        }
        let limit = positive(o.limit, 20);
        let page_limit = positive(o.page_limit, 100);
        if limit <= 0 || page_limit <= 0 {
            return fail(tool, verr("--limit 和 --page-limit 必须大于 0"));
        }
        let scope = o.scope.clone().unwrap_or_else(|| "all".into());
        let belonging = match scope.as_str() {
            "mine" => "created",
            "shared" => "shared",
            "all" => "noLimit",
            _ => return fail(tool, verr("--scope 只能是 mine / shared / all")),
        };
        let (start, end) = match rfc3339_range(&o.start, &o.end) {
            Ok(x) => x,
            Err(e) => return fail(tool, e),
        };
        let mut base = Map::new();
        if start != 0 {
            base.insert("createTimeStart".into(), json!(start));
        }
        if end != 0 {
            base.insert("createTimeEnd".into(), json!(end));
        }
        let (mut c, ledger, err) = if scope == "all" && o.page_all {
            self.list_collect_accessible(&base, limit, &query, page_limit)
                .await
        } else {
            base.insert("belongingConditionId".into(), json!(belonging));
            base.insert("maxResults".into(), json!(limit));
            if !query.trim().is_empty() {
                base.insert("keyword".into(), json!(query.trim()));
            }
            let cursor = o.cursor.clone().unwrap_or_default();
            let (mut c, err) = self
                .list_collect_scope(&base, &cursor, o.page_all, page_limit)
                .await;
            if scope == "all" {
                c.complete = false;
            }
            (c, vec![], err)
        };
        if let Some(e) = &err {
            if c.pages == 0 {
                return fail(LIST_TOOL, e.clone());
            }
        }
        let scanned = c.rows.len();
        let needle = query.trim().to_lowercase();
        if !needle.is_empty() {
            c.rows.retain(|r| {
                r.get("title")
                    .and_then(Value::as_str)
                    .is_some_and(|t| t.to_lowercase().contains(&needle))
            });
        }
        let mut p = list_payload(&scope, &c);
        p.insert("scannedCount".into(), json!(scanned));
        if !ledger.is_empty() {
            p.insert("scopeLedger".into(), Value::Array(ledger));
        }
        if scope == "all" && !o.page_all {
            p.insert(
                "nextAction".into(),
                json!("rerun with --page-all to prove accessible completeness"),
            );
        }
        if err.is_some() {
            p.insert(
                "nextAction".into(),
                json!("resume the incomplete scope from its reported nextToken"),
            );
        }
        finish_list(LIST_TOOL, p, &c, err)
    }

    /* ================================================================ */
    /* 读取                                                              */
    /* ================================================================ */

    /// 听记基础信息（dws `minutes get info`）：创建人、起止时间、标题、访问链接。
    pub async fn minutes_get_info(&self, id: &str) -> ApiResult {
        self.read_task("get_minutes_basic_info", id).await
    }

    /// 听记 AI 摘要（dws `minutes get summary`），Markdown。
    pub async fn minutes_get_summary(&self, id: &str) -> ApiResult {
        self.read_task("get_minutes_ai_summary", id).await
    }

    /// 听记关键字列表（dws `minutes get keywords`）。
    pub async fn minutes_get_keywords(&self, id: &str) -> ApiResult {
        self.read_task("get_minutes_keywords", id).await
    }

    /// 听记中提取的待办事项（dws `minutes get todos`）。
    pub async fn minutes_get_todos(&self, id: &str) -> ApiResult {
        self.read_task("list_minutes_todos", id).await
    }

    /// 听记音频 / 视频地址（dws `minutes get audio`）：需要读权限；已删除、无痕、临存过期时不返回。
    pub async fn minutes_get_audio(&self, id: &str) -> ApiResult {
        self.read_task("query_minutes_audio_url", id).await
    }

    /// 听记语音转写原文的一页（dws `minutes get transcription`）。
    ///
    /// `direction`：`"0"` 正序（默认）/ `"1"` 倒序；`cursor` 为上一页的 nextToken。
    pub async fn minutes_get_transcription(
        &self,
        id: &str,
        direction: Option<&str>,
        cursor: Option<&str>,
    ) -> ApiResult {
        let tool = "get_minutes_transcription";
        let id = match required(id, "id") {
            Ok(v) => v,
            Err(e) => return fail(tool, e),
        };
        let mut a = json!({ "taskUuid": id, "direction": direction.unwrap_or("0") });
        if let Some(c) = cursor.filter(|c| !c.is_empty()) {
            a["nextToken"] = json!(c);
        }
        self.read(P, tool, a).await
    }

    /// 批量查询听记详情（dws `minutes get batch`）：标题、时长、参与人、创建时间、状态。
    pub async fn minutes_get_batch(&self, ids: &[String]) -> ApiResult {
        let tool = "batch_get_minutes_details";
        let ids = csv_list(ids);
        if ids.is_empty() {
            return fail(tool, verr("missing required flag: --ids"));
        }
        self.read(P, tool, json!({ "requestBody": { "taskUuids": ids } }))
            .await
    }

    /// 批量取得听记音视频地址并下载到工作目录（dws `minutes +download`）。
    ///
    /// 单个目标可用 `output` 指定路径，批量下载到 `output_dir`（默认 `minutes-downloads/`），不覆盖已有文件。
    /// `url_only` 时只返回临时签名 URL。任一失败时 `ok=false`，`data` 里有逐项结果。
    pub async fn minutes_download(&self, o: MinutesDownloadOptions) -> ApiResult {
        let tool = "+download";
        let ids = unique(&o.ids);
        if ids.is_empty() || ids.len() > 50 {
            return fail(tool, verr("taskUuid 数量必须为 1..50"));
        }
        if ids.len() > 1 && o.output.is_some() {
            return fail(tool, verr("批量下载不能使用 --output，请使用 --output-dir"));
        }
        let out_dir = o
            .output_dir
            .clone()
            .unwrap_or_else(|| "minutes-downloads".into());
        let check = match &o.output {
            Some(out) => files::validate_output(out),
            None => files::validate_output(&out_dir),
        };
        if let Err(e) = check {
            return fail(tool, e);
        }
        let cwd = self.options().cwd.clone();
        let mut results = Vec::new();
        let mut failures = Vec::new();
        for id in &ids {
            let url = match self
                .mrd("query_minutes_audio_url", json!({ "taskUuid": id }))
                .await
            {
                Ok(d) => data::media_url(&d),
                Err(e) => Err(e),
            };
            let url = match url {
                Ok(u) => u,
                Err(e) => {
                    failures.push(json!({ "taskUuid": id, "error": e.message }));
                    continue;
                }
            };
            if o.url_only {
                results.push(json!({ "taskUuid": id, "url": url }));
                continue;
            }
            let output = match (&o.output, ids.len()) {
                (Some(out), 1) => out.clone(),
                _ => format!("{out_dir}/"),
            };
            let preferred = format!("{id}{}", media_extension(&url));
            let saved = async {
                let dest = files::resolve_output_path(&cwd, &output, &url, false, &preferred)?;
                let info = files::DownloadInfo {
                    url: url.clone(),
                    headers: vec![],
                    preferred_name: preferred.clone(),
                };
                let n = files::download_atomically(&info, &dest, false).await?;
                Ok::<_, DtError>((files::rel_path(&cwd, &dest), n))
            }
            .await;
            match saved {
                Ok((path, n)) => {
                    results.push(json!({ "taskUuid": id, "path": path, "sizeBytes": n }))
                }
                Err(e) => failures.push(json!({ "taskUuid": id, "error": e.message })),
            }
        }
        let mut p = json!({ "ok": failures.is_empty(), "requested": ids.len(), "succeeded": results.len(),
            "failed": failures.len(), "results": results });
        if !failures.is_empty() {
            p["failures"] = Value::Array(failures);
            return composite(tool, "minutes_download_incomplete", p);
        }
        done(tool, p)
    }

    /* ================================================================ */
    /* 更新                                                              */
    /* ================================================================ */

    /// 修改听记标题（dws `minutes update title`）。
    pub async fn minutes_update_title(&self, id: &str, title: &str) -> ApiResult {
        let tool = "update_minutes_title";
        let args = required(id, "id").and_then(|id| {
            required(title, "title")?;
            Ok(json!({ "taskUuid": id, "title": title }))
        });
        self.write(
            WriteMeta::new("听记改标题")
                .to(json!({ "taskUuid": id }))
                .input(title),
            P,
            tool,
            args,
        )
        .await
    }

    /// 更新纪要内容（dws `minutes update summary`）：全量覆盖，不做读回校验。
    pub async fn minutes_update_summary(&self, id: &str, content: &str) -> ApiResult {
        let tool = "update_minutes_summary";
        let args = required(id, "id").and_then(|id| {
            required(content, "content")?;
            Ok(json!({ "taskUuid": id, "summaryText": content }))
        });
        self.write(
            WriteMeta::new("听记更新纪要").to(json!({ "taskUuid": id })),
            P,
            tool,
            args,
        )
        .await
    }

    /// 读取现状、更新听记标题并读回验证（dws `minutes +update`）。
    ///
    /// 标题未变化时不写（`changed=false`）；读回不一致时 `ok=false`（`minutes_title_verification_failed`）。
    pub async fn minutes_update_title_verified(&self, id: &str, title: &str) -> ApiResult {
        let tool = "+update";
        let (id, title) = match (required(id, "id"), required(title, "title")) {
            (Ok(i), Ok(t)) => (i, t),
            (Err(e), _) | (_, Err(e)) => return fail(tool, e),
        };
        if self.options().dry_run {
            return dry(
                tool,
                "minutes.update",
                obj(json!({ "taskUuid": id, "after": title,
                "remotePreconditions": ["read current title", "write title", "read back exact title"] })),
            );
        }
        let before = match self
            .mrd("get_minutes_basic_info", json!({ "taskUuid": id }))
            .await
        {
            Ok(d) => data::basic(&id, &d),
            Err(e) => Err(e),
        };
        let before = match before {
            Ok(b) => b,
            Err(e) => return fail(tool, e),
        };
        let old = before
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if old == title {
            return done(
                tool,
                json!({ "taskUuid": id, "changed": false, "verified": true, "title": title }),
            );
        }
        if let Err(e) = self
            .mwr(
                "听记改标题",
                json!({ "taskUuid": id }),
                "update_minutes_title",
                json!({ "taskUuid": id, "title": title }),
            )
            .await
        {
            return fail(tool, e);
        }
        let after = match self
            .mrd("get_minutes_basic_info", json!({ "taskUuid": id }))
            .await
        {
            Ok(d) => data::basic(&id, &d).ok(),
            Err(_) => None,
        };
        if after.and_then(|a| a.get("title").cloned()) != Some(json!(title)) {
            return composite(
                tool,
                "minutes_title_verification_failed",
                json!({ "taskUuid": id, "expectedTitle": title }),
            );
        }
        done(
            tool,
            json!({ "taskUuid": id, "changed": true, "verified": true, "before": old, "after": title }),
        )
    }

    /// 读取当前纪要、校验图片引用、全量覆盖并读回验证（dws `minutes +summary`）。
    ///
    /// 新纪要丢失原有 Markdown 图片引用时拒绝写入；读回全文不一致时 `ok=false`。
    /// （dws 的 `@file` / stdin 输入属于 CLI 层，这里直接传入正文。）
    pub async fn minutes_update_summary_verified(&self, id: &str, content: &str) -> ApiResult {
        let tool = "+summary";
        let id = match required(id, "id") {
            Ok(v) => v,
            Err(e) => return fail(tool, e),
        };
        if content.trim().is_empty() {
            return fail(tool, verr("纪要内容不能为空"));
        }
        if content.len() > 8 << 20 {
            return fail(tool, verr("纪要内容超过 8MiB"));
        }
        let after = content.to_string();
        if self.options().dry_run {
            return dry(
                tool,
                "minutes.summary",
                obj(json!({ "taskUuid": id, "afterBytes": after.len(),
                "remotePreconditions": ["read current summary", "preserve existing Markdown images", "write summary", "read back exact summary"] })),
            );
        }
        let before = match self
            .mrd("get_minutes_ai_summary", json!({ "taskUuid": id }))
            .await
        {
            Ok(d) => data::summary_text(&d),
            Err(e) => Err(e),
        };
        let before = match before {
            Ok(b) => b,
            Err(e) => return fail(tool, e),
        };
        let missing = missing_markdown_images(&before, &after);
        if !missing.is_empty() {
            return fail(
                tool,
                verr(format!(
                    "新纪要丢失 {} 个原有 Markdown 图片引用",
                    missing.len()
                )),
            );
        }
        if before == after {
            return done(
                tool,
                json!({ "taskUuid": id, "changed": false, "verified": true }),
            );
        }
        if let Err(e) = self
            .mwr(
                "听记更新纪要",
                json!({ "taskUuid": id }),
                "update_minutes_summary",
                json!({ "taskUuid": id, "summaryText": after }),
            )
            .await
        {
            return fail(tool, e);
        }
        let back = match self
            .mrd("get_minutes_ai_summary", json!({ "taskUuid": id }))
            .await
        {
            Ok(d) => data::summary_text(&d).ok(),
            Err(_) => None,
        };
        if back.as_deref() != Some(after.as_str()) {
            return composite(
                tool,
                "minutes_summary_verification_failed",
                json!({ "taskUuid": id, "expectedBytes": after.len() }),
            );
        }
        done(
            tool,
            json!({ "taskUuid": id, "changed": true, "verified": true, "beforeBytes": before.len(),
            "afterBytes": after.len(), "preservedImages": true }),
        )
    }

    /// 查找替换段落和纪要中匹配的文字（dws `minutes replace-text`）。
    pub async fn minutes_replace_text(&self, id: &str, search: &str, replace: &str) -> ApiResult {
        let tool = "replace_minutes_text";
        let args = (|| {
            let id = required(id, "id")?;
            required(search, "search")?;
            required(replace, "replace")?;
            Ok(json!({ "taskUuid": id, "originalText": search, "replacedText": replace }))
        })();
        self.write(
            WriteMeta::new("听记替换文字").to(json!({ "taskUuid": id })),
            P,
            tool,
            args,
        )
        .await
    }

    /* ================================================================ */
    /* 录音                                                              */
    /* ================================================================ */

    /// dws `executeRecordCommand`。
    async fn record_cmd(&self, cmd: &str, id: Option<&str>, session_id: Option<&str>) -> ApiResult {
        let mut a = Map::new();
        a.insert("cmd".into(), json!(cmd));
        let id = match id {
            Some(raw) => match required(raw, "id") {
                Ok(v) => {
                    a.insert("uuid".into(), json!(v));
                    v
                }
                Err(e) => return fail(RECORD_TOOL, e),
            },
            None => String::new(),
        };
        if let Some(s) = session_id.filter(|s| !s.is_empty()) {
            a.insert("sessionId".into(), json!(s));
        }
        let r = self
            .write(
                WriteMeta::new(&format!("听记录音 {cmd}")).to(json!({ "taskUuid": id })),
                P,
                RECORD_TOOL,
                Ok(Value::Object(a)),
            )
            .await;
        post_write(r, |d| {
            let result = data::record_result(cmd, &id, d)?;
            let bound = if cmd == "create" {
                task_uuid(&Value::Object(result.clone()))
            } else {
                id.clone()
            };
            let mut p = json!({ "accepted": true, "command": cmd, "bound": !bound.is_empty(),
                "controlReady": !bound.is_empty(), "result": result });
            if bound.is_empty() {
                p["reason"] = json!("gateway_did_not_return_task_uuid");
            } else {
                p["taskUuid"] = json!(bound);
            }
            Ok(p)
        })
    }

    /// 发起听记并开始录音（dws `minutes record start` / `minutes +record-start`）。
    ///
    /// 只有回执明确返回 taskUuid 时 `data.bound=true`；否则 `controlReady=false` 并说明原因，
    /// 不要用“最新一条听记”去猜录音目标。
    pub async fn minutes_record_start(&self, session_id: Option<&str>) -> ApiResult {
        self.record_cmd("create", None, session_id).await
    }

    /// 暂停听记录音（dws `minutes record pause` / `minutes +record-pause`）。
    pub async fn minutes_record_pause(&self, id: &str, session_id: Option<&str>) -> ApiResult {
        self.record_cmd("pause", Some(id), session_id).await
    }

    /// 恢复听记录音（dws `minutes record resume` / `minutes +record-resume`）。
    pub async fn minutes_record_resume(&self, id: &str, session_id: Option<&str>) -> ApiResult {
        self.record_cmd("resume", Some(id), session_id).await
    }

    /// 结束听记录音（dws `minutes record stop` / `minutes +record-stop`）：结束后不能再恢复。
    pub async fn minutes_record_stop(&self, id: &str, session_id: Option<&str>) -> ApiResult {
        self.record_cmd("end", Some(id), session_id).await
    }

    /// 停止实时录音并有界等待听记产物（dws `minutes +record-wrap-up`）。
    ///
    /// 停止已生效但产物未就绪时 `ok=false`（`minutes_record_wrap_up_incomplete`），`data` 里保留 taskUuid
    /// 与已就绪的产物；不要重复 stop。
    pub async fn minutes_record_wrap_up(&self, o: MinutesRecordWrapUpOptions) -> ApiResult {
        let tool = "+record-wrap-up";
        let id = match required(&o.id, "id") {
            Ok(v) => v,
            Err(e) => return fail(tool, e),
        };
        let (wait, interval, pl) = (
            positive(o.wait_timeout, 90),
            positive(o.poll_interval, 3),
            positive(o.page_limit, 100),
        );
        if wait <= 0 || interval <= 0 || pl <= 0 {
            return fail(tool, verr("等待超时、轮询间隔和逐字稿页数上限必须大于 0"));
        }
        let artifacts = match select_artifacts(&o.artifacts) {
            Ok(a) => a,
            Err(e) => return fail(tool, e),
        };
        if self.options().dry_run {
            return dry(
                tool,
                "minutes.record_wrap_up",
                obj(json!({ "taskUuid": id,
                "stages": ["record.stop", "artifacts.wait"], "artifacts": artifacts })),
            );
        }
        let stop = self
            .mwr(
                "听记录音 end",
                json!({ "taskUuid": id }),
                RECORD_TOOL,
                json!({ "cmd": "end", "uuid": id }),
            )
            .await
            .and_then(|d| data::record_result("end", &id, &d));
        if let Err(e) = stop {
            return fail(tool, e);
        }
        let (bundle, failures, attempts) = self
            .wait_artifacts(&id, &artifacts, pl, secs(wait), secs(interval))
            .await;
        let complete = failures.is_empty();
        let mut p = json!({ "operation": "minutes.record_wrap_up", "complete": complete, "taskUuid": id,
            "stages": [{ "name": "record.stop", "complete": true },
                       { "name": "artifacts.wait", "complete": complete, "attempts": attempts }],
            "artifacts": bundle, "failures": failures });
        if !complete {
            p["recovery"] =
                json!({ "taskUuid": id, "nextAction": "dws minutes +detail --id <taskUuid>" });
            return composite(tool, "minutes_record_wrap_up_incomplete", p);
        }
        done(tool, p)
    }

    /* ================================================================ */
    /* 上传                                                              */
    /* ================================================================ */

    async fn upload_create(&self, o: MinutesUploadCreateOptions, notify: bool) -> ApiResult {
        let tool = "create_upload_session";
        let args = (|| {
            let name = required(&o.file_name, "file-name")?;
            if o.file_size <= 0 {
                return Err(verr(
                    "flag --file-size is required and must be a positive integer",
                ));
            }
            let mut a = json!({ "fileName": name, "fileSize": o.file_size });
            if let Some(t) = o.title.as_deref().filter(|t| !t.is_empty()) {
                a["title"] = json!(t);
            }
            let mut opt = Map::new();
            if let Some(v) = o.template_id.as_deref().filter(|v| !v.is_empty()) {
                opt.insert("templateId".into(), json!(v));
            }
            if let Some(v) = o.input_language.as_deref().filter(|v| !v.is_empty()) {
                opt.insert("inputLanguage".into(), json!(v));
            }
            if notify {
                opt.insert("enableMessageCard".into(), json!(true));
            }
            if !opt.is_empty() {
                a["minutesOption"] = Value::Object(opt);
            }
            Ok(a)
        })();
        self.write(
            WriteMeta::new("听记创建上传会话").to(json!({ "fileName": o.file_name })),
            P,
            tool,
            args,
        )
        .await
    }

    /// 创建文件上传会话（dws `minutes upload create`）：返回 sessionId 与 presignedUrl（HTTP PUT 目标）。
    pub async fn minutes_upload_create(&self, opts: MinutesUploadCreateOptions) -> ApiResult {
        self.upload_create(opts, false).await
    }

    /// 创建上传会话并在生成后推送闪记卡片（dws `minutes upload create-and-notify`）。
    pub async fn minutes_upload_create_and_notify(
        &self,
        opts: MinutesUploadCreateOptions,
    ) -> ApiResult {
        self.upload_create(opts, true).await
    }

    /// 完成文件上传并创建听记（dws `minutes upload complete`）：同一 sessionId 重复调用幂等。
    pub async fn minutes_upload_complete(&self, session_id: &str) -> ApiResult {
        let tool = "complete_upload_session";
        let args = required(session_id, "session-id").map(|s| json!({ "sessionId": s }));
        self.write(
            WriteMeta::new("听记完成上传").to(json!({ "sessionId": session_id })),
            P,
            tool,
            args,
        )
        .await
    }

    /// 取消文件上传会话（dws `minutes upload cancel`）。
    pub async fn minutes_upload_cancel(&self, session_id: &str) -> ApiResult {
        let tool = "cancel_upload_session";
        let args = required(session_id, "session-id").map(|s| json!({ "sessionId": s }));
        self.write(
            WriteMeta::new("听记取消上传").to(json!({ "sessionId": session_id })),
            P,
            tool,
            args,
        )
        .await
    }

    async fn upload_shortcut(&self, o: MinutesUploadOptions, notify: bool) -> ApiResult {
        let tool = if notify {
            "+upload-and-notify"
        } else {
            "+upload"
        };
        let (ct, pi) = (
            positive(o.complete_timeout, 90),
            positive(o.poll_interval, 2),
        );
        if ct <= 0 || pi <= 0 {
            return fail(
                tool,
                verr("--complete-timeout 和 --poll-interval 必须大于 0"),
            );
        }
        let args = UploadArgs {
            file: &o.file,
            title: &o.title,
            template_id: &o.template_id,
            input_language: &o.input_language,
            enable_message_card: if notify { None } else { o.enable_message_card },
            complete_timeout: ct,
            poll_interval: pi,
        };
        match self.perform_upload(&args, notify, tool).await {
            Ok(p) if self.options().dry_run => dry(tool, "minutes.upload", obj(p)),
            Ok(p) => done(tool, p),
            Err(r) => r,
        }
    }

    /// 把本地音视频完整上传并创建听记（dws `minutes +upload`）。
    ///
    /// create → 预签名 PUT → complete（服务端仍在处理时有界重试）→ 读回详情。PUT 失败会取消会话；
    /// complete 结果未知时保留 sessionId、不自动取消（`minutes_upload_completion_unknown`）。
    pub async fn minutes_upload(&self, opts: MinutesUploadOptions) -> ApiResult {
        self.upload_shortcut(opts, false).await
    }

    /// 上传本地音视频创建听记并在生成后推送闪记卡片（dws `minutes +upload-and-notify`）。
    pub async fn minutes_upload_and_notify(&self, opts: MinutesUploadOptions) -> ApiResult {
        self.upload_shortcut(opts, true).await
    }

    /// 本地音视频直传听记并等待分析产物，可选思维导图和发言人洞察（dws `minutes +upload-and-analyze`）。
    ///
    /// 后续分析失败时 `ok=false`，`data` 里仍有已创建的 taskUuid 与恢复动作（用 `resume_id` 继续，不要重传）。
    pub async fn minutes_upload_and_analyze(&self, o: MinutesUploadAndAnalyzeOptions) -> ApiResult {
        let tool = "+upload-and-analyze";
        let file = some_str(&o.file).map(str::to_string);
        let resume = some_str(&o.resume_id).map(str::to_string);
        if file.is_some() == resume.is_some() {
            return fail(tool, verr("--file 与 --resume-id 必须且只能提供一个"));
        }
        let ct = positive(o.complete_timeout, 90);
        let (wait, interval, pl) = (
            positive(o.wait_timeout, 180),
            positive(o.poll_interval, 3),
            positive(o.page_limit, 100),
        );
        if ct <= 0 {
            return fail(tool, verr("--complete-timeout 必须大于 0"));
        }
        if wait <= 0 || interval <= 0 || pl <= 0 {
            return fail(tool, verr("等待超时、轮询间隔和逐字稿页数上限必须大于 0"));
        }
        let artifacts = match select_artifacts(&o.artifacts) {
            Ok(a) => a,
            Err(e) => return fail(tool, e),
        };
        let file_s = file.clone().unwrap_or_default();
        let args = UploadArgs {
            file: &file_s,
            title: &o.title,
            template_id: &o.template_id,
            input_language: &o.input_language,
            enable_message_card: o.enable_message_card,
            complete_timeout: ct,
            poll_interval: interval,
        };
        if self.options().dry_run {
            let upload = match &resume {
                Some(id) => {
                    json!({ "operation": "minutes.upload", "resume": true, "taskUuid": id, "executed": false })
                }
                None => match self.perform_upload(&args, false, tool).await {
                    Ok(p) => p,
                    Err(r) => return r,
                },
            };
            return dry(
                tool,
                "minutes.upload_and_analyze",
                obj(json!({ "upload": upload, "artifacts": artifacts,
                "mindmap": o.mindmap, "speakerInsights": o.speaker_insights })),
            );
        }
        let (id, upload) = match resume {
            Some(id) => {
                let u = json!({ "operation": "minutes.upload", "complete": true, "resumed": true, "taskUuid": id, "verified": true });
                (id, u)
            }
            None => match self.perform_upload(&args, false, tool).await {
                Ok(u) => (u["taskUuid"].as_str().unwrap_or_default().to_string(), u),
                Err(r) => return r,
            },
        };
        let (bundle, mut failures, attempts) = self
            .wait_artifacts(&id, &artifacts, pl, secs(wait), secs(interval))
            .await;
        let mut stages = vec![
            json!({ "name": "upload", "complete": true, "result": upload }),
            json!({ "name": "artifacts.wait", "complete": failures.is_empty(), "attempts": attempts }),
        ];
        if o.mindmap {
            let (result, err) = match self
                .run_mindmap(&id, secs(wait), secs(interval), true)
                .await
            {
                Ok(p) => (p, None),
                Err((p, e)) => (p, Some(e)),
            };
            let mut stage =
                json!({ "name": "mindmap", "complete": err.is_none(), "result": result });
            if let Some(e) = err {
                stage["error"] = json!(e.message);
                failures.push(json!({ "artifact": "mindmap", "error": e.message }));
            }
            stages.push(stage);
        }
        if o.speaker_insights {
            let (result, err) = match self
                .run_speaker_insights(&id, secs(wait), secs(interval), true, "")
                .await
            {
                Ok(p) => (p, None),
                Err((p, e)) => (p, Some(e)),
            };
            let mut stage =
                json!({ "name": "speaker-insights", "complete": err.is_none(), "result": result });
            if let Some(e) = err {
                stage["error"] = json!(e.message);
                failures.push(json!({ "artifact": "speaker-insights", "error": e.message }));
            }
            stages.push(stage);
        }
        let complete = failures.is_empty();
        let mut p = json!({ "operation": "minutes.upload_and_analyze", "complete": complete, "taskUuid": id,
            "stages": stages, "artifacts": bundle, "failures": failures });
        if !complete {
            p["recovery"] = json!({ "taskUuid": id,
                "nextAction": "resume analysis with +detail/+mindmap/+speaker-insights; do not upload again" });
            return composite(tool, "minutes_upload_analysis_incomplete", p);
        }
        done(tool, p)
    }

    /* ================================================================ */
    /* 思维导图 / 发言人                                                  */
    /* ================================================================ */

    /// 创建思维导图（dws `minutes mind-graph create`）。
    pub async fn minutes_mind_graph_create(&self, id: &str) -> ApiResult {
        let tool = "create_mind_graph";
        let args = required(id, "id").map(|id| json!({ "taskUuid": id }));
        self.write(
            WriteMeta::new("听记创建思维导图").to(json!({ "taskUuid": id })),
            P,
            tool,
            args,
        )
        .await
    }

    /// 查询思维导图状态（dws `minutes mind-graph status`）：taskStatus 0=处理中，1=成功，2=失败。
    pub async fn minutes_mind_graph_status(&self, id: &str) -> ApiResult {
        self.read_task("query_mind_graph_status", id).await
    }

    /// 创建听记思维导图并轮询到明确成功、失败或超时（dws `minutes +mindmap`）。
    ///
    /// 默认 timeout 90 秒、interval 3 秒；`resume=true` 只继续轮询不重复创建。失败 / 超时时 `ok=false`，
    /// `data` 里有可继续查询的 taskUuid。
    pub async fn minutes_mindmap(&self, o: MinutesPollOptions) -> ApiResult {
        let tool = "+mindmap";
        let id = match required(&o.id, "id") {
            Ok(v) => v,
            Err(e) => return fail(tool, e),
        };
        let (t, i) = (positive(o.timeout, 90), positive(o.interval, 3));
        if t <= 0 || i <= 0 {
            return fail(tool, verr("--timeout 和 --interval 必须大于 0"));
        }
        if self.options().dry_run {
            return dry(
                tool,
                "minutes.mindmap",
                obj(json!({ "taskUuid": id, "stages": ["create", "poll"] })),
            );
        }
        match self.run_mindmap(&id, secs(t), secs(i), !o.resume).await {
            Ok(p) => done(tool, p),
            Err((p, e)) => fail_data(tool, e, p),
        }
    }

    /// 替换发言人（dws `minutes speaker replace`）。
    pub async fn minutes_speaker_replace(&self, o: MinutesSpeakerReplaceOptions) -> ApiResult {
        let tool = "replace_speaker";
        let args = (|| {
            let id = required(&o.id, "id")?;
            required(&o.from, "from")?;
            required(&o.to, "to")?;
            let mut a = json!({ "taskUuid": id, "speakerNick": o.from, "targetNickName": o.to });
            if let Some(u) = o.target_uid.as_deref().filter(|u| !u.is_empty()) {
                a["targetUid"] = json!(u);
            }
            Ok(a)
        })();
        self.write(
            WriteMeta::new("听记替换发言人").to(json!({ "taskUuid": o.id })),
            P,
            tool,
            args,
        )
        .await
    }

    /// 预检逐字稿中的发言人昵称、替换后重新读回验证（dws `minutes +speaker-replace`）。
    ///
    /// 源昵称在逐字稿中不存在时拒绝写入；替换后源昵称仍存在或目标昵称数量不足时 `ok=false`。
    /// 只验证昵称数量，不证明 UID 关联。
    pub async fn minutes_speaker_replace_verified(
        &self,
        o: MinutesSpeakerReplaceOptions,
    ) -> ApiResult {
        let tool = "+speaker-replace";
        let id = match required(&o.id, "id") {
            Ok(v) => v,
            Err(e) => return fail(tool, e),
        };
        let (from, to) = (o.from.clone(), o.to.clone());
        if let Err(e) = required(&from, "from").and_then(|_| required(&to, "to")) {
            return fail(tool, e);
        }
        if from.trim() == to.trim() {
            return fail(tool, verr("--from 与 --to 不能相同"));
        }
        let pl = positive(o.page_limit, 100);
        if pl <= 0 {
            return fail(tool, verr("--page-limit 必须大于 0"));
        }
        let uid = o
            .target_uid
            .as_deref()
            .unwrap_or_default()
            .trim()
            .to_string();
        if self.options().dry_run {
            return dry(
                tool,
                "minutes.speaker_replace",
                obj(json!({ "taskUuid": id, "from": from, "to": to,
                "targetUid": uid, "remotePreconditions": ["read full transcript", "verify source speaker exists",
                "replace speaker", "read back full transcript"] })),
            );
        }
        let (before, err) = self.collect_transcript(&id, pl).await;
        if let Some(e) = err {
            return fail(tool, e);
        }
        let before_counts = speaker_counts(&before.paragraphs);
        let affected = before_counts.get(&from).copied().unwrap_or(0);
        if affected == 0 {
            return fail(tool, verr(format!("逐字稿中不存在发言人 {from:?}")));
        }
        let mut params = json!({ "taskUuid": id, "speakerNick": from, "targetNickName": to });
        if !uid.is_empty() {
            params["targetUid"] = json!(uid);
        }
        if let Err(e) = self
            .mwr(
                "听记替换发言人",
                json!({ "taskUuid": id }),
                "replace_speaker",
                params,
            )
            .await
        {
            return fail(tool, e);
        }
        let (after, err) = self.collect_transcript(&id, pl).await;
        if let Some(e) = err {
            return fail(tool, e);
        }
        let ac = speaker_counts(&after.paragraphs);
        let remaining = ac.get(&from).copied().unwrap_or(0);
        let target = ac.get(&to).copied().unwrap_or(0);
        if remaining != 0 || target < affected {
            return composite(
                tool,
                "minutes_speaker_verification_failed",
                json!({ "taskUuid": id, "fromRemaining": remaining, "targetCount": target }),
            );
        }
        done(
            tool,
            json!({ "taskUuid": id, "changed": true, "verified": true, "from": from, "to": to,
            "affectedParagraphs": affected }),
        )
    }

    /// 触发创建发言人段落总结任务（dws `minutes speaker summary create`）。
    pub async fn minutes_speaker_summary_create(&self, ids: &[String]) -> ApiResult {
        let tool = "create_speaker_summary";
        let list = csv_list(ids);
        let args = if list.is_empty() {
            Err(verr("flag --ids (or --task-uuids) is required"))
        } else {
            Ok(json!({ "uuids": list }))
        };
        self.write(
            WriteMeta::new("听记创建发言人总结").to(json!({ "uuids": list })),
            P,
            tool,
            args,
        )
        .await
    }

    /// 查询发言人段落总结结果（dws `minutes speaker summary get`）。
    pub async fn minutes_speaker_summary_get(&self, ids: &[String]) -> ApiResult {
        let tool = "get_speaker_summary";
        let list = csv_list(ids);
        if list.is_empty() {
            return fail(tool, verr("flag --ids (or --task-uuids) is required"));
        }
        self.read(P, tool, json!({ "uuids": list })).await
    }

    /// 创建发言人段落总结并轮询结果（dws `minutes +speaker-insights`）。
    ///
    /// 默认 timeout 180 秒、interval 3 秒。只有明确完成且有总结正文才 `complete=true`；pending / 超时时
    /// `ok=false`，`data.recovery` 里有续查参数（`resume=true` + `task_id`，不要重复创建）。
    pub async fn minutes_speaker_insights(&self, o: MinutesPollOptions) -> ApiResult {
        let tool = "+speaker-insights";
        let id = match required(&o.id, "id") {
            Ok(v) => v,
            Err(e) => return fail(tool, e),
        };
        let (t, i) = (positive(o.timeout, 180), positive(o.interval, 3));
        if t <= 0 || i <= 0 {
            return fail(tool, verr("--timeout 和 --interval 必须大于 0"));
        }
        let task_id = o.task_id.clone().unwrap_or_default();
        if self.options().dry_run {
            let stages = if o.resume {
                json!(["poll"])
            } else {
                json!(["create", "poll"])
            };
            return dry(
                tool,
                "minutes.speaker_insights",
                obj(json!({ "taskUuid": id, "stages": stages, "taskId": task_id })),
            );
        }
        match self
            .run_speaker_insights(&id, secs(t), secs(i), !o.resume, &task_id)
            .await
        {
            Ok(p) => done(tool, p),
            Err((p, e)) => fail_data(tool, e, p),
        }
    }

    /* ================================================================ */
    /* 热词                                                              */
    /* ================================================================ */

    /// 添加个人热词（dws `minutes hot-word add`）。
    pub async fn minutes_hot_word_add(&self, words: &[String]) -> ApiResult {
        self.hot_word_write("add_personal_hot_word", "听记添加热词", words)
            .await
    }

    /// 批量删除个人热词（dws `minutes hot-word delete`）。
    pub async fn minutes_hot_word_delete(&self, words: &[String]) -> ApiResult {
        self.hot_word_write("delete_personal_hotword", "听记删除热词", words)
            .await
    }

    async fn hot_word_write(&self, tool: &str, label: &str, words: &[String]) -> ApiResult {
        let list = csv_list(words);
        let args = if list.is_empty() {
            Err(verr("missing required flag: --words"))
        } else {
            Ok(json!({ "hotWordList": list }))
        };
        self.write(
            WriteMeta::new(label).to(json!({ "hotWordList": list })),
            P,
            tool,
            args,
        )
        .await
    }

    /// 查询我的热词列表（dws `minutes hot-word list`）。
    pub async fn minutes_hot_word_list(&self) -> ApiResult {
        self.read(P, "list_my_hotwords", json!({})).await
    }

    /// 读取个人热词、只新增缺失项并读回验证（dws `minutes +prepare-asr`）。不删除任何现有热词。
    pub async fn minutes_prepare_asr(&self, words: &[String]) -> ApiResult {
        self.asr(words, false).await
    }

    /// 把个人热词精确同步为目标集合：新增缺失项、删除多余项并读回验证（dws `minutes +sync-asr`）。
    ///
    /// 会删除目标集合之外的现有热词，调用前请确认删除范围。
    pub async fn minutes_sync_asr(&self, words: &[String]) -> ApiResult {
        self.asr(words, true).await
    }

    async fn asr(&self, words: &[String], sync: bool) -> ApiResult {
        let (tool, op) = if sync {
            ("+sync-asr", "minutes.sync_asr")
        } else {
            ("+prepare-asr", "minutes.prepare_asr")
        };
        let desired = unique(words);
        if desired.is_empty() {
            return fail(tool, verr("missing required flag: --words"));
        }
        if self.options().dry_run {
            return dry(
                tool,
                op,
                obj(
                    json!({ "desired": desired, "sync": sync, "remotePreconditions":
                ["read current hot words", "compute additions and deletions", "apply writes", "read back exact set"] }),
                ),
            );
        }
        let current = match self.mrd("list_my_hotwords", json!({})).await {
            Ok(d) => data::hot_words(&d),
            Err(e) => Err(e),
        };
        let current = match current {
            Ok(c) => c,
            Err(e) => return fail(tool, e),
        };
        let to_add = difference(&desired, &current);
        let to_delete = if sync {
            difference(&current, &desired)
        } else {
            vec![]
        };
        let mut plan = json!({ "operation": op, "before": current, "desired": desired, "add": to_add,
            "delete": to_delete, "sync": sync });
        let mut stages: Vec<Value> = Vec::new();
        for (name, tool_name, list, reason, next) in [
            (
                "add",
                "add_personal_hot_word",
                &to_add,
                "minutes_prepare_asr_add_failed",
                "review current hot words before retrying",
            ),
            (
                "delete",
                "delete_personal_hotword",
                &to_delete,
                "minutes_prepare_asr_delete_failed",
                "list hot words; additions may already be applied",
            ),
        ] {
            if list.is_empty() {
                continue;
            }
            let res = self
                .mwr(
                    &format!("听记热词 {name}"),
                    json!({ "hotWordList": list }),
                    tool_name,
                    json!({ "hotWordList": list }),
                )
                .await
                .and_then(|d| data::require_ack(&format!("hot-word {name}"), &d));
            stages.push(json!({ "name": name, "complete": res.is_ok(), "words": list }));
            if res.is_err() {
                plan["complete"] = json!(false);
                plan["stages"] = json!(stages);
                plan["recovery"] = json!({ "nextAction": next });
                return composite(tool, reason, plan);
            }
        }
        let verified = match self.mrd("list_my_hotwords", json!({})).await {
            Ok(d) => data::hot_words(&d),
            Err(e) => {
                plan["complete"] = json!(false);
                plan["stages"] = json!(stages);
                return fail_data(tool, e, plan);
            }
        };
        let verified = match verified {
            Ok(v) => v,
            Err(e) => return fail(tool, e),
        };
        let missing = difference(&desired, &verified);
        let unexpected = if sync {
            difference(&verified, &desired)
        } else {
            vec![]
        };
        let ok = missing.is_empty() && unexpected.is_empty();
        plan["complete"] = json!(ok);
        plan["verified"] = json!(ok);
        plan["after"] = json!(verified);
        plan["stages"] = json!(stages);
        if !ok {
            plan["missing"] = json!(missing);
            plan["unexpected"] = json!(unexpected);
            return composite(tool, "minutes_prepare_asr_verification_failed", plan);
        }
        done(tool, plan)
    }

    /* ================================================================ */
    /* 权限                                                              */
    /* ================================================================ */

    /// 批量添加听记成员并设置权限（dws `minutes permission add`）。
    pub async fn minutes_permission_add(&self, o: MinutesPermissionAddOptions) -> ApiResult {
        let tool = "add_member_permission";
        let ids = csv_list(&o.ids);
        let args = (|| {
            if ids.is_empty() {
                return Err(verr("flag --ids (or --uuids / --task-uuids) is required"));
            }
            let policy = o
                .policy
                .ok_or_else(|| verr("missing required flag: --policy"))?;
            if !(0..=4).contains(&policy) {
                return Err(verr("flag --policy must be an integer between 0 and 4 (0=管理员, 1=所有者, 2=可编辑, 3=可查看/下载, 4=仅查看)"));
            }
            let uids = csv_list(&o.member_uids);
            let staff = csv_list(&o.member_staff_ids);
            if uids.is_empty() == staff.is_empty() {
                return Err(verr(
                    "--member-uids 与 --member-staff-ids 必须且只能提供一个",
                ));
            }
            let mut a = json!({ "uuids": ids, "policyId": policy });
            if !uids.is_empty() {
                a["memberUids"] = json!(uids);
            } else {
                a["memberStaffIds"] = json!(staff);
            }
            if let Some(c) = o.cover {
                a["coverPermission"] = json!(if c { "true" } else { "false" });
            }
            let subs = csv_list(&o.sub_resources);
            if !subs.is_empty() {
                a["roleSubResourceIds"] = json!(subs);
            }
            Ok(a)
        })();
        self.write(
            WriteMeta::new("听记添加成员权限").to(json!({ "uuids": ids })),
            P,
            tool,
            args,
        )
        .await
    }

    /// 批量移除听记成员权限（dws `minutes permission remove`）。
    pub async fn minutes_permission_remove(
        &self,
        ids: &[String],
        member_uids: &[String],
    ) -> ApiResult {
        let tool = "remove_member_permission";
        let ids = csv_list(ids);
        let members = csv_list(member_uids);
        let args = if ids.is_empty() {
            Err(verr("flag --ids (or --uuids / --task-uuids) is required"))
        } else if members.is_empty() {
            Err(verr("missing required flag: --member-uids"))
        } else {
            Ok(json!({ "uuids": ids, "memberUids": members }))
        };
        self.write(
            WriteMeta::new("听记移除成员权限").to(json!({ "uuids": ids, "memberUids": members })),
            P,
            tool,
            args,
        )
        .await
    }

    /// 为当前用户申请听记权限（dws `minutes permission apply`）：policy 2=可编辑, 3=可查看/下载, 4=仅查看。
    pub async fn minutes_permission_apply(&self, id: &str, policy: i64) -> ApiResult {
        let tool = "apply_minutes_permission";
        let args = required(id, "id").and_then(|id| {
            if !(2..=4).contains(&policy) {
                return Err(verr("flag --policy must be an integer between 2 and 4 (2=可编辑, 3=可查看/下载, 4=仅查看)"));
            }
            Ok(json!({ "taskUuid": id, "policyId": policy }))
        });
        self.write(
            WriteMeta::new("听记申请权限").to(json!({ "taskUuid": id })),
            P,
            tool,
            args,
        )
        .await
    }

    /// 为当前用户申请语义化的听记访问权限（dws `minutes +apply-permission`）：`view` / `download` / `edit`。
    pub async fn minutes_apply_permission(&self, id: &str, permission: &str) -> ApiResult {
        let tool = "apply_minutes_permission";
        let id = match required(id, "id") {
            Ok(v) => v,
            Err(e) => return fail(tool, e),
        };
        let Some(policy) = policy_of(permission) else {
            return fail(tool, verr("--permission 只能是 view / download / edit"));
        };
        let plan = obj(json!({ "taskUuid": id, "permission": permission, "policyId": policy }));
        if self.options().dry_run {
            return dry("+apply-permission", "minutes.apply_permission", plan);
        }
        let r = self
            .write(
                WriteMeta::new("听记申请权限").to(json!({ "taskUuid": id })),
                P,
                tool,
                Ok(json!({ "taskUuid": id, "policyId": policy })),
            )
            .await;
        post_write(r, |d| {
            data::require_ack("apply permission", d)?;
            let mut p = plan.clone();
            p.insert("requested".into(), json!(true));
            p.insert(
                "result".into(),
                d.get("result").cloned().unwrap_or(Value::Null),
            );
            Ok(Value::Object(p))
        })
    }

    /// dws `executeMinutesPermissionLedger`：逐成员写，默认首错停止。
    #[allow(clippy::too_many_arguments)]
    async fn permission_ledger(
        &self,
        tool: &str,
        op: &str,
        mcp_tool: &str,
        ids: &[String],
        members: &[String],
        member_key: &str,
        failure_policy: &str,
        mut plan: Map<String, Value>,
        params: impl Fn(&str) -> Value,
    ) -> ApiResult {
        let mut results = Vec::new();
        let mut failures = Vec::new();
        let mut unattempted: Vec<String> = Vec::new();
        for (i, m) in members.iter().enumerate() {
            let label = if op == "share" {
                "听记授权成员"
            } else {
                "听记撤销成员权限"
            };
            let res = self
                .mwr(
                    label,
                    json!({ "uuids": ids, member_key: m }),
                    mcp_tool,
                    params(m),
                )
                .await
                .and_then(|d| {
                    if op == "unshare" {
                        data::require_permission_ack(op, ids, std::slice::from_ref(m), &d)
                    } else {
                        data::require_ack(op, &d)
                    }
                });
            match res {
                Ok(()) => results.push(json!({ member_key: m, "complete": true })),
                Err(e) => {
                    failures.push(json!({ member_key: m, "error": e.message }));
                    if failure_policy == "stop" {
                        unattempted.extend(members[i + 1..].iter().cloned());
                        break;
                    }
                }
            }
        }
        let ok = failures.is_empty();
        plan.insert("complete".into(), json!(ok));
        plan.insert("succeeded".into(), json!(results.len()));
        plan.insert("failed".into(), json!(failures.len()));
        plan.insert("unattempted".into(), json!(unattempted));
        plan.insert("results".into(), json!(results));
        plan.insert("failures".into(), json!(failures));
        if !ok {
            return composite(tool, "minutes_permission_partial", Value::Object(plan));
        }
        done(tool, Value::Object(plan))
    }

    /// 按成员逐项授予一个或多个听记权限，输出可审计的部分写入台账（dws `minutes +share`）。
    ///
    /// 每个成员一次 `add_member_permission`；`failure_policy=stop`（默认）首错停止，未执行的成员列在
    /// `data.unattempted`。写回执不证明成员最终权限。
    pub async fn minutes_share(&self, o: MinutesShareOptions) -> ApiResult {
        let tool = "+share";
        let ids = unique(&o.ids);
        let uids = unique(&o.member_uids);
        let staff = unique(&o.member_staff_ids);
        if uids.is_empty() == staff.is_empty() {
            return fail(
                tool,
                verr("--member-uids 与 --member-staff-ids 必须且只能提供一个"),
            );
        }
        let (members, prop, key) = if !staff.is_empty() {
            (staff, "memberStaffIds", "memberStaffId")
        } else {
            (uids, "memberUids", "memberUid")
        };
        if ids.is_empty() || ids.len() > 50 || members.is_empty() || members.len() > 50 {
            return fail(tool, verr("听记和成员标识数量必须各为 1..50"));
        }
        let Some(policy) = policy_of(&o.permission) else {
            return fail(tool, verr("--permission 只能是 view / download / edit"));
        };
        let subs = unique(&o.sub_resources);
        if let Some(s) = subs
            .iter()
            .find(|s| !["OrigContent", "Summary", "Analysis", "Note"].contains(&s.as_str()))
        {
            return fail(
                tool,
                verr(format!(
                    "--sub-resources 取值 {s:?} 无效，可选 OrigContent / Summary / Analysis / Note"
                )),
            );
        }
        let fp = o.failure_policy.clone().unwrap_or_else(|| "stop".into());
        if fp != "stop" && fp != "continue" {
            return fail(tool, verr("--failure-policy 只能是 stop / continue"));
        }
        let mut options = json!({ "policyId": policy });
        if let Some(c) = o.cover {
            options["coverPermission"] = json!(c.to_string());
        }
        if !subs.is_empty() {
            options["roleSubResourceIds"] = json!(subs);
        }
        let mut plan = obj(
            json!({ "operation": "minutes.share", "taskUuids": ids, "memberCount": members.len(), "members": members }),
        );
        if self.options().dry_run {
            plan.insert("failurePolicy".into(), json!(fp));
            plan.insert("permission".into(), json!(o.permission));
            plan.insert("options".into(), options);
            return dry(tool, "minutes.share", plan);
        }
        let params = |m: &str| {
            let mut p = options.clone();
            p["uuids"] = json!(ids);
            p[prop] = json!([m]);
            p
        };
        self.permission_ledger(
            tool,
            "share",
            "add_member_permission",
            &ids,
            &members,
            key,
            &fp,
            plan,
            params,
        )
        .await
    }

    /// 按成员逐项移除一个或多个听记权限（dws `minutes +unshare`）。
    ///
    /// 先逐个读取听记基础信息做预检；随后每个成员一次 `remove_member_permission`，并校验 resultMap
    /// 覆盖每个听记 × 成员。任何部分失败都 `ok=false`。
    pub async fn minutes_unshare(&self, o: MinutesUnshareOptions) -> ApiResult {
        let tool = "+unshare";
        let ids = unique(&o.ids);
        let members = unique(&o.member_uids);
        if ids.is_empty() || ids.len() > 50 || members.is_empty() || members.len() > 50 {
            return fail(tool, verr("听记和成员 UID 数量必须各为 1..50"));
        }
        let fp = o.failure_policy.clone().unwrap_or_else(|| "stop".into());
        if fp != "stop" && fp != "continue" {
            return fail(tool, verr("--failure-policy 只能是 stop / continue"));
        }
        let mut plan = obj(
            json!({ "operation": "minutes.unshare", "taskUuids": ids, "memberCount": members.len(), "members": members }),
        );
        if self.options().dry_run {
            plan.insert("failurePolicy".into(), json!(fp));
            return dry(tool, "minutes.unshare", plan);
        }
        for id in &ids {
            let r = match self
                .mrd("get_minutes_basic_info", json!({ "taskUuid": id }))
                .await
            {
                Ok(d) => data::basic(id, &d).map(|_| ()),
                Err(e) => Err(e),
            };
            if let Err(e) = r {
                return fail(
                    tool,
                    DtError {
                        message: format!("minutes unshare preflight for {id}: {}", e.message),
                        ..e
                    },
                );
            }
        }
        let params = |m: &str| json!({ "uuids": ids, "memberUids": [m] });
        self.permission_ledger(
            tool,
            "unshare",
            "remove_member_permission",
            &ids,
            &members,
            "memberUid",
            &fp,
            plan,
            params,
        )
        .await
    }

    /* ================================================================ */
    /* 标签                                                              */
    /* ================================================================ */

    /// 查询我的听记标签 / 分组列表（dws `minutes tag list`）。
    pub async fn minutes_tag_list(&self) -> ApiResult {
        self.read(P, "query_user_tag_list", json!({})).await
    }

    /// 根据标签 ID 查询听记列表（dws `minutes tag query`）：`limit` → maxResults，`cursor` → nextToken。
    pub async fn minutes_tag_query(
        &self,
        tag_id: &str,
        limit: Option<i64>,
        cursor: Option<&str>,
    ) -> ApiResult {
        let tool = "query_minutes_by_tag_id";
        let tag = match required(tag_id, "tag-id") {
            Ok(v) => v,
            Err(e) => return fail(tool, e),
        };
        let mut a = json!({ "tagId": tag });
        if let Some(l) = limit {
            a["maxResults"] = json!(l);
        }
        if let Some(c) = cursor.filter(|c| !c.is_empty()) {
            a["nextToken"] = json!(c);
        }
        self.read(P, tool, a).await
    }

    /// 创建听记自定义标签（dws `minutes tag create`）：名称非空白且最多 50 个 UTF-16 单元。
    pub async fn minutes_tag_create(&self, display_name: &str) -> ApiResult {
        let tool = "create_minutes_tag";
        let args = if display_name.trim().is_empty() || utf16_len(display_name) > 50 {
            Err(verr("--display-name必须非空白且不超过50个UTF-16单元"))
        } else {
            Ok(json!({ "displayName": display_name }))
        };
        self.mcp_write(
            tool,
            "听记创建标签",
            json!({ "displayName": display_name }),
            args,
        )
        .await
    }

    /// 删除听记自定义标签定义（dws `minutes tag delete`）：随后异步清理所有关联，幂等。
    pub async fn minutes_tag_delete(&self, tag_id: &str) -> ApiResult {
        let tool = "delete_minutes_tag";
        let args = required(tag_id, "tag-id").map(|t| json!({ "tagId": t }));
        self.mcp_write(tool, "听记删除标签", json!({ "tagId": tag_id }), args)
            .await
    }

    /// 为一条听记添加标签（dws `minutes tag add`）：增量关联，逐项结果不完整时 `ok=false`。
    pub async fn minutes_tag_add(
        &self,
        id: &str,
        tag_ids: &[String],
        locale: Option<&str>,
    ) -> ApiResult {
        let tool = "add_tags_to_minutes";
        let args = required(id, "id").and_then(|id| {
            let mut a = json!({ "taskUuid": id, "tagIds": self::tag_ids(tag_ids)? });
            if let Some(l) = locale.filter(|l| !l.is_empty()) {
                a["locale"] = json!(l);
            }
            Ok(a)
        });
        self.mcp_write(tool, "听记添加标签", json!({ "taskUuid": id }), args)
            .await
    }

    /// 从一条听记移除标签关联（dws `minutes tag remove`）：不删除标签定义。
    pub async fn minutes_tag_remove(&self, id: &str, tag_ids: &[String]) -> ApiResult {
        let tool = "remove_tags_from_minutes";
        let args = required(id, "id")
            .and_then(|id| Ok(json!({ "taskUuid": id, "tagIds": self::tag_ids(tag_ids)? })));
        self.mcp_write(tool, "听记移除标签", json!({ "taskUuid": id }), args)
            .await
    }

    async fn mcp_write(
        &self,
        tool: &str,
        label: &str,
        to: Value,
        args: DtResult<Value>,
    ) -> ApiResult {
        let sent = args.as_ref().ok().cloned().unwrap_or(Value::Null);
        let r = self
            .write(WriteMeta::new(label).to(to), P, tool, args)
            .await;
        mcp_project(tool, &sent, r)
    }

    async fn mcp_read(&self, tool: &str, args: Value) -> ApiResult {
        let r = self.read(P, tool, args.clone()).await;
        mcp_project(tool, &args, r)
    }

    /* ================================================================ */
    /* 纪要模板                                                          */
    /* ================================================================ */

    /// 分页查询系统纪要模板（dws `minutes template list-system`）：`limit` 1..=50（默认 20），
    /// `locale` 默认 `zh_CN`；续页原样传入上一页的 `nextToken` 并保持相同 locale。
    pub async fn minutes_template_list_system(
        &self,
        limit: Option<i64>,
        cursor: Option<&str>,
        locale: Option<&str>,
    ) -> ApiResult {
        let tool = "list_system_templates";
        let mut a = match template_page_args(limit, 20, 50, cursor) {
            Ok(a) => a,
            Err(e) => return fail(tool, e),
        };
        a["locale"] = json!(locale.unwrap_or("zh_CN"));
        self.mcp_read(tool, a).await
    }

    /// 分页查询个人纪要模板（dws `minutes template list-custom`）：`limit` 1..=10（默认 5）。
    pub async fn minutes_template_list_custom(
        &self,
        limit: Option<i64>,
        cursor: Option<&str>,
    ) -> ApiResult {
        let tool = "list_custom_templates";
        match template_page_args(limit, 5, 10, cursor) {
            Ok(a) => self.mcp_read(tool, a).await,
            Err(e) => fail(tool, e),
        }
    }

    /// 创建个人纪要模板（dws `minutes template create`）。`brief_intro` 省略或空串由服务异步生成。
    pub async fn minutes_template_create(
        &self,
        title: &str,
        prompt: &str,
        brief_intro: Option<&str>,
    ) -> ApiResult {
        let tool = "create_custom_template";
        let args = template_title_ok(title).and_then(|_| {
            template_prompt_ok(prompt)?;
            let mut a = json!({ "title": title, "prompt": prompt });
            if let Some(b) = brief_intro.filter(|b| !b.is_empty()) {
                a["briefIntro"] = json!(b);
            }
            Ok(a)
        });
        self.mcp_write(tool, "听记创建纪要模板", json!({ "title": title }), args)
            .await
    }

    /// 修改个人纪要模板（dws `minutes template update`）：省略的字段保留旧值，不重新生成已有听记。
    pub async fn minutes_template_update(&self, o: MinutesTemplateUpdateOptions) -> ApiResult {
        let tool = "update_custom_template";
        let args = (|| {
            let key = required(&o.template_key, "template-key")?;
            if o.title.is_none() && o.prompt.is_none() && o.brief_intro.is_none() {
                return Err(verr(
                    "title、prompt、brief-intro至少显式提供一项，空简介也算显式提供",
                ));
            }
            let mut a = json!({ "templateKey": key });
            if let Some(t) = &o.title {
                template_title_ok(t)?;
                if !t.is_empty() {
                    a["title"] = json!(t);
                }
            }
            if let Some(p) = &o.prompt {
                template_prompt_ok(p)?;
                a["prompt"] = json!(p);
            }
            if let Some(b) = &o.brief_intro {
                a["briefIntro"] = json!(b);
            }
            Ok(a)
        })();
        self.mcp_write(
            tool,
            "听记修改纪要模板",
            json!({ "templateKey": o.template_key }),
            args,
        )
        .await
    }

    /// 删除个人纪要模板（dws `minutes template delete`）：幂等；`wasDefault=null` 表示原默认状态未知。
    pub async fn minutes_template_delete(&self, template_key: &str) -> ApiResult {
        let tool = "delete_custom_template";
        let args = required(template_key, "template-key").map(|k| json!({ "templateKey": k }));
        self.mcp_write(
            tool,
            "听记删除纪要模板",
            json!({ "templateKey": template_key }),
            args,
        )
        .await
    }

    /// 设置后续听记的默认纪要模板（dws `minutes template set-default`）：系统 `template_id` 与个人
    /// `template_key` 二选一；个人模板回执 `templateId=diy`。
    pub async fn minutes_template_set_default(
        &self,
        o: MinutesSetDefaultTemplateOptions,
    ) -> ApiResult {
        let tool = "set_default_template";
        let args = (|| {
            for (name, v) in [
                ("template-id", &o.template_id),
                ("template-key", &o.template_key),
            ] {
                if v.as_deref().is_some_and(|s| s.trim().is_empty()) {
                    return Err(verr(format!("--{name}不能是空白；未选字段请省略")));
                }
            }
            if o.template_id.as_deref().map(str::trim) == Some("diy") {
                return Err(verr("个人模板请使用--template-key，--template-id不能填diy"));
            }
            let mut a = Map::new();
            match (some_str(&o.template_id), some_str(&o.template_key)) {
                (Some(id), None) => {
                    a.insert("templateId".into(), json!(id));
                }
                (None, Some(key)) => {
                    a.insert("templateKey".into(), json!(key));
                }
                _ => return Err(verr("--template-id 与 --template-key 必须且只能提供一个")),
            }
            if let Some(l) = o.locale.as_deref().filter(|l| !l.is_empty()) {
                a.insert("locale".into(), json!(l));
            }
            Ok(Value::Object(a))
        })();
        let to = json!({ "templateId": o.template_id, "templateKey": o.template_key });
        self.mcp_write(tool, "听记设置默认纪要模板", to, args).await
    }

    /* ================================================================ */
    /* 语音备忘                                                          */
    /* ================================================================ */

    /// 查询语音备忘、AI 通话与 AI 对话列表（dws `minutes audio-memo list`）。
    pub async fn minutes_audio_memo_list(&self, o: MinutesAudioMemoListOptions) -> ApiResult {
        let tool = "list_audio_memos";
        let args = (|| {
            let max = o.max.unwrap_or(200);
            if max <= 0 || max > 1000 {
                return Err(verr("flag --max must be between 1 and 1000"));
            }
            let mut a = json!({ "pageSize": max });
            if let Some(c) = o.cursor {
                if c < 0 {
                    return Err(verr("flag --cursor must be >= 0"));
                }
                a["cursor"] = json!(c);
            }
            let (s, e) = flex_range(&o.start, &o.end)?;
            let fmt = |ms: i64| {
                use chrono::TimeZone;
                chrono::FixedOffset::east_opt(8 * 3600)
                    .unwrap()
                    .timestamp_millis_opt(ms)
                    .single()
                    .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
                    .unwrap_or_default()
            };
            if let Some(s) = s {
                a["startTime"] = json!(fmt(s));
            }
            if let Some(e) = e {
                a["endTime"] = json!(fmt(e));
            }
            Ok(a)
        })();
        match args {
            Ok(a) => self.read(P, tool, a).await,
            Err(e) => fail(tool, e),
        }
    }

    /* ================================================================ */
    /* 归档导出                                                          */
    /* ================================================================ */

    /// 把听记文本产物清理签名凭据后写入工作目录内的新目录，并生成清理台账（dws `minutes +export-pack`）。
    ///
    /// 产物写成 `<artifact>.json`（摘要为 `summary.md`）与 `manifest.json`；先写临时目录、凭据扫描通过后
    /// 才原子改名发布。目标目录已存在时拒绝。`include_media` 时同时下载音视频到 `media/`。
    pub async fn minutes_export_pack(&self, o: MinutesExportPackOptions) -> ApiResult {
        let tool = "+export-pack";
        let id = match required(&o.id, "id") {
            Ok(v) => v,
            Err(e) => return fail(tool, e),
        };
        let pl = positive(o.page_limit, 100);
        if pl <= 0 {
            return fail(tool, verr("--page-limit 必须大于 0"));
        }
        if let Err(e) = files::validate_output(&o.output) {
            return fail(tool, e);
        }
        let artifacts = match select_artifacts(&o.artifacts) {
            Ok(a) => a,
            Err(e) => return fail(tool, e),
        };
        let (bundle, failures) = self.collect_artifacts(&id, &artifacts, pl, true).await;
        if !failures.is_empty() {
            return composite(
                tool,
                "minutes_export_pack_incomplete",
                json!({ "operation": "minutes.export_pack",
                "complete": false, "taskUuid": id, "failures": failures, "published": false }),
            );
        }
        let cwd = self.options().cwd.clone();
        let (target, relative, parent) = match prepare_export_target(&cwd, &o.output) {
            Ok(x) => x,
            Err(e) => return fail(tool, e),
        };
        let temp = parent.join(format!(
            ".dws-minutes-export-{}",
            uuid::Uuid::new_v4().simple()
        ));
        if let Err(e) = std::fs::create_dir(&temp) {
            return fail(tool, DtError::api(format!("创建临时目录失败: {e}")));
        }
        let res = self
            .export_into(&id, &temp, &artifacts, &bundle, o.include_media)
            .await;
        let mut manifest = match res {
            Ok(m) => m,
            Err(r) => {
                let _ = std::fs::remove_dir_all(&temp);
                return r;
            }
        };
        if export::scan(&temp, &artifacts, o.include_media).is_err() {
            let _ = std::fs::remove_dir_all(&temp);
            return composite(
                tool,
                "minutes_export_sensitive_content",
                json!({ "operation": "minutes.export_pack",
                "complete": false, "taskUuid": id, "published": false, "sanitized": false }),
            );
        }
        if let Err(e) = std::fs::rename(&temp, &target) {
            let _ = std::fs::remove_dir_all(&temp);
            return fail(tool, DtError::api(format!("发布听记归档目录失败: {e}")));
        }
        manifest.insert("published".into(), json!(true));
        manifest.insert("path".into(), json!(relative));
        manifest.insert(
            "manifest".into(),
            json!(format!("{relative}/manifest.json")),
        );
        done(tool, Value::Object(manifest))
    }

    async fn export_into(
        &self,
        id: &str,
        temp: &Path,
        artifacts: &[String],
        bundle: &Map<String, Value>,
        include_media: bool,
    ) -> Result<Map<String, Value>, ApiResult> {
        let tool = "+export-pack";
        let io = |e: std::io::Error| fail(tool, DtError::api(format!("写入归档失败: {e}")));
        let mut file_map = Map::new();
        let mut total = 0;
        for name in artifacts {
            let (value, n) = export::sanitize(bundle.get(name).unwrap_or(&Value::Null));
            total += n;
            let filename = if name == "summary" {
                "summary.md".to_string()
            } else {
                format!("{name}.json")
            };
            let path = temp.join(&filename);
            let bytes = if name == "summary" {
                value.as_str().unwrap_or_default().as_bytes().to_vec()
            } else {
                let mut b = serde_json::to_vec_pretty(&value).unwrap_or_default();
                b.push(b'\n');
                b
            };
            std::fs::write(&path, &bytes).map_err(io)?;
            file_map.insert(
                name.clone(),
                json!({ "file": filename, "sizeBytes": bytes.len(),
                "complete": true, "sanitized": true, "redactionCount": n }),
            );
        }
        if include_media {
            let url = match self
                .mrd("query_minutes_audio_url", json!({ "taskUuid": id }))
                .await
            {
                Ok(d) => data::media_url(&d),
                Err(e) => Err(e),
            }
            .map_err(|e| fail(tool, e))?;
            let media = temp.join("media");
            std::fs::create_dir(&media).map_err(io)?;
            let preferred = format!("{id}{}", media_extension(&url));
            let dest = media.join(files::download_filename(&url, &preferred));
            let info = files::DownloadInfo {
                url: url.clone(),
                headers: vec![],
                preferred_name: preferred,
            };
            let n = files::download_atomically(&info, &dest, false)
                .await
                .map_err(|_| fail(tool, DtError::api("听记媒体下载失败；未发布归档")))?;
            let rel = format!(
                "media/{}",
                dest.file_name().unwrap_or_default().to_string_lossy()
            );
            file_map.insert(
                "media".into(),
                json!({ "file": rel, "sizeBytes": n, "complete": true }),
            );
        }
        let kinds: Vec<&str> = if total > 0 {
            vec!["signed_url_or_credential"]
        } else {
            vec![]
        };
        let manifest = obj(
            json!({ "version": 1, "operation": "minutes.export_pack", "taskUuid": id, "complete": true,
            "generatedAt": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "files": file_map, "sanitized": true, "redactionCount": total, "sanitizationScope": "text_artifacts",
            "redactionKinds": kinds, "offlineImagesComplete": false }),
        );
        let mut b = serde_json::to_vec_pretty(&manifest).unwrap_or_default();
        b.push(b'\n');
        std::fs::write(temp.join("manifest.json"), b).map_err(io)?;
        Ok(manifest)
    }
}

/// 模板列表的分页参数（dws `validateMinutesTemplateList`）。
fn template_page_args(
    limit: Option<i64>,
    default: i64,
    max: i64,
    cursor: Option<&str>,
) -> DtResult<Value> {
    let l = limit.unwrap_or(default);
    if l < 1 || l > max {
        return Err(verr("--limit超出允许范围"));
    }
    let mut a = json!({ "maxResults": l });
    if let Some(c) = cursor {
        if c.trim().is_empty() {
            return Err(verr("--cursor不能是空白；首页请省略"));
        }
        a["nextToken"] = json!(c);
    }
    Ok(a)
}

/// dws `minutesUploadFailure`。
fn upload_failure(
    tool: &str,
    stage: &str,
    sid: &str,
    cancelled: bool,
    cancel_err: Option<DtError>,
    cause: DtError,
) -> ApiResult {
    let mut d =
        json!({ "stage": stage, "sessionId": sid, "cancelled": cancelled, "cause": cause.message });
    if let Some(c) = cancel_err {
        d["cancelError"] = json!(c.message);
    }
    fail_data(
        tool,
        DtError::api(format!("听记上传在 {stage} 阶段失败")).with_code("minutes_upload_failed"),
        d,
    )
}

/// dws `minutesUploadCompletionUnknown`：complete 结果未知，保留会话、不自动取消。
fn completion_unknown(tool: &str, sid: &str, attempts: i64, cause: DtError) -> ApiResult {
    let d = json!({ "stage": "complete", "sessionId": sid, "completeAttempts": attempts, "cancelled": false,
        "remoteEffect": "unknown", "cause": cause.message,
        "recovery": { "action": "verify_before_cancel",
            "nextAction": "保留 sessionId；先重试 complete_upload_session 或查询最近听记确认服务端状态，只有明确证明未完成时才取消会话" } });
    fail_data(
        tool,
        DtError::api("听记上传 complete 请求的远端结果未知；为避免破坏可能已完成的上传，已保留会话且未自动取消")
            .with_code("minutes_upload_completion_unknown"),
        d,
    )
}

/// dws `prepareExportTarget`：工作目录内的新目录（父目录逐级创建、拒绝符号链接、目标必须不存在）。
/// 返回（目标绝对路径，正斜杠相对路径，父目录）。
fn prepare_export_target(cwd: &Path, output: &str) -> DtResult<(PathBuf, String, PathBuf)> {
    files::validate_output(output)?;
    let base =
        std::fs::canonicalize(cwd).map_err(|e| DtError::api(format!("无法解析工作目录: {e}")))?;
    let mut rel = PathBuf::new();
    for c in Path::new(output.trim()).components() {
        match c {
            Component::Normal(p) => rel.push(p),
            Component::ParentDir => {
                rel.pop();
            }
            _ => {}
        }
    }
    if rel.as_os_str().is_empty() {
        return Err(verr(
            "LOCAL_FILE_EXISTS: 目标目录已存在；请选择新的输出路径",
        ));
    }
    let target = base.join(&rel);
    let parent = target
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| base.clone());
    let mut cur = base;
    if let Some(prel) = rel.parent() {
        for c in prel.components() {
            cur.push(c);
            match std::fs::symlink_metadata(&cur) {
                Err(_) => std::fs::create_dir(&cur)
                    .map_err(|e| DtError::api(format!("创建目录失败: {e}")))?,
                Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
                    return Err(verr("LOCAL_PATH_UNSAFE: 输出父路径不是安全目录"))
                }
                Ok(_) => {}
            }
        }
    }
    if std::fs::symlink_metadata(&target).is_ok() {
        return Err(verr(
            "LOCAL_FILE_EXISTS: 目标目录已存在；请选择新的输出路径",
        ));
    }
    let relative = rel.to_string_lossy().replace('\\', "/");
    Ok((target, relative, parent))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(csv_values(" a, 'b' ,,\"c\" "), vec!["a", "b", "c"]);
        assert_eq!(csv_values("[\"x\",\" y \"]"), vec!["x", "y"]);
        assert_eq!(unique(&["a,b".into(), "b, c".into()]), vec!["a", "b", "c"]);
        assert_eq!(
            difference(&["c".into(), "a".into()], &["a".into()]),
            vec!["c"]
        );
        assert_eq!(tag_ids(&["t1, t2,t1".into()]).unwrap(), vec!["t1", "t2"]);
        assert!(tag_ids(&["t1,,t2".into()]).is_err());
        assert!(tag_ids(&[(1..=21)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join(",")])
        .is_err());
        assert_eq!(
            missing_markdown_images("![a](u1) ![b](u2)", "![a](u1)"),
            vec!["u2"]
        );
        assert_eq!(media_extension("https://x/y/Z.MP3?sig=1"), ".mp3");
        assert!(rfc3339_range(
            &Some("2026-01-02T00:00:00+08:00".into()),
            &Some("2026-01-01T00:00:00+08:00".into())
        )
        .is_err());
        assert!(select_artifacts(&["summary,bogus".into()]).is_err());
    }
}

/* ------------------------------------------------------------------ */
/* smart 组合命令（dws internal/shortcut/smart/{latest_minutes,          */
/* minutes_search,transcript,action_items,replace_batch}.go）            */
/* ------------------------------------------------------------------ */

/// dws `minutesdata.timestamp`：数字、数字字符串或 RFC3339（换算成纳秒，只用于比较）。
fn smart_time(item: &Value) -> Option<f64> {
    ["createTime", "gmtCreate", "startTime", "createTimeStart"].iter().find_map(|k| match item.get(*k)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok().or_else(|| {
            chrono::DateTime::parse_from_rfc3339(s.trim())
                .ok()
                .and_then(|t| t.timestamp_nanos_opt())
                .map(|n| n as f64)
        }),
        _ => None,
    })
}

/// dws `minutesdata.LatestTaskUUID`：按创建 / 开始时间取最新；列表为空返回空串。
fn smart_latest(page: &Page) -> DtResult<String> {
    let mut best: Option<(f64, String)> = None;
    for (i, item) in page.items.iter().enumerate() {
        let id = task_uuid(item);
        if id.is_empty() {
            return Err(bad(format!("minutes list item {i} has no task UUID")));
        }
        if let Some(t) = smart_time(item) {
            if best.as_ref().is_none_or(|(b, _)| t > *b) {
                best = Some((t, id));
            }
        }
    }
    match best {
        Some((_, id)) => Ok(id),
        None if page.items.is_empty() => Ok(String::new()),
        None => Err(bad("minutes list is non-empty but no item has a comparable creation/start time")),
    }
}

/// 一条替换规则（`minutes_replace_batch`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplacePair {
    pub original: String,
    pub replacement: String,
}

impl ReplacePair {
    /// 解析 `"原文=>替换"`。
    pub fn parse(raw: &str) -> DtResult<ReplacePair> {
        let Some((o, r)) = raw.split_once("=>") else {
            return Err(verr(format!("替换规则 {raw:?} 缺少分隔符 \"=>\"，应为 \"原文=>替换\"")));
        };
        Ok(ReplacePair { original: o.trim().to_string(), replacement: r.trim().to_string() })
    }

    /// 解析 JSON：`[{source|originalText, replacement|replacedText}]` 或 `{"replacements": [...]}`。
    pub fn parse_json(v: &Value) -> DtResult<Vec<ReplacePair>> {
        let arr = v
            .as_array()
            .or_else(|| v.get("replacements").and_then(Value::as_array))
            .ok_or_else(|| verr("json 必须是替换规则数组或 {\"replacements\":[...]}"))?;
        if arr.is_empty() {
            return Err(verr("json 至少需要一条替换规则"));
        }
        arr.iter()
            .enumerate()
            .map(|(i, it)| {
                let s = |a: &str, b: &str| {
                    let x = it.get(a).and_then(Value::as_str).unwrap_or_default();
                    if x.is_empty() { it.get(b).and_then(Value::as_str).unwrap_or_default() } else { x }.trim().to_string()
                };
                let original = s("source", "originalText");
                if original.is_empty() {
                    return Err(verr(format!("json 第 {i} 条规则缺少 source/originalText")));
                }
                Ok(ReplacePair { original, replacement: s("replacement", "replacedText") })
            })
            .collect()
    }
}

/// 收集逐字稿里的文本字段（paragraph / sentence / word / text / content），用于替换前后比对。
fn transcript_text(paragraphs: &[Value]) -> DtResult<String> {
    if paragraphs.is_empty() {
        return Err(bad("逐字稿为空，无法证明文字替换目标或写入结果"));
    }
    fn walk(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(m) => {
                for (k, c) in m {
                    match (k.as_str(), c) {
                        ("paragraph" | "sentence" | "word" | "text" | "content", Value::String(s)) if !s.is_empty() => out.push(s.clone()),
                        ("paragraph" | "sentence" | "word" | "text" | "content", Value::String(_)) => {}
                        _ => walk(c, out),
                    }
                }
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    let mut parts = Vec::new();
    paragraphs.iter().for_each(|p| walk(p, &mut parts));
    if parts.is_empty() {
        return Err(bad("逐字稿没有可验证的文本字段"));
    }
    Ok(parts.join("\n"))
}

/// dws `replaceReadbackVerified`。
fn replace_verified(before: &str, after: &str, p: &ReplacePair, before_src: usize, before_dst: usize) -> bool {
    if before == after {
        return false;
    }
    let after_src = after.matches(p.original.as_str()).count();
    if p.replacement.is_empty() {
        return after_src < before_src;
    }
    let after_dst = after.matches(p.replacement.as_str()).count();
    if p.replacement.contains(&p.original) {
        return after_dst > before_dst;
    }
    after_src < before_src && after_dst > before_dst
}

/// `minutes_transcript` 选项（dws `minutes +transcript`）。
#[derive(Debug, Clone, Default)]
pub struct MinutesTranscriptOptions {
    /// 听记 taskUuid；省略时取我最新的一条
    pub id: Option<String>,
    /// 只在自动选最新一条时用来缩小候选
    pub keyword: Option<String>,
    /// `0` 正序（默认）/ `1` 倒序
    pub direction: Option<String>,
    /// 起始 nextToken
    pub cursor: Option<String>,
    /// 只读一页
    pub single_page: bool,
    /// 自动翻页上限，默认 100
    pub page_limit: Option<i64>,
}

impl DingTalkBot {
    /// 我创建的听记里最新一条的 taskUuid（可按关键词缩小范围）；没有听记时报“暂无妙记”。
    async fn smart_latest_minutes(&self, keyword: Option<&str>) -> DtResult<String> {
        let mut a = json!({ "belongingConditionId": "created", "maxResults": 20 });
        if let Some(k) = keyword.filter(|k| !k.is_empty()) {
            a["keyword"] = json!(k);
        }
        let d = self.mrd(LIST_TOOL, a).await?;
        let id = smart_latest(&data::parse_list_page(&d)?)?;
        if id.is_empty() {
            return Err(verr("暂无妙记"));
        }
        Ok(id)
    }

    /// 读完整逐字稿并拼出文本（替换前后比对用）。
    async fn transcript_full_text(&self, id: &str, limit: i64) -> DtResult<String> {
        let (t, e) = self.collect_transcript_with(id, "0", "", false, limit).await;
        match e {
            Some(e) => Err(e),
            None => transcript_text(&t.paragraphs),
        }
    }

    /// 我最新一条听记的基础信息（dws `minutes +latest`）。只读。
    pub async fn minutes_latest(&self, keyword: Option<&str>) -> ApiResult {
        let tool = "get_minutes_basic_info";
        let r = async {
            let id = self.smart_latest_minutes(keyword).await?;
            let d = self.mrd(tool, json!({ "taskUuid": id })).await?;
            data::basic(&id, &d).map(Value::Object)
        }
        .await;
        match r {
            Ok(v) => done(tool, v),
            Err(e) => fail(tool, e),
        }
    }

    /// 按关键词搜索我创建的听记，最多 20 条（dws `minutes +minutes-search`）。返回 `{count, minutes}`。只读。
    pub async fn minutes_search_mine(&self, query: &str) -> ApiResult {
        let r = async {
            let q = required(query, "query")?;
            let d = self
                .mrd(LIST_TOOL, json!({ "belongingConditionId": "created", "maxResults": 20, "keyword": q }))
                .await?;
            let rows = data::project_list(&data::parse_list_page(&d)?)?;
            Ok::<_, DtError>(json!({ "count": rows.len(), "minutes": rows }))
        }
        .await;
        match r {
            Ok(v) => done(LIST_TOOL, v),
            Err(e) => fail(LIST_TOOL, e),
        }
    }

    /// 读取指定或最新一条听记的完整逐字稿（dws `minutes +transcript`）。
    ///
    /// 默认跟随 nextToken 读完并去重；返回 `{taskUuid, direction, complete, pages, paragraphCount,
    /// duplicateCount, paragraphList, nextToken?}`。中途失败时 `ok=false`，已读到的段落仍在 `data`。只读。
    pub async fn minutes_transcript(&self, o: MinutesTranscriptOptions) -> ApiResult {
        let tool = "get_minutes_transcription";
        let dir = o.direction.clone().filter(|d| !d.is_empty()).unwrap_or_else(|| "0".into());
        if dir != "0" && dir != "1" {
            return fail(tool, verr("--direction 只能是 0 或 1"));
        }
        let limit = o.page_limit.unwrap_or(100);
        if limit <= 0 {
            return fail(tool, verr("--page-limit 必须大于 0"));
        }
        let id = match o.id.clone().filter(|i| !i.trim().is_empty()) {
            Some(i) => i.trim().to_string(),
            None => match self.smart_latest_minutes(o.keyword.as_deref()).await {
                Ok(i) => i,
                Err(e) => return fail(LIST_TOOL, e),
            },
        };
        let (t, err) = self
            .collect_transcript_with(&id, &dir, o.cursor.as_deref().unwrap_or_default(), o.single_page, limit)
            .await;
        let payload = transcript_payload(&id, &dir, &t);
        match err {
            None => done(tool, payload),
            Some(e) => fail_data(
                tool,
                DtError::api(format!("逐字稿读取不完整：已读取 {} 页、{} 个段落（{}）", t.pages, t.paragraphs.len(), e.message))
                    .with_code("minutes_transcript_incomplete"),
                payload,
            ),
        }
    }

    /// 指定或最新一条听记里已抽取的行动项（dws `minutes +action-items`）。只读，不会创建钉钉待办。
    ///
    /// 只有服务端明确返回的数组才算结果；空数组表示确实没有行动项，响应异常时 `ok=false`。
    pub async fn minutes_action_items(&self, id: Option<&str>) -> ApiResult {
        let tool = "list_minutes_todos";
        let id = match id.map(str::trim).filter(|i| !i.is_empty()) {
            Some(i) => i.to_string(),
            None => match self.smart_latest_minutes(None).await {
                Ok(i) => i,
                Err(e) => return fail(LIST_TOOL, e),
            },
        };
        let fact = match self.mrd(tool, json!({ "taskUuid": id })).await {
            Ok(d) => data::inspect_todos(&id, &d),
            Err(e) => data::Todos::failed(&id, &e),
        };
        match fact.err() {
            Ok(()) => done(tool, fact.payload()),
            Err(e) => fail_data(tool, e, Value::Object(fact.ledger())),
        }
    }

    /// 预检并批量执行多组文字替换（dws `minutes +replace-batch`）。写操作，会同时影响逐字稿和摘要。
    ///
    /// 先读完整逐字稿确认每条原文都存在（有一条不存在就不写入），再逐条写入并重新读取逐字稿核对。
    /// `continue_on_failure=false`（默认）时首错即停，剩下的标为 unattempted。底层不是事务、没有回滚；
    /// 有任何失败 `ok=false`，`data` 里是 `{applied, failed, unattempted, results}` 账本。
    pub async fn minutes_replace_batch(
        &self,
        id: &str,
        pairs: &[ReplacePair],
        continue_on_failure: bool,
        page_limit: Option<i64>,
    ) -> ApiResult {
        let tool = "replace_minutes_text";
        let policy = if continue_on_failure { "continue" } else { "stop" };
        let limit = page_limit.unwrap_or(100);
        let prep = (|| {
            let id = required(id, "id")?;
            if limit <= 0 {
                return Err(verr("--page-limit 必须大于 0"));
            }
            if pairs.is_empty() {
                return Err(verr("至少需要一条替换规则"));
            }
            let mut seen = HashSet::new();
            for p in pairs {
                if p.original.trim().is_empty() {
                    return Err(verr("替换规则的原文不能为空"));
                }
                if !seen.insert(p.original.as_str()) {
                    return Err(verr(format!("重复的「原文」{:?}：同一个原文只能有一条替换规则", p.original)));
                }
            }
            Ok(id)
        })();
        let id = match prep {
            Ok(i) => i,
            Err(e) => return fail(tool, e),
        };
        let rules: Vec<Value> = pairs
            .iter()
            .map(|p| json!({ "originalText": p.original, "replacedText": p.replacement }))
            .collect();
        if self.options().dry_run {
            let mut plan = Map::new();
            plan.insert("failurePolicy".into(), json!(policy));
            plan.insert("taskUuid".into(), json!(id));
            plan.insert("total".into(), json!(pairs.len()));
            plan.insert("replacements".into(), json!(rules));
            return dry(tool, "minutes.replace_batch", plan);
        }
        let mut current = match self.transcript_full_text(&id, limit).await {
            Ok(t) => t,
            Err(e) => return fail("get_minutes_transcription", e),
        };
        if let Some(p) = pairs.iter().find(|p| !current.contains(p.original.as_str())) {
            return fail(tool, verr(format!("完整逐字稿中不存在待替换原文 {:?}；未执行任何写入", p.original)));
        }
        let (mut applied, mut failed, mut unattempted) = (0usize, 0usize, 0usize);
        let mut results = Vec::new();
        for (i, p) in pairs.iter().enumerate() {
            let args = json!({ "taskUuid": id, "originalText": p.original, "replacedText": p.replacement });
            let mut err = self
                .mwr("minutesReplaceText", json!({ "taskUuid": id }), tool, args)
                .await
                .and_then(|d| data::require_ack("replace text", &d))
                .err()
                .map(|e| e.message);
            let acked = err.is_none();
            let mut entry = json!({ "originalText": p.original, "replacedText": p.replacement });
            if acked {
                entry["acknowledged"] = json!(true);
                let (bs, bd) = (current.matches(p.original.as_str()).count(), current.matches(p.replacement.as_str()).count());
                match self.transcript_full_text(&id, limit).await {
                    Err(e) => err = Some(format!("写入已确认但逐字稿读回失败: {}", e.message)),
                    Ok(after) if !replace_verified(&current, &after, p, bs, bd) => {
                        err = Some("写入已确认但逐字稿读回未证明替换生效".into())
                    }
                    Ok(after) => {
                        current = after;
                        entry["verified"] = json!(true);
                    }
                }
            }
            match err {
                None => {
                    entry["applied"] = json!(true);
                    applied += 1;
                    results.push(entry);
                }
                Some(e) => {
                    entry["error"] = json!(e);
                    entry["remoteEffectUnknown"] = json!(acked);
                    failed += 1;
                    results.push(entry);
                    if !continue_on_failure {
                        for q in &pairs[i + 1..] {
                            results.push(json!({ "originalText": q.original, "replacedText": q.replacement, "unattempted": true }));
                            unattempted += 1;
                        }
                        break;
                    }
                }
            }
        }
        let payload = json!({
            "ok": failed == 0, "partial": applied > 0 && (failed > 0 || unattempted > 0), "taskUuid": id,
            "failurePolicy": policy, "total": pairs.len(), "applied": applied, "failed": failed,
            "unattempted": unattempted, "results": results,
        });
        if failed > 0 {
            fail_data(
                tool,
                DtError::api(format!("批量替换未完成：成功 {applied}、失败 {failed}、未执行 {unattempted}"))
                    .with_code("minutes_replace_partial_failure"),
                payload,
            )
        } else {
            done(tool, payload)
        }
    }
}
