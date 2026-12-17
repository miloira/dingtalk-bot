//! dws `dev liteapp ...`（轻应用：创建即发布的快捷入口 + OAuth），`internal/helpers/dev_liteapp.go`。
//! 与 `dev app` 一样走产品 `devapp`（op-app 网关），结果原样透传。
use serde_json::{json, Value};

use super::shortcuts::{Obj, P};
use crate::bot::{ApiResult, WriteMeta};
use crate::dingtalk::DtResult;
use crate::products::oa::common::{fail, verr};

/// `dev liteapp create`
#[derive(Debug, Clone, Default)]
pub struct LiteappCreateOptions {
    /// 应用名称（必填）
    pub name: String,
    /// 移动端首页地址（必填）
    pub homepage_url: String,
    /// 描述（必填）
    pub desc: String,
    /// PC 端地址
    pub pc_url: Option<String>,
    /// 图标 mediaId
    pub icon_media_id: Option<String>,
    /// 幂等请求 ID
    pub request_id: Option<String>,
}

/// `dev liteapp update <unifiedAppId>`（至少一项；显式给出的字段不能是空串）
#[derive(Debug, Clone, Default)]
pub struct LiteappUpdateOptions {
    pub unified_app_id: String,
    pub name: Option<String>,
    pub homepage_url: Option<String>,
    pub pc_url: Option<String>,
    pub desc: Option<String>,
    pub icon_media_id: Option<String>,
    /// OAuth 回调地址，逗号分隔（不允许空地址）
    pub redirect_uris: Option<String>,
}

fn trimmed(v: Option<&str>) -> Option<String> {
    v.map(str::trim).filter(|s| !s.is_empty()).map(String::from)
}

fn app_id_args(id: &str) -> DtResult<Obj> {
    let t = id.trim();
    if t.is_empty() {
        return Err(verr("缺少 <unifiedAppId>"));
    }
    let mut a = Obj::new();
    a.insert("unifiedAppId".into(), json!(t));
    Ok(a)
}

impl crate::products::DevappApi<'_> {
    async fn la_write(&self, label: &str, tool: &str, args: DtResult<Obj>) -> ApiResult {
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

    async fn la_read(&self, tool: &str, args: DtResult<Obj>) -> ApiResult {
        match args {
            Ok(a) => self.read(P, tool, Value::Object(a)).await,
            Err(e) => fail(P, tool, e),
        }
    }

    /// 创建轻应用（dws `dev liteapp create`）。
    pub async fn create_liteapp(&self, o: LiteappCreateOptions) -> ApiResult {
        let args = (|| {
            let mut a = Obj::new();
            for (k, v, flag) in [
                ("name", &o.name, "name"),
                ("homepageUrl", &o.homepage_url, "homepage-url"),
            ] {
                let t = v.trim();
                if t.is_empty() {
                    return Err(verr(format!("--{flag} 不能为空")));
                }
                a.insert(k.into(), json!(t));
            }
            if let Some(p) = trimmed(o.pc_url.as_deref()) {
                a.insert("pcUrl".into(), json!(p));
            }
            let d = o.desc.trim();
            if d.is_empty() {
                return Err(verr("--desc 不能为空"));
            }
            a.insert("desc".into(), json!(d));
            if let Some(p) = trimmed(o.icon_media_id.as_deref()) {
                a.insert("iconMediaId".into(), json!(p));
            }
            if let Some(p) = trimmed(o.request_id.as_deref()) {
                a.insert("requestId".into(), json!(p));
            }
            Ok(a)
        })();
        self.la_write("创建轻应用", "create_lite_app", args).await
    }

    /// 修改轻应用（dws `dev liteapp update <unifiedAppId>`）。
    pub async fn update_liteapp(&self, o: LiteappUpdateOptions) -> ApiResult {
        let args = (|| {
            let mut a = app_id_args(&o.unified_app_id)?;
            for (k, v, flag) in [
                ("name", &o.name, "name"),
                ("homepageUrl", &o.homepage_url, "homepage-url"),
                ("pcUrl", &o.pc_url, "pc-url"),
                ("desc", &o.desc, "desc"),
                ("iconMediaId", &o.icon_media_id, "icon-media-id"),
            ] {
                if let Some(s) = v {
                    if s.trim().is_empty() {
                        return Err(verr(format!("--{flag} 不能为空；不修改请勿传空串")));
                    }
                    a.insert(k.into(), json!(s.trim()));
                }
            }
            if let Some(raw) = &o.redirect_uris {
                if raw.trim().is_empty() {
                    return Err(verr("--redirect-uris 不能为空；不修改请勿传空串"));
                }
                if raw.split(',').any(|p| p.trim().is_empty()) {
                    return Err(verr("--redirect-uris 不允许包含空地址"));
                }
                let uris: Vec<&str> = raw.split(',').map(str::trim).collect();
                a.insert("redirectUris".into(), json!(uris));
            }
            if a.len() == 1 {
                return Err(verr("至少提供一项：--name、--homepage-url、--pc-url、--desc、--icon-media-id 或 --redirect-uris"));
            }
            Ok(a)
        })();
        self.la_write("修改轻应用", "update_lite_app", args).await
    }

    /// 删除轻应用（dws `dev liteapp delete <unifiedAppId>`）。
    pub async fn delete_liteapp(&self, unified_app_id: &str) -> ApiResult {
        self.la_write("删除轻应用", "delete_lite_app", app_id_args(unified_app_id))
            .await
    }

    /// 查询我创建的轻应用（dws `dev liteapp list`）。`size` 1-50（默认 20），`offset` >= 0。
    pub async fn list_liteapps(&self, size: Option<i64>, offset: Option<i64>) -> ApiResult {
        let args = (|| {
            let size = size.unwrap_or(20);
            if !(1..=50).contains(&size) {
                return Err(verr("--size 必须是 1 到 50 之间的整数"));
            }
            let mut a = Obj::new();
            a.insert("pageSize".into(), json!(size));
            if let Some(off) = offset {
                if off < 0 {
                    return Err(verr("--offset 必须是非负整数"));
                }
                a.insert("offset".into(), json!(off));
            }
            Ok(a)
        })();
        self.la_read("list_lite_apps", args).await
    }

    /// 查询轻应用详情（dws `dev liteapp detail <unifiedAppId>`）。
    pub async fn get_liteapp(&self, unified_app_id: &str) -> ApiResult {
        self.la_read("get_lite_app_detail", app_id_args(unified_app_id))
            .await
    }

    /// 查询轻应用凭证（dws `dev liteapp credential <unifiedAppId>`，含密钥）。
    pub async fn get_liteapp_credential(&self, unified_app_id: &str) -> ApiResult {
        self.la_read("get_lite_app_credentials", app_id_args(unified_app_id))
            .await
    }
}
