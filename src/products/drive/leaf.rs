//! dws `drive <子命令>`（`internal/helpers/drive.go`、`drive_depth.go`、`drive_latest.go`、
//! `drive_list_filter.go`、`drive_export.go`、`drive_task.go`）：基本透传 MCP 结果，保留 dws 的参数校验与路由。

use std::collections::HashSet;

use serde_json::{json, Map, Value};

use super::common::*;
use super::transfer::{self, DriveUpload};
use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::files;
use crate::dingtalk::{DtError, DtResult};
use crate::products::oa::common::parse_flex_millis;

/// `drive list`
#[derive(Debug, Clone, Default)]
pub struct DriveListOptions {
    /// 每页数量（默认 20，最大 50；超出按 50）
    pub limit: Option<i64>,
    /// 钉盘空间 ID（纯数字），不传则「我的文件」
    pub space_id: Option<String>,
    /// 文档空间 / 知识库 ID，传入则路由到 `doc/list_nodes`
    pub workspace: Option<String>,
    /// 父节点 ID（钉盘 dentryUuid 或知识库 folder nodeId）
    pub folder: Option<String>,
    /// 分页游标
    pub cursor: Option<String>,
    /// 排序字段：createTime | modifyTime | name（仅钉盘）
    pub order_by: Option<String>,
    /// 排序方向：asc | desc（仅钉盘）
    pub order: Option<String>,
    /// 返回缩略图（仅钉盘）
    pub thumbnail: bool,
    /// 列出文件历史版本（需 `node`）
    pub versions: bool,
    /// 文件 ID（`versions` 模式必填）
    pub node: Option<String>,
    /// 名称通配过滤，如 `*日报*`（客户端过滤；无通配符时按包含）
    pub pattern: Option<String>,
    /// 递归层级 1-5（默认 1）；>1 时与 cursor / limit 互斥
    pub depth: Option<i64>,
    /// 按修改时间取最新 N 个文件（1-50）
    pub latest: Option<i64>,
    /// 节点类型过滤：file | folder（客户端全量扫描后筛）
    pub node_type: Option<String>,
    /// 修改时间起：24h / 7d / 2w、RFC3339、`YYYY-MM-DD[ HH:MM:SS]`（东八区）
    pub start: Option<String>,
    /// 修改时间止，语法同 `start`
    pub end: Option<String>,
}

/// `drive download` / `drive download-version`
#[derive(Debug, Clone, Default)]
pub struct DriveDownloadOptions {
    /// 文件 ID（dentryUuid，必填）
    pub node: String,
    pub space_id: Option<String>,
    /// 工作目录内的相对保存路径（文件或目录，默认 `.`）
    pub output: Option<String>,
    /// 目标已存在时覆盖
    pub overwrite: bool,
    /// 只返回签名下载地址与请求头，不落盘（与 output / overwrite 互斥）
    pub url_only: bool,
    /// 历史版本号（> 0 时走 `download_file_version`）
    pub version: Option<i64>,
}

/// `drive upload`
#[derive(Debug, Clone, Default)]
pub struct DriveUploadOptions {
    /// 工作目录内的本地文件路径（必填）
    pub file: String,
    /// 远端显示名称（默认本地文件名）
    pub file_name: Option<String>,
    pub space_id: Option<String>,
    /// MIME 类型（仅钉盘）
    pub mime_type: Option<String>,
    /// 父节点 ID（与 node 互斥）
    pub folder: Option<String>,
    /// 目标知识库 ID，传入时上传到文档空间（与 space_id 互斥）
    pub workspace: Option<String>,
    /// 覆盖目标文件 ID
    pub node: Option<String>,
    /// 文档空间上传后转为在线文档
    pub convert: bool,
}

/// `drive search`
#[derive(Debug, Clone, Default)]
pub struct DriveSearchOptions {
    /// 搜索关键词（必填）
    pub query: String,
    /// `all`（默认，聚合钉盘 + 文档空间）| `file` | `space`
    pub target: Option<String>,
    pub file_types: Vec<String>,
    pub extensions: Vec<String>,
    pub creator_uids: Vec<String>,
    /// 毫秒时间戳，> 0 才生效
    pub created_from: Option<i64>,
    pub created_to: Option<i64>,
    pub modified_from: Option<i64>,
    pub modified_to: Option<i64>,
    /// 每页数量（默认 10，最大 30）
    pub limit: Option<i64>,
    /// 分页游标（仅 file / space）
    pub cursor: Option<String>,
}

/// `drive recent`
#[derive(Debug, Clone, Default)]
pub struct DriveRecentOptions {
    /// 文档类型（RecentAccessType 枚举）
    pub file_types: Vec<i64>,
    /// 0=最近访问，1=最近编辑
    pub operate_type: Vec<i64>,
    /// 0=全部，1=我创建，2=他人创建
    pub creator_type: Option<i64>,
    /// 资源所属组织 ID
    pub org_ids: Vec<i64>,
    /// 每页数量（默认 20，最大 20）
    pub limit: Option<i64>,
    pub cursor: Option<String>,
}

/// `drive export`
#[derive(Debug, Clone, Default)]
pub struct DriveExportOptions {
    /// 文档 URL 或 dentryUuid（必填）
    pub node: String,
    /// docx / xlsx / markdown（md）/ pdf / pptx；不传按文档类型推断
    pub export_format: Option<String>,
    /// 工作目录内的保存路径（文件或已存在目录）；不传只返回 downloadUrl
    pub output: Option<String>,
    /// 提交后立即返回 taskId
    pub async_mode: bool,
    /// 轮询间隔（毫秒）；默认按 dws 2s / 5s / 10s / 15s 退避
    pub poll_interval_ms: Option<u64>,
}

/// `drive permission add` / `update` / `remove`
#[derive(Debug, Clone, Default)]
pub struct DrivePermissionOptions {
    /// 目标节点 ID 或 URL（必填）
    pub node: String,
    /// 旧格式：userId 逗号分隔
    pub users: Option<String>,
    /// 旧格式必填：MANAGER / EDITOR / DOWNLOADER / READER（remove 不用）
    pub role: Option<String>,
    /// 新格式：成员 JSON 数组（USER/DEPT/CONVERSATION/TAG），与 users 互斥
    pub members: Option<String>,
    /// 是否通知（仅新格式；remove 不用）
    pub notify: Option<bool>,
    /// 知识库 ID
    pub workspace: Option<String>,
}

/// `drive permission set-share-scope`
#[derive(Debug, Clone, Default)]
pub struct DriveShareScopeOptions {
    /// 目标节点 ID 或 URL（必填）
    pub node: String,
    /// PRIVATE / ORGANIZATION / PUBLIC（必填）
    pub visibility: String,
    /// 链接访问者默认角色：READER / DOWNLOADER / EDITOR
    pub role: Option<String>,
    /// 企业内公开是否包含合作伙伴（仅 ORGANIZATION）
    pub partner: Option<bool>,
    /// 组织内可搜索（仅 ORGANIZATION）
    pub can_search: Option<bool>,
    /// 组织内可推荐（仅 ORGANIZATION）
    pub can_recommend: Option<bool>,
    /// 互联网公开密码：非空=设置（4 位字母数字），空串=清除（仅 PUBLIC）
    pub password: Option<String>,
    /// 有效期天数：0=永久（仅 PUBLIC）
    pub expire_days: Option<i64>,
}

/// `drive star list`
#[derive(Debug, Clone, Default)]
pub struct DriveStarListOptions {
    /// 每页条数（默认 20，最大 20）
    pub limit: Option<i64>,
    pub cursor: Option<String>,
    /// 排序字段：createTime
    pub order_by: Option<String>,
    /// asc | desc
    pub sort: Option<String>,
    /// DENTRY / TEAM / WORKSPACE
    pub resource_types: Vec<String>,
    /// doc,sheet,ppt,whiteboard,mind,notable,pdf,other,folder
    pub content_types: Vec<String>,
}

/// dws `extractNodeIDFromDocURL` 的简化：URL 取最后一个路径段，否则原样。
fn node_from_url(raw: &str) -> String {
    if raw.starts_with("http://") || raw.starts_with("https://") {
        if let Ok(u) = url::Url::parse(raw) {
            if let Some(seg) = u
                .path_segments()
                .and_then(|mut s| s.rfind(|x| !x.is_empty()))
            {
                return seg.to_string();
            }
        }
    }
    raw.to_string()
}

/// dws `driveRenameBaseName`。
fn rename_base(name: &str, node_type: &str, ext: &str) -> String {
    let t = name.trim();
    if matches!(
        node_type.trim().to_lowercase().as_str(),
        "folder" | "dir" | "directory"
    ) {
        return t.to_string();
    }
    let ext = ext.trim().trim_start_matches('.');
    if ext.is_empty() {
        return t.to_string();
    }
    let suffix = format!(".{ext}");
    if t.len() <= suffix.len()
        || !t.is_char_boundary(t.len() - suffix.len())
        || !t[t.len() - suffix.len()..].eq_ignore_ascii_case(&suffix)
    {
        return t.to_string();
    }
    t[..t.len() - suffix.len()].to_string()
}

/// Go `filepath.Match` 子集：`*`、`?`、`[...]`（含 `^` / `!` 取反与区间）。模式非法返回 None。
fn glob(p: &[char], s: &[char]) -> Option<bool> {
    if p.is_empty() {
        return Some(s.is_empty());
    }
    match p[0] {
        '*' => {
            for i in 0..=s.len() {
                if glob(&p[1..], &s[i..])? {
                    return Some(true);
                }
            }
            Some(false)
        }
        '?' => Some(!s.is_empty() && glob(&p[1..], &s[1..])?),
        '[' => {
            let close = p.iter().skip(1).position(|c| *c == ']')? + 1;
            if s.is_empty() {
                return Some(false);
            }
            let mut set = &p[1..close];
            let neg = matches!(set.first(), Some('^') | Some('!'));
            if neg {
                set = &set[1..];
            }
            let mut hit = false;
            let mut i = 0;
            while i < set.len() {
                if i + 2 < set.len() && set[i + 1] == '-' {
                    hit |= set[i] <= s[0] && s[0] <= set[i + 2];
                    i += 3;
                } else {
                    hit |= set[i] == s[0];
                    i += 1;
                }
            }
            if hit == neg {
                return Some(false);
            }
            glob(&p[close + 1..], &s[1..])
        }
        '\\' if p.len() > 1 => Some(!s.is_empty() && s[0] == p[1] && glob(&p[2..], &s[1..])?),
        c => Some(!s.is_empty() && s[0] == c && glob(&p[1..], &s[1..])?),
    }
}

/// dws `matchDriveNamePattern`。
pub(crate) fn name_matches(name: &str, pattern: &str) -> bool {
    if pattern.is_empty() {
        return true;
    }
    let p = if pattern.contains(['*', '?', '[']) {
        pattern.to_string()
    } else {
        format!("*{pattern}*")
    };
    let pc: Vec<char> = p.chars().collect();
    let sc: Vec<char> = name.chars().collect();
    glob(&pc, &sc).unwrap_or_else(|| name.contains(pattern))
}

/// dws `toMillis`。
pub(crate) fn to_millis(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_f64().filter(|f| *f > 0.0).map(|f| f as i64),
        Value::String(s) => {
            let s = s.trim();
            if let Ok(n) = s.parse::<i64>() {
                return (n > 0).then_some(n);
            }
            chrono::DateTime::parse_from_rfc3339(s)
                .ok()
                .map(|t| t.timestamp_millis())
        }
        _ => None,
    }
}

/// dws `driveItemModifiedMillis`。
pub(crate) fn modified_millis(item: &Value) -> Option<i64> {
    [
        "modifiedTime",
        "modifyTime",
        "modified_time",
        "gmtModified",
        "lastModifiedTime",
        "updateTime",
    ]
    .iter()
    .find_map(|k| item.get(*k).and_then(to_millis))
}

/// dws `parseDriveListTime`：相对时间 24h / 7d / 2w，或 ISO8601 / 日期（无时区按东八区）；不接受毫秒时间戳。
fn parse_list_time(flag: &str, raw: &str) -> DtResult<i64> {
    let s = raw.trim();
    // 先确认末尾是 ASCII 单位再切片：直接按字节切 `s[..len-1]` 遇到 `3天` 这类中文结尾会落在字符中间而 panic
    let unit = match s.as_bytes().last() {
        Some(b'h') => Some(3_600_000i64),
        Some(b'd') => Some(86_400_000),
        Some(b'w') => Some(7 * 86_400_000),
        _ => None,
    };
    if let Some(u) = unit.filter(|_| s.len() >= 2) {
        if let Ok(n) = s[..s.len() - 1].parse::<i64>() {
            // 数值过大时乘法 / 减法会溢出，按格式不支持处理
            let at = n
                .checked_mul(u)
                .and_then(|d| chrono::Utc::now().timestamp_millis().checked_sub(d));
            if let (true, Some(at)) = (n > 0, at) {
                return Ok(at);
            }
        }
    }
    let err = || {
        verr(format!(
            "--{flag} 时间格式不支持: {raw:?}（支持: 相对时间如 24h/7d/2w、RFC3339 如 2026-08-01T00:00:00+08:00、无时区 ISO8601 如 2026-08-01 08:00:00（默认 Asia/Shanghai）、仅日期 2026-08-01；不支持毫秒时间戳与 m 单位）"
        ))
    };
    if s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(err());
    }
    parse_flex_millis(flag, s).map_err(|_| err())
}

struct ListFilter {
    node_type: String,
    start: Option<i64>,
    end: Option<i64>,
}

impl ListFilter {
    fn active(&self) -> bool {
        !self.node_type.is_empty() || self.start.is_some() || self.end.is_some()
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Route {
    Drive,
    Doc,
}

impl Route {
    fn is_folder(self, item: &Value) -> bool {
        match self {
            Route::Drive => ["type", "dentryType"].iter().any(|k| {
                item.get(*k)
                    .and_then(Value::as_str)
                    .is_some_and(|v| v.eq_ignore_ascii_case("FOLDER"))
            }),
            Route::Doc => item
                .get("nodeType")
                .and_then(Value::as_str)
                .is_some_and(|v| v.eq_ignore_ascii_case("folder")),
        }
    }
    fn id(self, item: &Value) -> String {
        let k = if self == Route::Drive {
            "fileId"
        } else {
            "nodeId"
        };
        item.get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    }
}

fn is_any_folder(item: &Value) -> bool {
    Route::Drive.is_folder(item) || Route::Doc.is_folder(item)
}

fn item_id(item: &Value) -> String {
    ["fileId", "nodeId"]
        .iter()
        .find_map(|k| {
            item.get(*k)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default()
        .to_string()
}

fn item_name(item: &Value) -> String {
    ["name", "fileName"]
        .iter()
        .find_map(|k| {
            item.get(*k)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default()
        .to_string()
}

/// dws `parseDriveDepthPage` / `parseDocDepthPage`：(items, nextToken, hasMore)。
fn depth_page(route: Route, v: &Value) -> (Vec<Value>, String, bool) {
    let (target, items_key, next_key) = match route {
        Route::Drive => {
            let has = |m: &Value| {
                ["items", "dentryList"]
                    .into_iter()
                    .find(|k| m.get(*k).is_some_and(Value::is_array))
            };
            let t = match v.get("result") {
                Some(r) if has(r).is_some() => r,
                _ => v,
            };
            match has(t) {
                Some(k) => (t, k, "nextToken"),
                None => return (vec![], String::new(), false),
            }
        }
        Route::Doc => (v, "nodes", "nextPageToken"),
    };
    let items = target
        .get(items_key)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter(|x| x.is_object()).cloned().collect())
        .unwrap_or_default();
    let next = target
        .get(next_key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let more = target
        .get("hasMore")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    (items, next, more)
}

const DEPTH_MAX_ITEMS: usize = 2000;

impl DingTalkBot {
    async fn leaf_write(
        &self,
        label: &str,
        product: &str,
        tool: &str,
        a: DtResult<Value>,
    ) -> ApiResult {
        let to = a.as_ref().ok().cloned().unwrap_or(Value::Null);
        self.write(WriteMeta::new(label).to(to), product, tool, a)
            .await
    }

    fn invalid_for(op: &str, e: DtError) -> ApiResult {
        finish(op, Err(e.into()))
    }

    /// 文件 / 文件夹列表（dws `drive list`）。路由：
    /// 默认 `drive/list_files`；`workspace` → `doc/list_nodes`；`versions` → `drive/list_file_versions`；
    /// `depth>1` 或 `node_type/start/end` → 广度优先全量扫描（上限 2000 条），返回 `{items, maxDepth, truncated, errors}`；
    /// `latest` → 按修改时间取 Top-N（`{items}`）；`pattern` 为客户端名称过滤。只读。
    pub async fn drive_list(&self, o: DriveListOptions) -> ApiResult {
        let r = self.drive_list_inner(o).await;
        finish("drive/list_files", r)
    }

    async fn drive_list_inner(&self, o: DriveListOptions) -> FResult<Value> {
        let pattern = some(&o.pattern).unwrap_or_default();
        let depth = o.depth.unwrap_or(1);
        let latest = o.latest.unwrap_or(0);
        let cursor = some(&o.cursor);
        if o.latest.is_some() {
            if !(1..=50).contains(&latest) {
                return Err(verr(format!("--latest 必须为 1~50 的整数，当前: {latest}")).into());
            }
            let excl = |f: &str| {
                verr(format!("--latest 不能与 --{f} 同时使用：Top-N 排序语义由 latest 独占；如需自定义排序请改用 --order-by modifyTime --order desc --limit {latest}"))
            };
            if o.order_by.is_some() {
                return Err(excl("order-by").into());
            }
            if o.order.is_some() {
                return Err(excl("order").into());
            }
            if o.limit.is_some() {
                return Err(excl("limit").into());
            }
            if cursor.is_some() {
                return Err(excl("cursor").into());
            }
            if o.versions {
                return Err(verr("--latest 不能与 --versions 同时使用").into());
            }
        }
        let filter = self.list_filter(&o, cursor.is_some())?;
        if o.versions {
            if o.depth.is_some() && depth > 1 {
                return Err(verr("--versions 与 --depth 不能同时使用").into());
            }
            if !pattern.is_empty() {
                return Err(verr("--versions 与 --pattern 不能同时使用").into());
            }
            let node = required(o.node.as_deref().unwrap_or_default(), "node")?;
            let mut a = json!({ "nodeId": node });
            if let Some(l) = o.limit.filter(|l| *l > 0) {
                a["maxResults"] = json!(l);
            }
            if let Some(c) = &cursor {
                a["nextCursor"] = json!(c);
            }
            return Ok(self.caller().call("drive", "list_file_versions", a).await?);
        }
        if o.depth.is_some() {
            if !(1..=5).contains(&depth) {
                return Err(verr(if depth < 1 {
                    format!("--depth 必须为 1~5 的整数，当前: {depth}")
                } else {
                    format!("DEPTH_EXCEED_MAX: --depth 最大为 5，当前: {depth}（API 调用数随目录宽度指数增长，不做静默 clamp）")
                })
                .into());
            }
            if depth > 1 && cursor.is_some() {
                return Err(verr(
                    "--depth 不能与 --cursor 同时使用：depth>1 时多文件夹合成一份清单，无连续游标",
                )
                .into());
            }
            if depth > 1 && o.limit.is_some() {
                return Err(verr("--depth 不能与 --limit 同时使用：递归模式数据量由全局上限 2000 与 --depth 层数控制").into());
            }
        }
        let folder = some(&o.folder).unwrap_or_default();
        if let Some(ws) = some(&o.workspace) {
            validate_doc_folder(&folder)?;
            if depth > 1 || latest > 0 || filter.active() {
                let mut base = Map::new();
                base.insert("workspaceId".into(), json!(ws));
                return self
                    .list_depth(Route::Doc, base, &folder, depth, &pattern, latest, &filter)
                    .await;
            }
            if !pattern.is_empty() {
                return Err(
                    verr("--pattern 仅适用于钉盘文件列表，不能与 --workspace 同时使用").into(),
                );
            }
            let mut a = json!({ "workspaceId": ws });
            if !folder.is_empty() {
                a["folderId"] = json!(folder);
            }
            if let Some(l) = o.limit.filter(|l| *l > 0) {
                a["pageSize"] = json!(l);
            }
            if let Some(c) = &cursor {
                a["pageToken"] = json!(c);
            }
            return Ok(self.caller().call("doc", "list_nodes", a).await?);
        }
        validate_drive_parent(&folder)?;
        let mut base = Map::new();
        if let Some(s) = some(&o.space_id) {
            base.insert("spaceId".into(), json!(s));
        }
        if depth > 1 || filter.active() {
            if let Some(v) = some(&o.order_by) {
                base.insert("orderBy".into(), json!(v));
            }
            if let Some(v) = some(&o.order) {
                base.insert("order".into(), json!(v));
            }
            if o.thumbnail {
                base.insert("withThumbnail".into(), json!(true));
            }
            return self
                .list_depth(
                    Route::Drive,
                    base,
                    &folder,
                    depth,
                    &pattern,
                    latest,
                    &filter,
                )
                .await;
        }
        if latest > 0 {
            if o.thumbnail {
                base.insert("withThumbnail".into(), json!(true));
            }
            return self.list_latest(base, &folder, latest, &pattern).await;
        }
        let max = o.limit.filter(|l| *l > 0).unwrap_or(20).min(50);
        let mut a = Map::new();
        a.insert("maxResults".into(), json!(max));
        a.extend(base);
        if !folder.is_empty() {
            a.insert("parentId".into(), json!(folder));
        }
        if let Some(c) = &cursor {
            a.insert("nextToken".into(), json!(c));
        }
        if let Some(v) = some(&o.order_by) {
            a.insert("orderBy".into(), json!(v));
        }
        if let Some(v) = some(&o.order) {
            a.insert("order".into(), json!(v));
        }
        if o.thumbnail {
            a.insert("withThumbnail".into(), json!(true));
        }
        let mut body = self
            .caller()
            .call("drive", "list_files", Value::Object(a))
            .await?;
        if !pattern.is_empty() {
            let target = match body.get("result") {
                Some(r)
                    if ["items", "dentryList"]
                        .iter()
                        .any(|k| r.get(*k).is_some_and(Value::is_array)) =>
                {
                    body.get_mut("result").unwrap()
                }
                _ => &mut body,
            };
            for k in ["items", "dentryList"] {
                if let Some(Value::Array(arr)) = target.get_mut(k) {
                    arr.retain(|it| !it.is_object() || name_matches(&item_name(it), &pattern));
                    break;
                }
            }
        }
        Ok(body)
    }

    fn list_filter(&self, o: &DriveListOptions, has_cursor: bool) -> DtResult<ListFilter> {
        let mut f = ListFilter {
            node_type: String::new(),
            start: None,
            end: None,
        };
        let t = some(&o.node_type).unwrap_or_default();
        let s = some(&o.start);
        let e = some(&o.end);
        if t.is_empty() && s.is_none() && e.is_none() {
            return Ok(f);
        }
        if !t.is_empty() {
            let l = t.to_lowercase();
            if l != "file" && l != "folder" {
                return Err(verr(format!(
                    "--type 取值非法: {t:?}（合法值: file|folder）"
                )));
            }
            f.node_type = l;
        }
        if let Some(s) = &s {
            f.start = Some(parse_list_time("start", s)?);
        }
        if let Some(e) = &e {
            f.end = Some(parse_list_time("end", e)?);
        }
        if let (Some(a), Some(b)) = (f.start, f.end) {
            if a > b {
                return Err(verr(format!(
                    "--start {:?} 晚于 --end {:?}，请修正时间范围",
                    s.unwrap_or_default(),
                    e.unwrap_or_default()
                )));
            }
        }
        let excl = |flag: &str, g: &str| {
            verr(format!(
                "--type/--start/--end 不能与 --{flag} 同时使用：{g}"
            ))
        };
        if o.versions {
            return Err(excl(
                "versions",
                "--versions 为独立的版本列表模式，请去掉 --versions 或过滤条件",
            ));
        }
        if has_cursor {
            return Err(excl(
                "cursor",
                "过滤模式为从头全量扫描，无连续游标；如需逐页翻页请去掉过滤条件",
            ));
        }
        if o.order_by.is_some() {
            return Err(excl("order-by", "过滤模式输出由客户端筛选后重排，服务端排序语义无法保持；如需服务端排序请去掉过滤条件"));
        }
        if o.order.is_some() {
            return Err(excl("order", "过滤模式输出由客户端筛选后重排，服务端排序语义无法保持；如需服务端排序请去掉过滤条件"));
        }
        if o.limit.is_some() {
            return Err(excl("limit", "过滤模式为全量扫描，数据量由全局上限 2000 与目录范围控制；如需控制单页条数请去掉过滤条件"));
        }
        Ok(f)
    }

    /// dws `runDriveListDepth`：广度优先遍历，全局上限 2000 条。
    #[allow(clippy::too_many_arguments)]
    async fn list_depth(
        &self,
        route: Route,
        base: Map<String, Value>,
        root: &str,
        max_depth: i64,
        pattern: &str,
        latest: i64,
        filter: &ListFilter,
    ) -> FResult<Value> {
        let (tool, product) = match route {
            Route::Drive => ("list_files", "drive"),
            Route::Doc => ("list_nodes", "doc"),
        };
        let max_pages = DEPTH_MAX_ITEMS / 50 + 1;
        let mut collected: Vec<Value> = Vec::new();
        let mut errs: Vec<Value> = Vec::new();
        let mut truncated = false;
        let mut visited: HashSet<String> = HashSet::new();
        if !root.is_empty() {
            visited.insert(root.to_string());
        }
        // (id, name, depth, relPath, retried, pageToken)
        let mut queue: std::collections::VecDeque<(String, String, i64, String, bool, String)> =
            [(
                root.to_string(),
                String::new(),
                0,
                String::new(),
                false,
                String::new(),
            )]
            .into();
        'bfs: while let Some((id, name, depth, rel_base, retried, start_token)) = queue.pop_front()
        {
            let mut token = start_token;
            let mut pages = 0;
            let mut ferr: Option<DtError> = None;
            loop {
                pages += 1;
                if pages > max_pages {
                    ferr = Some(DtError::api(format!("pagination anomaly: folder exceeded {max_pages} pages with non-empty nextToken, cursor loop suspected, directory may be truncated")));
                    break;
                }
                let mut a = Map::new();
                match route {
                    Route::Drive => a.insert("maxResults".into(), json!(50)),
                    Route::Doc => a.insert("pageSize".into(), json!(50)),
                };
                for (k, v) in &base {
                    a.insert(k.clone(), v.clone());
                }
                if !id.is_empty() {
                    let k = if route == Route::Drive {
                        "parentId"
                    } else {
                        "folderId"
                    };
                    a.insert(k.into(), json!(id));
                }
                if !token.is_empty() {
                    let k = if route == Route::Drive {
                        "nextToken"
                    } else {
                        "pageToken"
                    };
                    a.insert(k.into(), json!(token));
                }
                let text = match self.caller().call(product, tool, Value::Object(a)).await {
                    Ok(t) => t,
                    Err(e) => {
                        ferr = Some(e);
                        break;
                    }
                };
                let (items, next, more) = depth_page(route, &text);
                for mut item in items {
                    let n = item_name(&item);
                    let rel = if rel_base.is_empty() {
                        n.clone()
                    } else {
                        format!("{rel_base}/{n}")
                    };
                    item["depth"] = json!(depth + 1);
                    item["parentId"] = json!(id);
                    item["rel_path"] = json!(rel);
                    item["sortTime"] = json!(modified_millis(&item).unwrap_or(0));
                    let folder = route.is_folder(&item);
                    let child = route.id(&item);
                    collected.push(item);
                    if collected.len() >= DEPTH_MAX_ITEMS {
                        truncated = true;
                        break;
                    }
                    if folder
                        && depth + 1 < max_depth
                        && !child.is_empty()
                        && visited.insert(child.clone())
                    {
                        queue.push_back((child, n, depth + 1, rel, false, String::new()));
                    }
                }
                if truncated {
                    break 'bfs;
                }
                if more && next.is_empty() {
                    ferr = Some(DtError::api("pagination anomaly: hasMore=true but nextToken is empty, directory may be truncated"));
                    break;
                }
                if next.is_empty() || (route == Route::Doc && !more) {
                    break;
                }
                token = next;
            }
            if let Some(e) = ferr {
                let rec = json!({ "depth": depth, "folderId": id, "folderName": name,
                    "reason": match e.code.as_deref() {
                        Some("invalidRequest.rateLimited") => "rate_limited",
                        Some(c) if c.starts_with("forbidden.") => "permission_denied",
                        _ => "api_error",
                    }, "message": e.message });
                if e.is_auth() || e.is_transient() {
                    if latest > 0 {
                        return Err(e.into());
                    }
                    errs.push(rec);
                    let partial = emit_depth(
                        collected, errs, truncated, pattern, latest, max_depth, filter,
                    );
                    return Err(Fail::with(e, partial));
                }
                if e.code.as_deref() == Some("invalidRequest.rateLimited") && !retried {
                    queue.push_back((id, name, depth, rel_base, true, token));
                    continue;
                }
                if depth == 0 && collected.is_empty() {
                    return Err(e.into());
                }
                errs.push(rec);
            }
        }
        if latest > 0 && (truncated || !errs.is_empty()) {
            let mut causes = Vec::new();
            if let Some(first) = errs.first() {
                let folder = [&first["folderName"], &first["folderId"]]
                    .iter()
                    .filter_map(|v| v.as_str())
                    .find(|s| !s.is_empty())
                    .unwrap_or("<root>")
                    .to_string();
                causes.push(format!(
                    "LATEST_SCAN_INCOMPLETE: {} 个目录未读全（首个失败 folder={folder} depth={} reason={}: {}）",
                    errs.len(),
                    first["depth"],
                    first["reason"].as_str().unwrap_or_default(),
                    first["message"].as_str().unwrap_or_default()
                ));
            }
            if truncated {
                causes.push(format!(
                    "LATEST_SCAN_TRUNCATED: 扫描在全局上限 {DEPTH_MAX_ITEMS} 条处截断"
                ));
            }
            return Err(DtError::api(format!(
                "{}，未扫描区域可能含更新文件，拒绝输出不完整的 Top-{latest}",
                causes.join("；同时 ")
            ))
            .with_code("content_truncated")
            .into());
        }
        Ok(emit_depth(
            collected, errs, truncated, pattern, latest, max_depth, filter,
        ))
    }

    /// dws `runDriveListLatest`：按修改时间倒序扫描（最多 1000 条），凑够 N 个文件即停。
    async fn list_latest(
        &self,
        base: Map<String, Value>,
        root: &str,
        latest: i64,
        pattern: &str,
    ) -> FResult<Value> {
        let mut out: Vec<Value> = Vec::new();
        let mut scanned = 0usize;
        let mut token = String::new();
        for page in 0..(1000 / 50 + 1) {
            let mut a = json!({ "maxResults": 50, "orderBy": "modifyTime", "order": "desc" });
            for (k, v) in &base {
                a[k] = v.clone();
            }
            if !root.is_empty() {
                a["parentId"] = json!(root);
            }
            if !token.is_empty() {
                a["nextToken"] = json!(token);
            }
            let text = self
                .caller()
                .call("drive", "list_files", a)
                .await
                .map_err(|e| DtError {
                    message: format!("latest 扫描第 {} 页失败: {}", page + 1, e.message),
                    ..e
                })?;
            let (items, next, _) = depth_page(Route::Drive, &text);
            for it in items {
                scanned += 1;
                if Route::Drive.is_folder(&it) {
                    continue;
                }
                if !pattern.is_empty() && !name_matches(&item_name(&it), pattern) {
                    continue;
                }
                out.push(it);
                if out.len() as i64 >= latest {
                    break;
                }
            }
            if out.len() as i64 >= latest || next.is_empty() || scanned >= 1000 {
                break;
            }
            token = next;
        }
        Ok(json!({ "items": out }))
    }

    /// 钉盘空间列表（dws `drive list-spaces`，已废弃 → `drive/list_spaces`）。只读。
    /// `space_type`：orgSpace（默认）| mySpace。
    pub async fn drive_list_spaces(
        &self,
        limit: Option<i64>,
        space_type: Option<&str>,
        cursor: Option<&str>,
    ) -> ApiResult {
        let mut a = Map::new();
        if let Some(l) = limit.filter(|l| *l > 0) {
            a.insert("maxResults".into(), json!(l));
        }
        if let Some(t) = space_type.filter(|s| !s.is_empty()) {
            a.insert("spaceType".into(), json!(t));
        }
        if let Some(c) = cursor.filter(|s| !s.is_empty()) {
            a.insert("nextToken".into(), json!(c));
        }
        self.read("drive", "list_spaces", Value::Object(a)).await
    }

    /// 文件元数据（dws `drive info` → `drive/get_file_info`）。钉钉在线文档自动补查 `doc/get_document_info`，
    /// 并把钉盘独有字段（dentryId / path / fileSize / extension / type）合并进去。只读。
    pub async fn drive_info(&self, node: &str, space_id: Option<&str>) -> ApiResult {
        const OP: &str = "drive/get_file_info";
        let r = async {
            let node = required(node, "node")?;
            let mut a = json!({ "fileId": node });
            if let Some(s) = space_id.filter(|s| !s.is_empty()) {
                a["spaceId"] = json!(s);
            }
            let resp = self.caller().call("drive", "get_file_info", a).await?;
            let Some(dr) = resp.get("result").and_then(Value::as_object).cloned() else {
                return Ok(resp);
            };
            let msg = dr
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let ext = dr
                .get("extension")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let doc_ext = matches!(
                ext.to_lowercase().as_str(),
                "adoc" | "axls" | "amind" | "adraw"
            );
            if !msg.contains("钉钉文档") && !doc_ext {
                return Ok(resp);
            }
            let id = dr
                .get("fileId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(&node)
                .to_string();
            let Ok(doc) = self
                .caller()
                .call("doc", "get_document_info", json!({ "nodeId": id }))
                .await
            else {
                return Ok(resp);
            };
            let (mut dres, wrapped) = match doc.get("result").and_then(Value::as_object) {
                Some(m) => (m.clone(), true),
                None => (obj(&doc), false),
            };
            if dres.is_empty() {
                return Ok(resp);
            }
            for k in ["dentryId", "path", "fileSize", "extension", "type"] {
                if let Some(v) = dr.get(k).filter(|v| !v.is_null()) {
                    if dres.get(k).is_none_or(Value::is_null) {
                        dres.insert(k.into(), v.clone());
                    }
                }
            }
            if !wrapped {
                return Ok::<Value, Fail>(json!({ "result": dres, "success": true }));
            }
            let mut out = obj(&doc);
            out.insert("result".into(), Value::Object(dres));
            Ok(Value::Object(out))
        }
        .await;
        finish(OP, r)
    }

    /// 下载钉盘文件到工作目录（dws `drive download`：`drive/download_file` → HTTP GET）。
    /// `version` > 0 时等价 `drive download-version`；`url_only` 只返回签名地址。
    /// 返回 `{success, nodeId, version, savedPath, sizeBytes}`。分片 / 并发 / 断点续传未移植（整文件下载）。
    pub async fn drive_download(&self, o: DriveDownloadOptions) -> ApiResult {
        if o.version.is_some() {
            return self.drive_download_version(o).await;
        }
        let mut a = json!({ "fileId": o.node });
        if let Some(s) = some(&o.space_id) {
            a["spaceId"] = json!(s);
        }
        self.download_common("drive/download_file", "download_file", a, &o, 0)
            .await
    }

    /// 下载文件历史版本（dws `drive download-version` → `drive/download_file_version`）。`version` 必须为正整数。
    pub async fn drive_download_version(&self, o: DriveDownloadOptions) -> ApiResult {
        let v = o.version.unwrap_or(0);
        if v <= 0 {
            return Self::invalid_for(
                "drive/download_file_version",
                verr(format!(
                    "--version 必须为正整数，当前值: {v}（版本号从 drive list --versions 获取）"
                )),
            );
        }
        let a = json!({ "nodeId": o.node, "version": v });
        self.download_common(
            "drive/download_file_version",
            "download_file_version",
            a,
            &o,
            v,
        )
        .await
    }

    async fn download_common(
        &self,
        op: &str,
        tool: &str,
        a: Value,
        o: &DriveDownloadOptions,
        version: i64,
    ) -> ApiResult {
        let r = async {
            let node = required(&o.node, "node")?;
            if o.url_only {
                let mut c = Vec::new();
                if o.output.is_some() {
                    c.push("--output");
                }
                if o.overwrite {
                    c.push("--overwrite");
                }
                if !c.is_empty() {
                    return Err(verr(format!("--url-only 与 {} 互斥：--url-only 只返回下载地址不落盘，请去掉冲突参数（下载由调用方自行执行）", c.join("/"))).into());
                }
                let d = self.caller().call("drive", tool, a.clone()).await?;
                let (info, p) = transfer::parse_download(&d, op)?;
                let headers: Map<String, Value> = info
                    .headers
                    .iter()
                    .map(|(k, v)| (k.clone(), json!(v)))
                    .collect();
                let mut out = json!({ "success": true, "urlOnly": true, "nodeId": node,
                    "downloadUrl": info.url, "headers": headers });
                let ver = if version > 0 { version } else { transfer::download_version(&p) };
                if ver > 0 {
                    out["version"] = json!(ver);
                }
                let name = files::safe_filename(&first_string(&p, &["fileName"]));
                if !name.is_empty() {
                    out["fileName"] = json!(name);
                }
                let size = transfer::download_size(&p);
                if size > 0 {
                    out["fileSize"] = json!(size);
                }
                return Ok(out);
            }
            let output = some(&o.output).unwrap_or_else(|| ".".into());
            let art = transfer::download_to(
                self.caller(),
                "drive",
                tool,
                &a,
                &self.options().cwd,
                &output,
                o.overwrite,
            )
            .await?;
            let ver = if version > 0 {
                version
            } else {
                transfer::download_version(&art.payload)
            };
            Ok::<Value, Fail>(json!({ "success": true, "nodeId": node, "version": ver,
                "savedPath": art.rel, "sizeBytes": art.bytes }))
        }
        .await;
        finish(op, r)
    }

    /// 创建钉盘文件夹（dws `drive mkdir` → `drive/create_folder`）。
    pub async fn drive_mkdir(
        &self,
        name: &str,
        space_id: Option<&str>,
        folder: Option<&str>,
    ) -> ApiResult {
        let a = (|| {
            let mut a = json!({ "name": required(name, "name")? });
            if let Some(s) = space_id.filter(|s| !s.is_empty()) {
                a["spaceId"] = json!(s);
            }
            if let Some(f) = folder.filter(|s| !s.is_empty()) {
                validate_drive_parent(f)?;
                a["parentId"] = json!(f);
            }
            Ok(a)
        })();
        self.leaf_write("driveMkdir", "drive", "create_folder", a)
            .await
    }

    /// 获取上传凭证（dws `drive upload-info` → `drive/get_upload_info`）。只读（不写入钉盘）。
    pub async fn drive_upload_info(
        &self,
        file_name: &str,
        file_size: i64,
        space_id: Option<&str>,
        mime_type: Option<&str>,
        folder: Option<&str>,
    ) -> ApiResult {
        let a = (|| {
            let name = required(file_name, "file-name")?;
            if file_size <= 0 {
                return Err(verr(
                    "flag --file-size is required and must be a positive integer",
                ));
            }
            let mut a = json!({ "fileName": name, "fileSize": file_size });
            if let Some(s) = space_id.filter(|s| !s.is_empty()) {
                a["spaceId"] = json!(s);
            }
            if let Some(m) = mime_type.filter(|s| !s.is_empty()) {
                a["mimeType"] = json!(m);
            }
            if let Some(f) = folder.filter(|s| !s.is_empty()) {
                validate_drive_parent(f)?;
                a["parentId"] = json!(f);
            }
            Ok(a)
        })();
        match a {
            Ok(a) => self.read("drive", "get_upload_info", a).await,
            Err(e) => Self::invalid_for("drive/get_upload_info", e),
        }
    }

    /// 提交已上传的文件（dws `drive commit` → `drive/commit_upload`）。
    pub async fn drive_commit(
        &self,
        file_name: &str,
        file_size: i64,
        upload_id: &str,
        space_id: Option<&str>,
        folder: Option<&str>,
    ) -> ApiResult {
        let a = (|| {
            let name = required(file_name, "file-name")?;
            let id = required(upload_id, "upload-id")?;
            if file_size <= 0 {
                return Err(verr(
                    "flag --file-size is required and must be a positive integer",
                ));
            }
            let mut a = json!({ "fileName": name, "fileSize": file_size, "uploadId": id });
            if let Some(s) = space_id.filter(|s| !s.is_empty()) {
                a["spaceId"] = json!(s);
            }
            if let Some(f) = folder.filter(|s| !s.is_empty()) {
                validate_drive_parent(f)?;
                a["parentId"] = json!(f);
            }
            Ok(a)
        })();
        self.leaf_write("driveCommit", "drive", "commit_upload", a)
            .await
    }

    /// 上传本地文件（dws `drive upload`）：钉盘 `get_upload_info` → PUT → `commit_upload`；
    /// 传 `workspace` 时走文档空间 `get_file_upload_info` → PUT → `commit_uploaded_file`。返回 commit 响应。
    /// 本地文件限制在工作目录内；dry_run 只返回计划。
    pub async fn drive_upload(&self, o: DriveUploadOptions) -> ApiResult {
        let ws = some(&o.workspace);
        let op = if ws.is_some() {
            "doc/commit_uploaded_file"
        } else {
            "drive/commit_upload"
        };
        let node = some(&o.node).unwrap_or_default();
        let folder = some(&o.folder).unwrap_or_default();
        let space = some(&o.space_id).unwrap_or_default();
        let pre = (|| {
            let f = transfer::upload_input(&self.options().cwd, &o.file, true).map_err(|e| {
                DtError {
                    message: format!("cannot read file {}: {}", o.file, e.message),
                    ..e
                }
            })?;
            let mut name = some(&o.file_name).unwrap_or_else(|| f.name.clone());
            if !node.is_empty() && !folder.is_empty() {
                return Err(verr("--node 与 --folder 互斥：--node 用于覆盖已有文件，--folder 用于上传到目录，不可同时指定"));
            }
            if ws.is_some() && !space.is_empty() {
                return Err(verr(
                    "--space-id 与 --workspace 互斥：请只指定钉盘空间或知识库中的一个目标域",
                ));
            }
            if node.is_empty() {
                if ws.is_some() {
                    validate_doc_folder(&folder)?;
                } else {
                    validate_drive_parent(&folder)?;
                }
            }
            if ws.is_some() && std::path::Path::new(&name).extension().is_none() {
                if let Some(e) = f.path.extension() {
                    name = format!("{name}.{}", e.to_string_lossy());
                }
            }
            Ok((f, name))
        })();
        let (f, name) = match pre {
            Ok(x) => x,
            Err(e) => return Self::invalid_for(op, e),
        };
        if self.options().dry_run {
            let mut p = json!({ "dry_run": true, "executed": false, "preview_kind": "plan", "operation": "upload",
                "source": if ws.is_some() { "doc" } else { "drive" }, "file": o.file, "file_name": name,
                "file_size": f.size, "folder_id": folder, "node_id": node });
            match &ws {
                Some(w) => p["workspace_id"] = json!(w),
                None => p["space_id"] = json!(space),
            }
            return ApiResult {
                ok: true,
                dry_run: true,
                data: Some(p),
                tool: Some(op.into()),
                ..Default::default()
            };
        }
        let mime = some(&o.mime_type).unwrap_or_default();
        let commit = match &ws {
            Some(w) => {
                transfer::doc_upload_put(self.caller(), &f, &name, w, &folder, &node, o.convert)
                    .await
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
        match commit {
            Ok(c) => {
                let (p, t) = op.split_once('/').unwrap();
                self.write(
                    WriteMeta::new("driveUpload").to(json!({ "file": o.file, "name": name })),
                    p,
                    t,
                    Ok(Value::Object(c)),
                )
                .await
            }
            Err(e) => Self::invalid_for(op, e),
        }
    }

    /// 搜索（dws `drive search`）。`target` 为 file / space 时只调 `drive/search_files`；
    /// 默认（all）聚合 `drive/search_files` + `doc/search_documents`，返回 `{drive_results, doc_results}`（聚合不支持续页）。只读。
    pub async fn drive_search(&self, o: DriveSearchOptions) -> ApiResult {
        const OP: &str = "drive/search_files";
        let r = async {
            let kw = required(&o.query, "query")?;
            let target = some(&o.target).unwrap_or_default();
            let cursor = some(&o.cursor);
            let aggregate = target.is_empty() || target == "all";
            if cursor.is_some() && aggregate {
                return Err(verr("聚合搜索不支持续页；请分别使用 drive search --target file 和 doc search，并传入各自返回的游标").into());
            }
            let mut a = json!({ "keyword": kw });
            if !aggregate {
                a["searchTarget"] = json!(target);
            }
            for (k, v) in [
                ("fileTypes", &o.file_types),
                ("extensions", &o.extensions),
                ("creatorUserIds", &o.creator_uids),
            ] {
                if !v.is_empty() {
                    a[k] = json!(v);
                }
            }
            for (k, v) in [
                ("createdTimeFrom", o.created_from),
                ("createdTimeTo", o.created_to),
                ("modifiedTimeFrom", o.modified_from),
                ("modifiedTimeTo", o.modified_to),
            ] {
                if let Some(v) = v.filter(|v| *v > 0) {
                    a[k] = json!(v);
                }
            }
            let size = o.limit.filter(|l| *l > 0);
            if let Some(s) = size {
                a["pageSize"] = json!(s);
            }
            if let Some(c) = &cursor {
                a["pageToken"] = json!(c);
            }
            if !aggregate {
                return Ok(self.caller().call("drive", "search_files", a).await?);
            }
            let dr = self.caller().call("drive", "search_files", a).await;
            let mut da = json!({ "keyword": kw });
            if let Some(s) = size {
                da["pageSize"] = json!(s);
            }
            let doc = self.caller().call("doc", "search_documents", da).await;
            if let (Err(a), Err(b)) = (&dr, &doc) {
                return Err(DtError::api(format!(
                    "aggregated search failed: drive: {}; doc: {}",
                    a.message, b.message
                ))
                .into());
            }
            let mut out = Map::new();
            if let Some(v) = dr.ok().filter(|v| !v.is_null()) {
                out.insert("drive_results".into(), v);
            }
            if let Some(v) = doc.ok().filter(|v| !v.is_null()) {
                out.insert("doc_results".into(), v);
            }
            Ok::<Value, Fail>(Value::Object(out))
        }
        .await;
        finish(OP, r)
    }

    /// 删除文件 / 文件夹到回收站（dws `drive delete` → `doc/delete_document`）。
    pub async fn drive_delete(&self, node: &str) -> ApiResult {
        let a = required(node, "node").map(|n| json!({ "nodeId": n }));
        self.leaf_write("driveDelete", "doc", "delete_document", a)
            .await
    }

    /// 复制文件 / 文档（dws `drive copy` → `doc/copy_document`）；返回 taskId 时自动轮询
    /// `drive/query_task`（type=copy），成功返回任务结果，PARTIAL_FAILED 时 `ok=false`。
    pub async fn drive_copy(
        &self,
        node: &str,
        folder: Option<&str>,
        workspace: Option<&str>,
        poll_interval_ms: Option<u64>,
    ) -> ApiResult {
        self.node_transfer(
            "driveCopy",
            "copy_document",
            node,
            folder,
            workspace,
            poll_interval_ms,
        )
        .await
    }

    /// 移动文件 / 文档（dws `drive move` → `doc/move_document`，异步任务自动轮询，type=move）。
    pub async fn drive_move(
        &self,
        node: &str,
        folder: Option<&str>,
        workspace: Option<&str>,
        poll_interval_ms: Option<u64>,
    ) -> ApiResult {
        self.node_transfer(
            "driveMove",
            "move_document",
            node,
            folder,
            workspace,
            poll_interval_ms,
        )
        .await
    }

    /// dws `runNodeTransferWithAsyncPoll`。
    async fn node_transfer(
        &self,
        label: &str,
        tool: &str,
        node: &str,
        folder: Option<&str>,
        workspace: Option<&str>,
        interval: Option<u64>,
    ) -> ApiResult {
        let a = (|| {
            let mut a = json!({ "nodeId": required(node, "node")? });
            if let Some(f) = folder.filter(|s| !s.is_empty()) {
                validate_doc_folder(f)?;
                a["targetFolderId"] = json!(f);
            }
            if let Some(w) = workspace.filter(|s| !s.is_empty()) {
                a["workspaceId"] = json!(w);
            }
            Ok(a)
        })();
        let r = self.leaf_write(label, "doc", tool, a).await;
        if !proceed(&r) {
            return r;
        }
        let task = transfer::task_id_of(r.data.as_ref().unwrap_or(&Value::Null));
        if task.is_empty() {
            return r;
        }
        let ty = if tool == "move_document" {
            "move"
        } else {
            "copy"
        };
        let v = match transfer::poll_copy_move(self.caller(), ty, &task, interval).await {
            Ok(res) if res["status"] == "PARTIAL_FAILED" => Err(Fail::with(
                DtError::api(format!("drive {ty}: task {task} partially failed"))
                    .with_code("partial_failed"),
                res,
            )),
            Ok(res) => Ok(res),
            Err(e) => Err(e.into()),
        };
        settle(r, v)
    }

    /// 重命名（dws `drive rename` → `doc/rename_document`）。执行前读 `drive/get_file_info`，
    /// 只去掉与当前扩展名完全匹配的一层后缀；dry_run 时不预读。
    pub async fn drive_rename(&self, node: &str, name: &str) -> ApiResult {
        const OP: &str = "doc/rename_document";
        let (node, mut new_name) = match (required(node, "node"), required(name, "name")) {
            (Ok(n), Ok(m)) => (n, m),
            (Err(e), _) | (_, Err(e)) => return Self::invalid_for(OP, e),
        };
        if !self.options().dry_run {
            let id = node_from_url(&node);
            let info = match self
                .caller()
                .call("drive", "get_file_info", json!({ "fileId": id }))
                .await
            {
                Ok(i) => i,
                Err(e) => {
                    return Self::invalid_for(
                        OP,
                        DtError {
                            message: format!("无法读取节点元数据，未执行重命名: {}", e.message),
                            ..e
                        },
                    )
                }
            };
            let Some(res) = info.get("result").and_then(Value::as_object) else {
                return Self::invalid_for(OP, DtError::api("节点元数据缺少 result，未执行重命名"));
            };
            new_name = rename_base(
                &new_name,
                &first_string(res, &["type", "nodeType", "fileType"]),
                &first_string(res, &["extension", "fileExtension", "ext"]),
            );
        }
        self.leaf_write(
            "driveRename",
            "doc",
            "rename_document",
            Ok(json!({ "nodeId": node, "newName": new_name })),
        )
        .await
    }

    /// 节点统计（dws `drive stats` → `drive/get_node_stats`）。只读。
    pub async fn drive_stats(&self, node: &str) -> ApiResult {
        self.read("drive", "get_node_stats", json!({ "nodeId": node }))
            .await
    }

    /// 存储配额（dws `drive quota` → `drive/get_storage_quota`）。`app` 与 `space` 互斥。只读。
    pub async fn drive_quota(&self, app: Option<&str>, space: Option<&str>) -> ApiResult {
        let (app, space) = (
            app.filter(|s| !s.is_empty()),
            space.filter(|s| !s.is_empty()),
        );
        if app.is_some() && space.is_some() {
            return Self::invalid_for("drive/get_storage_quota", verr("--app 与 --space 互斥"));
        }
        let mut a = Map::new();
        if let Some(v) = app {
            a.insert("appId".into(), json!(v));
        }
        if let Some(v) = space {
            a.insert("spaceId".into(), json!(v));
        }
        self.read("drive", "get_storage_quota", Value::Object(a))
            .await
    }

    /// 各应用存储用量（dws `drive quota apps` → `drive/list_storage_apps`）。只读。
    /// `order_by`：used-quota / standard-used-quota / exclusive-used-quota；`order`：asc / desc。
    pub async fn drive_quota_apps(
        &self,
        limit: Option<i64>,
        cursor: Option<&str>,
        order_by: Option<&str>,
        order: Option<&str>,
    ) -> ApiResult {
        const OP: &str = "drive/list_storage_apps";
        if let Some(l) = limit {
            if !(1..=50).contains(&l) {
                return Self::invalid_for(
                    OP,
                    verr(format!("--limit 值无效：{l}，必须为 1-50 之间的整数")),
                );
            }
        }
        let mapped = match order_by.filter(|s| !s.is_empty()) {
            None => None,
            Some("used-quota") => Some("usedQuota"),
            Some("standard-used-quota") => Some("standardUsedQuota"),
            Some("exclusive-used-quota") => Some("exclusiveUsedQuota"),
            Some(v) => {
                return Self::invalid_for(OP, verr(format!("--order-by 值无效：{v}，必须为 used-quota、standard-used-quota 或 exclusive-used-quota")))
            }
        };
        if let Some(v) = order.filter(|s| !s.is_empty() && *s != "asc" && *s != "desc") {
            return Self::invalid_for(OP, verr(format!("--order 值无效：{v}，必须为 asc 或 desc")));
        }
        let mut a = Map::new();
        a.insert("maxResults".into(), json!(limit.unwrap_or(20)));
        if let Some(c) = cursor.filter(|s| !s.is_empty()) {
            a.insert("nextToken".into(), json!(c));
        }
        if let Some(m) = mapped {
            a.insert("orderBy".into(), json!(m));
        }
        if let Some(v) = order.filter(|s| !s.is_empty()) {
            a.insert("order".into(), json!(v));
        }
        self.read("drive", "list_storage_apps", Value::Object(a))
            .await
    }

    /// 查询异步任务（dws `drive task get` → `drive/query_task`）。`task_type`：export | import | copy | move。只读。
    pub async fn drive_task_get(&self, task_type: &str, id: &str) -> ApiResult {
        const OP: &str = "drive/query_task";
        let r = async {
            let ty = required(task_type, "type")?;
            let id = required(id, "id")?;
            if !matches!(ty.as_str(), "export" | "import" | "copy" | "move") {
                return Err(verr(format!(
                    "不支持的任务类型: {ty}，当前支持: export|import|copy|move"
                ))
                .with_code("invalid_enum")
                .into());
            }
            Ok::<Value, Fail>(transfer::query_task(self.caller(), &id, &ty).await?)
        }
        .await;
        finish(OP, r)
    }

    /// 导出通用文档（dws `drive export`：`doc/submit_export_job` → 轮询 `drive/query_task` → 可选下载）。
    /// 未指定格式时按 `doc/get_document_info` 的扩展名推断（adoc→docx，axls→xlsx，appt→pptx，其余 docx）。
    /// `output` 为工作目录内路径；已存在目录时按导出文件名落盘。
    pub async fn drive_export(&self, o: DriveExportOptions) -> ApiResult {
        const OP: &str = "doc/submit_export_job";
        let node = match required(&o.node, "node") {
            Ok(n) => n,
            Err(e) => return Self::invalid_for(OP, e),
        };
        let explicit = some(&o.export_format).map(|f| {
            let f = f.to_lowercase();
            if f == "md" {
                "markdown".to_string()
            } else {
                f
            }
        });
        let ext_of = |f: &str| match f {
            "docx" => Some(".docx"),
            "xlsx" => Some(".xlsx"),
            "markdown" => Some(".md"),
            "pdf" => Some(".pdf"),
            "pptx" => Some(".pptx"),
            _ => None,
        };
        if let Some(f) = &explicit {
            if ext_of(f).is_none() {
                return Self::invalid_for(OP, verr(format!("不支持的导出格式: {f}")));
            }
        }
        if let Some(out) = some(&o.output) {
            if let Err(e) = files::validate_output(&out) {
                return Self::invalid_for(OP, e);
            }
        }
        let format = match explicit {
            Some(f) => f,
            None if self.options().dry_run => "docx".into(),
            None => {
                let ext = self
                    .caller()
                    .call("doc", "get_document_info", json!({ "nodeId": node }))
                    .await
                    .ok()
                    .map(|v| first_string(&unwrap_result(&v), &["extension"]).to_lowercase())
                    .unwrap_or_default();
                match ext.as_str() {
                    "axls" => "xlsx",
                    "appt" => "pptx",
                    _ => "docx",
                }
                .to_string()
            }
        };
        let file_ext = ext_of(&format).unwrap_or(".docx");
        let r = self
            .leaf_write(
                "driveExport",
                "doc",
                "submit_export_job",
                Ok(json!({ "nodeId": node, "exportFormat": format })),
            )
            .await;
        if !proceed(&r) {
            return r;
        }
        let v = async {
            let job = transfer::export_job_id(r.data.as_ref().unwrap_or(&Value::Null))?;
            if o.async_mode {
                return Ok(json!({ "id": job, "type": "export", "status": "PENDING", "message": "任务已提交，请稍后查询" }));
            }
            let (url, file_name) =
                transfer::poll_export(self.caller(), &job, o.poll_interval_ms).await?;
            let Some(out) = some(&o.output) else {
                return Ok(json!({ "success": true, "taskId": job, "downloadUrl": url }));
            };
            let cwd = &self.options().cwd;
            let mut target = out.clone();
            if files::safe_input_path(cwd, &out).is_ok_and(|p| p.is_dir()) {
                let mut name = files::safe_filename(file_name.trim());
                if name.is_empty() {
                    name = files::download_filename(&url, "");
                    if name == "download" {
                        name.clear();
                    }
                }
                let name = if name.is_empty() {
                    format!("drive-export-{job}{file_ext}")
                } else {
                    let p = std::path::Path::new(&name);
                    match p.extension().map(|e| format!(".{}", e.to_string_lossy())) {
                        None => format!("{name}{file_ext}"),
                        Some(e) if e.eq_ignore_ascii_case(file_ext) => name.clone(),
                        Some(e) => format!("{}{file_ext}", &name[..name.len() - e.len()]),
                    }
                };
                target = format!("{}/{name}", out.trim_end_matches(['/', '\\']));
            }
            let info = files::parse_download_info(&json!({ "resourceUrl": url }))?;
            let dest = files::resolve_output_path(cwd, &target, &url, true, "")?;
            files::download_atomically(&info, &dest, true)
                .await
                .map_err(|e| DtError {
                    message: format!("文件下载失败 (taskId={job}): {}", e.message),
                    ..e
                })?;
            Ok::<Value, Fail>(json!({ "success": true, "taskId": job,
                "outputPath": files::rel_path(cwd, &dest), "downloadUrl": url }))
        }
        .await;
        settle(r, v)
    }

    /// 查询导出任务（dws `drive export get` → `drive/query_task` type=export）。只读。
    pub async fn drive_export_get(&self, task_id: &str) -> ApiResult {
        self.drive_task_get("export", task_id).await
    }

    /// 创建快捷方式（dws `drive shortcut` → `drive/create_shortcut`）。
    pub async fn drive_shortcut(
        &self,
        node: &str,
        folder: Option<&str>,
        workspace: Option<&str>,
    ) -> ApiResult {
        let a = (|| {
            let mut a = json!({ "nodeId": required(node, "node")? });
            if let Some(f) = folder.filter(|s| !s.is_empty()) {
                validate_doc_folder(f)?;
                a["targetFolderId"] = json!(f);
            }
            if let Some(w) = workspace.filter(|s| !s.is_empty()) {
                a["workspaceId"] = json!(w);
            }
            Ok(a)
        })();
        self.leaf_write("driveShortcut", "drive", "create_shortcut", a)
            .await
    }

    fn perm_args(o: &DrivePermissionOptions, remove: bool) -> DtResult<Value> {
        let node = required(&o.node, "node")?;
        let users = o.users.clone().unwrap_or_default();
        let ms = o.members.clone().unwrap_or_default();
        let r = if remove {
            String::new()
        } else {
            o.role.clone().unwrap_or_default()
        };
        members_exclusive(ms.trim(), users.trim(), r.trim())?;
        let mut a = json!({ "nodeId": node });
        let members = members(ms.trim(), remove)?;
        if !members.is_empty() {
            a["members"] = json!(members);
            if !remove {
                if let Some(n) = o.notify {
                    a["notify"] = json!(n);
                }
            }
        } else {
            if !remove {
                let rr = required(&r, "role")?;
                a["roleId"] = json!(role(&rr));
            }
            a["userIds"] = json!(user_ids(&users)?);
        }
        if let Some(w) = some(&o.workspace) {
            a["workspaceId"] = json!(w);
        }
        Ok(a)
    }

    /// 添加协作者（dws `drive permission add` → `doc/add_permission`）。旧格式 `users` + `role`，新格式 `members`。
    pub async fn drive_permission_add(&self, o: DrivePermissionOptions) -> ApiResult {
        self.leaf_write(
            "drivePermissionAdd",
            "doc",
            "add_permission",
            Self::perm_args(&o, false),
        )
        .await
    }

    /// 修改协作者角色（dws `drive permission update` → `doc/update_permission`）。
    pub async fn drive_permission_update(&self, o: DrivePermissionOptions) -> ApiResult {
        self.leaf_write(
            "drivePermissionUpdate",
            "doc",
            "update_permission",
            Self::perm_args(&o, false),
        )
        .await
    }

    /// 移除协作者（dws `drive permission remove` → `doc/remove_permission`；`members` 只需 type / id）。
    pub async fn drive_permission_remove(&self, o: DrivePermissionOptions) -> ApiResult {
        self.leaf_write(
            "drivePermissionRemove",
            "doc",
            "remove_permission",
            Self::perm_args(&o, true),
        )
        .await
    }

    /// 协作者列表（dws `drive permission list` → `doc/list_permission`）。`limit` 1-50，`filter_role` 逗号分隔。只读。
    pub async fn drive_permission_list(
        &self,
        node: &str,
        limit: Option<i64>,
        filter_role: Option<&str>,
        next_token: Option<&str>,
        workspace: Option<&str>,
    ) -> ApiResult {
        let a = (|| {
            let mut a = json!({ "nodeId": required(node, "node")? });
            if let Some(s) = perm_page_size(limit)? {
                a["pageSize"] = json!(s);
            }
            if let Some(t) = next_token.filter(|s| !s.is_empty()) {
                a["nextToken"] = json!(t);
            }
            if let Some(f) = filter_role.filter(|s| !s.is_empty()) {
                a["filterRoleIds"] = json!(role_list(f));
            }
            if let Some(w) = workspace.filter(|s| !s.is_empty()) {
                a["workspaceId"] = json!(w);
            }
            Ok(a)
        })();
        match a {
            Ok(a) => self.read("doc", "list_permission", a).await,
            Err(e) => Self::invalid_for("doc/list_permission", e),
        }
    }

    /// 分享设置（dws `drive permission get-setting` → `drive/get_permission_setting`）。只读。
    pub async fn drive_permission_get_setting(&self, node: &str) -> ApiResult {
        self.read("drive", "get_permission_setting", json!({ "nodeId": node }))
            .await
    }

    /// 设置分享范围（dws `drive permission set-share-scope` → `drive/set_share_scope`）。
    /// 档位决定适用参数：PRIVATE 无其他参数；ORGANIZATION 用 role / partner / can_search / can_recommend；
    /// PUBLIC 用 role / password / expire_days。dry_run 预览里密码打码。
    pub async fn drive_permission_set_share_scope(&self, o: DriveShareScopeOptions) -> ApiResult {
        let a = (|| {
            let node = required(&o.node, "node")?;
            let vis = o.visibility.trim();
            if !matches!(vis, "PRIVATE" | "ORGANIZATION" | "PUBLIC") {
                return Err(verr("--visibility 只能是 PRIVATE / ORGANIZATION / PUBLIC"));
            }
            if let Some(r) = some(&o.role) {
                if !matches!(r.as_str(), "READER" | "DOWNLOADER" | "EDITOR") {
                    return Err(verr("--role 只能是 READER / DOWNLOADER / EDITOR"));
                }
            }
            let set: Vec<(&str, bool)> = vec![
                ("role", o.role.is_some()),
                ("partner", o.partner.is_some()),
                ("can-search", o.can_search.is_some()),
                ("can-recommend", o.can_recommend.is_some()),
                ("password", o.password.is_some()),
                ("expire-days", o.expire_days.is_some()),
            ];
            let bad = |names: &[&str]| {
                set.iter()
                    .find(|(n, on)| *on && names.contains(n))
                    .map(|x| x.0)
            };
            match vis {
                "PRIVATE" => {
                    if let Some(f) = bad(&[
                        "role",
                        "partner",
                        "can-search",
                        "can-recommend",
                        "password",
                        "expire-days",
                    ]) {
                        return Err(verr(format!(
                            "PRIVATE 档位不适用 --{f}：仅协作者可访问，无需其他参数"
                        )));
                    }
                }
                "ORGANIZATION" => {
                    if let Some(f) = bad(&["password", "expire-days"]) {
                        return Err(verr(format!("ORGANIZATION（企业内公开）档位不适用 --{f}：密码保护与有效期仅互联网公开（PUBLIC）支持")));
                    }
                }
                _ => {
                    if let Some(f) = bad(&["partner", "can-search", "can-recommend"]) {
                        return Err(verr(format!("PUBLIC（互联网公开）档位不适用 --{f}：合作伙伴（外包）/组织内搜索/推荐仅企业内公开（ORGANIZATION）支持")));
                    }
                }
            }
            if o.expire_days.is_some_and(|d| d < 0) {
                return Err(verr(
                    "--expire-days 不能为负数，请传入正整数（如 7）或 0（表示永久有效）",
                ));
            }
            if let Some(p) = o.password.as_deref().filter(|p| !p.is_empty()) {
                if p.len() != 4 || !p.bytes().all(|b| b.is_ascii_alphanumeric()) {
                    return Err(verr(
                        "互联网公开访问密码必须为4位英文字母或数字（如 ab12、1234、abcd）",
                    ));
                }
            }
            let mut a = json!({ "nodeId": node, "targetVisibility": vis });
            if let Some(r) = some(&o.role) {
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
            match o.password.as_deref() {
                Some("") => a["requirePassword"] = json!(false),
                Some(p) => {
                    a["requirePassword"] = json!(true);
                    a["password"] = json!(p);
                }
                None => {}
            }
            if let Some(d) = o.expire_days {
                a["expireDays"] = json!(d);
            }
            Ok(a)
        })();
        let to = a
            .as_ref()
            .ok()
            .map(|a| json!({ "nodeId": a["nodeId"], "targetVisibility": a["targetVisibility"] }));
        let mut r = self
            .write(
                WriteMeta::new("driveSetShareScope").to(to.unwrap_or(Value::Null)),
                "drive",
                "set_share_scope",
                a,
            )
            .await;
        if r.dry_run {
            if let Some(p) = r.arguments.as_mut().and_then(|a| a.get_mut("password")) {
                *p = json!("***");
            }
        }
        r
    }

    /// 转交所有者（dws `drive permission transfer-owner` → `doc/transfer_owner`）。`node` 与 `workspace` 二选一。
    /// `reserve_role`：MANAGER / EDITOR / DOWNLOADER / READER / NONE。
    pub async fn drive_permission_transfer_owner(
        &self,
        node: Option<&str>,
        workspace: Option<&str>,
        new_owner: &str,
        reserve_role: Option<&str>,
        recursive: Option<bool>,
    ) -> ApiResult {
        let a = (|| {
            let node = node.filter(|s| !s.is_empty());
            let ws = workspace.filter(|s| !s.is_empty());
            match (node, ws) {
                (None, None) => return Err(verr("--node or --workspace is required")),
                (Some(_), Some(_)) => {
                    return Err(verr(
                        "--node and --workspace are mutually exclusive; specify exactly one",
                    ))
                }
                _ => {}
            }
            let mut a = json!({ "newOwnerId": required(new_owner, "new-owner")? });
            match node {
                Some(n) => a["nodeId"] = json!(n),
                None => a["workspaceId"] = json!(ws),
            }
            if let Some(r) = reserve_role.filter(|s| !s.is_empty()) {
                a["reserveOldOwnerRole"] = json!(r);
            }
            if let Some(r) = recursive {
                a["recursiveChange"] = json!(r);
            }
            Ok(a)
        })();
        self.leaf_write("driveTransferOwner", "doc", "transfer_owner", a)
            .await
    }

    /// 权限申请信息（dws `drive permission apply-info` → `drive/query_permission_apply_info`）。只读。
    pub async fn drive_permission_apply_info(&self, node: &str) -> ApiResult {
        self.read(
            "drive",
            "query_permission_apply_info",
            json!({ "nodeId": node }),
        )
        .await
    }

    /// 申请权限（dws `drive permission apply` → `drive/apply_permission`）。
    /// `role`：EDITOR / DOWNLOADER / READER；`users` 为审批人；`notify_mode`：DEFAULT / MSG_ACCOUNT / SINGLE_CHAT。
    pub async fn drive_permission_apply(
        &self,
        node: &str,
        role_id: &str,
        users: &str,
        notify_mode: Option<&str>,
        reason: Option<&str>,
    ) -> ApiResult {
        let a = (|| {
            let node = required(node, "node")?;
            let r = required(role_id, "role")?;
            let mut a =
                json!({ "nodeId": node, "roleId": role(&r), "receivers": user_ids(users)? });
            if let Some(m) = notify_mode.filter(|s| !s.is_empty()) {
                a["notifyMode"] = json!(m);
            }
            if let Some(m) = reason.filter(|s| !s.is_empty()) {
                a["reason"] = json!(m);
            }
            Ok(a)
        })();
        self.leaf_write("drivePermissionApply", "drive", "apply_permission", a)
            .await
    }

    /// 回收站列表（dws `drive recycle list` → `drive/list_recycle_items`）。只读。
    pub async fn drive_recycle_list(
        &self,
        space_id: Option<&str>,
        limit: Option<i64>,
        cursor: Option<&str>,
    ) -> ApiResult {
        let mut a = Map::new();
        if let Some(s) = space_id.filter(|s| !s.is_empty()) {
            a.insert("spaceId".into(), json!(s));
        }
        if let Some(l) = limit.filter(|l| *l > 0) {
            a.insert("maxResults".into(), json!(l));
        }
        if let Some(c) = cursor.filter(|s| !s.is_empty()) {
            a.insert("nextCursor".into(), json!(c));
        }
        self.read("drive", "list_recycle_items", Value::Object(a))
            .await
    }

    /// 恢复回收项（dws `drive recycle restore` → `drive/restore_recycle_item`）。
    pub async fn drive_recycle_restore(&self, id: &str) -> ApiResult {
        let a = required(id, "id").map(|i| json!({ "recycleItemId": i }));
        self.leaf_write("driveRecycleRestore", "drive", "restore_recycle_item", a)
            .await
    }

    /// 在文档空间建文件夹（dws `drive folder create`，已废弃 → `doc/create_folder`）。
    pub async fn drive_folder_create(
        &self,
        name: &str,
        folder: Option<&str>,
        workspace: Option<&str>,
    ) -> ApiResult {
        let a = (|| {
            let mut a = json!({ "name": required(name, "name")? });
            if let Some(f) = folder.filter(|s| !s.is_empty()) {
                a["folderId"] = json!(f);
            }
            if let Some(w) = workspace.filter(|s| !s.is_empty()) {
                a["workspaceId"] = json!(w);
            }
            Ok(a)
        })();
        self.leaf_write("driveFolderCreate", "doc", "create_folder", a)
            .await
    }

    /// 设置互联网公开（dws `drive publish set` → `drive/set_file_publish` published=true）。
    /// `password`：Some("") 清除，Some(非空) 设置；`expire_days`：0=永久。
    pub async fn drive_publish_set(
        &self,
        node: &str,
        permission: Option<&str>,
        password: Option<&str>,
        expire_days: Option<i64>,
    ) -> ApiResult {
        let mut a = json!({ "fileId": node, "published": true });
        if let Some(p) = permission.filter(|s| !s.is_empty()) {
            a["publishPermission"] = json!(p);
        }
        match password {
            Some("") => a["requirePassword"] = json!(false),
            Some(p) => {
                a["requirePassword"] = json!(true);
                a["password"] = json!(p);
            }
            None => {}
        }
        if let Some(d) = expire_days {
            a["expireDays"] = json!(d);
        }
        let mut r = self
            .write(
                WriteMeta::new("drivePublishSet").to(json!({ "fileId": node })),
                "drive",
                "set_file_publish",
                Ok(a),
            )
            .await;
        if r.dry_run {
            if let Some(p) = r.arguments.as_mut().and_then(|a| a.get_mut("password")) {
                *p = json!("***");
            }
        }
        r
    }

    /// 关闭互联网公开（dws `drive publish unset` → `drive/set_file_publish` published=false）。
    pub async fn drive_publish_unset(&self, node: &str) -> ApiResult {
        self.leaf_write(
            "drivePublishUnset",
            "drive",
            "set_file_publish",
            Ok(json!({ "fileId": node, "published": false })),
        )
        .await
    }

    /// 互联网公开状态（dws `drive publish get` → `drive/get_file_publish_status`）。只读。
    pub async fn drive_publish_get(&self, node: &str) -> ApiResult {
        match required(node, "node") {
            Ok(n) => {
                self.read("drive", "get_file_publish_status", json!({ "fileId": n }))
                    .await
            }
            Err(e) => Self::invalid_for("drive/get_file_publish_status", e),
        }
    }

    /// 最近文档（dws `drive recent` → `doc/get_recent_list`）。只读。
    pub async fn drive_recent(&self, o: DriveRecentOptions) -> ApiResult {
        let mut a = Map::new();
        if !o.file_types.is_empty() {
            a.insert("fileTypes".into(), json!(o.file_types));
        }
        if !o.operate_type.is_empty() {
            a.insert("operateTypes".into(), json!(o.operate_type));
        }
        if let Some(c) = o.creator_type.filter(|c| *c >= 0) {
            a.insert("creatorType".into(), json!(c));
        }
        if !o.org_ids.is_empty() {
            a.insert("resourceOrgIds".into(), json!(o.org_ids));
        }
        if let Some(l) = o.limit.filter(|l| *l > 0) {
            a.insert("maxResults".into(), json!(l));
        }
        if let Some(c) = some(&o.cursor) {
            a.insert("nextToken".into(), json!(c));
        }
        self.read("doc", "get_recent_list", Value::Object(a)).await
    }

    /// 收藏（dws `drive star add` → `drive/mark_star`）。
    pub async fn drive_star_add(&self, node: &str) -> ApiResult {
        let a = required(node, "node").map(|n| json!({ "nodeId": n }));
        self.leaf_write("driveStarAdd", "drive", "mark_star", a)
            .await
    }

    /// 取消收藏（dws `drive star remove` → `drive/unmark_star`）。
    pub async fn drive_star_remove(&self, node: &str) -> ApiResult {
        let a = required(node, "node").map(|n| json!({ "nodeId": n }));
        self.leaf_write("driveStarRemove", "drive", "unmark_star", a)
            .await
    }

    /// 收藏列表（dws `drive star list` → `drive/get_star_list`）。只读。
    pub async fn drive_star_list(&self, o: DriveStarListOptions) -> ApiResult {
        let mut a = Map::new();
        if let Some(l) = o.limit.filter(|l| *l > 0) {
            a.insert("limit".into(), json!(l));
        }
        if let Some(c) = some(&o.cursor) {
            a.insert("cursor".into(), json!(c));
        }
        if let Some(v) = some(&o.order_by) {
            a.insert("orderBy".into(), json!(v));
        }
        if let Some(v) = some(&o.sort) {
            a.insert("sortType".into(), json!(v));
        }
        if !o.resource_types.is_empty() {
            a.insert("supportResourceTypes".into(), json!(o.resource_types));
        }
        if !o.content_types.is_empty() {
            a.insert("contentTypes".into(), json!(o.content_types));
        }
        self.read("drive", "get_star_list", Value::Object(a)).await
    }

    /// 封面（dws `drive cover` → `drive/get_cover`）。只读。
    pub async fn drive_cover(&self, node: &str) -> ApiResult {
        self.read("drive", "get_cover", json!({ "nodeId": node }))
            .await
    }

    /// 回滚到历史版本（dws `drive revert` → `drive/revert_file_version`）。`version` 必须为正整数。
    pub async fn drive_revert(&self, node: &str, version: i64) -> ApiResult {
        let a = (|| {
            let n = required(node, "node")?;
            if version <= 0 {
                return Err(verr(
                    "flag --version is required and must be a positive integer",
                ));
            }
            Ok(json!({ "nodeId": n, "version": version }))
        })();
        self.leaf_write("driveRevert", "drive", "revert_file_version", a)
            .await
    }
}

/// dws `emitDriveDepthResult`。
fn emit_depth(
    mut items: Vec<Value>,
    errs: Vec<Value>,
    truncated: bool,
    pattern: &str,
    latest: i64,
    req_depth: i64,
    filter: &ListFilter,
) -> Value {
    if !pattern.is_empty() {
        items.retain(|it| name_matches(&item_name(it), pattern));
    }
    if filter.active() {
        items.retain(|it| {
            let folder = is_any_folder(it);
            if filter.node_type == "folder" && !folder {
                return false;
            }
            if filter.node_type == "file" && folder {
                return false;
            }
            if filter.start.is_some() || filter.end.is_some() {
                let ts = it["sortTime"].as_i64().unwrap_or(0);
                if ts <= 0
                    || filter.start.is_some_and(|s| ts < s)
                    || filter.end.is_some_and(|e| ts > e)
                {
                    return false;
                }
            }
            true
        });
    }
    let rel = |v: &Value| v["rel_path"].as_str().unwrap_or_default().to_string();
    if latest > 0 {
        let folders_only = filter.node_type == "folder";
        items.retain(|it| is_any_folder(it) == folders_only);
        items.sort_by(|a, b| {
            let (ta, tb) = (
                a["sortTime"].as_i64().unwrap_or(0),
                b["sortTime"].as_i64().unwrap_or(0),
            );
            tb.cmp(&ta)
                .then_with(|| rel(a).cmp(&rel(b)))
                .then_with(|| item_id(a).cmp(&item_id(b)))
        });
        items.truncate(latest as usize);
    } else {
        items.sort_by(|a, b| {
            rel(a)
                .cmp(&rel(b))
                .then_with(|| item_id(a).cmp(&item_id(b)))
        });
    }
    let max_depth = items
        .iter()
        .filter_map(|i| i["depth"].as_i64())
        .max()
        .unwrap_or(0);
    let strip = (latest > 0 || filter.active()) && req_depth == 1;
    for it in items.iter_mut() {
        if let Some(m) = it.as_object_mut() {
            m.remove("sortTime");
            if strip {
                m.remove("depth");
                m.remove("parentId");
                m.remove("rel_path");
            }
        }
    }
    json!({ "items": items, "maxDepth": max_depth, "truncated": truncated, "errors": errs })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns() {
        assert!(name_matches("周报-日报.docx", "日报"));
        assert!(name_matches("a.docx", "*.docx"));
        assert!(!name_matches("a.pdf", "*.docx"));
        assert!(name_matches("b1", "b[0-9]"));
        assert!(!name_matches("bx", "b[!x]"));
        assert!(name_matches("abc", "a?c"));
        assert_eq!(rename_base("报告.PDF", "file", "pdf"), "报告");
        assert_eq!(rename_base("报告.pdf", "folder", "pdf"), "报告.pdf");
        assert_eq!(
            node_from_url("https://alidocs.dingtalk.com/i/nodes/abc?x=1"),
            "abc"
        );
        assert!(parse_list_time("start", "7d").is_ok());
        assert!(parse_list_time("start", "1773100800000").is_err());
        assert!(parse_list_time("start", "2026-08-01").is_ok());
        // 中文结尾不能 panic，只返回格式错误；超大数值不能溢出
        for s in ["3天", "昨天", "2026年", "天", "9223372036854775807w", "-1d", "0h"] {
            assert!(parse_list_time("start", s).is_err(), "{s}");
        }
    }
}
