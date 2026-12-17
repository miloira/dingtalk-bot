//! `aitable supabase api-key create|list|revoke`：SQL Sheet API Key 管理（旧路径 `aitable api-key ...` 等价）。
//!
//! 移植自 dws `internal/helpers/aitable_api_key.go`（`callAitableAPIKeyResult`、`decodeAPIKeyData`、
//! `canonicalAPIKeyID`）与 `internal/aitableprotocol/sql_sheet_key.go`（`SQLSheetKeyFailure`、
//! `SQLSheetKeyResponseError`）。失败信息一律投影为安全的固定文案（不回显上游错误正文），结果未知时
//! 先用 list 核对，不自动重试、撤销或重新创建。

use serde_json::{json, Value};

use super::common::*;
use crate::bot::{ApiResult, WriteMeta};
use crate::dingtalk::{DtError, ErrorKind};
use crate::products::oa::common::verr;

const CREATE: &str = "create_sql_sheet_api_key";
const LIST: &str = "list_sql_sheet_api_keys";
const REVOKE: &str = "revoke_sql_sheet_api_key";

/// dws `aitableprotocol.SQLSheetKeyFailure`：已知错误码 → 可输出的安全文案；错误码写进 `error_code`。
fn failure(code: &str) -> DtError {
    let (code, msg) = match code {
        "403" => (code, "需要文档 MANAGER 权限"),
        "404" => (code, "目标资源不存在"),
        "SQL_SHEET_API_KEY_ALREADY_EXISTS" => (code, "已有有效 Key；使用 list 核对，不自动覆盖"),
        "600" | "INVALID_PARAM" | "INVALID_SQL_SHEET_API_KEY_REQUEST" => (code, "请求参数无效"),
        "RATE_LIMIT_EXCEEDED" => (code, "API Key 管理请求已被限流；本次不自动重试"),
        "INTERNAL_ERROR"
        | "INVALID_SQL_SHEET_API_KEY_RESPONSE"
        | "SQL_SHEET_API_KEY_OPERATION_FAILED" => (
            code,
            "调用失败或结果未确认；先用 list 核对，不自动重试、撤销或重新创建",
        ),
        _ => (
            "SQL_SHEET_API_KEY_OPERATION_FAILED",
            "调用失败或结果未确认；先用 list 核对，不自动重试、撤销或重新创建",
        ),
    };
    DtError::api(msg).with_code(code)
}

/// dws `aitableprotocol.SQLSheetKeyCallError`：调用层错误 → 安全错误（未登录保留登录提示）。
fn call_error(kind: Option<ErrorKind>, code: &str, message: &str) -> DtError {
    if kind == Some(ErrorKind::NotLoggedIn)
        || code == "not_authenticated"
        || message.contains("未登录")
    {
        return DtError::not_logged_in("未登录，请先执行 dws auth login")
            .with_code("not_authenticated");
    }
    if kind == Some(ErrorKind::Validation) {
        return verr("调用前检查失败；请检查当前配置和请求参数")
            .with_code("sql_sheet_api_key_setup_failed");
    }
    failure(code)
}

fn fail_result(tool: &str, e: &DtError, args: Option<Value>) -> ApiResult {
    ApiResult {
        arguments: args,
        ..fail_at(MAIN, tool, e)
    }
}

/// dws `canonicalAPIKeyID`：只接受小写、带连字符的规范 UUID。
fn canonical_key_id(v: &str) -> bool {
    uuid::Uuid::parse_str(v).is_ok_and(|id| id.to_string() == v)
}

/// dws `decodeAPIKeyData`：必须是 JSON 对象，只允许声明的字段（大小写变体也拒绝）。
fn strict_object<'a>(v: &'a Value, fields: &[&str]) -> Option<&'a Obj> {
    let m = v.as_object()?;
    m.keys().all(|k| fields.contains(&k.as_str())).then_some(m)
}

/// Go 解码进 `string` 字段：缺失或 null 为空串，其它类型解码失败（None）。
fn str_field<'a>(m: &'a Obj, k: &str) -> Option<&'a str> {
    match m.get(k) {
        None | Some(Value::Null) => Some(""),
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}

/// Go 解码进 `*int64` 字段：缺失或 null 为 None（外层 Some），非整数解码失败（外层 None）。
fn int_field(m: &Obj, k: &str) -> Option<Option<i64>> {
    match m.get(k) {
        None | Some(Value::Null) => Some(None),
        Some(v) => v.as_i64().map(Some),
    }
}

/// keyId 规范 UUID、status=ACTIVE、createdAt 为非负整数。
fn valid_meta(m: &Obj) -> Option<()> {
    let id = str_field(m, "keyId")?;
    let status = str_field(m, "status")?;
    let at = int_field(m, "createdAt")??;
    (canonical_key_id(id) && status == "ACTIVE" && at >= 0).then_some(())
}

/// dws `callAitableAPIKeyResult`：校验信封与凭据数据，只投影声明的输出字段。
fn project(tool: &str, raw: &Value, key_id: &str) -> Result<Value, DtError> {
    let Some(body) = raw.as_object() else {
        return Err(failure(""));
    };
    // 信封键必须规范（status / data / error 的大小写变体视为无效）；传输层附加的 success 忽略。
    for k in body.keys() {
        if ["status", "data", "error"]
            .iter()
            .any(|c| k != c && k.eq_ignore_ascii_case(c))
        {
            return Err(failure(""));
        }
    }
    // dws SQLSheetKeyResponseError：status=success 且 error 为 null / 缺失 / 空对象才算成功。
    let status = body
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let error = body.get("error").unwrap_or(&Value::Null);
    let no_error = error.is_null() || error.as_object().is_some_and(|e| e.is_empty());
    if status != "success" || !no_error {
        let code = error
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or_default();
        return Err(failure(code));
    }
    let data = body.get("data").unwrap_or(&Value::Null);
    let bad = || failure("");
    match tool {
        CREATE => {
            let m =
                strict_object(data, &["keyId", "status", "createdAt", "apiKey"]).ok_or_else(bad)?;
            valid_meta(m).ok_or_else(bad)?;
            let api_key = str_field(m, "apiKey").ok_or_else(bad)?;
            if api_key.trim().is_empty() {
                return Err(bad());
            }
            Ok(json!({
                "keyId": m["keyId"],
                "status": m["status"],
                "createdAt": m["createdAt"],
                "apiKey": api_key,
            }))
        }
        LIST => {
            let m = strict_object(data, &["keys"]).ok_or_else(bad)?;
            let keys = m.get("keys").and_then(Value::as_array).ok_or_else(bad)?;
            if keys.len() > 1 {
                return Err(bad());
            }
            let mut out = Vec::new();
            for k in keys {
                let km = strict_object(k, &["keyId", "status", "createdAt", "createdBy"])
                    .ok_or_else(bad)?;
                valid_meta(km).ok_or_else(bad)?;
                let mut item = json!({
                    "keyId": km["keyId"],
                    "status": km["status"],
                    "createdAt": km["createdAt"],
                });
                match km.get("createdBy") {
                    None | Some(Value::Null) => {}
                    Some(a) => {
                        let am = strict_object(a, &["userId", "corpId"]).ok_or_else(bad)?;
                        let user = str_field(am, "userId").ok_or_else(bad)?;
                        let corp = str_field(am, "corpId").ok_or_else(bad)?;
                        if user.trim().is_empty() || corp.trim().is_empty() {
                            return Err(bad());
                        }
                        item["createdBy"] = json!({ "userId": user, "corpId": corp });
                    }
                }
                out.push(item);
            }
            Ok(json!({ "keys": out }))
        }
        _ => {
            let m = strict_object(data, &["keyId", "revoked"]).ok_or_else(bad)?;
            let id = str_field(m, "keyId").ok_or_else(bad)?;
            let revoked = match m.get("revoked") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err(bad()),
            };
            if id != key_id || !revoked {
                return Err(bad());
            }
            Ok(json!({ "keyId": id, "revoked": true }))
        }
    }
}

fn base_arg(base_id: &str) -> Result<String, DtError> {
    let b = base_id.trim();
    if b.is_empty() {
        Err(verr("缺少必填参数 --base-id"))
    } else {
        Ok(b.to_string())
    }
}

impl crate::products::AitableApi<'_> {
    /// 为 Base 创建 SQL Sheet API Key（dws `aitable supabase api-key create`，旧路径 `aitable api-key create`）。
    ///
    /// 要求 Base 管理权限（MANAGER）。完整凭据 `apiKey` 仅在创建成功时返回一次；已有有效凭据时创建失败
    /// （`SQL_SHEET_API_KEY_ALREADY_EXISTS`）。结果未知时先用 [`Self::list_api_keys`] 核对，不要自动重试。
    /// 成功 `data = {keyId, status:"ACTIVE", createdAt, apiKey}`。
    pub async fn create_api_key(&self, base_id: &str) -> ApiResult {
        let base = match base_arg(base_id) {
            Ok(b) => b,
            Err(e) => return fail_at(MAIN, CREATE, &e),
        };
        let args = json!({ "baseId": base });
        let r = self
            .write(
                WriteMeta::new("aitable 创建 SQL Sheet API Key").to(json!({ "baseId": base })),
                MAIN,
                CREATE,
                Ok(args.clone()),
            )
            .await;
        self.aitable_api_key_finish(CREATE, r, args, "")
    }

    /// 查询 Base 的有效 SQL Sheet API Key 元数据（dws `aitable supabase api-key list`，旧路径 `aitable api-key list`）。
    ///
    /// 要求 MANAGER 权限；返回 0 或 1 个凭据的元数据 `data = {keys:[{keyId, status, createdAt, createdBy?:{userId, corpId}}]}`，
    /// 不返回完整凭据。
    pub async fn list_api_keys(&self, base_id: &str) -> ApiResult {
        let base = match base_arg(base_id) {
            Ok(b) => b,
            Err(e) => return fail_at(MAIN, LIST, &e),
        };
        let args = json!({ "baseId": base });
        let r = match call(self, MAIN, LIST, args.clone()).await {
            Ok(v) => ok_at(MAIN, LIST, v),
            Err(e) => {
                return fail_result(
                    LIST,
                    &call_error(Some(e.kind), e.code.as_deref().unwrap_or(""), &e.message),
                    Some(args),
                )
            }
        };
        self.aitable_api_key_finish(LIST, r, args, "")
    }

    /// 撤销 Base 的 SQL Sheet API Key（dws `aitable supabase api-key revoke`，旧路径 `aitable api-key revoke`）。
    ///
    /// `key_id` 必须是同一 Base 创建或查询返回的小写规范 UUID；不存在或已撤销时同样成功。
    /// 成功 `data = {keyId, revoked:true}`。
    pub async fn revoke_api_key(&self, base_id: &str, key_id: &str) -> ApiResult {
        let prepared = (|| {
            let base = base_arg(base_id)?;
            let key = key_id.trim();
            if key.is_empty() {
                return Err(verr("缺少必填参数 --key-id"));
            }
            if !canonical_key_id(key) {
                return Err(verr("--key-id 必须为小写规范 UUID"));
            }
            Ok(json!({ "baseId": base, "keyId": key }))
        })();
        let args = match prepared {
            Ok(a) => a,
            Err(e) => return fail_at(MAIN, REVOKE, &e),
        };
        let key = args["keyId"].as_str().unwrap_or_default().to_string();
        let r = self
            .write(
                WriteMeta::new("aitable 撤销 SQL Sheet API Key")
                    .to(json!({ "baseId": args["baseId"], "keyId": key })),
                MAIN,
                REVOKE,
                Ok(args.clone()),
            )
            .await;
        self.aitable_api_key_finish(REVOKE, r, args, &key)
    }

    fn aitable_api_key_finish(
        &self,
        tool: &str,
        r: ApiResult,
        args: Value,
        key_id: &str,
    ) -> ApiResult {
        if r.dry_run {
            return r;
        }
        if !r.ok {
            let e = call_error(
                None,
                r.error_code.as_deref().unwrap_or_default(),
                r.error.as_deref().unwrap_or_default(),
            );
            return fail_result(tool, &e, Some(args));
        }
        match project(tool, r.data.as_ref().unwrap_or(&Value::Null), key_id) {
            Ok(data) => ApiResult {
                ok: true,
                data: Some(data),
                tool: Some(format!("{MAIN}/{tool}")),
                arguments: Some(args),
                ..Default::default()
            },
            Err(e) => fail_result(tool, &e, Some(args)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "3f2c1d4e-5a6b-4c7d-8e9f-0a1b2c3d4e5f";

    #[test]
    fn uuid_rules() {
        assert!(canonical_key_id(ID));
        assert!(!canonical_key_id(&ID.to_uppercase()));
        assert!(!canonical_key_id(&ID.replace('-', "")));
    }

    #[test]
    fn projection() {
        let ok = json!({"status":"success","success":true,"data":{"keyId":ID,"status":"ACTIVE","createdAt":1,"apiKey":"sk"},"error":{}});
        assert_eq!(project(CREATE, &ok, "").unwrap()["apiKey"], "sk");
        let extra = json!({"status":"success","data":{"keyId":ID,"status":"ACTIVE","createdAt":1,"apiKey":"sk","x":1}});
        assert!(project(CREATE, &extra, "").is_err());
        let variant = json!({"Status":"success","status":"success","data":{"keys":[]}});
        assert!(project(LIST, &variant, "").is_err());
        let err = json!({"status":"failed","error":{"code":"403"}});
        assert_eq!(
            project(LIST, &err, "").unwrap_err().code.as_deref(),
            Some("403")
        );
        let two = json!({"status":"success","data":{"keys":[{"keyId":ID,"status":"ACTIVE","createdAt":1},{"keyId":ID,"status":"ACTIVE","createdAt":2}]}});
        assert!(project(LIST, &two, "").is_err());
        let rev = json!({"status":"success","data":{"keyId":ID,"revoked":true}});
        assert!(project(REVOKE, &rev, ID).is_ok());
        assert!(project(REVOKE, &rev, "other").is_err());
        assert_eq!(
            failure("weird").code.as_deref(),
            Some("SQL_SHEET_API_KEY_OPERATION_FAILED")
        );
    }
}
