//! dws `wiki`（知识库）原生移植：`internal/helpers/wiki.go` 的 `wiki space / member / permission / node / feed *`，
//! `internal/shortcut/wiki` 的 `wiki +xxx` 快捷命令，以及 `smart/resolve_space.go`、`smart/wiki_new_doc.go`。
//! 节点操作走 `doc` MCP，空间 / 成员 / 动态走 `wiki` MCP。dws 的 `wiki create|get|list|search|delete`、
//! `wiki file *`、`wiki doc *` 只是隐藏代理别名，不单独移植。
//!
//! 方法名以 `wiki_` 开头；与子命令重名的快捷命令读用 `_strict`、写用 `_verified` 后缀。

use std::collections::HashSet;

use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, WriteMeta};
use crate::dingtalk::{DtError, DtResult};
use crate::products::drive::common::{
    finish, first_string, members, members_exclusive, nested_string, obj, perm_page_size, proceed,
    project_rows, project_rows_keep, require_collection, require_object, require_response,
    require_write, rerr, role, role_list, settle, some, user_ids, validate_doc_folder, verr,
    Aliases, FResult, Fail, Obj,
};

/// `wiki member add` / `update` / `remove`
#[derive(Debug, Clone, Default)]
pub struct WikiMemberOptions {
    /// 知识库 ID 或 URL（必填）
    pub workspace: String,
    /// 旧格式：userId 逗号分隔（单次最多 30 个）
    pub users: Option<String>,
    /// 旧格式必填：MANAGER / EDITOR / DOWNLOADER / READER（大小写不敏感；remove 不用）
    pub role: Option<String>,
    /// 新格式：成员 JSON 数组（USER/DEPT/CONVERSATION/TAG），与 users 互斥
    pub members: Option<String>,
    /// 是否通知（仅新格式；remove 不用）
    pub notify: Option<bool>,
}

/// `wiki permission set-share-scope`
#[derive(Debug, Clone, Default)]
pub struct WikiShareScopeOptions {
    /// 知识库 ID 或 URL（必填）
    pub workspace: String,
    /// PRIVATE / ORGANIZATION / PUBLIC（必填）
    pub visibility: String,
    /// 默认角色 READER / DOWNLOADER / EDITOR（PUBLIC 仅 READER / DOWNLOADER）
    pub role: Option<String>,
    /// 企业内公开是否包含合作伙伴（仅 ORGANIZATION）
    pub partner: Option<bool>,
    /// 组织内可搜索（仅 ORGANIZATION）
    pub can_search: Option<bool>,
    /// 组织内可推荐（仅 ORGANIZATION）
    pub can_recommend: Option<bool>,
}

/// `wiki node search`
#[derive(Debug, Clone, Default)]
pub struct WikiNodeSearchOptions {
    /// 知识库 ID（必填）
    pub workspace: String,
    /// 关键词（必填）
    pub query: String,
    /// 扩展名过滤，如 adoc / asheet / pdf
    pub extensions: Vec<String>,
    /// 每页数量（默认 10，最大 30）
    pub limit: Option<i64>,
    pub cursor: Option<String>,
}

/// 快捷命令的自动翻页参数（dws `--page-all / --page-limit / --max-items / --page-delay`）。
#[derive(Debug, Clone, Default)]
pub struct WikiPageOptions {
    /// 分页游标
    pub cursor: Option<String>,
    /// 沿游标取完所有页
    pub page_all: bool,
    /// 自动翻页最多页数（默认 20，> 0）
    pub page_limit: Option<i64>,
    /// 最多累计条数（≥ 0，0 不限；仅 page_all）
    pub max_items: Option<i64>,
    /// 页间等待毫秒（仅 page_all）
    pub page_delay_ms: Option<u64>,
}

/// `wiki +node-list`
#[derive(Debug, Clone, Default)]
pub struct WikiNodeListOptions {
    /// 知识库 ID（必填）
    pub workspace: String,
    /// 父节点 ID
    pub folder: Option<String>,
    /// 每页数量 1-50（默认 50）
    pub limit: Option<i64>,
    pub page: WikiPageOptions,
}

/// `wiki +node-search`
#[derive(Debug, Clone, Default)]
pub struct WikiNodeSearchStrictOptions {
    /// 知识库 ID（必填）
    pub workspace: String,
    /// 关键词（必填）
    pub query: String,
    pub extensions: Option<Vec<String>>,
    /// 每页数量 1-30（默认 10）
    pub limit: Option<i64>,
    pub page: WikiPageOptions,
}

/// `wiki +feed-list`
#[derive(Debug, Clone, Default)]
pub struct WikiFeedListStrictOptions {
    /// 知识库 ID 或 URL（必填）
    pub workspace: String,
    /// 每页数量 1-20（默认 10）
    pub limit: Option<i64>,
    /// 排除普通文件动态
    pub exclude_file: Option<bool>,
    pub page: WikiPageOptions,
}

const SPACE_KEYS: &[&str] = &["wikiSpaces", "spaces"];

const NODE_ALIASES: Aliases = &[
    ("nodeId", &["nodeId", "id", "dentryUuid", "fileId"]),
    ("name", &["name", "title", "nodeName", "fileName"]),
    ("type", &["type", "nodeType", "docType", "fileType"]),
    ("extension", &["extension", "fileExtension", "docType"]),
    ("contentType", &["contentType"]),
    ("hasChildren", &["hasChildren"]),
    ("folderId", &["folderId", "parentFolderId", "parentId"]),
    (
        "parentFolderId",
        &["parentFolderId", "folderId", "parentId"],
    ),
    ("workspaceId", &["workspaceId", "spaceId"]),
    ("url", &["docUrl", "url", "webUrl"]),
];

fn project_node(m: &Obj) -> Value {
    project_rows_keep(&[Value::Object(m.clone())], NODE_ALIASES).remove(0)
}

/// dws `wikiNodeType`。
fn wiki_node_type(m: &Obj) -> String {
    let e = first_string(m, &["extension", "fileExtension", "docType"]);
    if !e.is_empty() {
        return e.trim_start_matches('.').to_lowercase();
    }
    first_string(m, &["type", "nodeType", "fileType", "contentType"]).to_lowercase()
}

/// dws `addWikiPagination`。
fn add_wiki_pagination(out: &mut Map<String, Value>, page: &Obj) {
    for (s, d) in [
        ("nextCursor", "nextCursor"),
        ("nextToken", "nextCursor"),
        ("nextPageToken", "nextCursor"),
        ("pageToken", "nextCursor"),
        ("hasMore", "hasMore"),
        ("truncated", "truncated"),
        ("totalCount", "totalCount"),
        ("autoPageComplete", "autoPageComplete"),
        ("autoPageStopReason", "autoPageStopReason"),
        ("pagesFetched", "pagesFetched"),
    ] {
        if let Some(v) = page.get(s).filter(|v| !v.is_null()) {
            out.insert(d.into(), v.clone());
        }
    }
}

/// dws `wikiStringInt`。
fn string_int(name: &str, raw: Option<&str>, fallback: i64, min: i64, max: i64) -> DtResult<i64> {
    let Some(r) = raw.filter(|s| !s.is_empty()) else {
        return Ok(fallback);
    };
    match r.parse::<i64>() {
        Ok(v) if (min..=max).contains(&v) => Ok(v),
        _ => Err(verr(format!("--{name} 必须是 {min}-{max} 之间的整数"))),
    }
}

fn validate_page(p: &WikiPageOptions) -> DtResult<()> {
    if !p.page_all && (p.max_items.is_some() || p.page_delay_ms.is_some()) {
        return Err(verr(
            "--max-items/--page-delay 仅与 --page-all 一起使用；值必须大于等于 0",
        ));
    }
    if p.max_items.is_some_and(|m| m < 0) {
        return Err(verr("--max-items 必须大于等于 0"));
    }
    if p.page_all && p.page_limit.unwrap_or(20) < 1 {
        return Err(verr("--page-limit 必须大于 0"));
    }
    Ok(())
}

/// dws `findMyDocumentsSpace` / `wikiSpaceExistsInType` 的共同循环：在某类知识库列表里找 workspaceId。
enum Scan {
    Found(Obj),
    NotFound,
}

impl crate::products::WikiApi<'_> {
    async fn wiki_get(&self, product: &str, tool: &str, args: Value) -> FResult<Obj> {
        let d = self.caller().call(product, tool, args).await?;
        Ok(require_object(&d, &format!("{product}/{tool}"))?)
    }

    /// dws `collectWikiPages`：单页或 `page_all` 自动翻页（严格 hasMore / 游标前进 / 循环检测）。
    #[allow(clippy::too_many_arguments)]
    async fn wiki_pages(
        &self,
        product: &str,
        tool: &str,
        base: &Map<String, Value>,
        size_key: &str,
        cursor_key: &str,
        size: i64,
        keys: &[&str],
        p: &WikiPageOptions,
    ) -> FResult<(Vec<Value>, Obj)> {
        let op = format!("{product}/{tool}");
        let fetch = |cursor: String, size: i64| {
            let mut a = base.clone();
            a.insert(size_key.into(), json!(size));
            if !cursor.is_empty() {
                a.insert(cursor_key.into(), json!(cursor));
            }
            self.caller().call(product, tool, Value::Object(a))
        };
        let start = some(&p.cursor).unwrap_or_default();
        if !p.page_all {
            let d = fetch(start, size).await?;
            return Ok(require_collection(&d, &op, keys)?);
        }
        let limit = p.page_limit.unwrap_or(20);
        let max = p.max_items.unwrap_or(0);
        let mut all: Vec<Value> = Vec::new();
        let mut cursor = start;
        let mut seen: HashSet<String> = HashSet::new();
        if !cursor.is_empty() {
            seen.insert(cursor.clone());
        }
        for page_no in 1..=limit {
            let req = if max > 0 {
                let rem = max - all.len() as i64;
                if rem > 0 && rem < size {
                    rem
                } else {
                    size
                }
            } else {
                size
            };
            let d = fetch(cursor.clone(), req).await?;
            let (mut items, mut page) = require_collection(&d, &op, keys)?;
            if max > 0 {
                items.truncate((max - all.len() as i64).max(0) as usize);
            }
            all.extend(items);
            if max > 0 && all.len() as i64 >= max {
                page.insert("autoPageComplete".into(), json!(false));
                page.insert("autoPageStopReason".into(), json!("max_items"));
                page.insert("pagesFetched".into(), json!(page_no));
                return Ok((all, page));
            }
            let Some(hm) = page.get("hasMore") else {
                return Err(rerr(
                    &op,
                    "missing_has_more",
                    "--page-all 要求每页响应提供 hasMore 布尔值",
                )
                .into());
            };
            let Some(more) = hm.as_bool() else {
                return Err(rerr(&op, "malformed_has_more", "分页响应 hasMore 不是布尔值").into());
            };
            if !more {
                page.insert("autoPageComplete".into(), json!(true));
                page.insert("pagesFetched".into(), json!(page_no));
                return Ok((all, page));
            }
            let next = first_string(
                &page,
                &["nextCursor", "nextToken", "nextPageToken", "pageToken"],
            );
            if next.is_empty() {
                return Err(rerr(
                    &op,
                    "missing_next_cursor",
                    "hasMore=true 但响应缺少下一页游标",
                )
                .into());
            }
            if next == cursor {
                return Err(rerr(
                    &op,
                    "stalled_cursor",
                    "下一页游标未变化，已停止以避免死循环",
                )
                .into());
            }
            if seen.contains(&next) {
                return Err(rerr(
                    &op,
                    "cyclic_cursor",
                    "下一页游标形成循环，已停止以避免重复请求",
                )
                .into());
            }
            if page_no == limit {
                return Err(Fail::with(
                    rerr(&op, "page_limit_reached", "达到 --page-limit 时服务端仍有下一页；已保留当前结果和 nextCursor，可从该游标继续读取"),
                    json!({ "status": "partial_success", "complete": false, "pagesFetched": page_no,
                        "itemsFetched": all.len(), "items": all, "nextCursor": next }),
                ));
            }
            seen.insert(next.clone());
            cursor = next;
            if let Some(ms) = p.page_delay_ms.filter(|m| *m > 0) {
                tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
            }
        }
        Err(rerr(&op, "page_limit_reached", "达到 --page-limit 时服务端仍有下一页；本次未返回累计结果或续页游标，需要继续时提高 --page-limit 后重新查询").into())
    }

    /// 在 orgWikiSpace / myWikiSpace 列表里找 workspaceId（每页 50，最多 20 页，严格分页）。
    async fn wiki_scan_spaces(
        &self,
        space_type: &str,
        id: &str,
        strict_has_more: bool,
    ) -> FResult<Scan> {
        const OP: &str = "wiki/list_wikiSpaces";
        let mut cursor = String::new();
        let mut seen = HashSet::new();
        for _ in 0..20 {
            let mut a = json!({ "wikiSpaceType": space_type, "pageSize": 50 });
            if !cursor.is_empty() {
                a["pageToken"] = json!(cursor);
            }
            let d = self.caller().call("wiki", "list_wikiSpaces", a).await?;
            let (items, page) = require_collection(&d, OP, SPACE_KEYS)?;
            for it in &items {
                let m = obj(it);
                if first_string(&m, &["workspaceId", "spaceId", "id"]) == id {
                    return Ok(Scan::Found(m));
                }
            }
            let more = match page.get("hasMore") {
                None if strict_has_more => {
                    return Err(rerr(
                        OP,
                        "missing_has_more",
                        "空间类型验证要求每页响应提供 hasMore 布尔值",
                    )
                    .into())
                }
                Some(v) if strict_has_more && !v.is_boolean() => {
                    return Err(rerr(
                        OP,
                        "malformed_has_more",
                        "空间类型验证响应的 hasMore 不是布尔值",
                    )
                    .into())
                }
                v => v.and_then(Value::as_bool).unwrap_or(false),
            };
            if !more {
                return Ok(Scan::NotFound);
            }
            let next = first_string(
                &page,
                &["nextCursor", "nextToken", "nextPageToken", "pageToken"],
            );
            if next.is_empty() {
                return Err(rerr(
                    OP,
                    "missing_next_cursor",
                    "空间列表仍有下一页但响应缺少游标",
                )
                .into());
            }
            if next == cursor {
                return Err(rerr(OP, "stalled_cursor", "空间列表的下一页游标未变化").into());
            }
            if !seen.insert(next.clone()) {
                return Err(rerr(OP, "cyclic_cursor", "空间列表的分页游标形成循环").into());
            }
            cursor = next;
        }
        Err(rerr(OP, "page_limit_reached", "空间列表超过 20 页安全上限").into())
    }

    /* ---------------- wiki space ---------------- */

    /// 创建知识库（dws `wiki space create` → `wiki/create_wikiSpace`）。
    pub async fn create_space(
        &self,
        name: &str,
        desc: Option<&str>,
        icon: Option<&str>,
    ) -> ApiResult {
        let a = (|| {
            let n = name.trim();
            if n.is_empty() {
                return Err(verr("flag --name is required"));
            }
            let mut a = json!({ "name": name });
            if let Some(d) = desc.filter(|s| !s.is_empty()) {
                a["description"] = json!(d);
            }
            if let Some(i) = icon.filter(|s| !s.is_empty()) {
                a["icon"] = json!(i);
            }
            Ok(a)
        })();
        self.write(
            WriteMeta::new("wikiSpaceCreate").to(json!({ "name": name })),
            "wiki",
            "create_wikiSpace",
            a,
        )
        .await
    }

    /// 知识库详情（dws `wiki space get` → `wiki/get_wikiSpace`）。只读。
    pub async fn get_space(&self, workspace: &str) -> ApiResult {
        if workspace.trim().is_empty() {
            return finish(
                "wiki/get_wikiSpace",
                Err(verr("flag --workspace is required").into()),
            );
        }
        self.read("wiki", "get_wikiSpace", json!({ "workspaceId": workspace }))
            .await
    }

    /// 知识库列表（dws `wiki space list`）。`space_type`：orgWikiSpace（默认）/ myWikiSpace →
    /// `wiki/list_wikiSpaces`；orgSpace / mySpace（钉盘空间）→ `drive/list_spaces`。`limit` 为 1-50 的字符串。只读。
    pub async fn list_spaces(
        &self,
        space_type: Option<&str>,
        limit: Option<&str>,
        cursor: Option<&str>,
    ) -> ApiResult {
        let t = space_type
            .filter(|s| !s.is_empty())
            .unwrap_or("orgWikiSpace");
        let cursor = cursor.filter(|s| !s.is_empty());
        let limit = limit.filter(|s| !s.is_empty());
        if t == "orgSpace" || t == "mySpace" {
            let mut a = json!({ "spaceType": t });
            if let Some(l) = limit {
                a["maxResults"] = match l.parse::<i64>() {
                    Ok(n) => json!(n),
                    Err(_) => json!(l),
                };
            }
            if let Some(c) = cursor {
                a["nextToken"] = json!(c);
            }
            return self.read("drive", "list_spaces", a).await;
        }
        let mut a = json!({ "wikiSpaceType": t });
        if let Some(l) = limit {
            a["pageSize"] = json!(l);
        }
        if let Some(c) = cursor {
            a["pageToken"] = json!(c);
        }
        self.read("wiki", "list_wikiSpaces", a).await
    }

    /// 搜索知识库（dws `wiki space search` → `wiki/search_wikiSpaces`）。`space_type=myWikiSpace` 时直接返回
    /// 「我的文档」（`list_wikiSpaces`）。`limit` 为 1-20 的字符串。只读。
    pub async fn search_spaces(
        &self,
        query: Option<&str>,
        space_type: Option<&str>,
        limit: Option<&str>,
    ) -> ApiResult {
        if space_type == Some("myWikiSpace") {
            return self
                .read(
                    "wiki",
                    "list_wikiSpaces",
                    json!({ "wikiSpaceType": "myWikiSpace" }),
                )
                .await;
        }
        let Some(q) = query.filter(|s| !s.is_empty()) else {
            return finish(
                "wiki/search_wikiSpaces",
                Err(verr("flag --query is required").into()),
            );
        };
        let mut a = json!({ "keyword": q });
        if let Some(l) = limit.filter(|s| !s.is_empty()) {
            a["pageSize"] = json!(l);
        }
        self.read("wiki", "search_wikiSpaces", a).await
    }

    /// 删除知识库（dws `wiki space delete` → `wiki/delete_wikiSpace`）。
    pub async fn delete_space(&self, workspace: &str) -> ApiResult {
        let a = if workspace.trim().is_empty() {
            Err(verr("flag --workspace is required"))
        } else {
            Ok(json!({ "workspaceId": workspace }))
        };
        self.write(
            WriteMeta::new("wikiSpaceDelete").to(json!({ "workspaceId": workspace })),
            "wiki",
            "delete_wikiSpace",
            a,
        )
        .await
    }

    /* ---------------- wiki member ---------------- */

    fn wiki_member_args(
        o: &WikiMemberOptions,
        remove: bool,
        reject_owner: bool,
    ) -> DtResult<Value> {
        if o.workspace.trim().is_empty() {
            return Err(verr("flag --workspace is required"));
        }
        let users = o.users.clone().unwrap_or_default();
        let ms = o.members.clone().unwrap_or_default();
        let r = if remove {
            String::new()
        } else {
            o.role.clone().unwrap_or_default()
        };
        members_exclusive(ms.trim(), users.trim(), r.trim())?;
        let mut a = json!({ "workspaceId": o.workspace });
        let list = members(ms.trim(), remove)?;
        if !list.is_empty() {
            if reject_owner && list.iter().any(|m| m["roleId"] == "OWNER") {
                return Err(verr("OWNER 角色不可通过 wiki member add 添加"));
            }
            a["members"] = json!(list);
            if !remove {
                if let Some(n) = o.notify {
                    a["notify"] = json!(n);
                }
            }
        } else {
            if !remove {
                if r.trim().is_empty() {
                    return Err(verr("flag --role is required"));
                }
                let rr = role(&r);
                if reject_owner && rr == "OWNER" {
                    return Err(verr("OWNER 角色不可通过 wiki member add 添加"));
                }
                a["roleId"] = json!(rr);
            }
            a["userIds"] = json!(user_ids(&users)?);
        }
        Ok(a)
    }

    /// 添加知识库成员（dws `wiki member add` → `wiki/add_member`）。OWNER 角色不可添加。
    pub async fn add_member(&self, o: WikiMemberOptions) -> ApiResult {
        let a = Self::wiki_member_args(&o, false, true);
        self.write(
            WriteMeta::new("wikiMemberAdd").to(json!({ "workspaceId": o.workspace })),
            "wiki",
            "add_member",
            a,
        )
        .await
    }

    /// 更新知识库成员角色（dws `wiki member update` → `wiki/update_member`）。
    pub async fn update_member(&self, o: WikiMemberOptions) -> ApiResult {
        let a = Self::wiki_member_args(&o, false, false);
        self.write(
            WriteMeta::new("wikiMemberUpdate").to(json!({ "workspaceId": o.workspace })),
            "wiki",
            "update_member",
            a,
        )
        .await
    }

    /// 移除知识库成员（dws `wiki member remove` → `wiki/remove_member`；`members` 只需 type / id）。
    pub async fn remove_member(&self, o: WikiMemberOptions) -> ApiResult {
        let a = Self::wiki_member_args(&o, true, false);
        self.write(
            WriteMeta::new("wikiMemberRemove").to(json!({ "workspaceId": o.workspace })),
            "wiki",
            "remove_member",
            a,
        )
        .await
    }

    /// 知识库成员列表（dws `wiki member list` → `wiki/list_member`）。`limit` 1-50；`filter_role` 逗号分隔。只读。
    pub async fn list_members(
        &self,
        workspace: &str,
        limit: Option<i64>,
        filter_role: Option<&str>,
        next_token: Option<&str>,
    ) -> ApiResult {
        let a = (|| {
            if workspace.trim().is_empty() {
                return Err(verr("flag --workspace is required"));
            }
            let mut a = json!({ "workspaceId": workspace });
            if let Some(s) = perm_page_size(limit)? {
                a["pageSize"] = json!(s);
            }
            if let Some(t) = next_token.filter(|s| !s.is_empty()) {
                a["nextToken"] = json!(t);
            }
            if let Some(f) = filter_role.filter(|s| !s.is_empty()) {
                a["filterRoleIds"] = json!(role_list(f));
            }
            Ok(a)
        })();
        match a {
            Ok(a) => self.read("wiki", "list_member", a).await,
            Err(e) => finish("wiki/list_member", Err(e.into())),
        }
    }

    /// 设置知识库分享范围（dws `wiki permission set-share-scope` → `wiki/set_space_share_scope`）。
    /// PRIVATE 无其他参数；PUBLIC 不支持 partner / can_search / can_recommend 且 role 不能是 EDITOR。
    pub async fn set_share_scope(&self, o: WikiShareScopeOptions) -> ApiResult {
        let a = (|| {
            if o.workspace.trim().is_empty() {
                return Err(verr("flag --workspace is required"));
            }
            let vis = o.visibility.trim();
            if !matches!(vis, "PRIVATE" | "ORGANIZATION" | "PUBLIC") {
                return Err(verr("--visibility 只能是 PRIVATE / ORGANIZATION / PUBLIC"));
            }
            let r = some(&o.role);
            if let Some(r) = &r {
                if !matches!(r.as_str(), "READER" | "DOWNLOADER" | "EDITOR") {
                    return Err(verr("--role 只能是 READER / DOWNLOADER / EDITOR"));
                }
            }
            let set = [
                ("role", o.role.is_some()),
                ("partner", o.partner.is_some()),
                ("can-search", o.can_search.is_some()),
                ("can-recommend", o.can_recommend.is_some()),
            ];
            let bad = |names: &[&str]| {
                set.iter()
                    .find(|(n, on)| *on && names.contains(n))
                    .map(|x| x.0)
            };
            match vis {
                "PRIVATE" => {
                    if let Some(f) = bad(&["role", "partner", "can-search", "can-recommend"]) {
                        return Err(verr(format!(
                            "PRIVATE 档位不适用 --{f}：仅空间成员可访问，无需其他参数"
                        )));
                    }
                }
                "PUBLIC" => {
                    if let Some(f) = bad(&["partner", "can-search", "can-recommend"]) {
                        return Err(verr(format!("PUBLIC（互联网公开）档位不适用 --{f}：合作伙伴（外包）/组织内搜索/推荐仅企业内公开（ORGANIZATION）支持")));
                    }
                    if r.as_deref() == Some("EDITOR") {
                        return Err(verr("PUBLIC（互联网公开）档位 --role 仅支持 READER 或 DOWNLOADER，空间级互联网公开不支持 EDITOR"));
                    }
                }
                _ => {}
            }
            let mut a = json!({ "workspaceId": o.workspace, "targetVisibility": vis });
            if let Some(r) = r {
                a["defaultRole"] = json!(r);
            }
            for (k, v) in [
                ("partnerIncluded", o.partner),
                ("canSearch", o.can_search),
                ("canRecommend", o.can_recommend),
            ] {
                if let Some(v) = v {
                    a[k] = json!(v);
                }
            }
            Ok(a)
        })();
        self.write(
            WriteMeta::new("wikiSetShareScope").to(json!({ "workspaceId": o.workspace })),
            "wiki",
            "set_space_share_scope",
            a,
        )
        .await
    }

    /* ---------------- wiki node ---------------- */

    /// 知识库节点列表（dws `wiki node list` → `doc/list_nodes`）。只读。
    pub async fn list_nodes(
        &self,
        workspace: &str,
        folder: Option<&str>,
        limit: Option<i64>,
        cursor: Option<&str>,
    ) -> ApiResult {
        let a = (|| {
            if workspace.trim().is_empty() {
                return Err(verr("flag --workspace is required"));
            }
            let mut a = json!({ "workspaceId": workspace });
            if let Some(f) = folder.filter(|s| !s.is_empty()) {
                validate_doc_folder(f)?;
                a["folderId"] = json!(f);
            }
            if let Some(l) = limit.filter(|l| *l > 0) {
                a["pageSize"] = json!(l);
            }
            if let Some(c) = cursor.filter(|s| !s.is_empty()) {
                a["pageToken"] = json!(c);
            }
            Ok(a)
        })();
        match a {
            Ok(a) => self.read("doc", "list_nodes", a).await,
            Err(e) => finish("doc/list_nodes", Err(e.into())),
        }
    }

    /// 创建节点（dws `wiki node create` → `doc/create_file`）。`node_type` 默认 adoc：
    /// adoc / axls / able / appt / adraw / amind / folder。
    pub async fn create_node(
        &self,
        workspace: &str,
        name: &str,
        node_type: Option<&str>,
        folder: Option<&str>,
    ) -> ApiResult {
        let a = (|| {
            if workspace.trim().is_empty() {
                return Err(verr("flag --workspace is required"));
            }
            if name.trim().is_empty() {
                return Err(verr("flag --name is required"));
            }
            let mut a = json!({ "workspaceId": workspace, "name": name });
            let t = node_type.unwrap_or("adoc");
            if !t.is_empty() {
                a["type"] = json!(t);
            }
            if let Some(f) = folder.filter(|s| !s.is_empty()) {
                validate_doc_folder(f)?;
                a["folderId"] = json!(f);
            }
            Ok(a)
        })();
        self.write(
            WriteMeta::new("wikiNodeCreate").to(json!({ "workspaceId": workspace, "name": name })),
            "doc",
            "create_file",
            a,
        )
        .await
    }

    fn node_move_args(workspace: &str, node: &str, folder: Option<&str>) -> DtResult<Value> {
        if workspace.trim().is_empty() {
            return Err(verr("flag --workspace is required"));
        }
        if node.trim().is_empty() {
            return Err(verr("flag --node is required"));
        }
        let mut a = json!({ "nodeId": node, "workspaceId": workspace });
        if let Some(f) = folder.filter(|s| !s.is_empty()) {
            validate_doc_folder(f)?;
            a["targetFolderId"] = json!(f);
        }
        Ok(a)
    }

    /// 复制节点（dws `wiki node copy` → `doc/copy_document`）。
    pub async fn copy_node(
        &self,
        workspace: &str,
        node: &str,
        folder: Option<&str>,
    ) -> ApiResult {
        let a = Self::node_move_args(workspace, node, folder);
        self.write(
            WriteMeta::new("wikiNodeCopy").to(json!({ "nodeId": node })),
            "doc",
            "copy_document",
            a,
        )
        .await
    }

    /// 移动节点（dws `wiki node move` → `doc/move_document`）。
    pub async fn move_node(
        &self,
        workspace: &str,
        node: &str,
        folder: Option<&str>,
    ) -> ApiResult {
        let a = Self::node_move_args(workspace, node, folder);
        self.write(
            WriteMeta::new("wikiNodeMove").to(json!({ "nodeId": node })),
            "doc",
            "move_document",
            a,
        )
        .await
    }

    /// 删除节点（dws `wiki node delete` → `doc/delete_document`；`workspace` 必填，仅用于确认范围）。
    pub async fn delete_node(&self, workspace: &str, node: &str) -> ApiResult {
        let a = if workspace.trim().is_empty() {
            Err(verr("flag --workspace is required"))
        } else if node.trim().is_empty() {
            Err(verr("flag --node is required"))
        } else {
            Ok(json!({ "nodeId": node }))
        };
        self.write(
            WriteMeta::new("wikiNodeDelete").to(json!({ "nodeId": node })),
            "doc",
            "delete_document",
            a,
        )
        .await
    }

    /// 知识库内搜索（dws `wiki node search` → `doc/search_documents`，`workspaceIds=[workspace]`）。只读。
    pub async fn search_nodes(&self, o: WikiNodeSearchOptions) -> ApiResult {
        if o.workspace.trim().is_empty() {
            return finish(
                "doc/search_documents",
                Err(verr("flag --workspace is required").into()),
            );
        }
        if o.query.trim().is_empty() {
            return finish(
                "doc/search_documents",
                Err(verr("flag --query is required").into()),
            );
        }
        let mut a = json!({ "keyword": o.query, "workspaceIds": [o.workspace] });
        if !o.extensions.is_empty() {
            a["extensions"] = json!(o.extensions);
        }
        if let Some(l) = o.limit.filter(|l| *l > 0) {
            a["pageSize"] = json!(l);
        }
        if let Some(c) = some(&o.cursor) {
            a["pageToken"] = json!(c);
        }
        self.read("doc", "search_documents", a).await
    }

    /// 知识库动态（dws `wiki feed list` → `wiki/list_workspace_feeds`）。为每条动态补 `timeFormatted`
    /// （东八区 `YYYY-MM-DD HH:MM`）与 `typeLabel`。`limit` 默认 10，最大 20。只读。
    pub async fn list_feeds(
        &self,
        workspace: &str,
        limit: Option<i64>,
        cursor: Option<&str>,
        exclude_file: Option<bool>,
    ) -> ApiResult {
        if workspace.trim().is_empty() {
            return finish(
                "wiki/list_workspace_feeds",
                Err(verr("flag --workspace is required").into()),
            );
        }
        let mut a = json!({ "workspaceId": workspace });
        if let Some(l) = limit.filter(|l| *l > 0) {
            a["maxResults"] = json!(l);
        }
        if let Some(c) = cursor.filter(|s| !s.is_empty()) {
            a["nextToken"] = json!(c);
        }
        if let Some(e) = exclude_file {
            a["excludeFile"] = json!(e);
        }
        let mut r = self.read("wiki", "list_workspace_feeds", a).await;
        if let Some(Value::Array(feeds)) = r.data.as_mut().and_then(|d| d.get_mut("feeds")) {
            for f in feeds.iter_mut() {
                let Some(m) = f.as_object_mut() else { continue };
                let Some(ms) = m.get("time").and_then(Value::as_f64).filter(|v| *v > 0.0) else {
                    continue;
                };
                m.insert("timeFormatted".into(), json!(fmt_cst(ms as i64)));
                if let Some(label) = m
                    .get("type")
                    .and_then(Value::as_f64)
                    .and_then(|t| feed_label(t as i64))
                {
                    m.insert("typeLabel".into(), json!(label));
                }
            }
        }
        r
    }

    /* ---------------- wiki +xxx 快捷命令 ---------------- */

    /// 严格分页列出知识库（dws `wiki +space-list` → `wiki/list_wikiSpaces`）。只读。
    /// `space_type`：orgWikiSpace（默认）| myWikiSpace；`limit` 为 1-50 的字符串（默认 20）。
    pub async fn list_spaces_strict(
        &self,
        space_type: Option<&str>,
        limit: Option<&str>,
        page: WikiPageOptions,
    ) -> ApiResult {
        const OP: &str = "wiki/list_wikiSpaces";
        let r = async {
            let t = space_type.unwrap_or("orgWikiSpace");
            if t != "orgWikiSpace" && t != "myWikiSpace" {
                return Err(verr("--type 只能是 orgWikiSpace / myWikiSpace").into());
            }
            validate_page(&page)?;
            let size = string_int("limit", limit, 20, 1, 50)?;
            let mut base = Map::new();
            base.insert("wikiSpaceType".into(), json!(t));
            let (items, pg) = self
                .wiki_pages(
                    "wiki",
                    "list_wikiSpaces",
                    &base,
                    "pageSize",
                    "pageToken",
                    size,
                    SPACE_KEYS,
                    &page,
                )
                .await?;
            let spaces = project_rows(
                &items,
                &[
                    ("workspaceId", &["workspaceId", "spaceId", "id"]),
                    ("name", &["name", "spaceName", "title"]),
                    ("description", &["description", "desc"]),
                    ("createTime", &["createTime", "createdAt"]),
                    ("url", &["spaceUrl", "url"]),
                    ("spaceType", &["spaceType", "wikiSpaceType", "type"]),
                ],
            );
            let mut out = Map::new();
            out.insert("count".into(), json!(spaces.len()));
            out.insert("requestedType".into(), json!(t));
            out.insert("spaces".into(), Value::Array(spaces));
            add_wiki_pagination(&mut out, &pg);
            Ok::<Value, Fail>(Value::Object(out))
        }
        .await;
        finish(OP, r)
    }

    /// 严格搜索知识库（dws `wiki +space-search` → `wiki/search_wikiSpaces`）。`limit` 为 1-20 的字符串（默认 10）。只读。
    pub async fn search_spaces_strict(&self, query: &str, limit: Option<&str>) -> ApiResult {
        const OP: &str = "wiki/search_wikiSpaces";
        let r = async {
            let size = string_int("limit", limit, 10, 1, 20)?;
            let d = self
                .caller()
                .call(
                    "wiki",
                    "search_wikiSpaces",
                    json!({ "keyword": query, "pageSize": size }),
                )
                .await?;
            let (items, page) = require_collection(&d, OP, SPACE_KEYS)?;
            let spaces = project_rows(
                &items,
                &[
                    ("workspaceId", &["workspaceId", "spaceId", "id"]),
                    ("name", &["name", "spaceName", "title"]),
                    ("description", &["description", "desc"]),
                    ("url", &["spaceUrl", "url"]),
                ],
            );
            let mut out = Map::new();
            out.insert("count".into(), json!(spaces.len()));
            out.insert("spaces".into(), Value::Array(spaces));
            add_wiki_pagination(&mut out, &page);
            Ok::<Value, Fail>(Value::Object(out))
        }
        .await;
        finish(OP, r)
    }

    /// 知识库详情并校验 workspaceId（dws `wiki +space-get` → `wiki/get_wikiSpace`）。只读。
    pub async fn get_space_strict(&self, workspace: &str) -> ApiResult {
        const OP: &str = "wiki/get_wikiSpace";
        let r = async {
            let o = self
                .wiki_get("wiki", "get_wikiSpace", json!({ "workspaceId": workspace }))
                .await?;
            if first_string(&o, &["workspaceId", "spaceId", "id"]).is_empty() {
                return Err(rerr(OP, "missing_workspace_id", "空间详情缺少 workspaceId").into());
            }
            Ok::<Value, Fail>(Value::Object(o))
        }
        .await;
        finish(OP, r)
    }

    /// 创建知识库并读回验证空间类型（dws `wiki +space-create`）。`name` ≤ 32 字符，`desc` ≤ 500 字符。
    /// 类型验证未完成时 `ok=false`，`data` 带 workspaceId（不要重复创建）。
    pub async fn create_space_verified(
        &self,
        name: &str,
        desc: Option<&str>,
        icon: Option<&str>,
    ) -> ApiResult {
        const OP: &str = "wiki/create_wikiSpace";
        if name.chars().count() > 32 {
            return finish(OP, Err(verr("--name 不能超过 32 个字符").into()));
        }
        if desc.is_some_and(|d| d.chars().count() > 500) {
            return finish(OP, Err(verr("--desc 不能超过 500 个字符").into()));
        }
        let mut a = json!({ "name": name });
        if let Some(d) = desc {
            a["description"] = json!(d);
        }
        if let Some(i) = icon {
            a["icon"] = json!(i);
        }
        let r = self
            .write(
                WriteMeta::new("wikiSpaceCreate").to(json!({ "name": name })),
                "wiki",
                "create_wikiSpace",
                Ok(a),
            )
            .await;
        if !proceed(&r) {
            return r;
        }
        let v = async {
            let w = require_write(r.data.as_ref().unwrap_or(&Value::Null), OP)?;
            let id = nested_string(&w, &["workspaceId", "spaceId", "id"]);
            if id.is_empty() {
                return Err(rerr(OP, "missing_created_id", "创建响应没有 workspaceId；远端效果未知").into());
            }
            let ver = self.wiki_get("wiki", "get_wikiSpace", json!({ "workspaceId": id })).await?;
            if first_string(&ver, &["workspaceId", "spaceId", "id"]) != id {
                return Err(rerr(OP, "readback_id_mismatch", "创建后读回的 workspaceId 不一致").into());
            }
            match self.verify_space_type(&id, &ver).await {
                Ok((t, ev)) => Ok::<Value, Fail>(json!({ "success": true, "workspaceId": id, "space": ver,
                    "spaceType": t, "spaceTypeVerified": true, "spaceTypeEvidence": ev })),
                Err(f) => Err(Fail::with(
                    DtError::api("知识库已经创建并读回，但空间类型验证未完成；为避免重复创建，请使用 workspaceId 继续核查")
                        .with_code("space_type_unverified"),
                    json!({ "status": "partial_success", "workspaceId": id, "space": ver, "spaceTypeVerified": false,
                        "spaceTypeEvidence": "unverified", "verificationFailure": f.e.message }),
                )),
            }
        }
        .await;
        settle(r, v)
    }

    /// dws `verifyWikiSpaceType`。
    async fn verify_space_type(&self, id: &str, space: &Obj) -> FResult<(String, String)> {
        let mut direct: Vec<(String, String)> = Vec::new();
        for k in ["spaceType", "wikiSpaceType", "type"] {
            let v = first_string(space, &[k]);
            if (v == "orgWikiSpace" || v == "myWikiSpace") && !direct.iter().any(|(t, _)| *t == v) {
                direct.push((v, format!("get_wikiSpace.{k}")));
            }
        }
        match direct.len() {
            1 => return Ok(direct.remove(0)),
            0 => {}
            _ => {
                return Err(rerr(
                    "wiki/get_wikiSpace",
                    "space_type_conflict",
                    "空间详情同时返回互相冲突的组织和个人知识库类型",
                )
                .into())
            }
        }
        let mut matches = Vec::new();
        for t in ["orgWikiSpace", "myWikiSpace"] {
            if let Scan::Found(_) = self.wiki_scan_spaces(t, id, true).await? {
                matches.push(t);
            }
        }
        match matches.as_slice() {
            [t] => Ok((
                t.to_string(),
                format!("list_wikiSpaces.{t}.workspaceId_match"),
            )),
            [] => Err(rerr(
                "wiki/list_wikiSpaces",
                "space_type_not_found",
                "已完整查询组织和个人知识库范围，但都未找到新建 workspaceId",
            )
            .into()),
            _ => Err(rerr(
                "wiki/list_wikiSpaces",
                "space_type_conflict",
                "同一 workspaceId 同时出现在组织和个人知识库范围，无法确定空间类型",
            )
            .into()),
        }
    }

    /// 删除知识库（dws `wiki +delete-space` / `+space-delete`）：先读取目标，删除响应必须 `success=true`。
    pub async fn delete_space_verified(&self, workspace: &str) -> ApiResult {
        const OP: &str = "wiki/delete_wikiSpace";
        let pre = match self
            .wiki_get("wiki", "get_wikiSpace", json!({ "workspaceId": workspace }))
            .await
        {
            Ok(p) => p,
            Err(f) => return finish("wiki/get_wikiSpace", Err(f)),
        };
        let mut r = self
            .write(
                WriteMeta::new("wikiSpaceDelete").to(json!({ "workspaceId": workspace })),
                "wiki",
                "delete_wikiSpace",
                Ok(json!({ "workspaceId": workspace })),
            )
            .await;
        if r.dry_run {
            r.data =
                Some(json!({ "dryRun": true, "executed": false, "operation": OP, "target": pre }));
        }
        if !proceed(&r) {
            return r;
        }
        let v = require_write(r.data.as_ref().unwrap_or(&Value::Null), OP)
            .map(|_| json!({ "success": true, "workspaceId": workspace, "deleted": true }))
            .map_err(Fail::from);
        settle(r, v)
    }

    async fn wiki_member_shortcut(
        &self,
        label: &str,
        tool: &str,
        workspace: &str,
        users: &[String],
        role_id: Option<&str>,
    ) -> ApiResult {
        let op = format!("wiki/{tool}");
        let users: Vec<String> = users
            .iter()
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty())
            .collect();
        if users.is_empty() || users.len() > 30 {
            return finish(&op, Err(verr("--users 必须包含 1-30 个 userId").into()));
        }
        let mut a = json!({ "workspaceId": workspace, "userIds": users });
        if let Some(r) = role_id {
            let r = r.to_uppercase();
            if !matches!(r.as_str(), "MANAGER" | "EDITOR" | "DOWNLOADER" | "READER") {
                return finish(
                    &op,
                    Err(verr("--role 只能是 MANAGER / EDITOR / DOWNLOADER / READER").into()),
                );
            }
            a["roleId"] = json!(r);
        }
        let r = self
            .write(
                WriteMeta::new(label).to(json!({ "workspaceId": workspace })),
                "wiki",
                tool,
                Ok(a),
            )
            .await;
        if !proceed(&r) {
            return r;
        }
        let v = require_write(r.data.as_ref().unwrap_or(&Value::Null), &op)
            .map(|_| {
                json!({ "success": true, "workspaceId": workspace, "userCount": users.len(), "operation": tool,
                    "verifiedBy": "write_terminal_success",
                    "verification": { "status": "terminal_response_only", "readbackAvailable": false,
                        "reason": "member_list_is_capped_and_has_no_cursor" } })
            })
            .map_err(Fail::from);
        settle(r, v)
    }

    /// 添加知识库成员（dws `wiki +member-add` → `wiki/add_member`，1-30 个 userId，以 `success=true` 为终态证据）。
    pub async fn add_member_verified(
        &self,
        workspace: &str,
        users: &[String],
        role_id: &str,
    ) -> ApiResult {
        self.wiki_member_shortcut(
            "wikiMemberAdd",
            "add_member",
            workspace,
            users,
            Some(role_id),
        )
        .await
    }

    /// 更新知识库成员角色（dws `wiki +member-update` → `wiki/update_member`）。
    pub async fn update_member_verified(
        &self,
        workspace: &str,
        users: &[String],
        role_id: &str,
    ) -> ApiResult {
        self.wiki_member_shortcut(
            "wikiMemberUpdate",
            "update_member",
            workspace,
            users,
            Some(role_id),
        )
        .await
    }

    /// 移除知识库成员（dws `wiki +member-remove` → `wiki/remove_member`）。
    pub async fn remove_member_verified(
        &self,
        workspace: &str,
        users: &[String],
    ) -> ApiResult {
        self.wiki_member_shortcut("wikiMemberRemove", "remove_member", workspace, users, None)
            .await
    }

    /// 严格列出知识库成员（dws `wiki +member-list` → `wiki/list_member`，`limit` 1-50 默认 30）。只读。
    pub async fn list_members_strict(
        &self,
        workspace: &str,
        limit: Option<i64>,
        filter_role: &[String],
    ) -> ApiResult {
        const OP: &str = "wiki/list_member";
        let r = async {
            let l = limit.unwrap_or(30);
            if !(1..=50).contains(&l) {
                return Err(
                    verr("--limit 必须在 1-50 之间；服务端不支持超过 50 或游标续页").into(),
                );
            }
            let mut a = json!({ "workspaceId": workspace, "maxResults": l });
            if !filter_role.is_empty() {
                a["filterRoleIds"] = json!(filter_role);
            }
            let d = self.caller().call("wiki", "list_member", a).await?;
            let (items, page) = require_collection(&d, OP, &["members"])?;
            let members = project_rows(
                &items,
                &[
                    ("id", &["id", "userId"]),
                    ("name", &["name", "nick"]),
                    ("role", &["role", "roleId"]),
                    ("type", &["type"]),
                    ("outer", &["outer"]),
                ],
            );
            let mut out = Map::new();
            out.insert("count".into(), json!(members.len()));
            out.insert("members".into(), Value::Array(members));
            add_wiki_pagination(&mut out, &page);
            Ok::<Value, Fail>(Value::Object(out))
        }
        .await;
        finish(OP, r)
    }

    /// 严格分页列出知识库节点（dws `wiki +node-list` → `doc/list_nodes`，保留原字段并补规范字段）。只读。
    pub async fn list_nodes_strict(&self, o: WikiNodeListOptions) -> ApiResult {
        let r = async {
            validate_page(&o.page)?;
            let mut base = Map::new();
            base.insert("workspaceId".into(), json!(o.workspace));
            if let Some(f) = &o.folder {
                base.insert("folderId".into(), json!(f));
            }
            let (items, page) = self
                .wiki_pages(
                    "doc",
                    "list_nodes",
                    &base,
                    "pageSize",
                    "pageToken",
                    o.limit.unwrap_or(50),
                    &["nodes", "items", "list"],
                    &o.page,
                )
                .await?;
            let nodes = project_rows_keep(&items, NODE_ALIASES);
            let mut out = Map::new();
            out.insert("count".into(), json!(nodes.len()));
            out.insert("nodes".into(), Value::Array(nodes));
            add_wiki_pagination(&mut out, &page);
            Ok::<Value, Fail>(Value::Object(out))
        }
        .await;
        finish("doc/list_nodes", r)
    }

    /// 节点详情（dws `wiki +node-get` → `doc/get_document_info`，要求有 nodeId，补规范字段）。只读。
    pub async fn get_node(&self, node: &str) -> ApiResult {
        const OP: &str = "doc/get_document_info";
        let r = async {
            let o = self
                .wiki_get("doc", "get_document_info", json!({ "nodeId": node }))
                .await?;
            if first_string(&o, &["nodeId", "id", "fileId"]).is_empty() {
                return Err(rerr(OP, "missing_node_id", "节点详情缺少 nodeId").into());
            }
            Ok::<Value, Fail>(project_node(&o))
        }
        .await;
        finish(OP, r)
    }

    /// 严格分页搜索知识库节点（dws `wiki +node-search` → `doc/search_documents`，`limit` 1-30 默认 10）。只读。
    pub async fn search_nodes_strict(&self, o: WikiNodeSearchStrictOptions) -> ApiResult {
        let r = async {
            let size = o.limit.unwrap_or(10);
            if !(1..=30).contains(&size) {
                return Err(verr("--limit 必须是 1-30 之间的整数").into());
            }
            validate_page(&o.page)?;
            let mut base = Map::new();
            base.insert("workspaceIds".into(), json!([o.workspace]));
            base.insert("keyword".into(), json!(o.query));
            if let Some(e) = &o.extensions {
                base.insert("extensions".into(), json!(e));
            }
            let (items, page) = self
                .wiki_pages(
                    "doc",
                    "search_documents",
                    &base,
                    "pageSize",
                    "pageToken",
                    size,
                    &["documents", "docs", "nodes", "items", "list"],
                    &o.page,
                )
                .await?;
            let nodes = project_rows_keep(&items, NODE_ALIASES);
            let mut out = Map::new();
            out.insert("count".into(), json!(nodes.len()));
            out.insert("nodes".into(), Value::Array(nodes));
            add_wiki_pagination(&mut out, &page);
            Ok::<Value, Fail>(Value::Object(out))
        }
        .await;
        finish("doc/search_documents", r)
    }

    /// dws `verifyWikiNodeWrite`：写响应 `success=true` + 新 nodeId → 读回 ID / workspace / folder。
    async fn verify_node_write(
        &self,
        written: &Value,
        op: &str,
        source: &str,
        workspace: &str,
        folder: Option<&str>,
    ) -> FResult<(String, Obj)> {
        let id = nested_string(&obj(written), &["nodeId", "fileId", "id"]);
        let receipt = |e: Fail| -> Fail {
            let mut rc = json!({ "expectedWorkspaceId": workspace, "newResourceConfirmed": false });
            if !id.is_empty() {
                rc["returnedNodeId"] = json!(id);
            }
            if !source.is_empty() {
                rc["sourceNodeId"] = json!(source);
            }
            if let Some(f) = folder {
                rc["expectedFolderId"] = json!(f);
            }
            Fail::with(
                DtError {
                    message: format!("节点写请求已提交，但核验未完成：{}", e.e.message),
                    ..e.e
                },
                json!({ "writeReceipt": rc,
                    "hint": "先在同一 profile 下按 writeReceipt 核对；返回 ID 不证明本轮资源归属，禁止直接重试或自动删除。" }),
            )
        };
        let res: FResult<Obj> = async {
            require_write(written, op)?;
            if id.is_empty() {
                return Err(rerr(
                    op,
                    "missing_created_id",
                    "写响应缺少新 nodeId；远端效果未知",
                )
                .into());
            }
            if !source.is_empty() && id == source {
                return Err(rerr(op, "copy_id_not_new", "副本 nodeId 与源节点相同").into());
            }
            let rb = self
                .wiki_get("doc", "get_document_info", json!({ "nodeId": id }))
                .await?;
            if first_string(&rb, &["nodeId", "id", "fileId"]) != id {
                return Err(
                    rerr(op, "readback_id_mismatch", "写后读回节点 ID 缺失或不一致").into(),
                );
            }
            if first_string(&rb, &["workspaceId", "spaceId"]) != workspace {
                return Err(rerr(
                    op,
                    "workspace_readback_mismatch",
                    "写后读回知识库缺失或不一致",
                )
                .into());
            }
            if let Some(f) = folder {
                let got = first_string(&rb, &["folderId", "parentId"]);
                if got.is_empty() || got != f {
                    return Err(
                        rerr(op, "folder_readback_mismatch", "写后读回父目录缺失或不一致").into(),
                    );
                }
            }
            Ok(rb)
        }
        .await;
        match res {
            Ok(rb) => Ok((id, rb)),
            Err(e) => Err(receipt(e)),
        }
    }

    /// 创建知识库节点并严格读回（dws `wiki +node-create` → `doc/create_file`）：nodeId、workspace、名称、类型、
    /// 显式父文件夹都要一致。`node_type` 默认 adoc（adoc / axls / able / appt / adraw / amind / folder）。
    pub async fn create_node_verified(
        &self,
        workspace: &str,
        name: &str,
        node_type: Option<&str>,
        folder: Option<&str>,
    ) -> ApiResult {
        const OP: &str = "doc/create_file";
        let t = node_type.unwrap_or("adoc");
        if !matches!(
            t,
            "adoc" | "axls" | "able" | "appt" | "adraw" | "amind" | "folder"
        ) {
            return finish(
                OP,
                Err(
                    verr("--type 只能是 adoc / axls / able / appt / adraw / amind / folder").into(),
                ),
            );
        }
        let mut a = json!({ "workspaceId": workspace, "name": name, "type": t });
        if let Some(f) = folder {
            a["folderId"] = json!(f);
        }
        let r = self
            .write(
                WriteMeta::new("wikiNodeCreate")
                    .to(json!({ "workspaceId": workspace, "name": name })),
                "doc",
                "create_file",
                Ok(a),
            )
            .await;
        if !proceed(&r) {
            return r;
        }
        let v = async {
            let raw = r.data.clone().unwrap_or(Value::Null);
            let (id, ver) = self.verify_node_write(&raw, OP, "", workspace, folder).await?;
            let check = || -> DtResult<()> {
                let pid = first_string(&ver, &["folderId", "parentFolderId", "parentId"]);
                if let Some(f) = folder.filter(|f| !f.is_empty()) {
                    if pid != f {
                        return Err(rerr(OP, "folder_readback_mismatch", "读回节点的父文件夹与请求目标不一致"));
                    }
                }
                if first_string(&ver, &["name", "title", "nodeName", "fileName"]) != name {
                    return Err(rerr(OP, "readback_name_mismatch", "创建后读回的节点名称与请求不一致"));
                }
                let nt = wiki_node_type(&ver);
                if nt.is_empty() || nt != t.to_lowercase() {
                    return Err(rerr(OP, "readback_type_mismatch", "创建后读回的节点类型与请求不一致"));
                }
                Ok(())
            };
            check().map_err(|e| {
                Fail::with(
                    DtError { message: format!("节点写请求已提交，但核验未完成：{}", e.message), ..e },
                    json!({ "writeReceipt": { "expectedWorkspaceId": workspace, "newResourceConfirmed": false, "returnedNodeId": id } }),
                )
            })?;
            Ok::<Value, Fail>(json!({ "success": true, "nodeId": id, "workspaceId": workspace, "requestedType": t, "node": project_node(&ver) }))
        }
        .await;
        settle(r, v)
    }

    /// 复制知识库节点并验证独立副本（dws `wiki +node-copy` → `doc/copy_document`）。`node` 必须是稳定节点 ID（不接受 URL）。
    pub async fn copy_node_verified(
        &self,
        workspace: &str,
        node: &str,
        folder: Option<&str>,
    ) -> ApiResult {
        const OP: &str = "doc/copy_document";
        let l = node.trim().to_lowercase();
        if l.starts_with("http://") || l.starts_with("https://") {
            return finish(
                OP,
                Err(
                    verr("--node 不接受 http(s) URL；请先通过 wiki +node-get 取得真实 nodeId")
                        .with_code("stable_node_id_required")
                        .into(),
                ),
            );
        }
        let mut a = json!({ "workspaceId": workspace, "nodeId": node });
        if let Some(f) = folder {
            a["targetFolderId"] = json!(f);
        }
        if self.options().dry_run {
            return self
                .write(
                    WriteMeta::new("wikiNodeCopy").to(json!({ "nodeId": node })),
                    "doc",
                    "copy_document",
                    Ok(a),
                )
                .await;
        }
        let src = async {
            let s = self
                .wiki_get("doc", "get_document_info", json!({ "nodeId": node }))
                .await?;
            let sid = first_string(&s, &["nodeId", "id", "fileId", "dentryUuid"]);
            if sid.is_empty() {
                return Err(rerr(OP, "readback_missing_id", "读回节点缺少 nodeId").into());
            }
            if sid != node {
                return Err(rerr(OP, "readback_id_mismatch", "读回节点 ID 与预期不一致").into());
            }
            if first_string(&s, &["workspaceId", "spaceId"]).is_empty() {
                return Err(rerr(
                    OP,
                    "source_missing_workspace",
                    "源节点读回缺少 workspaceId，无法报告复制前位置",
                )
                .into());
            }
            Ok::<Obj, Fail>(s)
        }
        .await;
        let source = match src {
            Ok(s) => s,
            Err(f) => return finish(OP, Err(f)),
        };
        let r = self
            .write(
                WriteMeta::new("wikiNodeCopy").to(json!({ "nodeId": node })),
                "doc",
                "copy_document",
                Ok(a),
            )
            .await;
        if !proceed(&r) {
            return r;
        }
        let v = async {
            let raw = r.data.clone().unwrap_or(Value::Null);
            let (id, ver) = self.verify_node_write(&raw, OP, node, workspace, folder).await?;
            let (st, ct) = (wiki_node_type(&source), wiki_node_type(&ver));
            if !st.is_empty() && !ct.is_empty() && st != ct {
                return Err(Fail::with(
                    rerr(OP, "copy_type_mismatch", "节点写请求已提交，但核验未完成：副本类型与源节点不一致"),
                    json!({ "writeReceipt": { "expectedWorkspaceId": workspace, "newResourceConfirmed": false, "returnedNodeId": id, "sourceNodeId": node } }),
                ));
            }
            let sp = project_node(&source);
            let cp = project_node(&ver);
            let mut out = json!({ "success": true, "sourceNodeId": node, "nodeId": id,
                "sourceWorkspaceId": first_string(&obj(&sp), &["workspaceId", "spaceId"]),
                "targetWorkspaceId": first_string(&obj(&cp), &["workspaceId", "spaceId"]),
                "source": sp, "copy": cp });
            let fid = first_string(&obj(&cp), &["folderId", "parentFolderId", "parentId"]);
            if !fid.is_empty() {
                out["targetFolderId"] = json!(fid);
            }
            Ok::<Value, Fail>(out)
        }
        .await;
        settle(r, v)
    }

    /// dws `executeMove`。
    async fn wiki_execute_move(
        &self,
        node: &str,
        workspace: Option<&str>,
        folder: Option<&str>,
        to_drive: bool,
    ) -> ApiResult {
        const OP: &str = "doc/move_document";
        let pre = async {
            let p = self
                .wiki_get("doc", "get_document_info", json!({ "nodeId": node }))
                .await?;
            let pid = first_string(&p, &["nodeId", "id", "fileId", "dentryUuid"]);
            if pid.is_empty() {
                return Err(rerr(OP, "readback_missing_id", "读回节点缺少 nodeId").into());
            }
            if pid != node {
                return Err(rerr(OP, "readback_id_mismatch", "读回节点 ID 与预期不一致").into());
            }
            let before = first_string(&p, &["workspaceId", "spaceId"]);
            if before.is_empty() {
                return Err(rerr(
                    OP,
                    "source_missing_workspace",
                    "移动前节点缺少 workspaceId，无法验证位置变化",
                )
                .into());
            }
            if to_drive && workspace.is_some_and(|w| w != before) {
                return Err(rerr(
                    OP,
                    "source_workspace_mismatch",
                    "移动前节点不属于 --workspace 指定的来源知识库",
                )
                .into());
            }
            Ok::<(Obj, String), Fail>((p, before))
        }
        .await;
        let (preflight, before) = match pre {
            Ok(x) => x,
            Err(f) => return finish(OP, Err(f)),
        };
        let mut a = json!({ "nodeId": node });
        if !to_drive {
            a["workspaceId"] = json!(workspace.unwrap_or_default());
        }
        if let Some(f) = folder {
            a["targetFolderId"] = json!(f);
        }
        let label = if to_drive {
            "wikiMoveToDrive"
        } else {
            "wikiMove"
        };
        let mut r = self
            .write(
                WriteMeta::new(label).to(json!({ "nodeId": node })),
                "doc",
                "move_document",
                Ok(a.clone()),
            )
            .await;
        if r.dry_run {
            let mut target = if to_drive {
                json!({ "domain": "my_documents" })
            } else {
                json!({ "domain": "wiki", "workspaceId": workspace.unwrap_or_default() })
            };
            if let Some(f) = folder {
                target["folderId"] = json!(f);
            }
            r.data = Some(
                json!({ "dryRun": true, "executed": false, "operation": OP, "arguments": a,
                "source": project_node(&preflight), "requestedTarget": target }),
            );
        }
        if !proceed(&r) {
            return r;
        }
        let v = async {
            require_write(r.data.as_ref().unwrap_or(&Value::Null), OP)?;
            let ver = self.wiki_get("doc", "get_document_info", json!({ "nodeId": node })).await?;
            if first_string(&ver, &["nodeId", "id", "fileId"]) != node {
                return Err(rerr(OP, "readback_id_mismatch", "移动后读回节点 ID 不一致").into());
            }
            let after = first_string(&ver, &["workspaceId", "spaceId"]);
            let mut target_space = None;
            if to_drive {
                if after.is_empty() || before == after {
                    return Err(rerr(OP, "drive_move_not_verified", "移动到我的文档后 workspace 未发生可验证变化").into());
                }
                match self.wiki_scan_spaces("myWikiSpace", &after, false).await? {
                    Scan::Found(s) => target_space = Some(s),
                    Scan::NotFound => {
                        return Err(rerr("wiki/list_wikiSpaces", "my_documents_workspace_not_found", "移动后 workspace 不在当前账号的我的文档空间列表中").into())
                    }
                }
            } else if Some(after.as_str()) != workspace {
                return Err(rerr(OP, "workspace_readback_mismatch", "移动后读回的目标知识库不一致").into());
            }
            if let Some(f) = folder {
                if first_string(&ver, &["folderId", "parentFolderId", "parentId"]) != f {
                    return Err(rerr(OP, "folder_readback_mismatch", "移动后读回的目标文件夹不一致").into());
                }
            }
            let tp = project_node(&ver);
            let mut out = json!({ "success": true, "nodeId": node, "targetDomain": if to_drive { "my_documents" } else { "wiki" },
                "sourceWorkspaceId": before, "targetWorkspaceId": after,
                "source": project_node(&preflight), "target": tp, "node": tp });
            let fid = first_string(&obj(&tp), &["folderId", "parentFolderId", "parentId"]);
            if !fid.is_empty() {
                out["targetFolderId"] = json!(fid);
            }
            if let Some(s) = target_space {
                out["targetSpace"] = Value::Object(s);
            }
            Ok::<Value, Fail>(out)
        }
        .await;
        settle(r, v)
    }

    /// 移动节点到知识库并读回验证（dws `wiki +move` / `+node-move` → `doc/move_document`）。
    pub async fn move_node_verified(
        &self,
        workspace: &str,
        node: &str,
        folder: Option<&str>,
    ) -> ApiResult {
        self.wiki_execute_move(node, Some(workspace), folder, false)
            .await
    }

    /// 移动 Wiki 节点到「我的文档」并验证目标域（dws `wiki +move-to-drive`）。
    /// `workspace` 可选，用于断言来源知识库；移动后要求 workspace 变化且属于 myWikiSpace。
    pub async fn move_node_to_drive(
        &self,
        node: &str,
        workspace: Option<&str>,
        folder: Option<&str>,
    ) -> ApiResult {
        self.wiki_execute_move(node, workspace, folder, true).await
    }

    /// 删除知识库节点（dws `wiki +node-delete`）：预读确认节点属于 `workspace`，删除响应必须 `success=true`。
    pub async fn delete_node_verified(&self, workspace: &str, node: &str) -> ApiResult {
        const OP: &str = "doc/delete_document";
        let pre = async {
            let p = self
                .wiki_get("doc", "get_document_info", json!({ "nodeId": node }))
                .await?;
            require_response(&Value::Object(p.clone()), "doc/get_document_info")?;
            let id = first_string(&p, &["nodeId", "id", "fileId"]);
            if id.is_empty() {
                return Err(rerr(
                    OP,
                    "missing_preflight_node_id",
                    "删除预检缺少节点 ID，未发送删除请求",
                )
                .into());
            }
            if id != node {
                return Err(rerr(
                    OP,
                    "node_preflight_mismatch",
                    "删除预检返回的节点与请求不一致，未发送删除请求",
                )
                .into());
            }
            let ws = first_string(&p, &["workspaceId", "spaceId"]);
            if ws.is_empty() {
                return Err(rerr(
                    OP,
                    "missing_preflight_workspace",
                    "删除预检缺少知识库归属，未发送删除请求",
                )
                .into());
            }
            if ws != workspace {
                return Err(rerr(
                    OP,
                    "workspace_preflight_mismatch",
                    "节点不属于请求确认的知识库",
                )
                .into());
            }
            Ok::<Obj, Fail>(p)
        }
        .await;
        let target = match pre {
            Ok(p) => p,
            Err(f) => return finish(OP, Err(f)),
        };
        let mut r = self
            .write(
                WriteMeta::new("wikiNodeDelete").to(json!({ "nodeId": node })),
                "doc",
                "delete_document",
                Ok(json!({ "nodeId": node })),
            )
            .await;
        if r.dry_run {
            r.data = Some(
                json!({ "dryRun": true, "executed": false, "operation": OP, "target": target }),
            );
        }
        if !proceed(&r) {
            return r;
        }
        let v = require_write(r.data.as_ref().unwrap_or(&Value::Null), OP)
            .map(|_| json!({ "success": true, "nodeId": node, "deleted": true }))
            .map_err(Fail::from);
        settle(r, v)
    }

    /// 严格分页列出知识库动态（dws `wiki +feed-list` → `wiki/list_workspace_feeds`，`limit` 默认 10）。只读。
    pub async fn list_feeds_strict(&self, o: WikiFeedListStrictOptions) -> ApiResult {
        let r = async {
            validate_page(&o.page)?;
            let mut base = Map::new();
            base.insert("workspaceId".into(), json!(o.workspace));
            if let Some(e) = o.exclude_file {
                base.insert("excludeFile".into(), json!(e));
            }
            let (items, page) = self
                .wiki_pages(
                    "wiki",
                    "list_workspace_feeds",
                    &base,
                    "maxResults",
                    "nextToken",
                    o.limit.unwrap_or(10),
                    &["feeds", "items", "list"],
                    &o.page,
                )
                .await?;
            let feeds = project_rows_keep(
                &items,
                &[
                    ("id", &["id", "feedId"]),
                    ("type", &["type", "feedType", "action"]),
                    ("time", &["time", "createTime"]),
                    ("name", &["name", "title", "fileName"]),
                    ("nodeId", &["nodeId", "fileId"]),
                ],
            );
            let mut out = Map::new();
            out.insert("count".into(), json!(feeds.len()));
            out.insert("feeds".into(), Value::Array(feeds));
            add_wiki_pagination(&mut out, &page);
            Ok::<Value, Fail>(Value::Object(out))
        }
        .await;
        finish("wiki/list_workspace_feeds", r)
    }

    /// 按名称解析知识库 spaceId（dws `wiki +resolve-space` → `wiki/search_wikiSpaces`）。只读。
    /// 唯一命中 `{resolved: true, spaceId, name}`；多个 `{resolved: false, count, candidates}`；零命中报错。
    pub async fn resolve_space(&self, name: &str) -> ApiResult {
        const OP: &str = "wiki/search_wikiSpaces";
        let r = async {
            let d = self
                .caller()
                .call("wiki", "search_wikiSpaces", json!({ "keyword": name }))
                .await?;
            let items = strict_spaces(&d)?;
            let c: Vec<Value> = items
                .iter()
                .map(|(id, n)| json!({ "spaceId": id, "name": n }))
                .collect();
            match c.len() {
                0 => Err(verr(format!("没有找到名称包含 {name} 的知识空间")).into()),
                1 => Ok::<Value, Fail>(
                    json!({ "resolved": true, "spaceId": c[0]["spaceId"], "name": c[0]["name"] }),
                ),
                n => Ok(json!({ "resolved": false, "count": n, "candidates": c })),
            }
        }
        .await;
        finish(OP, r)
    }

    /// 在指定名称的知识库根目录新建文档（dws `wiki +wiki-new-doc`）：`search_wikiSpaces` 只接受精确同名
    /// （忽略大小写）的唯一候选 → `doc/create_file`（type=adoc）→ `doc/get_document_info` 读回 nodeId。
    pub async fn create_doc(&self, space: &str, title: &str) -> ApiResult {
        const OP: &str = "doc/create_file";
        let (space, title) = (space.trim(), title.trim());
        if space.is_empty() {
            return finish(OP, Err(verr("--space 不能为空").into()));
        }
        if title.is_empty() {
            return finish(OP, Err(verr("--title 不能为空").into()));
        }
        let ws = async {
            let d = self
                .caller()
                .call("wiki", "search_wikiSpaces", json!({ "keyword": space }))
                .await?;
            let spaces = loose_spaces(&d)?;
            if spaces.is_empty() {
                return Err(verr(format!(
                    "没找到名为 {space:?} 的知识库；换个更完整/精确的空间名再试。"
                ))
                .into());
            }
            let exact: Vec<&(String, String)> = spaces
                .iter()
                .filter(|(_, n)| n.trim().eq_ignore_ascii_case(space))
                .collect();
            match exact.as_slice() {
                [] => Err(verr(format!(
                    "未找到精确同名的知识库 {space:?}；请提供完整名称。"
                ))
                .into()),
                [(id, _)] => Ok::<String, Fail>(id.clone()),
                many => Err(verr(format!(
                    "{space:?} 匹配到 {} 个知识库：{}。请用更精确的空间名再试。",
                    many.len(),
                    many.iter()
                        .map(|(i, n)| format!("{n}({i})"))
                        .collect::<Vec<_>>()
                        .join("、")
                ))
                .into()),
            }
        }
        .await;
        let ws = match ws {
            Ok(w) => w,
            Err(f) => return finish("wiki/search_wikiSpaces", Err(f)),
        };
        let mut r = self
            .write(
                WriteMeta::new("wikiNewDoc").to(json!({ "workspaceId": ws, "name": title })),
                "doc",
                "create_file",
                Ok(json!({ "workspaceId": ws, "name": title, "type": "adoc" })),
            )
            .await;
        if r.dry_run {
            r.data = Some(
                json!({ "dryRun": true, "space": space, "title": title, "wouldCreateIn": ws }),
            );
        }
        if !proceed(&r) {
            return r;
        }
        let v = async {
            let c = obj(r.data.as_ref().unwrap_or(&Value::Null));
            if c.get("success").and_then(Value::as_bool) != Some(true) {
                return Err(rerr(OP, "missing_terminal_success", "create_file 未返回 success=true，无法证明文档已创建").into());
            }
            let id = nested_string(&c, &["nodeId", "fileId", "id"]);
            if id.is_empty() {
                return Err(rerr(OP, "missing_created_id", "create_file 未返回 nodeId，远端效果未知").into());
            }
            let ver = self.caller().call("doc", "get_document_info", json!({ "nodeId": id })).await?;
            let vm = obj(&ver);
            if let Some(s) = vm.get("success") {
                if s.as_bool() != Some(true) {
                    return Err(rerr("doc/get_document_info", "readback_failed", "新建文档读回未成功").into());
                }
            }
            if nested_string(&vm, &["nodeId", "fileId", "id"]) != id {
                return Err(rerr("doc/get_document_info", "readback_id_mismatch", "新建文档读回 nodeId 不一致").into());
            }
            Ok::<Value, Fail>(json!({ "success": true, "nodeId": id, "space": space, "title": title, "document": ver }))
        }
        .await;
        settle(r, v)
    }
}

/// 毫秒 → 东八区 `YYYY-MM-DD HH:MM`。
fn fmt_cst(ms: i64) -> String {
    use chrono::TimeZone;
    chrono::FixedOffset::east_opt(8 * 3600)
        .unwrap()
        .timestamp_millis_opt(ms)
        .single()
        .map(|t| t.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

/// dws `feedTypeLabels`。
fn feed_label(t: i64) -> Option<&'static str> {
    Some(match t {
        0 => "创建文档",
        1 => "更新文档",
        2 => "评论文档",
        3 => "点赞文档",
        4 => "加入团队空间",
        5 => "表格选区数据变更",
        6 => "更新 office 文件",
        7 => "上传普通文件",
        8 => "上传媒体文件",
        9 => "上传文件夹",
        10 => "上传文件夹 V2",
        11 => "加入团队",
        12 => "创建知识库",
        _ => return None,
    })
}

fn space_pair(m: &Obj) -> (String, String) {
    let id = ["workspaceId", "spaceId", "space_id", "id"]
        .iter()
        .find_map(|k| {
            m.get(*k)
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_default()
        .to_string();
    let name = ["name", "spaceName", "title"]
        .iter()
        .find_map(|k| {
            m.get(*k)
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_default()
        .to_string();
    (id, name)
}

fn to_pairs(op: &str, arr: &[Value]) -> DtResult<Vec<(String, String)>> {
    let mut out = Vec::new();
    for (i, it) in arr.iter().enumerate() {
        let Value::Object(m) = it else {
            return Err(rerr(
                op,
                "malformed_collection_item",
                format!("search_wikiSpaces 第 {i} 项不是对象"),
            ));
        };
        let (id, name) = space_pair(m);
        if id.is_empty() || name.is_empty() {
            return Err(rerr(
                op,
                "malformed_collection_item",
                format!("search_wikiSpaces 第 {i} 项缺少名称或 workspaceId"),
            ));
        }
        out.push((id, name));
    }
    Ok(out)
}

fn check_success(op: &str, m: &Obj) -> DtResult<()> {
    if m.is_empty() {
        return Err(rerr(
            op,
            "empty_tool_response",
            "search_wikiSpaces 返回空响应，不能当作零命中",
        ));
    }
    if let Some(s) = m.get("success") {
        if s.as_bool() != Some(true) {
            return Err(rerr(op, "remote_failure", "search_wikiSpaces 未成功"));
        }
    }
    Ok(())
}

/// dws `resolveSpaceItemsStrict`。
fn strict_spaces(d: &Value) -> DtResult<Vec<(String, String)>> {
    const OP: &str = "wiki/search_wikiSpaces";
    let m = obj(d);
    check_success(OP, &m)?;
    let mut cs = vec![m.clone()];
    for w in ["result", "data"] {
        if let Some(v) = m.get(w) {
            let Value::Object(i) = v else {
                return Err(rerr(
                    OP,
                    "malformed_envelope",
                    "search_wikiSpaces 响应包装不是对象",
                ));
            };
            cs.push(i.clone());
        }
    }
    for c in &cs {
        for k in ["wikiSpaces", "spaces", "items", "list", "records"] {
            match c.get(k) {
                None => continue,
                Some(Value::Array(a)) => return to_pairs(OP, a),
                Some(_) => {
                    return Err(rerr(
                        OP,
                        "malformed_collection",
                        "search_wikiSpaces 业务集合不是数组",
                    ))
                }
            }
        }
    }
    Err(rerr(
        OP,
        "missing_collection",
        "search_wikiSpaces 缺少 wikiSpaces 数组，不能投影为空",
    ))
}

/// dws `wikiNewDocExtractSpaces`。
fn loose_spaces(d: &Value) -> DtResult<Vec<(String, String)>> {
    const OP: &str = "wiki/search_wikiSpaces";
    let m = obj(d);
    if d.is_null() {
        return Err(rerr(
            OP,
            "empty_tool_response",
            "search_wikiSpaces 返回空响应，不能当作零命中",
        ));
    }
    if let Some(s) = m.get("success") {
        if s.as_bool() != Some(true) {
            return Err(rerr(OP, "remote_failure", "search_wikiSpaces 未成功"));
        }
    }
    for k in [
        "result",
        "data",
        "list",
        "wikiSpaces",
        "spaces",
        "items",
        "records",
    ] {
        match m.get(k) {
            Some(Value::Array(a)) => return to_pairs(OP, a),
            Some(Value::Object(v)) => {
                for k2 in ["list", "wikiSpaces", "spaces", "items", "records", "result"] {
                    if let Some(raw) = v.get(k2) {
                        let Value::Array(a) = raw else {
                            return Err(rerr(
                                OP,
                                "malformed_collection",
                                "search_wikiSpaces 业务集合不是数组",
                            ));
                        };
                        return to_pairs(OP, a);
                    }
                }
            }
            _ => {}
        }
    }
    Err(rerr(
        OP,
        "missing_collection",
        "search_wikiSpaces 缺少 wikiSpaces 数组，不能投影为空",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(string_int("limit", Some("5"), 20, 1, 50).unwrap(), 5);
        assert!(string_int("limit", Some("99"), 20, 1, 50).is_err());
        assert_eq!(string_int("limit", None, 20, 1, 50).unwrap(), 20);
        assert_eq!(feed_label(12), Some("创建知识库"));
        assert!(strict_spaces(&json!({ "result": { "wikiSpaces": [{ "id": "w" }] } })).is_err());
        assert_eq!(
            loose_spaces(&json!({ "result": { "list": [{ "workspaceId": "w", "name": "n" }] } }))
                .unwrap()
                .len(),
            1
        );
        assert!(validate_page(&WikiPageOptions {
            max_items: Some(3),
            ..Default::default()
        })
        .is_err());
    }
}
