//! aitable 表单分享：读取 / 更新分享配置、分享链接、催填通知。
//!
//! 移植自 dws：
//! - `internal/shortcut/aitable/aitable.go` 的 `+form-share-get` / `+form-share-update`（`executeFormShareMCP`）；
//! - `internal/helpers/aitable.go` 的 `aitable form share get|update|url|notify`；
//! - `internal/helpers/form_share.go`（`ParseFormShareTime`、`ValidateFormShareViewMode`、
//!   `ValidateFormShareURL`、`RunAitableFormShareUpdate`、`writeFormShareURL`、`formCoverUpdateError`）；
//! - `internal/helpers/aitable_form_share_result.go`（`AitableFormShareGetResult` / `AitableFormShareUpdateResult`）；
//! - `internal/helpers/sheet_float_image_file.go`（封面本地图片：打开校验、上传凭证、PUT）。
//!
//! get / update / url 走 `aitable-helper`；notify 走主服务 `aitable`；封面上传凭证走 `doc`。
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use super::common::{self, fail_at, need, ok_at, HELPER, MAIN};
use crate::bot::{ApiResult, DingTalkBot};
use crate::dingtalk::{files, DtError, DtResult};
use crate::products::oa::common::verr;

/* ------------------------------------------------------------------ */
/* 选项                                                                */
/* ------------------------------------------------------------------ */

/// `aitable_form_share_update` 选项（`aitable +form-share-update` / `aitable form share update`）。
///
/// 除三个 ID 外至少传一项；`Some("")` 表示显式传入空字符串（如清除 authData / shareUidList）。
#[derive(Debug, Clone, Default)]
pub struct AitableFormShareUpdateOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Table ID（必填）
    pub table_id: String,
    /// 表单视图 ID（必填）
    pub view_id: String,
    /// 分享开关：true 开启，false 关闭
    pub enabled: Option<bool>,
    /// 授权类型 code：0 企业内成员，1 钉钉用户，2 指定成员，6 免登录，3/4/5 为教育业务
    pub auth_type_code: Option<i64>,
    /// 指定成员：当前组织 userId，逗号分隔，1-100 人；非指定成员模式可传 `Some("")` 清除残留授权
    pub auth_data: Option<String>,
    /// 所有人合计提交次数上限，0 通常表示不限制
    pub submit_times_limit: Option<i64>,
    /// 单用户提交限制 code：0 不限制，1 仅一次，2 每天一次，3 每周期一次
    pub submit_times_user_limit: Option<i64>,
    /// 表单生效时间，毫秒时间戳（与 `form_start_at` 互斥）
    pub form_start_time: Option<i64>,
    /// 表单失效时间，毫秒时间戳（与 `form_end_at` 互斥）
    pub form_end_time: Option<i64>,
    /// 表单生效时间：毫秒时间戳或带时区的 RFC3339（如 2026-09-22T09:00:00+08:00）
    pub form_start_at: Option<String>,
    /// 表单失效时间：毫秒时间戳或带时区的 RFC3339
    pub form_end_at: Option<String>,
    /// 分享表单名称；新建表单首次开启分享时传入已知标题
    pub form_name: Option<String>,
    /// 分享表单描述
    pub form_desc: Option<String>,
    /// 是否匿名提交（不同于免登录）；免登录时必须为 true
    pub anonymous_submit: Option<bool>,
    /// 是否允许提交后查看/修改；免登录时必须为 false
    pub load_last_submit: Option<bool>,
    /// 提交后查看范围：0 最近一次，1 全部历史
    pub submit_record_view_mode: Option<i64>,
    /// 有人填写后是否通知分享人
    pub reply_notice: Option<bool>,
    /// 回复通知接收人的 userId，逗号分隔，最多 100 人；`Some("")` 清除
    pub share_uid_list: Option<String>,
    /// HTTPS 封面地址（可信域名白名单）；与 `form_cover_file` / `form_cover_resource_id` 互斥
    pub form_cover: Option<String>,
    /// 本地 PNG/JPEG/GIF 图片（工作目录内相对路径），最大 10 MiB；上传为当前 Base 的图片资源
    pub form_cover_file: Option<String>,
    /// 当前 Base 已上传的图片资源 ID（非空、不含首尾空白）
    pub form_cover_resource_id: Option<String>,
}

/// `aitable_form_share_notify` 选项（`aitable form share notify`）。
#[derive(Debug, Clone, Default)]
pub struct AitableFormShareNotifyOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Table ID（必填）
    pub table_id: String,
    /// 表单视图 ID（必填）
    pub view_id: String,
    /// 接收催填通知的 userId（每项可再用逗号分隔），1-100 人，去重后发送（必填）
    pub recipients: Vec<String>,
    /// 是否发送聊天消息
    pub send_chat: Option<bool>,
    /// 是否通过钉钉文档发送卡片
    pub send_card: Option<bool>,
    /// 是否创建待办
    pub send_todo: Option<bool>,
    /// 是否发送工作通知
    pub send_work_notice: Option<bool>,
}

/* ------------------------------------------------------------------ */
/* 常量                                                                */
/* ------------------------------------------------------------------ */

/// dws `formShareURLPrefix`。
const FORM_SHARE_URL_PREFIX: &str = "https://alidocs.dingtalk.com/notable/share/form/";
const TOOL_GET: &str = "get_share_form_config";
const TOOL_UPDATE: &str = "update_share_form";
const TOOL_NOTIFY: &str = "notify_share_form_recipients";
/// dws `formCoverAllowedHosts`。
const FORM_COVER_ALLOWED_HOSTS: &[&str] = &[
    "img.alicdn.com",
    "static.dingtalk.com",
    "down-cdn.dingtalk.com",
    "alidocs.oss-cn-zhangjiakou.aliyuncs.com",
    "alidocs2.oss-cn-zhangjiakou.aliyuncs.com",
    "alidocs.oss-cn-hangzhou.aliyuncs.com",
];
const COVER_MAX_BYTES: u64 = 10 << 20;
/// dry-run 时代替上传结果的占位资源 ID（与 dws 一致）。
const PLANNED_COVER_RESOURCE: &str = "<uploaded-image-resource-id>";
/// dws `formShareRequestTargetFields`。
const TARGET_FIELDS: &[&str] = &["baseId", "tableId", "viewId"];
/// dws `formShareProvableRequestFields`。
const PROVABLE_FIELDS: &[&str] = &[
    "enabled",
    "formName",
    "formDesc",
    "authTypeCode",
    "authData",
    "submitTimesLimit",
    "submitTimesUserLimit",
    "formStartTime",
    "formEndTime",
    "anonymousSubmit",
    "loadLastSubmit",
    "submitRecordViewMode",
    "replyNotice",
    "shareUidList",
    "formCover",
];

/* ------------------------------------------------------------------ */
/* 参数校验                                                            */
/* ------------------------------------------------------------------ */

/// dws `ParseFormShareTime`：毫秒时间戳或带时区的 RFC3339；空串报错，只有显式 0 才清除。
fn parse_form_share_time(value: &str, flag: &str) -> DtResult<i64> {
    let value = value.trim();
    if let Ok(ms) = value.parse::<i64>() {
        return Ok(ms);
    }
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|t| t.timestamp_millis())
        .map_err(|_| verr(format!("--{flag} 只接受毫秒时间戳或带时区的 RFC3339 时间")))
}

/// dws `ValidateFormShareViewMode`：0 最近一次，1 全部历史。
fn validate_form_share_view_mode(value: i64) -> DtResult<()> {
    if value != 0 && value != 1 {
        return Err(verr(
            "--submit-record-view-mode 只接受 0（最近一次）或 1（全部历史）",
        ));
    }
    Ok(())
}

/// 百分号解码（非法序列原样保留）。
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Go `path.Clean("/" + p)`（只处理绝对路径）。
fn clean_abs_path(p: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            s => out.push(s),
        }
    }
    format!("/{}", out.join("/"))
}

/// dws `ValidateFormShareURL`：只校验 URL 结构，不验证可访问性或图片内容。
fn validate_form_share_url(value: &str) -> DtResult<()> {
    if value.trim().is_empty() {
        return Err(verr(
            "--form-cover 不支持空值或空白值，不支持清除封面；省略该参数可保留原封面",
        ));
    }
    let bad = || {
        verr("--form-cover 只接受不带空白、未编码引号/括号、鉴权信息、查询参数或片段的可信 HTTPS URL")
    };
    if value.chars().any(char::is_whitespace)
        || !value.starts_with("https://")
        || value.chars().any(|c| "\\#\"'()<>[]{}|^`".contains(c))
    {
        return Err(bad());
    }
    let authority = value["https://".len()..]
        .split(['/', '?'])
        .next()
        .unwrap_or_default();
    let parsed = url::Url::parse(value).map_err(|_| bad())?;
    let host = parsed.host_str().unwrap_or_default().to_lowercase();
    if host.is_empty()
        || authority.contains('@')
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
    {
        return Err(bad());
    }
    if !FORM_COVER_ALLOWED_HOSTS.contains(&host.as_str()) {
        return Err(verr(
            "--form-cover 主机名必须精确匹配 Help/Schema 中的可信域名；其他图片请先上传为当前 Base 的图片资源",
        ));
    }
    // url crate 对 https 的 443 端口返回 None，其他显式端口返回 Some。
    if parsed.port().is_some() {
        return Err(verr("--form-cover 仅允许默认端口或 443"));
    }
    let clean = clean_abs_path(&percent_decode(parsed.path()));
    if clean == "/core/api/resources" || clean.starts_with("/core/api/resources/") {
        return Err(verr(
            "--form-cover 不接受 /core/api/resources 内部鉴权资源路径；请使用当前 Base 的 --form-cover-resource-id",
        ));
    }
    Ok(())
}

/// cobra `MarkFlagsMutuallyExclusive` 的报错。
fn check_exclusive(group: &[(&str, bool)]) -> DtResult<()> {
    let mut set: Vec<&str> = group.iter().filter(|g| g.1).map(|g| g.0).collect();
    if set.len() > 1 {
        set.sort_unstable();
        let all: Vec<&str> = group.iter().map(|g| g.0).collect();
        return Err(verr(format!(
            "if any flags in the group [{}] are set none of the others can be; [{}] were all set",
            all.join(" "),
            set.join(" ")
        )));
    }
    Ok(())
}

/// 三个 ID（去空白、必填）。
fn share_target(base_id: &str, table_id: &str, view_id: &str) -> DtResult<Map<String, Value>> {
    let mut m = Map::new();
    m.insert("baseId".into(), json!(need(base_id, "base-id")?));
    m.insert("tableId".into(), json!(need(table_id, "table-id")?));
    m.insert("viewId".into(), json!(need(view_id, "view-id")?));
    Ok(m)
}

/// `+form-share-update` / `form share update` 的参数组装与本地校验（封面文件除外）。
fn share_update_params(o: &AitableFormShareUpdateOptions) -> DtResult<Map<String, Value>> {
    check_exclusive(&[
        ("form-cover", o.form_cover.is_some()),
        ("form-cover-file", o.form_cover_file.is_some()),
        ("form-cover-resource-id", o.form_cover_resource_id.is_some()),
    ])?;
    check_exclusive(&[
        ("form-start-time", o.form_start_time.is_some()),
        ("form-start-at", o.form_start_at.is_some()),
    ])?;
    check_exclusive(&[
        ("form-end-time", o.form_end_time.is_some()),
        ("form-end-at", o.form_end_at.is_some()),
    ])?;
    let mut p = share_target(&o.base_id, &o.table_id, &o.view_id)?;
    let has_update = o.enabled.is_some()
        || o.auth_type_code.is_some()
        || o.auth_data.is_some()
        || o.submit_times_limit.is_some()
        || o.submit_times_user_limit.is_some()
        || o.form_start_time.is_some()
        || o.form_end_time.is_some()
        || o.form_name.is_some()
        || o.form_desc.is_some()
        || o.anonymous_submit.is_some()
        || o.form_start_at.is_some()
        || o.form_end_at.is_some()
        || o.load_last_submit.is_some()
        || o.submit_record_view_mode.is_some()
        || o.reply_notice.is_some()
        || o.share_uid_list.is_some()
        || o.form_cover.is_some()
        || o.form_cover_file.is_some()
        || o.form_cover_resource_id.is_some();
    if !has_update {
        return Err(verr("至少需要传入一个分享表单更新参数"));
    }
    for (k, v) in [
        ("enabled", o.enabled),
        ("anonymousSubmit", o.anonymous_submit),
        ("loadLastSubmit", o.load_last_submit),
        ("replyNotice", o.reply_notice),
    ] {
        if let Some(b) = v {
            p.insert(k.into(), json!(b));
        }
    }
    if let Some(m) = o.submit_record_view_mode {
        validate_form_share_view_mode(m)?;
    }
    for (k, v) in [
        ("authTypeCode", o.auth_type_code),
        ("submitTimesLimit", o.submit_times_limit),
        ("submitTimesUserLimit", o.submit_times_user_limit),
        ("submitRecordViewMode", o.submit_record_view_mode),
        ("formStartTime", o.form_start_time),
        ("formEndTime", o.form_end_time),
    ] {
        if let Some(n) = v {
            p.insert(k.into(), json!(n));
        }
    }
    for (k, flag, v) in [
        ("formStartTime", "form-start-at", &o.form_start_at),
        ("formEndTime", "form-end-at", &o.form_end_at),
    ] {
        if let Some(s) = v {
            p.insert(k.into(), json!(parse_form_share_time(s, flag)?));
        }
    }
    // 快捷命令 rt.Str 去首尾空白；封面 URL / 资源 ID 保留原值，交给后面的校验拒绝首尾空白。
    for (k, v) in [
        ("authData", &o.auth_data),
        ("formName", &o.form_name),
        ("formDesc", &o.form_desc),
        ("shareUidList", &o.share_uid_list),
    ] {
        if let Some(s) = v {
            p.insert(k.into(), json!(s.trim()));
        }
    }
    if let Some(s) = &o.form_cover {
        validate_form_share_url(s)?;
        p.insert("formCover".into(), json!(s));
    }
    if let Some(s) = &o.form_cover_resource_id {
        if s.is_empty() || s.trim() != s {
            return Err(verr("--form-cover-resource-id 必须非空且不含首尾空白"));
        }
        p.insert("formCoverResourceId".into(), json!(s));
    }
    Ok(p)
}

/* ------------------------------------------------------------------ */
/* 封面本地图片                                                        */
/* ------------------------------------------------------------------ */

/// 已校验的本地封面图片。
struct CoverFile {
    name: String,
    mime: String,
    size: u64,
    bytes: Vec<u8>,
}

/// dws `openFloatImageLocalFileNamed` + `RunAitableFormShareUpdate` 的大小 / 格式校验。
fn open_cover_file(cwd: &Path, raw: &str) -> DtResult<CoverFile> {
    const FLAG: &str = "--form-cover-file";
    let path: PathBuf = files::safe_input_path(cwd, raw)?;
    let md = std::fs::metadata(&path).map_err(|e| {
        let msg = format!("无法读取 {FLAG} {raw:?}: {e}");
        if e.kind() == std::io::ErrorKind::NotFound {
            verr(msg)
        } else {
            DtError::api(msg)
        }
    })?;
    if !md.is_file() {
        return Err(verr(format!("{FLAG} 必须是普通文件")));
    }
    if md.len() == 0 {
        return Err(verr(format!("{FLAG} 不能为空文件")));
    }
    if md.len() > COVER_MAX_BYTES {
        return Err(verr("封面图片不能超过 10 MiB"));
    }
    let bytes =
        std::fs::read(&path).map_err(|e| DtError::api(format!("无法打开 {FLAG} {raw:?}: {e}")))?;
    if bytes.is_empty() {
        return Err(verr(format!("{FLAG} 不能为空文件")));
    }
    if bytes.len() as u64 > COVER_MAX_BYTES {
        return Err(verr("封面图片不能超过 10 MiB"));
    }
    let invalid = || verr("封面必须是有效的 PNG/JPEG/GIF 图片");
    let format = image::guess_format(&bytes).map_err(|_| invalid())?;
    let ext = match format {
        image::ImageFormat::Png => "png",
        image::ImageFormat::Jpeg => "jpeg",
        image::ImageFormat::Gif => "gif",
        _ => return Err(invalid()),
    };
    image::ImageReader::with_format(std::io::Cursor::new(&bytes), format)
        .into_dimensions()
        .map_err(|_| invalid())?;
    // 下游按扩展名区分图片资源：用识别出的真实格式，不信任输入文件名。
    let base = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stem = match base.rfind('.') {
        Some(i) => &base[..i],
        None => base.as_str(),
    };
    Ok(CoverFile {
        name: format!("{stem}.{ext}"),
        mime: format!("image/{ext}"),
        size: bytes.len() as u64,
        bytes,
    })
}

/// 字符串字段：缺失 / null → ""，非字符串 → Err。
fn cred_str(m: &Map<String, Value>, k: &str) -> Result<String, ()> {
    match m.get(k) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) => Ok(s.trim().to_string()),
        Some(_) => Err(()),
    }
}

/// dws `parseFloatImageUploadInfo`：返回 (uploadUrl, resourceId)。
fn parse_cover_upload_info(v: &Value) -> DtResult<(String, String)> {
    let invalid = || DtError::api("获取浮动图片上传凭证失败：响应格式无效");
    let top = v.as_object().ok_or_else(invalid)?;
    let src = match top.get("result") {
        None | Some(Value::Null) => top,
        Some(Value::Object(r)) => r,
        Some(_) => return Err(invalid()),
    };
    let upload_url = cred_str(src, "uploadUrl").map_err(|_| invalid())?;
    let resource_id = cred_str(src, "resourceId").map_err(|_| invalid())?;
    let resource_url = cred_str(src, "resourceUrl").map_err(|_| invalid())?;
    let id_ok = !resource_id.is_empty()
        && resource_id.len() <= 4096
        && !resource_id.chars().any(char::is_control);
    let url_ok = !resource_url.is_empty()
        && resource_url.len() <= 8192
        && !resource_url.chars().any(char::is_control)
        && resource_url.starts_with('/')
        && !resource_url.starts_with("//")
        && !resource_url.contains('?')
        && !resource_url.contains('#');
    if upload_url.is_empty() || !id_ok || !url_ok {
        return Err(invalid());
    }
    validate_cover_upload_url(&upload_url)?;
    Ok((upload_url, resource_id))
}

/// dws `validateFloatImageUploadURL`：HTTPS；本地开发仅允许 `DWS_ALLOW_HTTP_ENDPOINTS=1` 的 loopback HTTP。
fn validate_cover_upload_url(raw: &str) -> DtResult<()> {
    let invalid = || DtError::validation("浮动图片上传地址无效或不受信任");
    let u = url::Url::parse(raw).map_err(|_| invalid())?;
    let host = u.host_str().unwrap_or_default();
    if host.is_empty()
        || !u.username().is_empty()
        || u.password().is_some()
        || u.fragment().is_some()
    {
        return Err(invalid());
    }
    if u.scheme() == "https" {
        return Ok(());
    }
    let loopback = matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1");
    if u.scheme() != "http"
        || std::env::var("DWS_ALLOW_HTTP_ENDPOINTS").as_deref() != Ok("1")
        || !loopback
    {
        return Err(invalid());
    }
    Ok(())
}

/// dws `putFloatImageFileWithClient`：原始字节 PUT，带 Content-Type，不跟随重定向，只认 200。
async fn put_cover_file(url: &str, f: &CoverFile) -> DtResult<()> {
    let client = files::transfer_http()
        .map_err(|_| DtError::network("浮动图片文件上传失败：HTTP 客户端不可用"))?;
    let resp = client
        .put(url)
        .timeout(files::FILE_PUT_TIMEOUT)
        .header(reqwest::header::CONTENT_TYPE, f.mime.as_str())
        .body(f.bytes.clone())
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                DtError::network("浮动图片文件上传失败：已超过传输时限")
            } else {
                DtError::network("浮动图片文件上传失败：网络请求失败")
            }
        })?;
    let status = resp.status().as_u16();
    let _ = resp.bytes().await;
    if status != 200 {
        return Err(
            DtError::api(format!("浮动图片文件上传失败：HTTP {status}")).with_status(status)
        );
    }
    Ok(())
}

/// dws `formCoverUpdateError`：封面已上传但配置写失败，保留资源 ID，提示不要重放。
fn cover_update_error(mut r: ApiResult, resource_id: &str) -> ApiResult {
    let recovery = format!(
        "封面已上传（resourceId={resource_id}），配置结果未确认；先回读 form share get，勿重复上传或原样重放；资源公开无法随后续配置失败回滚"
    );
    r.error = Some(format!(
        "{recovery}: {}",
        r.error.clone().unwrap_or_default()
    ));
    let mut details = match r.data.take() {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    };
    details.insert("formCoverResourceId".into(), json!(resource_id));
    r.data = Some(Value::Object(details));
    r
}

/* ------------------------------------------------------------------ */
/* 结果投影                                                            */
/* ------------------------------------------------------------------ */

/// dws `formShareWarnings`：只取 meta.suggestions 里审阅过的 action / reason / priority。
fn form_share_warnings(meta: Option<&Value>) -> Vec<Value> {
    let Some(list) = meta
        .and_then(|m| m.get("suggestions"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for s in list {
        let text = |k: &str| {
            s.get(k)
                .and_then(Value::as_str)
                .map(|v| v.trim().to_string())
                .unwrap_or_default()
        };
        let (action, reason, priority) = (text("action"), text("reason"), text("priority"));
        if action.is_empty() && reason.is_empty() {
            continue;
        }
        let mut w = Map::new();
        for (k, v) in [
            ("action", action),
            ("reason", reason),
            ("priority", priority),
        ] {
            if !v.is_empty() {
                w.insert(k.into(), json!(v));
            }
        }
        out.push(Value::Object(w));
    }
    out
}

/// dws `formShareStateWithWarnings`。
fn state_with_warnings(data: &Map<String, Value>, warnings: &[Value]) -> Map<String, Value> {
    let mut state = data.clone();
    if !warnings.is_empty() {
        state.insert("warnings".into(), json!(warnings));
    }
    state
}

/// dws `AitableFormShareGetResult`。
fn share_get_result(envelope: &Value) -> DtResult<Value> {
    let Some(data) = envelope.get("data").and_then(Value::as_object) else {
        return Err(DtError::api(
            "get_share_form_config 返回值缺少 JSON 对象 data",
        ));
    };
    let warnings = form_share_warnings(envelope.get("meta"));
    Ok(Value::Object(state_with_warnings(data, &warnings)))
}

/// dws `formShareInteger`：拒绝小数、溢出与非有限值。
fn form_share_integer(v: Option<&Value>) -> Option<i64> {
    let n = v?.as_number()?;
    if let Some(i) = n.as_i64() {
        return Some(i);
    }
    if n.is_u64() {
        return None;
    }
    let f = n.as_f64()?;
    (f.is_finite() && f.trunc() == f && f >= i64::MIN as f64 && f < -(i64::MIN as f64))
        .then_some(f as i64)
}

/// dws `formShareUserSet`。
fn user_set(raw: &str) -> Option<BTreeSet<String>> {
    let mut set = BTreeSet::new();
    if raw.is_empty() {
        return Some(set);
    }
    for u in raw.split(',') {
        let u = u.trim();
        if u.is_empty() {
            return None;
        }
        set.insert(u.to_string());
    }
    Some(set)
}

/// dws `formShareAuthDataMatches`：写入 userId CSV，回读公开成员 JSON。返回 (matches, verifiable)。
fn auth_data_matches(expected: Option<&Value>, actual: Option<&Value>) -> (bool, bool) {
    let (Some(want_raw), Some(got_raw)) = (
        expected.and_then(Value::as_str),
        actual.and_then(Value::as_str),
    ) else {
        return (false, true);
    };
    if want_raw.is_empty() {
        return (got_raw.is_empty(), true);
    }
    let Some(want) = user_set(want_raw).filter(|s| !s.is_empty()) else {
        return (false, true);
    };
    let Ok(payload) = serde_json::from_str::<Value>(got_raw) else {
        return (false, true);
    };
    let Some(members) = payload.get("members").and_then(Value::as_array) else {
        return (false, true);
    };
    let field = |m: &Value, k: &str| -> Result<String, ()> {
        match m.get(k) {
            None | Some(Value::Null) => Ok(String::new()),
            Some(Value::String(s)) => Ok(s.clone()),
            Some(_) => Err(()),
        }
    };
    let mut parsed = Vec::with_capacity(members.len());
    for m in members {
        if !(m.is_object() || m.is_null()) {
            return (false, true);
        }
        match (field(m, "type"), field(m, "userId"), field(m, "corpId")) {
            (Ok(t), Ok(u), Ok(c)) => parsed.push((t, u, c)),
            _ => return (false, true),
        }
    }
    let mut got = BTreeSet::new();
    let mut corp = String::new();
    for (t, u, c) in parsed {
        if t != "user" && t != "staff" {
            return (false, true);
        }
        if u.trim().is_empty() || c.trim().is_empty() {
            return (false, false);
        }
        if !corp.is_empty() && corp != c {
            return (false, true);
        }
        corp = c;
        got.insert(u);
    }
    (want == got, true)
}

/// dws `formShareRequestedFieldMatches`：返回 (matches, verifiable)。
fn requested_field_matches(key: &str, expected: &Value, actual: Option<&Value>) -> (bool, bool) {
    match key {
        "enabled" | "anonymousSubmit" | "loadLastSubmit" | "replyNotice" => {
            let ok = matches!((expected.as_bool(), actual.and_then(Value::as_bool)), (Some(w), Some(g)) if w == g);
            (ok, true)
        }
        "formName" | "formDesc" | "formCover" => {
            let ok = matches!((expected.as_str(), actual.and_then(Value::as_str)), (Some(w), Some(g)) if w == g);
            (ok, true)
        }
        "shareUidList" => {
            let ok = match (expected.as_str(), actual.and_then(Value::as_str)) {
                (Some(w), Some(g)) => match (user_set(w), user_set(g)) {
                    (Some(a), Some(b)) => a == b,
                    _ => false,
                },
                _ => false,
            };
            (ok, true)
        }
        "authData" => auth_data_matches(Some(expected), actual),
        _ => {
            let (Some(want), Some(got)) = (
                form_share_integer(Some(expected)),
                form_share_integer(actual),
            ) else {
                return (false, true);
            };
            if (key == "authTypeCode" || key == "submitTimesUserLimit") && want == -1 {
                return (true, true);
            }
            if key == "submitTimesLimit" {
                if want <= 0 {
                    return (got == 0, true);
                }
                return (got > 0 && got <= want, true);
            }
            (want == got, true)
        }
    }
}

/// dws `inspectFormShareState`：返回 (invalid, unverified)。
fn inspect_form_share_state(
    raw: Option<&Value>,
    request: &Map<String, Value>,
) -> (Vec<String>, Vec<String>) {
    let Some(data) = raw.and_then(Value::as_object) else {
        return (vec!["data".into()], Vec::new());
    };
    let mut invalid: Vec<String> = Vec::new();
    fn reject(k: &str, invalid: &mut Vec<String>) {
        if !invalid.iter().any(|x| x == k) {
            invalid.push(k.to_string());
        }
    }
    for key in TARGET_FIELDS {
        let expected = request
            .get(*key)
            .and_then(Value::as_str)
            .unwrap_or_default();
        match data.get(*key).and_then(Value::as_str) {
            Some(v) if !expected.trim().is_empty() && v == expected => {}
            _ => reject(key, &mut invalid),
        }
    }
    let enabled = data.get("enabled").and_then(Value::as_bool);
    if enabled.is_none() {
        reject("enabled", &mut invalid);
    }
    let status = form_share_integer(data.get("status"));
    if status.is_none() {
        reject("status", &mut invalid);
    }
    if let (Some(e), Some(s)) = (enabled, status) {
        if e != (s == 1) {
            reject("enabled", &mut invalid);
            reject("status", &mut invalid);
        }
    }
    if data.get("cpSynced").and_then(Value::as_bool) != Some(true) {
        reject("cpSynced", &mut invalid);
    }
    for key in [
        "shareFormUuid",
        "shareFormUrl",
        "formCover",
        "formName",
        "formDesc",
    ] {
        match data.get(key) {
            None | Some(Value::Null) | Some(Value::String(_)) => {}
            Some(_) => reject(key, &mut invalid),
        }
    }
    let mut unverified: Vec<String> = Vec::new();
    for key in PROVABLE_FIELDS {
        let Some(expected) = request.get(*key) else {
            continue;
        };
        let actual = data.get(*key).filter(|v| !v.is_null());
        if actual.is_none() && !matches!(*key, "enabled" | "formName" | "formDesc") {
            unverified.push(key.to_string());
            continue;
        }
        let (matches, verifiable) = requested_field_matches(key, expected, actual);
        if !verifiable {
            unverified.push(key.to_string());
        } else if !matches {
            reject(key, &mut invalid);
        }
    }
    for key in request.keys() {
        if TARGET_FIELDS.contains(&key.as_str()) || PROVABLE_FIELDS.contains(&key.as_str()) {
            continue;
        }
        unverified.push(key.clone());
    }
    unverified.sort();
    (invalid, unverified)
}

/// dws `AitableFormShareUpdateResult`：Ok(终态) 或 Err((错误信息, partial_failure 数据))。
fn share_update_projection(
    envelope: &Value,
    request: &Map<String, Value>,
) -> Result<Value, (String, Value)> {
    let data = envelope.get("data");
    let warnings = form_share_warnings(envelope.get("meta"));
    let (invalid, unverified) = inspect_form_share_state(data, request);
    if invalid.is_empty() {
        let obj = data.and_then(Value::as_object).cloned().unwrap_or_default();
        let mut state = state_with_warnings(&obj, &warnings);
        state.insert("verified".into(), json!(unverified.is_empty()));
        if !unverified.is_empty() {
            state.insert("unverified".into(), json!(unverified));
        }
        return Ok(Value::Object(state));
    }
    let mut details = Map::new();
    details.insert("invalid_fields".into(), json!(invalid));
    if !warnings.is_empty() {
        details.insert("warnings".into(), json!(warnings));
    }
    if let Some(id) = request.get("formCoverResourceId").and_then(Value::as_str) {
        if !id.trim().is_empty() {
            details.insert("formCoverResourceId".into(), json!(id));
        }
    }
    let message = format!(
        "表单分享写调用已返回，但终态校验未通过：{}",
        invalid.join(", ")
    );
    let partial = json!({
        "total": 2,
        "succeeded": [{ "id": "remote_response", "response": data.cloned().unwrap_or(Value::Null) }],
        "failed": [{
            "id": "terminal_verification",
            "error": {
                "type": "api",
                "subtype": "form_share_state_unverified",
                "message": message,
                "operation": "aitable-helper/update_share_form",
                "origin": "mcp",
                "stage": "response_validation",
                "execution_started": true,
                "hint": "远端已开始执行，不能确认分享闭环完成；先核对服务端状态，不自动重放写操作，也不调用 View 更新补偿 CP。get 仅诊断分享配置，不能证明 CP 已同步。",
                "details": details,
            }
        }],
        "unknown": [],
    });
    Err((message, partial))
}

/// 写回执 → 终态投影；partial_failure 时 ok=false。
fn finish_share_update(mut r: ApiResult, request: &Map<String, Value>) -> ApiResult {
    if !r.ok || r.dry_run || r.already_sent {
        return r;
    }
    let env = r.data.clone().unwrap_or(Value::Null);
    match share_update_projection(&env, request) {
        Ok(state) => r.data = Some(state),
        Err((msg, partial)) => {
            r.ok = false;
            r.error = Some(msg);
            r.error_code = Some("form_share_state_unverified".into());
            r.data = Some(partial);
        }
    }
    r
}

/// dws `url.PathEscape`（路径段模式）。
fn path_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_' | b'.' | b'~' | b'$' | b'&' | b'+' | b':' | b'=' | b'@'
            );
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// dws `writeFormShareURL`：只在分享开启、未处罚且有 UUID 时给出链接（不生成二维码）。
fn share_url_result(raw: &Value) -> DtResult<Value> {
    let mut cur = raw;
    loop {
        let Some(m) = cur.as_object() else {
            if cur.is_null() {
                break;
            }
            return Err(DtError::api(format!(
                "get_share_form_config 返回无效 JSON: 期望 JSON 对象，got {}",
                common::type_name(cur)
            )));
        };
        // 只拆已知信封，不从错误详情里递归挑 UUID。
        match ["data", "result"].iter().find_map(|k| m.get(*k)) {
            Some(next) => cur = next,
            None => break,
        }
    }
    let field_err = |k: &str, v: &Value| {
        DtError::api(format!(
            "分享配置字段类型无效: {k} 不能是 {}",
            common::type_name(v)
        ))
    };
    let (mut uuid, mut enabled, mut punished) = (String::new(), false, false);
    if let Some(m) = cur.as_object() {
        match m.get("shareFormUuid") {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) => uuid = s.clone(),
            Some(v) => return Err(field_err("shareFormUuid", v)),
        }
        for (k, slot) in [("enabled", &mut enabled), ("punished", &mut punished)] {
            match m.get(k) {
                None | Some(Value::Null) => {}
                Some(Value::Bool(b)) => *slot = *b,
                Some(v) => return Err(field_err(k, v)),
            }
        }
    }
    if !enabled || punished || uuid.trim().is_empty() {
        return Err(verr(
            "表单分享未开启、被处罚或缺少 shareFormUuid，无法交付填写链接",
        ));
    }
    let link = format!("{FORM_SHARE_URL_PREFIX}{}", path_escape(&uuid));
    Ok(json!({ "shareFormUuid": uuid, "shareUrl": link, "copyableUrl": link }))
}

/// `form share notify` 参数。
fn notify_params(o: &AitableFormShareNotifyOptions) -> DtResult<Value> {
    let mut p = share_target(&o.base_id, &o.table_id, &o.view_id)?;
    let mut seen = BTreeSet::new();
    let recipients: Vec<String> = common::flat_list(&o.recipients)
        .into_iter()
        .filter(|r| seen.insert(r.clone()))
        .collect();
    if recipients.is_empty() {
        return Err(verr("--recipients 至少需要一个非空用户 ID"));
    }
    p.insert("recipients".into(), json!(recipients));
    for (k, v) in [
        ("enableSendChat", o.send_chat),
        ("enableSendCardByDingDoc", o.send_card),
        ("enableSendTodoTask", o.send_todo),
        ("enableSendWorkNotice", o.send_work_notice),
    ] {
        if let Some(b) = v {
            p.insert(k.into(), json!(b));
        }
    }
    Ok(Value::Object(p))
}

/* ------------------------------------------------------------------ */
/* 命令                                                                */
/* ------------------------------------------------------------------ */

impl DingTalkBot {
    /// 读取表单分享配置（dws `aitable +form-share-get` / `aitable form share get`）。
    ///
    /// 调 `aitable-helper/get_share_form_config`；`data` 为服务端 data 原样，另附 `warnings`（meta.suggestions）。
    pub async fn aitable_form_share_get(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
    ) -> ApiResult {
        let args = match share_target(base_id, table_id, view_id) {
            Ok(a) => Value::Object(a),
            Err(e) => return fail_at(HELPER, TOOL_GET, &e),
        };
        match common::call(self, HELPER, TOOL_GET, args)
            .await
            .and_then(|env| share_get_result(&env))
        {
            Ok(v) => ok_at(HELPER, TOOL_GET, v),
            Err(e) => fail_at(HELPER, TOOL_GET, &e),
        }
    }

    /// 部分更新表单分享配置（dws `aitable +form-share-update` / `aitable form share update`）。
    ///
    /// 调 `aitable-helper/update_share_form`；`form_cover_file` 先经 `doc/get_doc_attachment_upload_info`
    /// 取上传凭证并 PUT，再以 `formCoverResourceId` 写入。成功时 `data` 含 `verified` / `unverified`；
    /// 终态校验不通过时 ok=false、`error_code=form_share_state_unverified`，`data` 为
    /// `{total, succeeded, failed, unknown}`。不自动重放写入。
    pub async fn aitable_form_share_update(&self, o: AitableFormShareUpdateOptions) -> ApiResult {
        const LABEL: &str = "aitable 表单分享更新";
        let mut params = match share_update_params(&o) {
            Ok(p) => p,
            Err(e) => return fail_at(HELPER, TOOL_UPDATE, &e),
        };
        let Some(raw) = &o.form_cover_file else {
            let r = common::write(
                self,
                LABEL,
                HELPER,
                TOOL_UPDATE,
                Ok(Value::Object(params.clone())),
            )
            .await;
            return finish_share_update(r, &params);
        };
        let cover = match open_cover_file(&self.options().cwd, raw) {
            Ok(c) => c,
            Err(e) => return fail_at(HELPER, TOOL_UPDATE, &e),
        };
        if self.options().dry_run {
            params.insert("formCoverResourceId".into(), json!(PLANNED_COVER_RESOURCE));
            return common::write(self, LABEL, HELPER, TOOL_UPDATE, Ok(Value::Object(params)))
                .await;
        }
        const DOC: &str = "doc";
        const UPLOAD_TOOL: &str = "get_doc_attachment_upload_info";
        let base_id = params.get("baseId").cloned().unwrap_or(Value::Null);
        let info_args = json!({
            "nodeId": base_id,
            "fileName": cover.name,
            "fileSize": cover.size,
            "mimeType": cover.mime,
        });
        let (upload_url, resource_id) = match common::call(self, DOC, UPLOAD_TOOL, info_args)
            .await
            .and_then(|v| parse_cover_upload_info(&v))
        {
            Ok(x) => x,
            Err(e) => return fail_at(DOC, UPLOAD_TOOL, &e),
        };
        if let Err(e) = put_cover_file(&upload_url, &cover).await {
            return fail_at(HELPER, TOOL_UPDATE, &e);
        }
        params.insert("formCoverResourceId".into(), json!(resource_id));
        let r = common::write(
            self,
            LABEL,
            HELPER,
            TOOL_UPDATE,
            Ok(Value::Object(params.clone())),
        )
        .await;
        if !r.ok {
            return cover_update_error(r, &resource_id);
        }
        finish_share_update(r, &params)
    }

    /// 获取可复制的表单分享链接（dws `aitable form share url`）。
    ///
    /// 调 `aitable-helper/get_share_form_config`；分享未开启、被处罚或缺少 UUID 时失败。
    /// `data`：`{shareFormUuid, shareUrl, copyableUrl}`。dws 的 `--qr-file` 二维码未移植（无二维码库）。
    pub async fn aitable_form_share_url(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
    ) -> ApiResult {
        let args = match share_target(base_id, table_id, view_id) {
            Ok(a) => Value::Object(a),
            Err(e) => return fail_at(HELPER, TOOL_GET, &e),
        };
        match common::call(self, HELPER, TOOL_GET, args)
            .await
            .and_then(|v| share_url_result(&v))
        {
            Ok(v) => ok_at(HELPER, TOOL_GET, v),
            Err(e) => fail_at(HELPER, TOOL_GET, &e),
        }
    }

    /// 通知表单填写人（dws `aitable form share notify`）。会真实触达用户，超时或结果不明时不要重发。
    ///
    /// 调主服务 `aitable/notify_share_form_recipients`；`data` 为服务端原始响应。
    pub async fn aitable_form_share_notify(&self, o: AitableFormShareNotifyOptions) -> ApiResult {
        common::write(
            self,
            "aitable 表单催填通知",
            MAIN,
            TOOL_NOTIFY,
            notify_params(&o),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_and_mode() {
        assert_eq!(parse_form_share_time(" 123 ", "x").unwrap(), 123);
        assert_eq!(
            parse_form_share_time("2026-09-22T09:00:00+08:00", "x").unwrap(),
            1_790_038_800_000
        );
        assert!(
            parse_form_share_time("2026-09-22 09:00:00", "form-start-at")
                .unwrap_err()
                .message
                .contains("--form-start-at")
        );
        assert!(parse_form_share_time("", "x").is_err());
        assert!(validate_form_share_view_mode(1).is_ok());
        assert!(validate_form_share_view_mode(2).is_err());
    }

    #[test]
    fn cover_url() {
        assert!(validate_form_share_url("https://img.alicdn.com/a/b.png").is_ok());
        assert!(validate_form_share_url("https://img.alicdn.com:443/a.png").is_ok());
        for bad in [
            " ",
            "http://img.alicdn.com/a.png",
            "https://img.alicdn.com/a.png?x=1",
            "https://img.alicdn.com/a.png?",
            "https://u@img.alicdn.com/a.png",
            "https://img.alicdn.com/a b.png",
            "https://img.alicdn.com/a(1).png",
            "https://evil.alicdn.com/a.png",
            "https://img.alicdn.com:8443/a.png",
            "https://img.alicdn.com/core/api/resources/x",
            "https://img.alicdn.com/a/%2E%2E/core/api/resources",
        ] {
            assert!(validate_form_share_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn escape_and_url() {
        assert_eq!(path_escape("a b/c?é"), "a%20b%2Fc%3F%C3%A9");
        let v = share_url_result(
            &json!({"success":true,"data":{"shareFormUuid":"u 1","enabled":true}}),
        )
        .unwrap();
        assert_eq!(v["shareUrl"], format!("{FORM_SHARE_URL_PREFIX}u%201"));
        assert!(share_url_result(
            &json!({"data":{"shareFormUuid":"u","enabled":true,"punished":true}})
        )
        .is_err());
        assert!(
            share_url_result(&json!({"data":{"shareFormUuid":"u","enabled":"true"}}))
                .unwrap_err()
                .message
                .contains("类型无效")
        );
    }

    #[test]
    fn matching() {
        let members = r#"{"members":[{"type":"user","userId":"a","corpId":"c"},{"type":"staff","userId":"b","corpId":"c"}]}"#;
        assert_eq!(
            auth_data_matches(Some(&json!("b,a")), Some(&json!(members))),
            (true, true)
        );
        let no_id = r#"{"members":[{"type":"user","uid":"1","corpId":"c"}]}"#;
        assert_eq!(
            auth_data_matches(Some(&json!("a")), Some(&json!(no_id))),
            (false, false)
        );
        assert_eq!(
            auth_data_matches(Some(&json!("")), Some(&json!(""))),
            (true, true)
        );
        assert_eq!(
            requested_field_matches("submitTimesLimit", &json!(10), Some(&json!(5))),
            (true, true)
        );
        assert_eq!(
            requested_field_matches("submitTimesLimit", &json!(0), Some(&json!(5))),
            (false, true)
        );
        assert_eq!(
            requested_field_matches("authTypeCode", &json!(-1), Some(&json!(2))),
            (true, true)
        );
        assert_eq!(
            requested_field_matches("shareUidList", &json!("a,b"), Some(&json!("b, a"))),
            (true, true)
        );
        assert_eq!(form_share_integer(Some(&json!(1.5))), None);
        assert_eq!(form_share_integer(Some(&json!(2.0))), Some(2));
    }

    #[test]
    fn inspect_state() {
        let req: Map<String, Value> = serde_json::from_value(json!({
            "baseId":"b","tableId":"t","viewId":"v","enabled":true,"formCoverResourceId":"r"
        }))
        .unwrap();
        let ok = json!({"baseId":"b","tableId":"t","viewId":"v","enabled":true,"status":1,"cpSynced":true});
        let (inv, unv) = inspect_form_share_state(Some(&ok), &req);
        assert!(inv.is_empty());
        assert_eq!(unv, vec!["formCoverResourceId"]);
        let bad = json!({"baseId":"b","tableId":"t","viewId":"v","enabled":true,"status":0,"cpSynced":false});
        let (inv, _) = inspect_form_share_state(Some(&bad), &req);
        assert_eq!(inv, vec!["enabled", "status", "cpSynced"]);
        assert_eq!(inspect_form_share_state(None, &req).0, vec!["data"]);
    }
}
