//! 高级权限与自定义角色、文件夹（分区）与节点管理。
use std::collections::HashSet;

use serde_json::{json, Value};

use super::util::*;
use crate::bot::{ApiResult, WriteMeta};
use crate::dingtalk::DtResult;

/// `create_role` / `update_role` 的参数。
#[derive(Debug, Clone, Default)]
pub struct AitableRoleOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Role ID（`role_update` 必填，数字 long 字符串；`role_create` 忽略）
    pub role_id: String,
    /// 角色名称（`role_create` 必填；`role_update` 可选）
    pub name: Option<String>,
    /// 角色类型
    pub role_type: Option<String>,
    /// 流转类型
    pub flow_type: Option<String>,
    /// 子角色 JSON 数组（或其 JSON 字符串），每项 `{targetId, targetType, authLevel, appId?, config?}`；
    /// 更新时服务端按 (targetId, targetType) 合并
    pub sub_roles: Option<Value>,
}

/// `update_role_members` 的参数。
#[derive(Debug, Clone, Default)]
pub struct AitableRoleMembersUpdateOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// 自定义角色 ID（必填）
    pub role_id: String,
    /// 完整目标成员数组（非空全替换，`[]` 清空，不接受 null），最多 200 项；
    /// 每项 `{id, memberType, memberIdBelongOrgId?}`，用户 id 填 uid，memberType 是字符串编码（"2"=用户）
    pub members: Value,
    /// 从 `list_roles` 回读的 defaultRole.mode：0=无兜底、1=指定自定义角色、2=继承文档权限（必填）
    pub default_role_mode: i64,
    /// `default_role_mode=1` 时必填：当前默认自定义角色 ID
    pub default_role_id: Option<String>,
}

/// `create_section` 的参数。
#[derive(Debug, Clone, Default)]
pub struct AitableSectionCreateOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// 文件夹名称（必填）
    pub name: String,
    /// 父文件夹 ID；`Some("")` / `None` 表示根目录
    pub parent_section_id: Option<String>,
    /// 0-based 位置；不传（或负数）追加到末尾
    pub index: Option<i64>,
}

/// `list_nodes` 的参数。
#[derive(Debug, Clone, Default)]
pub struct AitableSectionListNodesOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// 只返回该 nodeType（使用目录实际返回的类型值）
    pub node_type: Option<String>,
    /// 只返回该父分区的直接子项；`Some("")` 筛根目录
    pub parent_id: Option<String>,
}

/// `move_node` 的参数。
#[derive(Debug, Clone, Default)]
pub struct AitableSectionMoveNodeOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// 待移动节点 ID（文件夹 / 表 / 表单视图 / 仪表盘 / 文档 / 查询视图）（必填）
    pub node_id: String,
    /// 目标父文件夹 ID；空字符串表示 Base 根目录
    pub new_parent_section_id: String,
    /// Base 内节点的 0-based 全局下标；不传（或负数）不调整
    pub target_index: Option<i64>,
}

/// dws `parseRoleMembers`：JSON 数组，≤200 项，每项非空字符串 id / memberType（去空白后回写）。
fn parse_role_members(v: &Value) -> DtResult<Vec<Value>> {
    let mut members = match json_arg(v, "members") {
        Ok(Value::Array(a)) => a,
        Ok(Value::Null) => return Err(verr("--members 必须是 JSON 数组，不能是 null")),
        Ok(other) => {
            return Err(verr(format!(
                "--members 必须是 JSON 数组，got {}",
                type_name(&other)
            )))
        }
        Err(e) => return Err(verr(format!("--members 必须是 JSON 数组: {}", e.message))),
    };
    if members.len() > 200 {
        return Err(verr("--members 最多 200 项"));
    }
    for (i, m) in members.iter_mut().enumerate() {
        let id = m
            .get("id")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string());
        let ty = m
            .get("memberType")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string());
        match (m.as_object_mut(), id, ty) {
            (Some(obj), Some(id), Some(ty)) if !id.is_empty() && !ty.is_empty() => {
                obj.insert("id".into(), json!(id));
                obj.insert("memberType".into(), json!(ty));
            }
            _ => {
                return Err(verr(format!(
                    "--members[{i}] 必须包含非空 id 和 memberType"
                )))
            }
        }
    }
    Ok(members)
}

fn sub_roles(v: &Option<Value>) -> DtResult<Option<Value>> {
    match v {
        None => Ok(None),
        Some(raw) => match json_arg(raw, "sub-roles") {
            Ok(a @ Value::Array(_)) => Ok(Some(a)),
            Ok(other) => Err(verr(format!("--sub-roles 必须是 JSON 数组，got {}", type_name(&other)))),
            Err(e) => Err(verr(format!(
                "--sub-roles 解析失败: {}（需要 JSON 数组，每项 {{targetId, targetType, authLevel, appId?, config?}}）",
                e.message
            ))),
        },
    }
}

impl crate::products::AitableApi<'_> {
    /// 开启 Base 高级权限总开关（dws `aitable +advperm-enable` / `aitable advperm enable`）。
    pub async fn enable_advperm(&self, base_id: &str) -> ApiResult {
        let args = req(base_id, "base-id").map(|b| json!({"baseId": b, "enabled": true}));
        write_helper(
            self,
            WriteMeta::new("aitable 开启高级权限").to(json!({"baseId": base_id})),
            "set_advanced_permission",
            args,
        )
        .await
    }

    /// 关闭 Base 高级权限总开关，所有自定义角色失效（dws `aitable +advperm-disable` / `aitable advperm disable`）。
    pub async fn disable_advperm(&self, base_id: &str) -> ApiResult {
        let args = req(base_id, "base-id").map(|b| json!({"baseId": b, "enabled": false}));
        write_helper(
            self,
            WriteMeta::new("aitable 关闭高级权限").to(json!({"baseId": base_id})),
            "set_advanced_permission",
            args,
        )
        .await
    }

    /// 列出 Base 下全部角色（含系统角色，`system` 区分）（dws `aitable +role-list` / `aitable advperm role-list`）。
    pub async fn list_roles(&self, base_id: &str) -> ApiResult {
        match req(base_id, "base-id") {
            Ok(b) => read_helper(self, "list_roles", json!({"baseId": b})).await,
            Err(e) => err_result(HELPER, "list_roles", &e),
        }
    }

    /// 获取单个角色配置（dws `aitable +role-get` / `aitable advperm role-get`）。
    pub async fn get_role(&self, base_id: &str, role_id: &str) -> ApiResult {
        match (req(base_id, "base-id"), req(role_id, "role-id")) {
            (Ok(b), Ok(r)) => {
                read_helper(self, "get_role", json!({"baseId": b, "roleId": r})).await
            }
            (Err(e), _) | (_, Err(e)) => err_result(HELPER, "get_role", &e),
        }
    }

    /// 创建自定义角色（dws `aitable +role-create` / `aitable advperm role-create`）。`name` 必填。
    pub async fn create_role(&self, o: AitableRoleOptions) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let mut a = json!({
                "baseId": req(&o.base_id, "base-id")?,
                "name": req(o.name.as_deref().unwrap_or(""), "name")?,
            });
            if let Some(v) = &o.role_type {
                a["roleType"] = json!(v);
            }
            if let Some(v) = &o.flow_type {
                a["flowType"] = json!(v);
            }
            if let Some(s) = sub_roles(&o.sub_roles)? {
                a["subRoles"] = s;
            }
            Ok(a)
        })();
        write_helper(
            self,
            WriteMeta::new("aitable 创建角色").to(json!({"baseId": o.base_id, "name": o.name})),
            "create_role",
            args,
        )
        .await
    }

    /// 增量更新自定义角色，未传字段保持不变（dws `aitable +role-update` / `aitable advperm role-update`，工具 `patch_role`）。
    pub async fn update_role(&self, o: AitableRoleOptions) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let mut a = json!({"baseId": req(&o.base_id, "base-id")?, "roleId": req(&o.role_id, "role-id")?});
            for (k, v) in [
                ("name", &o.name),
                ("roleType", &o.role_type),
                ("flowType", &o.flow_type),
            ] {
                if let Some(v) = v {
                    a[k] = json!(v);
                }
            }
            if let Some(s) = sub_roles(&o.sub_roles)? {
                a["subRoles"] = s;
            }
            Ok(a)
        })();
        write_helper(
            self,
            WriteMeta::new("aitable 更新角色")
                .to(json!({"baseId": o.base_id, "roleId": o.role_id})),
            "patch_role",
            args,
        )
        .await
    }

    /// 删除自定义角色（不可逆）（dws `aitable +role-delete` / `aitable advperm role-delete`）。
    pub async fn delete_role(&self, base_id: &str, role_id: &str) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            Ok(json!({"baseId": req(base_id, "base-id")?, "roleId": req(role_id, "role-id")?}))
        })();
        write_helper(
            self,
            WriteMeta::new("aitable 删除角色").to(json!({"baseId": base_id, "roleId": role_id})),
            "delete_role",
            args,
        )
        .await
    }

    /// 向自定义角色增量追加成员，不移除现有成员（dws `aitable +role-members-add` / `aitable advperm role-members-add`）。
    ///
    /// `members` 规则见 [`AitableRoleMembersUpdateOptions::members`]；返回 MCP `data`（写后最新 `{roleId, members}`）。
    pub async fn add_role_members(
        &self,
        base_id: &str,
        role_id: &str,
        members: &Value,
    ) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            Ok(json!({
                "baseId": req(base_id, "base-id")?,
                "roleId": req(role_id, "role-id")?,
                "members": parse_role_members(members)?,
            }))
        })();
        write_data(
            self,
            WriteMeta::new("aitable 追加角色成员")
                .to(json!({"baseId": base_id, "roleId": role_id})),
            "add_role_members",
            args,
        )
        .await
    }

    /// 以完整成员列表替换自定义角色成员，并显式保留默认角色（dws `aitable +role-members-update` /
    /// `aitable advperm role-members-update`）。返回 MCP `data`。
    pub async fn update_role_members(
        &self,
        o: AitableRoleMembersUpdateOptions,
    ) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let mut a = json!({
                "baseId": req(&o.base_id, "base-id")?,
                "roleId": req(&o.role_id, "role-id")?,
                "members": parse_role_members(&o.members)?,
            });
            if !(0..=2).contains(&o.default_role_mode) {
                return Err(verr("--default-role-mode 仅支持 0、1 或 2"));
            }
            a["defaultRoleMode"] = json!(o.default_role_mode);
            if o.default_role_mode == 1 {
                let id = o
                    .default_role_id
                    .as_deref()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if id.is_empty() {
                    return Err(verr("--default-role-mode=1 时必须传 --default-role-id"));
                }
                a["defaultRoleId"] = json!(id);
            }
            Ok(a)
        })();
        write_data(
            self,
            WriteMeta::new("aitable 替换角色成员")
                .to(json!({"baseId": o.base_id, "roleId": o.role_id})),
            "update_role_members",
            args,
        )
        .await
    }

    /// 复制自定义角色配置（不复制成员）（dws `aitable +role-copy` / `aitable advperm role-copy`）。
    ///
    /// `name` 省略或空字符串时服务端使用「源角色名 副本」；返回 MCP `data`（新角色完整配置）。
    pub async fn copy_role(
        &self,
        base_id: &str,
        source_role_id: &str,
        name: Option<&str>,
    ) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let mut a = json!({"baseId": req(base_id, "base-id")?, "sourceRoleId": req(source_role_id, "source-role-id")?});
            if let Some(n) = name {
                a["name"] = json!(n);
            }
            Ok(a)
        })();
        write_data(
            self,
            WriteMeta::new("aitable 复制角色")
                .to(json!({"baseId": base_id, "sourceRoleId": source_role_id})),
            "copy_role",
            args,
        )
        .await
    }

    /// 查询用户在 Base 中实际命中的高级权限角色（dws `aitable +role-query-user` / `aitable advperm role-query-user`）。
    ///
    /// `target_uid` 是 uid（不是 userId）；省略查询当前调用人。返回 MCP `data`（`enabled` 与 `roles`）。
    pub async fn query_user_role(
        &self,
        base_id: &str,
        target_uid: Option<&str>,
    ) -> ApiResult {
        let tool = "query_user_roles";
        let base = match req(base_id, "base-id") {
            Ok(b) => b,
            Err(e) => return err_result(MAIN, tool, &e),
        };
        let mut a = json!({"baseId": base});
        if let Some(u) = target_uid {
            a["targetUid"] = json!(u);
        }
        read_data(self, MAIN, tool, a).await
    }

    /// 创建文件夹（分区）（dws `aitable +section-create` / `aitable section create`）。
    pub async fn create_section(&self, o: AitableSectionCreateOptions) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let mut a =
                json!({"baseId": req(&o.base_id, "base-id")?, "name": req(&o.name, "name")?});
            if let Some(p) = &o.parent_section_id {
                a["parentSectionId"] = json!(p);
            }
            if let Some(i) = o.index.filter(|i| *i >= 0) {
                a["index"] = json!(i);
            }
            Ok(a)
        })();
        write_helper(
            self,
            WriteMeta::new("aitable 创建文件夹").to(json!({"baseId": o.base_id, "name": o.name})),
            "create_section",
            args,
        )
        .await
    }

    /// 重命名文件夹（dws `aitable +section-rename` / `aitable section rename`）。
    pub async fn rename_section(
        &self,
        base_id: &str,
        section_id: &str,
        new_name: &str,
    ) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            Ok(json!({
                "baseId": req(base_id, "base-id")?,
                "sectionId": req(section_id, "section-id")?,
                "newName": req(new_name, "new-name")?,
            }))
        })();
        write_helper(
            self,
            WriteMeta::new("aitable 重命名文件夹")
                .to(json!({"baseId": base_id, "sectionId": section_id})),
            "rename_section",
            args,
        )
        .await
    }

    /// 删除文件夹（dws `aitable +section-delete` / `aitable section delete`）。
    pub async fn delete_section(&self, base_id: &str, section_id: &str) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            Ok(
                json!({"baseId": req(base_id, "base-id")?, "sectionId": req(section_id, "section-id")?}),
            )
        })();
        write_helper(
            self,
            WriteMeta::new("aitable 删除文件夹")
                .to(json!({"baseId": base_id, "sectionId": section_id})),
            "delete_section",
            args,
        )
        .await
    }

    /// 调整文件夹顺序（dws `aitable +section-reorder` / `aitable section reorder`）。`target_index` 为 0-based。
    pub async fn reorder_sections(
        &self,
        base_id: &str,
        section_id: &str,
        target_index: i64,
    ) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            Ok(json!({
                "baseId": req(base_id, "base-id")?,
                "sectionId": req(section_id, "section-id")?,
                "targetIndex": target_index,
            }))
        })();
        write_helper(
            self,
            WriteMeta::new("aitable 调整文件夹顺序")
                .to(json!({"baseId": base_id, "sectionId": section_id})),
            "reorder_section",
            args,
        )
        .await
    }

    /// 列出空文件夹（dws `aitable +section-list-empty` / `aitable section list-empty`）。
    pub async fn list_empty_sections(&self, base_id: &str) -> ApiResult {
        match req(base_id, "base-id") {
            Ok(b) => read_helper(self, "list_empty_sections", json!({"baseId": b})).await,
            Err(e) => err_result(HELPER, "list_empty_sections", &e),
        }
    }

    /// 列出 Base 全部节点（dws `aitable +section-list-nodes` / `aitable section list-nodes`）。
    ///
    /// 不筛选时返回原始目录；给了 `node_type` / `parent_id` 时严格校验每项 nodeId / nodeType / parentSectionId
    /// 后过滤，返回 `{baseId, count, nodes}`。
    pub async fn list_nodes(&self, o: AitableSectionListNodesOptions) -> ApiResult {
        let tool = "list_nsheet_nodes";
        let base = match req(&o.base_id, "base-id") {
            Ok(b) => b,
            Err(e) => return err_result(HELPER, tool, &e),
        };
        if o.node_type.is_none() && o.parent_id.is_none() {
            return read_helper(self, tool, json!({"baseId": base})).await;
        }
        let (product, r) = rd_helper(self, tool, json!({"baseId": base})).await;
        let data = match r {
            Ok(d) => d,
            Err(e) => return err_result(&product, tool, &e),
        };
        let bad =
            |m: &str| err_with_data(&product, tool, &aerr("invalid_response", m), data.clone());
        let Some(nodes) = find_named_list(&data, &["items", "nodes"]) else {
            return bad("list_nsheet_nodes did not return an explicit node collection");
        };
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for n in nodes {
            let id = n.get("nodeId").and_then(Value::as_str).unwrap_or("");
            if id.is_empty() || !seen.insert(id.to_string()) {
                return bad("node collection has missing or duplicate nodeId");
            }
            let kind = n.get("nodeType").and_then(Value::as_str).unwrap_or("");
            if kind.is_empty() {
                return bad("node collection lacks nodeType");
            }
            let Some(parent) = n.get("parentSectionId").and_then(Value::as_str) else {
                return bad("node collection lacks parentSectionId");
            };
            if o.node_type.as_deref().is_some_and(|t| t != kind) {
                continue;
            }
            if o.parent_id.as_deref().is_some_and(|p| p != parent) {
                continue;
            }
            out.push(n.clone());
        }
        ok_result(
            &product,
            tool,
            json!({"baseId": base, "count": out.len(), "nodes": out}),
        )
    }

    /// 移动节点到其他文件夹 / 位置（dws `aitable +section-move-node` / `aitable section move-node`）。
    pub async fn move_node(&self, o: AitableSectionMoveNodeOptions) -> ApiResult {
        let args = (|| -> DtResult<Value> {
            let mut a = json!({
                "baseId": req(&o.base_id, "base-id")?,
                "nodeId": req(&o.node_id, "node-id")?,
                "newParentSectionId": o.new_parent_section_id,
            });
            if let Some(i) = o.target_index.filter(|i| *i >= 0) {
                a["targetIndex"] = json!(i);
            }
            Ok(a)
        })();
        write_helper(
            self,
            WriteMeta::new("aitable 移动节点")
                .to(json!({"baseId": o.base_id, "nodeId": o.node_id})),
            "move_nsheet_node",
            args,
        )
        .await
    }
}
