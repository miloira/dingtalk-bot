//! dws `oa` 产品（OA 审批）：待办 / 已办 / 已发起 / 抄送列表、表单、实例详情与记录、同意 / 拒绝 / 撤销 /
//! 转交 / 加签 / 退回 / 评论 / 抄送、模板管理、表单 Schema、流程预测、管理员查询、发起实例、附件与图片上传。
//!
//! 移植自 dws `internal/shortcut/oa/{oa,smart,common}.go`（`oa +list-pending` 等快捷命令）与
//! `internal/helpers/oa.go`、`oa_image_upload.go`（`oa approval ...` 原子命令）。两边都有的命令合并成一个方法，
//! 按快捷命令的严格校验实现；方法注释里标了对应的 dws 命令。
//!
//! `common` 模块里是 oa / report / ding 三个产品共用的小工具（校验错误、响应错误、写后校验、时间解析等）。
//!
//! 写操作走 [`crate::DingTalkBot::write`]（受 dry_run 控制、写日志）；读操作不受 dry_run 影响。

use std::collections::HashSet;
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, WriteMeta};
use crate::dingtalk::{files, DtError, DtResult};
use common::{cst, done, fail, parse_flex_millis, required, rerr, trim_list, verr};

/// oa / report / ding 共用的小工具。
pub(crate) mod common {
    use chrono::{FixedOffset, NaiveDate, NaiveDateTime, TimeZone};
    use serde_json::Value;

    use crate::bot::ApiResult;
    use crate::dingtalk::{DtError, DtResult};

    /// 本地参数校验错误（未发出请求）。
    pub(crate) fn verr(msg: impl Into<String>) -> DtError {
        DtError::validation(msg)
    }

    /// 响应校验 / 写后校验错误；`reason` 写进 `error_code`（对应 dws 的 `WithReason`）。
    pub(crate) fn rerr(reason: &str, msg: impl Into<String>) -> DtError {
        DtError::api(msg).with_code(reason)
    }

    /// 东八区。
    pub(crate) fn cst() -> FixedOffset {
        FixedOffset::east_opt(8 * 3600).unwrap()
    }

    /// 去掉首尾空白后不能为空（dws `validateRequiredFlags` / `strings.TrimSpace(..) == ""`）。
    pub(crate) fn required(v: &str, flag: &str) -> DtResult<String> {
        let t = v.trim();
        if t.is_empty() {
            return Err(verr(format!("--{flag} 不能为空")));
        }
        Ok(t.to_string())
    }

    /// 列表参数规范化：每个元素按逗号拆分、去空白、丢弃空项（dws `strings.Split(.., ",")` + trim）。
    pub(crate) fn trim_list(v: &[String]) -> Vec<String> {
        v.iter()
            .flat_map(|s| s.split(','))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    }

    /// 同 [`trim_list`]（cobra StringSlice 的 CSV 语义）。
    pub(crate) fn clean_list(v: &[String]) -> Vec<String> {
        trim_list(v)
    }

    /// JSON 整数（含整数值的浮点数）；字符串不算。
    pub(crate) fn as_int(v: &Value) -> Option<i64> {
        match v {
            Value::Number(n) => n.as_i64().or_else(|| {
                n.as_f64()
                    .filter(|f| f.is_finite() && f.fract() == 0.0 && f.abs() < 9.0e18)
                    .map(|f| f as i64)
            }),
            _ => None,
        }
    }

    /// 成功结果（投影后的数据）。
    pub(crate) fn done(product: &str, tool: &str, data: Value) -> ApiResult {
        ApiResult {
            ok: true,
            data: Some(data),
            tool: Some(format!("{product}/{tool}")),
            ..Default::default()
        }
    }

    /// 响应校验失败。
    pub(crate) fn fail(product: &str, tool: &str, e: DtError) -> ApiResult {
        ApiResult {
            tool: Some(format!("{product}/{tool}")),
            ..ApiResult::err(&e)
        }
    }

    /// 写操作成功返回后再校验 / 投影回执：dry_run、已发送、失败时原样返回；
    /// 校验失败时 `ok=false`（请求已到达服务端，远端效果未知），保留 tool / arguments / 原始 data。
    pub(crate) fn post_write(r: ApiResult, f: impl FnOnce(&Value) -> DtResult<Value>) -> ApiResult {
        if !r.ok || r.dry_run || r.already_sent {
            return r;
        }
        let data = r.data.clone().unwrap_or(Value::Null);
        match f(&data) {
            Ok(v) => ApiResult { data: Some(v), ..r },
            Err(e) => ApiResult {
                ok: false,
                error: Some(e.message.clone()),
                error_code: e.code,
                ..r
            },
        }
    }

    /// dws `cmdutil.ParseISOTimeToMillis`：13 位毫秒 / 10 位秒 / RFC3339 / 无时区格式（按东八区）。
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
        for layout in [
            "%Y-%m-%dT%H:%M:%SZ",
            "%Y-%m-%dT%H:%M:%S",
            "%Y-%m-%d %H:%M:%S",
            "%Y-%m-%dT%H:%M",
            "%Y-%m-%d %H:%M",
            "%Y/%m/%d %H:%M:%S",
        ] {
            if let Ok(n) = NaiveDateTime::parse_from_str(v, layout) {
                if let Some(t) = tz.from_local_datetime(&n).single() {
                    return Ok(t.timestamp_millis());
                }
            }
        }
        for layout in ["%Y-%m-%d", "%Y/%m/%d", "%Y%m%d"] {
            if let Ok(d) = NaiveDate::parse_from_str(v, layout) {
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
}

const P: &str = "oa";
const DATE: &str = "%Y-%m-%d";
const ADMIN_TIME: &str = "%Y-%m-%d %H:%M:%S";
const ADMIN_MAX_PAGE_SIZE: f64 = 20.0;
const TEMPLATE_DOC_MAX_BYTES: u64 = 4 << 20;
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(600);

/* ------------------------------------------------------------------ */
/* 选项                                                                */
/* ------------------------------------------------------------------ */

/// 审批实例列表的筛选条件（`list_pending_approvals` / `list_executed_approvals` / `list_submitted_approvals` / `list_cc_approvals`）。
///
/// 各命令支持的字段不同（与 dws 一致）：`process_instance_status` 只用于已处理 / 已发起；
/// `create_before`、`start`、`end` 只用于待处理；`unread_only` 只用于抄送。传了不支持的字段会报参数错误。
#[derive(Debug, Clone, Default)]
pub struct OaApprovalListOptions {
    /// 页码，必须大于 0（默认 1）
    pub page: Option<i64>,
    /// 每页大小 1-100（默认 20）
    pub limit: Option<i64>,
    /// 关键字搜索
    pub query: Option<String>,
    /// 审批模板 processCode
    pub process_code: Option<String>,
    /// 审批单发起人 userId
    pub originator_user_id: Option<String>,
    /// 发起时间起始 `yyyy-MM-dd`
    pub create_time_from: Option<String>,
    /// 发起时间截止 `yyyy-MM-dd`（含当日）
    pub create_time_to: Option<String>,
    /// 审批完成时间起始 `yyyy-MM-dd`
    pub finish_time_from: Option<String>,
    /// 审批完成时间截止 `yyyy-MM-dd`（含当日）
    pub finish_time_to: Option<String>,
    /// 审批状态，如 NEW / RUNNING / COMPLETED / TERMINATED（仅已处理、已发起）
    pub process_instance_status: Option<String>,
    /// 创建时间（仅待处理）
    pub create_before: Option<String>,
    /// 兼容参数：发起时间起始，epoch 毫秒或 ISO-8601（仅待处理；换算成 `createTimeFrom` 日期）
    pub start: Option<String>,
    /// 兼容参数：发起时间截止，epoch 毫秒或 ISO-8601（仅待处理；换算成 `createTimeTo` 日期）
    pub end: Option<String>,
    /// 仅查询未读抄送（仅抄送）
    pub unread_only: Option<bool>,
}

/// `list_initiated_approvals` 选项（`oa approval list-initiated`）。
#[derive(Debug, Clone, Default)]
pub struct OaListInitiatedOptions {
    /// 表单 processCode（必填）
    pub process_code: String,
    /// 开始时间（ISO-8601 / `yyyy-MM-dd HH:mm:ss` / 毫秒等），与 end 间隔不超过 120 天（必填）
    pub start: String,
    /// 结束时间（必填，必须晚于 start）
    pub end: String,
    /// 分页游标 nextToken（默认 0）
    pub cursor: Option<i64>,
    /// 每页大小 maxResults（默认 20，最大 20）
    pub limit: Option<i64>,
}

/// `append_task` 选项（`oa approval append-task`）。
#[derive(Debug, Clone, Default)]
pub struct OaAppendTaskOptions {
    /// 审批实例 ID（必填）
    pub instance_id: String,
    /// 审批任务 ID（必填）
    pub task_id: String,
    /// 加签类型：before（前加签）/ after（后加签）/ Parallel（并加签）
    pub append_type: String,
    /// 被加签用户 userId 列表（必填）
    pub appender_user_ids: Vec<String>,
    /// 任务激活类型：ALL（或签）/ ONE_BY_ONE（依次审批）
    pub activate_type: String,
    /// 是否需要全部同意
    pub agree_all: bool,
}

/// `revert_task` 选项（`oa approval revert-task`）。
#[derive(Debug, Clone, Default)]
pub struct OaRevertTaskOptions {
    /// 审批实例 ID（必填）
    pub instance_id: String,
    /// 审批任务 ID（必填，数字）
    pub task_id: String,
    /// 退回到的节点 ID（退回发起人固定为 `sid-startevent`）
    pub target_activity_id: String,
    /// 退回方式：REVERT_FOR_APPROVAL（退回到审批人）/ REVERT_FOR_RESUBMIT（退回到发起人）
    pub action: String,
    /// 退回说明（可选）
    pub remark: Option<String>,
}

/// `create_template` / `update_template` 选项（`oa approval template create / update`）。
///
/// 两种输入方式互斥：`from_document`（完整 JSON 文档）或逐项字段。JSON 字段传 JSON 文本。
#[derive(Debug, Clone, Default)]
pub struct OaTemplateWriteOptions {
    /// 完整模板配置 JSON 文档（工作目录内相对路径，≤4 MiB）；字段名用 MCP 参数名（如 schemaContent）
    pub from_document: Option<String>,
    /// 模板名称（未提供 from_document 时必填）
    pub name: Option<String>,
    /// 表单 JSON 对象（未提供 from_document 时必填）；控件 props.id 必须唯一
    pub schema_content: Option<String>,
    /// 流程 JSON 对象（更新必填）；每个节点包含 nodeId
    pub process_config: Option<String>,
    /// 模板描述；`Some("")` 显式提交清空
    pub description: Option<String>,
    /// 图标链接或内置标识（如 collection）；`Some("")` 显式提交
    pub icon_url: Option<String>,
    /// 节点字段权限 JSON
    pub form_config: Option<String>,
    /// 节点配置 JSON
    pub node_config: Option<String>,
    /// 条件规则 JSON
    pub condition_rule: Option<String>,
    /// 插件对象数组 JSON（pluginId、pluginKey、pluginConfig、enable）；显式 `[]` 会传给服务端
    pub plugin_configs: Option<String>,
    /// 可发起范围对象数组 JSON（visibleType: 0 部门 / 1 人员 / 2 角色 / 3 群组，visibleValue）
    pub visible_range: Option<String>,
    /// 表单管理员 userId 字符串数组 JSON
    pub manager_user_ids: Option<String>,
    /// 流程类型："1" 静态 / "0" 动态
    pub static_workflow: Option<String>,
    /// 是否支持加签："y" / "n"
    pub append_enable: Option<String>,
    /// 审批人去重："true" / "false"
    pub duplicate_removal: Option<String>,
    /// 乐观锁版本（仅创建）
    pub expected_version: Option<f64>,
    /// 要更新的模板 processCode（仅更新；未提供 from_document 时必填）
    pub process_code: Option<String>,
}

/// `get_forecast_process` 选项（`oa approval forecast-process`）。
#[derive(Debug, Clone, Default)]
pub struct OaForecastOptions {
    /// 完整请求 JSON 对象（高级模式，与简单模式字段互斥）；也可传 JSON 字符串
    pub request: Option<Value>,
    /// 审批模板 processCode（简单模式）
    pub process_code: Option<String>,
    /// 发起人部门 ID（简单模式）
    pub dept_id: Option<i64>,
    /// 表单值 `{"字段名":"值"}`（简单模式）；也可传 JSON 字符串
    pub form_values: Option<Value>,
}

/// `list_instances_by_admin` 选项（`oa approval list-by-admin`）。
#[derive(Debug, Clone, Default)]
pub struct OaListByAdminOptions {
    /// 完整请求 JSON 对象（高级模式，与简单模式字段互斥）；也可传 JSON 字符串
    pub request: Option<Value>,
    /// 审批模板 processCode（简单模式必填）
    pub process_code: Option<String>,
    /// 开始时间（简单模式必填）
    pub start: Option<String>,
    /// 结束时间（可选，必须晚于 start）
    pub end: Option<String>,
    /// 分页游标（默认 0）
    pub cursor: Option<f64>,
    /// 每页大小 1-20（默认 20）
    pub limit: Option<f64>,
    /// 按发起人 userId 过滤
    pub user_ids: Vec<String>,
    /// 按审批状态过滤，如 RUNNING / TERMINATED / COMPLETED
    pub statuses: Vec<String>,
}

/// `create_instance` 选项（`oa approval create-instance`）。
#[derive(Debug, Clone, Default)]
pub struct OaCreateInstanceOptions {
    /// 完整请求 JSON 对象（高级模式，与简单模式字段互斥）；也可传 JSON 字符串
    pub request: Option<Value>,
    /// 审批模板 processCode（简单模式必填）
    pub process_code: Option<String>,
    /// 发起人部门 ID（简单模式默认 -1）
    pub dept_id: Option<i64>,
    /// 表单值 `{"字段名":"值"}`（简单模式必填）；也可传 JSON 字符串
    pub form_values: Option<Value>,
    /// 审批发起人 userId
    pub originator_user_id: Option<String>,
    /// 审批人 userId 列表
    pub approvers: Vec<String>,
    /// 审批类型：AND / OR（默认）/ NONE
    pub approvers_action_type: Option<String>,
    /// 抄送人 userId 列表
    pub cc_list: Vec<String>,
    /// 抄送时点：START（默认）/ FINISH / START_FINISH
    pub cc_position: Option<String>,
}

/// `upload_attachment` 选项（`oa approval attachment upload`）。
#[derive(Debug, Clone, Default)]
pub struct OaAttachmentUploadOptions {
    /// 本地文件（工作目录内相对路径，必填）
    pub file: String,
    /// 完整文件名（默认取文件名）
    pub file_name: Option<String>,
    /// 文件 MD5（32 位十六进制；不传自动计算）
    pub md5: Option<String>,
}

/* ------------------------------------------------------------------ */
/* 响应校验 / 投影（dws shortcut/oa/common.go）                        */
/* ------------------------------------------------------------------ */

type Obj = Map<String, Value>;

/// 分页证据（dws `oaPageEvidence`）。
#[derive(Debug, Clone, Default)]
struct PageEv {
    has_more: bool,
    next: String,
}

/// dws `oaRequireSuccess`：只接受布尔 true 或字符串 "true"。
fn require_success(data: &Value) -> DtResult<&Obj> {
    let m = data.as_object().filter(|m| !m.is_empty()).ok_or_else(|| {
        rerr(
            "empty_tool_response",
            "服务返回空响应，无法证明 OA 调用成功或结果确实为空",
        )
    })?;
    match m.get("success") {
        Some(Value::Bool(true)) => return Ok(m),
        Some(Value::String(s)) if s == "true" => return Ok(m),
        None => return Err(rerr("missing_success", "OA 响应缺少 success 业务状态")),
        _ => {}
    }
    let msg = first_string(m, &["errorMessage", "errorMsg", "message", "error"]);
    let msg = if msg.is_empty() {
        "OA 服务未明确返回成功状态".to_string()
    } else {
        msg
    };
    Err(rerr("remote_failure", msg))
}

fn lookup<'a>(m: &'a Obj, path: &str) -> Option<&'a Value> {
    let mut cur: Option<&Value> = None;
    for (i, seg) in path.split('.').enumerate() {
        let o = if i == 0 { m } else { cur?.as_object()? };
        cur = Some(o.get(seg)?);
    }
    cur
}

/// dws `oaRequireCollection`。
fn require_collection<'a>(data: &'a Value, path: &str) -> DtResult<Vec<&'a Obj>> {
    let m = require_success(data)?;
    let v = lookup(m, path).ok_or_else(|| {
        rerr(
            "missing_collection",
            format!("成功响应缺少 {path} 数组；不能把未知响应结构当作空结果"),
        )
    })?;
    let arr = v
        .as_array()
        .ok_or_else(|| rerr("malformed_collection", format!("响应 {path} 应为数组")))?;
    arr.iter()
        .enumerate()
        .map(|(i, x)| {
            x.as_object()
                .filter(|o| !o.is_empty())
                .ok_or_else(|| rerr("malformed_item", format!("响应 {path}[{i}] 不是非空对象")))
        })
        .collect()
}

use crate::products::common::first_str as first_string;

/// dws `oaScalarString`：字符串去空白、数字转文本，其余为空。
fn scalar_string(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn identity(m: &Obj, keys: &[&str]) -> String {
    keys.iter()
        .map(|k| scalar_string(m.get(*k)))
        .find(|s| !s.is_empty())
        .unwrap_or_default()
}

/// dws `oaProjectForms`。
fn project_forms(data: &Value, path: &str) -> DtResult<Vec<Value>> {
    let items = require_collection(data, path)?;
    let mut out = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let code = identity(item, &["processCode"]);
        let name = first_string(item, &["processName", "name"]);
        if code.is_empty() || name.is_empty() {
            return Err(rerr(
                "malformed_item",
                format!("表单结果第 {i} 项缺少 processCode 或名称"),
            ));
        }
        let mut row = Obj::new();
        row.insert("processCode".into(), json!(code));
        row.insert("name".into(), json!(name));
        let icon = first_string(item, &["processIconUrl", "iconUrl"]);
        if !icon.is_empty() {
            row.insert("iconUrl".into(), json!(icon));
        }
        out.push(Value::Object(row));
    }
    Ok(out)
}

/// dws `oaProjectInstances`（路径 `result.values`）。
fn project_instances(data: &Value) -> DtResult<Vec<Value>> {
    let items = require_collection(data, "result.values")?;
    let mut out = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let id = identity(item, &["processInstanceId"]);
        if id.is_empty() {
            return Err(rerr(
                "missing_item_identity",
                format!("审批结果第 {i} 项缺少 processInstanceId"),
            ));
        }
        let mut row = Obj::new();
        row.insert("processInstanceId".into(), json!(id));
        let title = first_string(item, &["title", "processInstanceTitle"]);
        if !title.is_empty() {
            row.insert("title".into(), json!(title));
        }
        let status = scalar_string(item.get("status"));
        if !status.is_empty() {
            row.insert("status".into(), json!(status));
        }
        let biz = identity(item, &["businessId"]);
        if !biz.is_empty() {
            row.insert("businessId".into(), json!(biz));
        }
        let originator = first_string(item, &["originatorName", "originatorUserName"]);
        if !originator.is_empty() {
            row.insert("originatorName".into(), json!(originator));
        }
        if let Some(v) = ["processCreateTime", "createTime"]
            .iter()
            .find_map(|k| item.get(*k).filter(|v| !v.is_null()))
        {
            row.insert("createTime".into(), v.clone());
        }
        out.push(Value::Object(row));
    }
    Ok(out)
}

/// dws `oaProjectTasks`（路径 `result.taskIdList`）。
fn project_tasks(data: &Value) -> DtResult<Vec<String>> {
    let items = require_collection(data, "result.taskIdList")?;
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let id = identity(item, &["taskId"]);
        if id.is_empty() {
            return Err(rerr(
                "missing_item_identity",
                format!("审批任务第 {i} 项缺少 taskId"),
            ));
        }
        if !seen.insert(id.clone()) {
            return Err(rerr(
                "duplicate_item_identity",
                "审批任务响应包含重复 taskId",
            ));
        }
        out.push(id);
    }
    Ok(out)
}

fn result_obj(data: &Value) -> Obj {
    data.get("result")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

/// dws `oaCursorPage`。
fn cursor_page(result: &Obj, current: i64) -> DtResult<PageEv> {
    let has_more = match result.get("hasMore") {
        None => {
            return Err(rerr(
                "missing_pagination",
                "游标响应缺少 hasMore；不能把当前页当作完整结果",
            ))
        }
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(rerr("malformed_pagination", "OA 响应 hasMore 应为布尔值")),
    };
    let next = scalar_string(result.get("nextCursor"));
    if !has_more {
        if !next.is_empty() {
            return Err(rerr(
                "conflicting_pagination",
                "hasMore=false 但 nextCursor 非空",
            ));
        }
        return Ok(PageEv::default());
    }
    if next.is_empty() {
        return Err(rerr(
            "missing_next_cursor",
            "hasMore=true 但缺少 nextCursor",
        ));
    }
    let n: i64 = next
        .parse()
        .map_err(|_| rerr("malformed_pagination", "nextCursor 应为整数"))?;
    if n <= current {
        return Err(rerr("stalled_cursor", "nextCursor 没有严格前进"));
    }
    Ok(PageEv {
        has_more: true,
        next,
    })
}

/// dws `oaHasMorePage`：页码分页；待处理 / 已处理 / 已发起三个接口的空终页可以省略 hasMore。
fn has_more_page(result: &Obj, tool: &str, page: i64) -> DtResult<PageEv> {
    let Some(raw) = result.get("hasMore") else {
        if matches!(
            tool,
            "get_todo_tasks" | "get_done_tasks" | "get_submitted_instances"
        ) && page > 0
        {
            if let Some(Value::Array(a)) = result.get("values") {
                if a.is_empty() {
                    match result.get("nextCursor") {
                        None | Some(Value::Null) => return Ok(PageEv::default()),
                        Some(Value::String(s)) if s.trim().is_empty() => {
                            return Ok(PageEv::default())
                        }
                        _ => return Err(rerr(
                            "conflicting_pagination",
                            "空页省略 hasMore，但仍包含非空或无效 nextCursor，无法证明已经到达终页",
                        )),
                    }
                }
            }
        }
        return Err(rerr(
            "missing_pagination",
            "审批列表缺少 hasMore，无法证明结果完整或提供续页凭据",
        ));
    };
    let has_more = raw
        .as_bool()
        .ok_or_else(|| rerr("malformed_pagination", "OA 响应 hasMore 应为布尔值"))?;
    if !has_more {
        return Ok(PageEv::default());
    }
    if page <= 0 {
        return Err(rerr("invalid_page", "当前页码无效，无法生成下一页凭据"));
    }
    Ok(PageEv {
        has_more: true,
        next: (page + 1).to_string(),
    })
}

/// dws `outputOAPage`：`{count, <collection>, complete, nextPage?}`。
fn page_payload(collection: &str, items: Vec<Value>, page: &PageEv) -> Value {
    let mut p = Obj::new();
    p.insert("count".into(), json!(items.len()));
    p.insert(collection.into(), Value::Array(items));
    p.insert("complete".into(), json!(!page.has_more));
    if page.has_more {
        p.insert("nextPage".into(), json!(page.next));
    }
    Value::Object(p)
}

/// dws `outputOACompleteCollection`。
fn complete_payload(collection: &str, items: Vec<Value>) -> Value {
    json!({ "count": items.len(), collection: items, "complete": true })
}

fn validate_page(page: i64, limit: i64) -> DtResult<()> {
    if page <= 0 {
        return Err(verr("--page 必须大于 0"));
    }
    if !(1..=100).contains(&limit) {
        return Err(verr("--limit 必须在 1 到 100 之间"));
    }
    Ok(())
}

fn validate_limit(limit: Option<i64>) -> DtResult<i64> {
    match limit {
        Some(l) if !(1..=100).contains(&l) => Err(verr("--limit 必须在 1 到 100 之间")),
        Some(l) => Ok(l),
        None => Ok(20),
    }
}

/// 近 90 天（东八区日期）。
fn last_90_days() -> (String, String) {
    let now = chrono::Utc::now().with_timezone(&cst());
    (
        (now - chrono::Duration::days(90)).format(DATE).to_string(),
        now.format(DATE).to_string(),
    )
}

/// 审批任务 ID 转成 JSON 数字（dws `strconv.ParseFloat`；整数保持精确）。
fn task_number(raw: &str) -> Option<Value> {
    let t = raw.trim();
    if let Ok(i) = t.parse::<i64>() {
        return Some(json!(i));
    }
    t.parse::<f64>()
        .ok()
        .filter(|f| f.is_finite())
        .map(|f| json!(f))
}

fn opt_trim(v: &Option<String>) -> Option<String> {
    v.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/* ---------------- 审批列表参数（dws oaApprovalListArgs） ---------------- */

#[derive(Debug, Clone, Copy, Default)]
struct ListKind {
    create_before: bool,
    legacy_range: bool,
    unread_only: bool,
    status: bool,
}

fn parse_date(flag: &str, v: &str) -> DtResult<chrono::NaiveDate> {
    chrono::NaiveDate::parse_from_str(v, DATE)
        .map_err(|_| verr(format!("--{flag} 必须是 yyyy-MM-dd 格式")))
}

/// 兼容参数 start / end：纯数字按 epoch 毫秒（东八区日期），否则按 RFC3339（取其自身时区的日期）。
fn legacy_date(flag: &str, v: &str) -> DtResult<(String, Option<i64>)> {
    if v.bytes().all(|b| b.is_ascii_digit()) {
        let ms: i64 = v
            .parse()
            .map_err(|_| verr(format!("--{flag} 必须是 epoch 毫秒或 ISO-8601")))?;
        let t = chrono::DateTime::from_timestamp_millis(ms)
            .ok_or_else(|| verr(format!("--{flag} 超出可表示的时间范围")))?;
        return Ok((t.with_timezone(&cst()).format(DATE).to_string(), Some(ms)));
    }
    let t = chrono::DateTime::parse_from_rfc3339(v)
        .map_err(|_| verr(format!("--{flag} 必须是 ISO-8601 格式或 epoch 毫秒")))?;
    Ok((t.format(DATE).to_string(), None))
}

fn list_args(o: &OaApprovalListOptions, k: ListKind) -> DtResult<(Value, i64)> {
    let page = o.page.unwrap_or(1);
    let limit = o.limit.unwrap_or(20);
    validate_page(page, limit)?;
    let unsupported = |set: bool, flag: &str| -> DtResult<()> {
        if set {
            Err(verr(format!("--{flag} 不适用于该命令")))
        } else {
            Ok(())
        }
    };
    unsupported(
        !k.status && o.process_instance_status.is_some(),
        "process-instance-status",
    )?;
    unsupported(
        !k.create_before && o.create_before.is_some(),
        "create-before",
    )?;
    unsupported(!k.legacy_range && o.start.is_some(), "start")?;
    unsupported(!k.legacy_range && o.end.is_some(), "end")?;
    unsupported(!k.unread_only && o.unread_only.is_some(), "unread-only")?;

    let mut a = Obj::new();
    a.insert("pageNumber".into(), json!(page));
    a.insert("pageSize".into(), json!(limit));
    for (flag, prop, v) in [
        ("query", "query", &o.query),
        ("process-code", "processCode", &o.process_code),
        (
            "originator-user-id",
            "originatorUserId",
            &o.originator_user_id,
        ),
        ("create-time-from", "createTimeFrom", &o.create_time_from),
        ("create-time-to", "createTimeTo", &o.create_time_to),
        ("finish-time-from", "finishTimeFrom", &o.finish_time_from),
        ("finish-time-to", "finishTimeTo", &o.finish_time_to),
    ] {
        let Some(v) = opt_trim(v) else { continue };
        if flag.starts_with("create-time-") || flag.starts_with("finish-time-") {
            parse_date(flag, &v)?;
        }
        a.insert(prop.into(), json!(v));
    }
    if k.status {
        if let Some(v) = opt_trim(&o.process_instance_status) {
            a.insert("processInstanceStatus".into(), json!(v));
        }
    }
    if k.create_before {
        if let Some(v) = opt_trim(&o.create_before) {
            a.insert("createBefore".into(), json!(v));
        }
    }
    if k.legacy_range {
        let mut ms = Vec::new();
        for (flag, prop, v) in [
            ("start", "createTimeFrom", &o.start),
            ("end", "createTimeTo", &o.end),
        ] {
            let Some(v) = opt_trim(v) else { continue };
            if a.contains_key(prop) {
                return Err(verr(format!(
                    "--{flag} 不能与对应的 yyyy-MM-dd 日期参数同时使用"
                )));
            }
            let (date, m) = legacy_date(flag, &v)?;
            if let Some(m) = m {
                ms.push(m);
            }
            a.insert(prop.into(), json!(date));
        }
        if let [s, e] = ms[..] {
            if s <= 0 || e <= s {
                return Err(verr("--start/--end 必须是递增的正整数 epoch 毫秒范围"));
            }
        }
    }
    for (from, to, ff, tf) in [
        (
            "createTimeFrom",
            "createTimeTo",
            "create-time-from",
            "create-time-to",
        ),
        (
            "finishTimeFrom",
            "finishTimeTo",
            "finish-time-from",
            "finish-time-to",
        ),
    ] {
        if let (Some(Value::String(f)), Some(Value::String(t))) = (a.get(from), a.get(to)) {
            if parse_date(ff, f)? > parse_date(tf, t)? {
                return Err(verr(format!("--{ff} 不能晚于 --{tf}")));
            }
        }
    }
    if k.unread_only {
        if let Some(u) = o.unread_only {
            a.insert("unreadOnly".into(), json!(u));
        }
    }
    Ok((Value::Object(a), page))
}

/* ---------------- 模板 ---------------- */

/// dws `oaTemplateJSONFlag` 的 Transform：`object` / `json` 原样返回 JSON 文本，`objects` / `strings` 返回数组。
fn template_json(name: &str, raw: &str, shape: &str) -> DtResult<Value> {
    let v: Value = serde_json::from_str(raw)
        .ok()
        .filter(|v: &Value| !v.is_null())
        .ok_or_else(|| verr(format!("--{name} 必须是有效且非 null 的 JSON")))?;
    match shape {
        "object" => {
            if !v.is_object() {
                return Err(verr(format!(
                    "--{name} 必须是 JSON 对象，不能是数组或重复编码的字符串"
                )));
            }
        }
        "objects" | "strings" => {
            let arr = v
                .as_array()
                .ok_or_else(|| verr(format!("--{name} 必须是 JSON 数组")))?;
            let ok = arr.iter().all(|x| {
                if shape == "objects" {
                    x.is_object()
                } else {
                    x.is_string()
                }
            });
            if !ok {
                return Err(verr(format!("--{name} 数组元素类型不正确")));
            }
            return Ok(v);
        }
        _ => {}
    }
    Ok(json!(raw))
}

/// 保留字段顺序并检测重复键的 JSON 对象（dws `decodeOATemplateDocument`）。
struct DocFields(Vec<(String, Value)>);

impl<'de> serde::Deserialize<'de> for DocFields {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = DocFields;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("JSON 对象")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut m: A,
            ) -> Result<DocFields, A::Error> {
                let mut out: Vec<(String, Value)> = Vec::new();
                while let Some((k, v)) = m.next_entry::<String, Value>()? {
                    if out.iter().any(|(x, _)| *x == k) {
                        return Err(serde::de::Error::custom(format!("JSON 文档字段重复: {k}")));
                    }
                    out.push((k, v));
                }
                Ok(DocFields(out))
            }
        }
        d.deserialize_map(V)
    }
}

fn validate_doc_array(key: &str, v: &Value) -> DtResult<()> {
    let arr = v
        .as_array()
        .ok_or_else(|| verr(format!("{key} 必须是非 null 的 JSON 数组")))?;
    for item in arr {
        if key == "managerUserIds" {
            if !item.is_string() {
                return Err(verr(format!("{key} 元素必须是字符串")));
            }
            continue;
        }
        let fields = item
            .as_object()
            .ok_or_else(|| verr(format!("{key} 元素必须是对象")))?;
        let types: &[(&str, &str)] = if key == "visibleRange" {
            &[
                ("corpId", "string"),
                ("processCode", "string"),
                ("visibleType", "number"),
                ("visibleValue", "string"),
                ("unactiveFlag", "number"),
                ("id", "number"),
            ]
        } else {
            &[
                ("pluginId", "number"),
                ("pluginKey", "string"),
                ("pluginConfig", "string"),
                ("enable", "boolean"),
            ]
        };
        let mut names: Vec<&String> = fields.keys().collect();
        names.sort();
        for name in names {
            let kind = types
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, k)| *k)
                .ok_or_else(|| verr(format!("{key} 包含不支持的字段 {name}")))?;
            let x = &fields[name.as_str()];
            let valid = match kind {
                "string" => x.is_string(),
                "number" => x.is_number(),
                _ => x.is_boolean(),
            };
            if !valid {
                return Err(verr(format!("{key}.{name} 必须是 {kind}")));
            }
        }
    }
    Ok(())
}

/// dws `validateOATemplateDocumentStructure`：控件 componentName + 唯一 props.id；流程节点 type + 唯一 nodeId。
fn validate_doc_structure(key: &str, text: &str) -> DtResult<()> {
    if key != "schemaContent" && key != "processConfig" {
        return Ok(());
    }
    let root: Value =
        serde_json::from_str(text).map_err(|_| verr(format!("{key} 必须是 JSON 对象")))?;
    let mut seen = HashSet::new();
    if key == "schemaContent" {
        fn walk(list: &[Value], seen: &mut HashSet<String>) -> DtResult<()> {
            let bad = || verr("schemaContent 控件必须包含 componentName 和唯一的 props.id");
            for item in list {
                let comp = item
                    .get("componentName")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let id = item
                    .get("props")
                    .and_then(|p| p.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if comp.is_empty() || id.trim().is_empty() || !seen.insert(id.to_string()) {
                    return Err(bad());
                }
                match item.get("children") {
                    None | Some(Value::Null) => {}
                    Some(Value::Array(c)) => walk(c, seen)?,
                    Some(_) => return Err(bad()),
                }
            }
            Ok(())
        }
        let items = root
            .get("items")
            .and_then(Value::as_array)
            .ok_or_else(|| verr("schemaContent.items 必须是控件数组"))?;
        return walk(items, &mut seen);
    }
    fn visit(node: &Value, seen: &mut HashSet<String>) -> DtResult<()> {
        let bad = || verr("processConfig 节点必须包含 type 和唯一的 nodeId");
        let id = node
            .get("nodeId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let ty = node.get("type").and_then(Value::as_str).unwrap_or_default();
        if id.trim().is_empty() || ty.is_empty() || !seen.insert(id.to_string()) {
            return Err(bad());
        }
        if let Some(c) = node.get("childNode").filter(|c| !c.is_null()) {
            visit(c, seen)?;
        }
        match node.get("conditionNodes") {
            None | Some(Value::Null) => {}
            Some(Value::Array(cs)) => {
                for c in cs {
                    visit(c, seen)?;
                }
            }
            Some(_) => return Err(bad()),
        }
        Ok(())
    }
    visit(&root, &mut seen)
}

/// dws `oaTemplateDocumentArgs`。
fn template_document_args(text: &str, update: bool, process_code: Option<&str>) -> DtResult<Value> {
    let fields: DocFields = serde_json::from_str(text).map_err(|e| {
        let m = e.to_string();
        if m.contains("JSON 文档字段重复") {
            verr(m.split(" at line").next().unwrap_or(&m).to_string())
        } else if e.classify() == serde_json::error::Category::Data {
            verr("JSON 文档顶层必须是对象")
        } else {
            verr(format!("文档不是有效的 JSON: {e}"))
        }
    })?;
    let mut fields = fields.0;
    fields.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = Obj::new();
    for (key, value) in fields {
        if value.is_null() {
            return Err(verr(format!("{key} 不能为 null；沿用原配置请省略该字段")));
        }
        match key.as_str() {
            "name" | "description" | "iconUrl" | "processCode" | "staticWorkflow"
            | "appendEnable" | "duplicateRemoval" => {
                if key == "processCode" && !update {
                    return Err(verr("创建文档不接受 processCode"));
                }
                let mut s = value
                    .as_str()
                    .ok_or_else(|| verr(format!("{key} 必须是字符串")))?
                    .to_string();
                if key == "name" || key == "processCode" {
                    s = s.trim().to_string();
                }
                let choices: &[&str] = match key.as_str() {
                    "staticWorkflow" => &["0", "1"],
                    "appendEnable" => &["y", "n"],
                    "duplicateRemoval" => &["true", "false"],
                    _ => &[],
                };
                if !choices.is_empty() && !choices.contains(&s.as_str()) {
                    return Err(verr(format!("{key} 必须是字符串 {}", choices.join(" / "))));
                }
                out.insert(key, json!(s));
            }
            "schemaContent" | "processConfig" | "formConfig" | "nodeConfig" | "conditionRule" => {
                let text = match &value {
                    Value::String(s) => s.clone(),
                    v => v.to_string(),
                };
                let shape = if key == "schemaContent" || key == "processConfig" {
                    "object"
                } else {
                    "json"
                };
                let normalized = template_json(&key, &text, shape)?;
                validate_doc_structure(&key, &text)?;
                out.insert(key, normalized);
            }
            "pluginConfigs" | "visibleRange" | "managerUserIds" => {
                validate_doc_array(&key, &value)?;
                out.insert(key, value);
            }
            "expectedVersion" => {
                if update {
                    return Err(verr("更新文档不接受 expectedVersion"));
                }
                let n = value
                    .as_f64()
                    .ok_or_else(|| verr("expectedVersion 必须是数值"))?;
                if !n.is_finite() {
                    return Err(verr("expectedVersion 必须是有限数值"));
                }
                out.insert(key, value);
            }
            _ => {
                return Err(verr(format!(
                    "JSON 文档包含不支持的字段 {key}；请使用 MCP 参数名（如 schemaContent）"
                )))
            }
        }
    }
    if update {
        if let Some(code) = process_code {
            let code = code.trim();
            if code.is_empty() {
                return Err(verr("--process-code 不能为空"));
            }
            if out.get("processCode").is_some_and(|e| e != code) {
                return Err(verr("--process-code 与文档 processCode 不一致"));
            }
            out.insert("processCode".into(), json!(code));
        }
    }
    let mut req = vec!["name", "schemaContent"];
    if update {
        req.extend(["processCode", "processConfig"]);
    }
    for k in req {
        if !out
            .get(k)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            return Err(verr(format!("JSON 文档必填字段 {k} 不能为空")));
        }
    }
    Ok(Value::Object(out))
}

/// 逐项字段模式的参数（dws LeafSpec flags + `callOATemplateWriteResult` 的 description/icon-url 处理）。
fn template_flag_args(o: &OaTemplateWriteOptions, update: bool) -> DtResult<Value> {
    let mut a = Obj::new();
    if let Some(n) = opt_trim(&o.name) {
        a.insert("name".into(), json!(n));
    }
    for (flag, prop, v, shape) in [
        (
            "schema-content",
            "schemaContent",
            &o.schema_content,
            "object",
        ),
        (
            "process-config",
            "processConfig",
            &o.process_config,
            "object",
        ),
        ("form-config", "formConfig", &o.form_config, "json"),
        ("node-config", "nodeConfig", &o.node_config, "json"),
        ("condition-rule", "conditionRule", &o.condition_rule, "json"),
        (
            "plugin-configs",
            "pluginConfigs",
            &o.plugin_configs,
            "objects",
        ),
        ("visible-range", "visibleRange", &o.visible_range, "objects"),
        (
            "manager-user-ids",
            "managerUserIds",
            &o.manager_user_ids,
            "strings",
        ),
    ] {
        if let Some(raw) = v.as_deref().filter(|s| !s.is_empty()) {
            a.insert(prop.into(), template_json(flag, raw, shape)?);
        }
    }
    if let Some(d) = &o.description {
        a.insert("description".into(), json!(d));
    }
    if let Some(i) = &o.icon_url {
        a.insert("iconUrl".into(), json!(i));
    }
    for (flag, prop, v, choices) in [
        (
            "static-workflow",
            "staticWorkflow",
            &o.static_workflow,
            &["0", "1"][..],
        ),
        (
            "append-enable",
            "appendEnable",
            &o.append_enable,
            &["y", "n"][..],
        ),
        (
            "duplicate-removal",
            "duplicateRemoval",
            &o.duplicate_removal,
            &["true", "false"][..],
        ),
    ] {
        if let Some(s) = v.as_deref().filter(|s| !s.is_empty()) {
            if !choices.contains(&s) {
                return Err(verr(format!("--{flag} 必须是 {}", choices.join(" / "))));
            }
            a.insert(prop.into(), json!(s));
        }
    }
    if let Some(n) = o.expected_version {
        if update {
            return Err(verr("--expected-version 只用于创建模板"));
        }
        if !n.is_finite() {
            return Err(verr("--expected-version 必须是有限数值"));
        }
        a.insert("expectedVersion".into(), json!(n));
    }
    if update {
        if let Some(c) = opt_trim(&o.process_code) {
            a.insert("processCode".into(), json!(c));
        }
    } else if o.process_code.is_some() {
        return Err(verr("--process-code 只用于更新模板"));
    }
    let mut need = vec![("name", "name"), ("schemaContent", "schema-content")];
    if update {
        need.extend([
            ("processCode", "process-code"),
            ("processConfig", "process-config"),
        ]);
    }
    for (prop, flag) in need {
        if !a.contains_key(prop) {
            return Err(verr(format!("--from-document 与 --{flag} 至少指定一个")));
        }
    }
    Ok(Value::Object(a))
}

/// dws `oaTemplateCreateRejection`：按 dingOpenErrcode 识别同名 / 数量上限。
fn template_create_rejection(code: &str, msg: &str) -> Option<DtError> {
    let (reason, guidance) = match code {
        "810001" => (
            "template_name_conflict",
            "请选择：重新命名后创建、更新已有模板（先定位模板并读取详情，保留已有字段 ID 和未修改配置），或取消创建。",
        ),
        "810002" => (
            "template_count_limit",
            "请清理无效模板或联系管理员调整模板容量后重试，也可以选择更新已有模板或取消创建；重新命名不能解决数量上限。",
        ),
        _ => return None,
    };
    Some(rerr(
        reason,
        format!("创建审批模板失败（dingOpenErrcode={code}，errorMsg={msg}）。{guidance}"),
    ))
}

fn is_error_code(v: Option<&Value>) -> bool {
    match v {
        Some(Value::String(s)) => {
            let c = s.trim().to_lowercase();
            !c.is_empty() && !["0", "ok", "success", "succeed"].contains(&c.as_str())
        }
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        _ => false,
    }
}

/// dws `callOATemplateWriteResult` 的成功路径：`{processCode}`。
fn template_write_receipt(data: &Value, tool: &str) -> DtResult<Value> {
    let m = data.as_object().cloned().unwrap_or_default();
    if tool == "create_process_template" && m.get("success") != Some(&Value::Bool(true)) {
        let code = scalar_string(m.get("dingOpenErrcode"));
        if let Some(e) = template_create_rejection(&code, &scalar_string(m.get("errorMsg"))) {
            return Err(e);
        }
    }
    if m.get("success") != Some(&Value::Bool(true)) || is_error_code(m.get("dingOpenErrcode")) {
        return Err(rerr(
            "remote_failure",
            format!(
                "oa/{tool} 未返回成功响应（dingOpenErrcode={}，errorMsg={}）",
                scalar_string(m.get("dingOpenErrcode")),
                scalar_string(m.get("errorMsg"))
            ),
        ));
    }
    let code = m
        .get("result")
        .and_then(|r| r.get("processCode"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            rerr(
                "missing_process_code",
                format!("oa/{tool} result 缺少有效 processCode"),
            )
        })?;
    Ok(json!({ "processCode": code }))
}

/// dws `callOATemplateResult`：`{templates: [...]}`。
fn template_read_payload(data: &Value, tool: &str) -> DtResult<Value> {
    let m = data.as_object().cloned().unwrap_or_default();
    if m.get("success") != Some(&Value::Bool(true)) || is_error_code(m.get("dingOpenErrcode")) {
        return Err(rerr(
            "remote_failure",
            format!(
                "oa/{tool} 未返回成功响应（dingOpenErrcode={}）",
                scalar_string(m.get("dingOpenErrcode"))
            ),
        ));
    }
    let list = m.get("result").and_then(Value::as_array).ok_or_else(|| {
        rerr(
            "malformed_collection",
            format!("oa/{tool} result 必须是模板数组"),
        )
    })?;
    if !list.iter().all(Value::is_object) {
        return Err(rerr(
            "malformed_item",
            format!("oa/{tool} 模板记录必须是对象"),
        ));
    }
    if tool == "get_template_detail" && list.len() > 1 {
        return Err(rerr(
            "ambiguous_result",
            "oa/get_template_detail 返回了多个模板",
        ));
    }
    Ok(json!({ "templates": list }))
}

/* ---------------- 高级模式请求 / 表单值 ---------------- */

/// dws `decodeOARequest`：必须是 JSON 对象（字符串会先按 JSON 解析）。
fn decode_request(v: &Value) -> DtResult<Value> {
    let v = match v {
        Value::String(s) => serde_json::from_str::<Value>(s)
            .map_err(|e| verr(format!("--request JSON 解析失败: {e}")))?,
        other => other.clone(),
    };
    if !v.is_object() {
        return Err(verr("--request JSON 解析失败: 必须是 JSON 对象"));
    }
    Ok(v)
}

/// dws `oaFormValues`：`{"字段名":"值"}` → `[{name, value}]`（值必须是字符串）。
fn form_values(v: &Value) -> DtResult<Vec<Value>> {
    let v = match v {
        Value::String(s) => serde_json::from_str::<Value>(s)
            .map_err(|e| verr(format!("--form-values JSON 解析失败: {e}")))?,
        other => other.clone(),
    };
    let m = v
        .as_object()
        .ok_or_else(|| verr("--form-values JSON 解析失败: 必须是 {\"字段名\":\"值\"} 对象"))?;
    m.iter()
        .map(|(k, x)| match x {
            Value::String(s) => Ok(json!({ "name": k, "value": s })),
            _ => Err(verr(format!(
                "--form-values JSON 解析失败: 字段 {k} 的值必须是字符串"
            ))),
        })
        .collect()
}

fn admin_time(
    flag: &str,
    raw: Option<&Value>,
    required: bool,
) -> DtResult<Option<chrono::NaiveDateTime>> {
    let Some(raw) = raw else {
        return if required {
            Err(verr(format!("--request 缺少必填字段 {flag}")))
        } else {
            Ok(None)
        };
    };
    let s = raw
        .as_str()
        .ok_or_else(|| verr(format!("{flag} 必须为 yyyy-MM-dd HH:mm:ss 格式字符串")))?;
    chrono::NaiveDateTime::parse_from_str(s, ADMIN_TIME)
        .map(Some)
        .map_err(|_| verr(format!("{flag} 必须为 yyyy-MM-dd HH:mm:ss 格式，got: {s}")))
}

fn format_admin_time(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|t| t.with_timezone(&cst()).format(ADMIN_TIME).to_string())
        .unwrap_or_default()
}

/// dws `list-by-admin` 的参数（高级 / 简单两种模式）。
fn list_by_admin_args(o: &OaListByAdminOptions) -> DtResult<Value> {
    let simple_set = [
        ("process-code", o.process_code.is_some()),
        ("start", o.start.is_some()),
        ("end", o.end.is_some()),
        ("cursor", o.cursor.is_some()),
        ("limit", o.limit.is_some()),
        ("user-ids", !o.user_ids.is_empty()),
        ("statuses", !o.statuses.is_empty()),
    ];
    if let Some(req) = &o.request {
        if let Some((flag, _)) = simple_set.iter().find(|(_, set)| *set) {
            return Err(verr(format!("--request 与 --{flag} 不能同时指定")));
        }
        let req = decode_request(req)?;
        match req.get("processCode") {
            None => return Err(verr("--request 缺少必填字段 processCode")),
            Some(Value::String(s)) if !s.is_empty() => {}
            Some(_) => return Err(verr("--request processCode 必须为非空字符串")),
        }
        if let Some(ps) = req.get("pageSize") {
            let n = ps.as_f64().ok_or_else(|| verr("pageSize 必须为数字"))?;
            if !(1.0..=ADMIN_MAX_PAGE_SIZE).contains(&n) {
                return Err(verr(format!("pageSize 必须在 1-20 之间，got: {ps}")));
            }
        }
        let start = admin_time("startTime", req.get("startTime"), true)?;
        if let (Some(s), Some(e)) = (start, admin_time("endTime", req.get("endTime"), false)?) {
            if e <= s {
                return Err(verr("--request endTime 必须晚于 startTime"));
            }
        }
        return Ok(json!({ "ProcessInstanceListQueryRequest": req }));
    }
    let code =
        opt_trim(&o.process_code).ok_or_else(|| verr("--request、--process-code 至少指定一个"))?;
    let start_raw = o
        .start
        .as_deref()
        .ok_or_else(|| verr("--process-code、--start 必须同时指定（缺少 --start）"))?;
    let start = parse_flex_millis("start", start_raw)?;
    let cursor = o.cursor.unwrap_or(0.0);
    if !cursor.is_finite() {
        return Err(verr(format!("--cursor 必须为有限数字，got: {cursor}")));
    }
    let limit = o.limit.unwrap_or(20.0);
    if !limit.is_finite() {
        return Err(verr(format!("--limit 必须为有限数字，got: {limit}")));
    }
    if !(1.0..=ADMIN_MAX_PAGE_SIZE).contains(&limit) {
        return Err(verr(format!("--limit 必须在 1-20 之间，got: {limit}")));
    }
    let num = |f: f64| {
        if f.fract() == 0.0 {
            json!(f as i64)
        } else {
            json!(f)
        }
    };
    let mut r = Obj::new();
    r.insert("processCode".into(), json!(code));
    r.insert("startTime".into(), json!(format_admin_time(start)));
    r.insert("cursor".into(), num(cursor));
    r.insert("pageSize".into(), num(limit));
    if let Some(e) = o.end.as_deref().filter(|s| !s.is_empty()) {
        let end = parse_flex_millis("end", e)?;
        if end <= start {
            return Err(verr("--end 必须晚于 --start"));
        }
        r.insert("endTime".into(), json!(format_admin_time(end)));
    }
    if !o.user_ids.is_empty() {
        r.insert("userIds".into(), json!(trim_list(&o.user_ids)));
    }
    if !o.statuses.is_empty() {
        r.insert("statuses".into(), json!(trim_list(&o.statuses)));
    }
    Ok(json!({ "ProcessInstanceListQueryRequest": r }))
}

fn forecast_args(o: &OaForecastOptions) -> DtResult<Value> {
    if let Some(req) = &o.request {
        for (flag, set) in [
            ("process-code", o.process_code.is_some()),
            ("dept-id", o.dept_id.is_some()),
            ("form-values", o.form_values.is_some()),
        ] {
            if set {
                return Err(verr(format!("--request 与 --{flag} 不能同时指定")));
            }
        }
        return Ok(json!({ "ProcessForecastPopRequest": decode_request(req)? }));
    }
    let code =
        opt_trim(&o.process_code).ok_or_else(|| verr("--request、--process-code 至少指定一个"))?;
    let dept = o
        .dept_id
        .ok_or_else(|| verr("--process-code、--dept-id、--form-values 必须同时指定"))?;
    let values = form_values(
        o.form_values
            .as_ref()
            .ok_or_else(|| verr("--process-code、--dept-id、--form-values 必须同时指定"))?,
    )?;
    Ok(json!({ "ProcessForecastPopRequest": {
        "processCode": code, "deptId": dept, "formComponentValues": [values]
    }}))
}

fn create_instance_args(o: &OaCreateInstanceOptions) -> DtResult<Value> {
    if let Some(req) = &o.request {
        for (flag, set) in [
            ("process-code", o.process_code.is_some()),
            ("dept-id", o.dept_id.is_some()),
            ("form-values", o.form_values.is_some()),
            ("originator-user-id", o.originator_user_id.is_some()),
            ("approvers", !o.approvers.is_empty()),
            ("approvers-action-type", o.approvers_action_type.is_some()),
            ("cc-list", !o.cc_list.is_empty()),
            ("cc-position", o.cc_position.is_some()),
        ] {
            if set {
                return Err(verr(format!("--request 与 --{flag} 不能同时指定")));
            }
        }
        return Ok(json!({ "ProcessInstanceCreationPopRequest": decode_request(req)? }));
    }
    let code =
        opt_trim(&o.process_code).ok_or_else(|| verr("--request、--process-code 至少指定一个"))?;
    let values = form_values(
        o.form_values
            .as_ref()
            .ok_or_else(|| verr("--process-code、--form-values 必须同时指定"))?,
    )?;
    let mut r = Obj::new();
    r.insert("processCode".into(), json!(code));
    r.insert("formComponentValues".into(), json!(values));
    r.insert("deptId".into(), json!(o.dept_id.unwrap_or(-1)));
    if let Some(u) = o.originator_user_id.as_deref().filter(|s| !s.is_empty()) {
        r.insert("originatorUserId".into(), json!(u));
    }
    let approvers = trim_list(&o.approvers);
    if !approvers.is_empty() {
        let action = o.approvers_action_type.as_deref().unwrap_or("OR");
        if !["AND", "OR", "NONE"].contains(&action) {
            return Err(verr("--approvers-action-type 必须为 AND、OR 或 NONE"));
        }
        r.insert(
            "approvers".into(),
            json!([{ "actionType": action, "userIds": approvers }]),
        );
    }
    let cc = trim_list(&o.cc_list);
    if !cc.is_empty() {
        let pos = o.cc_position.as_deref().unwrap_or("START");
        if !["START", "FINISH", "START_FINISH"].contains(&pos) {
            return Err(verr("--cc-position 必须为 START、FINISH 或 START_FINISH"));
        }
        r.insert("ccList".into(), json!(cc));
        r.insert("ccPosition".into(), json!(pos));
    }
    Ok(json!({ "ProcessInstanceCreationPopRequest": r }))
}

/* ---------------- 附件 ---------------- */

/// dws `parseOAAttachmentFileInfos`：1-10 项，每项只含数字 spaceId 与非空字符串 fileId。
fn file_infos(v: &Value) -> DtResult<Vec<Value>> {
    let v = match v {
        Value::String(s) => serde_json::from_str::<Value>(s)
            .map_err(|e| verr(format!("--file-infos JSON 解析失败: {e}")))?,
        other => other.clone(),
    };
    let arr = v
        .as_array()
        .ok_or_else(|| verr("--file-infos JSON 解析失败: 必须是数组"))?;
    if arr.is_empty() || arr.len() > 10 {
        return Err(verr("--file-infos 必须包含 1 至 10 个文件"));
    }
    let mut out = Vec::with_capacity(arr.len());
    for (i, item) in arr.iter().enumerate() {
        let n = i + 1;
        let m = item
            .as_object()
            .ok_or_else(|| verr(format!("--file-infos 第 {n} 项必须是对象")))?;
        if let Some(k) = m.keys().find(|k| *k != "spaceId" && *k != "fileId") {
            return Err(verr(format!("--file-infos 第 {n} 项包含未知字段 {k:?}")));
        }
        let space = m
            .get("spaceId")
            .ok_or_else(|| verr(format!("--file-infos 第 {n} 项缺少 spaceId")))?;
        if !space.is_number() {
            return Err(verr(format!("--file-infos 第 {n} 项 spaceId 必须是数字")));
        }
        let file = m
            .get("fileId")
            .ok_or_else(|| verr(format!("--file-infos 第 {n} 项缺少 fileId")))?
            .as_str()
            .ok_or_else(|| verr(format!("--file-infos 第 {n} 项 fileId 必须是字符串")))?
            .trim();
        if file.is_empty() {
            return Err(verr(format!("--file-infos 第 {n} 项 fileId 不能为空")));
        }
        out.push(json!({ "spaceId": space, "fileId": file }));
    }
    Ok(out)
}

/// dws `callOAAttachmentResult`：取响应的 `result`。
fn attachment_result(data: &Value, tool: &str) -> DtResult<Value> {
    let m = data.as_object().ok_or_else(|| {
        rerr(
            "malformed_response",
            format!("oa/{tool} 返回值不是 JSON 对象"),
        )
    })?;
    m.get("result")
        .cloned()
        .ok_or_else(|| rerr("missing_result", format!("oa/{tool} 返回值缺少 result")))
}

/// dws `validateOAAttachmentCommitResult`：spaceId / fileName / fileSize / fileId 必需，spaceId 归一为整数。
fn commit_result(data: &Value) -> DtResult<Value> {
    const T: &str = "oa/commit_attachment_upload_info";
    let mut m = data
        .get("result")
        .and_then(Value::as_object)
        .cloned()
        .ok_or_else(|| verr(format!("{T} 返回值 result 不是有效的 JSON 对象")))?;
    match m.get("spaceId") {
        Some(Value::String(s)) if !s.trim().is_empty() => {
            let n: i64 = s
                .trim()
                .parse()
                .map_err(|_| verr(format!("{T} 返回值字段 spaceId 不是有效整数")))?;
            m.insert("spaceId".into(), json!(n));
        }
        Some(Value::Number(_)) => {}
        _ => return Err(verr(format!("{T} 返回值缺少必需字段 spaceId"))),
    }
    if !m
        .get("fileName")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return Err(verr(format!("{T} 返回值缺少必需字段 fileName")));
    }
    match m.get("fileSize").and_then(Value::as_f64) {
        Some(n) if n > 0.0 => {}
        Some(_) => return Err(verr(format!("{T} 返回值字段 fileSize 必须大于 0"))),
        None => return Err(verr(format!("{T} 返回值缺少必需字段 fileSize"))),
    }
    if !m
        .get("fileId")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return Err(verr(format!("{T} 返回值缺少必需字段 fileId")));
    }
    Ok(Value::Object(m))
}

/// dws `parseOAAttachmentUploadInfo`：resourceUrls[0]、headers（必须含 Authorization 与 x-oss-date）、uploadKey。
fn oa_upload_info(data: &Value) -> DtResult<files::UploadInfo> {
    const T: &str = "oa/init_attachment_upload_info";
    let r = data
        .get("result")
        .and_then(Value::as_object)
        .ok_or_else(|| rerr("missing_result", format!("{T} 返回值缺少 result")))?;
    let key = r
        .get("uploadKey")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if key.trim().is_empty() {
        return Err(verr(format!("{T} 返回值缺少 uploadKey")));
    }
    let url = r
        .get("resourceUrls")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| verr(format!("{T} 返回值缺少 resourceUrls")))?[0]
        .as_str()
        .unwrap_or_default();
    if url.trim().is_empty() {
        return Err(verr(format!("{T} 首个 resourceUrls 为空")));
    }
    let hs = r
        .get("headers")
        .and_then(Value::as_object)
        .ok_or_else(|| verr(format!("{T} 返回值缺少 headers")))?;
    let headers: Vec<(String, String)> = hs
        .iter()
        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
        .collect();
    let has = |name: &str| {
        headers
            .iter()
            .any(|(k, v)| k == name && !v.trim().is_empty())
    };
    if !has("Authorization") || !has("x-oss-date") {
        return Err(verr(format!(
            "{T} headers 缺少必需的签名字段 Authorization 或 x-oss-date"
        )));
    }
    Ok(files::UploadInfo {
        resource_url: url.to_string(),
        upload_key: key.to_string(),
        headers,
    })
}

/// dws `parseImageUploadResult`：success 必须为真，必须有 mediaIdV2。
fn image_result(data: &Value) -> DtResult<Value> {
    const T: &str = "dingtalk-file/upload_media";
    let d = match data.get("result") {
        Some(r) if r.is_object() && data.get("mediaIdV2").is_none() => r,
        _ => data,
    };
    let s = |k: &str| {
        d.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_string()
    };
    if d.get("success") != Some(&Value::Bool(true)) {
        let mut detail = s("errorMsg");
        if detail.is_empty() {
            detail = s("message");
        }
        if !s("errorCode").is_empty() {
            detail = format!("{detail} (errorCode={})", s("errorCode"))
                .trim()
                .to_string();
        }
        if detail.is_empty() {
            detail = "服务端未返回错误详情".into();
        }
        if !s("logId").is_empty() {
            detail = format!("{detail} (logId={})", s("logId"));
        }
        return Err(rerr("remote_failure", format!("{T} 上传失败: {detail}")));
    }
    let v2 = s("mediaIdV2");
    if v2.is_empty() {
        return Err(rerr(
            "missing_media_id",
            format!("{T} 返回 success=true 但缺少 mediaIdV2，无法组装 DDPhotoField value（数组转义字符串）"),
        ));
    }
    let mut out = Obj::new();
    out.insert("mediaIdV2".into(), json!(v2));
    if !s("mediaIdV1").is_empty() {
        out.insert("mediaIdV1".into(), json!(s("mediaIdV1")));
    }
    Ok(Value::Object(out))
}

fn after_write_err(r: ApiResult, e: DtError) -> ApiResult {
    ApiResult {
        ok: false,
        error: Some(e.message.clone()),
        error_code: e.code,
        ..r
    }
}

/* ------------------------------------------------------------------ */
/* 方法                                                                */
/* ------------------------------------------------------------------ */

impl crate::products::OaApi<'_> {
    async fn oa_instance_page(
        &self,
        tool: &str,
        args: DtResult<(Value, i64)>,
        collection: &str,
    ) -> ApiResult {
        let (args, page) = match args {
            Ok(v) => v,
            Err(e) => return ApiResult::err(&e),
        };
        let r = self.read(P, tool, args).await;
        if !r.ok {
            return r;
        }
        let data = r.data.unwrap_or(Value::Null);
        match project_instances(&data)
            .and_then(|items| Ok((items, has_more_page(&result_obj(&data), tool, page)?)))
        {
            Ok((items, ev)) => done(P, tool, page_payload(collection, items, &ev)),
            Err(e) => fail(P, tool, e),
        }
    }

    /// dws `oaFirstPageOnly`：只读首页，仍有后续页时失败。
    async fn oa_first_page_only(&self, tool: &str, collection: &str, args: Value) -> ApiResult {
        let r = self.read(P, tool, args).await;
        if !r.ok {
            return r;
        }
        let data = r.data.unwrap_or(Value::Null);
        let checked = project_instances(&data).and_then(|items| {
            let ev = has_more_page(&result_obj(&data), tool, 1)?;
            if ev.has_more {
                return Err(rerr(
                    "unavailable_continuation",
                    "兼容入口没有页码参数且结果仍有后续页；请改用对应可分页的方法",
                ));
            }
            Ok(items)
        });
        match checked {
            Ok(items) => done(P, tool, complete_payload(collection, items)),
            Err(e) => fail(P, tool, e),
        }
    }

    /// 查询待我处理的审批（dws `oa +list-pending` / `oa approval list-pending`）→ `oa/get_todo_tasks`。
    ///
    /// 页码 > 0、每页 1-100；日期筛选为 `yyyy-MM-dd` 且起始不晚于截止；兼容参数 `start` / `end`
    /// （epoch 毫秒或 ISO-8601）换算为 `createTimeFrom` / `createTimeTo`。严格校验 success、`result.values`、
    /// processInstanceId 与 hasMore。返回 `{count, instances[{processInstanceId, title, status, businessId,
    /// originatorName, createTime}], complete, nextPage?}`。
    pub async fn list_pending_approvals(&self, o: OaApprovalListOptions) -> ApiResult {
        let k = ListKind {
            create_before: true,
            legacy_range: true,
            ..Default::default()
        };
        self.oa_instance_page("get_todo_tasks", list_args(&o, k), "instances")
            .await
    }

    /// 查询我已处理过的审批（dws `oa +list-executed` / `oa approval list-executed`）→ `oa/get_done_tasks`。
    /// 校验与返回结构同 [`Self::list_pending_approvals`]；支持 `process_instance_status`。
    pub async fn list_executed_approvals(&self, o: OaApprovalListOptions) -> ApiResult {
        let k = ListKind {
            status: true,
            ..Default::default()
        };
        self.oa_instance_page("get_done_tasks", list_args(&o, k), "instances")
            .await
    }

    /// 查询我已发起的审批（dws `oa +list-submitted` / `oa approval list-submitted`）→ `oa/get_submitted_instances`。
    /// 校验与返回结构同 [`Self::list_pending_approvals`]；支持 `process_instance_status`。
    pub async fn list_submitted_approvals(&self, o: OaApprovalListOptions) -> ApiResult {
        let k = ListKind {
            status: true,
            ..Default::default()
        };
        self.oa_instance_page("get_submitted_instances", list_args(&o, k), "instances")
            .await
    }

    /// 查询抄送我的审批（dws `oa +list-cc` / `oa approval list-cc`）→ `oa/get_noticed_instances`。
    /// 校验与返回结构同 [`Self::list_pending_approvals`]；支持 `unread_only`（空终页必须带 hasMore）。
    pub async fn list_cc_approvals(&self, o: OaApprovalListOptions) -> ApiResult {
        let k = ListKind {
            unread_only: true,
            ..Default::default()
        };
        self.oa_instance_page("get_noticed_instances", list_args(&o, k), "instances")
            .await
    }

    /// 列出我可见的审批表单（dws `oa +list-forms` / `oa approval list-forms`）→ `oa/list_user_visible_process`。
    ///
    /// `cursor` ≥ 0（默认 0），`limit` 1-100（默认 100）；续页游标必须严格前进。
    /// 返回 `{count, forms[{processCode, name, iconUrl}], complete, nextPage?}`（nextPage 为下一页游标）。
    pub async fn list_forms(&self, cursor: Option<i64>, limit: Option<i64>) -> ApiResult {
        const T: &str = "list_user_visible_process";
        let (cursor, limit) = (cursor.unwrap_or(0), limit.unwrap_or(100));
        if cursor < 0 {
            return ApiResult::invalid("--cursor 不能小于 0");
        }
        if !(1..=100).contains(&limit) {
            return ApiResult::invalid("--limit 必须在 1 到 100 之间");
        }
        let r = self
            .read(P, T, json!({ "cursor": cursor, "pageSize": limit }))
            .await;
        if !r.ok {
            return r;
        }
        let data = r.data.unwrap_or(Value::Null);
        match project_forms(&data, "result.processCodeList")
            .and_then(|f| Ok((f, cursor_page(&result_obj(&data), cursor)?)))
        {
            Ok((forms, ev)) => done(P, T, page_payload("forms", forms, &ev)),
            Err(e) => fail(P, T, e),
        }
    }

    /// 按关键字搜索我可见的审批表单（dws `oa +search-forms` / `oa approval search-forms`）→ `oa/search_form`。
    /// 返回 `{count, forms[{processCode, name, iconUrl}], complete: true}`。
    pub async fn search_forms(&self, query: &str) -> ApiResult {
        const T: &str = "search_form";
        let q = match required(query, "query") {
            Ok(q) => q,
            Err(e) => return ApiResult::err(&e),
        };
        let r = self.read(P, T, json!({ "query": q })).await;
        if !r.ok {
            return r;
        }
        match project_forms(r.data.as_ref().unwrap_or(&Value::Null), "result") {
            Ok(forms) => done(P, T, complete_payload("forms", forms)),
            Err(e) => fail(P, T, e),
        }
    }

    /// 近 90 天待我审批的首页摘要（dws `oa +pending`）→ `oa/get_todo_tasks`。
    ///
    /// `limit` 1-100（默认 20）；仍有后续页时失败（改用 [`Self::list_pending_approvals`]）。
    /// 返回 `{count, pending[...], complete: true}`。
    pub async fn get_pending_summary(&self, limit: Option<i64>) -> ApiResult {
        let limit = match validate_limit(limit) {
            Ok(l) => l,
            Err(e) => return ApiResult::err(&e),
        };
        let (from, to) = last_90_days();
        let args = json!({ "pageNumber": 1, "pageSize": limit, "createTimeFrom": from, "createTimeTo": to });
        self.oa_first_page_only("get_todo_tasks", "pending", args)
            .await
    }

    /// 我已处理审批的首页摘要（dws `oa +done-approvals`）→ `oa/get_done_tasks`。
    /// `limit` 1-100（默认 20）；返回 `{count, done[...], complete: true}`。
    pub async fn get_done_summary(&self, limit: Option<i64>) -> ApiResult {
        let limit = match validate_limit(limit) {
            Ok(l) => l,
            Err(e) => return ApiResult::err(&e),
        };
        self.oa_first_page_only(
            "get_done_tasks",
            "done",
            json!({ "pageNumber": 1, "pageSize": limit }),
        )
        .await
    }

    /// 列出我发起的审批（dws `oa +my-initiated`）→ `oa/get_submitted_instances`。
    /// 页码默认 1、每页默认 20；返回 `{count, initiated[...], complete, nextPage?}`。
    pub async fn list_my_initiated(
        &self,
        query: Option<&str>,
        page: Option<i64>,
        limit: Option<i64>,
    ) -> ApiResult {
        let (page, limit) = (page.unwrap_or(1), limit.unwrap_or(20));
        let args = validate_page(page, limit).map(|_| {
            let mut a = json!({ "pageNumber": page, "pageSize": limit });
            if let Some(q) = query.filter(|q| !q.is_empty()) {
                a["query"] = json!(q);
            }
            (a, page)
        });
        self.oa_instance_page("get_submitted_instances", args, "initiated")
            .await
    }

    /// 按关键词一键同意我的一条待审批单据（dws `oa +approve-by`）。高风险写操作。
    ///
    /// 流程：`oa/get_todo_tasks`（近 90 天、首页 20 条、query=关键词，必须没有后续页）→ 按标题 / businessId
    /// 包含或 processInstanceId 相等唯一匹配一条 → `oa/list_pending_tasks` 唯一一条 taskId →
    /// `oa/approve_processInstance` → 再读 `oa/list_pending_tasks` 确认该 taskId 已不在待处理集合。
    /// 返回 `{processInstanceId, taskId, verified: true}`；dry_run 时只走到写之前，返回写请求预览。
    pub async fn approve_by_keyword(&self, keyword: &str, comment: Option<&str>) -> ApiResult {
        let kw = match required(keyword, "keyword") {
            Ok(k) => k,
            Err(e) => return ApiResult::err(&e),
        };
        let (from, to) = last_90_days();
        let r = self
            .read(
                P,
                "get_todo_tasks",
                json!({ "pageNumber": 1, "pageSize": 20, "createTimeFrom": from, "createTimeTo": to, "query": kw }),
            )
            .await;
        if !r.ok {
            return r;
        }
        let data = r.data.unwrap_or(Value::Null);
        let items = match project_instances(&data).and_then(|items| {
            if has_more_page(&result_obj(&data), "get_todo_tasks", 1)?.has_more {
                return Err(rerr(
                    "ambiguous_incomplete_search",
                    "待办搜索仍有后续页，无法证明关键词唯一",
                ));
            }
            Ok(items)
        }) {
            Ok(i) => i,
            Err(e) => return fail(P, "get_todo_tasks", e),
        };
        let needle = kw.to_lowercase();
        let matches: Vec<String> = items
            .iter()
            .filter(|it| {
                let s = |k: &str| {
                    it.get(k)
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_lowercase()
                };
                s("title").contains(&needle)
                    || s("businessId").contains(&needle)
                    || s("processInstanceId") == needle
            })
            .map(|it| {
                it["processInstanceId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string()
            })
            .collect();
        if matches.len() != 1 {
            return ApiResult::invalid(&format!(
                "关键词必须唯一匹配一条待审批实例，当前匹配 {} 条",
                matches.len()
            ));
        }
        let instance = matches[0].clone();
        let t = self
            .read(
                P,
                "list_pending_tasks",
                json!({ "processInstanceId": instance }),
            )
            .await;
        if !t.ok {
            return t;
        }
        let tasks = match project_tasks(t.data.as_ref().unwrap_or(&Value::Null)) {
            Ok(t) => t,
            Err(e) => return fail(P, "list_pending_tasks", e),
        };
        if tasks.len() != 1 {
            return ApiResult::invalid(&format!(
                "审批实例必须唯一对应一条待处理任务，当前为 {} 条",
                tasks.len()
            ));
        }
        let task = tasks[0].clone();
        let Some(task_num) = task_number(&task) else {
            return fail(
                P,
                "list_pending_tasks",
                rerr("malformed_task_identity", "taskId 不是可写入审批接口的数字"),
            );
        };
        let mut args = json!({ "processInstanceId": instance, "taskId": task_num });
        if let Some(c) = comment.filter(|c| !c.is_empty()) {
            args["remark"] = json!(c);
        }
        let w = self
            .write(
                WriteMeta::new("oa.approve_by")
                    .to(json!({ "processInstanceId": instance, "taskId": task })),
                P,
                "approve_processInstance",
                Ok(args),
            )
            .await;
        if !w.ok || w.dry_run || w.already_sent {
            return w;
        }
        if let Err(e) = require_success(w.data.as_ref().unwrap_or(&Value::Null)) {
            return after_write_err(w, e);
        }
        let rb = self
            .read(
                P,
                "list_pending_tasks",
                json!({ "processInstanceId": instance }),
            )
            .await;
        if !rb.ok {
            return after_write_err(
                w,
                rerr(
                    "readback_failed",
                    "审批写入后无法读取任务状态；远端效果未知",
                ),
            );
        }
        match project_tasks(rb.data.as_ref().unwrap_or(&Value::Null)) {
            Err(_) => after_write_err(
                w,
                rerr(
                    "readback_malformed",
                    "审批写入后的任务读回无法验证；远端效果未知",
                ),
            ),
            Ok(remaining) if remaining.contains(&task) => after_write_err(
                w,
                rerr("write_not_observed", "审批任务写后读回仍处于待处理集合"),
            ),
            Ok(_) => ApiResult {
                data: Some(
                    json!({ "processInstanceId": instance, "taskId": task, "verified": true }),
                ),
                ..w
            },
        }
    }

    /// 获取审批实例详情（dws `oa approval detail`）→ `oa/get_processInstance_detail`，原样返回。
    pub async fn get_approval(&self, instance_id: &str) -> ApiResult {
        match required(instance_id, "instance-id") {
            Ok(id) => {
                self.read(
                    P,
                    "get_processInstance_detail",
                    json!({ "processInstanceId": id }),
                )
                .await
            }
            Err(e) => ApiResult::err(&e),
        }
    }

    /// 获取审批操作记录（dws `oa approval records`）→ `oa/get_processInstance_records`，原样返回。
    pub async fn list_approval_records(&self, instance_id: &str) -> ApiResult {
        match required(instance_id, "instance-id") {
            Ok(id) => {
                self.read(
                    P,
                    "get_processInstance_records",
                    json!({ "processInstanceId": id }),
                )
                .await
            }
            Err(e) => ApiResult::err(&e),
        }
    }

    /// 查询某实例里待我审批的任务 ID（dws `oa approval tasks`）→ `oa/list_pending_tasks`，原样返回。
    pub async fn list_approval_tasks(&self, instance_id: &str) -> ApiResult {
        match required(instance_id, "instance-id") {
            Ok(id) => {
                self.read(P, "list_pending_tasks", json!({ "processInstanceId": id }))
                    .await
            }
            Err(e) => ApiResult::err(&e),
        }
    }

    /// 按 processCode 与时间窗查询我发起的实例（dws `oa approval list-initiated`）→ `oa/list_initiated_instances`。
    /// 参数 `{processCode, startTime, endTime, nextToken, maxResults}`（毫秒 / 数字），原样返回。
    pub async fn list_initiated_approvals(&self, o: OaListInitiatedOptions) -> ApiResult {
        let args = (|| {
            let code = required(&o.process_code, "process-code")?;
            let s = parse_flex_millis("start", &o.start)?;
            let e = parse_flex_millis("end", &o.end)?;
            if e <= s {
                return Err(verr("--end 必须晚于 --start"));
            }
            Ok(json!({
                "processCode": code, "startTime": s, "endTime": e,
                "nextToken": o.cursor.unwrap_or(0), "maxResults": o.limit.unwrap_or(20),
            }))
        })();
        match args {
            Ok(a) => self.read(P, "list_initiated_instances", a).await,
            Err(e) => ApiResult::err(&e),
        }
    }

    /// 获取审批任务的被催办人 userId（dws `oa approval ding-info`）→ `oa/oa_ding_user`，原样返回。
    /// 返回的 userId 可交给 [`crate::products::DingApi::send_robot_ding`] 发 DING 催办。
    pub async fn get_ding_info(&self, task_id: &str) -> ApiResult {
        match required(task_id, "task-id") {
            Ok(id) => self.read(P, "oa_ding_user", json!({ "taskId": id })).await,
            Err(e) => ApiResult::err(&e),
        }
    }

    async fn oa_decide(
        &self,
        tool: &str,
        label: &str,
        instance_id: &str,
        task_id: &str,
        remark: Option<&str>,
    ) -> ApiResult {
        let args = (|| {
            let id = required(instance_id, "instance-id")?;
            let t = required(task_id, "task-id")?;
            let n =
                task_number(&t).ok_or_else(|| verr(format!("--task-id 必须是数字，got: {t}")))?;
            let mut a = json!({ "processInstanceId": id, "taskId": n });
            if let Some(r) = remark.filter(|r| !r.is_empty()) {
                a["remark"] = json!(r);
            }
            Ok(a)
        })();
        self.write(
            WriteMeta::new(label)
                .to(json!({ "processInstanceId": instance_id, "taskId": task_id }))
                .input(remark.unwrap_or_default()),
            P,
            tool,
            args,
        )
        .await
    }

    /// 同意审批（dws `oa approval approve`）→ `oa/approve_processInstance`。写操作；taskId 以数字传给服务端。
    pub async fn approve(
        &self,
        instance_id: &str,
        task_id: &str,
        remark: Option<&str>,
    ) -> ApiResult {
        self.oa_decide(
            "approve_processInstance",
            "oa.approve",
            instance_id,
            task_id,
            remark,
        )
        .await
    }

    /// 拒绝审批（dws `oa approval reject`）→ `oa/reject_processInstance`。写操作。
    pub async fn reject(
        &self,
        instance_id: &str,
        task_id: &str,
        remark: Option<&str>,
    ) -> ApiResult {
        self.oa_decide(
            "reject_processInstance",
            "oa.reject",
            instance_id,
            task_id,
            remark,
        )
        .await
    }

    /// 撤销我已发起的审批（dws `oa approval revoke`）→ `oa/revoke_processInstance`。高风险写操作。
    pub async fn revoke(&self, instance_id: &str, remark: Option<&str>) -> ApiResult {
        let args = required(instance_id, "instance-id").map(|id| {
            let mut a = json!({ "processInstanceId": id });
            if let Some(r) = remark.filter(|r| !r.is_empty()) {
                a["remark"] = json!(r);
            }
            a
        });
        self.write(
            WriteMeta::new("oa.revoke").to(json!({ "processInstanceId": instance_id })),
            P,
            "revoke_processInstance",
            args,
        )
        .await
    }

    /// 转交审批任务（dws `oa approval redirect-task`）→ `oa/redirect_task`。写操作。
    pub async fn redirect_task(
        &self,
        task_id: &str,
        to_actioner_id: &str,
        remark: Option<&str>,
    ) -> ApiResult {
        let args = (|| {
            let t = required(task_id, "task-id")?;
            let to = required(to_actioner_id, "to-actioner-id")?;
            let mut a = json!({ "taskId": t, "toActionerId": to });
            if let Some(r) = remark.filter(|r| !r.is_empty()) {
                a["remark"] = json!(r);
            }
            Ok(a)
        })();
        self.write(
            WriteMeta::new("oa.redirect_task")
                .to(json!({ "taskId": task_id, "toActionerId": to_actioner_id })),
            P,
            "redirect_task",
            args,
        )
        .await
    }

    /// 给审批实例添加评论（dws `oa approval oa-comments`）→ `oa/dingflow_comments`。写操作。
    pub async fn add_comment(&self, instance_id: &str, content: &str) -> ApiResult {
        let args = (|| {
            let id = required(instance_id, "instance-id")?;
            if content.is_empty() {
                return Err(verr("--content 不能为空"));
            }
            Ok(json!({ "processInstanceId": id, "text": content }))
        })();
        self.write(
            WriteMeta::new("oa.comment")
                .to(json!({ "processInstanceId": instance_id }))
                .input(content),
            P,
            "dingflow_comments",
            args,
        )
        .await
    }

    /// 给审批实例追加抄送人（dws `oa approval oa-cc-noticer`）→ `oa/oa_cc_noticer`。写操作。
    pub async fn add_cc(&self, instance_id: &str, users: &[String]) -> ApiResult {
        let list = trim_list(users);
        let args = (|| {
            let id = required(instance_id, "instance-id")?;
            if list.is_empty() {
                return Err(verr("--users 不能为空"));
            }
            Ok(json!({ "processInstanceId": id, "userList": list }))
        })();
        self.write(
            WriteMeta::new("oa.cc_noticer")
                .to(json!({ "processInstanceId": instance_id, "users": list })),
            P,
            "oa_cc_noticer",
            args,
        )
        .await
    }

    /// 对审批任务加签（dws `oa approval append-task`）→ `oa/append_task`。写操作。
    pub async fn append_task(&self, o: OaAppendTaskOptions) -> ApiResult {
        let users = trim_list(&o.appender_user_ids);
        let args = (|| {
            let id = required(&o.instance_id, "instance-id")?;
            let t = required(&o.task_id, "task-id")?;
            if !["before", "after", "Parallel"].contains(&o.append_type.as_str()) {
                return Err(verr(format!(
                    "--type 必须是 before、after 或 Parallel，got: {}",
                    o.append_type
                )));
            }
            if !["ALL", "ONE_BY_ONE"].contains(&o.activate_type.as_str()) {
                return Err(verr(format!(
                    "--activate-type 必须是 ALL 或 ONE_BY_ONE，got: {}",
                    o.activate_type
                )));
            }
            if users.is_empty() {
                return Err(verr("--appender-user-ids 不能为空"));
            }
            Ok(json!({
                "processInstanceId": id, "taskId": t, "type": o.append_type,
                "appenderUserIds": users, "activateType": o.activate_type, "agreeAll": o.agree_all,
            }))
        })();
        self.write(
            WriteMeta::new("oa.append_task")
                .to(json!({ "processInstanceId": o.instance_id, "taskId": o.task_id })),
            P,
            "append_task",
            args,
        )
        .await
    }

    /// 查询审批任务可退回的节点（dws `oa approval revert-activities`）→ `oa/get_inst_revert_activities`，原样返回。
    pub async fn list_revert_activities(&self, task_id: &str) -> ApiResult {
        let args = required(task_id, "task-id").and_then(|t| {
            task_number(&t)
                .map(|n| json!({ "taskId": n }))
                .ok_or_else(|| verr(format!("--task-id 必须是数字，got: {t}")))
        });
        match args {
            Ok(a) => self.read(P, "get_inst_revert_activities", a).await,
            Err(e) => ApiResult::err(&e),
        }
    }

    /// 退回审批任务到审批人或发起人（dws `oa approval revert-task`）→ `oa/revert_task`。写操作。
    ///
    /// 退回发起人（REVERT_FOR_RESUBMIT）时 `target_activity_id` 必须是 `sid-startevent`。
    /// 参数包在 `RevertTaskRequest` 里。
    pub async fn revert_task(&self, o: OaRevertTaskOptions) -> ApiResult {
        let args = (|| {
            let id = required(&o.instance_id, "instance-id")?;
            let t = required(&o.task_id, "task-id")?;
            let target = required(&o.target_activity_id, "target-activity-id")?;
            let action = required(&o.action, "action")?;
            if action != "REVERT_FOR_APPROVAL" && action != "REVERT_FOR_RESUBMIT" {
                return Err(verr(format!(
                    "--action 必须是 REVERT_FOR_APPROVAL 或 REVERT_FOR_RESUBMIT，got: {action}"
                )));
            }
            if action == "REVERT_FOR_RESUBMIT" && target != "sid-startevent" {
                return Err(verr(format!(
                    "--action=REVERT_FOR_RESUBMIT 时 --target-activity-id 必须为 sid-startevent，got: {target}"
                )));
            }
            let n =
                task_number(&t).ok_or_else(|| verr(format!("--task-id 必须是数字，got: {t}")))?;
            let mut inner = json!({
                "processInstanceId": id, "taskId": n, "targetActivityId": target, "revertAction": action,
            });
            if let Some(r) = o.remark.as_deref().filter(|r| !r.is_empty()) {
                inner["remark"] = json!(r);
            }
            Ok(json!({ "RevertTaskRequest": inner }))
        })();
        self.write(
            WriteMeta::new("oa.revert_task")
                .to(json!({ "processInstanceId": o.instance_id, "taskId": o.task_id })),
            P,
            "revert_task",
            args,
        )
        .await
    }

    /// 查询我在当前组织可管理的审批模板（dws `oa approval template list`）→ `oa/list_manage_templates`。
    /// 要求 success=true、result 为对象数组；返回 `{templates: [...]}`。
    pub async fn list_templates(&self) -> ApiResult {
        const T: &str = "list_manage_templates";
        let r = self.read(P, T, json!({})).await;
        if !r.ok {
            return r;
        }
        match template_read_payload(r.data.as_ref().unwrap_or(&Value::Null), T) {
            Ok(p) => done(P, T, p),
            Err(e) => fail(P, T, e),
        }
    }

    /// 获取审批模板详情（表单 Schema 与流程配置）（dws `oa approval template detail`）→ `oa/get_template_detail`
    /// （`processCodes: [code]`）。返回 `{templates: [...]}`，最多一项。
    pub async fn get_template(&self, process_code: &str) -> ApiResult {
        const T: &str = "get_template_detail";
        let code = match required(process_code, "process-code") {
            Ok(c) => c,
            Err(e) => return ApiResult::err(&e),
        };
        let r = self.read(P, T, json!({ "processCodes": [code] })).await;
        if !r.ok {
            return r;
        }
        match template_read_payload(r.data.as_ref().unwrap_or(&Value::Null), T) {
            Ok(p) => done(P, T, p),
            Err(e) => fail(P, T, e),
        }
    }

    fn oa_template_args(&self, o: &OaTemplateWriteOptions, update: bool) -> DtResult<Value> {
        let Some(doc) = o.from_document.as_deref() else {
            return template_flag_args(o, update);
        };
        if doc.trim().is_empty() {
            return Err(verr("--from-document 必须是工作目录内 JSON 文档的相对路径"));
        }
        for (flag, set) in [
            ("name", o.name.is_some()),
            ("schema-content", o.schema_content.is_some()),
            ("process-config", o.process_config.is_some()),
            ("description", o.description.is_some()),
            ("icon-url", o.icon_url.is_some()),
            ("form-config", o.form_config.is_some()),
            ("node-config", o.node_config.is_some()),
            ("condition-rule", o.condition_rule.is_some()),
            ("plugin-configs", o.plugin_configs.is_some()),
            ("visible-range", o.visible_range.is_some()),
            ("manager-user-ids", o.manager_user_ids.is_some()),
            ("static-workflow", o.static_workflow.is_some()),
            ("append-enable", o.append_enable.is_some()),
            ("duplicate-removal", o.duplicate_removal.is_some()),
            ("expected-version", o.expected_version.is_some()),
        ] {
            if set {
                return Err(verr(format!(
                    "--from-document 不能与 --{flag} 混用；请在 JSON 文档中设置该字段"
                )));
            }
        }
        if !update && o.process_code.is_some() {
            return Err(verr("--process-code 只用于更新模板"));
        }
        let abs = files::safe_input_path(&self.options().cwd, doc)?;
        let meta =
            std::fs::metadata(&abs).map_err(|e| verr(format!("无法读取 --from-document: {e}")))?;
        if !meta.is_file() || meta.len() > TEMPLATE_DOC_MAX_BYTES {
            return Err(verr("--from-document 必须是大小不超过 4 MiB 的普通文件"));
        }
        let text = std::fs::read_to_string(&abs)
            .map_err(|e| verr(format!("无法读取 --from-document: {e}")))?;
        template_document_args(
            text.trim_start_matches('\u{feff}'),
            update,
            o.process_code.as_deref(),
        )
    }

    async fn oa_template_write(&self, o: &OaTemplateWriteOptions, update: bool) -> ApiResult {
        let tool = if update {
            "update_process_template"
        } else {
            "create_process_template"
        };
        let args = self.oa_template_args(o, update);
        let target = args
            .as_ref()
            .ok()
            .map(|a| json!({ "name": a.get("name"), "processCode": a.get("processCode") }));
        let r = self
            .write(
                WriteMeta::new(if update {
                    "oa.template_update"
                } else {
                    "oa.template_create"
                })
                .to(target.unwrap_or(Value::Null)),
                P,
                tool,
                args,
            )
            .await;
        if !r.ok && !update {
            let code = r.error_code.clone().unwrap_or_default();
            if let Some(e) =
                template_create_rejection(&code, r.error.as_deref().unwrap_or_default())
            {
                return after_write_err(r, e);
            }
        }
        common::post_write(r, |d| template_write_receipt(d, tool))
    }

    /// 创建审批模板（dws `oa approval template create`）→ `oa/create_process_template`。写操作。
    ///
    /// `from_document` 与逐项字段互斥；逐项模式 `name`、`schema_content` 必填。名称冲突（810001）/
    /// 数量上限（810002）翻译为带处理建议的错误（error_code 为 template_name_conflict / template_count_limit）。
    /// 成功返回 `{processCode}`。
    pub async fn create_template(&self, o: OaTemplateWriteOptions) -> ApiResult {
        self.oa_template_write(&o, false).await
    }

    /// 更新审批模板（dws `oa approval template update`）→ `oa/update_process_template`。写操作。
    ///
    /// 逐项模式 `process_code`、`name`、`schema_content`、`process_config` 必填；文档模式可额外传 `process_code`
    /// （须与文档一致）。成功返回 `{processCode}`。
    pub async fn update_template(&self, o: OaTemplateWriteOptions) -> ApiResult {
        self.oa_template_write(&o, true).await
    }

    /// 查询审批模板的表单 Schema（dws `oa approval form-schema`）→ `oa/get_process_schema`，原样返回。
    pub async fn get_form_schema(&self, process_code: &str) -> ApiResult {
        match required(process_code, "process-code") {
            Ok(c) => {
                self.read(P, "get_process_schema", json!({ "processCode": c }))
                    .await
            }
            Err(e) => ApiResult::err(&e),
        }
    }

    /// 根据表单值预测审批流程与自选节点（dws `oa approval forecast-process`）→ `oa/forecast_process`，原样返回。
    ///
    /// 高级模式传 `request`（整体作为 `ProcessForecastPopRequest`）；简单模式 `process_code` + `dept_id` +
    /// `form_values` 都必填，表单值转为 `formComponentValues: [[{name, value}]]`。
    pub async fn get_forecast_process(&self, o: OaForecastOptions) -> ApiResult {
        match forecast_args(&o) {
            Ok(a) => self.read(P, "forecast_process", a).await,
            Err(e) => ApiResult::err(&e),
        }
    }

    /// 以管理员身份查询某模板的审批实例（dws `oa approval list-by-admin`）→ `oa/get_process_instances_by_admin`，原样返回。
    ///
    /// 高级模式 `request` 需含 processCode、`yyyy-MM-dd HH:mm:ss` 格式的 startTime（endTime 可选且更晚）、
    /// pageSize 1-20；简单模式 `process_code` + `start` 必填，时间换算为东八区 `yyyy-MM-dd HH:mm:ss`，
    /// cursor 默认 0、limit 默认 20（1-20）。参数包在 `ProcessInstanceListQueryRequest` 里。
    pub async fn list_instances_by_admin(&self, o: OaListByAdminOptions) -> ApiResult {
        match list_by_admin_args(&o) {
            Ok(a) => self.read(P, "get_process_instances_by_admin", a).await,
            Err(e) => ApiResult::err(&e),
        }
    }

    /// 发起审批实例（dws `oa approval create-instance`）→ `oa/start_process_instance`。高风险写操作（会创建真实业务数据）。
    ///
    /// 高级模式传 `request`（整体作为 `ProcessInstanceCreationPopRequest`）；简单模式 `process_code` +
    /// `form_values` 必填，`dept_id` 默认 -1，审批人 / 抄送人可选。补卡卡点已绑定审批单的拒绝翻译为中文提示。
    /// dws 的 `--yes` 确认不移植，用 dry_run 预览。
    pub async fn create_instance(&self, o: OaCreateInstanceOptions) -> ApiResult {
        let args = create_instance_args(&o);
        let mut r = self
            .write(
                WriteMeta::new("oa.create_instance").to(json!({ "processCode": o.process_code })),
                P,
                "start_process_instance",
                args,
            )
            .await;
        if !r.ok
            && r.error.as_deref().is_some_and(|m| {
                m.contains("the supply check point has already been bound to an approval")
            })
        {
            r.error = Some("该卡点已补卡完成或有正在进行中的审批流程，请勿重复提交".into());
        }
        r
    }

    /// 获取审批附件临时下载链接（dws `oa approval attachment download-url`）→ `oa/get_attachment_download_url`。
    /// 返回响应的 `result`（spaceId、agentId、downloadUri、fileId 等）。
    pub async fn get_attachment_download_url(
        &self,
        instance_id: &str,
        file_id: &str,
        with_comment_attachment: Option<bool>,
    ) -> ApiResult {
        const T: &str = "get_attachment_download_url";
        let args = (|| {
            let id = required(instance_id, "instance-id")?;
            let f = required(file_id, "file-id")?;
            let mut a = json!({ "processInstanceId": id, "fileId": f });
            if let Some(w) = with_comment_attachment {
                a["withCommentAttachment"] = json!(w);
            }
            Ok(a)
        })();
        let args = match args {
            Ok(a) => a,
            Err(e) => return ApiResult::err(&e),
        };
        let r = self.read(P, T, args).await;
        if !r.ok {
            return r;
        }
        match attachment_result(r.data.as_ref().unwrap_or(&Value::Null), T) {
            Ok(v) => done(P, T, v),
            Err(e) => fail(P, T, e),
        }
    }

    /// 授权当前用户下载审批钉盘文件（dws `oa approval attachment authorize-download`）→ `oa/auth_download_file`。写操作。
    ///
    /// `file_infos` 为 1-10 项 `[{spaceId: 数字, fileId: 字符串}]`（也可传 JSON 字符串），不允许其他字段。
    /// 返回响应的 `result`（是否授权成功）。
    pub async fn authorize_attachment_download(&self, file_infos: &Value) -> ApiResult {
        const T: &str = "auth_download_file";
        let args = file_infos_arg(file_infos);
        let r = self
            .write(
                WriteMeta::new("oa.attachment_authorize_download"),
                P,
                T,
                args,
            )
            .await;
        common::post_write(r, |d| attachment_result(d, T))
    }

    /// 授权当前用户预览审批附件（dws `oa approval attachment authorize-preview`）→ `oa/auth_preview_attachment`。写操作。
    /// `file_ids` 1-20 项且不能有空项。返回响应的 `result`。
    pub async fn authorize_attachment_preview(
        &self,
        instance_id: &str,
        file_ids: &[String],
        with_comment_attachment: Option<bool>,
    ) -> ApiResult {
        const T: &str = "auth_preview_attachment";
        let ids: Vec<String> = file_ids
            .iter()
            .flat_map(|s| s.split(','))
            .map(str::to_string)
            .collect();
        let args = (|| {
            let id = required(instance_id, "instance-id")?;
            if ids.is_empty() {
                return Err(verr("--file-ids 不能为空"));
            }
            if ids.len() > 20 {
                return Err(verr("--file-ids 最多包含 20 个附件 ID"));
            }
            if let Some(i) = ids.iter().position(|s| s.trim().is_empty()) {
                return Err(verr(format!("--file-ids 第 {} 项不能为空", i + 1)));
            }
            let mut a = json!({ "processInstanceId": id, "fileIdList": ids });
            if let Some(w) = with_comment_attachment {
                a["withCommentAttachment"] = json!(w);
            }
            Ok(a)
        })();
        let r = self
            .write(
                WriteMeta::new("oa.attachment_authorize_preview")
                    .to(json!({ "processInstanceId": instance_id })),
                P,
                T,
                args,
            )
            .await;
        common::post_write(r, |d| attachment_result(d, T))
    }

    /// 上传本地文件为审批附件（dws `oa approval attachment upload`）：`oa/init_attachment_upload_info` →
    /// HTTP PUT → `oa/commit_attachment_upload_info`。写操作。
    ///
    /// 文件必须在工作目录内；`file_name` 默认取文件名，`md5` 不传自动计算。dry_run 时只做本地校验，
    /// 返回 `{dry_run, executed: false, preview_kind: "plan", steps[...]}`。成功返回 commit 的 `result`
    /// （spaceId、fileName、fileSize、fileId 等，spaceId 归一为整数），可用于组装 DDAttachment 控件值。
    pub async fn upload_attachment(&self, o: OaAttachmentUploadOptions) -> ApiResult {
        const INIT: &str = "init_attachment_upload_info";
        const COMMIT: &str = "commit_attachment_upload_info";
        let local = (|| {
            let path = required(&o.file, "file")?;
            let abs = files::safe_input_path(&self.options().cwd, &path)?;
            let meta = files::local_file_meta(&abs)?;
            let name = opt_trim(&o.file_name).unwrap_or_else(|| meta.name.clone());
            let md5 = opt_trim(&o.md5).unwrap_or_else(|| meta.md5.clone());
            Ok::<_, DtError>((path, meta, name, md5))
        })();
        let (path, meta, name, md5) = match local {
            Ok(v) => v,
            Err(e) => return fail(P, INIT, e),
        };
        let init_args = json!({ "fileName": name, "fileSize": meta.size, "md5": md5 });
        if self.options().dry_run {
            return ApiResult {
                ok: true,
                dry_run: true,
                tool: Some(format!("{P}/{INIT}")),
                arguments: Some(init_args.clone()),
                data: Some(json!({
                    "dry_run": true, "executed": false, "preview_kind": "plan",
                    "operation": "attachment_upload", "source": "oa",
                    "file": path, "file_name": name, "file_size": meta.size, "md5": md5,
                    "steps": [
                        { "tool": format!("{P}/{INIT}"), "args": init_args, "status": "planned" },
                        { "tool": "HTTP PUT", "args": { "file": path, "fileSize": meta.size }, "status": "planned" },
                        { "tool": format!("{P}/{COMMIT}"), "args": { "fileName": name, "fileSize": meta.size },
                          "requires": ["uploadKey from oa/init_attachment_upload_info"], "status": "planned" },
                    ],
                })),
                ..Default::default()
            };
        }
        let init = self.read(P, INIT, init_args).await;
        if !init.ok {
            return init;
        }
        let info = match oa_upload_info(init.data.as_ref().unwrap_or(&Value::Null)) {
            Ok(i) => i,
            Err(e) => return fail(P, INIT, e),
        };
        let mut put_meta = meta.clone();
        put_meta.name = name.clone();
        if let Err(e) = files::put_file(&info, &put_meta, UPLOAD_TIMEOUT).await {
            return fail(P, INIT, e);
        }
        let r = self
            .write(
                WriteMeta::new("oa.attachment_upload").to(json!({ "file": path, "fileName": name })),
                P,
                COMMIT,
                Ok(json!({ "fileName": name, "uploadKey": info.upload_key, "fileSize": meta.size })),
            )
            .await;
        common::post_write(r, commit_result)
    }

    /// 上传本地图片供审批图片控件（DDPhotoField）使用（dws `oa approval image upload`）→
    /// `dingtalk-file/upload_media`（bizType `approval_image`）。写操作。
    ///
    /// 支持 jpg/jpeg/png/gif/webp/bmp，>2 MiB 自动压缩（静图转 jpg），>10 MiB 拒绝。
    /// 返回 `{mediaIdV2, mediaIdV1?, bizType, imageType, size, compressed, file}`；dry_run 返回上传计划（不含图片正文）。
    pub async fn upload_image(&self, file: &str) -> ApiResult {
        const PRODUCT: &str = "dingtalk-file";
        const T: &str = "upload_media";
        const BIZ: &str = "approval_image";
        let img = match required(file, "file")
            .and_then(|f| files::safe_input_path(&self.options().cwd, &f))
        {
            Ok(abs) => files::prepare_image_async(abs).await,
            Err(e) => Err(e),
        };
        let img = match img {
            Ok(i) => i,
            Err(e) => return fail(PRODUCT, T, e),
        };
        let size = {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD
                .decode(&img.base64)
                .map(|b| b.len())
                .unwrap_or_default()
        };
        if self.options().dry_run {
            let plan_args = json!({ "bizType": BIZ, "imageType": img.image_type, "size": size });
            return ApiResult {
                ok: true,
                dry_run: true,
                tool: Some(format!("{PRODUCT}/{T}")),
                arguments: Some(plan_args.clone()),
                data: Some(json!({
                    "dry_run": true, "executed": false, "preview_kind": "plan",
                    "operation": "image_upload", "source": "oa", "file": file.trim(),
                    "image_type": img.image_type, "size": size, "compressed": img.compressed,
                    "steps": [{ "tool": format!("{PRODUCT}/{T}"), "args": plan_args, "status": "planned" }],
                })),
                ..Default::default()
            };
        }
        let r = self
            .write(
                WriteMeta::new("oa.image_upload").to(json!({ "file": file.trim() })),
                PRODUCT,
                T,
                Ok(json!({ "content": img.base64, "imageType": img.image_type, "bizType": BIZ })),
            )
            .await;
        let mut r = common::post_write(r, |d| {
            let mut v = image_result(d)?;
            v["bizType"] = json!(BIZ);
            v["imageType"] = json!(img.image_type);
            v["size"] = json!(size);
            v["compressed"] = json!(img.compressed);
            v["file"] = json!(file.trim());
            Ok(v)
        });
        // 参数里的 base64 图片正文太大，不放进结果
        if let Some(a) = r.arguments.as_mut().and_then(Value::as_object_mut) {
            a.insert("content".into(), json!(format!("<{size} bytes base64>")));
        }
        r
    }
}

fn file_infos_arg(v: &Value) -> DtResult<Value> {
    file_infos(v).map(|infos| json!({ "fileInfos": infos }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flex_time() {
        assert_eq!(
            parse_flex_millis("t", "1700000000000").unwrap(),
            1_700_000_000_000
        );
        assert_eq!(
            parse_flex_millis("t", "1700000000").unwrap(),
            1_700_000_000_000
        );
        let a = parse_flex_millis("t", "2026-03-10").unwrap();
        let b = parse_flex_millis("t", "2026-03-10T00:00:00+08:00").unwrap();
        assert_eq!(a, b);
        assert!(parse_flex_millis("t", "nope").is_err());
        assert!(parse_flex_millis("t", " ").is_err());
    }

    #[test]
    fn list_args_rules() {
        let o = OaApprovalListOptions {
            start: Some("1785513600000".into()),
            end: Some("1788191999000".into()),
            ..Default::default()
        };
        let k = ListKind {
            create_before: true,
            legacy_range: true,
            ..Default::default()
        };
        let (a, page) = list_args(&o, k).unwrap();
        assert_eq!(page, 1);
        assert_eq!(a["createTimeFrom"], "2026-08-01");
        assert_eq!(a["createTimeTo"], "2026-08-31");
        let bad = OaApprovalListOptions {
            create_time_from: Some("2026-09-01".into()),
            create_time_to: Some("2026-08-01".into()),
            ..Default::default()
        };
        assert!(list_args(&bad, ListKind::default()).is_err());
        let unsupported = OaApprovalListOptions {
            unread_only: Some(true),
            ..Default::default()
        };
        assert!(list_args(&unsupported, ListKind::default()).is_err());
    }

    #[test]
    fn has_more_rules() {
        let r = json!({"values": []}).as_object().cloned().unwrap();
        assert!(!has_more_page(&r, "get_todo_tasks", 1).unwrap().has_more);
        assert!(has_more_page(&r, "get_noticed_instances", 1).is_err());
        let r = json!({"hasMore": true}).as_object().cloned().unwrap();
        assert_eq!(has_more_page(&r, "get_done_tasks", 2).unwrap().next, "3");
        let r = json!({"hasMore": true, "nextCursor": 5})
            .as_object()
            .cloned()
            .unwrap();
        assert!(cursor_page(&r, 5).is_err());
        assert_eq!(cursor_page(&r, 0).unwrap().next, "5");
    }

    #[test]
    fn template_document() {
        let doc = r#"{"name":" 出差 ","schemaContent":{"items":[{"componentName":"TextField","props":{"id":"a"}}]}}"#;
        let a = template_document_args(doc, false, None).unwrap();
        assert_eq!(a["name"], "出差");
        assert!(a["schemaContent"].is_string());
        assert!(template_document_args(r#"{"name":"a","name":"b"}"#, false, None).is_err());
        assert!(template_document_args("[1]", false, None).is_err());
        let dup = r#"{"name":"x","schemaContent":{"items":[{"componentName":"A","props":{"id":"a"}},{"componentName":"B","props":{"id":"a"}}]}}"#;
        assert!(template_document_args(dup, false, None).is_err());
    }
}
