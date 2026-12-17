//! dws `contact` 产品（通讯录 / 角色 / 部门 / 好友 / 花名册 / 企业与企业账号管理）的原生移植。
//!
//! 移植自 dws `internal/shortcut/contact/{contact,friend,common}.go`（`contact +xxx` 快捷命令，带严格响应校验与投影）
//! 和 `internal/helpers/contact.go`（`contact user|dept|label|org|account|exclusive-account|ext-field ...` 原子命令，
//! 原样返回 MCP 响应）。每个方法注释第一行标了对应的 dws 命令。
//!
//! 原子命令里与快捷命令调用同一工具、只是不做投影的几个（`user search`、`user search-mobile`、
//! `relation list-my-followings`、`label list`、`label list-members`、`dept list-children`、`dept list-members`、
//! `user profile fields`、`user profile get`）由对应的快捷命令方法覆盖，见各方法注释。
//!
//! 读操作走 [`DingTalkBot::read`]；写操作走 [`DingTalkBot::write`]（受 dry_run 控制、写日志）。
use std::collections::HashSet;

use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::{DtError, DtResult};
use crate::guards::StrList;

type Obj = Map<String, Value>;

const P: &str = "contact";
const HRM: &str = "hrmregister";

/* ------------------------------------------------------------------ */
/* 选项                                                                */
/* ------------------------------------------------------------------ */

/// 花名册查询（`contact +get-roster`）。
#[derive(Debug, Clone, Default)]
pub struct RosterOptions {
    /// 查询员工 ID（可选；显式传入时原样透传为 `staffId`）
    pub staff_id: Option<String>,
    /// 字段编码集合（可选，来自 `contact_list_roster_fields`），透传为 `fieldCodeList`
    pub fields: Option<Vec<String>>,
}

/// 好友 / 好友申请分页（`contact +friend-list` / `+friend-request-list`）。
#[derive(Debug, Clone, Default)]
pub struct FriendPageOptions {
    /// 分页游标，>= 0；首页不传（默认 0），翻页传上一页返回的 `cursor`
    pub cursor: Option<i64>,
    /// 每页数量 1-100，默认 20
    pub size: Option<i64>,
}

/// 离职员工查询（`contact user dismission search`）。
#[derive(Debug, Clone, Default)]
pub struct DismissionSearchOptions {
    /// 员工姓名，模糊搜索
    pub name: Option<String>,
    /// 离职日期范围开始 `YYYY-MM-DD` 或 `YYYY-MM-DD HH:mm:ss`（东八区），须与 `end` 同时给出
    pub start: Option<String>,
    /// 离职日期范围结束；只给日期时取当天 23:59:59
    pub end: Option<String>,
    /// 部门 ID 列表
    pub depts: Vec<i64>,
    /// 是否隐藏退休（不传不发送，服务端默认）
    pub hide_retirement: Option<bool>,
    /// 是否隐藏合作伙伴（不传不发送）
    pub hide_partner: Option<bool>,
    /// 页码，从 1 开始（默认 1）
    pub page: Option<i64>,
    /// 页大小，200 以内（默认 20）
    pub limit: Option<i64>,
}

/// 创建部门（`contact dept create`）。
#[derive(Debug, Clone, Default)]
pub struct DeptCreateOptions {
    /// 部门名称（必填）
    pub name: String,
    /// 是否创建部门群（必填，必须显式给 true / false）
    pub create_dept_group: Option<bool>,
    /// 父部门 ID，不传默认根部门
    pub parent: Option<i64>,
}

/// 修改员工信息（`contact user update`）。至少给一个修改项。
#[derive(Debug, Clone, Default)]
pub struct UserUpdateOptions {
    /// 员工 userId（必填）
    pub user_id: String,
    /// 企业内姓名
    pub org_user_name: Option<String>,
    /// 所属部门列表，如 `[{"deptId":1}]`
    pub depts: Option<Vec<Value>>,
    /// 直属主管 userId
    pub master_user_id: Option<String>,
}

/// 更新企业账号用户信息（`contact account update`）。至少给一个修改项。
#[derive(Debug, Clone, Default)]
pub struct AccountUpdateOptions {
    /// 企业账号 userId（必填）
    pub user_id: String,
    /// 企业内员工姓名
    pub org_user_name: Option<String>,
    /// 部门列表，如 `[{"deptId":1}]`
    pub depts: Option<Vec<Value>>,
    /// 直属主管 userId
    pub master_user_id: Option<String>,
    /// 账号自身昵称
    pub nick: Option<String>,
    /// 头像在钉盘的 fileId
    pub avatar_file_id: Option<String>,
}

/// 创建企业专属账号（`contact account create`）。
#[derive(Debug, Clone, Default)]
pub struct AccountCreateOptions {
    /// 员工在企业内的名称（必填）
    pub org_user_name: String,
    /// 登录号（必填），请勿包含手机号
    pub login_id: String,
    /// 员工手机号
    pub org_user_mobile: Option<String>,
    /// 邮箱
    pub email: Option<String>,
    /// 要加入的部门 ID 列表（`Some` 时发送 `deptIds`）
    pub dept_ids: Option<Vec<i64>>,
    /// 是否通过短信 / 邮件发送登录邀请（`Some` 时发送）
    pub send_pwd_via_sms: Option<bool>,
}

/// 加入企业申请开关（`contact org invite-switch`）。子开关不传表示保持不变。
#[derive(Debug, Clone, Default)]
pub struct OrgInviteSwitchOptions {
    /// 总开关：是否允许用户申请加入企业（必填）
    pub open: bool,
    /// 搜索团队名称申请
    pub search_invite: Option<bool>,
    /// 填写团队号申请
    pub apply_code_invite: Option<bool>,
    /// 链接和二维码申请
    pub link_invite: Option<bool>,
}

/// 企业邀请 / 申请记录分页（`contact org invite-list` / `apply-list`）。
#[derive(Debug, Clone, Default)]
pub struct OrgListOptions {
    /// 状态筛选，默认 1。invite-list：1 未处理 / 2 已同意 / 3 已忽略；
    /// apply-list：0 全部 / 1 未处理 / 2 已通过 / 3 已拒绝 / 4 已屏蔽
    pub status: Option<i64>,
    /// 每页 1-100，默认 20
    pub size: Option<i64>,
    /// 翻页游标（上一页的 `nextCursor`）
    pub cursor: Option<i64>,
}

/* ------------------------------------------------------------------ */
/* 响应校验（dws responsecheck + contact/common.go）                    */
/* ------------------------------------------------------------------ */

fn verr(reason: &str, msg: impl Into<String>) -> DtError {
    DtError::api(msg.into()).with_code(reason)
}

fn bad(op: &str, reason: &str, msg: &str) -> ApiResult {
    ApiResult {
        ok: false,
        error: Some(msg.to_string()),
        error_code: Some(reason.to_string()),
        tool: Some(op.to_string()),
        ..Default::default()
    }
}

fn done(op: &str, r: DtResult<Value>) -> ApiResult {
    match r {
        Ok(v) => ApiResult {
            ok: true,
            data: Some(v),
            tool: Some(op.to_string()),
            ..Default::default()
        },
        Err(e) => ApiResult {
            tool: Some(op.to_string()),
            ..ApiResult::err(&e)
        },
    }
}

fn type_name(v: Option<&Value>) -> &'static str {
    match v {
        None | Some(Value::Null) => "<nil>",
        Some(Value::Bool(_)) => "bool",
        Some(Value::Number(_)) => "float64",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "[]interface {}",
        Some(Value::Object(_)) => "map[string]interface {}",
    }
}

use crate::products::common::first_str;

/// dws `responsecheck.RequireSuccess`。
fn require_success(data: &Value) -> DtResult<&Obj> {
    let obj = match data {
        Value::Object(m) if !m.is_empty() => m,
        _ => {
            return Err(verr(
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
        None => Err(verr(
            "missing_success",
            "响应缺少 success 业务状态，无法证明调用成功",
        )),
        Some(Value::Bool(true)) => Ok(env),
        Some(Value::Bool(false)) => {
            let m = first_str(env, &["errorMessage", "errorMsg", "message", "error"]);
            Err(verr(
                "remote_failure",
                if m.is_empty() {
                    "服务明确返回 success=false".to_string()
                } else {
                    m
                },
            ))
        }
        Some(_) => Err(verr("malformed_success", "响应 success 字段不是布尔值")),
    }
}

fn failure_value(v: &Value) -> bool {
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

/// dws `contactEnvelope`：success=true 且不带冲突的失败字段。
fn envelope(data: &Value) -> DtResult<&Obj> {
    let env = require_success(data)?;
    for k in ["errorCode", "errorMsg", "errorMessage", "error"] {
        if env.get(k).map(failure_value).unwrap_or(false) {
            return Err(verr(
                "conflicting_failure_evidence",
                format!("success=true 响应同时携带失败字段 {k}"),
            ));
        }
    }
    Ok(env)
}

fn lookup<'a>(o: &'a Obj, path: &str) -> Option<&'a Value> {
    let mut segs = path.split('.');
    let mut cur = o.get(segs.next()?)?;
    for s in segs {
        cur = cur.as_object()?.get(s)?;
    }
    Some(cur)
}

/// dws `responsecheck.RequireObjectCollection`（在已校验的信封上）。
fn object_collection<'a>(env: &'a Obj, paths: &[&str]) -> DtResult<Vec<&'a Obj>> {
    for path in paths {
        let Some(v) = lookup(env, path) else { continue };
        let Value::Array(a) = v else {
            return Err(verr(
                "malformed_collection",
                format!("响应 {path} 应为数组，实际为 {}", type_name(Some(v))),
            ));
        };
        let mut out = Vec::with_capacity(a.len());
        for (i, it) in a.iter().enumerate() {
            match it {
                Value::Object(m) if !m.is_empty() => out.push(m),
                _ => {
                    return Err(verr(
                        "malformed_item",
                        format!("响应 {path}[{i}] 不是非空对象"),
                    ))
                }
            }
        }
        return Ok(out);
    }
    Err(verr(
        "missing_collection",
        "成功响应缺少已审核的结果数组；不能把未知响应结构当作空结果",
    ))
}

/// dws `contactString`：字符串字段去空白，非字符串视为空。
fn cstr(o: &Obj, k: &str) -> String {
    o.get(k)
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// dws `contactOptionalString`：(值, 是否出现, 是否合法)。
fn opt_str(o: &Obj, k: &str) -> (String, bool, bool) {
    match o.get(k) {
        None => (String::new(), false, true),
        Some(Value::Null) => (String::new(), true, true),
        Some(Value::String(s)) => (s.trim().to_string(), true, true),
        Some(_) => (String::new(), true, false),
    }
}

/// dws `contactInt64`：整数、整值浮点或数字字符串。
fn cint(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_i64().or_else(|| {
            let f = n.as_f64()?;
            (f.fract() == 0.0 && f.abs() < 9.2e18).then_some(f as i64)
        }),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn project_users(items: &[&Obj]) -> DtResult<Vec<Value>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (i, it) in items.iter().enumerate() {
        let uid = cstr(it, "userId");
        let oid = cstr(it, "openDingTalkId");
        if uid.is_empty() && oid.is_empty() {
            return Err(verr(
                "missing_stable_identity",
                format!("用户结果第 {i} 项缺少 userId/openDingTalkId"),
            ));
        }
        let identity = if uid.is_empty() { oid } else { uid };
        if !seen.insert(identity) {
            return Err(verr(
                "duplicate_stable_identity",
                format!("用户结果第 {i} 项重复稳定身份"),
            ));
        }
        let mut row = Map::new();
        for k in ["name", "userId", "flowerName", "openDingTalkId", "title"] {
            let (v, present, valid) = opt_str(it, k);
            if !valid {
                return Err(verr(
                    "malformed_item",
                    format!("用户结果第 {i} 项的 {k} 必须是字符串"),
                ));
            }
            if present && !v.is_empty() {
                row.insert(k.into(), json!(v));
            }
        }
        out.push(Value::Object(row));
    }
    Ok(out)
}

fn strict_user_search(data: &Value) -> DtResult<Value> {
    let env = envelope(data)?;
    let items = object_collection(env, &["result"])?;
    let users = project_users(&items)?;
    Ok(json!({ "count": users.len(), "users": users }))
}

fn strict_mobile_lookup(data: &Value) -> DtResult<Value> {
    let env = envelope(data)?;
    let Some(raw) = env.get("result") else {
        return Ok(json!({ "count": 0, "users": [] }));
    };
    let result = match raw {
        Value::Object(m) if !m.is_empty() => m,
        _ => {
            return Err(verr(
                "malformed_result",
                "手机号精确查询 result 必须是非空对象",
            ))
        }
    };
    let uid = cstr(result, "userId");
    if uid.is_empty() {
        return Err(verr(
            "missing_stable_identity",
            "手机号精确查询结果缺少非空 userId",
        ));
    }
    let mut row = Map::new();
    row.insert("userId".into(), json!(uid));
    let (name, present, valid) = opt_str(result, "orgUserName");
    if !valid {
        return Err(verr(
            "malformed_optional_field",
            "手机号精确查询 orgUserName 必须是字符串",
        ));
    }
    if present && !name.is_empty() {
        row.insert("name".into(), json!(name));
    }
    Ok(json!({ "count": 1, "users": [Value::Object(row)] }))
}

/// dws `normalizeContactMobile`：保留数字，允许开头 `+` 与空格 / 连字符 / 括号，去掉 `00` 国际前缀，至少 6 位。
fn normalize_mobile(v: &str) -> Option<String> {
    let t = v.trim();
    if t.is_empty() {
        return None;
    }
    let mut d = String::new();
    for (i, c) in t.char_indices() {
        match c {
            '0'..='9' => d.push(c),
            '+' if i == 0 => {}
            ' ' | '-' | '(' | ')' => {}
            _ => return None,
        }
    }
    let d = d.strip_prefix("00").map(str::to_string).unwrap_or(d);
    (d.len() >= 6).then_some(d)
}

fn strict_followings(data: &Value, expected: &str) -> DtResult<Value> {
    let env = envelope(data)?;
    let Some(Value::Object(result)) = env.get("result") else {
        return Err(verr(
            "malformed_result",
            format!(
                "响应 result 应为对象，实际为 {}",
                type_name(env.get("result"))
            ),
        ));
    };
    let Some(raw) = result.get("models") else {
        return Err(verr(
            "missing_collection",
            "响应缺少显式 result.models 集合",
        ));
    };
    let Value::Array(items) = raw else {
        return Err(verr(
            "malformed_collection",
            format!(
                "响应 result.models 应为数组，实际为 {}",
                type_name(Some(raw))
            ),
        ));
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (i, it) in items.iter().enumerate() {
        let Value::Object(item) = it else {
            return Err(verr(
                "malformed_item",
                format!(
                    "响应 result.models[{i}] 应为对象，实际为 {}",
                    type_name(Some(it))
                ),
            ));
        };
        let mut oid = cstr(item, "openDingTalkId");
        if oid.is_empty() {
            oid = cstr(item, "openDingtalkId");
        }
        if oid.is_empty() {
            return Err(verr(
                "missing_stable_identity",
                format!("响应 result.models[{i}] 缺少 openDingTalkId"),
            ));
        }
        if !seen.insert(oid.clone()) {
            return Err(verr(
                "duplicate_stable_identity",
                format!("响应包含重复 openDingTalkId（索引 {i}）"),
            ));
        }
        if expected.is_empty() || oid == expected {
            out.push(json!({ "openDingTalkId": oid }));
        }
    }
    Ok(json!({ "count": out.len(), "followings": out }))
}

fn strict_roles(data: &Value) -> DtResult<Value> {
    let env = envelope(data)?;
    let Some(raw) = env.get("result") else {
        return Err(verr(
            "missing_collection",
            "响应缺少显式 result 角色分组集合",
        ));
    };
    let Value::Array(groups) = raw else {
        return Err(verr(
            "malformed_collection",
            format!("响应 result 应为数组，实际为 {}", type_name(Some(raw))),
        ));
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (gi, g) in groups.iter().enumerate() {
        let Value::Object(group) = g else {
            return Err(verr(
                "malformed_group",
                format!("响应 result[{gi}] 应为对象，实际为 {}", type_name(Some(g))),
            ));
        };
        if cstr(group, "groupName").is_empty() {
            return Err(verr(
                "malformed_group",
                format!("响应 result[{gi}] 缺少 groupName"),
            ));
        }
        let Some(rl) = group.get("labels") else {
            return Err(verr(
                "missing_collection",
                format!("响应 result[{gi}] 缺少 labels 集合"),
            ));
        };
        let Value::Array(labels) = rl else {
            return Err(verr(
                "malformed_collection",
                format!(
                    "响应 result[{gi}].labels 应为数组，实际为 {}",
                    type_name(Some(rl))
                ),
            ));
        };
        for (li, l) in labels.iter().enumerate() {
            let Value::Object(label) = l else {
                return Err(verr(
                    "malformed_item",
                    format!(
                        "响应 result[{gi}].labels[{li}] 应为对象，实际为 {}",
                        type_name(Some(l))
                    ),
                ));
            };
            let raw_id = label.get("labelId");
            let raw_name = label.get("name");
            // 旧 get_org_labels 可能在有效分组里带一个 null 占位行，原样保留（dws 同样处理）。
            if raw_id == Some(&Value::Null) && raw_name == Some(&Value::Null) {
                out.push(json!({ "labelId": null, "labelName": null }));
                continue;
            }
            let name = raw_name
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let id = cint(raw_id).filter(|i| *i > 0);
            let (Some(id), false) = (id, name.is_empty()) else {
                return Err(verr(
                    "malformed_item",
                    format!("响应 result[{gi}].labels[{li}] 缺少有效 labelId/name"),
                ));
            };
            if !seen.insert(id) {
                return Err(verr(
                    "duplicate_stable_identity",
                    format!("响应包含重复 labelId（分组 {gi}，索引 {li}）"),
                ));
            }
            out.push(json!({ "labelId": id, "labelName": name }));
        }
    }
    Ok(json!({ "count": out.len(), "roles": out }))
}

fn strict_members(data: &Value, path: &str) -> DtResult<Value> {
    let env = envelope(data)?;
    let items = object_collection(env, &[path])?;
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (i, it) in items.iter().enumerate() {
        let user = match it.get("userInfo") {
            Some(Value::Object(u)) if !u.is_empty() => u,
            _ => {
                return Err(verr(
                    "malformed_item",
                    format!("{path}[{i}].userInfo 应为非空对象"),
                ))
            }
        };
        let id = cstr(user, "userId");
        if id.is_empty() {
            return Err(verr(
                "missing_stable_identity",
                format!("{path}[{i}] 缺少 userId"),
            ));
        }
        if !seen.insert(id.clone()) {
            return Err(verr(
                "duplicate_stable_identity",
                format!("{path}[{i}] 重复 userId"),
            ));
        }
        let mut row = Map::new();
        row.insert("userId".into(), json!(id));
        let (name, _, valid) = opt_str(user, "name");
        if !valid {
            return Err(verr(
                "malformed_item",
                format!("{path}[{i}].userInfo.name 必须是字符串"),
            ));
        }
        if !name.is_empty() {
            row.insert("name".into(), json!(name));
        }
        out.push(Value::Object(row));
    }
    Ok(json!({ "count": out.len(), "members": out }))
}

fn strict_sub_depts(data: &Value) -> DtResult<Value> {
    let env = envelope(data)?;
    let items = object_collection(env, &["result"])?;
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (i, it) in items.iter().enumerate() {
        let Some(id) = cint(it.get("deptId")).filter(|i| *i > 0) else {
            return Err(verr(
                "missing_stable_identity",
                format!("部门结果第 {i} 项缺少有效 deptId"),
            ));
        };
        if !seen.insert(id) {
            return Err(verr(
                "duplicate_stable_identity",
                format!("部门结果第 {i} 项重复 deptId"),
            ));
        }
        let mut row = Map::new();
        row.insert("deptId".into(), json!(id));
        let (name, _, valid) = opt_str(it, "deptName");
        if !valid {
            return Err(verr(
                "malformed_item",
                format!("部门结果第 {i} 项的 deptName 必须是字符串"),
            ));
        }
        if !name.is_empty() {
            row.insert("deptName".into(), json!(name));
        }
        out.push(Value::Object(row));
    }
    Ok(json!({ "count": out.len(), "depts": out }))
}

/// dws `friendListPagination`：统一 `meta.pagination`；hasMore=true 时必须有可续页的 cursor。
fn friend_pagination(has_more: bool, cursor: i64) -> DtResult<Value> {
    let token = if has_more && cursor > 0 {
        cursor.to_string()
    } else {
        String::new()
    };
    if has_more && token.is_empty() {
        return Err(verr(
            "invalid_pagination",
            "output: pagination endpoint_exhausted=false requires next_token (§3: resumable state must carry the resume handle)",
        ));
    }
    Ok(pagination_meta(!has_more, &token))
}

fn pagination_meta(exhausted: bool, token: &str) -> Value {
    let mut p = Map::new();
    p.insert("endpoint_exhausted".into(), json!(exhausted));
    if !token.is_empty() {
        p.insert("next_token".into(), json!(token));
    }
    json!({ "pagination": p })
}

/// dws `strictFriendList` / `strictFriendRequestList`。
fn strict_friends(data: &Value, requests: bool) -> DtResult<Value> {
    let env = envelope(data)?;
    let Some(Value::Object(result)) = env.get("result") else {
        return Err(verr("malformed_result", "响应 result 应为对象"));
    };
    let cursor = cint(result.get("cursor")).unwrap_or(0);
    let Some(Value::Bool(has_more)) = result.get("hasMore") else {
        return Err(verr(
            "malformed_pagination",
            "响应 result.hasMore 缺失或不是布尔值",
        ));
    };
    let has_more = *has_more;
    let pending = cint(result.get("pendingCount")).unwrap_or(0);
    let mut out = Vec::new();
    if let Some(raw) = result.get("friendList") {
        let Value::Array(items) = raw else {
            return Err(verr(
                "malformed_collection",
                format!(
                    "响应 result.friendList 应为数组，实际为 {}",
                    type_name(Some(raw))
                ),
            ));
        };
        let mut seen = HashSet::new();
        for (i, it) in items.iter().enumerate() {
            let Value::Object(item) = it else {
                return Err(verr(
                    "malformed_item",
                    format!(
                        "响应 result.friendList[{i}] 应为对象，实际为 {}",
                        type_name(Some(it))
                    ),
                ));
            };
            let oid = cstr(item, "openDingTalkId");
            if oid.is_empty() {
                return Err(verr(
                    "missing_stable_identity",
                    format!("响应 result.friendList[{i}] 缺少 openDingTalkId"),
                ));
            }
            if !seen.insert(oid.clone()) {
                return Err(verr(
                    "duplicate_stable_identity",
                    format!("响应包含重复 openDingTalkId（索引 {i}）"),
                ));
            }
            let mut row = Map::new();
            row.insert("openDingTalkId".into(), json!(oid));
            if let Some(Value::Object(profile)) = item.get("userProfileModel") {
                let (v, _, valid) = opt_str(profile, "nick");
                if valid && !v.is_empty() {
                    row.insert("nick".into(), json!(v));
                }
            }
            let str_keys: &[&str] = if requests {
                &["remark"]
            } else {
                &["alias", "remark"]
            };
            let int_keys: &[&str] = if requests {
                &["status", "modifyAt"]
            } else {
                &["status", "gmtCreate"]
            };
            for k in str_keys {
                let (v, _, valid) = opt_str(item, k);
                if valid && !v.is_empty() {
                    row.insert((*k).into(), json!(v));
                }
            }
            for k in int_keys {
                if let Some(v) = cint(item.get(*k)) {
                    row.insert((*k).into(), json!(v));
                }
            }
            if requests {
                if let Some(Value::Bool(b)) = item.get("isRead") {
                    row.insert("isRead".into(), json!(b));
                }
            }
            out.push(Value::Object(row));
        }
    }
    let meta = friend_pagination(has_more, cursor)?;
    let mut p = Map::new();
    p.insert("count".into(), json!(out.len()));
    if requests {
        p.insert("pendingCount".into(), json!(pending));
    }
    p.insert("cursor".into(), json!(cursor));
    p.insert("hasMore".into(), json!(has_more));
    p.insert(
        (if requests { "requests" } else { "friends" }).into(),
        Value::Array(out),
    );
    p.insert("meta".into(), meta);
    Ok(Value::Object(p))
}

/// dws `contactOrgListResult`：剥离 `result.hasMore/nextCursor`，投影成 `meta.pagination`。
fn org_list_result(data: Value) -> DtResult<(Value, bool)> {
    let Value::Object(mut body) = data else {
        return Err(verr("mcp_tool_error", "服务端返回非 JSON 文本或 null"));
    };
    let result = match body.get("result") {
        None => None,
        Some(Value::Object(m)) => Some(m.clone()),
        Some(other) => {
            return Err(verr(
                "mcp_tool_error",
                format!(
                    "服务端返回的 result 必须是对象，实际为 {}",
                    type_name(Some(other))
                ),
            ))
        }
    };
    let meta = match org_pagination(result.as_ref()) {
        Ok(m) => m,
        Err(msg) => {
            // dws 返回失败信封（pagination_inconsistent）而不是成功数据。
            return Ok((
                json!({ "error": { "type": "api", "subtype": "pagination_inconsistent", "message": msg,
                    "hint": "保留原始响应并停止翻页；不要把当前页当作完整结果。" }, "raw": Value::Object(body) }),
                false,
            ));
        }
    };
    let stripped = result.map(|r| {
        Value::Object(
            r.into_iter()
                .filter(|(k, _)| k != "hasMore" && k != "nextCursor")
                .collect(),
        )
    });
    body.insert("result".into(), stripped.unwrap_or(Value::Null));
    if let Some(m) = meta {
        body.insert("meta".into(), m);
    }
    Ok((Value::Object(body), true))
}

fn org_pagination(result: Option<&Obj>) -> Result<Option<Value>, String> {
    let Some(result) = result else {
        return Ok(None);
    };
    let raw_has = result.get("hasMore");
    let has_more = match raw_has {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("pagination hasMore must be a JSON boolean".into()),
    };
    if raw_has.is_some() && !has_more {
        return Ok(Some(pagination_meta(true, "")));
    }
    let raw_cursor = result.get("nextCursor");
    let cursor = match raw_cursor {
        None => String::new(),
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => match n.as_i64() {
            Some(i) => i.to_string(),
            None => {
                return Err(format!(
                    "pagination nextCursor must be an integer, got {n:?}"
                ))
            }
        },
        Some(other) => {
            return Err(format!(
                "pagination nextCursor must be a JSON string or integer, got {}",
                type_name(Some(other))
            ))
        }
    };
    if raw_has.is_none() && raw_cursor.is_none() {
        return Ok(None);
    }
    if has_more && cursor.is_empty() {
        return Err("pagination hasMore=true is missing nextCursor".into());
    }
    if cursor.is_empty() {
        // 只有空 nextCursor、没有 hasMore：dws 忽略 NewPagination 的错误，不输出分页元数据
        return Ok(None);
    }
    Ok(Some(pagination_meta(false, &cursor)))
}

/* ------------------------------------------------------------------ */
/* 参数工具                                                            */
/* ------------------------------------------------------------------ */

/// dws `parseCSVValues`：逐项按逗号拆分、去空白与引号、去掉空项。
fn csv(v: impl StrList) -> Vec<String> {
    v.into_vec()
        .iter()
        .flat_map(|s| s.split(',').map(str::to_string).collect::<Vec<_>>())
        .map(|s| s.trim().trim_matches(|c| c == '"' || c == '\'').to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn need(v: &str, msg: &str) -> DtResult<String> {
    let t = v.trim();
    if t.is_empty() {
        Err(DtError::validation(msg))
    } else {
        Ok(t.to_string())
    }
}

fn some_trimmed(v: &Option<String>) -> Option<String> {
    v.as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn depts_json(v: &Option<Vec<Value>>) -> DtResult<Option<Value>> {
    match v {
        None => Ok(None),
        Some(d) if d.iter().all(Value::is_object) => Ok(Some(Value::Array(d.clone()))),
        Some(_) => Err(DtError::validation(
            "depts 必须是对象数组，正确格式: [{\"deptId\":1}]",
        )),
    }
}

/// dws `parseDateToTimestamp`：`YYYY-MM-DD HH:mm:ss` 或 `YYYY-MM-DD`（东八区）；只给日期的 end 取 23:59:59。
fn date_ms(s: &str, param: &str) -> DtResult<i64> {
    use chrono::{NaiveDate, NaiveDateTime, TimeZone};
    let tz = chrono::FixedOffset::east_opt(8 * 3600).unwrap();
    let s = s.trim();
    if let Ok(n) = NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S") {
        if let Some(t) = tz.from_local_datetime(&n).single() {
            return Ok(t.timestamp_millis());
        }
    }
    if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        let (h, m, sec) = if param.to_lowercase().contains("end") {
            (23, 59, 59)
        } else {
            (0, 0, 0)
        };
        if let Some(t) = tz
            .from_local_datetime(&d.and_hms_opt(h, m, sec).unwrap())
            .single()
        {
            return Ok(t.timestamp_millis());
        }
    }
    Err(DtError::validation(format!(
        "invalid --{param} format, use YYYY-MM-DD or YYYY-MM-DD HH:mm:ss (e.g. 2026-04-01)"
    )))
}

/* ------------------------------------------------------------------ */
/* 方法                                                                */
/* ------------------------------------------------------------------ */

impl DingTalkBot {
    async fn contact_strict(
        &self,
        product: &str,
        tool: &str,
        args: Value,
        f: impl FnOnce(&Value) -> DtResult<Value>,
    ) -> ApiResult {
        let r = self.read(product, tool, args).await;
        if !r.ok {
            return r;
        }
        let data = r.data.unwrap_or(Value::Null);
        done(&format!("{product}/{tool}"), f(&data))
    }

    async fn contact_write(&self, label: &str, tool: &str, args: DtResult<Value>) -> ApiResult {
        let to = args.clone().unwrap_or(Value::Null);
        self.write(WriteMeta::new(label).to(to), P, tool, args)
            .await
    }

    /// 带 dry_run 预览的读（dws 在 dry-run 下不调用：`user get-open-dingtalk-id`、`org invite-list|apply-list`）。
    fn contact_dry_preview(&self, tool: &str, args: &Value) -> Option<ApiResult> {
        self.options().dry_run.then(|| ApiResult {
            ok: true,
            dry_run: true,
            data: Some(
                json!({ "dry_run": true, "executed": false, "tool": tool, "arguments": args }),
            ),
            tool: Some(format!("{P}/{tool}")),
            arguments: Some(args.clone()),
            ..Default::default()
        })
    }

    /* ---------------- 快捷命令（严格校验 + 投影） ---------------- */

    /// 特别关注列表（dws `contact +list-followings`；也覆盖 `contact relation list-my-followings`）。
    ///
    /// `open_id` 给出时只保留 openDingTalkId 精确匹配的项（存在性检查），不能为空白。
    /// 返回 `{count, followings:[{openDingTalkId}]}`。
    pub async fn contact_list_followings(&self, open_id: Option<&str>) -> ApiResult {
        let op = "contact/list_my_followings";
        if open_id.is_some_and(|s| s.trim().is_empty()) {
            return bad(op, "empty_parameter", "--open-id 显式传入时不能为空白");
        }
        let expected = open_id.unwrap_or("").to_string();
        self.contact_strict(P, "list_my_followings", json!({}), |d| {
            strict_followings(d, &expected)
        })
        .await
    }

    /// 按关键词搜索通讯录用户（dws `contact +search-user`；也覆盖 `contact user search`）。
    ///
    /// 返回 `{count, users:[{name,userId,flowerName,openDingTalkId,title}]}`。
    pub async fn contact_search_user(&self, query: &str) -> ApiResult {
        if query.trim().is_empty() {
            return bad(
                "contact/search_contact_by_key_word",
                "empty_parameter",
                "--query 不能为空白",
            );
        }
        self.contact_strict(
            P,
            "search_contact_by_key_word",
            json!({ "keyword": query }),
            strict_user_search,
        )
        .await
    }

    /// 按手机号精确查找用户（dws `contact +search-mobile`；也覆盖 `contact user search-mobile`）。
    ///
    /// 手机号可含国家码、空格、连字符、括号，至少 6 位数字；发送前规范化为纯数字。
    /// 返回 `{count, users:[{userId,name}]}`，未命中时 `count=0`。
    pub async fn contact_search_mobile(&self, mobile: &str) -> ApiResult {
        let Some(m) = normalize_mobile(mobile) else {
            return bad(
                "contact/search_user_by_mobile",
                "invalid_mobile",
                "--mobile 必须是至少 6 位数字的手机号，可包含国家码、空格、连字符或括号",
            );
        };
        self.contact_strict(
            P,
            "search_user_by_mobile",
            json!({ "mobile": m }),
            strict_mobile_lookup,
        )
        .await
    }

    /// 企业全部角色（标签）列表（dws `contact +list-roles`；也覆盖 `contact label list`）。
    ///
    /// 把按分组返回的 `result[].labels[]` 拍平成 `{count, roles:[{labelId,labelName}]}`。
    pub async fn contact_list_roles(&self) -> ApiResult {
        self.contact_strict(P, "get_org_labels", json!({}), strict_roles)
            .await
    }

    /// 角色下的成员（dws `contact +list-role-members`；也覆盖 `contact label list-members`）。
    ///
    /// `label_id` 必须是正整数（字符串原样发送为 `labelId`）。返回 `{count, members:[{userId,name}]}`。
    pub async fn contact_list_role_members(&self, label_id: &str) -> ApiResult {
        if label_id
            .trim()
            .parse::<i64>()
            .map(|v| v <= 0)
            .unwrap_or(true)
        {
            return bad(
                "contact/get_label_members_by_labelId",
                "invalid_parameter",
                "--id 必须为正整数",
            );
        }
        self.contact_strict(
            P,
            "get_label_members_by_labelId",
            json!({ "labelId": label_id }),
            |d| strict_members(d, "labelUserList"),
        )
        .await
    }

    /// 直属子部门（dws `contact +list-sub-depts`；也覆盖 `contact dept list-children`）。
    ///
    /// `dept` > 0（根部门为 1）。返回 `{count, depts:[{deptId,deptName}]}`。
    pub async fn contact_list_sub_depts(&self, dept: i64) -> ApiResult {
        if dept <= 0 {
            return bad(
                "contact/get_sub_depts_by_dept_id",
                "invalid_parameter",
                "--dept 必须大于 0",
            );
        }
        self.contact_strict(
            P,
            "get_sub_depts_by_dept_id",
            json!({ "deptId": dept }),
            strict_sub_depts,
        )
        .await
    }

    /// 部门本级成员，不含下级（dws `contact +list-dept-members`；也覆盖 `contact dept list-members`）。
    ///
    /// 每个部门 ID 必须为正整数且不重复。返回 `{count, members:[{userId,name}]}`。
    pub async fn contact_list_dept_members(&self, depts: impl StrList) -> ApiResult {
        let op = "contact/get_dept_members_by_deptId";
        let values: Vec<String> = depts
            .into_vec()
            .iter()
            .flat_map(|s| s.split(',').map(str::to_string).collect::<Vec<_>>())
            .collect();
        if values.is_empty() {
            return bad(op, "empty_parameter", "--depts 至少需要一个正整数 ID");
        }
        let mut seen = HashSet::new();
        for v in &values {
            match v.trim().parse::<i64>() {
                Ok(n) if n > 0 => {
                    if !seen.insert(n) {
                        return bad(op, "duplicate_parameter", "--depts 不能包含重复 ID");
                    }
                }
                _ => return bad(op, "invalid_parameter", "--depts 每项都必须为正整数"),
            }
        }
        let ids: Vec<String> = values.iter().map(|s| s.trim().to_string()).collect();
        self.contact_strict(
            P,
            "get_dept_members_by_deptId",
            json!({ "deptIds": ids }),
            |d| strict_members(d, "deptUserList"),
        )
        .await
    }

    /// 花名册有权限的字段列表（dws `contact +list-roster-fields`；也覆盖 `contact user profile fields`）。原样返回。
    pub async fn contact_list_roster_fields(&self) -> ApiResult {
        self.read(HRM, "list_authorized_roster_fields", json!({}))
            .await
    }

    /// 员工花名册字段信息（dws `contact +get-roster`；也覆盖 `contact user profile get`）。原样返回。
    pub async fn contact_get_roster(&self, o: RosterOptions) -> ApiResult {
        let mut a = Map::new();
        if let Some(s) = o.staff_id {
            a.insert("staffId".into(), json!(s));
        }
        if let Some(f) = o.fields {
            a.insert("fieldCodeList".into(), json!(csv(f)));
        }
        self.read(HRM, "get_authorized_emp_rosterInfo", Value::Object(a))
            .await
    }

    /// 当前用户的好友列表（dws `contact +friend-list`）。
    ///
    /// 返回 `{count, cursor, hasMore, friends:[{openDingTalkId,nick,alias,remark,status,gmtCreate}], meta.pagination}`。
    pub async fn contact_friend_list(&self, o: FriendPageOptions) -> ApiResult {
        let op = "contact/get_friend_list";
        let cursor = o.cursor.unwrap_or(0);
        let size = o.size.unwrap_or(20);
        if cursor < 0 {
            return bad(op, "invalid_parameter", "--cursor 必须大于或等于 0");
        }
        if size <= 0 || size > 100 {
            return bad(op, "invalid_parameter", "--size 必须大于 0 且不超过 100");
        }
        self.contact_strict(
            P,
            "get_friend_list",
            json!({ "cursor": cursor, "size": size }),
            |d| strict_friends(d, false),
        )
        .await
    }

    /// 收到的好友申请列表（dws `contact +friend-request-list`）。服务端会把未读申请标记为已读。
    ///
    /// 返回 `{count, pendingCount, cursor, hasMore, requests:[...], meta.pagination}`。
    pub async fn contact_friend_request_list(&self, o: FriendPageOptions) -> ApiResult {
        let op = "contact/get_friend_request_list";
        let cursor = o.cursor.unwrap_or(0);
        let size = o.size.unwrap_or(20);
        if cursor < 0 {
            return bad(op, "invalid_parameter", "--cursor 必须大于或等于 0");
        }
        if size <= 0 || size > 100 {
            return bad(op, "invalid_parameter", "--size 必须大于 0 且不超过 100");
        }
        let mut a = Map::new();
        if cursor > 0 {
            a.insert("cursor".into(), json!(cursor));
        }
        a.insert("size".into(), json!(size));
        self.contact_strict(P, "get_friend_request_list", Value::Object(a), |d| {
            strict_friends(d, true)
        })
        .await
    }

    /// 发起好友申请（dws `contact +friend-request-send`）。写操作。
    ///
    /// `to` 为对方 openDingTalkId；`remark` 为验证留言（`Some` 时原样发送）。
    pub async fn contact_friend_request_send(&self, to: &str, remark: Option<&str>) -> ApiResult {
        let args = need(to, "--to 不能为空白").map(|to| {
            let mut a = Map::new();
            a.insert("destOpenDingtalkId".into(), json!(to));
            if let Some(r) = remark {
                a.insert("remark".into(), json!(r));
            }
            Value::Object(a)
        });
        self.contact_write("friendRequestSend", "send_friend_request", args)
            .await
    }

    /// 同意好友申请（dws `contact +friend-request-accept`）。写操作。
    ///
    /// `from` 为对方 openDingTalkId；`alias` 为同意后设置的备注名。
    pub async fn contact_friend_request_accept(
        &self,
        from: &str,
        alias: Option<&str>,
    ) -> ApiResult {
        let args = need(from, "--from 不能为空白").map(|f| {
            let mut a = Map::new();
            a.insert("targetOpenDingtalkId".into(), json!(f));
            if let Some(al) = alias {
                a.insert("alias".into(), json!(al));
            }
            Value::Object(a)
        });
        self.contact_write("friendRequestAccept", "accept_friend_request", args)
            .await
    }

    /// 忽略（删除）好友申请（dws `contact +friend-request-reject`）。写操作。
    pub async fn contact_friend_request_reject(&self, from: &str) -> ApiResult {
        let args = need(from, "--from 不能为空白").map(|f| json!({ "targetOpenDingtalkId": f }));
        self.contact_write("friendRequestReject", "remove_friend_request", args)
            .await
    }

    /// 删除好友（dws `contact +friend-remove`）。高风险写操作。
    pub async fn contact_friend_remove(&self, friend: &str) -> ApiResult {
        let args =
            need(friend, "--friend 不能为空白").map(|f| json!({ "targetOpenDingtalkId": f }));
        self.contact_write("friendRemove", "remove_friend", args)
            .await
    }

    /* ---------------- user ---------------- */

    /// 当前登录用户信息（dws `contact user get-self`）。原样返回。
    pub async fn contact_get_self(&self) -> ApiResult {
        self.read(P, "get_current_user_profile", json!({})).await
    }

    /// 按钉钉号（dingtalkId）获取 userId（dws `contact user get-by-dingtalk-id`）。
    pub async fn contact_user_by_dingtalk_id(&self, dingtalk_id: &str) -> ApiResult {
        match need(dingtalk_id, "--id 不能为空") {
            Ok(id) => {
                self.read(
                    P,
                    "get_user_id_by_dingtalk_id",
                    json!({ "dingtalk_id": id }),
                )
                .await
            }
            Err(e) => ApiResult::err(&e),
        }
    }

    /// 按开放钉钉号ID（openDingTalkId）获取 userId（dws `contact user get-by-open-dingtalk-id`）。
    pub async fn contact_user_by_open_dingtalk_id(&self, open_dingtalk_id: &str) -> ApiResult {
        match need(open_dingtalk_id, "--id 不能为空") {
            Ok(id) => {
                self.read(
                    P,
                    "get_user_id_by_open_dingtalk_id",
                    json!({ "open_dingtalk_id": id }),
                )
                .await
            }
            Err(e) => ApiResult::err(&e),
        }
    }

    /// 按手机号或钉钉号获取 openDingTalkId（dws `contact user get-open-dingtalk-id`）。
    ///
    /// 受频控、仅灰度企业可用；与 dws 一样，dry_run 时只返回请求预览不调用。
    pub async fn contact_get_open_dingtalk_id(&self, keyword: &str) -> ApiResult {
        let kw = match need(keyword, "--keyword 不能为空") {
            Ok(k) => k,
            Err(e) => return ApiResult::err(&e),
        };
        let args = json!({ "keyword": kw });
        if let Some(p) = self.contact_dry_preview("get_open_dingtalk_id", &args) {
            return p;
        }
        let r = self.read(P, "get_open_dingtalk_id", args).await;
        if r.ok && !r.data.as_ref().is_some_and(Value::is_object) {
            return bad(
                "contact/get_open_dingtalk_id",
                "mcp_tool_error",
                "服务端返回非 JSON 对象或 null",
            );
        }
        r
    }

    /// 批量获取用户详情：部门、主管、管理员权限（dws `contact user get`）。
    ///
    /// 不接受 `me/self/current/whoami/i` 占位符（当前用户用 [`Self::contact_get_self`]）。
    pub async fn contact_get_users(&self, user_ids: impl StrList) -> ApiResult {
        let ids = csv(user_ids);
        if ids.is_empty() {
            return ApiResult::invalid("--ids 是必填参数");
        }
        for p in &ids {
            if ["me", "self", "current", "whoami", "i"].contains(&p.to_lowercase().as_str()) {
                return ApiResult::invalid(&format!(
                    "--ids 需要真实的 userId，不接受 {p:?} 这类占位符；获取当前用户用 contact_get_self"
                ));
            }
        }
        self.read(
            P,
            "get_user_info_by_user_ids",
            json!({ "user_id_list": ids }),
        )
        .await
    }

    /// 邀请员工加入企业（dws `contact user invite`）。写操作。
    ///
    /// `depts` 如 `[{"deptId":1}]`；不传时与 dws 一样发送 `depts: null`。
    pub async fn contact_user_invite(
        &self,
        org_user_name: &str,
        org_user_mobile: &str,
        depts: Option<Vec<Value>>,
    ) -> ApiResult {
        let args = (|| {
            let d = depts_json(&depts)?;
            let name = org_user_name.trim();
            let mobile = org_user_mobile.trim();
            if name.is_empty() || mobile.is_empty() {
                return Err(DtError::validation(
                    "--org-user-name 和 --org-user-mobile 不能为空",
                ));
            }
            Ok(
                json!({ "orgUserName": name, "orgUserMobile": mobile, "depts": d.unwrap_or(Value::Null) }),
            )
        })();
        self.contact_write("userInvite", "add_employee", args).await
    }

    /// 修改员工企业内姓名 / 部门 / 直属主管（dws `contact user update`）。写操作。
    pub async fn contact_user_update(&self, o: UserUpdateOptions) -> ApiResult {
        let args = (|| {
            let uid = need(&o.user_id, "--user-id 不能为空")?;
            let mut a = Map::new();
            a.insert("userId".into(), json!(uid));
            if let Some(v) = some_trimmed(&o.org_user_name) {
                a.insert("orgUserName".into(), json!(v));
            }
            if let Some(d) = depts_json(&o.depts)? {
                a.insert("depts".into(), d);
            }
            if let Some(v) = some_trimmed(&o.master_user_id) {
                a.insert("masterUserId".into(), json!(v));
            }
            if a.len() == 1 {
                return Err(DtError::validation(
                    "至少需要一个修改项：--org-user-name、--depts 或 --master-user-id",
                ));
            }
            Ok(Value::Object(a))
        })();
        self.contact_write("userUpdate", "employee_update", args)
            .await
    }

    /// 更新当前用户自己的昵称 / 头像（dws `contact user update-self`）。写操作。
    pub async fn contact_user_update_self(
        &self,
        nick: Option<&str>,
        avatar_file_id: Option<&str>,
    ) -> ApiResult {
        let mut a = Map::new();
        if let Some(v) = nick.map(str::trim).filter(|s| !s.is_empty()) {
            a.insert("nick".into(), json!(v));
        }
        if let Some(v) = avatar_file_id.map(str::trim).filter(|s| !s.is_empty()) {
            a.insert("avatarFileId".into(), json!(v));
        }
        let args = if a.is_empty() {
            Err(DtError::validation(
                "至少需要一个修改项：--nick 或 --avatar-file-id",
            ))
        } else {
            Ok(Value::Object(a))
        };
        self.contact_write("userUpdateSelf", "self_user_profile_update", args)
            .await
    }

    /// 更新用户个人状态文本，如「居家办公中」（dws `contact user update-ownness`）。写操作。
    pub async fn contact_user_update_ownness(
        &self,
        user_id: &str,
        ownness_text: &str,
    ) -> ApiResult {
        let args = (|| {
            let uid = need(user_id, "--user-id 不能为空")?;
            let text = need(ownness_text, "--ownness-text 不能为空")?;
            Ok(json!({ "userId": uid, "ownnessText": text }))
        })();
        self.contact_write("userUpdateOwnness", "user_ownness_update", args)
            .await
    }

    /// 分页获取离职员工列表（dws `contact user dismission search`，hrmregister）。
    pub async fn contact_dismission_search(&self, o: DismissionSearchOptions) -> ApiResult {
        let start = o.start.clone().unwrap_or_default();
        let end = o.end.clone().unwrap_or_default();
        if start.is_empty() != end.is_empty() {
            return ApiResult::invalid("--start 和 --end 必须同时设置或同时不设置");
        }
        let mut vo = Map::new();
        if let Some(n) = o.name.as_deref().filter(|s| !s.is_empty()) {
            vo.insert("empName".into(), json!(n));
        }
        if !start.is_empty() {
            match date_ms(&start, "start") {
                Ok(t) => vo.insert("startDate".into(), json!(t)),
                Err(e) => return ApiResult::err(&e),
            };
        }
        if !end.is_empty() {
            match date_ms(&end, "end") {
                Ok(t) => vo.insert("endDate".into(), json!(t)),
                Err(e) => return ApiResult::err(&e),
            };
        }
        if !o.depts.is_empty() {
            vo.insert("depts".into(), json!(o.depts));
        }
        if let Some(b) = o.hide_retirement {
            vo.insert("hideRetirement".into(), json!(b));
        }
        if let Some(b) = o.hide_partner {
            vo.insert("hidePartner".into(), json!(b));
        }
        let mut a = Map::new();
        a.insert("searchVO".into(), Value::Object(vo));
        let page = o.page.unwrap_or(1);
        if page > 0 {
            a.insert("pageNum".into(), json!(page));
        }
        let limit = o.limit.unwrap_or(20);
        if limit > 0 {
            a.insert("pageSize".into(), json!(limit));
        }
        self.read(HRM, "query_dismission_employee_list", Value::Object(a))
            .await
    }

    /* ---------------- label 角色 ---------------- */

    /// 按角色名称精确查询角色（dws `contact label get`）。多个名称一次查。
    pub async fn contact_label_get(&self, names: impl StrList) -> ApiResult {
        let n = csv(names);
        if n.is_empty() {
            return ApiResult::invalid("--names 是必填参数");
        }
        self.read(P, "search_label_by_name", json!({ "labelNames": n }))
            .await
    }

    /// 创建角色或角色组（dws `contact label create`）。写操作。
    ///
    /// `kind`：`role` 必须给 `parent_id`（角色组 ID，正整数）；`group` 不能给 `parent_id`，固定挂根层级（parentId=-1）。
    pub async fn contact_label_create(
        &self,
        name: &str,
        kind: &str,
        parent_id: Option<i64>,
    ) -> ApiResult {
        let args = (|| {
            let name = need(name, "--name 不能为空")?;
            let parent = match (kind.trim(), parent_id) {
                ("role", None) => return Err(DtError::validation("创建角色（--type role）必须通过 --parent-id 指定所属角色组 ID；若要创建角色组请改用 --type group")),
                ("role", Some(p)) if p <= 0 => return Err(DtError::validation("--parent-id 必须是有效的角色组 ID（正整数）；创建角色组请改用 --type group（无需 --parent-id）")),
                ("role", Some(p)) => p,
                ("group", Some(_)) => return Err(DtError::validation("创建角色组（--type group）无需 --parent-id，服务端固定挂在根层级；若要在指定组下创建角色请改用 --type role")),
                ("group", None) => -1,
                (k, _) => return Err(DtError::validation(format!("--type 仅支持 role（角色）或 group（角色组），当前值 {k:?}"))),
            };
            Ok(json!({ "parentId": parent, "labelModel": { "name": name } }))
        })();
        self.contact_write("labelCreate", "add_label", args).await
    }

    /// 修改角色名称（dws `contact label update`）。写操作。
    pub async fn contact_label_update(&self, label_id: i64, name: &str) -> ApiResult {
        let args = need(name, "--name 不能为空")
            .map(|n| json!({ "labelId": label_id, "label": { "name": n } }));
        self.contact_write("labelUpdate", "update_label", args)
            .await
    }

    /// 删除角色或角色组（删除组会连带删除组下角色）（dws `contact label delete`）。写操作。
    pub async fn contact_label_delete(&self, id: i64) -> ApiResult {
        self.contact_write("labelDelete", "delete_label", Ok(json!({ "id": id })))
            .await
    }

    /// 给成员批量添加角色（dws `contact label add-members`）。写操作。
    pub async fn contact_label_add_members(
        &self,
        label_ids: &[i64],
        users: impl StrList,
    ) -> ApiResult {
        let args = label_members_args(label_ids, csv(users));
        self.contact_write("labelAddMembers", "add_label_members", args)
            .await
    }

    /// 从成员批量移除角色（dws `contact label remove-members`）。写操作。
    pub async fn contact_label_remove_members(
        &self,
        label_ids: &[i64],
        users: impl StrList,
    ) -> ApiResult {
        let args = label_members_args(label_ids, csv(users));
        self.contact_write("labelRemoveMembers", "remove_label_members", args)
            .await
    }

    /// 修改成员在某角色下的管理范围（部门列表）（dws `contact label update-member-scope`）。写操作。
    pub async fn contact_label_update_member_scope(
        &self,
        user: &str,
        label_id: i64,
        dept_ids: &[i64],
    ) -> ApiResult {
        let args = (|| {
            let staff = need(user, "--user 不能为空")?;
            if dept_ids.is_empty() {
                return Err(DtError::validation("--depts 至少需要一个有效整数值"));
            }
            Ok(json!({ "staffId": staff, "labelId": label_id, "deptIds": dept_ids }))
        })();
        self.contact_write("labelUpdateMemberScope", "update_label_member_scope", args)
            .await
    }

    /* ---------------- dept 部门 ---------------- */

    /// 按关键词搜索部门（dws `contact dept search`）。原样返回。
    pub async fn contact_dept_search(&self, query: &str) -> ApiResult {
        if query.is_empty() {
            return ApiResult::invalid("--query 是必填参数");
        }
        self.read(P, "search_dept_by_keyword", json!({ "query": query }))
            .await
    }

    /// 部门详情：ID、名称、人数（dws `contact dept get-info`）。原样返回。
    pub async fn contact_dept_get_info(&self, dept: i64) -> ApiResult {
        self.read(P, "get_dept_info_by_dept_id", json!({ "deptId": dept }))
            .await
    }

    /// 创建部门（dws `contact dept create`）。写操作。`create_dept_group` 必须显式给出。
    pub async fn contact_dept_create(&self, o: DeptCreateOptions) -> ApiResult {
        let args = (|| {
            let name = need(&o.name, "--name 不能为空")?;
            let Some(group) = o.create_dept_group else {
                return Err(DtError::validation(
                    "--create-dept-group 是必填参数，请显式指定 true 或 false",
                ));
            };
            let mut a = Map::new();
            a.insert("deptName".into(), json!(name));
            a.insert("createDeptGroup".into(), json!(group));
            if let Some(p) = o.parent {
                a.insert("superDeptId".into(), json!(p));
            }
            Ok(Value::Object(a))
        })();
        self.contact_write("deptCreate", "department_create", args)
            .await
    }

    /// 更新部门名称，可选调整父部门（dws `contact dept update`）。写操作。
    pub async fn contact_dept_update(
        &self,
        dept: i64,
        name: &str,
        parent: Option<i64>,
    ) -> ApiResult {
        let args = need(name, "--name 不能为空").map(|n| {
            let mut a = Map::new();
            a.insert("deptId".into(), json!(dept));
            a.insert("deptName".into(), json!(n));
            if let Some(p) = parent {
                a.insert("superDeptId".into(), json!(p));
            }
            Value::Object(a)
        });
        self.contact_write("deptUpdate", "department_update", args)
            .await
    }

    /// 部门级申请免审核（dws `contact dept invite-audit`）。写操作。
    ///
    /// `no_audit=true` → auditType=0（免审核），`false` → 1（需管理员审核）；
    /// `emp_apply_join_dept` 控制组织内成员能否直接申请加入该部门（仅免审核时生效）。
    pub async fn contact_dept_invite_audit(
        &self,
        dept: i64,
        no_audit: bool,
        emp_apply_join_dept: Option<bool>,
    ) -> ApiResult {
        let mut a = Map::new();
        a.insert("deptId".into(), json!(dept));
        a.insert("auditType".into(), json!(if no_audit { 0 } else { 1 }));
        if let Some(b) = emp_apply_join_dept {
            a.insert("empApplyJoinDept".into(), json!(b));
        }
        self.contact_write(
            "deptInviteAudit",
            "set_dept_apply_audit",
            Ok(Value::Object(a)),
        )
        .await
    }

    /* ---------------- org 企业 ---------------- */

    /// 创建企业（dws `contact org create`）。写操作。
    pub async fn contact_org_create(&self, org_name: &str, creator_username: &str) -> ApiResult {
        let args = if org_name.trim().is_empty() || creator_username.trim().is_empty() {
            Err(DtError::validation(
                "--org-name 和 --creator-username 不能为空",
            ))
        } else {
            Ok(json!({ "orgName": org_name.trim(), "creatorUsername": creator_username.trim() }))
        };
        self.contact_write("orgCreate", "org_create", args).await
    }

    /// 设置加入企业申请开关（dws `contact org invite-switch`）。写操作，返回更新后的邀请信息。
    pub async fn contact_org_invite_switch(&self, o: OrgInviteSwitchOptions) -> ApiResult {
        let mut a = Map::new();
        a.insert("open".into(), json!(o.open));
        for (k, v) in [
            ("searchInviteSwitch", o.search_invite),
            ("orgApplyCodeInviteSwitch", o.apply_code_invite),
            ("linkInviteSwitch", o.link_invite),
        ] {
            if let Some(b) = v {
                a.insert(k.into(), json!(b));
            }
        }
        self.contact_write(
            "orgInviteSwitch",
            "set_org_invite_switch",
            Ok(Value::Object(a)),
        )
        .await
    }

    /// 企业级申请免审核（dws `contact org invite-audit`）。写操作。`no_audit=true` → auditType=0。
    pub async fn contact_org_invite_audit(&self, no_audit: bool) -> ApiResult {
        self.contact_write(
            "orgInviteAudit",
            "set_org_apply_audit",
            Ok(json!({ "auditType": if no_audit { 0 } else { 1 } })),
        )
        .await
    }

    /// 企业邀请信息：邀请链接、邀请码、开关状态、审核类型（dws `contact org invite-info`）。
    pub async fn contact_org_invite_info(&self) -> ApiResult {
        self.read(P, "get_org_invite_info", json!({})).await
    }

    /// 企业已发出的邀请记录（dws `contact org invite-list`）。
    ///
    /// 返回原始 body，`result.hasMore/nextCursor` 剥离到 `meta.pagination`；dry_run 只返回预览。
    pub async fn contact_org_invite_list(&self, o: OrgListOptions) -> ApiResult {
        self.contact_org_list(
            "list_team_invite",
            o,
            &[1, 2, 3],
            "1（未处理）/ 2（已同意）/ 3（已忽略）",
        )
        .await
    }

    /// 用户申请加入企业的记录（dws `contact org apply-list`）。服务端会把未读申请标记为已读。
    ///
    /// 返回形状同 [`Self::contact_org_invite_list`]。
    pub async fn contact_org_apply_list(&self, o: OrgListOptions) -> ApiResult {
        self.contact_org_list(
            "query_org_apply_list",
            o,
            &[0, 1, 2, 3, 4],
            "0（全部）/ 1（未处理）/ 2（已通过）/ 3（已拒绝）/ 4（已屏蔽）",
        )
        .await
    }

    async fn contact_org_list(
        &self,
        tool: &str,
        o: OrgListOptions,
        allowed: &[i64],
        desc: &str,
    ) -> ApiResult {
        let status = o.status.unwrap_or(1);
        if !allowed.contains(&status) {
            return ApiResult::invalid(&format!("--status 取值必须是 {desc}，当前值 {status}"));
        }
        let size = o.size.unwrap_or(20);
        if !(1..=100).contains(&size) {
            return ApiResult::invalid(&format!("--size 取值范围 1-100，当前值 {size}"));
        }
        let mut a = Map::new();
        a.insert("status".into(), json!(status));
        a.insert("size".into(), json!(size));
        if let Some(c) = o.cursor {
            a.insert("cursor".into(), json!(c));
        }
        let args = Value::Object(a);
        if let Some(p) = self.contact_dry_preview(tool, &args) {
            return p;
        }
        let op = format!("{P}/{tool}");
        let r = self.read(P, tool, args).await;
        if !r.ok {
            return r;
        }
        match org_list_result(r.data.unwrap_or(Value::Null)) {
            Ok((v, true)) => done(&op, Ok(v)),
            Ok((v, false)) => ApiResult {
                ok: false,
                error: v["error"]["message"].as_str().map(str::to_string),
                error_code: Some("pagination_inconsistent".into()),
                data: Some(v),
                tool: Some(op),
                ..Default::default()
            },
            Err(e) => done(&op, Err(e)),
        }
    }

    /// 同意加入企业申请（dws `contact org apply-approve`）。写操作，`id` 来自 apply-list。
    pub async fn contact_org_apply_approve(&self, id: i64) -> ApiResult {
        self.contact_write(
            "orgApplyApprove",
            "approve_org_apply",
            Ok(json!({ "id": id })),
        )
        .await
    }

    /// 拒绝加入企业申请（dws `contact org apply-reject`）。写操作，`reason` 必填。
    pub async fn contact_org_apply_reject(&self, id: i64, reason: &str) -> ApiResult {
        let args = need(reason, "--reason 不能为空").map(|r| json!({ "id": id, "reason": r }));
        self.contact_write("orgApplyReject", "reject_org_apply", args)
            .await
    }

    /// 屏蔽加入企业申请（dws `contact org apply-block`）。高风险写操作，`reason` 必填。
    pub async fn contact_org_apply_block(&self, id: i64, reason: &str) -> ApiResult {
        let args = need(reason, "--reason 不能为空").map(|r| json!({ "id": id, "reason": r }));
        self.contact_write("orgApplyBlock", "block_org_apply", args)
            .await
    }

    /// 删除加入企业申请（dws `contact org apply-remove`）。高风险写操作。
    pub async fn contact_org_apply_remove(&self, id: i64) -> ApiResult {
        self.contact_write(
            "orgApplyRemove",
            "remove_org_apply",
            Ok(json!({ "id": id })),
        )
        .await
    }

    /* ---------------- account / exclusive-account ---------------- */

    /// 创建企业专属账号（dws `contact account create`）。写操作。
    pub async fn contact_account_create(&self, o: AccountCreateOptions) -> ApiResult {
        let args = (|| {
            let name = o.org_user_name.trim();
            let login = o.login_id.trim();
            if name.is_empty() || login.is_empty() {
                return Err(DtError::validation(
                    "--org-user-name 和 --login-id 不能为空",
                ));
            }
            let mut a = Map::new();
            a.insert("orgUserName".into(), json!(name));
            a.insert("loginId".into(), json!(login));
            if let Some(b) = o.send_pwd_via_sms {
                a.insert("sendPwdViaSms".into(), json!(b));
            }
            if let Some(v) = some_trimmed(&o.org_user_mobile) {
                a.insert("orgUserMobile".into(), json!(v));
            }
            if let Some(v) = some_trimmed(&o.email) {
                a.insert("email".into(), json!(v));
            }
            if let Some(ids) = &o.dept_ids {
                a.insert("deptIds".into(), json!(ids));
            }
            Ok(Value::Object(a))
        })();
        self.contact_write("accountCreate", "exclusive_account_create", args)
            .await
    }

    /// 更新企业账号用户信息（dws `contact account update`）。写操作，至少一个修改项。
    pub async fn contact_account_update(&self, o: AccountUpdateOptions) -> ApiResult {
        let args = (|| {
            let uid = need(&o.user_id, "--user-id 不能为空")?;
            let mut a = Map::new();
            a.insert("userId".into(), json!(uid));
            if let Some(v) = some_trimmed(&o.org_user_name) {
                a.insert("orgUserName".into(), json!(v));
            }
            if let Some(d) = depts_json(&o.depts)? {
                a.insert("depts".into(), d);
            }
            for (k, v) in [
                ("masterUserId", &o.master_user_id),
                ("nick", &o.nick),
                ("avatarFileId", &o.avatar_file_id),
            ] {
                if let Some(s) = some_trimmed(v) {
                    a.insert(k.into(), json!(s));
                }
            }
            if a.len() == 1 {
                return Err(DtError::validation("至少需要一个修改项：--org-user-name、--depts、--master-user-id、--nick 或 --avatar-file-id"));
            }
            Ok(Value::Object(a))
        })();
        self.contact_write("accountUpdate", "exclusive_account_user_update", args)
            .await
    }

    /// 停用企业专属账号（dws `contact exclusive-account disable`）。写操作。
    pub async fn contact_exclusive_account_disable(&self, staff_id: &str) -> ApiResult {
        self.contact_account_status(staff_id, "disable").await
    }

    /// 启用企业专属账号（dws `contact exclusive-account enable`）。写操作。
    pub async fn contact_exclusive_account_enable(&self, staff_id: &str) -> ApiResult {
        self.contact_account_status(staff_id, "enable").await
    }

    async fn contact_account_status(&self, staff_id: &str, status: &str) -> ApiResult {
        // MCP 入参字段名是 `uesrId`（平台历史笔误，dws 保持一致，不能改成 userId）。
        let args =
            need(staff_id, "--staff-id 不能为空").map(|s| json!({ "uesrId": s, "status": status }));
        self.contact_write(
            &format!(
                "exclusiveAccount{}",
                if status == "enable" {
                    "Enable"
                } else {
                    "Disable"
                }
            ),
            "exclusive_account_set_status",
            args,
        )
        .await
    }

    /* ---------------- ext-field 自定义成员字段 ---------------- */

    /// 列出企业自定义成员字段（dws `contact ext-field list`）。
    pub async fn contact_ext_field_list(&self) -> ApiResult {
        self.read(P, "get_org_ext_fields", json!({})).await
    }

    /// 创建自定义成员字段（dws `contact ext-field create`）。写操作。
    pub async fn contact_ext_field_create(&self, name: &str) -> ApiResult {
        let args = need(name, "--name 不能为空").map(
            |n| json!({ "orgEmpAttrModels": [{ "name": n, "orgSelfTag": 1, "newAdd": true }] }),
        );
        self.contact_write("extFieldCreate", "add_org_ext_attrs", args)
            .await
    }

    /// 更新自定义字段的 clientDisplay / isSearch（dws `contact ext-field update`）。写操作。
    ///
    /// `org_self_tag`：1 企业个性化字段（默认），0 默认扩展字段。
    pub async fn contact_ext_field_update(
        &self,
        code: &str,
        org_self_tag: Option<i64>,
        client_display: bool,
        is_search: bool,
    ) -> ApiResult {
        let args = need(code, "--code 不能为空").map(|c| {
            json!({ "orgEmpAttrModels": [{ "code": c, "orgSelfTag": org_self_tag.unwrap_or(1),
                "clientDisplay": client_display, "isSearch": is_search }] })
        });
        self.contact_write("extFieldUpdate", "update_org_ext_attrs", args)
            .await
    }

    /// 删除自定义成员字段（dws `contact ext-field delete`）。写操作。
    pub async fn contact_ext_field_delete(
        &self,
        code: &str,
        org_self_tag: Option<i64>,
    ) -> ApiResult {
        let args = need(code, "--code 不能为空").map(|c| {
            json!({ "orgEmpAttrModels": [{ "code": c, "orgSelfTag": org_self_tag.unwrap_or(1), "toDelete": true }] })
        });
        self.contact_write("extFieldDelete", "remove_org_ext_attrs", args)
            .await
    }
}

fn label_members_args(label_ids: &[i64], staff: Vec<String>) -> DtResult<Value> {
    if label_ids.is_empty() {
        return Err(DtError::validation("--id 至少需要一个有效整数值"));
    }
    if staff.is_empty() {
        return Err(DtError::validation("--users 至少需要一个成员 ID"));
    }
    Ok(json!({ "labelIds": label_ids, "staffIds": staff }))
}

/* ------------------------------------------------------------------ */
/* smart 组合命令（dws internal/shortcut/smart/{whoami,lookup,by_mobile, */
/* org,team,resolve_dept,dept_members,contact_strict}.go）               */
/* ------------------------------------------------------------------ */

/// dws `strictUserDetail`：`result` 必须恰好一项，返回其 `orgEmployeeModel`，身份要与请求一致。
fn smart_user_detail(data: &Value, expected: &str) -> DtResult<Value> {
    let env = envelope(data)?;
    let items = object_collection(env, &["result"])?;
    if items.len() != 1 {
        return Err(verr(
            "unexpected_detail_count",
            format!("用户详情应唯一，实际返回 {} 项", items.len()),
        ));
    }
    let model = match items[0].get("orgEmployeeModel") {
        Some(Value::Object(m)) if !m.is_empty() => m,
        _ => return Err(verr("malformed_result", "用户详情缺少非空 orgEmployeeModel")),
    };
    let mut actual = cstr(model, "orgUserId");
    if actual.is_empty() {
        actual = cstr(model, "userId");
    }
    if actual.is_empty() {
        return Err(verr("missing_stable_identity", "用户详情缺少 userId/orgUserId"));
    }
    if !expected.is_empty() && actual != expected {
        return Err(verr("identity_mismatch", "用户详情稳定身份与请求不一致"));
    }
    Ok(Value::Object(model.clone()))
}

/// dws `strictPrimaryDeptID`：`depts` 非空、每项有唯一正整数 deptId，取第一项。
fn smart_primary_dept(model: &Value) -> DtResult<i64> {
    let depts = match model.get("depts") {
        Some(Value::Array(a)) if !a.is_empty() => a,
        _ => return Err(verr("missing_collection", "用户详情缺少非空 depts 数组")),
    };
    let mut seen = HashSet::new();
    let mut primary = 0;
    for (i, d) in depts.iter().enumerate() {
        let d = match d {
            Value::Object(m) if !m.is_empty() => m,
            _ => return Err(verr("malformed_item", format!("depts[{i}] 不是非空对象"))),
        };
        let Some(id) = cint(d.get("deptId")).filter(|x| *x > 0) else {
            return Err(verr("missing_stable_identity", format!("depts[{i}] 缺少有效 deptId")));
        };
        if !seen.insert(id) {
            return Err(verr("duplicate_stable_identity", format!("depts[{i}] 重复 deptId")));
        }
        if i == 0 {
            primary = id;
        }
    }
    Ok(primary)
}

/// dws `strictDeptDetail`：`result` 是对象，deptId 与请求一致。
fn smart_dept_detail(data: &Value, expected: i64) -> DtResult<Value> {
    let env = envelope(data)?;
    let mut detail = match env.get("result") {
        Some(Value::Object(m)) if !m.is_empty() => m.clone(),
        _ => return Err(verr("malformed_result", "部门详情 result 必须是非空对象")),
    };
    let Some(id) = cint(detail.get("deptId")).filter(|x| *x > 0) else {
        return Err(verr("missing_stable_identity", "部门详情缺少有效 deptId"));
    };
    if expected > 0 && id != expected {
        return Err(verr("identity_mismatch", "部门详情稳定身份与请求不一致"));
    }
    if !opt_str(&detail, "deptName").2 {
        return Err(verr("malformed_result", "部门详情 deptName 必须是字符串"));
    }
    detail.insert("deptId".into(), json!(id));
    Ok(Value::Object(detail))
}

/// dws `stripHighlightTags`：去掉搜索结果里的高亮标签。
fn strip_highlight(s: &str) -> String {
    ["<red>", "</red>", "<b>", "</b>", "<em>", "</em>"]
        .iter()
        .fold(s.to_string(), |acc, t| acc.replace(t, ""))
}

/// dws `strictDeptCandidates`：`deptList` 每项有唯一 deptId 和非空 deptName。
fn smart_dept_candidates(data: &Value) -> DtResult<Vec<(i64, String)>> {
    let env = envelope(data)?;
    let items = object_collection(env, &["deptList"])?;
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (i, it) in items.iter().enumerate() {
        let Some(id) = cint(it.get("deptId")).filter(|x| *x > 0) else {
            return Err(verr("missing_stable_identity", format!("部门结果第 {i} 项缺少有效 deptId")));
        };
        if !seen.insert(id) {
            return Err(verr("duplicate_stable_identity", format!("部门结果包含重复 deptId {id}")));
        }
        let name = strip_highlight(&cstr(it, "deptName"));
        if name.is_empty() {
            return Err(verr("malformed_item", format!("部门结果第 {i} 项缺少 deptName")));
        }
        out.push((id, name));
    }
    Ok(out)
}

/// dws `strictWhoami`：投影成 `{userId, name, mobile, email, org, dept}`。
fn smart_whoami(data: &Value) -> DtResult<Value> {
    let model = smart_user_detail(data, "")?;
    let m = model.as_object().unwrap();
    let mut out = Map::new();
    out.insert("userId".into(), json!(first_str(m, &["userId", "orgUserId"])));
    for (k, keys) in [
        ("name", &["orgUserName"][..]),
        ("mobile", &["orgUserMobile"]),
        ("email", &["orgAuthEmail", "orgEmail"]),
        ("org", &["orgName"]),
    ] {
        let v = first_str(m, keys);
        if !v.is_empty() {
            out.insert(k.into(), json!(v));
        }
    }
    if let Some(d) = m.get("depts").and_then(Value::as_array).and_then(|a| a.first()).and_then(Value::as_object) {
        let n = cstr(d, "deptName");
        if !n.is_empty() {
            out.insert("dept".into(), json!(n));
        }
    }
    Ok(Value::Object(out))
}

impl DingTalkBot {
    /// 一次严格读：调用 + 业务校验，返回 data 或错误（smart 命令串联多步时用）。
    async fn contact_step<T>(&self, tool: &str, args: Value, f: impl FnOnce(&Value) -> DtResult<T>) -> DtResult<T> {
        let r = self.read(P, tool, args).await;
        if !r.ok {
            let mut e = DtError::api(r.error.unwrap_or_default());
            e.code = r.error_code;
            return Err(e);
        }
        f(&r.data.unwrap_or(Value::Null))
    }

    /// dws `strictResolveContactUser`：按姓名搜通讯录，必须唯一命中，返回 userId。
    async fn contact_resolve_name(&self, name: &str) -> DtResult<String> {
        if name.trim().is_empty() {
            return Err(verr("empty_parameter", "--name 不能为空白"));
        }
        self.contact_step("search_contact_by_key_word", json!({ "keyword": name }), |d| {
            let env = envelope(d)?;
            let items = object_collection(env, &["result"])?;
            let mut ids: Vec<String> = Vec::new();
            for (i, it) in items.iter().enumerate() {
                let id = cstr(it, "userId");
                if id.is_empty() {
                    return Err(verr("missing_stable_identity", format!("用户结果第 {i} 项缺少 userId")));
                }
                if ids.contains(&id) {
                    return Err(verr("duplicate_stable_identity", format!("用户结果第 {i} 项重复 userId")));
                }
                ids.push(id);
            }
            match ids.len() {
                0 => Err(verr("not_found", "未找到匹配的通讯录用户")),
                1 => Ok(ids.remove(0)),
                n => Err(verr("ambiguous_match", format!("匹配到 {n} 个用户；请提供更精确的姓名"))),
            }
        })
        .await
    }

    async fn contact_user_profile(&self, user_id: &str) -> DtResult<Value> {
        self.contact_step("get_user_info_by_user_ids", json!({ "user_id_list": [user_id] }), |d| {
            smart_user_detail(d, user_id)
        })
        .await
    }

    /// 我自己的通讯录资料（dws `contact +me`）：`{userId, name, mobile, email, org, dept}`。只读。
    pub async fn contact_me(&self) -> ApiResult {
        let op = "contact/get_current_user_profile";
        done(op, self.contact_step("get_current_user_profile", json!({}), smart_whoami).await)
    }

    /// 按姓名查某人的完整资料（dws `contact +lookup`）：先唯一解析 userId，再取详情。返回 `{profile}`。只读。
    pub async fn contact_lookup(&self, name: &str) -> ApiResult {
        let r = async {
            let uid = self.contact_resolve_name(name).await?;
            Ok(json!({ "profile": self.contact_user_profile(&uid).await? }))
        }
        .await;
        done("contact/get_user_info_by_user_ids", r)
    }

    /// 按手机号查某人的完整资料（dws `contact +by-mobile`）。返回 `{profile}`；没人绑定该手机号时报错。只读。
    pub async fn contact_by_mobile(&self, mobile: &str) -> ApiResult {
        let r = async {
            let Some(m) = normalize_mobile(mobile) else {
                return Err(verr(
                    "invalid_mobile",
                    "--mobile 必须是至少 6 位数字的手机号，可包含国家码、空格、连字符或括号",
                ));
            };
            let uid = self
                .contact_step("search_user_by_mobile", json!({ "mobile": m }), |d| {
                    let env = envelope(d)?;
                    let Some(raw) = env.get("result") else {
                        return Err(verr("not_found", "未找到绑定该手机号的通讯录用户"));
                    };
                    let res = match raw {
                        Value::Object(o) if !o.is_empty() => o,
                        _ => return Err(verr("malformed_result", "手机号精确查询 result 必须是非空对象")),
                    };
                    let id = cstr(res, "userId");
                    if id.is_empty() {
                        return Err(verr("missing_stable_identity", "手机号精确查询结果缺少非空 userId"));
                    }
                    for k in ["orgUserName", "openDingTalkId"] {
                        if !opt_str(res, k).2 {
                            return Err(verr("malformed_optional_field", format!("手机号精确查询 {k} 必须是字符串")));
                        }
                    }
                    Ok(id)
                })
                .await?;
            Ok(json!({ "profile": self.contact_user_profile(&uid).await? }))
        }
        .await;
        done("contact/get_user_info_by_user_ids", r)
    }

    /// 按姓名查某人主部门的详情（dws `contact +org`）。返回 `{department}`。只读。
    pub async fn contact_org(&self, name: &str) -> ApiResult {
        let r = async {
            let uid = self.contact_resolve_name(name).await?;
            let dept = smart_primary_dept(&self.contact_user_profile(&uid).await?)?;
            let d = self
                .contact_step("get_dept_info_by_dept_id", json!({ "deptId": dept }), |d| smart_dept_detail(d, dept))
                .await?;
            Ok(json!({ "department": d }))
        }
        .await;
        done("contact/get_dept_info_by_dept_id", r)
    }

    /// 按姓名列出某人主部门的直属成员，不含下级部门（dws `contact +team`）。返回 `{count, members}`。只读。
    pub async fn contact_team(&self, name: &str) -> ApiResult {
        let r = async {
            let uid = self.contact_resolve_name(name).await?;
            let dept = smart_primary_dept(&self.contact_user_profile(&uid).await?)?;
            self.contact_step(
                "get_dept_members_by_deptId",
                json!({ "deptIds": [dept.to_string()] }),
                |d| strict_members(d, "deptUserList"),
            )
            .await
        }
        .await;
        done("contact/get_dept_members_by_deptId", r)
    }

    /// 按名称搜部门并解析唯一 deptId（dws `contact +resolve-dept`）。只读。
    ///
    /// 唯一命中返回 `{resolved: true, deptId, name}`；多个命中返回 `{resolved: false, count, candidates}`；
    /// 没有命中报错。
    pub async fn contact_resolve_dept(&self, name: &str) -> ApiResult {
        let r = async {
            if name.trim().is_empty() {
                return Err(verr("empty_parameter", "--name 不能为空白"));
            }
            let c = self
                .contact_step("search_dept_by_keyword", json!({ "query": name }), smart_dept_candidates)
                .await?;
            match c.as_slice() {
                [] => Err(DtError::validation(format!("没有找到名称包含 {name} 的部门"))),
                [(id, n)] => Ok(json!({ "resolved": true, "deptId": id.to_string(), "name": n })),
                _ => Ok(json!({
                    "resolved": false,
                    "count": c.len(),
                    "candidates": c.iter().map(|(id, n)| json!({ "deptId": id.to_string(), "name": n })).collect::<Vec<_>>(),
                })),
            }
        }
        .await;
        done("contact/search_dept_by_keyword", r)
    }

    /// 按部门名列出部门直属成员（dws `contact +dept-members`）：部门名必须唯一命中，多个命中时列出候选。
    /// 返回 `{count, members}`。只读。
    pub async fn contact_dept_members(&self, dept: &str) -> ApiResult {
        let r = async {
            let kw = dept.trim();
            if kw.is_empty() {
                return Err(verr("empty_parameter", "--dept 不能为空白"));
            }
            let c = self
                .contact_step("search_dept_by_keyword", json!({ "query": kw }), smart_dept_candidates)
                .await?;
            let id = match c.as_slice() {
                [] => return Err(DtError::validation(format!("没找到名字里包含 {kw:?} 的部门；换个更准确的部门名再试"))),
                [(id, _)] => *id,
                _ => {
                    let labels: Vec<String> = c.iter().map(|(id, n)| format!("{n}({id})")).collect();
                    return Err(DtError::validation(format!(
                        "{kw:?} 匹配到 {} 个部门：{}。请用更精确的部门名，或直接用 contact_list_dept_members(deptId)",
                        c.len(),
                        labels.join("、")
                    )));
                }
            };
            self.contact_step(
                "get_dept_members_by_deptId",
                json!({ "deptIds": [id.to_string()] }),
                |d| strict_members(d, "deptUserList"),
            )
            .await
        }
        .await;
        done("contact/get_dept_members_by_deptId", r)
    }
}
