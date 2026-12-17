//! dws `dev app ...` 原子命令（`internal/helpers/devapp*.go`），产品 `devapp`。
//!
//! 参数映射与 dws LeafSpec 一致：字符串去空白、空值不传；列表参数支持逗号 / 分号分隔或 JSON 数组；
//! 列表类命令带 `cursor` / `pageSize`（默认 20）。结果原样透传（dws 的 CLI 展示归一化、
//! pretty 注解与 nextSteps 提示不移植）。写操作走 [`crate::DingTalkBot::write`]（受 dry_run 控制）。
//!
//! `dev app scope get / set` 远端工具名分别是 `get_dev_app_visible_scope` / `update_dev_app_visible_scope`
//! （dws `devAppRemoteTool`）。
use serde_json::{json, Value};

use super::shortcuts::{apply_cursor, DevappCursor, Obj, P};
use crate::bot::{ApiResult, WriteMeta};
use crate::dingtalk::DtResult;
use crate::products::oa::common::{fail, verr};

/// `dev app list`
#[derive(Debug, Clone, Default)]
pub struct DevAppListOptions {
    /// 应用名称关键词（dws 别名 `--keyword`）
    pub name: Option<String>,
    pub app_key: Option<String>,
    pub app_group_id: Option<i64>,
    pub creator: Option<String>,
    pub robot_name: Option<String>,
    pub develop_type: Option<i64>,
    pub filter_cool_app: Option<i64>,
    pub sort_type: Option<String>,
    pub sort_order: Option<String>,
    pub page: DevappCursor,
}

/// `dev app scope set`（至少一项可见范围或显式 `is_hidden`）
#[derive(Debug, Clone, Default)]
pub struct DevAppScopeSetOptions {
    pub unified_app_id: String,
    /// 部门可见范围（逗号 / 分号分隔或 JSON 数组）
    pub dept_visible_scopes: Option<String>,
    /// 人员可见范围
    pub user_visible_scopes: Option<String>,
    /// 角色可见范围
    pub role_visible_scopes: Option<String>,
    /// 动态群组可见范围
    pub dynamic_group_scopes: Option<String>,
    /// 是否隐藏
    pub is_hidden: Option<bool>,
    /// 只生成计划不执行
    pub precheck_only: Option<bool>,
    /// 设置后直接提交发布
    pub publish: Option<bool>,
}

/// `dev app permission list`
#[derive(Debug, Clone, Default)]
pub struct DevAppPermissionListOptions {
    pub unified_app_id: String,
    pub keyword: Option<String>,
    pub scope_value: Option<String>,
    /// 默认 `ALL`，转大写
    pub auth_status: Option<String>,
    /// 转大写
    pub scope_type: Option<String>,
    pub api_status: Option<String>,
    pub page: DevappCursor,
}

/// `dev app security config`（三项列表至少一项非空；整组覆盖）
#[derive(Debug, Clone, Default)]
pub struct DevAppSecurityConfigOptions {
    pub unified_app_id: String,
    /// 出口 IP 白名单（逗号 / 分号分隔或 JSON 数组）
    pub ip_whitelist: Option<String>,
    /// 登录重定向 URL
    pub redirect_urls: Option<String>,
    /// 端内免登地址
    pub sso_urls: Option<String>,
}

/// `dev app robot submit`
#[derive(Debug, Clone, Default)]
pub struct DevAppRobotSubmitOptions {
    /// 应用名称（必填）
    pub name: String,
    /// 机器人名称（必填）
    pub robot_name: String,
    /// 描述（必填）
    pub desc: String,
    /// 图标 mediaId（缺省传空串，服务端用默认图标）
    pub icon_media_id: Option<String>,
    /// 预览图 mediaId（缺省传空串）
    pub preview_media_id: Option<String>,
    /// 失败重试时复用的 taskId
    pub task_id: Option<String>,
}

/// `dev app robot config`
#[derive(Debug, Clone, Default)]
pub struct DevAppRobotConfigOptions {
    pub unified_app_id: String,
    pub name: Option<String>,
    pub brief: Option<String>,
    pub desc: Option<String>,
    pub icon_media_id: Option<String>,
    pub outgoing_url: Option<String>,
    pub event_callback_url: Option<String>,
    /// `HTTPS` | `STREAM` | `AISKILL`
    pub mode: Option<String>,
    /// 技能列表（逗号 / 分号分隔）
    pub skills: Option<String>,
    pub add_scope: Option<bool>,
    pub disable_ssl_verify: Option<bool>,
    /// 名称国际化 JSON 对象，如 `{"en_US":"Bot"}`
    pub i18n_name: Option<String>,
    pub i18n_brief: Option<String>,
    pub i18n_description: Option<String>,
}

/// `dev app version publish`
#[derive(Debug, Clone, Default)]
pub struct DevAppVersionPublishOptions {
    pub unified_app_id: String,
    pub version_id: String,
    /// 灰度选人模式下指定审批人 userId
    pub approver_user_id: Option<String>,
    /// 确认发布包含高敏权限的版本
    pub confirmed_sensitive: Option<bool>,
}

/* ---------------- 参数工具（dws LeafFlag Trim / OmitEmpty / Transform） ---------------- */

fn trimmed(v: Option<&str>) -> Option<String> {
    v.map(str::trim).filter(|s| !s.is_empty()).map(String::from)
}

fn put_t(a: &mut Obj, key: &str, v: Option<&str>) {
    if let Some(s) = trimmed(v) {
        a.insert(key.into(), json!(s));
    }
}

fn req(a: &mut Obj, key: &str, v: &str, flag: &str) -> DtResult<()> {
    match trimmed(Some(v)) {
        Some(s) => {
            a.insert(key.into(), json!(s));
            Ok(())
        }
        None => Err(verr(format!("--{flag} 为必填"))),
    }
}

/// dws `splitDevAppList`：分号视同逗号，去空白去空项。
pub(crate) fn split_list(raw: &str) -> Vec<String> {
    raw.trim()
        .replace(';', ",")
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// dws `transformDevAppListParam`：JSON 数组（字符串 / 数字）或逗号分隔；空返回 None。
pub(crate) fn list_param(raw: &str) -> DtResult<Option<Vec<String>>> {
    let raw = raw.trim();
    if raw.starts_with('[') {
        let items: Vec<Value> = serde_json::from_str(raw)
            .map_err(|e| verr(format!("list must be CSV or a JSON array: {e}")))?;
        let mut out = Vec::new();
        for it in items {
            match it {
                Value::String(s) => {
                    if !s.trim().is_empty() {
                        out.push(s.trim().to_string());
                    }
                }
                Value::Number(n) => out.push(n.to_string()),
                _ => return Err(verr("JSON array values must be strings or numbers")),
            }
        }
        return Ok((!out.is_empty()).then_some(out));
    }
    let v = split_list(raw);
    Ok((!v.is_empty()).then_some(v))
}

fn put_list(a: &mut Obj, key: &str, v: Option<&str>) -> DtResult<bool> {
    if let Some(raw) = v {
        if let Some(l) = list_param(raw)? {
            a.insert(key.into(), json!(l));
            return Ok(true);
        }
    }
    Ok(false)
}

fn app_args(unified_app_id: &str) -> DtResult<Obj> {
    let mut a = Obj::new();
    req(&mut a, "unifiedAppId", unified_app_id, "unified-app-id")?;
    Ok(a)
}

fn app_version_args(unified_app_id: &str, version_id: &str) -> DtResult<Obj> {
    let mut a = app_args(unified_app_id)?;
    req(&mut a, "versionId", version_id, "version-id")?;
    Ok(a)
}

fn first_name(resp: &Value) -> String {
    let mut node = resp;
    if let Some(c) = node.get("content").filter(|v| v.is_object()) {
        node = c;
    }
    if let Some(r) = node.get("result").filter(|v| v.is_object()) {
        node = r;
    }
    for k in ["name", "appName"] {
        if let Some(s) = node.get(k).and_then(Value::as_str) {
            if !s.is_empty() {
                return s.to_string();
            }
        }
    }
    String::new()
}

impl crate::products::DevappApi<'_> {
    async fn da_read(&self, tool: &str, args: DtResult<Obj>) -> ApiResult {
        match args {
            Ok(a) => self.read(P, tool, Value::Object(a)).await,
            Err(e) => fail(P, tool, e),
        }
    }

    async fn da_write(&self, label: &str, tool: &str, args: DtResult<Obj>) -> ApiResult {
        let to = args
            .as_ref()
            .ok()
            .and_then(|a| a.get("unifiedAppId").cloned())
            .map(|id| json!({ "unifiedAppId": id }))
            .unwrap_or(Value::Null);
        self.write(
            WriteMeta::new(label).to(to),
            P,
            tool,
            args.map(Value::Object),
        )
        .await
    }

    /* ---------------- 应用主体 ---------------- */

    /// 查询开放平台企业内部应用列表（dws `dev app list`）。
    pub async fn list_apps_atomic(&self, o: DevAppListOptions) -> ApiResult {
        let mut a = Obj::new();
        put_t(&mut a, "name", o.name.as_deref());
        put_t(&mut a, "appKey", o.app_key.as_deref());
        if let Some(v) = o.app_group_id {
            a.insert("appGroupId".into(), json!(v));
        }
        put_t(&mut a, "creator", o.creator.as_deref());
        put_t(&mut a, "robotName", o.robot_name.as_deref());
        if let Some(v) = o.develop_type {
            a.insert("developType".into(), json!(v));
        }
        if let Some(v) = o.filter_cool_app {
            a.insert("filterCoolApp".into(), json!(v));
        }
        put_t(&mut a, "sortType", o.sort_type.as_deref());
        put_t(&mut a, "sortOrder", o.sort_order.as_deref());
        apply_cursor(&mut a, &o.page);
        self.da_read("list_dev_app", Ok(a)).await
    }

    /// 查询应用详情（dws `dev app get`）。`unified_app_id` 与 `app_key` 二选一。
    pub async fn get_app_atomic(
        &self,
        unified_app_id: Option<&str>,
        app_key: Option<&str>,
    ) -> ApiResult {
        let mut a = Obj::new();
        put_t(&mut a, "unifiedAppId", unified_app_id);
        put_t(&mut a, "appKey", app_key);
        let args = if a.is_empty() {
            Err(verr("请传入 --unified-app-id 或 --app-key"))
        } else {
            Ok(a)
        };
        self.da_read("get_dev_app", args).await
    }

    /// 创建应用（dws `dev app create`）。
    pub async fn create_app_atomic(
        &self,
        name: &str,
        desc: Option<&str>,
        icon_media_id: Option<&str>,
    ) -> ApiResult {
        let args = (|| {
            let mut a = Obj::new();
            req(&mut a, "name", name, "name")?;
            put_t(&mut a, "desc", desc);
            put_t(&mut a, "iconMediaId", icon_media_id);
            Ok(a)
        })();
        self.da_write("创建开放平台应用", "create_dev_app", args)
            .await
    }

    /// 修改应用基础信息（dws `dev app update`），至少一项非空。
    pub async fn update_app_atomic(
        &self,
        unified_app_id: &str,
        name: Option<&str>,
        desc: Option<&str>,
        icon_media_id: Option<&str>,
    ) -> ApiResult {
        let args = (|| {
            let mut a = app_args(unified_app_id)?;
            put_t(&mut a, "name", name);
            put_t(&mut a, "desc", desc);
            put_t(&mut a, "iconMediaId", icon_media_id);
            if a.len() == 1 {
                return Err(verr(
                    "至少提供一项待更新字段：--name、--desc 或 --icon-media-id",
                ));
            }
            Ok(a)
        })();
        self.da_write("修改开放平台应用", "update_dev_app", args)
            .await
    }

    /// 删除应用（dws `dev app delete`，不可逆）。
    ///
    /// 非 dry_run 时必须传 `confirm_name`，且要与 `get_dev_app` 读到的应用名完全一致，否则中止。
    pub async fn delete_app_atomic(
        &self,
        unified_app_id: &str,
        confirm_name: Option<&str>,
    ) -> ApiResult {
        let tool = "delete_dev_app";
        let a = match app_args(unified_app_id) {
            Ok(a) => a,
            Err(e) => return fail(P, tool, e),
        };
        if !self.options().dry_run {
            let Some(confirm) = trimmed(confirm_name) else {
                return fail(P, tool, verr("删除不可逆，需二次确认：先用 `dev app get` 看应用名，再加 --confirm-name=<应用名>"));
            };
            let got = match self
                .caller()
                .call(P, "get_dev_app", Value::Object(a.clone()))
                .await
            {
                Ok(v) => v,
                Err(e) => return fail(P, "get_dev_app", e),
            };
            let actual = first_name(&got);
            if actual.is_empty() {
                return fail(P, tool, verr("无法读取应用名以校验 --confirm-name，已中止删除；请确认 --unified-app-id 正确，或先用 --dry-run / `dev app get` 预览"));
            }
            if confirm != actual {
                return fail(
                    P,
                    tool,
                    verr(format!(
                        "名称不匹配：--confirm-name={confirm:?} 但定位到的应用名是 {actual:?}，已中止删除"
                    )),
                );
            }
        }
        self.da_write("删除开放平台应用", tool, Ok(a)).await
    }

    /// 启用应用（dws `dev app enable`）。
    pub async fn enable_app_atomic(&self, unified_app_id: &str) -> ApiResult {
        self.da_write(
            "启用开放平台应用",
            "enable_dev_app",
            app_args(unified_app_id),
        )
        .await
    }

    /// 停用应用（dws `dev app disable`）。
    pub async fn disable_app_atomic(&self, unified_app_id: &str) -> ApiResult {
        self.da_write(
            "停用开放平台应用",
            "disable_dev_app",
            app_args(unified_app_id),
        )
        .await
    }

    /// 读取应用凭证（dws `dev app credentials get`）。
    pub async fn get_app_credentials_atomic(&self, unified_app_id: &str) -> ApiResult {
        self.da_read("get_dev_app_credentials", app_args(unified_app_id))
            .await
    }

    /// 查询应用可见范围（dws `dev app scope get`，远端工具 `get_dev_app_visible_scope`）。
    pub async fn get_app_scope(&self, unified_app_id: &str) -> ApiResult {
        self.da_read("get_dev_app_visible_scope", app_args(unified_app_id))
            .await
    }

    /// 设置应用可见范围（dws `dev app scope set`，远端工具 `update_dev_app_visible_scope`）。
    pub async fn set_app_scope(&self, o: DevAppScopeSetOptions) -> ApiResult {
        let args = (|| {
            let mut a = app_args(&o.unified_app_id)?;
            let mut any = false;
            for (k, v) in [
                ("deptVisibleScopes", &o.dept_visible_scopes),
                ("userVisibleScopes", &o.user_visible_scopes),
                ("roleVisibleScopes", &o.role_visible_scopes),
                ("dynamicGroupScopes", &o.dynamic_group_scopes),
            ] {
                any |= put_list(&mut a, k, v.as_deref())?;
            }
            for (k, v) in [
                ("isHidden", o.is_hidden),
                ("precheckOnly", o.precheck_only),
                ("publish", o.publish),
            ] {
                if let Some(b) = v {
                    a.insert(k.into(), json!(b));
                }
            }
            if !any && o.is_hidden.is_none() {
                return Err(verr("至少提供一个可见范围参数或显式传入 --is-hidden"));
            }
            Ok(a)
        })();
        self.da_write("设置应用可见范围", "update_dev_app_visible_scope", args)
            .await
    }

    /* ---------------- 网页应用 ---------------- */

    /// 查询网页应用配置（dws `dev app webapp get`）。
    pub async fn get_webapp_atomic(&self, unified_app_id: &str) -> ApiResult {
        self.da_read("get_extension_webapp_config", app_args(unified_app_id))
            .await
    }

    /// 配置网页应用（dws `dev app webapp config`），至少一项非空。
    pub async fn configure_webapp_atomic(
        &self,
        unified_app_id: &str,
        h5_page_type: Option<&str>,
        homepage_url: Option<&str>,
        pc_homepage_url: Option<&str>,
        omp_url: Option<&str>,
    ) -> ApiResult {
        let args = (|| {
            let mut a = app_args(unified_app_id)?;
            put_t(&mut a, "h5PageType", h5_page_type);
            put_t(&mut a, "homepageUrl", homepage_url);
            put_t(&mut a, "pcHomepageUrl", pc_homepage_url);
            put_t(&mut a, "ompUrl", omp_url);
            if a.len() == 1 {
                return Err(verr("至少提供一项网页应用配置：--h5-page-type、--homepage-url、--pc-homepage-url 或 --omp-url"));
            }
            Ok(a)
        })();
        self.da_write("配置网页应用", "set_extension_webapp_config", args)
            .await
    }

    /* ---------------- 权限 ---------------- */

    /// 查询应用权限点（dws `dev app permission list`）。
    pub async fn list_app_permissions_atomic(&self, o: DevAppPermissionListOptions) -> ApiResult {
        let args = (|| {
            let mut a = app_args(&o.unified_app_id)?;
            put_t(&mut a, "keyword", o.keyword.as_deref());
            put_t(&mut a, "scopeValue", o.scope_value.as_deref());
            let auth = o.auth_status.clone().unwrap_or_else(|| "ALL".into());
            put_t(&mut a, "authStatus", Some(&auth.trim().to_uppercase()));
            put_t(
                &mut a,
                "scopeType",
                o.scope_type.as_deref().map(str::to_uppercase).as_deref(),
            );
            put_t(&mut a, "apiStatus", o.api_status.as_deref());
            apply_cursor(&mut a, &o.page);
            Ok(a)
        })();
        self.da_read("list_dev_app_permissions", args).await
    }

    fn scope_values_args(unified_app_id: &str, scope_values: &str) -> DtResult<Obj> {
        let mut a = app_args(unified_app_id)?;
        // dws transformDevAppScopeValues：每个逗号分隔的片段再切一次
        let v: Vec<String> = split_list(scope_values)
            .iter()
            .flat_map(|s| split_list(s))
            .collect();
        if v.is_empty() {
            return Err(verr("--scope-values 为必填"));
        }
        a.insert("scopeValues".into(), json!(v));
        Ok(a)
    }

    /// 申请应用权限（dws `dev app permission add`）。`scope_values` 逗号 / 分号分隔。
    pub async fn add_app_permission(
        &self,
        unified_app_id: &str,
        scope_values: &str,
    ) -> ApiResult {
        self.da_write(
            "申请应用权限",
            "apply_dev_app_permissions",
            Self::scope_values_args(unified_app_id, scope_values),
        )
        .await
    }

    /// 移除应用权限（dws `dev app permission remove`）。
    pub async fn remove_app_permission(
        &self,
        unified_app_id: &str,
        scope_values: &str,
    ) -> ApiResult {
        self.da_write(
            "移除应用权限",
            "remove_dev_app_permissions",
            Self::scope_values_args(unified_app_id, scope_values),
        )
        .await
    }

    /* ---------------- 成员 ---------------- */

    /// 查询应用成员（dws `dev app member list`）。
    pub async fn list_app_members_atomic(&self, unified_app_id: &str) -> ApiResult {
        self.da_read("list_dev_app_members", app_args(unified_app_id))
            .await
    }

    fn member_args(unified_app_id: &str, user_ids: &str, member_type: &str) -> DtResult<Obj> {
        let mut a = app_args(unified_app_id)?;
        if user_ids.trim().is_empty() {
            return Err(verr("--user-ids 为必填"));
        }
        let Some(ids) = list_param(user_ids)? else {
            return Err(verr("--user-ids 至少包含一个 userId"));
        };
        a.insert("userIds".into(), json!(ids));
        req(&mut a, "memberType", member_type, "member-type")?;
        Ok(a)
    }

    /// 添加应用成员（dws `dev app member add`）。`user_ids` 逗号 / 分号分隔或 JSON 数组。
    pub async fn add_app_members_atomic(
        &self,
        unified_app_id: &str,
        user_ids: &str,
        member_type: &str,
    ) -> ApiResult {
        self.da_write(
            "添加应用成员",
            "add_dev_app_members",
            Self::member_args(unified_app_id, user_ids, member_type),
        )
        .await
    }

    /// 移除应用成员（dws `dev app member remove`）。
    pub async fn remove_app_members_atomic(
        &self,
        unified_app_id: &str,
        user_ids: &str,
        member_type: &str,
    ) -> ApiResult {
        self.da_write(
            "移除应用成员",
            "remove_dev_app_members",
            Self::member_args(unified_app_id, user_ids, member_type),
        )
        .await
    }

    /* ---------------- 安全配置 ---------------- */

    /// 更新应用安全配置（dws `dev app security config`，整组覆盖）。
    pub async fn configure_app_security(&self, o: DevAppSecurityConfigOptions) -> ApiResult {
        let args = (|| {
            let mut a = app_args(&o.unified_app_id)?;
            let mut any = false;
            any |= put_list(&mut a, "ipWhitelist", o.ip_whitelist.as_deref())?;
            any |= put_list(&mut a, "redirectUrls", o.redirect_urls.as_deref())?;
            any |= put_list(&mut a, "ssoUrls", o.sso_urls.as_deref())?;
            if !any {
                return Err(verr(
                    "至少提供一项安全配置：--ip-whitelist、--redirect-urls 或 --sso-urls",
                ));
            }
            Ok(a)
        })();
        self.da_write("更新应用安全配置", "update_dev_app_security_config", args)
            .await
    }

    /* ---------------- 机器人 ---------------- */

    /// 异步提交机器人建号任务（dws `dev app robot submit`）。之后用 [`Self::get_robot_creation_result`] 轮询。
    pub async fn submit_robot_creation(&self, o: DevAppRobotSubmitOptions) -> ApiResult {
        let args = (|| {
            let mut a = Obj::new();
            req(&mut a, "name", &o.name, "name")?;
            req(&mut a, "robotName", &o.robot_name, "robot-name")?;
            req(&mut a, "desc", &o.desc, "desc")?;
            a.insert(
                "iconMediaId".into(),
                json!(trimmed(o.icon_media_id.as_deref()).unwrap_or_default()),
            );
            a.insert(
                "previewMediaId".into(),
                json!(trimmed(o.preview_media_id.as_deref()).unwrap_or_default()),
            );
            put_t(&mut a, "taskId", o.task_id.as_deref());
            Ok(a)
        })();
        self.da_write("提交机器人建号任务", "submit_robot_create_task", args)
            .await
    }

    /// 查询机器人建号结果（dws `dev app robot result`）。
    pub async fn get_robot_creation_result(&self, task_id: &str) -> ApiResult {
        let args = (|| {
            let mut a = Obj::new();
            req(&mut a, "taskId", task_id, "task-id")?;
            Ok(a)
        })();
        self.da_read("query_robot_create_result", args).await
    }

    /// 查询机器人配置（dws `dev app robot get`）。
    pub async fn get_robot_atomic(&self, unified_app_id: &str) -> ApiResult {
        self.da_read("get_extension_robot_config", app_args(unified_app_id))
            .await
    }

    /// 创建或更新机器人配置（dws `dev app robot config`，upsert）。
    pub async fn configure_robot_atomic(&self, o: DevAppRobotConfigOptions) -> ApiResult {
        let args = (|| {
            let mut a = app_args(&o.unified_app_id)?;
            for (k, v) in [
                ("name", &o.name),
                ("brief", &o.brief),
                ("desc", &o.desc),
                ("iconMediaId", &o.icon_media_id),
                ("outgoingUrl", &o.outgoing_url),
                ("eventCallbackUrl", &o.event_callback_url),
            ] {
                put_t(&mut a, k, v.as_deref());
            }
            if let Some(m) = &o.mode {
                let m = m.trim().to_uppercase();
                if !["HTTPS", "STREAM", "AISKILL"].contains(&m.as_str()) {
                    return Err(verr("--mode 仅支持 HTTPS、STREAM、AISKILL"));
                }
                a.insert("mode".into(), json!(m));
            }
            if let Some(b) = o.add_scope {
                a.insert("addScope".into(), json!(b));
            }
            if let Some(b) = o.disable_ssl_verify {
                a.insert("disableSSLVerify".into(), json!(b));
            }
            let skills = split_list(o.skills.as_deref().unwrap_or(""));
            if !skills.is_empty() {
                a.insert("skills".into(), json!(skills));
            }
            for (k, flag, v) in [
                ("i18nName", "i18n-name", &o.i18n_name),
                ("i18nBrief", "i18n-brief", &o.i18n_brief),
                ("i18nDescription", "i18n-description", &o.i18n_description),
            ] {
                let Some(raw) = trimmed(v.as_deref()) else {
                    continue;
                };
                match serde_json::from_str::<Value>(&raw) {
                    Ok(p @ Value::Object(_)) => {
                        a.insert(k.into(), p);
                    }
                    Ok(_) => return Err(verr(format!("--{flag} 必须是合法 JSON 对象：不是对象"))),
                    Err(e) => return Err(verr(format!("--{flag} 必须是合法 JSON 对象：{e}"))),
                }
            }
            if a.len() == 1 {
                return Err(verr("至少提供一项机器人配置字段，如 --name、--brief、--desc、--icon-media-id、--outgoing-url、--event-callback-url、--mode、--skills"));
            }
            Ok(a)
        })();
        self.da_write("配置应用机器人", "set_extension_robot_config", args)
            .await
    }

    /// 启用机器人（dws `dev app robot enable`）。
    pub async fn enable_robot_atomic(&self, unified_app_id: &str) -> ApiResult {
        self.da_write(
            "启用应用机器人",
            "enable_dev_app_robot",
            app_args(unified_app_id),
        )
        .await
    }

    /// 停用机器人（dws `dev app robot disable`）。
    pub async fn disable_robot_atomic(&self, unified_app_id: &str) -> ApiResult {
        self.da_write(
            "停用应用机器人",
            "disable_dev_app_robot",
            app_args(unified_app_id),
        )
        .await
    }

    /* ---------------- 版本 ---------------- */

    /// 创建应用版本（dws `dev app version create`）。
    pub async fn create_version_atomic(
        &self,
        unified_app_id: &str,
        version: Option<&str>,
        desc: Option<&str>,
    ) -> ApiResult {
        let args = app_args(unified_app_id).map(|mut a| {
            put_t(&mut a, "version", version);
            put_t(&mut a, "desc", desc);
            a
        });
        self.da_write("创建应用版本", "create_dev_app_version", args)
            .await
    }

    /// 查询应用版本列表（dws `dev app version list`）。
    pub async fn list_versions_atomic(
        &self,
        unified_app_id: &str,
        page: DevappCursor,
    ) -> ApiResult {
        let args = app_args(unified_app_id).map(|mut a| {
            apply_cursor(&mut a, &page);
            a
        });
        self.da_read("list_dev_app_versions", args).await
    }

    /// 查询版本详情（dws `dev app version get`）。
    pub async fn get_version_atomic(&self, unified_app_id: &str, version_id: &str) -> ApiResult {
        self.da_read(
            "get_dev_app_version_detail",
            app_version_args(unified_app_id, version_id),
        )
        .await
    }

    /// 发布前预检审批要求（dws `dev app version check-approval`，`precheckOnly=true`，只读）。
    pub async fn check_version_approval_atomic(
        &self,
        unified_app_id: &str,
        version_id: &str,
    ) -> ApiResult {
        let args = app_version_args(unified_app_id, version_id).map(|mut a| {
            a.insert("precheckOnly".into(), json!(true));
            a
        });
        self.da_read("publish_dev_app_version", args).await
    }

    /// 发布版本（dws `dev app version publish`，`precheckOnly=false`）。
    pub async fn publish_version(&self, o: DevAppVersionPublishOptions) -> ApiResult {
        let args = app_version_args(&o.unified_app_id, &o.version_id).map(|mut a| {
            put_t(&mut a, "approverUserId", o.approver_user_id.as_deref());
            if let Some(b) = o.confirmed_sensitive {
                a.insert("confirmedSensitive".into(), json!(b));
            }
            a.insert("precheckOnly".into(), json!(false));
            a
        });
        self.da_write("发布应用版本", "publish_dev_app_version", args)
            .await
    }

    /// 查询版本发布 / 审批状态（dws `dev app version status`）。
    pub async fn get_version_status_atomic(
        &self,
        unified_app_id: &str,
        version_id: &str,
    ) -> ApiResult {
        self.da_read(
            "get_dev_app_version_status",
            app_version_args(unified_app_id, version_id),
        )
        .await
    }

    /* ---------------- 事件订阅 ---------------- */

    /// 查询应用订阅事件（dws `dev app event list`）。
    pub async fn list_app_events_atomic(
        &self,
        unified_app_id: &str,
        keyword: Option<&str>,
        page: DevappCursor,
    ) -> ApiResult {
        let args = app_args(unified_app_id).map(|mut a| {
            put_t(&mut a, "keyword", keyword);
            apply_cursor(&mut a, &page);
            a
        });
        self.da_read("list_dev_app_events", args).await
    }

    fn event_codes_args(unified_app_id: &str, event_codes: &str) -> DtResult<Obj> {
        let mut a = app_args(unified_app_id)?;
        match list_param(event_codes)? {
            Some(v) => {
                a.insert("eventCodes".into(), json!(v));
                Ok(a)
            }
            None => Err(verr("--event-codes 为必填")),
        }
    }

    /// 订阅应用事件（dws `dev app event subscribe`）。`event_codes` 逗号 / 分号分隔或 JSON 数组。
    pub async fn subscribe_app_events_atomic(
        &self,
        unified_app_id: &str,
        event_codes: &str,
    ) -> ApiResult {
        self.da_write(
            "订阅应用事件",
            "subscribe_dev_app_events",
            Self::event_codes_args(unified_app_id, event_codes),
        )
        .await
    }

    /// 退订应用事件（dws `dev app event unsubscribe`）。
    pub async fn unsubscribe_app_events(
        &self,
        unified_app_id: &str,
        event_codes: &str,
    ) -> ApiResult {
        self.da_write(
            "退订应用事件",
            "unsubscribe_dev_app_events",
            Self::event_codes_args(unified_app_id, event_codes),
        )
        .await
    }
}
