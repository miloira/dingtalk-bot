//! dws `drive +xxx` 快捷命令（`internal/shortcut/drive`、`internal/shortcut/smart/find_file.go`）：
//! 严格响应校验、分页证据、写后读回验证。

use serde_json::{json, Map, Value};

use super::common::*;
use super::transfer::{self, DriveUpload};
use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::DtError;

/// `drive +list`
#[derive(Debug, Clone, Default)]
pub struct DriveListStrictOptions {
    /// 钉盘空间 ID（纯数字），不传则「我的文件」
    pub space_id: Option<String>,
    /// 父节点 ID（dentryUuid），不传则空间根目录
    pub folder: Option<String>,
    /// 每页数量（默认 20，最大 50）
    pub limit: Option<i64>,
    /// 分页游标
    pub cursor: Option<String>,
    /// 有界读取全部后续页
    pub page_all: bool,
    /// `page_all` 最多页数（默认 20，> 0）
    pub max_pages: Option<i64>,
    /// `page_all` 最多条目（默认 500，> 0）
    pub max_items: Option<i64>,
    /// 排序字段：createTime | modifyTime | name
    pub order_by: Option<String>,
    /// 排序方向：asc | desc
    pub order: Option<String>,
    /// 返回缩略图信息
    pub thumbnail: bool,
}

/// `drive +search`
#[derive(Debug, Clone, Default)]
pub struct DriveSearchStrictOptions {
    /// 搜索关键词（必填）
    pub query: String,
    /// `file`（钉盘文件）| `space`（团队空间）
    pub target: Option<String>,
    /// 内容类型：alidoc,document,image,video,audio,archive
    pub file_types: Option<Vec<String>>,
    /// 扩展名（不含点）
    pub extensions: Option<Vec<String>>,
    /// 创建者 userId
    pub creator_uids: Option<Vec<String>>,
    /// 创建时间起（毫秒，含）
    pub created_from: Option<i64>,
    /// 创建时间止（毫秒，含）
    pub created_to: Option<i64>,
    /// 修改时间起（毫秒，含）
    pub modified_from: Option<i64>,
    /// 修改时间止（毫秒，含）
    pub modified_to: Option<i64>,
    /// 每页数量（默认 10，最大 30）
    pub limit: Option<i64>,
    pub cursor: Option<String>,
    pub page_all: bool,
    pub max_pages: Option<i64>,
    pub max_items: Option<i64>,
}

/// `drive +recent`
#[derive(Debug, Clone, Default)]
pub struct DriveRecentStrictOptions {
    /// 0=最近访问（默认），1=最近编辑
    pub operate_type: Option<i64>,
    /// 0=全部，1=我创建，2=他人创建
    pub creator_type: Option<i64>,
    /// 每页数量（默认 20，最大 20）
    pub limit: Option<i64>,
    pub cursor: Option<String>,
    pub page_all: bool,
    pub max_pages: Option<i64>,
    pub max_items: Option<i64>,
}

/// `drive +inspect`
#[derive(Debug, Clone, Default)]
pub struct DriveInspectOptions {
    /// 节点 ID（必填）
    pub node: String,
    pub space_id: Option<String>,
    /// 附带阅读 / 编辑 / 下载统计
    pub include_stats: bool,
    /// 附带互联网公开状态
    pub include_publish: bool,
    /// 附带封面
    pub include_cover: bool,
}

/// `drive +upload`
#[derive(Debug, Clone, Default)]
pub struct DriveUploadStrictOptions {
    /// 工作目录内的相对文件路径（必填）
    pub file: String,
    /// 远端显示名称，默认本地文件名
    pub file_name: Option<String>,
    /// 钉盘上传 MIME 类型（与 workspace 互斥）
    pub mime_type: Option<String>,
    /// 钉盘空间 ID（与 workspace 互斥）
    pub space_id: Option<String>,
    /// 知识库 / 文档空间 workspaceId
    pub workspace: Option<String>,
    /// 目标域内的父文件夹 ID（与 node 互斥）
    pub folder: Option<String>,
    /// 覆盖目标文件 ID
    pub node: Option<String>,
}

const LIST_KEYS: &[&str] = &["items", "files", "dentries", "entries", "nodes", "list"];

fn opt_str(m: &mut Map<String, Value>, k: &str, v: &Option<String>) {
    if let Some(s) = v {
        m.insert(k.into(), json!(s));
    }
}

fn is_online(info: &Obj) -> bool {
    let ext = first_string(info, &["extension", "fileExtension", "ext"]).to_lowercase();
    if matches!(ext.as_str(), "adoc" | "axls" | "able" | "amind" | "adraw") {
        return true;
    }
    let ct = first_string(info, &["contentType", "docType"]).to_uppercase();
    matches!(ct.as_str(), "DOC" | "SHEET" | "TABLE" | "MIND" | "DRAW")
}

fn is_folder(info: &Obj) -> bool {
    let t = first_string(info, &["type", "nodeType", "fileType"]).to_lowercase();
    matches!(t.as_str(), "folder" | "dir" | "directory")
}

/// dws `normalizedDriveRename`：返回 (请求名, 可接受的读回名)。
pub(crate) fn normalized_rename(name: &str, info: &Obj) -> (String, Vec<String>) {
    let name = name.trim().to_string();
    let mut expected = vec![name.clone()];
    if is_folder(info) {
        return (name, expected);
    }
    let ext = first_string(info, &["extension", "fileExtension", "ext"])
        .trim_start_matches('.')
        .to_lowercase();
    if ext.is_empty() {
        return (name, expected);
    }
    let suffix = format!(".{ext}");
    if name.len() > suffix.len()
        && name.is_char_boundary(name.len() - suffix.len())
        && name[name.len() - suffix.len()..].eq_ignore_ascii_case(&suffix)
    {
        return (name[..name.len() - suffix.len()].to_string(), expected);
    }
    expected.push(format!("{name}{suffix}"));
    (name, expected)
}

/// dws `driveReadbackNameMatches`。
fn readback_name_matches(d: &Obj, requested: &str) -> bool {
    let remote = first_string(d, &["name", "fileName"]);
    if remote == requested {
        return true;
    }
    let ext = first_string(d, &["extension", "fileExtension", "ext"]);
    let ext = ext.trim_start_matches('.');
    !ext.is_empty() && format!("{remote}.{ext}") == requested
}

/// dws `driveCommittedWriteMismatch`。
fn committed_mismatch(
    reason: &str,
    msg: String,
    node: &str,
    requested: &str,
    actual: &str,
    resource: Value,
) -> Fail {
    Fail::with(
        DtError::api(msg).with_code(reason),
        json!({ "status": "partial_success", "complete": false, "retrySafe": false, "nodeId": node,
            "requestedName": requested, "actualName": actual, "resource": resource,
            "hint": "远端写入已经提交；请根据 details 核对或修正资源，禁止盲目重试创建或上传" }),
    )
}

fn version_number(v: &Value) -> Option<i64> {
    match v.get("version") {
        Some(Value::Number(n)) => n.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64),
        Some(Value::String(s)) => {
            let digits: String = s
                .trim()
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '-')
                .collect();
            digits.parse().ok()
        }
        _ => None,
    }
}

impl DingTalkBot {
    async fn drive_get(&self, product: &str, tool: &str, args: Value) -> FResult<Obj> {
        let d = self.caller().call(product, tool, args).await?;
        Ok(require_object(&d, &format!("{product}/{tool}"))?)
    }

    /// 严格分页列出钉盘文件和文件夹（dws `drive +list` → `drive/list_files`）。只读。
    /// 服务端明确空数组才表示空目录；缺字段、坏元素、游标停滞都失败（`data` 带已取到的部分结果）。
    pub async fn drive_list_strict(&self, o: DriveListStrictOptions) -> ApiResult {
        let r = async {
            let (mp, mi) = validate_auto_page(o.page_all, o.max_pages, o.max_items)?;
            let mut base = Map::new();
            opt_str(&mut base, "spaceId", &o.space_id);
            opt_str(&mut base, "parentId", &o.folder);
            opt_str(&mut base, "orderBy", &o.order_by);
            opt_str(&mut base, "order", &o.order);
            if o.thumbnail {
                base.insert("withThumbnail".into(), json!(true));
            }
            collect_pages(
                self.caller(),
                base,
                PageOpts {
                    page_all: o.page_all,
                    page_size: o.limit.unwrap_or(20),
                    max_pages: mp,
                    max_items: mi,
                    cursor: o.cursor.clone().unwrap_or_default(),
                    server: "drive",
                    tool: "list_files",
                    output_key: "files",
                    size_param: "maxResults",
                    cursor_param: "nextToken",
                    keys: LIST_KEYS,
                    aliases: &[
                        ("name", &["name", "fileName", "dentryName", "title"]),
                        ("type", &["type", "dentryType", "fileType", "spaceType"]),
                        ("nodeId", &["fileId", "dentryUuid", "nodeId", "id"]),
                        ("dentryId", &["dentryId"]),
                        ("fileSize", &["fileSize", "size", "byteSize", "length"]),
                    ],
                },
            )
            .await
        }
        .await;
        finish("drive/list_files", r)
    }

    /// 获取钉盘文件 / 文件夹元数据（dws `drive +info` → `drive/get_file_info`）。只读，返回业务对象。
    pub async fn drive_info_strict(&self, node: &str, space_id: Option<&str>) -> ApiResult {
        let mut a = json!({ "fileId": node });
        if let Some(s) = space_id {
            a["spaceId"] = json!(s);
        }
        let r = self
            .drive_get("drive", "get_file_info", a)
            .await
            .map(Value::Object);
        finish("drive/get_file_info", r)
    }

    /// 安全下载钉盘文件到工作目录（dws `drive +download` → `drive/download_file` + HTTP GET）。
    /// `output` 是工作目录内相对路径（文件或目录），目标已存在时拒绝（本入口不覆盖）。
    pub async fn drive_download_strict(
        &self,
        node: &str,
        space_id: Option<&str>,
        output: &str,
    ) -> ApiResult {
        let r = async {
            let output = required(output, "output")?;
            let mut a = json!({ "fileId": node });
            if let Some(s) = space_id {
                a["spaceId"] = json!(s);
            }
            let art = transfer::download_to(
                self.caller(),
                "drive",
                "download_file",
                &a,
                &self.options().cwd,
                &output,
                false,
            )
            .await?;
            if art.bytes == 0 {
                return Err(rerr(
                    "drive/download_file",
                    "empty_download_artifact",
                    "下载完成但本地产物为 0 字节",
                )
                .into());
            }
            Ok::<Value, Fail>(
                json!({ "success": true, "nodeId": node, "savedPath": art.rel, "sizeBytes": art.bytes }),
            )
        }
        .await;
        finish("drive/download_file", r)
    }

    /// 搜索钉盘文件（dws `drive +search` → `drive/search_files`）。只读，严格分页。
    pub async fn drive_search_strict(&self, o: DriveSearchStrictOptions) -> ApiResult {
        let r = async {
            let (mp, mi) = validate_auto_page(o.page_all, o.max_pages, o.max_items)?;
            if let Some(t) = &o.target {
                if t != "file" && t != "space" {
                    return Err(verr("--target 只能是 file / space").into());
                }
            }
            let mut base = Map::new();
            base.insert("keyword".into(), json!(o.query));
            opt_str(&mut base, "searchTarget", &o.target);
            for (k, v) in [
                ("fileTypes", &o.file_types),
                ("extensions", &o.extensions),
                ("creatorUserIds", &o.creator_uids),
            ] {
                if let Some(v) = v {
                    base.insert(k.into(), json!(v));
                }
            }
            for (k, v) in [
                ("createdTimeFrom", o.created_from),
                ("createdTimeTo", o.created_to),
                ("modifiedTimeFrom", o.modified_from),
                ("modifiedTimeTo", o.modified_to),
            ] {
                if let Some(v) = v {
                    base.insert(k.into(), json!(v));
                }
            }
            collect_pages(
                self.caller(),
                base,
                PageOpts {
                    page_all: o.page_all,
                    page_size: o.limit.unwrap_or(10),
                    max_pages: mp,
                    max_items: mi,
                    cursor: o.cursor.clone().unwrap_or_default(),
                    server: "drive",
                    tool: "search_files",
                    output_key: "files",
                    size_param: "pageSize",
                    cursor_param: "pageToken",
                    keys: LIST_KEYS,
                    aliases: &[
                        ("name", &["name", "fileName", "dentryName", "title"]),
                        ("type", &["type", "dentryType", "fileType", "spaceType"]),
                        ("nodeId", &["fileId", "dentryUuid", "nodeId", "id"]),
                        ("dentryId", &["dentryId"]),
                        ("fileSize", &["fileSize", "size", "byteSize", "length"]),
                        (
                            "creatorId",
                            &["creatorId", "creatorUserId", "creator", "creatorUid"],
                        ),
                    ],
                },
            )
            .await
        }
        .await;
        finish("drive/search_files", r)
    }

    /// 搜索文档空间文档（dws `drive +search-docs` → `doc/search_documents`）。只读。
    pub async fn drive_search_docs(&self, query: &str, limit: Option<i64>) -> ApiResult {
        const OP: &str = "doc/search_documents";
        let r = async {
            let mut a = json!({ "keyword": query });
            if let Some(l) = limit {
                a["pageSize"] = json!(l);
            }
            let d = self.caller().call("doc", "search_documents", a).await?;
            let (items, page) =
                require_collection(&d, OP, &["documents", "docs", "nodes", "items", "list"])?;
            let docs = project_rows(
                &items,
                &[
                    (
                        "name",
                        &["name", "title", "docName", "nodeName", "fileName"],
                    ),
                    ("nodeId", &["nodeId", "id", "docId", "dentryUuid", "fileId"]),
                    ("type", &["type", "docType", "nodeType", "fileType"]),
                    ("url", &["url", "docUrl", "link", "webUrl"]),
                ],
            );
            let mut out = Map::new();
            out.insert("count".into(), json!(docs.len()));
            out.insert("docs".into(), Value::Array(docs));
            add_pagination(&mut out, &page);
            Ok::<Value, Fail>(Value::Object(out))
        }
        .await;
        finish(OP, r)
    }

    /// 复制在线文档到指定位置并读回验证（dws `drive +copy` → `doc/copy_document`）。
    /// 先 `doc/get_document_info` 确认是在线文档；普通文件拒绝（会生成 .dlink 快捷方式）。
    pub async fn drive_copy_verified(
        &self,
        node: &str,
        folder: Option<&str>,
        workspace: Option<&str>,
    ) -> ApiResult {
        const OP: &str = "doc/copy_document";
        let pre = match self
            .drive_get("doc", "get_document_info", json!({ "nodeId": node }))
            .await
        {
            Ok(p) => p,
            Err(f) => return finish("doc/get_document_info", Err(f)),
        };
        if !is_online(&pre) {
            return finish(OP, Err(rerr(OP, "ordinary_file_copy_unsupported", "普通钉盘文件当前没有独立副本接口；doc/copy_document 会生成 .dlink 快捷方式。需要快捷入口请用 +create-shortcut；需要独立副本请先 +download 再 +upload").into()));
        }
        let mut a = json!({ "nodeId": node });
        if let Some(f) = folder {
            a["targetFolderId"] = json!(f);
        }
        if let Some(w) = workspace {
            a["workspaceId"] = json!(w);
        }
        let r = self
            .write(
                WriteMeta::new("driveCopy").to(a.clone()),
                "doc",
                "copy_document",
                Ok(a),
            )
            .await;
        if !proceed(&r) {
            return r;
        }
        let v = async {
            let w = require_write(r.data.as_ref().unwrap_or(&Value::Null), OP)?;
            let id = nested_string(&w, &["nodeId", "fileId", "dentryUuid", "id"]);
            if id.is_empty() {
                return Err(rerr(
                    OP,
                    "missing_created_id",
                    "复制响应没有新节点 ID；远端效果未知",
                )
                .into());
            }
            let copy = self
                .drive_get("doc", "get_document_info", json!({ "nodeId": id }))
                .await?;
            Ok::<Value, Fail>(
                json!({ "success": true, "sourceNodeId": node, "nodeId": id, "copy": copy }),
            )
        }
        .await;
        settle(r, v)
    }

    /// 移动文件 / 文档并读回验证位置（dws `drive +move` → `doc/move_document`）。
    pub async fn drive_move_verified(
        &self,
        node: &str,
        folder: Option<&str>,
        workspace: Option<&str>,
    ) -> ApiResult {
        const OP: &str = "doc/move_document";
        let mut a = json!({ "nodeId": node });
        if let Some(f) = folder {
            a["targetFolderId"] = json!(f);
        }
        if let Some(w) = workspace {
            a["workspaceId"] = json!(w);
        }
        let r = self
            .write(
                WriteMeta::new("driveMove").to(a.clone()),
                "doc",
                "move_document",
                Ok(a),
            )
            .await;
        if !proceed(&r) {
            return r;
        }
        let v = async {
            require_write(r.data.as_ref().unwrap_or(&Value::Null), OP)?;
            let f = self
                .drive_get("doc", "get_document_info", json!({ "nodeId": node }))
                .await?;
            let id = first_string(&f, &["nodeId", "fileId", "dentryUuid", "id"]);
            if id.is_empty() {
                return Err(rerr(
                    OP,
                    "readback_missing_id",
                    "移动后读回缺少节点 ID；无法证明读回的是已移动节点",
                )
                .into());
            }
            if id != node {
                return Err(rerr(
                    OP,
                    "readback_id_mismatch",
                    format!("移动后读回节点 {id:?} 与请求节点 {node:?} 不一致"),
                )
                .into());
            }
            if let Some(want) = folder {
                let got = first_string(&f, &["folderId", "targetFolderId", "parentId"]);
                if got.is_empty() {
                    return Err(rerr(
                        OP,
                        "readback_missing_folder",
                        "移动后读回缺少目标文件夹 ID；无法证明移动已到达请求位置",
                    )
                    .into());
                }
                if got != want {
                    return Err(rerr(
                        OP,
                        "readback_folder_mismatch",
                        format!("移动后读回文件夹 {got:?} 与请求 {want:?} 不一致"),
                    )
                    .into());
                }
            }
            if let Some(want) = workspace {
                let got = first_string(&f, &["workspaceId", "spaceId"]);
                if got.is_empty() {
                    return Err(rerr(
                        OP,
                        "readback_missing_workspace",
                        "移动后读回缺少目标知识库 ID；无法证明移动已到达请求位置",
                    )
                    .into());
                }
                if got != want {
                    return Err(rerr(
                        OP,
                        "readback_workspace_mismatch",
                        format!("移动后读回知识库 {got:?} 与请求 {want:?} 不一致"),
                    )
                    .into());
                }
            }
            Ok::<Value, Fail>(json!({ "success": true, "nodeId": node, "file": f }))
        }
        .await;
        settle(r, v)
    }

    /// 最近访问 / 编辑的文档（dws `drive +recent` → `doc/get_recent_list`）。只读，严格分页。
    pub async fn drive_recent_strict(&self, o: DriveRecentStrictOptions) -> ApiResult {
        let r = async {
            let (mp, mi) = validate_auto_page(o.page_all, o.max_pages, o.max_items)?;
            let mut base = Map::new();
            if let Some(t) = o.operate_type {
                base.insert("operateTypes".into(), json!([t]));
            }
            if let Some(c) = o.creator_type {
                base.insert("creatorType".into(), json!(c));
            }
            collect_pages(
                self.caller(),
                base,
                PageOpts {
                    page_all: o.page_all,
                    page_size: o.limit.unwrap_or(20),
                    max_pages: mp,
                    max_items: mi,
                    cursor: o.cursor.clone().unwrap_or_default(),
                    server: "doc",
                    tool: "get_recent_list",
                    output_key: "items",
                    size_param: "maxResults",
                    cursor_param: "nextToken",
                    keys: &["recentItems"],
                    aliases: &[
                        ("name", &["name"]),
                        ("nodeType", &["nodeType"]),
                        ("contentType", &["contentType"]),
                        ("accessTime", &["accessTime"]),
                        ("docUrl", &["docUrl"]),
                        ("nodeId", &["nodeId"]),
                    ],
                },
            )
            .await
        }
        .await;
        finish("doc/get_recent_list", r)
    }

    /// 聚合检查节点元数据及可选统计 / 公开状态 / 封面（dws `drive +inspect`）。只读。
    /// 可选读取失败时 `ok=false`，`data` 为 `{status: partial_success, data, steps, failures}`。
    pub async fn drive_inspect(&self, o: DriveInspectOptions) -> ApiResult {
        let mut a = json!({ "fileId": o.node });
        if let Some(s) = o.space_id.as_deref().filter(|s| !s.is_empty()) {
            a["spaceId"] = json!(s);
        }
        let info = match self.drive_get("drive", "get_file_info", a).await {
            Ok(i) => i,
            Err(f) => return finish("drive/get_file_info", Err(f)),
        };
        let mut result = Map::new();
        result.insert("file".into(), Value::Object(info));
        let mut steps = vec![json!({ "tool": "get_file_info", "status": "success" })];
        let mut failures = Vec::new();
        for (on, key, tool, args) in [
            (
                o.include_stats,
                "stats",
                "get_node_stats",
                json!({ "nodeId": o.node }),
            ),
            (
                o.include_publish,
                "publish",
                "get_file_publish_status",
                json!({ "fileId": o.node }),
            ),
            (
                o.include_cover,
                "cover",
                "get_cover",
                json!({ "nodeId": o.node }),
            ),
        ] {
            if !on {
                continue;
            }
            let op = format!("drive/{tool}");
            let v = match self.caller().call("drive", tool, args).await {
                Ok(d) => {
                    if tool == "get_node_stats" {
                        require_stats(&d, &op)
                    } else {
                        require_object(&d, &op)
                    }
                }
                Err(e) => Err(e),
            };
            match v {
                Ok(m) => {
                    result.insert(key.into(), Value::Object(m));
                    steps.push(json!({ "tool": tool, "status": "success" }));
                }
                Err(e) => {
                    steps.push(json!({ "tool": tool, "status": "failed" }));
                    failures.push(json!({ "tool": tool, "error": e.message }));
                }
            }
        }
        if !failures.is_empty() {
            return finish(
                "drive.inspect",
                Err(Fail::with(
                    DtError::api("Drive 聚合检查只完成了部分读取")
                        .with_code("drive_inspect_partial"),
                    json!({ "status": "partial_success", "complete": false, "data": result, "steps": steps, "failures": failures }),
                )),
            );
        }
        finish(
            "drive.inspect",
            Ok(json!({ "status": "success", "complete": true, "data": result, "steps": steps })),
        )
    }

    /// 从工作目录上传普通文件到钉盘或文档空间并读回验证（dws `drive +upload`）。
    /// 钉盘：`get_upload_info` → PUT → `commit_upload` → `get_file_info`；
    /// 文档空间（`workspace`）：`doc/get_file_upload_info` → PUT → `doc/commit_uploaded_file` → `doc/get_document_info`。
    /// 读回校验 ID / 名称 / workspace / 大小；dry_run 时只返回计划，不访问网络。
    pub async fn drive_upload_verified(&self, o: DriveUploadStrictOptions) -> ApiResult {
        let ws = some(&o.workspace);
        let space = some(&o.space_id).unwrap_or_default();
        let folder = some(&o.folder).unwrap_or_default();
        let node = some(&o.node).unwrap_or_default();
        let mime = some(&o.mime_type).unwrap_or_default();
        let op = if ws.is_some() {
            "doc/commit_uploaded_file"
        } else {
            "drive/commit_upload"
        };
        let pre = (|| {
            if !folder.is_empty() && !node.is_empty() {
                return Err(verr("--folder 与 --node 互斥"));
            }
            if ws.is_some() && !space.is_empty() {
                return Err(verr("--space-id 与 --workspace 互斥"));
            }
            if ws.is_some() && !mime.is_empty() {
                return Err(verr("--workspace 与 --mime-type 互斥"));
            }
            let f = transfer::upload_input(&self.options().cwd, &o.file, false)?;
            let mut name = some(&o.file_name).unwrap_or_else(|| f.name.clone());
            if ws.is_some() && std::path::Path::new(&name).extension().is_none() {
                if let Some(e) = f.path.extension() {
                    name = format!("{name}.{}", e.to_string_lossy());
                }
            }
            Ok((f, name))
        })();
        let (f, name) = match pre {
            Ok(x) => x,
            Err(e) => return finish(op, Err(e.into())),
        };
        if self.options().dry_run {
            let mut p = json!({ "dry_run": true, "executed": false,
                "operation": if ws.is_some() { "doc.upload_file" } else { "drive.upload" },
                "file": o.file, "fileName": name, "sizeBytes": f.size });
            for (k, v) in [
                ("spaceId", space.as_str()),
                ("workspaceId", ws.as_deref().unwrap_or_default()),
                ("folderId", folder.as_str()),
                ("nodeId", node.as_str()),
                ("mimeType", mime.as_str()),
            ] {
                if !v.is_empty() {
                    p[k] = json!(v);
                }
            }
            return ApiResult {
                ok: true,
                dry_run: true,
                data: Some(p),
                tool: Some(op.into()),
                ..Default::default()
            };
        }
        let commit = match &ws {
            Some(w) => {
                transfer::doc_upload_put(self.caller(), &f, &name, w, &folder, &node, false).await
            }
            None => {
                transfer::drive_upload_put(
                    self.caller(),
                    &DriveUpload {
                        file: &f,
                        name: &name,
                        space_id: &space,
                        parent_id: &folder,
                        overwrite_file: &node,
                        mime_type: &mime,
                    },
                )
                .await
            }
        };
        let commit = match commit {
            Ok(c) => Value::Object(c),
            Err(e) => return finish(op, Err(e.into())),
        };
        let (cp, ct) = op.split_once('/').unwrap();
        let r = self
            .write(
                WriteMeta::new("driveUpload").to(json!({ "file": o.file, "name": name })),
                cp,
                ct,
                Ok(commit),
            )
            .await;
        if !proceed(&r) {
            return r;
        }
        let v = async {
            let raw = r.data.clone().unwrap_or(Value::Null);
            let committed = transfer::commit_data(ct, &raw)?;
            let committed = if ws.is_some() {
                require_response(&committed, op)?
            } else {
                require_write(&committed, op)?
            };
            let id = if node.is_empty() {
                nested_string(&committed, &["fileId", "dentryUuid", "nodeId", "id"])
            } else {
                node.clone()
            };
            if id.is_empty() {
                return Err(rerr(
                    op,
                    "missing_created_id",
                    "上传提交没有返回文件 ID；远端效果未知",
                )
                .into());
            }
            let verified = match &ws {
                Some(_) => {
                    self.drive_get("doc", "get_document_info", json!({ "nodeId": id }))
                        .await?
                }
                None => {
                    self.drive_get("drive", "get_file_info", json!({ "fileId": id }))
                        .await?
                }
            };
            let rid = first_string(&verified, &["fileId", "dentryUuid", "nodeId", "id"]);
            if rid.is_empty() {
                return Err(rerr(
                    op,
                    "readback_missing_id",
                    "上传后读回缺少文件 ID；无法证明读回的是已提交文件",
                )
                .into());
            }
            if rid != id {
                return Err(rerr(
                    op,
                    "readback_id_mismatch",
                    format!("上传后读回文件 ID {rid:?} 与提交 ID {id:?} 不一致"),
                )
                .into());
            }
            if let Some(w) = &ws {
                let rw = first_string(&verified, &["workspaceId", "spaceId"]);
                if rw.is_empty() {
                    return Err(rerr(
                        op,
                        "readback_missing_workspace",
                        "上传后读回缺少 workspaceId；无法证明文件进入了请求的知识库或文档空间",
                    )
                    .into());
                }
                if rw != *w {
                    return Err(rerr(
                        op,
                        "readback_workspace_mismatch",
                        format!("上传后读回 workspaceId {rw:?} 与请求 {w:?} 不一致"),
                    )
                    .into());
                }
            }
            let remote_name = first_string(&verified, &["name", "fileName"]);
            if !readback_name_matches(&verified, &name) {
                let mut res = verified;
                res.insert("resourceType".into(), json!("file"));
                res.insert("nodeId".into(), json!(id));
                res.insert("requestedName".into(), json!(name));
                res.insert("observedName".into(), json!(remote_name));
                res.insert("sizeBytes".into(), json!(f.size));
                res.insert("ownership".into(), json!("owned"));
                return Err(committed_mismatch(
                    "readback_mismatch",
                    format!("上传后读回名称 {remote_name:?} 与请求 {name:?} 不一致"),
                    &id,
                    &name,
                    &remote_name,
                    Value::Object(res),
                ));
            }
            match first_int64(&verified, &["fileSize", "size", "byteSize", "length"]) {
                None if ws.is_none() => {
                    return Err(rerr(
                        op,
                        "readback_missing_size",
                        "上传后读回缺少有效文件大小；无法证明远端文件完整",
                    )
                    .into())
                }
                Some(s) if s != f.size as i64 => {
                    return Err(rerr(
                        op,
                        "readback_size_mismatch",
                        format!("上传后读回大小 {s} 与本地文件大小 {} 不一致", f.size),
                    )
                    .into())
                }
                _ => {}
            }
            let mut out =
                json!({ "success": true, "nodeId": id, "sizeBytes": f.size, "file": verified });
            if !space.is_empty() {
                out["spaceId"] = json!(space);
            }
            if let Some(w) = &ws {
                out["workspaceId"] = json!(w);
            }
            Ok::<Value, Fail>(out)
        }
        .await;
        settle(r, v)
    }

    /// 创建钉盘文件夹并读回验证名称（dws `drive +create-folder` → `drive/create_folder`）。
    pub async fn drive_create_folder(
        &self,
        name: &str,
        space_id: Option<&str>,
        folder: Option<&str>,
    ) -> ApiResult {
        const OP: &str = "drive/create_folder";
        let mut a = json!({ "name": name });
        if let Some(s) = space_id.filter(|s| !s.is_empty()) {
            a["spaceId"] = json!(s);
        }
        if let Some(f) = folder.filter(|s| !s.is_empty()) {
            a["parentId"] = json!(f);
        }
        let r = self
            .write(
                WriteMeta::new("driveCreateFolder").to(a.clone()),
                "drive",
                "create_folder",
                Ok(a),
            )
            .await;
        if !proceed(&r) {
            return r;
        }
        let v = async {
            let w = require_write(r.data.as_ref().unwrap_or(&Value::Null), OP)?;
            let id = nested_string(&w, &["fileId", "dentryUuid", "nodeId", "id"]);
            if id.is_empty() {
                return Err(rerr(OP, "missing_created_id", "创建响应没有文件夹 fileId；远端效果未知").into());
            }
            let ver = self
                .drive_get("drive", "get_file_info", json!({ "fileId": id }))
                .await?;
            let got = first_string(&ver, &["name", "fileName"]);
            if got != name {
                return Err(committed_mismatch(
                    "readback_mismatch",
                    format!("创建后读回名称 {got:?} 与请求 {name:?} 不一致"),
                    &id,
                    name,
                    &got,
                    json!({ "resourceType": "folder", "nodeId": id, "requestedName": name, "observedName": got, "ownership": "owned", "readback": ver }),
                ));
            }
            Ok::<Value, Fail>(json!({ "success": true, "nodeId": id, "folder": ver }))
        }
        .await;
        settle(r, v)
    }

    /// 为已有节点创建快捷方式并验证新节点（dws `drive +create-shortcut` → `drive/create_shortcut`）。
    pub async fn drive_create_shortcut(
        &self,
        node: &str,
        folder: Option<&str>,
        workspace: Option<&str>,
    ) -> ApiResult {
        const OP: &str = "drive/create_shortcut";
        let mut a = json!({ "nodeId": node });
        if let Some(f) = folder.filter(|s| !s.is_empty()) {
            a["targetFolderId"] = json!(f);
        }
        if let Some(w) = workspace.filter(|s| !s.is_empty()) {
            a["workspaceId"] = json!(w);
        }
        let r = self
            .write(
                WriteMeta::new("driveCreateShortcut").to(a.clone()),
                "drive",
                "create_shortcut",
                Ok(a),
            )
            .await;
        if !proceed(&r) {
            return r;
        }
        let v = async {
            let w = require_write(r.data.as_ref().unwrap_or(&Value::Null), OP)?;
            let id = nested_string(&w, &["fileId", "dentryUuid", "nodeId", "id"]);
            if id.is_empty() {
                return Err(rerr(OP, "missing_created_id", "创建快捷方式未返回新节点 ID").into());
            }
            let ver = self
                .drive_get("drive", "get_file_info", json!({ "fileId": id }))
                .await?;
            Ok::<Value, Fail>(json!({ "success": true, "nodeId": id, "shortcut": ver }))
        }
        .await;
        settle(r, v)
    }

    /// 重命名文件 / 文件夹并读回验证（dws `drive +rename` → `doc/rename_document`）。
    /// 预读 `drive/get_file_info`，与当前扩展名相同的后缀只去掉一层；在线文档用 `doc/get_document_info` 读回。
    pub async fn drive_rename_verified(&self, node: &str, name: &str) -> ApiResult {
        const OP: &str = "doc/rename_document";
        let pre = match self
            .drive_get("drive", "get_file_info", json!({ "fileId": node }))
            .await
        {
            Ok(p) => p,
            Err(f) => return finish("drive/get_file_info", Err(f)),
        };
        let (req, expected) = normalized_rename(name, &pre);
        let a = json!({ "nodeId": node, "newName": req });
        let r = self
            .write(
                WriteMeta::new("driveRename").to(json!({ "nodeId": node })),
                "doc",
                "rename_document",
                Ok(a),
            )
            .await;
        if !proceed(&r) {
            return r;
        }
        let v = async {
            require_write(r.data.as_ref().unwrap_or(&Value::Null), OP)?;
            let online = is_online(&pre);
            let mut ver = if online {
                self.drive_get("doc", "get_document_info", json!({ "nodeId": node }))
                    .await?
            } else {
                self.drive_get("drive", "get_file_info", json!({ "fileId": node }))
                    .await?
            };
            let got = first_string(&ver, &["name", "fileName", "title", "documentName"]);
            if got.is_empty() || !expected.contains(&got) {
                let mismatch = || {
                    rerr(
                        OP,
                        "readback_mismatch",
                        format!("重命名读回名称 {got:?} 与请求 {name:?} 不一致"),
                    )
                };
                if online || is_folder(&pre) || is_folder(&ver) {
                    return Err(mismatch().into());
                }
                let doc = self
                    .caller()
                    .call("doc", "get_document_info", json!({ "nodeId": node }))
                    .await?;
                ver = verify_renamed(&doc, node, &expected).map_err(|e| {
                    rerr(
                        OP,
                        "readback_mismatch",
                        format!(
                            "Drive 存储名 {got:?} 与请求 {name:?} 不一致，Doc 补读核验失败：{}",
                            e.message
                        ),
                    )
                })?;
            }
            Ok::<Value, Fail>(json!({ "success": true, "nodeId": node, "file": ver }))
        }
        .await;
        settle(r, v)
    }

    /// 将已确认节点移入回收站（dws `drive +delete` → `doc/delete_document`，需 `success=true`）。
    pub async fn drive_delete_verified(&self, node: &str) -> ApiResult {
        const OP: &str = "doc/delete_document";
        let a = json!({ "nodeId": node });
        let r = self
            .write(
                WriteMeta::new("driveDelete").to(a.clone()),
                "doc",
                "delete_document",
                Ok(a),
            )
            .await;
        if !proceed(&r) {
            return r;
        }
        let v = require_write(r.data.as_ref().unwrap_or(&Value::Null), OP)
            .map(|w| json!({ "success": true, "nodeId": node, "result": w }))
            .map_err(Fail::from);
        settle(r, v)
    }

    /// 节点访问和协作统计（dws `drive +stats` → `drive/get_node_stats`）。只读。
    pub async fn drive_stats_strict(&self, node: &str) -> ApiResult {
        let r = self
            .drive_get("drive", "get_node_stats", json!({ "nodeId": node }))
            .await
            .map(Value::Object);
        finish("drive/get_node_stats", r)
    }

    /// 节点封面或缩略图地址（dws `drive +cover` → `drive/get_cover`）。只读。
    pub async fn drive_cover_strict(&self, node: &str) -> ApiResult {
        let r = self
            .drive_get("drive", "get_cover", json!({ "nodeId": node }))
            .await
            .map(Value::Object);
        finish("drive/get_cover", r)
    }

    /// 回收站列表（dws `drive +recycle-list` → `drive/list_recycle_items`）。只读，`limit` 默认 20。
    pub async fn drive_recycle_list_strict(
        &self,
        space_id: Option<&str>,
        limit: Option<i64>,
        cursor: Option<&str>,
    ) -> ApiResult {
        const OP: &str = "drive/list_recycle_items";
        let r = async {
            let mut a = json!({ "maxResults": limit.unwrap_or(20) });
            if let Some(s) = space_id.filter(|s| !s.is_empty()) {
                a["spaceId"] = json!(s);
            }
            if let Some(c) = cursor.filter(|s| !s.is_empty()) {
                a["nextCursor"] = json!(c);
            }
            let d = self.caller().call("drive", "list_recycle_items", a).await?;
            let (items, page) = require_collection(&d, OP, &["recycleItems"])?;
            let rows = project_rows(
                &items,
                &[
                    ("recycleItemId", &["recycleItemId", "id"]),
                    (
                        "originalName",
                        &["originalName", "name", "fileName", "title"],
                    ),
                    ("originalPath", &["originalPath", "path"]),
                    ("type", &["type", "fileType", "nodeType", "contentType"]),
                    (
                        "deleteTime",
                        &["operatorTime", "deleteTime", "deletedTime", "recycleTime"],
                    ),
                    ("fileSize", &["fileSize", "size"]),
                ],
            );
            let mut out = Map::new();
            out.insert("count".into(), json!(rows.len()));
            out.insert("items".into(), Value::Array(rows));
            add_pagination(&mut out, &page);
            Ok::<Value, Fail>(Value::Object(out))
        }
        .await;
        finish(OP, r)
    }

    /// 恢复回收项并读回（dws `drive +recycle-restore` → `drive/restore_recycle_item`）。
    /// 先在回收站（最多 20 页）确认回收项存在；响应没有节点 ID 时按原路径 / 原名称搜索恢复后的节点。
    pub async fn drive_recycle_restore_verified(&self, id: &str) -> ApiResult {
        const OP: &str = "drive/restore_recycle_item";
        let item = match self.find_recycle_item(id).await {
            Ok(i) => i,
            Err(f) => return finish("drive/list_recycle_items", Err(f)),
        };
        let a = json!({ "recycleItemId": id });
        let r = self
            .write(
                WriteMeta::new("driveRecycleRestore").to(a.clone()),
                "drive",
                "restore_recycle_item",
                Ok(a),
            )
            .await;
        if !proceed(&r) {
            return r;
        }
        let v = async {
            let w = require_write(r.data.as_ref().unwrap_or(&Value::Null), OP)?;
            let mut node = nested_string(&w, &["fileId", "nodeId", "dentryUuid", "id"]);
            if node.is_empty() {
                node = self.find_restored(&item).await?;
            }
            let ver = self
                .drive_get("drive", "get_file_info", json!({ "fileId": node }))
                .await?;
            Ok::<Value, Fail>(json!({ "success": true, "nodeId": node, "file": ver }))
        }
        .await;
        settle(r, v)
    }

    async fn find_recycle_item(&self, id: &str) -> FResult<Obj> {
        const OP: &str = "drive/list_recycle_items";
        let mut a = json!({ "maxResults": 50 });
        for _ in 0..20 {
            let d = self
                .caller()
                .call("drive", "list_recycle_items", a.clone())
                .await?;
            let (items, page) = require_collection(&d, OP, &["recycleItems"])?;
            for it in &items {
                let m = obj(it);
                if nested_string(&m, &["recycleItemId", "id"]) == id {
                    return Ok(m);
                }
            }
            let next = nested_string(&page, &["nextCursor", "nextToken", "nextPageToken"]);
            if next.is_empty() || bool_field(&page, &["hasMore"]) == Some(false) {
                break;
            }
            a["nextCursor"] = json!(next);
        }
        Err(rerr(
            OP,
            "recycle_item_not_found",
            "回收站中没有找到指定 recycleItemId；未执行恢复",
        )
        .into())
    }

    async fn search_names(&self, keyword: &str) -> FResult<Vec<Obj>> {
        let d = self
            .caller()
            .call(
                "drive",
                "search_files",
                json!({ "keyword": keyword, "pageSize": 30 }),
            )
            .await?;
        let (items, _) = require_collection(&d, "drive/search_files", LIST_KEYS)?;
        Ok(items.iter().map(obj).collect())
    }

    /// dws `findRestoredDriveNode`：最多 4 次（间隔 750ms）按原路径 / 原名称找唯一节点。
    async fn find_restored(&self, item: &Obj) -> FResult<String> {
        const OP: &str = "drive/restore_recycle_item";
        let name = nested_string(item, &["originalName", "name", "fileName", "title"]);
        if name.is_empty() {
            return Err(rerr(
                OP,
                "missing_restored_identity",
                "恢复响应没有节点 ID，且恢复前回收项没有名称，无法安全读回终态",
            )
            .into());
        }
        let ext = std::path::Path::new(&name)
            .extension()
            .map(|e| e.to_string_lossy().to_string())
            .unwrap_or_default();
        let search = if ext.is_empty() {
            name.clone()
        } else {
            name[..name.len() - ext.len() - 1].to_string()
        };
        let path = nested_string(item, &["originalPath", "path"]);
        for attempt in 0..4 {
            if attempt > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(750)).await;
            }
            if !path.is_empty() {
                if let Some(id) = self.find_at_original_path(&path, &name).await? {
                    return Ok(id);
                }
            }
            let mut cands = Vec::new();
            for e in self.search_names(&search).await? {
                let en = nested_string(&e, &["name", "fileName", "dentryName", "title"]);
                let ee = nested_string(&e, &["extension", "fileExtension", "ext"]);
                let ee = ee.trim_start_matches('.');
                let mut full = en.clone();
                if !ee.is_empty() && std::path::Path::new(&en).extension().is_none() {
                    full = format!("{en}.{ee}");
                }
                if en != name && full != name && en != search {
                    continue;
                }
                if !path.is_empty() {
                    let p = nested_string(&e, &["path", "originalPath"]);
                    if !p.is_empty() && p != path {
                        continue;
                    }
                }
                let id = nested_string(&e, &["fileId", "dentryUuid", "nodeId", "id"]);
                if !id.is_empty() {
                    cands.push(id);
                }
            }
            match cands.len() {
                1 => return Ok(cands.remove(0)),
                0 => {}
                _ => {
                    return Err(rerr(OP, "restored_node_ambiguous", "服务端已接受恢复，但按原名称找到多个节点，无法唯一确认恢复终态；请用 +list 核对").into())
                }
            }
        }
        Err(Fail::with(
            rerr(OP, "restored_node_not_found", "服务端已接受恢复，但没有返回节点 ID，且在有界等待后仍按原名称搜索不到恢复后的节点；远端效果未知，请先用 +list 确认"),
            json!({ "resource": { "resourceType": "recycle_item", "recycleItemId": nested_string(item, &["recycleItemId", "id"]),
                "originalName": name, "originalPath": path, "accepted": true, "readbackComplete": false, "ownership": "known_target" } }),
        ))
    }

    async fn find_at_original_path(&self, path: &str, name: &str) -> FResult<Option<String>> {
        let p = path.replace('\\', "/");
        let parent = p.rsplit_once('/').map(|x| x.0).unwrap_or("");
        let parent_name = parent.rsplit('/').next().unwrap_or("");
        if parent_name.is_empty() || parent_name == "." {
            return Ok(None);
        }
        let ids: Vec<String> = self
            .search_names(parent_name)
            .await?
            .iter()
            .filter(|e| {
                nested_string(e, &["name", "fileName", "dentryName", "title"]) == parent_name
            })
            .map(|e| nested_string(e, &["fileId", "dentryUuid", "nodeId", "id"]))
            .filter(|s| !s.is_empty())
            .collect();
        if ids.len() != 1 {
            return Ok(None);
        }
        let d = self
            .caller()
            .call(
                "drive",
                "list_files",
                json!({ "parentId": ids[0], "maxResults": 50 }),
            )
            .await?;
        let (items, _) = require_collection(&d, "drive/list_files", LIST_KEYS)?;
        let mut found = String::new();
        for it in items.iter().map(obj) {
            if nested_string(&it, &["name", "fileName", "dentryName", "title"]) != name {
                continue;
            }
            if !found.is_empty() {
                return Err(rerr(
                    "drive/list_files",
                    "restored_node_ambiguous",
                    "恢复后的原目录中存在多个同名节点，无法唯一确认终态",
                )
                .into());
            }
            found = nested_string(&it, &["fileId", "dentryUuid", "nodeId", "id"]);
        }
        Ok(Some(found).filter(|s| !s.is_empty()))
    }

    /// 收藏列表（dws `drive +star-list` → `drive/get_star_list`）。只读，`limit` 默认 20。
    pub async fn drive_star_list_strict(
        &self,
        limit: Option<i64>,
        cursor: Option<&str>,
        content_types: &[String],
    ) -> ApiResult {
        const OP: &str = "drive/get_star_list";
        let r = async {
            let mut a = json!({ "limit": limit.unwrap_or(20) });
            if let Some(c) = cursor.filter(|s| !s.is_empty()) {
                a["cursor"] = json!(c);
            }
            if !content_types.is_empty() {
                a["contentTypes"] = json!(content_types);
            }
            let d = self.caller().call("drive", "get_star_list", a).await?;
            let (items, page) = require_collection(&d, OP, &["starList"])?;
            let rows = project_rows(
                &items,
                &[
                    ("nodeId", &["nodeId", "fileId", "dentryUuid", "id"]),
                    ("name", &["name", "fileName", "title"]),
                    ("type", &["type", "contentType", "nodeType"]),
                    ("createTime", &["createTime", "starTime"]),
                ],
            );
            let mut out = Map::new();
            out.insert("count".into(), json!(rows.len()));
            out.insert("items".into(), Value::Array(rows));
            add_pagination(&mut out, &page);
            Ok::<Value, Fail>(Value::Object(out))
        }
        .await;
        finish(OP, r)
    }

    async fn star_mutation(&self, label: &str, tool: &str, node: &str) -> ApiResult {
        let a = json!({ "nodeId": node });
        let r = self
            .write(WriteMeta::new(label).to(a.clone()), "drive", tool, Ok(a))
            .await;
        if !proceed(&r) {
            return r;
        }
        let v = require_write(
            r.data.as_ref().unwrap_or(&Value::Null),
            &format!("drive/{tool}"),
        )
        .map(|w| json!({ "success": true, "nodeId": node, "result": w }))
        .map_err(Fail::from);
        settle(r, v)
    }

    /// 收藏指定节点（dws `drive +star-add` → `drive/mark_star`，需 `success=true`）。
    pub async fn drive_star_add_verified(&self, node: &str) -> ApiResult {
        self.star_mutation("driveStarAdd", "mark_star", node).await
    }

    /// 取消收藏（dws `drive +star-remove` → `drive/unmark_star`，需 `success=true`）。
    pub async fn drive_star_remove_verified(&self, node: &str) -> ApiResult {
        self.star_mutation("driveStarRemove", "unmark_star", node)
            .await
    }

    /// 互联网公开状态（dws `drive +publish-get` → `drive/get_file_publish_status`）。只读。
    pub async fn drive_publish_get_strict(&self, node: &str) -> ApiResult {
        let r = self
            .drive_get(
                "drive",
                "get_file_publish_status",
                json!({ "fileId": node }),
            )
            .await
            .map(Value::Object);
        finish("drive/get_file_publish_status", r)
    }

    async fn publish_mutation(&self, node: &str, publish: Option<&str>) -> ApiResult {
        const OP: &str = "drive/set_file_publish";
        let published = publish.is_some();
        let mut a = json!({ "fileId": node, "published": published });
        if let Some(p) = publish {
            if !matches!(p, "READER" | "DOWNLOADER" | "EDITOR") {
                return ApiResult::invalid("permission 只能是 READER / DOWNLOADER / EDITOR");
            }
            a["publishPermission"] = json!(p);
        }
        let label = if published {
            "drivePublishSet"
        } else {
            "drivePublishUnset"
        };
        let r = self
            .write(
                WriteMeta::new(label).to(json!({ "fileId": node })),
                "drive",
                "set_file_publish",
                Ok(a),
            )
            .await;
        if !proceed(&r) {
            return r;
        }
        let v = async {
            require_write(r.data.as_ref().unwrap_or(&Value::Null), OP)?;
            let ver = self
                .drive_get(
                    "drive",
                    "get_file_publish_status",
                    json!({ "fileId": node }),
                )
                .await?;
            if bool_field(&ver, &["published", "isPublished", "publish"]) != Some(published) {
                return Err(rerr(OP, "readback_mismatch", "公开状态写入后读回不一致").into());
            }
            Ok::<Value, Fail>(json!({ "success": true, "nodeId": node, "publish": ver }))
        }
        .await;
        settle(r, v)
    }

    /// 开启文件互联网公开并读回（dws `drive +publish-set` → `drive/set_file_publish`）。
    /// `permission`：READER / DOWNLOADER（默认）/ EDITOR。
    pub async fn drive_publish_set_verified(
        &self,
        node: &str,
        permission: Option<&str>,
    ) -> ApiResult {
        self.publish_mutation(node, Some(permission.unwrap_or("DOWNLOADER")))
            .await
    }

    /// 关闭文件互联网公开并读回（dws `drive +publish-unset` → `drive/set_file_publish` published=false）。
    pub async fn drive_publish_unset_verified(&self, node: &str) -> ApiResult {
        self.publish_mutation(node, None).await
    }

    async fn version_page(&self, node: &str, limit: i64, cursor: &str) -> FResult<Value> {
        const OP: &str = "drive/list_file_versions";
        let mut a = json!({ "nodeId": node, "maxResults": limit });
        if !cursor.is_empty() {
            a["nextCursor"] = json!(cursor);
        }
        let d = self.caller().call("drive", "list_file_versions", a).await?;
        let (items, page) = require_collection(&d, OP, &["versions", "versionList", "items"])?;
        let versions = project_rows(
            &items,
            &[
                ("version", &["version", "versionNumber", "versionNum"]),
                ("createTime", &["createTime", "createdTime"]),
                ("creatorId", &["creatorId", "creatorUserId", "operatorId"]),
                ("fileSize", &["fileSize", "size"]),
                ("name", &["name", "fileName"]),
            ],
        );
        let mut out = Map::new();
        out.insert("count".into(), json!(versions.len()));
        out.insert("versions".into(), Value::Array(versions));
        add_pagination(&mut out, &page);
        Ok(Value::Object(out))
    }

    /// dws `findVersion`：最多 20 页（每页 50）找指定版本；分页证据不完整时报错。
    async fn find_version(&self, node: &str, target: i64) -> FResult<Value> {
        const OP: &str = "drive/list_file_versions";
        if target <= 0 {
            return Err(verr("--version 必须为正整数").into());
        }
        let pag = |reason: &str, page: usize, cursor: &str| -> Fail {
            rerr(
                OP,
                &format!("version_pagination_{reason}"),
                format!(
                    "版本预检无法证明分页已经完整，已停止操作（page={page}, cursor={cursor:?}）"
                ),
            )
            .into()
        };
        let not_found = || -> Fail {
            rerr(
                OP,
                "version_not_found",
                format!("完整版本历史中不存在版本 {target}"),
            )
            .into()
        };
        let mut cursor = String::new();
        let mut seen = std::collections::HashSet::new();
        for page_no in 1..=20usize {
            let page = self.version_page(node, 50, &cursor).await?;
            for v in page["versions"].as_array().into_iter().flatten() {
                if version_number(v) == Some(target) {
                    return Ok(v.clone());
                }
            }
            let pm = obj(&page);
            let next = nested_string(&pm, &["nextCursor", "nextToken", "nextPageToken"]);
            let hm = bool_field(&pm, &["hasMore"]);
            if hm == Some(false) {
                return Err(not_found());
            }
            if next.is_empty() {
                if hm == Some(true) {
                    return Err(pag("missing_next_cursor", page_no, &cursor));
                }
                return Err(not_found());
            }
            if !seen.insert(next.clone()) {
                return Err(pag("stalled_cursor", page_no, &next));
            }
            cursor = next;
        }
        Err(pag("max_pages", 20, &cursor))
    }

    /// 文件历史版本（dws `drive +version-history` → `drive/list_file_versions`）。只读，`limit` 默认 20。
    pub async fn drive_version_history(
        &self,
        node: &str,
        limit: Option<i64>,
        cursor: Option<&str>,
    ) -> ApiResult {
        let r = self
            .version_page(node, limit.unwrap_or(20), cursor.unwrap_or_default())
            .await;
        finish("drive/list_file_versions", r)
    }

    /// 查找指定历史版本（dws `drive +version-get`，翻完整版本历史）。只读。
    pub async fn drive_version_get(&self, node: &str, version: i64) -> ApiResult {
        let r = self
            .find_version(node, version)
            .await
            .map(|v| json!({ "nodeId": node, "version": v }));
        finish("drive/list_file_versions", r)
    }

    /// 下载历史版本到工作目录（dws `drive +version-download`：先确认版本存在 → `drive/download_file_version`）。
    /// 目标已存在时拒绝。
    pub async fn drive_version_download(
        &self,
        node: &str,
        version: i64,
        output: &str,
    ) -> ApiResult {
        const OP: &str = "drive/download_file_version";
        let r = async {
            let output = required(output, "output")?;
            self.find_version(node, version).await?;
            let art = transfer::download_to(
                self.caller(),
                "drive",
                "download_file_version",
                &json!({ "nodeId": node, "version": version }),
                &self.options().cwd,
                &output,
                false,
            )
            .await?;
            if art.bytes == 0 {
                return Err(
                    rerr(OP, "empty_download_artifact", "历史版本下载产物为 0 字节").into(),
                );
            }
            Ok::<Value, Fail>(json!({ "success": true, "nodeId": node, "version": version,
                "savedPath": art.rel, "sizeBytes": art.bytes }))
        }
        .await;
        finish(OP, r)
    }

    /// 回滚到历史版本并读回（dws `drive +version-revert`：先确认版本存在 → `drive/revert_file_version`）。
    pub async fn drive_version_revert(&self, node: &str, version: i64) -> ApiResult {
        const OP: &str = "drive/revert_file_version";
        if let Err(f) = self.find_version(node, version).await {
            return finish("drive/list_file_versions", Err(f));
        }
        let a = json!({ "nodeId": node, "version": version });
        let r = self
            .write(
                WriteMeta::new("driveVersionRevert").to(a.clone()),
                "drive",
                "revert_file_version",
                Ok(a),
            )
            .await;
        if !proceed(&r) {
            return r;
        }
        let v = async {
            require_write(r.data.as_ref().unwrap_or(&Value::Null), OP)?;
            let ver = self
                .drive_get("drive", "get_file_info", json!({ "fileId": node }))
                .await?;
            Ok::<Value, Fail>(
                json!({ "success": true, "nodeId": node, "revertedTo": version, "file": ver }),
            )
        }
        .await;
        settle(r, v)
    }

    /// 按文件名关键词找钉盘文件（dws `drive +find-file` → `drive/search_files` searchTarget=file），
    /// 投影为 `{files: [{name, type, dentryId, fileSize}]}`。只读。
    pub async fn drive_find_file(&self, query: &str) -> ApiResult {
        const OP: &str = "drive/search_files";
        let r = async {
            let d = self
                .caller()
                .call(
                    "drive",
                    "search_files",
                    json!({ "keyword": query.trim(), "searchTarget": "file" }),
                )
                .await?;
            let mut c = obj(&d);
            for w in ["result", "data"] {
                if let Some(Value::Object(inner)) = c.get(w) {
                    c = inner.clone();
                }
            }
            let mut arr: Vec<Value> = Vec::new();
            let mut found = false;
            for k in [
                "items", "files", "nodes", "list", "dentries", "results", "records",
            ] {
                if let Some(Value::Array(a)) = c.get(k) {
                    arr = a.clone();
                    found = true;
                    break;
                }
            }
            if !found {
                if let Some(a) = c.values().find_map(Value::as_array) {
                    arr = a.clone();
                }
            }
            let s = |m: &Obj, keys: &[&str]| first_string(m, keys);
            let files: Vec<Value> = arr
                .iter()
                .filter_map(Value::as_object)
                .map(|m| {
                    let size = ["fileSize", "size"].iter().find_map(|k| match m.get(*k) {
                        Some(Value::Number(n)) => Some(json!(n.as_f64().unwrap_or(0.0) as i64)),
                        Some(Value::String(t)) if !t.trim().is_empty() => Some(json!(t)),
                        _ => None,
                    });
                    json!({ "name": s(m, &["name", "fileName", "title", "dentryName"]),
                        "type": s(m, &["type", "dentryType", "extension", "fileType"]),
                        "dentryId": s(m, &["dentryId", "dentryUuid", "fileId", "nodeId", "id"]),
                        "fileSize": size.unwrap_or(Value::Null) })
                })
                .collect();
            Ok::<Value, Fail>(json!({ "files": files }))
        }
        .await;
        finish(OP, r)
    }
}

/// dws `requireDriveStats`：至少有一个统计数值。
fn require_stats(d: &Value, op: &str) -> crate::dingtalk::DtResult<Obj> {
    let m = require_object(d, op)?;
    if has_stat(&m) {
        Ok(m)
    } else {
        Err(rerr(
            op,
            "missing_stats_measures",
            "统计响应没有任何可验证的统计数值",
        ))
    }
}

fn has_stat(m: &Obj) -> bool {
    const KEYS: &[&str] = &[
        "views",
        "viewCount",
        "visitCount",
        "visitorCount",
        "viewerCount",
        "readCount",
        "readerCount",
        "readUserCount",
        "uniqueViewCount",
        "editCount",
        "editorCount",
        "commentCount",
        "likeCount",
        "previewCount",
        "downloadCount",
    ];
    if first_int64(m, KEYS).is_some() {
        return true;
    }
    ["stats", "statistics", "result", "data"]
        .iter()
        .any(|w| m.get(*w).and_then(Value::as_object).is_some_and(has_stat))
}

/// dws `verifyRenamedDriveNode`。
fn verify_renamed(data: &Value, node: &str, expected: &[String]) -> crate::dingtalk::DtResult<Obj> {
    let doc = require_object(data, "doc/get_document_info")?;
    let id = ["nodeId", "id", "fileId", "dentryUuid"]
        .iter()
        .find_map(|k| {
            doc.get(*k)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default();
    if id.is_empty() || id != node {
        return Err(verr(format!("节点 ID {id:?} 与请求 {node:?} 不一致")));
    }
    let name = first_string(
        &doc,
        &["name", "title", "nodeName", "fileName", "documentName"],
    );
    let ext = first_string(&doc, &["extension", "fileExtension", "ext"])
        .to_lowercase()
        .trim_start_matches('.')
        .to_string();
    if !name.is_empty()
        && (expected.contains(&name)
            || (!ext.is_empty() && expected.contains(&format!("{name}.{ext}"))))
    {
        return Ok(doc);
    }
    Err(verr(format!(
        "展示名 {name:?}（扩展名 {ext:?}）与请求不一致"
    )))
}
