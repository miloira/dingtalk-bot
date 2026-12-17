//! dws `dev mcp ...`（MCP 服务 / 工具 / 鉴权 / 凭证 / 协作者 / HSF 开发配置），
//! `internal/helpers/dev_mcp*.go`，产品 **`mcpdev`**（不在 `config::ENDPOINTS` 里，见模块说明）。
//!
//! 参数映射与 dws 一致：字符串去空白、空值不传；整数 0 不传；JSON 参数在本地解析为对象 / 数组后下发；
//! 工具名、字段树、映射做 dws 同款本地校验。结果原样透传。
//! 未移植：`tool publish` 发布前对已存出参映射的静态复验（`dev_mcp_mapping_lint.go`），
//! 以及 CLI 的提示性 stderr 文案。
use serde_json::{json, Value};

use super::app::split_list;
use super::shortcuts::Obj;
use crate::bot::{ApiResult, WriteMeta};
use crate::dingtalk::files::safe_input_path;
use crate::dingtalk::DtResult;
use crate::products::oa::common::{fail, verr};

const P: &str = "mcpdev";

/// `dev mcp tool create / update`（HTTP 型工具）
#[derive(Debug, Clone, Default)]
pub struct McpToolUpsertOptions {
    /// MCP 服务 ID（必填）
    pub mcp_id: i64,
    /// 工具 ID（`G-ACT-` 开头；update 必填）
    pub tool_id: Option<String>,
    /// 工具唯一标识，snake_case、动词开头、≤ 32 字符（必填）
    pub name: String,
    /// 工具中文标题
    pub title: Option<String>,
    /// 工具功能描述
    pub description: Option<String>,
    /// HTTP 接口配置 JSON 对象 `{method,url,auth}`（必填）
    pub http_info: String,
    /// 接口真实入参 JSON 对象 `{headers,body,query,path}`
    pub api_inputs: Option<String>,
    /// 接口真实出参 JSON 对象 `{headers,body}`（必填）
    pub api_outputs: Option<String>,
    /// 暴露给 LLM 的入参字段树 JSON 数组
    pub tool_inputs: Option<String>,
    /// 暴露给 LLM 的出参字段树 JSON 数组（必填；不精修传 `[]`）
    pub tool_outputs: Option<String>,
    /// 入参映射 JSON 数组
    pub input_mappings: Option<String>,
    /// 出参映射 JSON 数组（必填）
    pub output_mappings: Option<String>,
    /// 请求超时秒数 1-180
    pub timeout: Option<i64>,
    /// 仅映射非空字段
    pub only_original_keys: Option<bool>,
}

/// `dev mcp tool create-hsf / update-hsf`
#[derive(Debug, Clone, Default)]
pub struct McpHsfToolOptions {
    pub mcp_id: i64,
    /// update 必填
    pub tool_id: Option<String>,
    /// create 必填
    pub name: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    /// HSF 三元组 JSON 对象 `{interfaceName,methodName,version}`（create 必填）
    pub hsf_info: Option<String>,
    pub tool_inputs: Option<String>,
    pub input_mappings: Option<String>,
    pub tool_outputs: Option<String>,
    pub output_mappings: Option<String>,
    pub timeout: Option<i64>,
    pub only_original_keys: Option<bool>,
}

/// `dev mcp auth save`
#[derive(Debug, Clone, Default)]
pub struct McpAuthSaveOptions {
    pub mcp_id: i64,
    /// `NO_AUTH` | `BASIC` | `API_SECRET` | `TOKEN` | `SIGNATURE`
    pub auth_type: String,
    /// 各类鉴权配置 JSON 对象
    pub basic_auth_config: Option<String>,
    pub api_secret_auth_config: Option<String>,
    pub token_auth_config: Option<String>,
    pub signature_auth_config: Option<String>,
}

/// `dev mcp credential save`
#[derive(Debug, Clone, Default)]
pub struct McpCredentialSaveOptions {
    pub mcp_id: i64,
    /// 凭证账号名称（必填）
    pub name: String,
    /// 已有凭证 ID；不传表示新增
    pub credential_id: Option<i64>,
    /// 密钥键值 JSON 对象（与 `content_file` 二选一）
    pub content: Option<String>,
    /// 密钥 JSON 文件（相对 cwd）
    pub content_file: Option<String>,
}

/// `dev mcp tool debug`
#[derive(Debug, Clone, Default)]
pub struct McpToolDebugOptions {
    pub mcp_id: i64,
    pub tool_id: String,
    /// 调试入参 JSON 对象（必填）
    pub value: String,
    pub version_id: Option<String>,
    /// 本次调试使用的凭证 ID（与 `no_credential` 二选一）
    pub credential_id: Option<i64>,
    /// 声明本次调试不使用凭证
    pub no_credential: bool,
}

/* ---------------- 参数与校验 ---------------- */

fn put_s(a: &mut Obj, k: &str, v: Option<&str>) -> bool {
    match v.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => {
            a.insert(k.into(), json!(s));
            true
        }
        None => false,
    }
}

fn put_i(a: &mut Obj, k: &str, v: Option<i64>) {
    if let Some(n) = v.filter(|n| *n != 0) {
        a.insert(k.into(), json!(n));
    }
}

fn req_s(v: &str, flag: &str) -> DtResult<String> {
    let t = v.trim();
    if t.is_empty() {
        return Err(verr(format!("--{flag} 为必填")));
    }
    Ok(t.to_string())
}

fn req_i(v: i64, flag: &str) -> DtResult<i64> {
    if v <= 0 {
        return Err(verr(format!("--{flag} 为必填")));
    }
    Ok(v)
}

fn json_obj(raw: &str, flag: &str) -> DtResult<Value> {
    match serde_json::from_str::<Value>(raw.trim()) {
        Ok(v @ Value::Object(_)) => Ok(v),
        _ => Err(verr(format!("--{flag} 必须是 JSON 对象"))),
    }
}

fn put_obj(a: &mut Obj, flag: &str, key: &str, v: Option<&str>) -> DtResult<()> {
    if let Some(raw) = v.map(str::trim).filter(|s| !s.is_empty()) {
        a.insert(key.into(), json_obj(raw, flag)?);
    }
    Ok(())
}

fn put_arr(a: &mut Obj, flag: &str, key: &str, v: Option<&str>) -> DtResult<()> {
    if let Some(raw) = v.map(str::trim).filter(|s| !s.is_empty()) {
        match serde_json::from_str::<Value>(raw) {
            Ok(v @ Value::Array(_)) => {
                a.insert(key.into(), v);
            }
            _ => return Err(verr(format!("--{flag} 必须是 JSON 数组"))),
        }
    }
    Ok(())
}

fn tool_id(v: &str) -> DtResult<String> {
    req_s(v, "tool-id")
}

fn locator(mcp_id: i64, tool: &str) -> DtResult<Obj> {
    let mut a = Obj::new();
    a.insert("mcpId".into(), json!(req_i(mcp_id, "mcp-id")?));
    a.insert("toolId".into(), json!(tool_id(tool)?));
    Ok(a)
}

fn mcp_only(mcp_id: i64) -> DtResult<Obj> {
    let mut a = Obj::new();
    a.insert("mcpId".into(), json!(req_i(mcp_id, "mcp-id")?));
    Ok(a)
}

/// dws `devMCPServerNameFlag`：kebab-case，≤ 255。
fn check_server_name(v: Option<&str>) -> DtResult<Option<String>> {
    let s = v.unwrap_or("").trim().to_lowercase();
    if s.is_empty() {
        return Ok(None);
    }
    if s.len() > 255 {
        return Err(verr("--server-name 必须不超过 255 个字符"));
    }
    let b = s.as_bytes();
    for (i, &c) in b.iter().enumerate() {
        let alnum = c.is_ascii_lowercase() || c.is_ascii_digit();
        let dash = c == b'-' && i > 0 && i < b.len() - 1 && b[i - 1] != b'-';
        if !alnum && !dash {
            return Err(verr(
                "--server-name 必须是 kebab-case，仅含字母、数字和单个中划线",
            ));
        }
    }
    Ok(Some(s))
}

fn known_verb(v: &str) -> bool {
    matches!(
        v,
        "get"
            | "list"
            | "search"
            | "query"
            | "lookup"
            | "find"
            | "fetch"
            | "read"
            | "check"
            | "validate"
            | "create"
            | "add"
            | "new"
            | "update"
            | "set"
            | "edit"
            | "delete"
            | "remove"
            | "send"
            | "submit"
            | "publish"
            | "debug"
            | "run"
            | "call"
            | "sync"
            | "refresh"
            | "convert"
            | "generate"
            | "calculate"
            | "parse"
            | "build"
            | "upload"
            | "download"
            | "export"
            | "import"
    )
}

/// dws `devMCPValidateToolName`。
fn validate_tool_name(name: &str) -> DtResult<()> {
    if name.is_empty() {
        return Ok(());
    }
    if name.chars().count() > 32 {
        return Err(verr("--name 必须不超过 32 个字符，便于生成稳定 DWS 命令"));
    }
    for (i, c) in name.chars().enumerate() {
        let ok = c == '_' || c.is_ascii_lowercase() || c.is_ascii_digit();
        if !ok || (i == 0 && !c.is_ascii_lowercase()) {
            return Err(verr(
                "--name 必须是 snake_case，且以小写英文动词开头，例如 lookup_english_word",
            ));
        }
    }
    if !name.split('_').any(known_verb) {
        return Err(verr("--name 必须包含清晰动作词，例如 get/list/search/query/lookup/create/update/delete，便于 Agent 选择工具"));
    }
    Ok(())
}

fn validate_field(path: &str, f: &Obj, need_desc: bool) -> DtResult<()> {
    let s = |k: &str| {
        f.get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    if s("key").is_empty() {
        return Err(verr(format!("{path}.key 为必填，DWS flag 需要稳定字段名")));
    }
    let t = s("type");
    if t.is_empty() {
        return Err(verr(format!(
            "{path}.type 为必填，DWS 需要据此生成参数类型"
        )));
    }
    if !["string", "number", "integer", "boolean", "object", "array"].contains(&t.as_str()) {
        return Err(verr(format!(
            "{path}.type 只支持 string/number/integer/boolean/object/array"
        )));
    }
    if need_desc && s("description").is_empty() {
        return Err(verr(format!(
            "{path}.description 为必填，DWS 命令和 Agent 选参依赖字段描述"
        )));
    }
    let children = f.get("children").and_then(Value::as_array);
    if t == "array" {
        let Some(ch) = children.filter(|c| c.len() == 1) else {
            return Err(verr(format!(
                "{path}.children 必须且只能包含一个 key=items 的数组元素描述"
            )));
        };
        if ch[0].get("key").and_then(Value::as_str) != Some("items") {
            return Err(verr(format!("{path}.children[0].key 必须是 items")));
        }
    }
    if let Some(ch) = children {
        for (i, c) in ch.iter().enumerate() {
            let Value::Object(m) = c else {
                return Err(verr(format!("{path}.children[{i}] 必须是 JSON 对象")));
            };
            validate_field(&format!("{path}.children[{i}]"), m, need_desc)?;
        }
    }
    Ok(())
}

fn validate_fields(flag: &str, v: Option<&Value>, need_desc: bool) -> DtResult<()> {
    let Some(Value::Array(a)) = v else {
        return Ok(());
    };
    for (i, it) in a.iter().enumerate() {
        let Value::Object(m) = it else {
            return Err(verr(format!("--{flag}[{i}] 必须是 JSON 对象")));
        };
        validate_field(&format!("--{flag}[{i}]"), m, need_desc)?;
    }
    Ok(())
}

fn validate_api_fields(flag: &str, v: Option<&Value>) -> DtResult<()> {
    let Some(Value::Object(groups)) = v else {
        return Ok(());
    };
    for (g, fields) in groups {
        if !fields.is_array() {
            return Err(verr(format!("--{flag}.{g} 必须是字段数组")));
        }
        validate_fields(&format!("{flag}.{g}"), Some(fields), false)?;
    }
    Ok(())
}

fn validate_mappings(flag: &str, v: Option<&Value>) -> DtResult<()> {
    let Some(Value::Array(a)) = v else {
        return Ok(());
    };
    for (i, it) in a.iter().enumerate() {
        let Value::Object(m) = it else {
            return Err(verr(format!("--{flag}[{i}] 必须是 JSON 对象")));
        };
        let path = format!("--{flag}[{i}]");
        let s = |k: &str| {
            m.get(k)
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string()
        };
        if s("target").is_empty() {
            return Err(verr(format!("{path}.target 为必填")));
        }
        let t = s("type");
        if t.is_empty() {
            return Err(verr(format!("{path}.type 为必填")));
        }
        match t.as_str() {
            "reference" | "fixed" => {
                if !m.contains_key("source") {
                    return Err(verr(format!("{path}.source 为必填")));
                }
                if m.contains_key("expression") {
                    return Err(verr(format!(
                        "{path}.expression 不适用于 reference/fixed；取值只能放 source 字段"
                    )));
                }
            }
            "express" => {
                if s("expression").is_empty() {
                    return Err(verr(format!("{path}.expression 为必填；express 表达式必须放 expression 字段，不能放 source")));
                }
                if m.contains_key("source") {
                    return Err(verr(format!(
                        "{path}.source 不适用于 express；表达式只能放 expression 字段"
                    )));
                }
            }
            _ => return Err(verr(format!("{path}.type 只支持 reference/fixed/express"))),
        }
    }
    Ok(())
}

fn validate_upsert(a: &Obj) -> DtResult<()> {
    validate_tool_name(a.get("name").and_then(Value::as_str).unwrap_or(""))?;
    validate_fields("tool-inputs", a.get("toolInputs"), true)?;
    validate_fields("tool-outputs", a.get("toolOutputs"), true)?;
    validate_api_fields("api-inputs", a.get("apiInputs"))?;
    validate_api_fields("api-outputs", a.get("apiOutputs"))?;
    validate_mappings("input-mappings", a.get("inputMappings"))?;
    validate_mappings("output-mappings", a.get("outputMappings"))
}

fn put_timeout_ook(a: &mut Obj, timeout: Option<i64>, ook: Option<bool>) -> DtResult<()> {
    if let Some(t) = timeout {
        if !(1..=180).contains(&t) {
            return Err(verr(
                "--timeout 取值范围 1-180 秒（不支持传 0 清回系统默认）",
            ));
        }
        a.insert("timeout".into(), json!(t));
    }
    if let Some(b) = ook {
        a.insert("onlyOriginalKeys".into(), json!(b));
    }
    Ok(())
}

impl crate::products::DevappApi<'_> {
    async fn mc_read(&self, tool: &str, args: DtResult<Obj>) -> ApiResult {
        match args {
            Ok(a) => self.read(P, tool, Value::Object(a)).await,
            Err(e) => fail(P, tool, e),
        }
    }

    async fn mc_write(&self, label: &str, tool: &str, args: DtResult<Obj>) -> ApiResult {
        let to = args
            .as_ref()
            .ok()
            .map(|a| {
                let mut t = Obj::new();
                for k in ["mcpId", "toolId", "credentialId"] {
                    if let Some(v) = a.get(k) {
                        t.insert(k.into(), v.clone());
                    }
                }
                Value::Object(t)
            })
            .unwrap_or(Value::Null);
        self.write(
            WriteMeta::new(label).to(to),
            P,
            tool,
            args.map(Value::Object),
        )
        .await
    }

    /* ---------------- url / service ---------------- */

    /// 获取 MCP 实例接入地址（dws `dev mcp url get`）。`source`：`MARKET`（默认）| `PUBLISHED`。
    pub async fn get_mcp_url(&self, mcp_id: i64, source: Option<&str>) -> ApiResult {
        let args = mcp_only(mcp_id).and_then(|mut a| {
            let s = source.unwrap_or("MARKET").trim().to_uppercase();
            if s.is_empty() {
                return Err(verr("--source 为必填"));
            }
            if s != "MARKET" && s != "PUBLISHED" {
                return Err(verr("--source 只支持 MARKET 或 PUBLISHED"));
            }
            a.insert("source".into(), json!(s));
            Ok(a)
        });
        self.mc_read("mcp_server_url_get", args).await
    }

    /// 查询有开发权限的 MCP 服务（dws `dev mcp service list`）。`cursor` 从 1 开始，`page_size` ≤ 100。
    pub async fn list_mcp_services(
        &self,
        keyword: Option<&str>,
        creator_user_id: Option<&str>,
        cursor: Option<i64>,
        page_size: Option<i64>,
    ) -> ApiResult {
        let mut a = Obj::new();
        put_i(&mut a, "cursor", cursor);
        put_i(&mut a, "pageSize", page_size);
        put_s(&mut a, "keyword", keyword);
        put_s(&mut a, "creatorUserId", creator_user_id);
        self.mc_read("mcp_service_list", Ok(a)).await
    }

    /// 查询 MCP 服务开发配置（dws `dev mcp service get`）。
    pub async fn get_mcp_service(&self, mcp_id: i64) -> ApiResult {
        self.mc_read("mcp_service_get", mcp_only(mcp_id)).await
    }

    /// 创建 MCP 服务（dws `dev mcp service create`）。`server_name` 为 kebab-case 英文标识（建议传）。
    pub async fn create_mcp_service(
        &self,
        name: &str,
        description: &str,
        icon_url: Option<&str>,
        introduction: Option<&str>,
        server_name: Option<&str>,
    ) -> ApiResult {
        let args = (|| {
            let mut a = Obj::new();
            a.insert("name".into(), json!(req_s(name, "name")?));
            a.insert(
                "description".into(),
                json!(req_s(description, "description")?),
            );
            let sn = check_server_name(server_name)?;
            put_s(&mut a, "icon_url", icon_url);
            put_s(&mut a, "introduction", introduction);
            put_s(&mut a, "serverName", sn.as_deref());
            Ok(a)
        })();
        self.mc_write("创建 MCP 服务", "mcp_service_create", args)
            .await
    }

    /// 更新 MCP 服务（dws `dev mcp service update`），至少一项。
    pub async fn update_mcp_service(
        &self,
        mcp_id: i64,
        name: Option<&str>,
        description: Option<&str>,
        icon_url: Option<&str>,
        introduction: Option<&str>,
        server_name: Option<&str>,
    ) -> ApiResult {
        let args = mcp_only(mcp_id).and_then(|mut a| {
            let sn = check_server_name(server_name)?;
            let mut n = 0;
            n += put_s(&mut a, "name", name) as i32;
            n += put_s(&mut a, "description", description) as i32;
            n += put_s(&mut a, "icon_url", icon_url) as i32;
            n += put_s(&mut a, "introduction", introduction) as i32;
            n += put_s(&mut a, "serverName", sn.as_deref()) as i32;
            if n == 0 {
                return Err(verr("至少提供一项待更新字段：--name、--description、--icon-url、--introduction 或 --server-name"));
            }
            Ok(a)
        });
        self.mc_write("更新 MCP 服务", "mcp_service_update", args)
            .await
    }

    /// 删除 MCP 服务（dws `dev mcp service delete`）。
    pub async fn delete_mcp_service(&self, mcp_id: i64) -> ApiResult {
        self.mc_write("删除 MCP 服务", "mcp_service_delete", mcp_only(mcp_id))
            .await
    }

    /* ---------------- tool ---------------- */

    /// 查询服务下的工具（dws `dev mcp tool list`）。
    pub async fn list_mcp_tools(
        &self,
        mcp_id: i64,
        keyword: Option<&str>,
        cursor: Option<i64>,
        page_size: Option<i64>,
    ) -> ApiResult {
        let args = mcp_only(mcp_id).map(|mut a| {
            put_i(&mut a, "cursor", cursor);
            put_i(&mut a, "pageSize", page_size);
            put_s(&mut a, "keyword", keyword);
            a
        });
        self.mc_read("mcp_tool_list", args).await
    }

    /// 查询工具详情（dws `dev mcp tool get`）。
    pub async fn get_mcp_tool(
        &self,
        mcp_id: i64,
        tool_id: &str,
        version_id: Option<&str>,
    ) -> ApiResult {
        let args = locator(mcp_id, tool_id).map(|mut a| {
            put_s(&mut a, "versionId", version_id);
            a
        });
        self.mc_read("mcp_tool_get", args).await
    }

    fn mcp_upsert_args(o: &McpToolUpsertOptions, update: bool) -> DtResult<Obj> {
        let mut a = mcp_only(o.mcp_id)?;
        a.insert("name".into(), json!(req_s(&o.name, "name")?));
        if update {
            a.insert(
                "toolId".into(),
                json!(tool_id(o.tool_id.as_deref().unwrap_or(""))?),
            );
        }
        let hi = req_s(&o.http_info, "http-info")?;
        a.insert("httpInfo".into(), json_obj(&hi, "http-info")?);
        put_s(&mut a, "title", o.title.as_deref());
        put_s(&mut a, "description", o.description.as_deref());
        put_obj(&mut a, "api-inputs", "apiInputs", o.api_inputs.as_deref())?;
        put_obj(
            &mut a,
            "api-outputs",
            "apiOutputs",
            o.api_outputs.as_deref(),
        )?;
        put_arr(
            &mut a,
            "tool-inputs",
            "toolInputs",
            o.tool_inputs.as_deref(),
        )?;
        put_arr(
            &mut a,
            "tool-outputs",
            "toolOutputs",
            o.tool_outputs.as_deref(),
        )?;
        put_arr(
            &mut a,
            "input-mappings",
            "inputMappings",
            o.input_mappings.as_deref(),
        )?;
        put_arr(
            &mut a,
            "output-mappings",
            "outputMappings",
            o.output_mappings.as_deref(),
        )?;
        let missing: Vec<&str> = [
            ("apiOutputs", "--api-outputs"),
            ("toolOutputs", "--tool-outputs"),
            ("outputMappings", "--output-mappings"),
        ]
        .iter()
        .filter(|(k, _)| !a.contains_key(*k))
        .map(|(_, f)| *f)
        .collect();
        put_timeout_ook(&mut a, o.timeout, o.only_original_keys)?;
        if !missing.is_empty() {
            return Err(verr(format!(
                "{} 为必填（0720 契约：出参三件套）。不做出参精修时：--tool-outputs 传 '[]'、--output-mappings 用整体透传 [{{\"target\":\"$\",\"type\":\"reference\",\"source\":\"$.node_service_activator.Body\"}}]、--api-outputs 按接口真实出参如实声明",
                missing.join("、")
            )));
        }
        validate_upsert(&a)?;
        Ok(a)
    }

    /// 创建 HTTP 型 MCP 工具（dws `dev mcp tool create`，远端 `mcp_tool_create_http`）。
    pub async fn create_mcp_tool(&self, o: McpToolUpsertOptions) -> ApiResult {
        self.mc_write(
            "创建 MCP 工具",
            "mcp_tool_create_http",
            Self::mcp_upsert_args(&o, false),
        )
        .await
    }

    /// 更新 HTTP 型 MCP 工具（dws `dev mcp tool update`，远端 `mcp_tool_update_http`，全量提交）。
    pub async fn update_mcp_tool(&self, o: McpToolUpsertOptions) -> ApiResult {
        self.mc_write(
            "更新 MCP 工具",
            "mcp_tool_update_http",
            Self::mcp_upsert_args(&o, true),
        )
        .await
    }

    /// 调试 MCP 工具（dws `dev mcp tool debug`）。必须给 `credential_id` 或 `no_credential=true`。
    pub async fn debug_mcp_tool(&self, o: McpToolDebugOptions) -> ApiResult {
        let args = locator(o.mcp_id, &o.tool_id).and_then(|mut a| {
            let v = req_s(&o.value, "value")?;
            a.insert("value".into(), json_obj(&v, "value")?);
            put_s(&mut a, "versionId", o.version_id.as_deref());
            let cid = o.credential_id.unwrap_or(0);
            if cid == 0 && !o.no_credential {
                return Err(verr("调试需指定本次运行时凭证，二选一：① 有鉴权工具 → --credential-id <id>（credential list 可查）；② 无鉴权工具 → --no-credential。"));
            }
            put_i(&mut a, "credentialId", Some(cid));
            Ok(a)
        });
        self.mc_write("调试 MCP 工具", "mcp_tool_debug", args).await
    }

    /// 发布 MCP 工具（dws `dev mcp tool publish`）。
    pub async fn publish_mcp_tool(&self, mcp_id: i64, tool_id: &str) -> ApiResult {
        self.mc_write(
            "发布 MCP 工具",
            "mcp_tool_publish",
            locator(mcp_id, tool_id),
        )
        .await
    }

    /// 删除 MCP 工具（dws `dev mcp tool delete`）。
    pub async fn delete_mcp_tool(&self, mcp_id: i64, tool_id: &str) -> ApiResult {
        self.mc_write("删除 MCP 工具", "mcp_tool_delete", locator(mcp_id, tool_id))
            .await
    }

    /// 查询工具版本（dws `dev mcp tool versions`）。
    pub async fn list_mcp_tool_versions(
        &self,
        mcp_id: i64,
        tool_id: &str,
        cursor: Option<i64>,
        page_size: Option<i64>,
    ) -> ApiResult {
        let args = locator(mcp_id, tool_id).map(|mut a| {
            put_i(&mut a, "cursor", cursor);
            put_i(&mut a, "pageSize", page_size);
            a
        });
        self.mc_read("mcp_tool_versions", args).await
    }

    fn hsf_args(o: &McpHsfToolOptions, update: bool) -> DtResult<Obj> {
        let mut a = mcp_only(o.mcp_id)?;
        let flags = [
            ("tool-inputs", "toolInputs", &o.tool_inputs),
            ("input-mappings", "inputMappings", &o.input_mappings),
            ("tool-outputs", "toolOutputs", &o.tool_outputs),
            ("output-mappings", "outputMappings", &o.output_mappings),
        ];
        if !update {
            a.insert(
                "name".into(),
                json!(req_s(o.name.as_deref().unwrap_or(""), "name")?),
            );
            let hi = req_s(o.hsf_info.as_deref().unwrap_or(""), "hsf-info")?;
            a.insert("hsfInfo".into(), json_obj(&hi, "hsf-info")?);
            put_s(&mut a, "title", o.title.as_deref());
            put_s(&mut a, "description", o.description.as_deref());
            for (flag, key, v) in flags {
                put_arr(&mut a, flag, key, v.as_deref())?;
                if !a.contains_key(key) {
                    return Err(verr(format!(
                        "--{flag} 为必填（hsf 建造四件套；--tool-outputs 不精修显式传 '[]'）"
                    )));
                }
            }
        } else {
            a.insert(
                "toolId".into(),
                json!(tool_id(o.tool_id.as_deref().unwrap_or(""))?),
            );
            let base = a.len();
            put_s(&mut a, "name", o.name.as_deref());
            put_s(&mut a, "title", o.title.as_deref());
            put_s(&mut a, "description", o.description.as_deref());
            put_obj(&mut a, "hsf-info", "hsfInfo", o.hsf_info.as_deref())?;
            for (flag, key, v) in flags {
                put_arr(&mut a, flag, key, v.as_deref())?;
            }
            put_timeout_ook(&mut a, o.timeout, o.only_original_keys)?;
            if a.len() == base {
                return Err(verr(
                    "至少提供一项待更新字段（部分更新语义：只传要改的，未传保持原值）",
                ));
            }
            validate_upsert(&a)?;
            return Ok(a);
        }
        put_timeout_ook(&mut a, o.timeout, o.only_original_keys)?;
        validate_upsert(&a)?;
        Ok(a)
    }

    /// 创建 HSF 型 MCP 工具（dws `dev mcp tool create-hsf`）。
    pub async fn create_hsf_mcp_tool(&self, o: McpHsfToolOptions) -> ApiResult {
        self.mc_write(
            "创建 HSF MCP 工具",
            "mcp_tool_create_hsf",
            Self::hsf_args(&o, false),
        )
        .await
    }

    /// 更新 HSF 型 MCP 工具（dws `dev mcp tool update-hsf`，部分更新）。
    pub async fn update_hsf_mcp_tool(&self, o: McpHsfToolOptions) -> ApiResult {
        self.mc_write(
            "更新 HSF MCP 工具",
            "mcp_tool_update_hsf",
            Self::hsf_args(&o, true),
        )
        .await
    }

    /// 查询 HSF 接口方法与 DTO 字段（dws `dev mcp hsf method-list`）。
    pub async fn list_hsf_methods(
        &self,
        interface_name: &str,
        version: Option<&str>,
    ) -> ApiResult {
        let args = req_s(interface_name, "interface-name").map(|n| {
            let mut a = Obj::new();
            a.insert("interfaceName".into(), json!(n));
            put_s(&mut a, "version", version);
            a
        });
        self.mc_read("mcp_hsf_method_list", args).await
    }

    /* ---------------- auth ---------------- */

    /// 查询下游鉴权配置（dws `dev mcp auth get`）。
    pub async fn get_mcp_auth(&self, mcp_id: i64) -> ApiResult {
        self.mc_read("mcp_auth_config_get", mcp_only(mcp_id)).await
    }

    /// 保存下游鉴权配置（dws `dev mcp auth save`）。
    pub async fn save_mcp_auth(&self, o: McpAuthSaveOptions) -> ApiResult {
        let args = mcp_only(o.mcp_id).and_then(|mut a| {
            let t = req_s(&o.auth_type, "auth-type")?.to_uppercase();
            if !["NO_AUTH", "BASIC", "API_SECRET", "TOKEN", "SIGNATURE"].contains(&t.as_str()) {
                return Err(verr("--auth-type 只支持 NO_AUTH、BASIC、TOKEN 或 SIGNATURE（静态 API key 场景用 SIGNATURE 自定义字段+直引）"));
            }
            a.insert("authType".into(), json!(t));
            put_obj(&mut a, "basic-auth-config", "basicAuthConfig", o.basic_auth_config.as_deref())?;
            put_obj(
                &mut a,
                "api-secret-auth-config",
                "apiSecretAuthConfig",
                o.api_secret_auth_config.as_deref(),
            )?;
            put_obj(&mut a, "token-auth-config", "tokenAuthConfig", o.token_auth_config.as_deref())?;
            put_obj(
                &mut a,
                "signature-auth-config",
                "signatureAuthConfig",
                o.signature_auth_config.as_deref(),
            )?;
            Ok(a)
        });
        self.mc_write("保存 MCP 鉴权配置", "mcp_auth_config_save", args)
            .await
    }

    /* ---------------- credential ---------------- */

    /// 查询凭证账号（dws `dev mcp credential list`）。
    pub async fn list_mcp_credentials(
        &self,
        mcp_id: i64,
        cursor: Option<i64>,
        page_size: Option<i64>,
    ) -> ApiResult {
        let args = mcp_only(mcp_id).map(|mut a| {
            put_i(&mut a, "cursor", cursor);
            put_i(&mut a, "pageSize", page_size);
            a
        });
        self.mc_read("mcp_credential_list", args).await
    }

    fn cred_locator(mcp_id: i64, credential_id: i64) -> DtResult<Obj> {
        let mut a = mcp_only(mcp_id)?;
        a.insert(
            "credentialId".into(),
            json!(req_i(credential_id, "credential-id")?),
        );
        Ok(a)
    }

    /// 查询凭证账号详情（dws `dev mcp credential get`）。
    pub async fn get_mcp_credential(&self, mcp_id: i64, credential_id: i64) -> ApiResult {
        self.mc_read(
            "mcp_credential_get",
            Self::cred_locator(mcp_id, credential_id),
        )
        .await
    }

    /// 保存凭证账号（dws `dev mcp credential save`）。dry_run 时 content 以 `{"redacted":true}` 代替。
    pub async fn save_mcp_credential(&self, o: McpCredentialSaveOptions) -> ApiResult {
        let args = mcp_only(o.mcp_id).and_then(|mut a| {
            a.insert("name".into(), json!(req_s(&o.name, "name")?));
            let raw = o.content.as_deref().unwrap_or("").trim().to_string();
            let path = o.content_file.as_deref().unwrap_or("").trim().to_string();
            if !raw.is_empty() && !path.is_empty() {
                return Err(verr("--content 与 --content-file 只能使用一个"));
            }
            let raw = if !path.is_empty() {
                let p = safe_input_path(&self.options().cwd, &path)?;
                std::fs::read_to_string(&p)
                    .map_err(|e| verr(format!("读取 --content-file 失败: {e}")))?
                    .trim()
                    .to_string()
            } else {
                raw
            };
            if raw.is_empty() {
                return Err(verr("--content 或 --content-file 为必填"));
            }
            let content = match serde_json::from_str::<Value>(&raw) {
                Ok(v @ Value::Object(_)) => v,
                _ => return Err(verr("凭证 content 必须是 JSON 对象")),
            };
            a.insert(
                "content".into(),
                if self.options().dry_run {
                    json!({ "redacted": true })
                } else {
                    content
                },
            );
            put_i(&mut a, "credentialId", o.credential_id);
            Ok(a)
        });
        self.mc_write("保存 MCP 凭证", "mcp_credential_save", args)
            .await
    }

    /// 调试凭证账号（dws `dev mcp credential debug`）。
    pub async fn debug_mcp_credential(&self, mcp_id: i64, credential_id: i64) -> ApiResult {
        self.mc_write(
            "调试 MCP 凭证",
            "mcp_credential_debug",
            Self::cred_locator(mcp_id, credential_id),
        )
        .await
    }

    /// 绑定凭证到服务（dws `dev mcp credential bind`；带鉴权服务须在发布工具前绑定）。
    pub async fn bind_mcp_credential(&self, mcp_id: i64, credential_id: i64) -> ApiResult {
        self.mc_write(
            "绑定 MCP 凭证",
            "mcp_credential_bind",
            Self::cred_locator(mcp_id, credential_id),
        )
        .await
    }

    /// 解绑服务凭证（dws `dev mcp credential unbind`）。
    pub async fn unbind_mcp_credential(&self, mcp_id: i64) -> ApiResult {
        self.mc_write("解绑 MCP 凭证", "mcp_credential_unbind", mcp_only(mcp_id))
            .await
    }

    /// 删除凭证账号（dws `dev mcp credential delete`）。
    pub async fn delete_mcp_credential(&self, mcp_id: i64, credential_id: i64) -> ApiResult {
        self.mc_write(
            "删除 MCP 凭证",
            "mcp_credential_delete",
            Self::cred_locator(mcp_id, credential_id),
        )
        .await
    }

    /* ---------------- member ---------------- */

    /// 查询开发协作者（dws `dev mcp member list`）。
    pub async fn list_mcp_members(&self, mcp_id: i64) -> ApiResult {
        self.mc_read("mcp_member_list", mcp_only(mcp_id)).await
    }

    fn mcp_member_args(mcp_id: i64, user_ids: &str) -> DtResult<Obj> {
        let mut a = mcp_only(mcp_id)?;
        let ids = split_list(user_ids);
        if ids.is_empty() {
            return Err(verr("--user-ids 至少包含一个成员 staffId"));
        }
        a.insert("memberUserIds".into(), json!(ids));
        Ok(a)
    }

    /// 添加开发协作者（dws `dev mcp member add`）。`user_ids` 逗号 / 分号分隔的 staffId。
    pub async fn add_mcp_member(&self, mcp_id: i64, user_ids: &str) -> ApiResult {
        self.mc_write(
            "添加 MCP 协作者",
            "mcp_member_add",
            Self::mcp_member_args(mcp_id, user_ids),
        )
        .await
    }

    /// 移除开发协作者（dws `dev mcp member remove`）。
    pub async fn remove_mcp_member(&self, mcp_id: i64, user_ids: &str) -> ApiResult {
        self.mc_write(
            "移除 MCP 协作者",
            "mcp_member_remove",
            Self::mcp_member_args(mcp_id, user_ids),
        )
        .await
    }
}
