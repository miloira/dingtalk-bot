//! 正文读写：创建、读取、聚合检查、更新（整篇 / 块级 / 替换 / 复制）、恢复点更新、原子块操作、草稿检查。
use serde_json::{json, Map, Value};

use super::*;
use crate::bot::ApiResult;
use crate::dingtalk::{DtError, DtResult};
use crate::products::oa::common::verr;

/* ------------------------------------------------------------------ */
/* 选项                                                                */
/* ------------------------------------------------------------------ */

/// `create_doc` / `create_doc_with_media` 选项（`doc +create` / `doc +create-with-media`）。
#[derive(Debug, Clone, Default)]
pub struct DocCreateOptions {
    /// 新文档名称；省略时从 Markdown 首个一级标题提取，否则“未命名文档”
    pub name: Option<String>,
    /// 初始内容：字面量，或 `@工作目录相对路径`
    pub content: Option<String>,
    /// 内容格式：markdown（默认）/ jsonml
    pub doc_format: Option<String>,
    /// 目标文档文件夹 ID
    pub folder: Option<String>,
    /// 目标知识库 ID
    pub workspace: Option<String>,
    /// 仅 `create_doc_with_media`：1-20 个工作目录内非空普通文件的相对路径，按顺序追加到正文末尾
    pub media_files: Vec<String>,
}

/// `get_content` 选项（`doc +fetch`）。`node` 与 `query` 必须且只能提供一个。
#[derive(Debug, Clone, Default)]
pub struct DocFetchOptions {
    /// 文档 ID 或 URL
    pub node: Option<String>,
    /// 文档标题或关键词；跨页唯一解析后读取
    pub query: Option<String>,
    /// 输出细节：simple（默认，Markdown）/ with-ids / full（JSONML）
    pub detail: Option<String>,
    /// 读取范围：full（默认）/ outline / range / section / keyword / tags / chapter
    pub scope: Option<String>,
    /// range / section / chapter 起始块 ID
    pub start_block_id: Option<String>,
    /// range 结束块 ID
    pub end_block_id: Option<String>,
    /// keyword 范围搜索词（支持 `foo|bar`）
    pub keyword: Option<String>,
    /// tags 范围的 JSONML tag
    pub tags: Vec<String>,
    /// 关键词命中前的上下文（字符数，blocks 模式为块数）
    pub context_before: Option<i64>,
    /// 关键词命中后的上下文
    pub context_after: Option<i64>,
    /// 上下文单位：characters（默认）/ blocks
    pub context_unit: Option<String>,
    /// keyword+blocks 模式使用正则
    pub regex: bool,
    /// outline / section 最大深度
    pub max_depth: Option<i64>,
    /// 互联网公开文档的访问密码
    pub password: Option<String>,
    /// 读取指定历史版本（0 表示初始版本）
    pub version: Option<i64>,
    /// 不支持（编辑版本号不是历史版本号）；传了会报参数错误
    pub revision: Option<i64>,
    /// 同时读取全文评论（自动翻页，最多 1000 条）
    pub include_comments: bool,
}

/// `inspect_doc` 选项（`doc +inspect`）。
#[derive(Debug, Clone, Default)]
pub struct DocInspectOptions {
    /// 文档 ID 或 URL（必填）
    pub node: String,
    /// 附带封面和背景
    pub include_style: bool,
    /// 附带权限列表
    pub include_permissions: bool,
    /// 附带最近历史版本
    pub include_history: bool,
    /// 附带正文媒体列表
    pub include_media: bool,
    /// 附带评论列表
    pub include_comments: bool,
}

/// `update_content` 选项（`doc +update`）。
#[derive(Debug, Clone, Default)]
pub struct DocUpdateOptions {
    /// 文档 ID 或 URL（必填）
    pub node: String,
    /// 更新动作：append / overwrite / block_insert_before / block_insert_after / block_replace /
    /// block_delete / str_replace / block_copy_insert_after
    pub command: String,
    /// 内容：字面量或 `@工作目录相对路径`
    pub content: Option<String>,
    /// 内容格式：markdown（默认）/ jsonml
    pub doc_format: Option<String>,
    /// 目标或源 block ID；block_delete 支持逗号分隔（≤50），block_copy_insert_after 支持多源（≤20）
    pub block_id: Option<String>,
    /// 插入位置参考 block ID（block_insert_after / block_copy_insert_after）
    pub after_block_id: Option<String>,
    /// 向前插入的参考 block ID（block_insert_before）
    pub before_block_id: Option<String>,
    /// 插入为 1-6 级标题（仅 Markdown 的 block_insert_before/after）
    pub heading_level: Option<i64>,
    /// str_replace 原文字
    pub old: Option<String>,
    /// str_replace 新文字（必须显式提供，可为空串）
    pub new: Option<String>,
    /// 仅 overwrite + jsonml：服务端 revision 条件写
    pub expected_revision: Option<i64>,
    /// block_delete / block_replace 顶层范围起点
    pub start_block_id: Option<String>,
    /// block_delete / block_replace 顶层范围终点（含）
    pub end_block_id: Option<String>,
    /// 允许全文覆盖使本人待处理建议失效（仅 overwrite）
    pub force: bool,
    /// 请求服务端建议模式（仅块插入 / 替换）
    pub suggestion: bool,
    /// block_copy_insert_after 的逗号分隔源 ID；与 block_id 同时提供须相同
    pub src_block_ids: Option<String>,
}

/// `update_content_with_checkpoint` 选项（`doc +checkpoint-update`）。
#[derive(Debug, Clone, Default)]
pub struct DocCheckpointUpdateOptions {
    /// 文档 ID 或 URL（必填）
    pub node: String,
    /// 更新模式：append（默认）/ overwrite
    pub mode: Option<String>,
    /// Markdown 内容（必填）：字面量或 `@工作目录相对路径`
    pub content: String,
    /// 仅全文覆盖：允许使本人待处理建议失效
    pub force: bool,
}

/// `list_blocks` 选项（`doc block list`）。
#[derive(Debug, Clone, Default)]
pub struct DocBlockListOptions {
    /// 文档 ID 或 URL（必填）
    pub node: String,
    /// 起始位置
    pub start_index: Option<i64>,
    /// 结束位置
    pub end_index: Option<i64>,
    /// 按块类型过滤（如 heading）
    pub block_type: Option<String>,
    /// 返回格式：element / jsonml
    pub content_format: Option<String>,
    /// 只查指定块
    pub block_id: Option<String>,
}

/// `insert_block` 选项（`doc block insert`）。
#[derive(Debug, Clone, Default)]
pub struct DocBlockInsertOptions {
    /// 文档 ID 或 URL（必填）
    pub node: String,
    /// 块元素 JSON（element 格式），或 `content_format=jsonml` 时的单个 JSONML 节点
    pub element: Option<String>,
    /// 快捷段落文本；`content_format=markdown` 时为 Markdown 内容
    pub content: Option<String>,
    /// 快捷标题文本
    pub heading: Option<String>,
    /// 标题级别 1-6（越界按 1）
    pub level: Option<i64>,
    /// 内容格式：element（默认）/ jsonml / markdown
    pub content_format: Option<String>,
    /// JSONML 节点序列（`[[...],[...]]`）
    pub jsonml_nodes: Option<String>,
    /// 参考块 ID
    pub ref_block: Option<String>,
    /// 相对参考块的位置：before / after
    pub where_: Option<String>,
    /// 顶层插入索引
    pub index: Option<i64>,
    /// 请求服务端建议模式
    pub suggestion: bool,
}

/// `update_block` 选项（`doc block update`）。`block_id` 与成对的 `start/end_block_id` 二选一。
#[derive(Debug, Clone, Default)]
pub struct DocBlockUpdateOptions {
    /// 文档 ID 或 URL（必填）
    pub node: String,
    /// 目标块 ID
    pub block_id: Option<String>,
    /// 顶层闭区间起点
    pub start_block_id: Option<String>,
    /// 顶层闭区间终点
    pub end_block_id: Option<String>,
    /// 块元素 JSON（element 格式），或 `content_format=jsonml` 时的单个 JSONML 节点
    pub element: Option<String>,
    /// 快捷段落文本；`content_format=markdown` 时为 Markdown 内容
    pub content: Option<String>,
    /// 快捷标题文本
    pub heading: Option<String>,
    /// 标题级别 1-6
    pub level: Option<i64>,
    /// 内容格式：element（默认）/ jsonml / markdown
    pub content_format: Option<String>,
    /// JSONML 节点序列
    pub jsonml_nodes: Option<String>,
    /// 请求服务端建议模式
    pub suggestion: bool,
}

/// `prepare_script` 选项（`doc +script`）。
#[derive(Debug, Clone, Default)]
pub struct DocScriptOptions {
    /// 本地动作：init-draft（在工作目录下建独立草稿目录）/ parse（只检查内容）
    pub command: String,
    /// parse：待检查内容（字面量或 `@相对路径`）；与 node 互斥
    pub content: Option<String>,
    /// parse：读取在线文档检查；与 content 互斥
    pub node: Option<String>,
    /// 格式：markdown（默认）/ jsonml
    pub doc_format: Option<String>,
    /// 最少字数（0 不限制）
    pub min_words: Option<i64>,
    /// 最多字数（0 不限制）
    pub max_words: Option<i64>,
    /// 要求至少出现一次的块类型（如 heading,paragraph,table 或 h1,p,table）
    pub required_blocks: Vec<String>,
}

fn doc_format(v: &Option<String>) -> DtResult<String> {
    let f = opt(v);
    let f = if f.is_empty() {
        "markdown".to_string()
    } else {
        f
    };
    if f != "markdown" && f != "jsonml" {
        return Err(verr("--doc-format 必须是 markdown 或 jsonml"));
    }
    Ok(f)
}

fn enum_or(v: &Option<String>, default: &str, allowed: &[&str], flag: &str) -> DtResult<String> {
    let s = opt(v);
    let s = if s.is_empty() { default.to_string() } else { s };
    if !allowed.contains(&s.as_str()) {
        return Err(verr(format!(
            "--{flag} 必须是 {} 之一",
            allowed.join(" / ")
        )));
    }
    Ok(s)
}

/* ------------------------------------------------------------------ */
/* 关键词 / 章节投影                                                   */
/* ------------------------------------------------------------------ */

/// dws `projectKeywordMatches`：字符上下文（默认前 80 后 120）。
fn project_keyword_matches(data: &Value, raw_query: &str, before: i64, after: i64) -> Value {
    let queries: Vec<String> = raw_query
        .split('|')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let before = if before <= 0 { 80 } else { before as usize };
    let after = if after <= 0 { 120 } else { after as usize };
    let mut matches = Vec::new();
    // dws foldRunes：逐字符 unicode.ToLower（长度不变）
    let fold = |c: char| c.to_lowercase().next().unwrap_or(c);
    let add = |text: &str, block_id: &str, matches: &mut Vec<Value>| {
        let runes: Vec<char> = text.chars().collect();
        let folded: Vec<char> = runes.iter().map(|c| fold(*c)).collect();
        for q in &queries {
            let fq: Vec<char> = q.chars().map(fold).collect();
            if fq.is_empty() || fq.len() > folded.len() {
                continue;
            }
            let Some(idx) =
                (0..=folded.len() - fq.len()).find(|&i| folded[i..i + fq.len()] == fq[..])
            else {
                continue;
            };
            let start = idx.saturating_sub(before);
            let end = (idx + fq.len() + after).min(runes.len());
            let start = start.min(runes.len());
            matches.push(json!({
                "blockId": block_id, "topBlockId": block_id, "parentBlockPath": [],
                "content": runes[start..end.max(start)].iter().collect::<String>(),
                "truncated": start > 0 || end < runes.len(),
            }));
            return;
        }
    };
    fn walk(v: &Value, inherited: &str, add: &mut dyn FnMut(&str, &str)) {
        match v {
            Value::Object(m) => {
                let id = block_identity(m, inherited);
                for (k, c) in m {
                    if k == "jsonml" {
                        if let Some(s) = c.as_str() {
                            if let Ok(d) = serde_json::from_str::<Value>(s) {
                                walk(&d, &id, add);
                                continue;
                            }
                        }
                    }
                    if k == "text" {
                        if let Some(s) = c.as_str() {
                            add(s, &id);
                            continue;
                        }
                    }
                    walk(c, &id, add);
                }
            }
            Value::Array(a) => {
                let mut id = inherited.to_string();
                let mut start = 0;
                if a.len() >= 2 && a[0].is_string() {
                    start = 2;
                    if let Some(attrs) = a[1].as_object() {
                        id = block_identity(attrs, &id);
                    }
                }
                for c in a.iter().skip(start) {
                    walk(c, &id, add);
                }
            }
            Value::String(s) => add(s, inherited),
            _ => {}
        }
    }
    walk(data, "", &mut |text, id| add(text, id, &mut matches));
    json!({ "count": matches.len(), "matches": matches })
}

fn heading_level_of(v: &Value) -> usize {
    let Some(b) = v.as_array().filter(|b| b.len() >= 2) else {
        return 0;
    };
    let tag = b[0].as_str().unwrap_or_default();
    if tag.len() == 2 && tag.starts_with('h') {
        if let Ok(n) = tag[1..].parse::<usize>() {
            if (1..=6).contains(&n) {
                return n;
            }
        }
    }
    0
}

/// dws `selectDocChapter`：从标题块到下一个同级 / 更高级标题，前后再扩 before/after 个顶层块。
fn select_chapter(data: &Value, start_id: &str, before: i64, after: i64) -> DtResult<Value> {
    let blocks = document_top_blocks(data)?;
    let start = blocks
        .iter()
        .position(|b| b.as_array().map(|a| jsonml_identity(a)).unwrap_or_default() == start_id)
        .ok_or_else(|| verr("章节标题block ID未找到"))?;
    let level = heading_level_of(&blocks[start]);
    if level == 0 {
        return Err(verr("chapter起点必须是标题块"));
    }
    let mut end = start + 1;
    while end < blocks.len() {
        let l = heading_level_of(&blocks[end]);
        if l > 0 && l <= level {
            break;
        }
        end += 1;
    }
    let lo = start.saturating_sub(before.max(0) as usize);
    let hi = (end + after.max(0) as usize).min(blocks.len());
    let mut fragment = vec![
        json!("fragment"),
        json!({ "scope": "chapter", "startBlockId": start_id }),
    ];
    fragment.extend(blocks[lo..hi].iter().cloned());
    let mut out = data.as_object().cloned().unwrap_or_default();
    out.insert("jsonml".into(), json!(Value::Array(fragment).to_string()));
    out.insert("selectedBlockCount".into(), json!(hi - lo));
    Ok(Value::Object(out))
}

/// dws `projectKeywordBlocks`：按相邻顶层块给上下文。
fn project_keyword_blocks(
    data: &Value,
    query: &str,
    use_regex: bool,
    before: i64,
    after: i64,
) -> DtResult<Value> {
    let blocks = document_top_blocks(data)?;
    let rx = if use_regex {
        Some(
            regex::Regex::new(&format!("(?i){query}"))
                .map_err(|e| verr(format!("无效正则: {e}")))?,
        )
    } else {
        None
    };
    let parts: Vec<String> = query
        .split('|')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect();
    let mut matches = Vec::new();
    for (i, b) in blocks.iter().enumerate() {
        let text = jsonml_plain_text(b);
        let hit = match &rx {
            Some(r) => r.is_match(&text),
            None => {
                let low = text.to_lowercase();
                parts.iter().any(|p| low.contains(p.as_str()))
            }
        };
        if !hit {
            continue;
        }
        let lo = i.saturating_sub(before.max(0) as usize);
        let hi = (i + after.max(0) as usize + 1).min(blocks.len());
        let id = b.as_array().map(|a| jsonml_identity(a)).unwrap_or_default();
        matches.push(json!({
            "blockId": id, "content": text, "contextBlocks": blocks[lo..hi].to_vec(), "contextUnit": "blocks",
        }));
    }
    Ok(json!({ "matches": matches, "count": matches.len(), "contextUnit": "blocks" }))
}

/// dws `findDocCommentItems`。
pub(super) fn find_comment_items(data: &Value) -> Option<Vec<Value>> {
    let m = data.as_object()?;
    for k in ["commentList", "comments", "items", "list"] {
        if let Some(a) = m.get(k).and_then(Value::as_array) {
            return Some(a.clone());
        }
    }
    ["data", "result"].iter().find_map(|w| {
        m.get(*w)
            .filter(|x| x.is_object())
            .and_then(find_comment_items)
    })
}

fn project_complete_comments(data: &Value) -> DtResult<Vec<Value>> {
    let raw = find_comment_items(data)
        .ok_or_else(|| DtError::api("评论响应缺少显式列表，不能视作零评论"))?;
    let rows: Vec<Value> = raw.iter().filter(|r| r.is_object()).cloned().collect();
    if rows.len() != raw.len() {
        return Err(DtError::api("评论列表含无法识别的项"));
    }
    if rows
        .iter()
        .any(|r| nested_string(r, &["commentKey"]).is_empty())
    {
        return Err(DtError::api("评论缺少稳定commentKey"));
    }
    Ok(rows)
}

/* ------------------------------------------------------------------ */
/* 方法                                                                */
/* ------------------------------------------------------------------ */

impl crate::products::DocApi<'_> {
    /// dws `docresolver.Resolve`：`node` 直接作为目标；`query` 跨页搜索后唯一解析（精确标题优先）。
    pub(super) async fn doc_resolve_target(&self, node: &str, query: &str) -> R<Value> {
        let (node, query) = (node.trim(), query.trim());
        if node.is_empty() == query.is_empty() {
            return Err(fail_with(
                verr("文档目标必须且只能提供一个：--node 或 --query")
                    .with_code("document_target_invalid"),
                json!({ "stage": "target_resolution" }),
            ));
        }
        if !node.is_empty() {
            return Ok(json!({ "canonicalId": node, "product": "doc" }));
        }
        let mut cursor = String::new();
        let mut seen = std::collections::HashSet::new();
        let mut all: Vec<Value> = Vec::new();
        let incomplete = |all: &[Value], cause: String| {
            fail_with(
                DtError::api("无法证明文档搜索候选完整，已停止目标解析")
                    .with_code("document_target_incomplete"),
                json!({ "contractVersion": "doc.target.v1", "status": "incomplete", "query": query,
                        "complete": false, "cause": cause, "candidates": dedupe_candidates(all) }),
            )
        };
        let mut done = false;
        for _ in 0..40 {
            let mut params = json!({ "keyword": query, "pageSize": 30 });
            if !cursor.is_empty() {
                params["pageToken"] = json!(cursor);
            }
            let data = self.doc_rcall(P, "search_documents", params).await?;
            let rows = extract_rows(&data);
            all.extend(extract_candidates(&rows));
            let (has, known, next) = page_state(&data);
            if known && !has {
                done = true;
                break;
            }
            if !known && next.is_empty() {
                if rows.len() < 30 {
                    done = true;
                    break;
                }
                return Err(incomplete(
                    &all,
                    "搜索返回满页结果但没有结束标记或下一页游标".into(),
                ));
            }
            if next.is_empty() {
                return Err(incomplete(
                    &all,
                    "搜索声明仍有更多结果但缺少下一页游标".into(),
                ));
            }
            if next == cursor || !seen.insert(next.clone()) {
                return Err(incomplete(&all, format!("搜索分页游标停滞在 {next:?}")));
            }
            cursor = next;
        }
        if !done {
            return Err(incomplete(&all, "搜索超过最大页数 40".into()));
        }
        let all = dedupe_candidates(&all);
        let exact: Vec<Value> = all
            .iter()
            .filter(|c| {
                c["name"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .eq_ignore_ascii_case(query)
                    || c["name"].as_str().unwrap_or_default().trim().to_lowercase()
                        == query.to_lowercase()
            })
            .cloned()
            .collect();
        let (selected, matched_by) = if exact.is_empty() {
            (all.clone(), "search_candidate")
        } else {
            (exact, "exact_title")
        };
        let resolution_err = |status: &str, msg: &str, cands: &[Value]| {
            fail_with(
                verr(msg).with_code(format!("document_target_{status}")),
                json!({ "contractVersion": "doc.target.v1", "status": status, "query": query,
                        "complete": true, "candidates": cands }),
            )
        };
        if selected.is_empty() {
            return Err(resolution_err(
                "not_found",
                "没有找到匹配的在线文字文档",
                &all,
            ));
        }
        if selected.len() > 1 {
            return Err(resolution_err(
                "ambiguous",
                "找到多个匹配文档，请使用 nodeId 或 URL 消歧",
                &selected,
            ));
        }
        let sel = selected[0].clone();
        let typ = sel["resourceType"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .trim_start_matches('.')
            .to_lowercase();
        if !typ.is_empty() && typ != "adoc" && typ != "document" && typ != "doc" {
            return Err(fail_with(
                verr(format!(
                    "目标 {:?} 的资源类型为 {}，不是在线文字文档",
                    sel["name"].as_str().unwrap_or_default(),
                    sel["resourceType"].as_str().unwrap_or_default()
                ))
                .with_code("document_target_type_mismatch"),
                json!({ "status": "type_mismatch", "target": sel }),
            ));
        }
        let mut sel = sel;
        sel["matchedBy"] = json!(matched_by);
        Ok(sel)
    }

    /// 从 Markdown 或 JSONML 创建在线文字文档（dws `doc +create`）。
    ///
    /// `create_document`（Markdown 首片随创建写入）→ JSONML 时 `update_document` overwrite / 长 Markdown 逐片
    /// append → 回读 `get_document_content`（无内容时 `get_document_info`）验证。写操作。
    pub async fn create_doc(&self, o: DocCreateOptions) -> ApiResult {
        if !o.media_files.is_empty() {
            return finish(
                P,
                "create_document",
                Err(verr("doc().create_doc 不接受 media_files；请使用 doc().create_doc_with_media").into()),
            );
        }
        let r = self.doc_create_impl(o, false).await;
        finish(P, "create_document", r)
    }

    /// 创建文档并按顺序上传本地图片 / 附件追加到正文末尾（dws `doc +create-with-media`）。写操作。
    pub async fn create_doc_with_media(&self, o: DocCreateOptions) -> ApiResult {
        let r = self.doc_create_impl(o, true).await;
        finish(P, "create_document", r)
    }

    async fn doc_create_impl(&self, o: DocCreateOptions, with_media: bool) -> R<Value> {
        let media = if with_media {
            self.doc_validate_media_files(&o.media_files)?
        } else {
            Vec::new()
        };
        let format = doc_format(&o.doc_format)?;
        let mut content = match &o.content {
            Some(c) => self.doc_read_content(c, "content")?,
            None => String::new(),
        };
        if format == "jsonml" && !content.is_empty() {
            content = prepare_jsonml_body(&content)?;
        }
        let mut name = opt(&o.name);
        if name.is_empty() {
            name = default_title(&content, &format);
        }
        if format == "markdown" && !content.is_empty() && !name.is_empty() {
            content = strip_duplicate_title(&content, &name);
        }
        let mut params = Map::new();
        params.insert("name".into(), json!(name));
        put_str(&mut params, "folderId", &opt(&o.folder));
        put_str(&mut params, "workspaceId", &opt(&o.workspace));
        let (chunks, degraded) = if format == "markdown" && !content.is_empty() {
            split_markdown(&content, CHUNK_RUNES)
        } else {
            (vec![content.clone()], false)
        };
        if format == "markdown" && !content.is_empty() {
            params.insert("markdown".into(), json!(chunks[0]));
        }
        let media_rel: Vec<String> = media.iter().map(|(rel, _)| rel.clone()).collect();
        let label = if with_media {
            "创建文档并追加媒体"
        } else {
            "创建文档"
        };
        if self.options().dry_run {
            let mut preview = json!({
                "executed": false, "previewKind": "plan", "create": params, "docFormat": format,
                "contentBytes": content.len(), "mediaFiles": media_rel, "mediaPlacement": "append_in_order",
            });
            if chunks.len() > 1 {
                preview["chunkPlan"] = chunk_summary(&chunks, degraded);
            }
            let out = created_output(with_media, envelope("doc.create", preview, vec![]), true);
            return Err(dry(self, label, "create_document", out));
        }
        let to = json!({ "name": name });
        let created = self
            .doc_wcall(label, &to, P, "create_document", Value::Object(params))
            .await
            .map_err(|e| unknown_write("doc.create", "create_document", "", e))?;
        let node = nested_string(&created, &["nodeId", "documentId", "id"]);
        let mut steps = vec![step("create_document", "success")];
        if node.is_empty() {
            let mut s = steps.clone();
            s.push(step("verify", "not_started"));
            return Err(partial(
                "doc.create",
                "doc_create_missing_node_id",
                "resolve_created_document",
                "创建文档成功但响应缺少 nodeId；无法验证新文档，请先在钉钉中定位，不要直接重试",
                None,
                json!({ "nodeId": "", "docFormat": format, "verified": false }),
                s,
                json!({ "available": false, "reason": "create_document did not return nodeId; locate the new document in DingTalk" }),
            ));
        }
        let to = json!({ "nodeId": node });
        if format == "jsonml" && !content.is_empty() {
            let args = json!({ "nodeId": node, "format": "jsonml", "jsonml": content, "mode": "overwrite" });
            if let Err(e) = self
                .doc_wcall("写入文档 JSONML", &to, P, "update_document", args)
                .await
            {
                let mut s = steps.clone();
                s.push(step("write_jsonml", "failed"));
                return Err(partial(
                    "doc.create",
                    "doc_create_initial_content_failed",
                    "write_jsonml",
                    &format!("文档已创建但 JSONML 写入失败（nodeId={node}）；不要直接重试创建"),
                    Some(&e),
                    json!({ "nodeId": node, "docFormat": format }),
                    s,
                    json!({ "available": true, "action": "delete_created_document", "nodeId": node,
                            "reason": "remove the empty document before retrying create" }),
                ));
            }
            steps.push(step("write_jsonml", "success"));
        }
        if format == "markdown" && chunks.len() > 1 {
            for (i, chunk) in chunks.iter().enumerate().skip(1) {
                let name = format!("append_chunk_{}", i + 1);
                let args = json!({ "nodeId": node, "markdown": chunk, "mode": "append" });
                if let Err(e) = self
                    .doc_wcall("追加文档分片", &to, P, "update_document", args)
                    .await
                {
                    let mut s = steps.clone();
                    s.push(step(&name, "unknown"));
                    return Err(partial(
                        "doc.create",
                        "doc_create_chunk_commit_unknown",
                        &name,
                        &format!("文档已创建，但第 {}/{} 个内容分片失败或提交状态未知；请先回读，不要重试整个创建", i + 1, chunks.len()),
                        Some(&e),
                        json!({ "nodeId": node, "chunksWritten": i, "chunksTotal": chunks.len(), "verified": false }),
                        s,
                        json!({ "available": false, "reason": "inspect the current document and resume only confirmed missing content" }),
                    ));
                }
                steps.push(step(&name, "success"));
            }
        }
        let (vtool, mut vparams) = ("get_document_info", json!({ "nodeId": node }));
        let vtool = if content.is_empty() {
            vtool
        } else {
            vparams["format"] = json!(format);
            "get_document_content"
        };
        let check = |d: &Value| {
            content.is_empty() || verify_updated_content(d, &content, "overwrite", &format)
        };
        let verification = match self
            .doc_read_verification(vtool, vparams, false, check)
            .await
        {
            Ok(v) => v,
            Err(e) => {
                steps.push(step("verify", "failed"));
                return Err(verification_failed("doc.create", &node, &e, steps));
            }
        };
        if !check(&verification) {
            steps.push(step("verify", "failed"));
            return Err(verification_failed(
                "doc.create",
                &node,
                &DtError::api("回读结果与完整初始内容不一致"),
                steps,
            ));
        }
        steps.push(step("verify", "success"));
        let mut data = json!({
            "nodeId": node, "result": created, "verified": true,
            "verification": compact_verification(&verification, &content, "overwrite", &format),
        });
        if chunks.len() > 1 {
            data["chunkPlan"] = chunk_summary(&chunks, degraded);
        }
        if !media.is_empty() {
            let mut receipts = Vec::new();
            for (rel, abs) in &media {
                match self
                    .doc_insert_media_file(&node, abs, None, None, None, MediaPosition::default())
                    .await
                {
                    Ok(r) => receipts.push(r),
                    Err(f) => {
                        return Err(partial(
                            "doc.create",
                            "doc_create_media_partial",
                            "append_media",
                            "文档和正文已创建，但媒体追加未全部完成；不要重新创建文档",
                            Some(&f.err),
                            json!({ "nodeId": node, "completedMedia": receipts, "failedFile": rel }),
                            vec![],
                            json!({ "available": true, "action": "inspect_then_append_remaining", "nodeId": node }),
                        ))
                    }
                }
            }
            data["media"] = json!(receipts);
            data["mediaPlacement"] = json!("append_in_order");
        }
        Ok(created_output(
            with_media,
            envelope("doc.create", data, steps),
            false,
        ))
    }

    /// dws `validateDocCreateMedia`：返回 (相对路径, 绝对路径)。
    fn doc_validate_media_files(
        &self,
        list: &[String],
    ) -> DtResult<Vec<(String, std::path::PathBuf)>> {
        let files = non_empty_list(list);
        if files.is_empty() {
            return Err(verr(
                "media-files必须为1到20个工作目录内非空普通文件的相对路径",
            ));
        }
        if files.len() > 20 {
            return Err(verr("创建时最多追加20个媒体文件"));
        }
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for f in files {
            if !seen.insert(f.clone()) {
                return Err(verr("media-files不能重复"));
            }
            let abs = self.doc_input_file(&f, "media-files")?;
            let md = std::fs::metadata(&abs).map_err(|e| verr(format!("读取 {f} 失败: {e}")))?;
            if !md.is_file() || md.len() == 0 {
                return Err(verr("媒体文件必须是非空普通文件"));
            }
            out.push((f, abs));
        }
        Ok(out)
    }

    /// 读取完整或局部文档内容（dws `doc +fetch`）。
    ///
    /// `detail=simple` 且 `scope=full` 时读 Markdown，否则读 JSONML（`get_document_content`）；keyword / chapter 在本地投影。
    /// `query` 时先跨页搜索唯一解析目标。`include_comments` 时再完整读取评论（`doc-comment/list_comments`）。
    pub async fn get_content(&self, o: DocFetchOptions) -> ApiResult {
        let r = self.doc_fetch_impl(o).await;
        finish(P, "get_document_content", r)
    }

    async fn doc_fetch_impl(&self, o: DocFetchOptions) -> R<Value> {
        let detail = enum_or(
            &o.detail,
            "simple",
            &["simple", "with-ids", "full"],
            "detail",
        )?;
        let scope = enum_or(
            &o.scope,
            "full",
            &[
                "full", "outline", "range", "section", "keyword", "tags", "chapter",
            ],
            "scope",
        )?;
        let unit = enum_or(
            &o.context_unit,
            "characters",
            &["characters", "blocks"],
            "context-unit",
        )?;
        let keyword = opt(&o.keyword);
        let start_id = opt(&o.start_block_id);
        let (before, after) = (o.context_before.unwrap_or(0), o.context_after.unwrap_or(0));
        // dws validateDocSelection
        if scope == "chapter" && o.max_depth.is_some() {
            return Err(verr("chapter返回完整子树，不接受max-depth截断").into());
        }
        if unit == "blocks" && scope != "keyword" && scope != "chapter" {
            return Err(verr("blocks上下文仅支持keyword/chapter").into());
        }
        if scope == "chapter" && start_id.is_empty() {
            return Err(verr("--scope chapter需要--start-block-id").into());
        }
        if o.regex && scope != "keyword" {
            return Err(verr("--regex仅支持keyword范围").into());
        }
        if o.regex && unit != "blocks" {
            return Err(verr("--regex需要--context-unit blocks；保留旧字符上下文行为").into());
        }
        if o.regex {
            if keyword.len() > 4096 {
                return Err(verr("正则过长").into());
            }
            regex::Regex::new(&format!("(?i){keyword}"))
                .map_err(|e| verr(format!("无效正则: {e}")))?;
        }
        if (unit == "blocks" || scope == "chapter") && (before < 0 || after < 0) {
            return Err(verr("块上下文数量不得为负").into());
        }
        if o.revision.is_some() {
            return Err(verr("--revision 不支持：revision 是文档编辑版本号（JSONML 读取响应返回，供 doc().update_content expected_revision 条件写使用），不是历史版本号；读历史版本请用 version").into());
        }
        if o.version.is_some_and(|v| v < 0) {
            return Err(verr(
                "--version 必须为非负整数历史版本号（0 表示初始版本，从 doc().list_versions 获取）",
            )
            .into());
        }
        let tags = non_empty_list(&o.tags);
        if scope == "tags" && tags.is_empty() {
            return Err(verr("--scope tags 时必须提供非空 --tags").into());
        }
        if scope == "keyword" && keyword.is_empty() {
            return Err(verr("--scope keyword 时必须提供 --keyword").into());
        }
        let target = self
            .doc_resolve_target(&opt(&o.node), &opt(&o.query))
            .await?;
        let node = target["canonicalId"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let format = if detail != "simple" || scope != "full" {
            "jsonml"
        } else {
            "markdown"
        };
        let mut params = json!({ "nodeId": node, "format": format });
        if scope != "keyword" && scope != "full" && scope != "chapter" {
            params["scope"] = json!(scope);
        }
        if scope != "chapter" {
            if !start_id.is_empty() {
                params["startBlockId"] = json!(start_id);
            }
            let end = opt(&o.end_block_id);
            if !end.is_empty() {
                params["endBlockId"] = json!(end);
            }
            if !o.tags.is_empty() {
                params["tags"] = json!(tags.join(","));
            }
        }
        if let Some(d) = o.max_depth {
            params["maxDepth"] = json!(d);
        }
        if let Some(v) = o.version {
            params["historyVersion"] = json!(v);
        }
        let pw = opt(&o.password);
        if !pw.is_empty() {
            params["password"] = json!(pw);
        }
        let data = self.doc_rcall(P, "get_document_content", params).await?;
        let content = if scope == "chapter" {
            select_chapter(&data, &start_id, before, after)?
        } else if scope == "keyword" {
            if unit == "blocks" {
                project_keyword_blocks(&data, &keyword, o.regex, before, after)?
            } else {
                project_keyword_matches(&data, &keyword, before, after)
            }
        } else {
            data
        };
        let mut result = json!({
            "contractVersion": "doc.content.v1", "status": "success", "complete": true,
            "target": target, "content": content,
        });
        if o.include_comments {
            let comments = self.doc_read_complete_comments(&node).await?;
            if comments["complete"] != json!(true) {
                return Err(fail_with(
                    DtError::api("评论读取未完整，不能报告全部读取成功"),
                    json!({ "body": result, "comments": comments }),
                ));
            }
            result["comments"] = comments;
            result["commentScope"] = json!("document");
        }
        Ok(result)
    }

    /// dws `readCompleteDocComments`：自动翻页读完全部评论（每页 50，最多 1000 条）。
    pub(super) async fn doc_read_complete_comments(&self, node: &str) -> R<Value> {
        let mut base = Map::new();
        base.insert("nodeId".into(), json!(node));
        self.doc_collect_pages(
            "list_comments",
            "comments",
            base,
            project_complete_comments,
            PageOpts {
                product: PC,
                page_all: true,
                page_size: 50,
                max_pages: 20,
                max_items: 1000,
                cursor_param: "nextToken",
                ..Default::default()
            },
        )
        .await
    }

    /// 聚合文档元信息，并按需附带样式、权限、历史、媒体和评论（dws `doc +inspect`）。
    ///
    /// `get_document_info` + 可选 `get_document_style` / `list_permission` / `list_doc_versions` /
    /// `list_document_blocks`（jsonml）/ `doc-comment/list_comments`。任一可选读取失败时 `ok=false`，`data` 里带已读到的部分。
    pub async fn inspect_doc(&self, o: DocInspectOptions) -> ApiResult {
        let r = async {
            let node = req(&o.node, "node")?;
            let info = self.doc_rcall(P, "get_document_info", json!({ "nodeId": node })).await?;
            let mut result = json!({ "document": info });
            let reads: [(bool, &str, &str, &str, Value); 5] = [
                (o.include_style, "style", P, "get_document_style", json!({ "nodeId": node })),
                (o.include_permissions, "permissions", P, "list_permission", json!({ "nodeId": node })),
                (o.include_history, "history", P, "list_doc_versions", json!({ "nodeId": node })),
                (o.include_media, "media", P, "list_document_blocks", json!({ "nodeId": node, "format": "jsonml" })),
                (o.include_comments, "comments", PC, "list_comments", json!({ "nodeId": node })),
            ];
            let mut steps = vec![step("get_document_info", "success")];
            let mut failures = Vec::new();
            for (on, key, product, tool, params) in reads {
                if !on {
                    continue;
                }
                match self.doc_rcall(product, tool, params).await {
                    Ok(v) => {
                        result[key] = v;
                        steps.push(step(tool, "success"));
                    }
                    Err(e) => {
                        failures.push(json!({ "tool": tool, "error": e.to_string() }));
                        steps.push(step(tool, "failed"));
                    }
                }
            }
            if !failures.is_empty() {
                return Err(fail_with(
                    DtError::api("文档聚合检查只完成了部分读取").with_code("doc_inspect_partial"),
                    json!({ "contractVersion": "doc.operation.v1", "status": "partial_success", "complete": false,
                            "data": result, "steps": steps, "failures": failures, "retryable": true }),
                ));
            }
            Ok(envelope("doc.inspect", result, steps))
        }
        .await;
        finish(P, "get_document_info", r)
    }

    /// 获取文档元信息（dws `doc info`，`get_document_info`）。只读，原始响应。
    pub async fn get_info(&self, node: &str) -> ApiResult {
        let args = req(node, "node").map(|n| json!({ "nodeId": n }));
        self.doc_read(P, "get_document_info", args).await
    }

    /// 追加、覆盖或按 block 精确更新文档内容（dws `doc +update`）。
    ///
    /// append / overwrite → `update_document`（长 Markdown 分片）后回读 `get_document_content`；块插入 / 替换 / 删除 →
    /// `insert_document_block` / `update_document_block` / `delete_document_block` 后回读 `list_document_blocks`；
    /// Markdown / JSONML 序列与范围替换由服务端原子处理（不回读）；str_replace 要求唯一纯文本块匹配；
    /// block_copy_insert_after 逐个复制源块并校验相邻位置。写操作。
    pub async fn update_content(&self, o: DocUpdateOptions) -> ApiResult {
        let r = self.doc_update_impl(o).await;
        finish(P, "update_document", r)
    }

    async fn doc_update_impl(&self, mut o: DocUpdateOptions) -> R<Value> {
        let format = doc_format(&o.doc_format)?;
        let command = t(&o.command);
        if let Some(src) = &o.src_block_ids {
            if command != "block_copy_insert_after" || src.trim().is_empty() {
                return Err(verr("src-block-ids仅用于block_copy_insert_after且不能为空").into());
            }
            if o.block_id.is_some() && opt(&o.block_id) != src.trim() {
                return Err(verr("src-block-ids与block-id冲突").into());
            }
            o.block_id = Some(src.trim().to_string());
        }
        let block_id = opt(&o.block_id);
        let start = opt(&o.start_block_id);
        let end = opt(&o.end_block_id);
        // dws validateDocBlockRange
        if !start.is_empty()
            || !end.is_empty()
            || o.start_block_id.is_some()
            || o.end_block_id.is_some()
        {
            if command != "block_delete" && command != "block_replace" {
                return Err(verr("起止范围仅支持block_delete或block_replace").into());
            }
            if start.is_empty() || end.is_empty() || !block_id.is_empty() {
                return Err(verr("起止范围必须成对，且不能与block-id混用").into());
            }
        }
        if o.suggestion
            && !matches!(
                command.as_str(),
                "block_insert_before" | "block_insert_after" | "block_replace"
            )
        {
            return Err(verr("--suggestion 仅支持块插入和替换").into());
        }
        if o.force && command != "overwrite" {
            return Err(verr("--force 仅支持全文 overwrite").into());
        }
        let node = t(&o.node);
        if node.is_empty() {
            return Err(verr("缺少 --node").into());
        }
        if command.is_empty() {
            return Err(verr("缺少 --command").into());
        }
        const COMMANDS: [&str; 8] = [
            "append",
            "overwrite",
            "block_insert_before",
            "block_insert_after",
            "block_replace",
            "block_delete",
            "str_replace",
            "block_copy_insert_after",
        ];
        if !COMMANDS.contains(&command.as_str()) {
            return Err(verr(format!("不支持的 update command {command:?}")).into());
        }
        let raw_content = o.content.clone().unwrap_or_default();
        if matches!(
            command.as_str(),
            "append" | "overwrite" | "block_insert_before" | "block_insert_after" | "block_replace"
        ) && raw_content.trim().is_empty()
        {
            return Err(verr("该更新动作的 --content 不能为空").into());
        }
        if matches!(
            command.as_str(),
            "block_replace" | "block_delete" | "block_copy_insert_after"
        ) && block_id.is_empty()
            && !((command == "block_delete" || command == "block_replace") && !start.is_empty())
        {
            return Err(verr("该 block 操作必须提供 --block-id").into());
        }
        let after_id = opt(&o.after_block_id);
        let before_id = opt(&o.before_block_id);
        if matches!(
            command.as_str(),
            "block_insert_after" | "block_copy_insert_after"
        ) && after_id.is_empty()
        {
            return Err(verr("该 block 操作必须提供 --after-block-id").into());
        }
        if command == "block_insert_before" && before_id.is_empty() {
            return Err(verr("--command block_insert_before 必须提供 --before-block-id").into());
        }
        if let Some(level) = o.heading_level {
            if command != "block_insert_before" && command != "block_insert_after" {
                return Err(
                    verr("--heading-level 仅支持 block_insert_before/block_insert_after").into(),
                );
            }
            if format != "markdown" {
                return Err(verr("--heading-level 仅支持 --doc-format markdown").into());
            }
            if !(1..=6).contains(&level) {
                return Err(verr("--heading-level 必须在 1-6 之间").into());
            }
        }
        let old = opt(&o.old);
        if command == "str_replace" && (old.is_empty() || o.new.is_none()) {
            return Err(verr("--command str_replace 必须同时提供 --old 和 --new").into());
        }
        if command == "append" && format == "jsonml" {
            return Err(verr("JSONML 当前不支持 append").into());
        }
        if o.expected_revision.is_some() && (command != "overwrite" || format != "jsonml") {
            return Err(verr("--expected-revision 仅支持 --command overwrite --doc-format jsonml；其他写入接口没有服务端原子 revision 契约").into());
        }
        // 执行
        let mut content = if raw_content.is_empty() {
            String::new()
        } else {
            self.doc_read_content(&raw_content, "content")?
        };
        let mut sequence = false;
        if format == "jsonml" && !content.is_empty() {
            match command.as_str() {
                "overwrite" => content = prepare_jsonml_body(&content)?,
                "block_insert_before" | "block_insert_after" | "block_replace" => {
                    let (c, s) = prepare_jsonml_block_input(&content)?;
                    content = c;
                    sequence = s;
                }
                _ => {}
            }
        }
        if command == "block_replace" && !start.is_empty() {
            if format == "jsonml" && !sequence {
                content = format!("[{content}]");
            }
            let params = json!({ "nodeId": node, "startBlockId": start, "endBlockId": end });
            return self
                .doc_block_sequence(
                    "update_document_block",
                    params,
                    &content,
                    &format,
                    o.suggestion,
                    &node,
                )
                .await;
        }
        if command == "block_delete" && !start.is_empty() {
            return self.doc_range_delete(&node, &start, &end).await;
        }
        if self.options().dry_run {
            let mut plan = json!({ "nodeId": node, "command": command, "blockId": block_id,
                                   "afterBlockId": after_id, "contentBytes": content.len(), "executed": false });
            if !before_id.is_empty() {
                plan["beforeBlockId"] = json!(before_id);
            }
            if let Some(l) = o.heading_level {
                plan["headingLevel"] = json!(l);
            }
            if let Some(r) = o.expected_revision {
                plan["expectedRevision"] = json!(r);
                plan["optimisticCheck"] = json!("server_enforced");
            }
            return Err(dry(
                self,
                "更新文档",
                "update_document",
                envelope("doc.update", plan, vec![]),
            ));
        }
        match command.as_str() {
            "append" | "overwrite" => {
                let mut params = json!({ "nodeId": node, "mode": command });
                if command == "overwrite" {
                    params["force"] = json!(o.force);
                }
                if format == "jsonml" {
                    params["format"] = json!("jsonml");
                    params["jsonml"] = json!(content);
                    if let Some(r) = o.expected_revision {
                        params["revision"] = json!(r);
                    }
                } else {
                    params["markdown"] = json!(content);
                }
                self.doc_content_mutation(params, &node, &content, &command, &format)
                    .await
            }
            "block_insert_before" | "block_insert_after" => {
                let vformat = if format == "jsonml" {
                    "jsonml"
                } else {
                    "element"
                };
                let (where_, reference) = if command == "block_insert_before" {
                    ("before", before_id.clone())
                } else {
                    ("after", after_id.clone())
                };
                let mut params =
                    json!({ "nodeId": node, "referenceBlockId": reference, "where": where_ });
                let heading = |content: &str, level: i64| json!({ "blockType": "heading", "heading": { "text": content, "level": level.to_string() } });
                if o.suggestion {
                    if let Some(level) = o.heading_level {
                        params["suggestion"] = json!(true);
                        params["element"] = heading(&content, level);
                        let to = json!({ "nodeId": node });
                        let r = self
                            .doc_wcall(
                                "插入文档块（建议模式）",
                                &to,
                                P,
                                "insert_document_block",
                                params,
                            )
                            .await
                            .map_err(|e| {
                                unknown_write("doc.update", "insert_document_block", &node, e)
                            })?;
                        return Ok(envelope("doc.update", r, vec![]));
                    }
                }
                if o.heading_level.is_none() && (format == "markdown" || sequence || o.suggestion) {
                    if format == "jsonml" && !sequence {
                        content = format!("[{content}]");
                    }
                    return self
                        .doc_block_sequence(
                            "insert_document_block",
                            params,
                            &content,
                            &format,
                            o.suggestion,
                            &node,
                        )
                        .await;
                }
                if format == "jsonml" {
                    params["format"] = json!("jsonml");
                    params["jsonml"] = json!(content);
                } else if let Some(level) = o.heading_level {
                    params["element"] = heading(&content, level);
                } else {
                    params["element"] =
                        json!({ "blockType": "paragraph", "paragraph": { "text": content } });
                }
                let level = o.heading_level.unwrap_or(0);
                let (fmt, c, r, w) = (
                    format.clone(),
                    content.clone(),
                    reference.clone(),
                    where_.to_string(),
                );
                self.doc_verified_mutation(
                    "doc.update",
                    "insert_document_block",
                    params,
                    &node,
                    json!({ "nodeId": node, "format": vformat }),
                    move |result, data| {
                        verify_inserted_block(result, data, &r, &w, &c, &fmt, level)
                    },
                )
                .await
            }
            "block_replace" => {
                let vformat = if format == "jsonml" {
                    "jsonml"
                } else {
                    "element"
                };
                let mut params = json!({ "nodeId": node, "blockId": block_id });
                if format == "markdown" || sequence || o.suggestion {
                    if format == "jsonml" && !sequence {
                        content = format!("[{content}]");
                    }
                    return self
                        .doc_block_sequence(
                            "update_document_block",
                            params,
                            &content,
                            &format,
                            o.suggestion,
                            &node,
                        )
                        .await;
                }
                params["format"] = json!("jsonml");
                params["jsonml"] = json!(content);
                let (fmt, c, b) = (format.clone(), content.clone(), block_id.clone());
                self.doc_verified_mutation(
                    "doc.update",
                    "update_document_block",
                    params,
                    &node,
                    json!({ "nodeId": node, "format": vformat }),
                    move |_, data| block_content_equals(data, &b, &c, &fmt),
                )
                .await
            }
            "block_delete" => {
                let ids = normalize_block_ids(&block_id)?;
                let params = json!({ "nodeId": node, "blockId": ids.join(",") });
                self.doc_verified_mutation(
                    "doc.update",
                    "delete_document_block",
                    params,
                    &node,
                    json!({ "nodeId": node, "format": "element" }),
                    move |_, data| ids.iter().all(|id| find_block(data, id).is_none()),
                )
                .await
            }
            "str_replace" => {
                self.doc_plain_text_replace(&node, &old, o.new.as_deref().unwrap_or_default())
                    .await
            }
            _ => self.doc_multi_copy(&node, &block_id, &after_id).await,
        }
    }

    /// dws `executeDocBlockSequence`：Markdown / JSONML 序列一次写入，服务端原子处理。
    async fn doc_block_sequence(
        &self,
        tool: &str,
        mut params: Value,
        content: &str,
        format: &str,
        suggestion: bool,
        node: &str,
    ) -> R<Value> {
        if format == "jsonml" {
            params["format"] = json!("jsonml");
            params["jsonml"] = json!(content);
        } else {
            params["format"] = json!("markdown");
            params["markdown"] = json!(content);
        }
        if suggestion {
            params["suggestion"] = json!(true);
        }
        if self.options().dry_run {
            let plan =
                json!({ "executed": false, "tool": tool, "arguments": params, "atomic": true });
            return Err(dry(
                self,
                "更新文档块序列",
                tool,
                envelope("doc.update", plan, vec![]),
            ));
        }
        let to = json!({ "nodeId": node });
        let r = self
            .doc_wcall("更新文档块序列", &to, P, tool, params)
            .await
            .map_err(|e| unknown_write("doc.update", tool, node, e))?;
        Ok(envelope("doc.update", r, vec![]))
    }

    /// dws `executeDocRangeDelete`：读 JSONML 解析顶层范围（≤50 块）后删除并回读。
    async fn doc_range_delete(&self, node: &str, start: &str, end: &str) -> R<Value> {
        if self.options().dry_run {
            let plan = json!({ "executed": false, "nodeId": node, "command": "block_delete",
                               "startBlockId": start, "endBlockId": end, "resolution": "read_at_execution" });
            return Err(dry(
                self,
                "删除文档块范围",
                "delete_document_block",
                envelope("doc.update", plan, vec![]),
            ));
        }
        let data = self
            .doc_rcall(
                P,
                "get_document_content",
                json!({ "nodeId": node, "format": "jsonml" }),
            )
            .await?;
        let blocks = document_top_blocks(&data)?;
        let ids_of: Vec<String> = blocks
            .iter()
            .map(|b| b.as_array().map(|a| jsonml_identity(a)).unwrap_or_default())
            .collect();
        let mut lo: i64 = if start == "0" { 0 } else { -1 };
        let mut hi: i64 = if end == "-1" {
            ids_of.len() as i64 - 1
        } else {
            -1
        };
        for (i, id) in ids_of.iter().enumerate() {
            if id == start {
                lo = i as i64;
            }
            if id == end {
                hi = i as i64;
            }
        }
        if lo < 0 || hi < lo || hi >= ids_of.len() as i64 {
            return Err(verr("范围锚点不存在或顺序无效").into());
        }
        if hi - lo + 1 > 50 {
            return Err(verr("一次范围删除最多50个顶层块").into());
        }
        let ids: Vec<String> = ids_of[lo as usize..=hi as usize].to_vec();
        let params = json!({ "nodeId": node, "blockId": ids.join(",") });
        self.doc_verified_mutation(
            "doc.update",
            "delete_document_block",
            params,
            node,
            json!({ "nodeId": node, "format": "element" }),
            move |_, data| ids.iter().all(|id| find_block(data, id).is_none()),
        )
        .await
    }

    /// dws `runVerifiedDocMutation`：写一次，再全量回读 `list_document_blocks` 验证。
    pub(super) async fn doc_verified_mutation<F>(
        &self,
        operation: &str,
        tool: &str,
        params: Value,
        node: &str,
        verify_params: Value,
        verify: F,
    ) -> R<Value>
    where
        F: Fn(&Value, &Value) -> bool,
    {
        let to = json!({ "nodeId": node });
        let result = self
            .doc_wcall("更新文档块", &to, P, tool, params)
            .await
            .map_err(|e| unknown_write(operation, tool, node, e))?;
        let mut steps = vec![step(tool, "success")];
        let verification = match self
            .doc_read_verification("list_document_blocks", verify_params, true, |d| {
                verify(&result, d)
            })
            .await
        {
            Ok(v) => v,
            Err(e) => {
                steps.push(step("verify", "failed"));
                let mut f = verification_unavailable(operation, node, &e, steps);
                if let Some(d) = f.details.as_mut() {
                    d["result"] = result;
                }
                return Err(f);
            }
        };
        if !verify(&result, &verification) {
            steps.push(step("verify", "failed"));
            let mut f = verification_failed(
                operation,
                node,
                &DtError::api("回读结果未匹配预期变更"),
                steps,
            );
            if let Some(d) = f.details.as_mut() {
                d["result"] = result;
            }
            return Err(f);
        }
        steps.push(step("verify", "success"));
        Ok(envelope(
            operation,
            json!({ "nodeId": node, "verified": true, "result": result,
                    "verification": compact_verification(&verification, "", "", "") }),
            steps,
        ))
    }

    /// dws `executeVerifiedDocContentMutation`：整篇 append / overwrite（分片）+ 回读验证。
    async fn doc_content_mutation(
        &self,
        mut first: Value,
        node: &str,
        content: &str,
        mode: &str,
        format: &str,
    ) -> R<Value> {
        let (chunks, degraded) = if format == "markdown" {
            split_markdown(content, CHUNK_RUNES)
        } else {
            (vec![content.to_string()], false)
        };
        if format == "markdown" {
            first["markdown"] = json!(chunks[0]);
        }
        let to = json!({ "nodeId": node });
        let mut steps = Vec::new();
        for (i, chunk) in chunks.iter().enumerate() {
            let params = if i == 0 {
                first.clone()
            } else {
                json!({ "nodeId": node, "mode": "append", "markdown": chunk })
            };
            let name = if chunks.len() > 1 {
                format!("write_chunk_{}", i + 1)
            } else {
                "update_document".into()
            };
            if let Err(e) = self
                .doc_wcall("更新文档内容", &to, P, "update_document", params)
                .await
            {
                if i == 0 {
                    return Err(unknown_write("doc.update", &name, node, e));
                }
                steps.push(step(&name, "unknown"));
                return Err(partial(
                    "doc.update",
                    "doc_update_chunk_commit_unknown",
                    &name,
                    &format!("文档已写入 {i}/{} 个分片，但当前分片失败或提交状态未知；请先回读，不要重放已完成分片", chunks.len()),
                    Some(&e),
                    json!({ "nodeId": node, "mode": mode, "chunksWritten": i, "chunksTotal": chunks.len(), "verified": false }),
                    steps,
                    json!({ "available": false, "reason": "inspect current content before resuming from a confirmed missing boundary" }),
                ));
            }
            steps.push(step(&name, "success"));
        }
        let check = |d: &Value| verify_updated_content(d, content, mode, format);
        let verification = match self
            .doc_read_verification(
                "get_document_content",
                json!({ "nodeId": node, "format": format }),
                false,
                check,
            )
            .await
        {
            Ok(v) => v,
            Err(e) => {
                steps.push(step("verify", "failed"));
                return Err(verification_unavailable("doc.update", node, &e, steps));
            }
        };
        if !check(&verification) {
            steps.push(step("verify", "failed"));
            return Err(verification_failed(
                "doc.update",
                node,
                &DtError::api("回读结果未包含预期内容"),
                steps,
            ));
        }
        steps.push(step("verify", "success"));
        let mut data = json!({
            "nodeId": node, "mode": mode, "chunksWritten": chunks.len(), "verified": true,
            "verification": compact_verification(&verification, content, mode, format),
        });
        if chunks.len() > 1 {
            data["chunkPlan"] = chunk_summary(&chunks, degraded);
        }
        Ok(envelope("doc.update", data, steps))
    }

    /// dws `executePlainTextReplace`：唯一纯文本块匹配后改写该段落并回读。
    async fn doc_plain_text_replace(&self, node: &str, old: &str, new: &str) -> R<Value> {
        let data = self
            .doc_read_all_blocks(json!({ "nodeId": node, "format": "element" }))
            .await?;
        let mut matches: Vec<(String, String)> = Vec::new();
        fn walk(v: &Value, inherited: &str, old: &str, out: &mut Vec<(String, String)>) {
            match v {
                Value::Object(m) => {
                    let id = block_identity(m, inherited);
                    for (k, c) in m {
                        if k == "text" {
                            if let Some(s) = c.as_str() {
                                if s.contains(old) && !id.is_empty() {
                                    out.push((id.clone(), s.to_string()));
                                }
                            }
                        }
                        walk(c, &id, old, out);
                    }
                }
                Value::Array(a) => a.iter().for_each(|c| walk(c, inherited, old, out)),
                _ => {}
            }
        }
        walk(&data, "", old, &mut matches);
        if matches.len() != 1 {
            return Err(verr(format!(
                "UNSAFE_RICH_TEXT_REPLACE: 需要唯一普通文本块匹配，实际 {} 处",
                matches.len()
            ))
            .into());
        }
        let (block_id, text) = matches.remove(0);
        let updated = text.replacen(old, new, 1);
        let params = json!({ "nodeId": node, "blockId": block_id,
                             "element": { "blockType": "paragraph", "paragraph": { "text": updated } } });
        self.doc_verified_mutation(
            "doc.update",
            "update_document_block",
            params,
            node,
            json!({ "nodeId": node, "format": "element" }),
            move |_, d| block_content_equals(d, &block_id, &updated, "markdown"),
        )
        .await
    }

    /// dws `executeDocMultiCopy`：读 JSONML，先解析全部源块，再逐个插到锚点后并校验相邻。
    async fn doc_multi_copy(&self, node: &str, raw_ids: &str, after: &str) -> R<Value> {
        let ids: Vec<String> = raw_ids.split(',').map(|s| s.trim().to_string()).collect();
        if ids.len() > 20 {
            return Err(verr("一次最多复制20个块").into());
        }
        let mut seen = std::collections::HashSet::new();
        if ids
            .iter()
            .any(|id| id.is_empty() || !seen.insert(id.clone()))
        {
            return Err(verr("复制源ID不能为空或重复").into());
        }
        let op = if ids.len() == 1 {
            "doc.update"
        } else {
            "doc.multi_copy"
        };
        let data = self
            .doc_rcall(
                P,
                "get_document_content",
                json!({ "nodeId": node, "format": "jsonml" }),
            )
            .await?;
        let top = document_top_blocks(&data)?;
        let mut by_id: std::collections::HashMap<String, Vec<Value>> =
            std::collections::HashMap::new();
        for b in &top {
            if let Some(a) = b.as_array() {
                by_id.insert(jsonml_identity(a), a.clone());
            }
        }
        if ids.len() == 1 {
            for b in ordered_jsonml_blocks(&Value::Array(top.clone())) {
                by_id.insert(jsonml_identity(&b), b);
            }
        }
        if !by_id.contains_key(after) {
            return Err(verr("复制目标锚点不存在").into());
        }
        let mut sources = Vec::new();
        for id in &ids {
            let b = by_id
                .get(id)
                .ok_or_else(|| verr(format!("复制源块不存在: {id}")))?;
            let bv = Value::Array(b.clone());
            if contains_resource_reference(&bv) {
                return Err(verr("含资源引用的块不能直接复制，请先迁移资源").into());
            }
            sources.push(bv);
        }
        if self.options().dry_run {
            let plan = json!({ "executed": false, "nodeId": node, "command": "block_copy_insert_after",
                               "sources": ids, "afterBlockId": after });
            return Err(dry(
                self,
                "复制文档块",
                "insert_document_block",
                envelope(op, plan, vec![]),
            ));
        }
        let mut reference = after.to_string();
        let mut completed: Vec<Value> = Vec::new();
        let mut last = Value::Null;
        for (i, mut source) in sources.into_iter().enumerate() {
            let expected = canonical_block_content(&source, "jsonml");
            strip_block_ids(&mut source);
            let params = json!({ "nodeId": node, "referenceBlockId": reference, "where": "after",
                                 "format": "jsonml", "jsonml": source.to_string() });
            let (r, e) = (reference.clone(), expected.clone());
            let step_r = self
                .doc_verified_mutation(
                    op,
                    "insert_document_block",
                    params,
                    node,
                    json!({ "nodeId": node, "format": "jsonml" }),
                    move |result, read| verify_copy_sibling(result, read, &r, &e),
                )
                .await;
            let st = match step_r {
                Ok(s) => s,
                Err(f) => {
                    return Err(partial(
                        op,
                        "doc_multi_copy_partial",
                        "copy",
                        &format!("第{}个源块复制未确认；不要重试整个序列", i + 1),
                        Some(&f.err),
                        json!({ "nodeId": node, "completed": completed, "failedSourceId": ids[i], "lastStep": f.details }),
                        vec![],
                        json!({ "available": false, "reason": "inspect completed/new IDs before retrying remaining sources" }),
                    ))
                }
            };
            let new_id = nested_string(&st, &["blockId", "elementId"]);
            let new_id = if new_id.is_empty() {
                nested_string(&st["data"]["result"], &["blockId", "elementId"])
            } else {
                new_id
            };
            if new_id.is_empty() {
                return Err(partial(
                    op,
                    "doc_multi_copy_missing_id",
                    "resolve_inserted_id",
                    "已写入但响应缺少新块ID，停止后续复制",
                    None,
                    json!({ "completed": completed, "lastStep": st }),
                    vec![],
                    Value::Null,
                ));
            }
            completed.push(json!({ "sourceBlockId": ids[i], "newBlockId": new_id }));
            reference = new_id;
            last = st;
        }
        if ids.len() == 1 {
            return Ok(last);
        }
        Ok(envelope(
            op,
            json!({ "nodeId": node, "atomic": false, "verified": true, "copies": completed }),
            vec![],
        ))
    }

    /// 先保存可回滚版本，再更新并读回验证（dws `doc +checkpoint-update`）。
    ///
    /// `save_doc_version` → `update_document`（Markdown 分片；首片用 mode，其余 append）→ 回读 `get_document_content`。写操作。
    pub async fn update_content_with_checkpoint(&self, o: DocCheckpointUpdateOptions) -> ApiResult {
        let r = async {
            let node = req(&o.node, "node")?;
            let mode = enum_or(&o.mode, "append", &["append", "overwrite"], "mode")?;
            if o.content.trim().is_empty() {
                return Err(verr("--content 不能为空").into());
            }
            let content = self.doc_read_content(&o.content, "content")?;
            let (chunks, degraded) = split_markdown(&content, CHUNK_RUNES);
            let mut plan = json!({ "nodeId": node, "mode": mode, "contentBytes": content.len(),
                                   "steps": ["save_doc_version", "update_document", "get_document_content"] });
            if chunks.len() > 1 {
                plan["chunkPlan"] = chunk_summary(&chunks, degraded);
            }
            if self.options().dry_run {
                plan["executed"] = json!(false);
                return Err(dry(self, "恢复点更新文档", "save_doc_version", envelope("doc.checkpoint_update", plan, vec![])));
            }
            let to = json!({ "nodeId": node });
            let checkpoint = self
                .doc_wcall("保存文档版本", &to, P, "save_doc_version", json!({ "nodeId": node }))
                .await?;
            let mut steps = vec![step("checkpoint", "success")];
            let cp_fail = |stage: &str, reason: &str, cause: &DtError, steps: Vec<Value>| {
                let mut data = json!({ "nodeId": node, "checkpointSaved": true });
                let mut comp = json!({ "available": true, "action": "revert_to_checkpoint", "nodeId": node,
                                       "reason": "a checkpoint was saved before the update started" });
                if let Some(v) = nested_revision(&checkpoint) {
                    data["checkpointVersion"] = json!(v);
                    comp["version"] = json!(v);
                }
                partial(
                    "doc.checkpoint_update",
                    reason,
                    stage,
                    &format!("checkpoint-update 在 {stage} 阶段失败；恢复点已保存，nodeId={node}，请勿直接重试整个复合命令"),
                    Some(cause),
                    data,
                    steps,
                    comp,
                )
            };
            for (i, chunk) in chunks.iter().enumerate() {
                let m = if i == 0 { mode.as_str() } else { "append" };
                let name = if chunks.len() > 1 { format!("update_chunk_{}", i + 1) } else { "update".into() };
                let mut params = json!({ "nodeId": node, "markdown": chunk, "mode": m });
                if m == "overwrite" {
                    params["force"] = json!(o.force);
                }
                if let Err(e) = self.doc_wcall("更新文档内容", &to, P, "update_document", params).await {
                    let mut s = steps.clone();
                    s.push(step(&name, "failed"));
                    s.push(step("verify", "not_started"));
                    return Err(cp_fail(&name, "doc_checkpoint_update_failed", &e, s));
                }
                steps.push(step(&name, "success"));
            }
            let check = |d: &Value| verify_updated_content(d, &content, &mode, "markdown");
            let verification = match self
                .doc_read_verification("get_document_content", json!({ "nodeId": node, "format": "markdown" }), false, check)
                .await
            {
                Ok(v) => v,
                Err(e) => {
                    steps.push(step("verify", "failed"));
                    return Err(cp_fail("verify", "doc_checkpoint_verification_failed", &e, steps));
                }
            };
            if !check(&verification) {
                steps.push(step("verify", "failed"));
                return Err(cp_fail(
                    "verify",
                    "doc_checkpoint_verification_failed",
                    &DtError::api("回读结果未匹配预期变更"),
                    steps,
                ));
            }
            steps.push(step("verify", "success"));
            let mut data = json!({ "nodeId": node, "verified": true,
                                   "verification": compact_verification(&verification, &content, &mode, "markdown") });
            if chunks.len() > 1 {
                data["chunksWritten"] = json!(chunks.len());
                data["chunkPlan"] = chunk_summary(&chunks, degraded);
            }
            Ok(envelope("doc.checkpoint_update", data, steps))
        }
        .await;
        finish(P, "update_document", r)
    }

    /// 在文档末尾追加一段文本（dws `doc +doc-append`，兼容入口；新场景用 [`Self::update_content`] append）。
    ///
    /// `update_document`（mode=append）。超过 30000 字符时报错（不做分片）。写操作。
    pub async fn append_text(&self, doc: &str, content: &str) -> ApiResult {
        let args = (|| {
            let node = req(doc, "doc")
                .map_err(|_| verr("--doc 不能为空，请提供文档 documentId/nodeId 或文档 URL"))?;
            if content.trim().is_empty() {
                return Err(verr("--content 不能为空，请提供要追加的文本"));
            }
            let n = content.trim().chars().count();
            if n > CHUNK_RUNES {
                return Err(verr(format!(
                    "--text 长度 {n} 字符超过单次写入上限 {CHUNK_RUNES}；本命令只用于追加一小段文本，不做自动分片；请改用 doc().update_content append"
                ))
                .with_code("doc_append_content_too_long"));
            }
            Ok(json!({ "nodeId": node, "markdown": content.trim(), "mode": "append" }))
        })();
        self.doc_write("文档末尾追加", P, "update_document", args)
            .await
    }

    /// 查询文档一级块元素（dws `doc block list`，`list_document_blocks`）。只读，原始响应。
    pub async fn list_blocks(&self, o: DocBlockListOptions) -> ApiResult {
        let args = (|| {
            let node = req(&o.node, "node")?;
            let f = opt(&o.content_format);
            if !["", "element", "jsonml"].contains(&f.as_str()) {
                return Err(verr("--content-format 必须是 element 或 jsonml"));
            }
            let mut a = json!({ "nodeId": node });
            if let Some(v) = o.start_index {
                a["startIndex"] = json!(v);
            }
            if let Some(v) = o.end_index {
                a["endIndex"] = json!(v);
            }
            let bt = opt(&o.block_type);
            if !bt.is_empty() {
                a["blockType"] = json!(bt);
            }
            if !f.is_empty() {
                a["format"] = json!(f);
            }
            let b = opt(&o.block_id);
            if !b.is_empty() {
                a["blockId"] = json!(b);
            }
            Ok(a)
        })();
        self.doc_read(P, "list_document_blocks", args).await
    }

    /// 向文档插入块元素（dws `doc block insert`，`insert_document_block`）。写操作，原始响应。
    ///
    /// `content_format=markdown` 或给了 `jsonml_nodes` 时按序列写入；`jsonml` 时 `element` 是单个 JSONML 节点；
    /// 否则按 element > heading > content 构造块。
    pub async fn insert_block(&self, o: DocBlockInsertOptions) -> ApiResult {
        let args = (|| {
            let node = req(&o.node, "node")?;
            let f = opt(&o.content_format);
            if !["", "element", "jsonml", "markdown"].contains(&f.as_str()) {
                return Err(verr("--content-format 必须是 element / jsonml / markdown"));
            }
            let mut a = json!({ "nodeId": node });
            let reference = opt(&o.ref_block);
            let where_ = opt(&o.where_);
            if f == "markdown" || !opt(&o.jsonml_nodes).is_empty() {
                if !reference.is_empty() {
                    a["referenceBlockId"] = json!(reference);
                }
                if !where_.is_empty() {
                    a["where"] = json!(where_);
                }
                if let Some(i) = o.index {
                    a["index"] = json!(i);
                }
                block_sequence_content(&mut a, &f, &o.content, &o.element, &o.jsonml_nodes)?;
            } else if f == "jsonml" {
                let (node_json, _) = prepare_jsonml_block_input(&opt(&o.element))
                    .map_err(|e| verr(e.message.replace("--content", "--element")))?;
                a["jsonml"] = json!(node_json);
                a["format"] = json!("jsonml");
                if !reference.is_empty() {
                    a["referenceBlockId"] = json!(reference);
                    a["where"] = json!(if where_.is_empty() {
                        "after".to_string()
                    } else {
                        where_
                    });
                }
                if let Some(i) = o.index {
                    a["index"] = json!(i);
                }
            } else {
                a["element"] = build_block_element(&o.element, &o.heading, o.level, &o.content)?;
                if let Some(i) = o.index {
                    a["index"] = json!(i);
                }
                if !where_.is_empty() {
                    a["where"] = json!(where_);
                }
                if !reference.is_empty() {
                    a["referenceBlockId"] = json!(reference);
                }
            }
            if o.suggestion {
                a["suggestion"] = json!(true);
            }
            Ok(a)
        })();
        self.doc_write("插入文档块", P, "insert_document_block", args)
            .await
    }

    /// 更新指定块或顶层闭区间（dws `doc block update`，`update_document_block`）。写操作，原始响应。
    pub async fn update_block(&self, o: DocBlockUpdateOptions) -> ApiResult {
        let args = (|| {
            let node = req(&o.node, "node")?;
            let block = opt(&o.block_id);
            let (start, end) = (opt(&o.start_block_id), opt(&o.end_block_id));
            if !start.is_empty() || !end.is_empty() {
                if start.is_empty() || end.is_empty() || !block.is_empty() {
                    return Err(verr(
                        "--start-block-id/--end-block-id 必须成对提供，且不能与 --block-id 混用",
                    ));
                }
            } else if block.is_empty() {
                return Err(verr(
                    "必须提供 --block-id，或成对的 --start-block-id/--end-block-id",
                ));
            }
            let f = opt(&o.content_format);
            if !["", "element", "jsonml", "markdown"].contains(&f.as_str()) {
                return Err(verr("--content-format 必须是 element / jsonml / markdown"));
            }
            let mut a = json!({ "nodeId": node });
            if f == "markdown" || !opt(&o.jsonml_nodes).is_empty() || !start.is_empty() {
                if !start.is_empty() {
                    a["startBlockId"] = json!(start);
                    a["endBlockId"] = json!(end);
                } else {
                    a["blockId"] = json!(block);
                }
                block_sequence_content(&mut a, &f, &o.content, &o.element, &o.jsonml_nodes)?;
            } else if f == "jsonml" {
                let (node_json, _) = prepare_jsonml_block_input(&opt(&o.element))
                    .map_err(|e| verr(e.message.replace("--content", "--element")))?;
                a["blockId"] = json!(block);
                a["jsonml"] = json!(node_json);
                a["format"] = json!("jsonml");
            } else {
                a["blockId"] = json!(block);
                a["element"] = build_block_element(&o.element, &o.heading, o.level, &o.content)?;
            }
            if o.suggestion {
                a["suggestion"] = json!(true);
            }
            Ok(a)
        })();
        self.doc_write("更新文档块", P, "update_document_block", args)
            .await
    }

    /// 删除块元素（dws `doc block delete`，`delete_document_block`）。`block_id` 支持逗号分隔（去重后 ≤50）。写操作。
    pub async fn delete_block(
        &self,
        node: &str,
        block_id: &str,
        suggestion: bool,
    ) -> ApiResult {
        let args = (|| {
            let ids = normalize_block_ids(block_id)?;
            let node = req(node, "node")?;
            let mut a = json!({ "nodeId": node, "blockId": ids.join(",") });
            if suggestion {
                a["suggestion"] = json!(true);
            }
            Ok(a)
        })();
        self.doc_write("删除文档块", P, "delete_document_block", args)
            .await
    }

    /// 初始化本地文档草稿，或检查 Markdown / JSONML 结构和字数（dws `doc +script`）。
    ///
    /// init-draft 在工作目录下建 `doc-draft-*` 目录与空草稿；parse 统计字数 / 块类型（`node` 时读
    /// `get_document_content`）。检查不通过时 `ok=false`，`data` 带统计。
    pub async fn prepare_script(&self, o: DocScriptOptions) -> ApiResult {
        let r = async {
            let command = t(&o.command);
            if command != "init-draft" && command != "parse" {
                return Err(verr("--command 必须是 init-draft 或 parse").into());
            }
            let format = doc_format(&o.doc_format)?;
            let (min, max) = (o.min_words.unwrap_or(0), o.max_words.unwrap_or(0));
            if min < 0 || max < 0 || (max > 0 && min > max) {
                return Err(verr("字数范围无效").into());
            }
            if command == "init-draft" {
                if o.content.is_some() || o.node.is_some() {
                    return Err(verr("init-draft不接受content/node").into());
                }
            } else {
                if o.node.as_deref().is_some_and(|n| n.trim().is_empty()) {
                    return Err(verr("node不能为空").into());
                }
                if o.node.is_some() == o.content.is_some() {
                    return Err(verr("parse必须且只能提供content或node").into());
                }
            }
            if self.options().dry_run {
                return Err(dry(self, "文档草稿", "get_document_content",
                    json!({ "command": command, "executed": false, "preview_kind": "plan" })));
            }
            if command == "init-draft" {
                let cwd = &self.options().cwd;
                let dirname = format!("doc-draft-{}", uuid::Uuid::new_v4().simple());
                let dir = cwd.join(&dirname);
                std::fs::create_dir(&dir).map_err(|e| DtError::api(format!("创建草稿目录失败: {e}")))?;
                let (suffix, initial) = if format == "jsonml" { (".json", "[\"root\",{}]") } else { (".md", "") };
                let draft = dir.join(format!("draft{suffix}"));
                if let Err(e) = std::fs::write(&draft, initial) {
                    let _ = std::fs::remove_dir_all(&dir);
                    return Err(DtError::api(format!("写入草稿失败: {e}")).into());
                }
                return Ok(json!({ "command": "init-draft", "executed": true, "workspace": dirname,
                                  "draft_path": format!("{dirname}/draft{suffix}") }));
            }
            let content = if let Some(n) = &o.node {
                let mut node = n.trim().to_string();
                if node.contains("://") {
                    let info = self.doc_rcall(P, "get_document_info", json!({ "nodeId": node })).await?;
                    node = nested_string(&info, &["nodeId"]);
                    if node.is_empty() {
                        return Err(DtError::api("文档链接解析未返回准确nodeId").into());
                    }
                }
                let data = self
                    .doc_rcall(P, "get_document_content", json!({ "nodeId": node, "format": format }))
                    .await?;
                let actual = nested_string(&data, &["nodeId"]);
                if !actual.is_empty() && actual != node {
                    return Err(DtError::api("文档读取返回的身份与请求不一致").into());
                }
                let c = nested_string(&data, &[format.as_str()]);
                if c.is_empty() {
                    return Err(DtError::api("文档读取缺少所需内容字段").into());
                }
                c
            } else {
                self.doc_read_content(o.content.as_deref().unwrap_or_default(), "content")?
            };
            if content.len() > MARKDOWN_VERIFY_MAX {
                return Err(verr("草稿检查上限2MiB").into());
            }
            let profile = script_profile(&content, &format)?;
            let count = profile["word_count"].as_i64().unwrap_or(0);
            let missing: Vec<String> = non_empty_list(&o.required_blocks)
                .into_iter()
                .filter(|k| profile["blocks"][k].as_i64().unwrap_or(0) == 0)
                .collect();
            if (min > 0 && count < min) || (max > 0 && count > max) || !missing.is_empty() {
                return Err(fail_with(
                    verr("文档结构检查未通过"),
                    json!({ "assessment": "failed", "profile": profile, "missingBlocks": missing }),
                ));
            }
            Ok(json!({ "command": "parse", "executed": true, "assessment": "passed", "profile": profile }))
        }
        .await;
        finish(P, "get_document_content", r)
    }
}

/* ------------------------------------------------------------------ */
/* 本地工具                                                            */
/* ------------------------------------------------------------------ */

/// dws `outputCreatedDoc`：create-with-media 把 envelope.data 平铺并补 executed/steps/warnings。
fn created_output(with_media: bool, env: Value, dry_run: bool) -> Value {
    if !with_media {
        return env;
    }
    let mut data = env["data"].clone();
    data["executed"] = json!(!dry_run);
    data["steps"] = env["steps"].clone();
    data["warnings"] = env["warnings"].clone();
    if dry_run {
        data["preview_kind"] = json!("plan");
        if let Some(m) = data.as_object_mut() {
            m.remove("previewKind");
        }
    }
    data
}

/// dws `NormalizeBlockIDs`：拆分、去空、去重，1-50 个。
pub(super) fn normalize_block_ids(raw: &str) -> DtResult<Vec<String>> {
    let mut seen = std::collections::HashSet::new();
    let ids: Vec<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty() && seen.insert(s.to_string()))
        .map(str::to_string)
        .collect();
    if ids.is_empty() {
        return Err(verr("--block-id 未提供有效的块 ID").with_code("block_id_empty"));
    }
    if ids.len() > 50 {
        return Err(verr(format!(
            "--block-id 传入 {} 个块 ID，超过单次上限 50",
            ids.len()
        ))
        .with_code("block_id_too_many"));
    }
    Ok(ids)
}

/// dws `buildBlockElement`：element（原始 JSON）> heading（+level，越界按 1）> content（段落）。
fn build_block_element(
    element: &Option<String>,
    heading: &Option<String>,
    level: Option<i64>,
    content: &Option<String>,
) -> DtResult<Value> {
    let el = opt(element);
    if !el.is_empty() {
        return serde_json::from_str(&el)
            .map_err(|e| verr(format!("--element JSON parse failed: {e}")));
    }
    let h = opt(heading);
    if !h.is_empty() {
        let l = level.filter(|l| (1..=6).contains(l)).unwrap_or(1);
        return Ok(json!({ "blockType": "heading", "heading": { "text": h, "level": l } }));
    }
    let c = content.clone().unwrap_or_default();
    if !c.trim().is_empty() {
        return Ok(json!({ "blockType": "paragraph", "paragraph": { "text": c } }));
    }
    Err(verr("需要提供 --element、--heading 或 --content 之一"))
}

/// dws `docBlockSequenceContent`。
fn block_sequence_content(
    a: &mut Value,
    format: &str,
    content: &Option<String>,
    element: &Option<String>,
    nodes: &Option<String>,
) -> DtResult<()> {
    if format == "markdown" {
        if !opt(nodes).is_empty() || !opt(element).is_empty() {
            return Err(verr("Markdown 与 JSONML 输入不能混用"));
        }
        let text = content.clone().unwrap_or_default();
        if text.trim().is_empty() {
            return Err(verr("Markdown 内容不能为空"));
        }
        a["format"] = json!("markdown");
        a["markdown"] = json!(text);
        return Ok(());
    }
    if format != "jsonml" {
        return Err(verr("范围或序列写入要求 --content-format markdown/jsonml"));
    }
    let raw = opt(nodes);
    if raw.is_empty() {
        let (n, _) = prepare_jsonml_block_input(&opt(element))?;
        a["format"] = json!("jsonml");
        a["jsonml"] = json!(n);
        return Ok(());
    }
    if !opt(element).is_empty() {
        return Err(verr("--jsonml-nodes 与 --element 互斥"));
    }
    let v: Value = serde_json::from_str(&raw)
        .map_err(|e| verr(format!("--jsonml-nodes 不是合法 JSON: {e}")))?;
    let arr = v
        .as_array()
        .filter(|x| !x.is_empty() && x.iter().all(Value::is_array))
        .ok_or_else(|| verr("--jsonml-nodes 必须是非空的 JSONML 节点数组"))?;
    arr.iter().try_for_each(check_jsonml_tree)?;
    a["format"] = json!("jsonml");
    a["jsonml"] = json!(v.to_string());
    Ok(())
}

/// dws `nestedRevision`。
fn nested_revision(v: &Value) -> Option<i64> {
    match v {
        Value::Object(m) => {
            for (k, c) in m {
                let n = k.replace(['_', '-'], "").to_lowercase();
                if n == "revision" || n == "version" || n == "versionnumber" {
                    let x = match c {
                        Value::Number(_) => json_int(c),
                        Value::String(s) => s.trim().parse().ok(),
                        _ => None,
                    };
                    if let Some(x) = x.filter(|x| *x >= 0) {
                        return Some(x);
                    }
                }
                if let Some(x) = nested_revision(c) {
                    return Some(x);
                }
            }
            None
        }
        Value::Array(a) => a.iter().find_map(nested_revision),
        _ => None,
    }
}

/// dws `containsResourceReference`（键存在且非空串即算，null 也算）。
fn contains_resource_reference(v: &Value) -> bool {
    match v {
        Value::Object(m) => m.iter().any(|(k, c)| {
            (matches!(k.as_str(), "resourceId" | "resourceUrl" | "src") && c.as_str() != Some(""))
                || contains_resource_reference(c)
        }),
        Value::Array(a) => a.iter().any(contains_resource_reference),
        _ => false,
    }
}

fn strip_block_ids(v: &mut Value) {
    match v {
        Value::Object(m) => {
            for k in ["blockId", "id", "uuid"] {
                m.remove(k);
            }
            m.values_mut().for_each(strip_block_ids);
        }
        Value::Array(a) => a.iter_mut().for_each(strip_block_ids),
        _ => {}
    }
}

/// `list_document_blocks` 的每条记录可能把 JSONML 编码在 `jsonml` 字符串里。
fn copy_read_block(v: &Value) -> Vec<Value> {
    if let Some(s) = v.get("jsonml").and_then(Value::as_str) {
        if let Ok(Value::Array(b)) = serde_json::from_str::<Value>(s) {
            return b;
        }
    }
    v.as_array().cloned().unwrap_or_default()
}

/// dws `verifyDocCopySibling`：新块必须是锚点的下一个兄弟且内容一致。
fn verify_copy_sibling(result: &Value, read: &Value, reference: &str, expected: &str) -> bool {
    let inserted_id = nested_string(result, &["blockId", "elementId", "id"]);
    if inserted_id == reference {
        return false;
    }
    fn adjacent(v: &Value, reference: &str, expected: &str, inserted_id: &str) -> bool {
        match v {
            Value::Object(m) => m.iter().any(|(k, c)| {
                if let (Some(s), true) = (c.as_str(), is_jsonml_payload_key(k)) {
                    serde_json::from_str::<Value>(s)
                        .map(|d| adjacent(&d, reference, expected, inserted_id))
                        .unwrap_or(false)
                } else {
                    adjacent(c, reference, expected, inserted_id)
                }
            }),
            Value::Array(children) => {
                for (i, c) in children.iter().enumerate() {
                    if jsonml_identity(&copy_read_block(c)) == reference && i + 1 < children.len() {
                        let ins = Value::Array(copy_read_block(&children[i + 1]));
                        if (inserted_id.is_empty()
                            || canonical_identity(&ins, "jsonml") == inserted_id)
                            && canonical_block_content(&ins, "jsonml") == expected
                        {
                            return true;
                        }
                    }
                    if adjacent(c, reference, expected, inserted_id) {
                        return true;
                    }
                }
                false
            }
            _ => false,
        }
    }
    adjacent(read, reference, expected, &inserted_id)
}

fn dedupe_candidates(all: &[Value]) -> Vec<Value> {
    let mut seen = std::collections::HashSet::new();
    all.iter()
        .filter(|c| {
            let id = c["canonicalId"].as_str().unwrap_or_default().to_string();
            !id.is_empty() && seen.insert(id)
        })
        .cloned()
        .collect()
}

/// docresolver `extractRows`。
fn extract_rows(v: &Value) -> Vec<Value> {
    let Some(m) = v.as_object() else {
        return vec![];
    };
    for k in [
        "documents",
        "nodes",
        "items",
        "list",
        "records",
        "result",
        "data",
    ] {
        match m.get(k) {
            Some(Value::Array(a)) => return a.clone(),
            Some(n @ Value::Object(_)) => {
                let r = extract_rows(n);
                if !r.is_empty() {
                    return r;
                }
                return r;
            }
            _ => {}
        }
    }
    vec![]
}

use crate::products::common::first_str;

fn extract_candidates(rows: &[Value]) -> Vec<Value> {
    rows.iter()
        .filter_map(Value::as_object)
        .filter_map(|m| {
            let id = first_str(m, &["nodeId", "node_id", "docId", "doc_id", "id"]);
            if id.is_empty() {
                return None;
            }
            let mut c = json!({ "canonicalId": id, "product": "doc" });
            for (k, keys) in [
                ("name", &["name", "title", "docName", "fileName"][..]),
                (
                    "resourceType",
                    &["docType", "doc_type", "extension", "fileType", "type"][..],
                ),
                ("canonicalUrl", &["url", "docUrl", "nodeUrl", "webUrl"][..]),
                (
                    "containerId",
                    &["workspaceId", "spaceId", "folderId", "parentId"][..],
                ),
            ] {
                let s = first_str(m, keys);
                if !s.is_empty() {
                    c[k] = json!(s);
                }
            }
            Some(c)
        })
        .collect()
}

fn is_han(c: char) -> bool {
    matches!(c as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2A6DF
        | 0x2A700..=0x2EBEF | 0x30000..=0x3134F | 0x2F00..=0x2FDF | 0x2E80..=0x2EFF | 0x3005 | 0x3007 | 0x3021..=0x3029)
}

/// dws `docScriptProfile`：字数（汉字逐字、其他字母数字连续词计 1）、字符数、块类型统计。
fn script_profile(content: &str, format: &str) -> DtResult<Value> {
    let mut types: Map<String, Value> = Map::new();
    let mut bump = |k: &str| {
        let n = types.get(k).and_then(Value::as_i64).unwrap_or(0) + 1;
        types.insert(k.to_string(), json!(n));
    };
    let mut text = String::new();
    if format == "jsonml" {
        let tree: Value = serde_json::from_str(content).map_err(|_| verr("JSONML解析失败"))?;
        validate_jsonml_element(content)?;
        fn walk(v: &Value, text: &mut String, bump: &mut dyn FnMut(&str)) -> DtResult<()> {
            match v {
                Value::String(s) => text.push_str(s),
                Value::Array(a) => {
                    if a.len() < 2 {
                        return Err(verr("JSONML元素缺少标签或属性对象"));
                    }
                    let tag = a[0]
                        .as_str()
                        .filter(|t| !t.trim().is_empty())
                        .ok_or_else(|| verr("JSONML标签必须是非空字符串"))?;
                    if !a[1].is_object() {
                        return Err(verr("JSONML属性必须是对象"));
                    }
                    let inline = matches!(tag, "span" | "a" | "b" | "i" | "strong" | "em");
                    if !inline && tag != "root" && tag != "fragment" {
                        bump(tag);
                    }
                    for c in &a[2..] {
                        walk(c, text, bump)?;
                    }
                    if !inline {
                        text.push(' ');
                    }
                }
                _ => return Err(verr("JSONML子元素必须是文本或元素数组")),
            }
            Ok(())
        }
        walk(&tree, &mut text, &mut bump)?;
    } else {
        use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
        for ev in Parser::new_ext(content, Options::ENABLE_TABLES) {
            match ev {
                Event::Start(tag) => {
                    let k = match tag {
                        Tag::Paragraph => "paragraph",
                        Tag::Heading { .. } => "heading",
                        Tag::BlockQuote(_) => "blockquote",
                        Tag::CodeBlock(CodeBlockKind::Fenced(_)) => "fencedcodeblock",
                        Tag::CodeBlock(CodeBlockKind::Indented) => "codeblock",
                        Tag::List(_) => "list",
                        Tag::Item => "listitem",
                        Tag::Table(_) => "table",
                        Tag::TableHead => "tableheader",
                        Tag::TableRow => "tablerow",
                        Tag::TableCell => "tablecell",
                        Tag::HtmlBlock => "htmlblock",
                        _ => "",
                    };
                    if !k.is_empty() {
                        bump(k);
                    }
                }
                Event::End(end) => {
                    if matches!(
                        end,
                        TagEnd::Paragraph
                            | TagEnd::Heading(_)
                            | TagEnd::BlockQuote(_)
                            | TagEnd::CodeBlock
                            | TagEnd::List(_)
                            | TagEnd::Item
                            | TagEnd::Table
                            | TagEnd::TableHead
                            | TagEnd::TableRow
                            | TagEnd::TableCell
                            | TagEnd::HtmlBlock
                    ) {
                        text.push(' ');
                    }
                }
                Event::Rule => {
                    bump("thematicbreak");
                    text.push(' ');
                }
                Event::Text(s) | Event::Code(s) => text.push_str(&s),
                Event::SoftBreak | Event::HardBreak => text.push(' '),
                _ => {}
            }
        }
    }
    let block_count: i64 = types.values().filter_map(Value::as_i64).sum();
    let mut words = 0;
    let mut in_word = false;
    for c in text.chars() {
        if is_han(c) {
            words += 1;
            in_word = false;
        } else if c.is_alphanumeric() {
            if !in_word {
                words += 1;
            }
            in_word = true;
        } else {
            in_word = false;
        }
    }
    Ok(
        json!({ "word_count": words, "char_count": text.chars().count(), "block_count": block_count, "blocks": types }),
    )
}
