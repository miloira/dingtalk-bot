//! dws `devapp +xxx` 快捷命令（`internal/shortcut/devapp/devapp.go`），产品 `devapp`。
//!
//! 读：严格响应校验（success 终态、业务对象 / 集合、稳定 ID 回显、分页终止证据）+ 投影。
//! 写：dry_run 时只返回请求预览；真实执行后校验回执并按同一稳定 ID 读回验证，
//! 成功时 `data = {action, unifiedAppId, verified: true, resource?}`。
//!
//! dws 里 `+permission-add / +permission-remove / +security-config / +event-unsubscribe /
//! +version-publish` 标记为 unavailable（执行即报错），对应能力由原子命令
//! [`super::app`] 的 `dev_app_permission_add` 等方法提供。
use std::collections::{HashMap, HashSet};

use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::{DtError, DtResult};
use crate::products::oa::common::{done, fail, rerr, verr};

pub(crate) const P: &str = "devapp";
const MAX_READBACK_PAGES: usize = 20;

pub(crate) type Obj = Map<String, Value>;

/// 游标分页（dws `--cursor / --page-size`）。
#[derive(Debug, Clone, Default)]
pub struct DevappCursor {
    /// 游标：首次留空，续翻传上次的 `nextCursor`
    pub cursor: Option<String>,
    /// 单页条数（默认 20，< 1 按 20）
    pub page_size: Option<i64>,
}

/// `devapp +list`
#[derive(Debug, Clone, Default)]
pub struct DevappListOptions {
    /// 应用名称关键词
    pub name: Option<String>,
    /// 按 appKey / clientId 过滤
    pub app_key: Option<String>,
    /// 应用分组 ID
    pub app_group_id: Option<i64>,
    /// 创建人名称关键词
    pub creator: Option<String>,
    /// 机器人名称关键词
    pub robot_name: Option<String>,
    /// 开发类型枚举（不确定时不要传）
    pub develop_type: Option<i64>,
    /// 酷应用过滤枚举（不确定时不要传）
    pub filter_cool_app: Option<i64>,
    /// 排序字段，如 `gmt_modified`
    pub sort_type: Option<String>,
    /// `asc` | `desc`
    pub sort_order: Option<String>,
    pub page: DevappCursor,
}

/// `devapp +update`（至少一项非空）
#[derive(Debug, Clone, Default)]
pub struct DevappUpdateOptions {
    pub unified_app_id: String,
    /// 新的应用名称
    pub name: Option<String>,
    /// 新的应用描述
    pub desc: Option<String>,
    /// 新的应用图标 mediaId
    pub icon_media_id: Option<String>,
}

/// `devapp +webapp-config`（至少一项非空）
#[derive(Debug, Clone, Default)]
pub struct DevappWebappConfigOptions {
    pub unified_app_id: String,
    /// 网页应用生效端 / 页面类型
    pub h5_page_type: Option<String>,
    /// 移动端首页地址
    pub homepage_url: Option<String>,
    /// PC 端首页地址
    pub pc_homepage_url: Option<String>,
    /// 管理后台地址
    pub omp_url: Option<String>,
}

/// `devapp +permission-list`
#[derive(Debug, Clone, Default)]
pub struct DevappPermissionListOptions {
    pub unified_app_id: String,
    /// 权限名、权限点、接口名关键词
    pub keyword: Option<String>,
    /// 精确权限点 scopeValue
    pub scope_value: Option<String>,
    /// `ALL`（默认）| `AUTHED` | `UNAUTHED`（转大写）
    pub auth_status: Option<String>,
    /// `APP` | `SNS`（转大写）
    pub scope_type: Option<String>,
    /// 开发者后台 apiStatus 过滤
    pub api_status: Option<String>,
    pub page: DevappCursor,
}

/// `devapp +robot-config`（至少一项非空配置；布尔开关显式给出也算）
#[derive(Debug, Clone, Default)]
pub struct DevappRobotConfigOptions {
    pub unified_app_id: String,
    /// 机器人名称
    pub name: Option<String>,
    /// 机器人简介
    pub brief: Option<String>,
    /// 机器人描述
    pub desc: Option<String>,
    /// 机器人图标 mediaId
    pub icon_media_id: Option<String>,
    /// 消息回调地址
    pub outgoing_url: Option<String>,
    /// 事件回调地址
    pub event_callback_url: Option<String>,
    /// `HTTPS` | `STREAM` | `AISKILL`（转大写）
    pub mode: Option<String>,
    /// 技能列表
    pub skills: Option<Vec<String>>,
    /// 是否自动添加机器人相关权限
    pub add_scope: Option<bool>,
    /// 回调地址是否关闭 SSL 校验
    pub disable_ssl_verify: Option<bool>,
}

/* ---------------- 响应校验（dws requireDevApp*） ---------------- */

/// 广度优先展开 `content / result / data` 嵌套对象（最多 12 层容器）。
pub(crate) fn containers(data: &Value) -> Vec<&Obj> {
    let Some(root) = data.as_object() else {
        return vec![];
    };
    let mut out = vec![root];
    let mut i = 0;
    while i < out.len() && i < 12 {
        for k in ["content", "result", "data"] {
            if let Some(Value::Object(n)) = out[i].get(k) {
                out.push(n);
            }
        }
        i += 1;
    }
    out
}

fn error_value(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && f != 200.0),
        Value::String(s) => {
            let u = s.trim().to_uppercase();
            !u.is_empty() && u != "0" && u != "200" && u != "OK" && u != "SUCCESS"
        }
        Value::Object(m) => !m.is_empty(),
        Value::Array(a) => !a.is_empty(),
    }
}

pub(crate) fn first_s(m: &Obj, keys: &[&str]) -> String {
    for k in keys {
        if let Some(Value::String(s)) = m.get(*k) {
            if !s.trim().is_empty() {
                return s.trim().to_string();
            }
        }
    }
    String::new()
}

pub(crate) fn op(tool: &str) -> String {
    format!("{P}/{tool}")
}

/// dws `requireDevAppSuccess`。
pub(crate) fn require_success(data: &Value, _op: &str) -> DtResult<()> {
    if data.as_object().is_none_or(|m| m.is_empty()) {
        return Err(rerr(
            "empty_tool_response",
            "服务返回空响应，无法证明操作成功或结果确实为空",
        ));
    }
    let mut found = false;
    for c in containers(data) {
        if let Some(v) = c.get("success") {
            found = true;
            match v {
                Value::Bool(true) => {}
                Value::Bool(false) => {
                    let m = first_s(c, &["errorMsg", "errorMessage", "message"]);
                    return Err(rerr(
                        "remote_failure",
                        if m.is_empty() {
                            "服务明确返回 success=false".to_string()
                        } else {
                            m
                        },
                    ));
                }
                _ => return Err(rerr("malformed_success", "响应 success 字段不是布尔值")),
            }
        }
        for k in ["error", "errorCode", "error_code"] {
            if c.get(k).is_some_and(error_value) {
                return Err(rerr(
                    "conflicting_error",
                    format!("响应 success 与 {k} 错误字段冲突"),
                ));
            }
        }
    }
    if !found {
        return Err(rerr(
            "missing_success",
            "响应缺少 success 布尔终态，无法证明业务成功",
        ));
    }
    Ok(())
}

fn only_envelope(m: &Obj) -> bool {
    m.keys().all(|k| {
        matches!(
            k.as_str(),
            "success"
                | "result"
                | "data"
                | "content"
                | "message"
                | "error"
                | "errorCode"
                | "error_code"
                | "code"
        )
    })
}

/// dws `requireDevAppObject`：最深一层非信封的非空对象。
pub(crate) fn require_object(data: &Value, op: &str) -> DtResult<Obj> {
    require_success(data, op)?;
    let cs = containers(data);
    for c in cs.iter().rev() {
        if c.is_empty() || only_envelope(c) {
            continue;
        }
        return Ok((*c).clone());
    }
    Err(rerr(
        "missing_business_result",
        "响应没有可验证的非空业务对象",
    ))
}

fn require_identity(o: &Obj, expected: &[(&str, &str)]) -> DtResult<()> {
    for (k, want) in expected {
        if want.is_empty() {
            continue;
        }
        let got = first_s(o, &[k]);
        if got.is_empty() {
            return Err(rerr(
                "readback_id_missing",
                format!("读回对象缺少稳定字段 {k}"),
            ));
        }
        if got != *want {
            return Err(rerr(
                "readback_id_mismatch",
                format!("读回对象字段 {k} 与请求目标不一致"),
            ));
        }
    }
    Ok(())
}

/// Go `fmt.Sprint` 的近似（读回字段比较用）。
pub(crate) fn go_sprint(v: &Value) -> String {
    match v {
        Value::Null => "<nil>".into(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => match n.as_f64() {
            Some(f) if f.fract() == 0.0 && f.abs() < 1e21 => format!("{}", f as i64),
            _ => n.to_string(),
        },
        Value::Array(a) => format!(
            "[{}]",
            a.iter().map(go_sprint).collect::<Vec<_>>().join(" ")
        ),
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            format!(
                "map[{}]",
                keys.iter()
                    .map(|k| format!("{k}:{}", go_sprint(&m[*k])))
                    .collect::<Vec<_>>()
                    .join(" ")
            )
        }
    }
}

fn require_field(o: &Obj, key: &str, want: &Value) -> DtResult<()> {
    match o.get(key) {
        None => Err(rerr(
            "readback_field_missing",
            format!("读回对象缺少请求字段 {key}"),
        )),
        Some(got) if go_sprint(got) != go_sprint(want) => Err(rerr(
            "readback_field_mismatch",
            format!("读回对象字段 {key} 与请求值不一致"),
        )),
        _ => Ok(()),
    }
}

fn require_string_field(o: &Obj, want: &str, keys: &[&str]) -> DtResult<()> {
    let got = first_s(o, keys);
    if got.is_empty() {
        return Err(rerr(
            "readback_field_missing",
            format!("读回对象缺少请求字段 {}", keys.join("/")),
        ));
    }
    if got != want {
        return Err(rerr(
            "readback_field_mismatch",
            format!("读回对象字段 {} 与请求值不一致", keys.join("/")),
        ));
    }
    Ok(())
}

/// dws `requireDevAppCollection`：第一个出现的集合键必须是对象数组且每项有稳定 ID。
pub(crate) fn require_collection(
    data: &Value,
    op: &str,
    id_keys: &[&str],
    keys: &[&str],
) -> DtResult<Vec<Obj>> {
    require_success(data, op)?;
    for c in containers(data) {
        for k in keys {
            let Some(v) = c.get(*k) else { continue };
            let Value::Array(a) = v else {
                return Err(rerr(
                    "malformed_collection",
                    format!("响应 {k} 字段不是数组"),
                ));
            };
            let mut out = Vec::with_capacity(a.len());
            for (i, it) in a.iter().enumerate() {
                let Value::Object(m) = it else {
                    return Err(rerr("malformed_item", format!("响应 {k}[{i}] 不是对象")));
                };
                if first_s(m, id_keys).is_empty() {
                    return Err(rerr(
                        "missing_item_id",
                        format!("响应 {k}[{i}] 缺少稳定身份字段"),
                    ));
                }
                out.push(m.clone());
            }
            return Ok(out);
        }
    }
    Err(rerr("missing_collection", "成功响应缺少预期集合字段"))
}

/// 按候选键投影（每个输出键取第一个出现的候选键的值）。
fn project(items: &[Obj], spec: &[(&str, &[&str])]) -> Vec<Obj> {
    items
        .iter()
        .map(|m| {
            let mut row = Obj::new();
            for (out, cands) in spec {
                if let Some(v) = cands.iter().find_map(|k| m.get(*k)) {
                    row.insert((*out).into(), v.clone());
                }
            }
            row
        })
        .collect()
}

pub(crate) fn list_apps(data: &Value) -> DtResult<Vec<Obj>> {
    let raw = require_collection(
        data,
        "devapp/list_dev_app",
        &["unifiedAppId", "unified_app_id"],
        &["list", "items", "apps", "appList"],
    )?;
    Ok(project(
        &raw,
        &[
            ("unifiedAppId", &["unifiedAppId", "unified_app_id"]),
            ("name", &["name", "appName", "app_name"]),
            ("appKey", &["appKey", "clientId", "app_key", "client_id"]),
            ("agentId", &["agentId", "agent_id"]),
            ("status", &["status", "appStatus", "app_status"]),
            (
                "gmtModified",
                &["gmtModified", "gmt_modified", "modifyTime", "modified_time"],
            ),
        ],
    ))
}

fn list_permissions(data: &Value) -> DtResult<Vec<Obj>> {
    let raw = require_collection(
        data,
        "devapp/list_dev_app_permissions",
        &["scopeValue", "scope_value", "permissionCode", "code"],
        &["list", "items", "permissions", "permissionList", "scopes"],
    )?;
    Ok(project(
        &raw,
        &[
            (
                "scopeValue",
                &["scopeValue", "scope_value", "permissionCode", "code"],
            ),
            (
                "scopeName",
                &["scopeName", "scope_name", "permissionName", "name"],
            ),
            ("apiName", &["apiName", "api_name", "interfaceName"]),
            ("authStatus", &["authStatus", "auth_status", "status"]),
            ("scopeType", &["scopeType", "scope_type"]),
        ],
    ))
}

fn list_events(data: &Value) -> DtResult<Vec<Obj>> {
    let raw = require_collection(
        data,
        "devapp/list_dev_app_events",
        &["eventCode", "event_code", "code"],
        &["list", "items", "events", "eventList"],
    )?;
    Ok(project(
        &raw,
        &[
            ("eventCode", &["eventCode", "event_code", "code"]),
            ("eventName", &["eventName", "event_name", "name"]),
            ("status", &["status", "subscribeStatus", "subscribe_status"]),
            (
                "gmtModified",
                &["gmtModified", "gmt_modified", "modifyTime", "modified_time"],
            ),
        ],
    ))
}

fn list_versions(data: &Value) -> DtResult<Vec<Obj>> {
    let raw = require_collection(
        data,
        "devapp/list_dev_app_versions",
        &["versionId", "version_id", "id"],
        &["list", "items", "versions", "versionList"],
    )?;
    Ok(project(
        &raw,
        &[
            ("versionId", &["versionId", "version_id", "id"]),
            ("version", &["version", "versionName", "version_name"]),
            (
                "status",
                &["status", "publishStatus", "publish_status", "versionStatus"],
            ),
            ("desc", &["desc", "description", "remark"]),
            (
                "gmtCreate",
                &["gmtCreate", "gmt_create", "createTime", "create_time"],
            ),
        ],
    ))
}

/// dws `devAppListProjection`：`{count, <key>, hasMore, nextCursor?}`，必须有 hasMore 终止证据。
pub(crate) fn list_projection(data: &Value, key: &str, items: Vec<Obj>, op: &str) -> DtResult<Obj> {
    require_success(data, op)?;
    let mut out = Obj::new();
    out.insert("count".into(), json!(items.len()));
    out.insert(key.into(), json!(items));
    for c in containers(data) {
        let more = c.get("hasMore");
        let cur = c.get("nextCursor");
        if more.is_none() && cur.is_none() {
            continue;
        }
        let Some(more) = more else {
            return Err(rerr(
                "missing_has_more",
                "分页响应只有 nextCursor，缺少 hasMore 终止证据",
            ));
        };
        let Value::Bool(more) = more else {
            return Err(rerr("malformed_has_more", "分页响应 hasMore 不是布尔值"));
        };
        out.insert("hasMore".into(), json!(more));
        if let Some(cur) = cur {
            let Value::String(s) = cur else {
                return Err(rerr("malformed_cursor", "分页响应 nextCursor 不是字符串"));
            };
            if !s.trim().is_empty() {
                out.insert("nextCursor".into(), json!(s.trim()));
            }
        }
        if *more && first_s(&out, &["nextCursor"]).is_empty() {
            return Err(rerr(
                "missing_cursor",
                "分页响应 hasMore=true 但缺少可推进的 nextCursor",
            ));
        }
        return Ok(out);
    }
    Err(rerr("missing_pagination", "分页响应缺少 hasMore 终止证据"))
}

/// dws `applyCursor` / `devAppApplyCursorParams`。
pub(crate) fn apply_cursor(a: &mut Obj, c: &DevappCursor) {
    if let Some(cur) = c.cursor.as_deref().filter(|s| !s.is_empty()) {
        a.insert("cursor".into(), json!(cur));
    }
    let size = c.page_size.filter(|s| *s >= 1).unwrap_or(20);
    a.insert("pageSize".into(), json!(size));
}

/// dws `validatedDevAppValues`：去空白，禁止空值与重复，至少一个。
fn validated_values(values: &[String], flag: &str) -> DtResult<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for raw in values {
        let v = raw.trim();
        if v.is_empty() {
            return Err(verr(format!("{flag} 不能包含空值")));
        }
        if !seen.insert(v.to_string()) {
            return Err(verr(format!("{flag} 不能包含重复值")));
        }
        out.push(v.to_string());
    }
    if out.is_empty() {
        return Err(verr(format!("{flag} 至少需要一个非空值")));
    }
    Ok(out)
}

fn put_some(a: &mut Obj, key: &str, v: &Option<String>) {
    if let Some(s) = v {
        a.insert(key.into(), json!(s));
    }
}

fn mutation(action: &str, app_id: &str, resource: Option<Value>) -> Value {
    let mut m = Obj::new();
    m.insert("action".into(), json!(action));
    m.insert("unifiedAppId".into(), json!(app_id));
    m.insert("verified".into(), json!(true));
    if let Some(r) = resource {
        m.insert("resource".into(), r);
    }
    Value::Object(m)
}

/// 写后校验结果并入 ApiResult：成功替换 `data`，失败保留原始回执。
fn finish(mut r: ApiResult, res: DtResult<Value>) -> ApiResult {
    match res {
        Ok(v) => r.data = Some(v),
        Err(e) => {
            r.ok = false;
            r.error = Some(e.message.clone());
            r.error_code = e.code;
        }
    }
    r
}

fn app_target(app_id: &str) -> Value {
    json!({ "unifiedAppId": app_id })
}

impl DingTalkBot {
    async fn dv_call(&self, tool: &str, args: Value) -> DtResult<Value> {
        self.caller().call(P, tool, args).await
    }

    /// dws `readDevAppObject`：读对象并校验稳定 ID 回显。返回 (原始响应, 业务对象)。
    async fn dv_read_object(
        &self,
        tool: &str,
        args: Value,
        expected: &[(&str, &str)],
    ) -> DtResult<(Value, Obj)> {
        let raw = self.dv_call(tool, args).await?;
        let o = require_object(&raw, &op(tool))?;
        require_identity(&o, expected)?;
        Ok((raw, o))
    }

    async fn dv_output_object(
        &self,
        tool: &str,
        args: Value,
        expected: &[(&str, &str)],
    ) -> ApiResult {
        match self.dv_read_object(tool, args, expected).await {
            Ok((raw, _)) => done(P, tool, raw),
            Err(e) => fail(P, tool, e),
        }
    }

    /// 写：dry_run / 失败 / 重复时直接返回 Err(结果)；成功时校验 success 终态并返回 (结果, 回执)。
    async fn dv_write(
        &self,
        label: &str,
        tool: &str,
        args: Obj,
    ) -> Result<(ApiResult, Value), ApiResult> {
        let to = app_target(&first_s(&args, &["unifiedAppId"]));
        let r = self
            .write(
                WriteMeta::new(label).to(to),
                P,
                tool,
                Ok(Value::Object(args)),
            )
            .await;
        if !r.ok || r.dry_run || r.already_sent {
            return Err(r);
        }
        let raw = r.data.clone().unwrap_or(Value::Null);
        if let Err(e) = require_success(&raw, &op(tool)) {
            return Err(finish(r, Err(e)));
        }
        Ok((r, raw))
    }

    async fn dv_list(
        &self,
        tool: &str,
        args: Obj,
        key: &str,
        proj: fn(&Value) -> DtResult<Vec<Obj>>,
    ) -> ApiResult {
        let r = async {
            let raw = self.dv_call(tool, Value::Object(args)).await?;
            let items = proj(&raw)?;
            list_projection(&raw, key, items, &op(tool))
        }
        .await;
        match r {
            Ok(d) => done(P, tool, Value::Object(d)),
            Err(e) => fail(P, tool, e),
        }
    }

    /* ---------------- 应用主体 ---------------- */

    /// 查询开放平台企业内部应用列表（dws `devapp +list`）。返回 `{count, apps, hasMore, nextCursor?}`。
    pub async fn devapp_list(&self, o: DevappListOptions) -> ApiResult {
        let mut a = Obj::new();
        apply_cursor(&mut a, &o.page);
        put_some(&mut a, "name", &o.name);
        put_some(&mut a, "appKey", &o.app_key);
        if let Some(v) = o.app_group_id {
            a.insert("appGroupId".into(), json!(v));
        }
        put_some(&mut a, "creator", &o.creator);
        put_some(&mut a, "robotName", &o.robot_name);
        if let Some(v) = o.develop_type {
            a.insert("developType".into(), json!(v));
        }
        if let Some(v) = o.filter_cool_app {
            a.insert("filterCoolApp".into(), json!(v));
        }
        put_some(&mut a, "sortType", &o.sort_type);
        put_some(&mut a, "sortOrder", &o.sort_order);
        self.dv_list("list_dev_app", a, "apps", list_apps).await
    }

    /// 查询开放平台企业内部应用详情（dws `devapp +get`）。返回原始响应（已校验 unifiedAppId 回显）。
    pub async fn devapp_get(&self, unified_app_id: &str) -> ApiResult {
        self.dv_output_object(
            "get_dev_app",
            app_target(unified_app_id),
            &[("unifiedAppId", unified_app_id)],
        )
        .await
    }

    /// 创建开放平台企业内部应用（dws `devapp +create`）。创建后按回执的 unifiedAppId 读回校验名称等字段。
    pub async fn devapp_create(
        &self,
        name: &str,
        desc: Option<&str>,
        icon_media_id: Option<&str>,
    ) -> ApiResult {
        let tool = "create_dev_app";
        let mut a = Obj::new();
        a.insert("name".into(), json!(name));
        put_some(&mut a, "desc", &desc.map(String::from));
        put_some(&mut a, "iconMediaId", &icon_media_id.map(String::from));
        let (r, receipt) = match self.dv_write("创建开放平台应用", tool, a).await {
            Ok(x) => x,
            Err(r) => return r,
        };
        let res = async {
            let created = require_object(&receipt, &op(tool))?;
            let app_id = first_s(&created, &["unifiedAppId", "unified_app_id"]);
            if app_id.is_empty() {
                return Err(rerr(
                    "missing_resource_id",
                    "创建回执缺少 unifiedAppId，无法绑定精确读回",
                ));
            }
            let (_, res) = self
                .dv_read_object(
                    "get_dev_app",
                    app_target(&app_id),
                    &[("unifiedAppId", &app_id)],
                )
                .await?;
            require_string_field(&res, name, &["name", "appName"])?;
            if let Some(d) = desc {
                require_string_field(&res, d, &["desc", "description"])?;
            }
            if let Some(i) = icon_media_id {
                require_string_field(&res, i, &["iconMediaId", "icon"])?;
            }
            Ok(mutation("create", &app_id, Some(Value::Object(res))))
        }
        .await;
        finish(r, res)
    }

    /// 修改开放平台企业内部应用基础信息（dws `devapp +update`），写后读回校验。
    pub async fn devapp_update(&self, o: DevappUpdateOptions) -> ApiResult {
        let tool = "update_dev_app";
        if ![&o.name, &o.desc, &o.icon_media_id]
            .iter()
            .any(|v| v.as_deref().is_some_and(|s| !s.is_empty()))
        {
            return fail(
                P,
                tool,
                verr("至少提供一项待更新字段：--name、--desc 或 --icon-media-id"),
            );
        }
        let app_id = o.unified_app_id.clone();
        let mut a = Obj::new();
        a.insert("unifiedAppId".into(), json!(app_id));
        put_some(&mut a, "name", &o.name);
        put_some(&mut a, "desc", &o.desc);
        put_some(&mut a, "iconMediaId", &o.icon_media_id);
        let (r, _) = match self.dv_write("修改开放平台应用", tool, a).await {
            Ok(x) => x,
            Err(r) => return r,
        };
        let res = async {
            let (_, res) = self
                .dv_read_object(
                    "get_dev_app",
                    app_target(&app_id),
                    &[("unifiedAppId", &app_id)],
                )
                .await?;
            for (v, keys) in [
                (&o.name, &["name", "appName"][..]),
                (&o.desc, &["desc", "description"][..]),
                (&o.icon_media_id, &["iconMediaId", "icon"][..]),
            ] {
                if let Some(v) = v {
                    require_string_field(&res, v, keys)?;
                }
            }
            Ok(mutation("update", &app_id, Some(Value::Object(res))))
        }
        .await;
        finish(r, res)
    }

    /// 删除开放平台企业内部应用（dws `devapp +delete`，不可逆）。
    ///
    /// 删除前读回取 appKey（缺失则拒绝删除）；删除后按 appKey 分页列表确认目标已不存在。
    pub async fn devapp_delete(&self, unified_app_id: &str) -> ApiResult {
        let tool = "delete_dev_app";
        let app_id = unified_app_id.to_string();
        let mut a = Obj::new();
        a.insert("unifiedAppId".into(), json!(app_id));
        let mut app_key = String::new();
        if !self.options().dry_run {
            match self
                .dv_read_object(
                    "get_dev_app",
                    app_target(&app_id),
                    &[("unifiedAppId", &app_id)],
                )
                .await
            {
                Ok((_, existing)) => app_key = first_s(&existing, &["appKey", "clientId"]),
                Err(e) => return fail(P, "get_dev_app", e),
            }
            if app_key.is_empty() {
                return fail(
                    P,
                    "get_dev_app",
                    rerr(
                        "missing_readback_selector",
                        "删除前读回缺少 appKey，拒绝进入不可逆写入",
                    ),
                );
            }
        }
        let (r, _) = match self.dv_write("删除开放平台应用", tool, a).await {
            Ok(x) => x,
            Err(r) => return r,
        };
        let res = self.dv_verify_deleted(&app_id, &app_key).await;
        finish(r, res.map(|_| mutation("delete", &app_id, None)))
    }

    async fn dv_verify_deleted(&self, app_id: &str, app_key: &str) -> DtResult<()> {
        let mut cursor = String::new();
        let mut seen = HashSet::new();
        for _ in 0..MAX_READBACK_PAGES {
            let mut a = Obj::new();
            a.insert("appKey".into(), json!(app_key));
            a.insert("pageSize".into(), json!(20));
            if !cursor.is_empty() {
                a.insert("cursor".into(), json!(cursor));
            }
            let raw = self.dv_call("list_dev_app", Value::Object(a)).await?;
            let apps = list_apps(&raw)?;
            if apps.iter().any(|x| first_s(x, &["unifiedAppId"]) == app_id) {
                return Err(rerr(
                    "delete_readback_present",
                    "删除后精确列表读回仍包含目标应用",
                ));
            }
            let p = list_projection(&raw, "apps", apps, "devapp/list_dev_app")?;
            if p.get("hasMore") != Some(&Value::Bool(true)) {
                return Ok(());
            }
            let next = first_s(&p, &["nextCursor"]);
            if next.is_empty() || next == cursor || !seen.insert(next.clone()) {
                return Err(rerr("cursor_stall", "删除后排除查询的分页游标未推进"));
            }
            cursor = next;
        }
        Err(rerr(
            "page_limit",
            "删除后排除查询达到页数上限，无法证明目标已不存在",
        ))
    }

    async fn dv_change_status(
        &self,
        label: &str,
        tool: &str,
        action: &str,
        want: &str,
        app_id: &str,
    ) -> ApiResult {
        let mut a = Obj::new();
        a.insert("unifiedAppId".into(), json!(app_id));
        let (r, _) = match self.dv_write(label, tool, a).await {
            Ok(x) => x,
            Err(r) => return r,
        };
        let res = async {
            let (_, res) = self
                .dv_read_object(
                    "get_dev_app",
                    app_target(app_id),
                    &[("unifiedAppId", app_id)],
                )
                .await?;
            require_string_field(&res, want, &["appStatus", "status"])?;
            Ok(mutation(action, app_id, Some(Value::Object(res))))
        }
        .await;
        finish(r, res)
    }

    /// 启用开放平台企业内部应用（dws `devapp +enable`），读回状态须为 `normal`。
    pub async fn devapp_enable(&self, unified_app_id: &str) -> ApiResult {
        self.dv_change_status(
            "启用开放平台应用",
            "enable_dev_app",
            "enable",
            "normal",
            unified_app_id,
        )
        .await
    }

    /// 停用开放平台企业内部应用（dws `devapp +disable`），读回状态须为 `disabled`。
    pub async fn devapp_disable(&self, unified_app_id: &str) -> ApiResult {
        self.dv_change_status(
            "停用开放平台应用",
            "disable_dev_app",
            "disable",
            "disabled",
            unified_app_id,
        )
        .await
    }

    /// 读取开放平台应用凭证（dws `devapp +credentials-get`）。返回凭证对象（含密钥，注意不要外泄）。
    pub async fn devapp_credentials_get(&self, unified_app_id: &str) -> ApiResult {
        let tool = "get_dev_app_credentials";
        let r = async {
            let (_, c) = self
                .dv_read_object(
                    tool,
                    app_target(unified_app_id),
                    &[("unifiedAppId", unified_app_id)],
                )
                .await?;
            if first_s(&c, &["appKey", "clientId"]).is_empty() {
                return Err(rerr(
                    "missing_client_id",
                    "凭证响应缺少非空 appKey/clientId",
                ));
            }
            if first_s(&c, &["appSecret", "clientSecret", "secret"]).is_empty() {
                return Err(rerr(
                    "missing_client_secret",
                    "凭证响应缺少非空 appSecret/clientSecret",
                ));
            }
            Ok::<_, DtError>(Value::Object(c))
        }
        .await;
        match r {
            Ok(d) => done(P, tool, d),
            Err(e) => fail(P, tool, e),
        }
    }

    /* ---------------- 网页应用 ---------------- */

    /// 查询网页应用配置（dws `devapp +webapp-get`）。
    pub async fn devapp_webapp_get(&self, unified_app_id: &str) -> ApiResult {
        self.dv_output_object(
            "get_extension_webapp_config",
            app_target(unified_app_id),
            &[("unifiedAppId", unified_app_id)],
        )
        .await
    }

    /// 配置网页应用（dws `devapp +webapp-config`），写后读回逐项校验。
    pub async fn devapp_webapp_config(&self, o: DevappWebappConfigOptions) -> ApiResult {
        let tool = "set_extension_webapp_config";
        let fields = [
            (&o.h5_page_type, "h5PageType"),
            (&o.homepage_url, "homepageUrl"),
            (&o.pc_homepage_url, "pcHomepageUrl"),
            (&o.omp_url, "ompUrl"),
        ];
        if !fields
            .iter()
            .any(|(v, _)| v.as_deref().is_some_and(|s| !s.is_empty()))
        {
            return fail(P, tool, verr("至少提供一项网页应用配置：--h5-page-type、--homepage-url、--pc-homepage-url 或 --omp-url"));
        }
        let app_id = o.unified_app_id.clone();
        let mut a = Obj::new();
        a.insert("unifiedAppId".into(), json!(app_id));
        for (v, k) in &fields {
            put_some(&mut a, k, v);
        }
        let (r, _) = match self.dv_write("配置网页应用", tool, a).await {
            Ok(x) => x,
            Err(r) => return r,
        };
        let res = async {
            let (_, res) = self
                .dv_read_object(
                    "get_extension_webapp_config",
                    app_target(&app_id),
                    &[("unifiedAppId", &app_id)],
                )
                .await?;
            for (v, k) in &fields {
                if let Some(v) = v {
                    require_string_field(&res, v, &[k])?;
                }
            }
            Ok(mutation("webapp_config", &app_id, Some(Value::Object(res))))
        }
        .await;
        finish(r, res)
    }

    /* ---------------- 权限 ---------------- */

    /// 查询应用权限点（dws `devapp +permission-list`）。返回 `{count, permissions, hasMore, nextCursor?}`。
    pub async fn devapp_permission_list(&self, o: DevappPermissionListOptions) -> ApiResult {
        let mut a = Obj::new();
        a.insert("unifiedAppId".into(), json!(o.unified_app_id));
        put_some(&mut a, "keyword", &o.keyword);
        put_some(&mut a, "scopeValue", &o.scope_value);
        let auth = o
            .auth_status
            .clone()
            .unwrap_or_else(|| "ALL".into())
            .to_uppercase();
        if !auth.is_empty() {
            a.insert("authStatus".into(), json!(auth));
        }
        if let Some(t) = &o.scope_type {
            a.insert("scopeType".into(), json!(t.to_uppercase()));
        }
        put_some(&mut a, "apiStatus", &o.api_status);
        apply_cursor(&mut a, &o.page);
        self.dv_list(
            "list_dev_app_permissions",
            a,
            "permissions",
            list_permissions,
        )
        .await
    }

    /* ---------------- 成员 ---------------- */

    /// 查询应用成员（dws `devapp +member-list`）。`user_id` 在本地精确筛选。返回 `{count, members}`。
    pub async fn devapp_member_list(
        &self,
        unified_app_id: &str,
        user_id: Option<&str>,
    ) -> ApiResult {
        let tool = "list_dev_app_members";
        let r = async {
            let members = self.dv_members(unified_app_id).await?;
            let want = user_id.unwrap_or("").trim();
            let out: Vec<Obj> = members
                .into_iter()
                .filter(|m| want.is_empty() || first_s(m, &["userId", "user_id"]) == want)
                .collect();
            Ok::<_, DtError>(json!({ "count": out.len(), "members": out }))
        }
        .await;
        match r {
            Ok(d) => done(P, tool, d),
            Err(e) => fail(P, tool, e),
        }
    }

    async fn dv_members(&self, app_id: &str) -> DtResult<Vec<Obj>> {
        let raw = self
            .dv_call("list_dev_app_members", app_target(app_id))
            .await?;
        require_collection(
            &raw,
            "devapp/list_dev_app_members",
            &["userId", "user_id"],
            &["members", "items", "list"],
        )
    }

    async fn dv_verify_members(
        &self,
        app_id: &str,
        user_ids: &[String],
        member_type: &str,
        present: bool,
    ) -> DtResult<()> {
        let members = self.dv_members(app_id).await?;
        let want: HashSet<&str> = user_ids.iter().map(String::as_str).collect();
        let mut found: HashMap<String, usize> = HashMap::new();
        for m in &members {
            let uid = first_s(m, &["userId", "user_id"]);
            if !want.contains(uid.as_str()) {
                continue;
            }
            let n = found.entry(uid).or_insert(0);
            *n += 1;
            if *n > 1 {
                return Err(rerr(
                    "duplicate_readback_identity",
                    "成员读回包含重复稳定 userId，无法证明唯一终态",
                ));
            }
            if present {
                require_string_field(m, member_type, &["memberType", "member_type"])?;
            }
        }
        for u in user_ids {
            let n = found.get(u).copied().unwrap_or(0);
            if present && n != 1 {
                return Err(rerr(
                    "member_readback_missing",
                    "添加后成员列表未精确包含全部目标 userId",
                ));
            }
            if !present && n != 0 {
                return Err(rerr(
                    "member_remove_readback_present",
                    "移除后成员列表仍包含目标 userId",
                ));
            }
        }
        Ok(())
    }

    async fn dv_member_change(
        &self,
        add: bool,
        app_id: &str,
        user_ids: &[String],
        member_type: &str,
    ) -> ApiResult {
        let tool = if add {
            "add_dev_app_members"
        } else {
            "remove_dev_app_members"
        };
        let ids = match validated_values(user_ids, "--user-ids") {
            Ok(v) => v,
            Err(e) => return fail(P, tool, e),
        };
        let mt = member_type.trim().to_string();
        if mt.is_empty() {
            return fail(P, tool, verr("--member-type 不能为空"));
        }
        let mut a = Obj::new();
        a.insert("unifiedAppId".into(), json!(app_id));
        a.insert("userIds".into(), json!(ids));
        a.insert("memberType".into(), json!(mt));
        let label = if add {
            "添加应用成员"
        } else {
            "移除应用成员"
        };
        let (r, _) = match self.dv_write(label, tool, a).await {
            Ok(x) => x,
            Err(r) => return r,
        };
        let res = self.dv_verify_members(app_id, &ids, &mt, add).await;
        let action = if add { "member_add" } else { "member_remove" };
        finish(
            r,
            res.map(|_| {
                mutation(
                    action,
                    app_id,
                    Some(json!({ "count": ids.len(), "memberType": mt })),
                )
            }),
        )
    }

    /// 添加应用成员（dws `devapp +member-add`）。`user_ids` 不能为空、不能重复；写后读回确认全部存在。
    pub async fn devapp_member_add(
        &self,
        unified_app_id: &str,
        user_ids: &[String],
        member_type: &str,
    ) -> ApiResult {
        self.dv_member_change(true, unified_app_id, user_ids, member_type)
            .await
    }

    /// 移除应用成员（dws `devapp +member-remove`）。写后读回确认全部已移除。
    pub async fn devapp_member_remove(
        &self,
        unified_app_id: &str,
        user_ids: &[String],
        member_type: &str,
    ) -> ApiResult {
        self.dv_member_change(false, unified_app_id, user_ids, member_type)
            .await
    }

    /* ---------------- 机器人 ---------------- */

    /// 查询应用机器人配置（dws `devapp +robot-get`）。
    pub async fn devapp_robot_get(&self, unified_app_id: &str) -> ApiResult {
        self.dv_output_object(
            "get_extension_robot_config",
            app_target(unified_app_id),
            &[("unifiedAppId", unified_app_id)],
        )
        .await
    }

    /// 创建或更新应用机器人配置（dws `devapp +robot-config`，upsert），写后读回逐项校验。
    pub async fn devapp_robot_config(&self, o: DevappRobotConfigOptions) -> ApiResult {
        let tool = "set_extension_robot_config";
        let strs = [
            (&o.name, "name", &["name"][..]),
            (&o.brief, "brief", &["brief"][..]),
            (&o.desc, "desc", &["desc", "description"][..]),
            (&o.icon_media_id, "iconMediaId", &["iconMediaId"][..]),
            (&o.outgoing_url, "outgoingUrl", &["outgoingUrl"][..]),
            (
                &o.event_callback_url,
                "eventCallbackUrl",
                &["eventCallbackUrl"][..],
            ),
        ];
        let any = strs
            .iter()
            .any(|(v, _, _)| v.as_deref().is_some_and(|s| !s.trim().is_empty()))
            || o.mode.as_deref().is_some_and(|s| !s.trim().is_empty())
            || o.skills.as_ref().is_some_and(|s| !s.is_empty())
            || o.add_scope.is_some()
            || o.disable_ssl_verify.is_some();
        if !any {
            return fail(P, tool, verr("至少提供一项非空机器人配置"));
        }
        let mode = o.mode.as_ref().map(|m| m.to_uppercase());
        if let Some(m) = &mode {
            if !["HTTPS", "STREAM", "AISKILL"].contains(&m.as_str()) {
                return fail(P, tool, verr("--mode 仅支持 HTTPS / STREAM / AISKILL"));
            }
        }
        let app_id = o.unified_app_id.clone();
        let mut a = Obj::new();
        a.insert("unifiedAppId".into(), json!(app_id));
        for (v, k, _) in &strs {
            put_some(&mut a, k, v);
        }
        put_some(&mut a, "mode", &mode);
        if let Some(s) = &o.skills {
            a.insert("skills".into(), json!(s));
        }
        if let Some(b) = o.add_scope {
            a.insert("addScope".into(), json!(b));
        }
        if let Some(b) = o.disable_ssl_verify {
            a.insert("disableSSLVerify".into(), json!(b));
        }
        let (r, _) = match self.dv_write("配置应用机器人", tool, a).await {
            Ok(x) => x,
            Err(r) => return r,
        };
        let res = async {
            let (_, res) = self
                .dv_read_object(
                    "get_extension_robot_config",
                    app_target(&app_id),
                    &[("unifiedAppId", &app_id)],
                )
                .await?;
            for (v, _, keys) in &strs {
                if let Some(v) = v {
                    require_string_field(&res, v, keys)?;
                }
            }
            if let Some(m) = &mode {
                require_string_field(&res, m, &["mode"])?;
            }
            if let Some(b) = o.add_scope {
                require_field(&res, "addScope", &json!(b))?;
            }
            if let Some(b) = o.disable_ssl_verify {
                require_field(&res, "disableSSLVerify", &json!(b))?;
            }
            if let Some(s) = &o.skills {
                require_field(&res, "skills", &json!(s))?;
            }
            Ok(mutation("robot_config", &app_id, Some(Value::Object(res))))
        }
        .await;
        finish(r, res)
    }

    async fn dv_robot_status(
        &self,
        label: &str,
        tool: &str,
        action: &str,
        want: &str,
        app_id: &str,
    ) -> ApiResult {
        let mut a = Obj::new();
        a.insert("unifiedAppId".into(), json!(app_id));
        let (r, _) = match self.dv_write(label, tool, a).await {
            Ok(x) => x,
            Err(r) => return r,
        };
        let res = async {
            let (_, res) = self
                .dv_read_object(
                    "get_extension_robot_config",
                    app_target(app_id),
                    &[("unifiedAppId", app_id)],
                )
                .await?;
            let got = first_s(&res, &["robotStatus", "robot_status", "status"]).to_uppercase();
            if got.is_empty() {
                return Err(rerr(
                    "readback_status_missing",
                    "机器人状态读回缺少 robotStatus",
                ));
            }
            if got != want {
                return Err(rerr(
                    "readback_status_mismatch",
                    format!("机器人状态读回为 {got}，预期 {want}"),
                ));
            }
            Ok(mutation(action, app_id, Some(Value::Object(res))))
        }
        .await;
        finish(r, res)
    }

    /// 启用应用机器人（dws `devapp +robot-enable`），读回 robotStatus 须为 `ONLINE`。
    pub async fn devapp_robot_enable(&self, unified_app_id: &str) -> ApiResult {
        self.dv_robot_status(
            "启用应用机器人",
            "enable_dev_app_robot",
            "robot_enable",
            "ONLINE",
            unified_app_id,
        )
        .await
    }

    /// 停用应用机器人（dws `devapp +robot-disable`），读回 robotStatus 须为 `UNCONFIGURED`。
    pub async fn devapp_robot_disable(&self, unified_app_id: &str) -> ApiResult {
        self.dv_robot_status(
            "停用应用机器人",
            "disable_dev_app_robot",
            "robot_disable",
            "UNCONFIGURED",
            unified_app_id,
        )
        .await
    }

    /* ---------------- 事件订阅 ---------------- */

    /// 查询应用已订阅事件（dws `devapp +event-list`）。返回 `{count, events, hasMore, nextCursor?}`。
    pub async fn devapp_event_list(
        &self,
        unified_app_id: &str,
        keyword: Option<&str>,
        page: DevappCursor,
    ) -> ApiResult {
        let mut a = Obj::new();
        a.insert("unifiedAppId".into(), json!(unified_app_id));
        put_some(&mut a, "keyword", &keyword.map(String::from));
        apply_cursor(&mut a, &page);
        self.dv_list("list_dev_app_events", a, "events", list_events)
            .await
    }

    /// 订阅应用事件（dws `devapp +event-subscribe`）。写后最多 20 页（100 条/页）读回确认全部 eventCode。
    pub async fn devapp_event_subscribe(
        &self,
        unified_app_id: &str,
        event_codes: &[String],
    ) -> ApiResult {
        let tool = "subscribe_dev_app_events";
        let codes = match validated_values(event_codes, "--event-codes") {
            Ok(v) => v,
            Err(e) => return fail(P, tool, e),
        };
        let mut a = Obj::new();
        a.insert("unifiedAppId".into(), json!(unified_app_id));
        a.insert("eventCodes".into(), json!(codes));
        let (r, _) = match self.dv_write("订阅应用事件", tool, a).await {
            Ok(x) => x,
            Err(r) => return r,
        };
        let res = self.dv_verify_events(unified_app_id, &codes).await;
        finish(
            r,
            res.map(|_| {
                mutation(
                    "event_subscribe",
                    unified_app_id,
                    Some(json!({ "eventCodes": codes })),
                )
            }),
        )
    }

    async fn dv_verify_events(&self, app_id: &str, codes: &[String]) -> DtResult<()> {
        let want: HashSet<&str> = codes.iter().map(String::as_str).collect();
        let mut found: HashSet<String> = HashSet::new();
        let mut cursor = String::new();
        let mut seen = HashSet::new();
        let op = "devapp/list_dev_app_events";
        for _ in 0..MAX_READBACK_PAGES {
            let mut a = Obj::new();
            a.insert("unifiedAppId".into(), json!(app_id));
            a.insert("pageSize".into(), json!(100));
            if !cursor.is_empty() {
                a.insert("cursor".into(), json!(cursor));
            }
            let raw = self
                .dv_call("list_dev_app_events", Value::Object(a))
                .await?;
            let events = list_events(&raw)?;
            for e in &events {
                let c = first_s(e, &["eventCode"]);
                if want.contains(c.as_str()) {
                    found.insert(c);
                }
            }
            if found.len() == want.len() {
                return Ok(());
            }
            let p = list_projection(&raw, "events", events, op)?;
            if p.get("hasMore") != Some(&Value::Bool(true)) {
                return Err(rerr(
                    "subscription_readback_missing",
                    "事件订阅终态读回缺少请求的 eventCode",
                ));
            }
            let next = first_s(&p, &["nextCursor"]);
            if next.is_empty() || next == cursor || !seen.insert(next.clone()) {
                return Err(rerr("cursor_stall", "事件订阅读回游标未推进"));
            }
            cursor = next;
        }
        Err(rerr(
            "readback_page_limit",
            "事件订阅读回超过有界页数，无法证明全部事件已订阅",
        ))
    }

    /* ---------------- 版本 ---------------- */

    /// 创建应用版本（dws `devapp +version-create`）。按回执 versionId 读回版本详情校验。
    pub async fn devapp_version_create(
        &self,
        unified_app_id: &str,
        version: Option<&str>,
        desc: Option<&str>,
    ) -> ApiResult {
        let tool = "create_dev_app_version";
        let app_id = unified_app_id;
        let mut a = Obj::new();
        a.insert("unifiedAppId".into(), json!(app_id));
        put_some(&mut a, "version", &version.map(String::from));
        put_some(&mut a, "desc", &desc.map(String::from));
        let (r, receipt) = match self.dv_write("创建应用版本", tool, a).await {
            Ok(x) => x,
            Err(r) => return r,
        };
        let res = async {
            let created = require_object(&receipt, &op(tool))?;
            let vid = first_s(&created, &["versionId", "version_id", "id"]);
            if vid.is_empty() {
                return Err(rerr("missing_version_id", "创建版本回执缺少稳定 versionId"));
            }
            let (_, res) = self
                .dv_read_object(
                    "get_dev_app_version_detail",
                    json!({ "unifiedAppId": app_id, "versionId": vid }),
                    &[("unifiedAppId", app_id), ("versionId", &vid)],
                )
                .await?;
            if let Some(v) = version {
                require_string_field(&res, v, &["version", "versionName"])?;
            }
            if let Some(d) = desc {
                require_string_field(&res, d, &["desc", "description", "remark"])?;
            }
            Ok(mutation("version_create", app_id, Some(Value::Object(res))))
        }
        .await;
        finish(r, res)
    }

    /// 查询应用版本列表（dws `devapp +version-list`）。返回 `{count, versions, hasMore, nextCursor?}`。
    pub async fn devapp_version_list(&self, unified_app_id: &str, page: DevappCursor) -> ApiResult {
        let mut a = Obj::new();
        a.insert("unifiedAppId".into(), json!(unified_app_id));
        apply_cursor(&mut a, &page);
        self.dv_list("list_dev_app_versions", a, "versions", list_versions)
            .await
    }

    /// 查询应用版本详情（dws `devapp +version-get`）。
    pub async fn devapp_version_get(&self, unified_app_id: &str, version_id: &str) -> ApiResult {
        self.dv_output_object(
            "get_dev_app_version_detail",
            json!({ "unifiedAppId": unified_app_id, "versionId": version_id }),
            &[("unifiedAppId", unified_app_id), ("versionId", version_id)],
        )
        .await
    }

    /// 检查版本发布审批要求（dws `devapp +version-check-approval`）：
    /// `publish_dev_app_version` + `precheckOnly=true`，只预检不发布。
    pub async fn devapp_version_check_approval(
        &self,
        unified_app_id: &str,
        version_id: &str,
    ) -> ApiResult {
        self.dv_output_object(
            "publish_dev_app_version",
            json!({ "unifiedAppId": unified_app_id, "versionId": version_id, "precheckOnly": true }),
            &[("unifiedAppId", unified_app_id), ("versionId", version_id)],
        )
        .await
    }

    /// 查询版本发布 / 审批状态（dws `devapp +version-status`）。
    pub async fn devapp_version_status(&self, unified_app_id: &str, version_id: &str) -> ApiResult {
        self.dv_output_object(
            "get_dev_app_version_status",
            json!({ "unifiedAppId": unified_app_id, "versionId": version_id }),
            &[("unifiedAppId", unified_app_id), ("versionId", version_id)],
        )
        .await
    }
}
