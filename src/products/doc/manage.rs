//! 搜索 / 列表 / 复制移动、评论、版本、模板、样式、权限与分享、白板卡片。
use std::time::Duration;

use serde_json::{json, Map, Value};

use super::*;
use crate::bot::{ApiResult, DingTalkBot};
use crate::dingtalk::resolver::{self, Need};
use crate::dingtalk::{DtError, DtResult};
use crate::products::oa::common::verr;

/* ------------------------------------------------------------------ */
/* 选项                                                                */
/* ------------------------------------------------------------------ */

/// `doc_search` 选项（`doc +search`）。默认只读一页；完整候选用 `page_all`。
#[derive(Debug, Clone, Default)]
pub struct DocSearchOptions {
    /// 搜索关键词；不传返回默认结果页
    pub query: Option<String>,
    /// 仅保留该文档文件夹的直接成员（要求 `page_all`，不能带 `cursor`）
    pub folder: Option<String>,
    /// 按扩展名过滤（如 adoc,axls,pdf）
    pub extensions: Vec<String>,
    /// 创建起点：RFC3339 带时区或 YYYY-MM-DD（UTC）；与 `created_from` 互斥
    pub created_after: Option<String>,
    /// 创建终点；与 `created_to` 互斥
    pub created_before: Option<String>,
    /// 访问起点；与 `visited_from` 互斥
    pub visited_after: Option<String>,
    /// 访问终点；与 `visited_to` 互斥
    pub visited_before: Option<String>,
    /// 每条结果的 metadata 里保留原始字段
    pub with_metadata: bool,
    /// 创建时间起始（毫秒）
    pub created_from: Option<i64>,
    /// 创建时间截止（毫秒）
    pub created_to: Option<i64>,
    /// 访问时间起始（毫秒）
    pub visited_from: Option<i64>,
    /// 访问时间截止（毫秒）
    pub visited_to: Option<i64>,
    /// 按创建者 userId 过滤
    pub creator_uids: Vec<String>,
    /// 按编辑者 userId 过滤
    pub editor_uids: Vec<String>,
    /// 按 @提及的 userId 过滤
    pub mentioned_uids: Vec<String>,
    /// 按知识库 ID 过滤
    pub workspace_ids: Vec<String>,
    /// 每页数量（默认 10，最大 30）
    pub limit: Option<i64>,
    /// 分页游标（上次结果的 nextCursor）
    pub cursor: Option<String>,
    /// 有界读取全部后续页
    pub page_all: bool,
    /// 最多页数（默认 20，仅 page_all）
    pub max_pages: Option<i64>,
    /// 最多条数（默认 500，仅 page_all）
    pub max_items: Option<i64>,
}

/// `doc_list` 选项（`doc +list`）。
#[derive(Debug, Clone, Default)]
pub struct DocListOptions {
    /// 文档文件夹 nodeId 或 alidocs 文件夹 URL
    pub folder: Option<String>,
    /// 知识库 ID
    pub workspace: Option<String>,
    /// 每页数量（默认 50，最大 50）
    pub limit: Option<i64>,
    /// 分页游标
    pub cursor: Option<String>,
    /// 有界读取全部后续页
    pub page_all: bool,
    /// 最多页数（默认 20，仅 page_all）
    pub max_pages: Option<i64>,
    /// 最多条数（默认 500，仅 page_all）
    pub max_items: Option<i64>,
}

/// `doc_comment_list` 选项（`doc +comment-list`）。
#[derive(Debug, Clone, Default)]
pub struct DocCommentListOptions {
    /// 文档 ID 或 URL（必填）
    pub node: String,
    /// 每页数量（默认 50，最大 50）
    pub limit: Option<i64>,
    /// 分页游标（上一页的 nextToken）
    pub cursor: Option<String>,
    /// 评论类型：global（全文）/ inline（划词）
    pub comment_type: Option<String>,
    /// 解决状态：resolved / unresolved
    pub resolve_status: Option<String>,
}

/// `doc_comment_create` / `doc_comment_create_inline` 选项（`doc +comment-create` / `+comment-create-inline`）。
///
/// `selection` 与 `block_id/start/end` 高级通道互斥；`block_id/start/end` 必须一起提供；selection 必须唯一匹配。
#[derive(Debug, Clone, Default)]
pub struct DocCommentCreateOptions {
    /// 文档 ID 或 URL（必填）
    pub node: String,
    /// 评论文字（必填）
    pub content: String,
    /// 划词：完整文字或 `前缀...后缀`
    pub selection: Option<String>,
    /// 高级通道：块 ID
    pub block_id: Option<String>,
    /// 块内 UTF-16 起始偏移
    pub start: Option<i64>,
    /// 块内 UTF-16 结束偏移（须大于 start）
    pub end: Option<i64>,
    /// 可选引用原文；会与块内真实文本交叉校验
    pub selected_text: Option<String>,
    /// 被 @ 的用户 uid
    pub mention: Option<Vec<String>>,
}

/// `doc_comment_reply` 选项（`doc +comment-reply`）。
#[derive(Debug, Clone, Default)]
pub struct DocCommentReplyOptions {
    /// 文档 ID 或 URL（必填）
    pub node: String,
    /// 被回复评论的 commentKey（必填）
    pub comment_key: String,
    /// 回复内容（表情回复时填钉钉表情名称）
    pub content: String,
    /// 作为表情贴图回复
    pub emoji: bool,
    /// 被 @ 的用户 uid
    pub mention: Option<Vec<String>>,
}

/// `doc_comment_update` 选项（`doc +comment-update`）。
#[derive(Debug, Clone, Default)]
pub struct DocCommentUpdateOptions {
    /// 文档 ID 或 URL（必填）
    pub node: String,
    /// 评论 commentKey（必填）
    pub comment_key: String,
    /// 更新后的正文（必填）
    pub content: String,
    /// 被 @ 的用户 uid
    pub mention: Option<Vec<String>>,
}

/// `doc_comment_list_replies` 选项（`doc comment list-replies`）。
#[derive(Debug, Clone, Default)]
pub struct DocCommentListRepliesOptions {
    /// 文档 ID 或 URL（必填）
    pub node: String,
    /// comment list 返回的 topicId（必填）
    pub topic_id: String,
    /// 父评论 commentKey（必填）
    pub comment_key: String,
    /// 本次最多返回的直接子回复数 1-50（默认 20）
    pub page_size: Option<i64>,
    /// 上页返回的 nextPageToken
    pub page_token: Option<String>,
}

/// `doc_template_list` 选项（`doc +template-list`）。
#[derive(Debug, Clone, Default)]
pub struct DocTemplateListOptions {
    /// 模板来源：MY（默认）/ PUBLIC
    pub source: Option<String>,
    /// 每页数量（默认 20）
    pub limit: Option<i64>,
    /// 分页游标
    pub cursor: Option<String>,
    /// 有界读取全部后续页
    pub page_all: bool,
    /// 最多页数（默认 20，仅 page_all）
    pub max_pages: Option<i64>,
    /// 最多条数（默认 500，仅 page_all）
    pub max_items: Option<i64>,
}

/// `doc_template_search` 选项（`doc +template-search`）。
#[derive(Debug, Clone, Default)]
pub struct DocTemplateSearchOptions {
    /// 搜索关键词（必填）
    pub query: String,
    /// 模板来源：MY / PUBLIC
    pub source: Option<String>,
    /// 返回数量上限（默认 50）
    pub limit: Option<i64>,
    /// 分页游标
    pub cursor: Option<String>,
}

/// `doc_template_apply` / `doc_create_from_template` 选项（`doc +template-apply` / `+create-from-template`）。
#[derive(Debug, Clone, Default)]
pub struct DocTemplateApplyOptions {
    /// 模板 ID（template_apply 必填；create_from_template 与 query 二选一）
    pub template_id: Option<String>,
    /// 仅 create_from_template：先搜索，唯一命中才创建
    pub query: Option<String>,
    /// 仅 create_from_template：模板来源 MY / PUBLIC
    pub source: Option<String>,
    /// 新文档名称
    pub name: Option<String>,
    /// 目标文件夹 ID
    pub folder: Option<String>,
    /// 目标知识库 ID
    pub workspace: Option<String>,
}

/// `doc_access_grant` / `doc_access_change` / `doc_access_revoke` / `doc_grant_and_share` 选项。
#[derive(Debug, Clone, Default)]
pub struct DocAccessOptions {
    /// 文档 ID 或 URL（必填）
    pub node: String,
    /// 协作者姓名（逐个在通讯录唯一解析）
    pub to: Vec<String>,
    /// 目标角色：READER（默认）/ DOWNLOADER / EDITOR / MANAGER（revoke 不用）
    pub role: Option<String>,
    /// 可选知识库 ID
    pub workspace: Option<String>,
    /// 仅 grant_and_share：文档链接（必填）
    pub url: Option<String>,
    /// 仅 grant_and_share：附言
    pub note: Option<String>,
    /// 仅 grant_and_share：消息是否带 AI 角标；None 用 [`crate::BotOptions::ai_tag`]
    pub ai_tag: Option<bool>,
}

/// `doc_whiteboard_insert` 选项（`doc whiteboard insert`）。`ref_block` 与 `parent_block` 互斥。
#[derive(Debug, Clone, Default)]
pub struct DocWhiteboardInsertOptions {
    /// 文档 ID 或 URL（必填）
    pub node: String,
    /// 参照块 UUID（同级插入，配合 where_）
    pub ref_block: Option<String>,
    /// before / after（默认 after，配合 ref_block）
    pub where_: Option<String>,
    /// 父容器 UUID（容器内插入，与 index 配合）
    pub parent_block: Option<String>,
    /// 位置索引
    pub index: Option<i64>,
}

/* ------------------------------------------------------------------ */
/* 投影                                                                */
/* ------------------------------------------------------------------ */

/// dws `docResolveList`。
fn resolve_list(v: &Value) -> Vec<Value> {
    let Some(m) = v.as_object() else {
        return vec![];
    };
    for k in [
        "nodes",
        "documents",
        "list",
        "items",
        "result",
        "data",
        "records",
    ] {
        match m.get(k) {
            Some(Value::Array(a)) => return a.clone(),
            Some(Value::Object(inner)) => {
                for ik in [
                    "nodes",
                    "documents",
                    "list",
                    "items",
                    "records",
                    "result",
                    "data",
                ] {
                    if let Some(a) = inner.get(ik).and_then(Value::as_array) {
                        return a.clone();
                    }
                }
            }
            _ => {}
        }
    }
    vec![]
}

fn project_rows(v: &Value, fields: &[(&str, &[&str])]) -> Vec<Value> {
    resolve_list(v)
        .iter()
        .filter_map(Value::as_object)
        .filter_map(|m| {
            let mut row = Map::new();
            for (dst, keys) in fields {
                if let Some(x) = doc_first(m, keys) {
                    row.insert((*dst).into(), x.clone());
                }
            }
            (!row.is_empty()).then_some(Value::Object(row))
        })
        .collect()
}

const SEARCH_FIELDS: [(&str, &[&str]); 6] = [
    ("nodeId", &["nodeId", "node_id", "id", "docId", "doc_id"]),
    ("name", &["name", "title", "docName", "fileName"]),
    (
        "docType",
        &["docType", "doc_type", "type", "extension", "fileType"],
    ),
    ("url", &["url", "docUrl", "nodeUrl", "webUrl"]),
    (
        "creatorId",
        &["creatorId", "creatorUserId", "creator_user_id", "creator"],
    ),
    (
        "modifiedTime",
        &[
            "modifiedTime",
            "gmtModified",
            "visitedTime",
            "updateTime",
            "modifyTime",
        ],
    ),
];

/// dws `searchDocsProject`。
fn search_project(v: &Value) -> DtResult<Vec<Value>> {
    Ok(project_rows(v, &SEARCH_FIELDS))
}

/// dws `searchDocsProjectWithMetadata`：按稳定 ID 关联原始记录。
fn search_project_meta(v: &Value) -> DtResult<Vec<Value>> {
    let raw = resolve_list(v);
    let mut out = project_rows(v, &SEARCH_FIELDS);
    for row in out.iter_mut() {
        let Some(id) = row.get("nodeId").map(value_text) else {
            continue;
        };
        let found = raw.iter().filter_map(Value::as_object).find(|m| {
            doc_first(m, &["nodeId", "node_id", "id", "docId", "doc_id"]).map(value_text)
                == Some(id.clone())
        });
        if let Some(m) = found {
            row["metadata"] = Value::Object(m.clone());
        }
    }
    Ok(out)
}

fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// dws `listNodesProject`。
fn list_nodes_project(v: &Value) -> DtResult<Vec<Value>> {
    Ok(project_rows(
        v,
        &[
            ("nodeId", &["nodeId", "node_id", "id", "docId", "doc_id"]),
            ("name", &["name", "title", "nodeName", "fileName"]),
            (
                "nodeType",
                &["nodeType", "node_type", "docType", "type", "extension"],
            ),
            ("url", &["url", "nodeUrl", "docUrl", "webUrl"]),
        ],
    ))
}

/// dws `collectTemplateCandidates`：任意深度带 templateId 的对象，按 (name, templateId) 排序。
fn template_candidates(v: &Value) -> Vec<Value> {
    fn s(m: &Map<String, Value>, keys: &[&str]) -> String {
        keys.iter()
            .find_map(|k| {
                m.get(*k)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|x| !x.is_empty())
            })
            .unwrap_or_default()
            .to_string()
    }
    fn walk(v: &Value, seen: &mut std::collections::HashSet<String>, out: &mut Vec<Value>) {
        match v {
            Value::Object(m) => {
                let id = s(m, &["templateId", "template_id"]);
                if !id.is_empty() && seen.insert(id.clone()) {
                    let mut c = json!({ "templateId": id });
                    for (k, keys) in [
                        ("name", &["templateName", "name", "title"][..]),
                        ("source", &["templateSource", "source"][..]),
                        ("description", &["description", "summary"][..]),
                    ] {
                        let x = s(m, keys);
                        if !x.is_empty() {
                            c[k] = json!(x);
                        }
                    }
                    out.push(c);
                }
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                for k in keys {
                    walk(&m[k], seen, out);
                }
            }
            Value::Array(a) => a.iter().for_each(|c| walk(c, seen, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(v, &mut std::collections::HashSet::new(), &mut out);
    sort_templates(&mut out);
    out
}

fn sort_templates(v: &mut [Value]) {
    v.sort_by(|a, b| {
        let k = |x: &Value| {
            (
                x["name"].as_str().unwrap_or_default().to_string(),
                x["templateId"].as_str().unwrap_or_default().to_string(),
            )
        };
        k(a).cmp(&k(b))
    });
}

fn template_project(v: &Value) -> DtResult<Vec<Value>> {
    Ok(template_candidates(v))
}

/// dws `parseDocSearchTime`：毫秒整数 / RFC3339 / YYYY-MM-DD（UTC）。
fn parse_search_time(raw: &str) -> DtResult<i64> {
    let s = raw.trim();
    if let Ok(n) = s.parse::<i64>() {
        return Ok(n);
    }
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(s) {
        return Ok(t.timestamp_millis());
    }
    if let Ok(d) = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return Ok(d.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp_millis());
    }
    Err(verr("时间须为带时区RFC3339或YYYY-MM-DD（UTC）"))
}

/// dws `commentreaction.Validate`：钉钉表情名称白名单。
fn validate_reaction(v: &str) -> DtResult<()> {
    const NAMES: &[&str] = &[
        "微笑",
        "可爱",
        "憨笑",
        "色",
        "发呆",
        "老板",
        "傻笑",
        "流泪",
        "害羞",
        "闭嘴",
        "睡",
        "大哭",
        "尴尬",
        "感谢",
        "拒绝",
        "赞",
        "鼓掌",
        "打招呼",
        "666",
        "抱拳",
        "握手",
        "OK",
        "胜利",
        "向左",
        "向右",
        "向上",
        "向下",
        "来呀",
        "一点点",
        "捏住",
        "比心",
        "送花花",
        "加油干",
        "调皮",
        "大笑",
        "惊讶",
        "流汗",
        "奋斗",
        "口罩",
        "生病",
        "吐",
        "难过",
        "抓狂",
        "右哼哼",
        "太阳",
        "月亮",
        "强",
        "弱",
        "彩带",
        "蛋糕",
        "骷髅",
        "撇嘴",
        "鄙视",
        "嘘",
        "思考",
        "亲亲",
        "无奈",
        "感冒",
        "对不起",
        "再见",
        "投降",
        "哼",
        "欠扁",
        "拜托",
        "可怜",
        "舒服",
        "爱意",
        "财迷",
        "迷惑",
        "委屈",
        "灵感",
        "天使",
        "鬼脸",
        "凄凉",
        "郁闷",
        "坏笑",
        "算账",
        "PK",
        "忍者",
        "衰",
        "炸弹",
        "笑哭",
        "嘿嘿",
        "捂脸哭",
        "抠鼻",
        "流鼻血",
        "呲牙",
        "吃瓜",
        "彩虹",
        "耶",
        "发怒",
        "捂眼睛",
        "推眼镜",
        "暗中观察",
        "脑暴",
        "冷笑",
        "热",
        "开心",
        "惊喜",
        "回头",
        "白眼",
        "一团乱麻",
        "黑眼圈",
        "裂开",
        "恭喜",
        "费解",
        "收到",
        "快来",
        "敲打",
        "捧脸",
        "Get",
        "客服",
        "AR",
        "小蜜蜂",
        "虎虎生威",
        "兔飞猛进",
        "龙头老大",
        "蛇来运转",
        "马上来财",
        "专注",
        "忙疯了",
        "等一等",
        "一脸苦笑",
        "王之蔑视",
        "洪荒之力",
        "向左看",
        "向右看",
        "YYDS",
        "这边请",
        "弹射下班",
        "退退退",
        "在吗",
        "让人头大",
        "摊手",
        "抱抱",
        "举手",
        "开车",
        "抱大腿",
        "跪了",
        "鞠躬",
        "选我",
        "元气满满",
        "会议",
        "猫咪",
        "二哈",
        "狗子",
        "三多",
        "承让",
        "撒花",
        "礼物",
        "生日快乐",
        "爱心",
        "心碎",
        "嘴唇",
        "鲜花",
        "残花",
        "干杯",
        "咖啡",
        "奶茶",
        "茶",
        "OKR",
        "KPI",
        "100分",
        "对勾",
        "打叉",
        "气泡",
        "加一",
        "Done",
        "钉子",
        "出差",
        "高铁",
        "火箭",
        "邮件",
        "文档",
        "演示",
        "表格",
        "废纸篓",
        "手机",
        "时间",
        "静音",
        "公文包",
        "地球",
        "碳减排",
        "回收标志",
        "幼苗",
        "红包",
        "锦鲤",
        "福",
        "灯笼",
        "爆竹",
        "烟花",
        "恭喜发财",
        "月饼",
        "鸡腿",
        "休假",
        "火",
        "点赞",
        "平安健康",
        "定胜",
    ];
    if v != v.trim() || !NAMES.contains(&v) {
        return Err(verr(
            "--reaction/--content 必须是受支持的钉钉表情名称（如 憨笑、鼓掌、比心、赞），不要传 Unicode Emoji 或任意文本",
        )
        .with_code("unsupported_comment_reaction"));
    }
    Ok(())
}

use crate::products::common::utf16_len;

/// dws `sliceUTF16Range`：拒绝切开代理对。
fn slice_utf16(text: &str, start: i64, end: i64) -> Option<String> {
    let units: Vec<u16> = text.encode_utf16().collect();
    if start < 0 || end <= start || end as usize > units.len() {
        return None;
    }
    let (s, e) = (start as usize, end as usize);
    let high = |u: u16| (0xD800..=0xDBFF).contains(&u);
    let low = |u: u16| (0xDC00..=0xDFFF).contains(&u);
    if s > 0 && s < units.len() && high(units[s - 1]) && low(units[s]) {
        return None;
    }
    if e > 0 && e < units.len() && high(units[e - 1]) && low(units[e]) {
        return None;
    }
    String::from_utf16(&units[s..e]).ok()
}

/// dws `collectBlockText`：blockId → 文本。
fn collect_block_text(
    v: &Value,
    inherited: &str,
    out: &mut std::collections::HashMap<String, String>,
) {
    match v {
        Value::Object(m) => {
            let id = block_identity(m, inherited);
            if let Some(s) = m.get("text").and_then(Value::as_str) {
                if !id.is_empty() {
                    out.insert(id.clone(), s.to_string());
                }
            }
            m.values().for_each(|c| collect_block_text(c, &id, out));
        }
        Value::Array(a) => a.iter().for_each(|c| collect_block_text(c, inherited, out)),
        _ => {}
    }
}

#[derive(Debug, Clone)]
struct SelectionMatch {
    block_id: String,
    text: String,
    selected: String,
    start: usize,
    end: usize,
}

/// 从 `from` 起所有（可重叠）出现位置的字节偏移。
fn find_all(text: &str, needle: &str, from: usize) -> Vec<usize> {
    let mut out = Vec::new();
    let mut pos = from;
    while pos <= text.len() {
        let Some(i) = text[pos..].find(needle) else {
            break;
        };
        let at = pos + i;
        out.push(at);
        pos = at + text[at..].chars().next().map(char::len_utf8).unwrap_or(1);
        if needle.is_empty() {
            break;
        }
    }
    out
}

/// dws `findSelectionMatches`：完整文字，或 `前缀...后缀`。
fn find_selection_matches(v: &Value, selection: &str) -> Vec<SelectionMatch> {
    if selection.is_empty() {
        return vec![];
    }
    let split = selection.split_once("...");
    let mut out = Vec::new();
    fn walk(
        v: &Value,
        inherited: &str,
        selection: &str,
        split: Option<(&str, &str)>,
        out: &mut Vec<SelectionMatch>,
    ) {
        match v {
            Value::Object(m) => {
                let id = block_identity(m, inherited);
                if let (Some(text), false) = (m.get("text").and_then(Value::as_str), id.is_empty())
                {
                    let mut add = |s: usize, e: usize| {
                        out.push(SelectionMatch {
                            block_id: id.clone(),
                            text: text.to_string(),
                            selected: text[s..e].to_string(),
                            start: utf16_len(&text[..s]),
                            end: utf16_len(&text[..e]),
                        })
                    };
                    match split {
                        None => {
                            for s in find_all(text, selection, 0) {
                                add(s, s + selection.len());
                            }
                        }
                        Some((prefix, suffix)) => {
                            let starts = if prefix.is_empty() {
                                vec![0]
                            } else {
                                find_all(text, prefix, 0)
                            };
                            for s in starts {
                                if suffix.is_empty() {
                                    if s < text.len() {
                                        add(s, text.len());
                                    }
                                    continue;
                                }
                                for si in find_all(text, suffix, s + prefix.len()) {
                                    add(s, si + suffix.len());
                                }
                            }
                        }
                    }
                }
                m.values().for_each(|c| walk(c, &id, selection, split, out));
            }
            Value::Array(a) => a
                .iter()
                .for_each(|c| walk(c, inherited, selection, split, out)),
            _ => {}
        }
    }
    walk(v, "", selection, split, &mut out);
    out
}

fn first_text(m: &Map<String, Value>, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|k| m.get(*k).and_then(Value::as_str))
        .unwrap_or_default()
        .to_string()
}

/// dws `projectReviewComments`。
fn project_review(comments: &Value, blocks: &Value) -> Vec<Value> {
    let mut text = std::collections::HashMap::new();
    collect_block_text(blocks, "", &mut text);
    let mut out = Vec::new();
    fn walk(
        v: &Value,
        blocks: &Value,
        text: &std::collections::HashMap<String, String>,
        out: &mut Vec<Value>,
    ) {
        match v {
            Value::Object(m) => {
                let key = first_text(m, &["commentKey", "commentId"]);
                if !key.is_empty() {
                    let mut block_id = first_text(m, &["blockId"]);
                    let selected = first_text(m, &["selectedText", "quote"]);
                    if block_id.is_empty() && !selected.is_empty() {
                        let ms = find_selection_matches(blocks, &selected);
                        if ms.len() == 1 {
                            block_id = ms[0].block_id.clone();
                        }
                    }
                    out.push(json!({
                        "commentKey": key,
                        "content": first_text(m, &["content", "text"]),
                        "selectedText": selected,
                        "context": text.get(&block_id).cloned().unwrap_or_default(),
                        "blockId": block_id,
                        "replies": m.get("replies").cloned().unwrap_or(Value::Null),
                    }));
                    return;
                }
                m.values().for_each(|c| walk(c, blocks, text, out));
            }
            Value::Array(a) => a.iter().for_each(|c| walk(c, blocks, text, out)),
            _ => {}
        }
    }
    walk(comments, blocks, &text, &mut out);
    out
}

/* ---------------- 版本回滚证据 ---------------- */

const ECHO_KEYS: [&str; 11] = [
    "args",
    "arguments",
    "input",
    "inputs",
    "params",
    "parameters",
    "request",
    "requestbody",
    "requestparams",
    "toolargs",
    "toolarguments",
];

fn norm_key(k: &str) -> String {
    k.replace(['_', '-'], "").to_lowercase()
}

fn version_number_matches(v: &Value, target: i64) -> bool {
    match v {
        Value::Number(_) => json_int(v) == Some(target) && v.as_f64() == Some(target as f64),
        Value::String(s) => s.trim().parse::<i64>().ok() == Some(target),
        _ => false,
    }
}

fn version_evidence(v: &Value, target: i64, accepted: &[&str]) -> bool {
    match v {
        Value::Object(m) => m.iter().any(|(k, c)| {
            let n = norm_key(k);
            if ECHO_KEYS.contains(&n.as_str()) {
                return false;
            }
            (accepted.contains(&n.as_str()) && version_number_matches(c, target))
                || version_evidence(c, target, accepted)
        }),
        Value::Array(a) => a.iter().any(|c| version_evidence(c, target, accepted)),
        _ => false,
    }
}

fn revert_explicit_failure(v: &Value) -> bool {
    match v {
        Value::Object(m) => m.iter().any(|(k, c)| {
            let n = norm_key(k);
            if ECHO_KEYS.contains(&n.as_str()) {
                return false;
            }
            if (n == "success" || n == "ok")
                && (c.as_bool() == Some(false)
                    || c.as_str()
                        .is_some_and(|s| s.trim().eq_ignore_ascii_case("false")))
            {
                return true;
            }
            if n == "status" || n == "state" {
                if let Some(s) = c.as_str() {
                    if matches!(
                        s.trim().to_lowercase().as_str(),
                        "fail"
                            | "failed"
                            | "failure"
                            | "error"
                            | "errored"
                            | "reject"
                            | "rejected"
                            | "deny"
                            | "denied"
                            | "cancel"
                            | "cancelled"
                            | "canceled"
                            | "abort"
                            | "aborted"
                    ) {
                        return true;
                    }
                }
            }
            if n == "errorcode" || n == "code" {
                let bad = match c {
                    Value::String(s) => {
                        let s = s.trim().to_lowercase();
                        if matches!(s.as_str(), "" | "ok" | "success" | "succeed" | "succeeded") {
                            false
                        } else if let Ok(p) = s.parse::<i64>() {
                            p != 0 && !(200..300).contains(&p)
                        } else {
                            true
                        }
                    }
                    Value::Number(x) => x
                        .as_f64()
                        .is_some_and(|f| f != 0.0 && !(200.0..300.0).contains(&f)),
                    _ => false,
                };
                if bad {
                    return true;
                }
            }
            revert_explicit_failure(c)
        }),
        Value::Array(a) => a.iter().any(revert_explicit_failure),
        _ => false,
    }
}

/// dws `containsVersion`。
fn contains_version(v: &Value, target: i64) -> bool {
    match v {
        Value::Object(m) => m.iter().any(|(k, c)| {
            let n = k.replace('_', "").to_lowercase();
            (matches!(n.as_str(), "version" | "versionnumber" | "revision")
                && version_number_matches(c, target))
                || contains_version(c, target)
        }),
        Value::Array(a) => a.iter().any(|c| contains_version(c, target)),
        _ => false,
    }
}

/* ---------------- 权限 ---------------- */

#[derive(Debug, Clone)]
struct DocUser {
    user_id: String,
    open_id: String,
    name: String,
}

fn user_label(u: &DocUser) -> String {
    format!("{}({})", u.name, u.user_id)
}

fn collect_permission_user_ids(v: &Value, into: &mut std::collections::HashSet<String>) {
    match v {
        Value::Object(m) => {
            for (k, c) in m {
                if k == "userId" || k == "id" {
                    if let Some(s) = c.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        into.insert(s.to_string());
                    }
                }
                collect_permission_user_ids(c, into);
            }
        }
        Value::Array(a) => a.iter().for_each(|c| collect_permission_user_ids(c, into)),
        _ => {}
    }
}

fn role_rank(role: &str) -> i32 {
    match role.trim().to_uppercase().as_str() {
        "READER" => 1,
        "DOWNLOADER" => 2,
        "EDITOR" => 3,
        "MANAGER" => 4,
        "OWNER" => 5,
        _ => 0,
    }
}

fn collect_permission_roles(v: &Value, into: &mut std::collections::HashMap<String, String>) {
    match v {
        Value::Object(m) => {
            let pick = |keys: &[&str]| {
                keys.iter()
                    .find_map(|k| {
                        m.get(*k)
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    })
                    .unwrap_or_default()
                    .to_string()
            };
            let role = pick(&[
                "roleId",
                "roleID",
                "role",
                "permissionRole",
                "permissionType",
                "roleType",
            ]);
            let mut uid = pick(&["userId", "userID", "memberId", "targetId", "uid"]);
            if uid.is_empty() && !role.is_empty() {
                uid = pick(&["id"]);
            }
            if !uid.is_empty() && !role.is_empty() {
                let prev = into.get(&uid).cloned().unwrap_or_default();
                if prev.is_empty() || role_rank(&role) > role_rank(&prev) {
                    into.insert(uid, role);
                }
            }
            m.values().for_each(|c| collect_permission_roles(c, into));
        }
        Value::Array(a) => a.iter().for_each(|c| collect_permission_roles(c, into)),
        _ => {}
    }
}

/// dws `shareDocBuildText`。
fn share_text(url: &str, note: &str) -> String {
    let mut s = format!("[文档]({url})");
    if !note.trim().is_empty() {
        s.push_str("\n\n");
        s.push_str(note);
    }
    s
}

fn access_envelope(operation: &str, data: Value) -> Value {
    json!({ "ok": true, "status": "success", "operation": operation, "data": data, "warnings": [],
            "compensation": { "available": false, "reason": "cross-product writes are not transactional" } })
}

/* ------------------------------------------------------------------ */
/* 方法                                                                */
/* ------------------------------------------------------------------ */

impl DingTalkBot {
    /// 按关键词或过滤条件搜索有权限的文档（dws `doc +search`；兼容 dws `doc search`）。
    ///
    /// `search_documents`（keyword、extensions、时间范围、人员、知识库过滤；pageSize / pageToken 分页），投影为
    /// `{nodeId,name,docType,url,creatorId,modifiedTime}`。`folder` 时再完整读取 `list_nodes` 只保留该文件夹直接成员。只读。
    pub async fn doc_search(&self, o: DocSearchOptions) -> ApiResult {
        let r = async {
            let mut o = o;
            let folder = o.folder.as_deref().map(str::trim).map(str::to_string);
            if folder.as_deref() == Some("") {
                return Err(verr("folder不能为空").into());
            }
            if folder.is_some() && (!o.page_all || o.cursor.is_some()) {
                return Err(
                    verr("folder筛选要求--page-all从首页读取完整候选，不能使用cursor").into(),
                );
            }
            for (text, ms, a, b) in [
                (
                    o.created_after.clone(),
                    &mut o.created_from,
                    "created-after",
                    "created-from",
                ),
                (
                    o.created_before.clone(),
                    &mut o.created_to,
                    "created-before",
                    "created-to",
                ),
                (
                    o.visited_after.clone(),
                    &mut o.visited_from,
                    "visited-after",
                    "visited-from",
                ),
                (
                    o.visited_before.clone(),
                    &mut o.visited_to,
                    "visited-before",
                    "visited-to",
                ),
            ] {
                if let Some(text) = text {
                    if ms.is_some() {
                        return Err(verr(format!(
                            "时间文本参数与毫秒参数不能同时指定: --{a} / --{b}"
                        ))
                        .into());
                    }
                    *ms = Some(parse_search_time(&text)?);
                }
            }
            for (from, to) in [
                (o.created_from, o.created_to),
                (o.visited_from, o.visited_to),
            ] {
                if let (Some(f), Some(t)) = (from, to) {
                    if f > t {
                        return Err(verr("时间起点不能晚于终点").into());
                    }
                }
            }
            validate_auto_pagination(o.page_all, o.max_pages, o.max_items)?;
            let mut params = Map::new();
            put_str(&mut params, "keyword", &opt(&o.query));
            for (k, v) in [
                ("createdTimeFrom", o.created_from),
                ("createdTimeTo", o.created_to),
                ("visitedTimeFrom", o.visited_from),
                ("visitedTimeTo", o.visited_to),
            ] {
                if let Some(v) = v {
                    params.insert(k.into(), json!(v));
                }
            }
            for (k, v) in [
                ("extensions", &o.extensions),
                ("creatorUserIds", &o.creator_uids),
                ("editorUserIds", &o.editor_uids),
                ("mentionedUserIds", &o.mentioned_uids),
                ("workspaceIds", &o.workspace_ids),
            ] {
                if !v.is_empty() {
                    params.insert(k.into(), json!(non_empty_list(v)));
                }
            }
            let project: Project = if o.with_metadata {
                search_project_meta
            } else {
                search_project
            };
            let size = o.limit.filter(|l| *l != 0).unwrap_or(10);
            let mut result = self
                .doc_collect_pages(
                    "search_documents",
                    "documents",
                    params,
                    project,
                    PageOpts {
                        page_all: o.page_all,
                        page_size: size,
                        max_pages: o.max_pages.unwrap_or(20),
                        max_items: o.max_items.unwrap_or(500),
                        cursor: opt(&o.cursor),
                        ..Default::default()
                    },
                )
                .await?;
            if let Some(folder) = folder {
                if result["complete"] != json!(true) {
                    return Err(DtError::api("搜索候选未完整，无法证明文件夹筛选结果").into());
                }
                let mut base = Map::new();
                base.insert("folderId".into(), json!(folder));
                let nodes = self
                    .doc_collect_pages(
                        "list_nodes",
                        "nodes",
                        base,
                        list_nodes_project,
                        PageOpts {
                            page_all: true,
                            page_size: 50,
                            max_pages: o.max_pages.unwrap_or(20),
                            max_items: o.max_items.unwrap_or(500),
                            ..Default::default()
                        },
                    )
                    .await?;
                if nodes["complete"] != json!(true) {
                    return Err(DtError::api("文件夹成员未完整，无法筛选").into());
                }
                let mut allowed = std::collections::HashSet::new();
                for n in nodes["nodes"].as_array().cloned().unwrap_or_default() {
                    let id = n["nodeId"].as_str().unwrap_or_default().to_string();
                    if id.is_empty() {
                        return Err(DtError::api("文件夹成员缺少nodeId").into());
                    }
                    allowed.insert(id);
                }
                let mut items = Vec::new();
                for it in result["documents"].as_array().cloned().unwrap_or_default() {
                    let id = it["nodeId"].as_str().unwrap_or_default().to_string();
                    if id.is_empty() {
                        return Err(DtError::api("搜索结果缺少nodeId").into());
                    }
                    if allowed.contains(&id) {
                        items.push(it);
                    }
                }
                result["count"] = json!(items.len());
                result["documents"] = json!(items);
                result["folderScope"] = json!("direct_children");
            }
            Ok(result)
        }
        .await;
        finish(P, "search_documents", r)
    }

    /// 按关键词搜索云文档并投影为 标题/URL/类型/token（dws `doc +find-doc`，兼容入口；新场景用 [`Self::doc_search`]）。
    ///
    /// `search_documents`（keyword，limit>0 时 pageSize）。没搜到时 `ok=false`。只读。
    pub async fn doc_find(&self, query: &str, limit: Option<i64>) -> ApiResult {
        let r = async {
            let q = req(query, "query")?;
            let mut params = json!({ "keyword": q });
            if let Some(n) = limit.filter(|n| *n > 0) {
                params["pageSize"] = json!(n);
            }
            let data = self.doc_rcall(P, "search_documents", params).await?;
            let mut container = &data;
            for w in ["result", "data"] {
                if let Some(inner) = container.get(w).filter(|x| x.is_object()) {
                    container = inner;
                }
            }
            let mut items: Vec<Value> = Vec::new();
            if let Some(m) = container.as_object() {
                let list = [
                    "documents",
                    "docs",
                    "items",
                    "list",
                    "results",
                    "records",
                    "nodes",
                ]
                .iter()
                .find_map(|k| m.get(*k).and_then(Value::as_array))
                .or_else(|| m.values().find_map(Value::as_array));
                if let Some(a) = list {
                    items = a.iter().filter(|x| x.is_object()).cloned().collect();
                }
            }
            let pick = |m: &Value, keys: &[&str]| {
                keys.iter()
                    .find_map(|k| {
                        m.get(*k)
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    })
                    .unwrap_or_default()
                    .to_string()
            };
            let results: Vec<Value> = items
                .iter()
                .map(|m| {
                    json!({
                        "title": pick(m, &["title", "name", "docName", "subject"]),
                        "url": pick(m, &["url", "docUrl", "link", "webUrl"]),
                        "type": pick(m, &["docType", "type", "dentryType", "fileType"]),
                        "token": pick(m, &["docId", "token", "nodeId", "dentryId", "id"]),
                    })
                })
                .collect();
            if results.is_empty() {
                return Err(verr("没搜到文档").into());
            }
            Ok(json!({ "documents": results, "count": results.len() }))
        }
        .await;
        finish(P, "search_documents", r)
    }

    /// 列出文件夹或知识库下的直接子节点（dws `doc +list`；兼容 dws `doc list`）。
    ///
    /// `list_nodes`（folderId / workspaceId；pageSize 默认 50），投影为 `{nodeId,name,nodeType,url}`。只读。
    pub async fn doc_list(&self, o: DocListOptions) -> ApiResult {
        let r = async {
            validate_auto_pagination(o.page_all, o.max_pages, o.max_items)?;
            let mut params = Map::new();
            if let Some(f) = &o.folder {
                params.insert("folderId".into(), json!(f.trim()));
            }
            if let Some(w) = &o.workspace {
                params.insert("workspaceId".into(), json!(w.trim()));
            }
            self.doc_collect_pages(
                "list_nodes",
                "nodes",
                params,
                list_nodes_project,
                PageOpts {
                    page_all: o.page_all,
                    page_size: o.limit.filter(|l| *l != 0).unwrap_or(50),
                    max_pages: o.max_pages.unwrap_or(20),
                    max_items: o.max_items.unwrap_or(500),
                    cursor: opt(&o.cursor),
                    ..Default::default()
                },
            )
            .await
        }
        .await;
        finish(P, "list_nodes", r)
    }

    /// 复制文档 / 文件到指定文件夹或知识库（dws `doc +copy`，`copy_document`）。写操作。
    pub async fn doc_copy(
        &self,
        node: &str,
        folder: Option<&str>,
        workspace: Option<&str>,
    ) -> ApiResult {
        let args = transfer_args(node, folder, workspace);
        self.doc_write("复制文档", P, "copy_document", args).await
    }

    /// 移动文档 / 文件到指定文件夹或知识库（dws `doc +move`，`move_document`）。写操作。
    pub async fn doc_move(
        &self,
        node: &str,
        folder: Option<&str>,
        workspace: Option<&str>,
    ) -> ApiResult {
        let args = transfer_args(node, folder, workspace);
        self.doc_write("移动文档", P, "move_document", args).await
    }

    /// 查询文档评论列表（dws `doc +comment-list`，`doc-comment/list_comments`）。只读，原始响应。
    pub async fn doc_comment_list(&self, o: DocCommentListOptions) -> ApiResult {
        let args = (|| {
            let node = req(&o.node, "node")?;
            let mut a = json!({ "nodeId": node });
            if let Some(l) = o.limit {
                a["pageSize"] = json!(l);
            }
            put_json(&mut a, "nextToken", &opt(&o.cursor));
            let ty = opt(&o.comment_type);
            if !ty.is_empty() && ty != "global" && ty != "inline" {
                return Err(verr("--type 必须是 global 或 inline"));
            }
            put_json(&mut a, "commentType", &ty);
            let rs = opt(&o.resolve_status);
            if !rs.is_empty() && rs != "resolved" && rs != "unresolved" {
                return Err(verr("--resolve-status 必须是 resolved 或 unresolved"));
            }
            put_json(&mut a, "resolveStatus", &rs);
            Ok(a)
        })();
        self.doc_read(PC, "list_comments", args).await
    }

    /// 创建全文评论，或按 selection / block+start+end 创建划词评论（dws `doc +comment-create`）。
    ///
    /// 全文 → `create_comment`；划词 → 先 `doc/list_document_blocks`（element）定位并回读原文，再 `create_inline_comment`。写操作。
    pub async fn doc_comment_create(&self, o: DocCommentCreateOptions) -> ApiResult {
        let tool = if o.block_id.is_some() || o.selection.is_some() {
            "create_inline_comment"
        } else {
            "create_comment"
        };
        let r = self.doc_comment_create_impl(o, false).await;
        finish(PC, tool, r)
    }

    /// 兼容入口：按 block/start/end 创建划词评论（dws `doc +comment-create-inline`）。`block_id/start/end` 必填。写操作。
    pub async fn doc_comment_create_inline(&self, o: DocCommentCreateOptions) -> ApiResult {
        let r = self.doc_comment_create_impl(o, true).await;
        finish(PC, "create_inline_comment", r)
    }

    async fn doc_comment_create_impl(
        &self,
        o: DocCommentCreateOptions,
        inline_only: bool,
    ) -> R<Value> {
        let node = req(&o.node, "node")?;
        let content = req(&o.content, "content")?;
        let block = opt(&o.block_id);
        if inline_only && (block.is_empty() || o.start.is_none() || o.end.is_none()) {
            return Err(verr("--block-id、--start、--end 必须一起提供").into());
        }
        let has_block = !block.is_empty();
        let has_offsets = o.start.is_some() || o.end.is_some();
        if has_block != has_offsets || (has_offsets && (o.start.is_none() || o.end.is_none())) {
            return Err(verr("--block-id、--start、--end 必须一起提供").into());
        }
        let (start, end) = (o.start.unwrap_or(0), o.end.unwrap_or(0));
        if has_block && end <= start {
            return Err(verr("--end 必须大于 --start").into());
        }
        let selection = opt(&o.selection);
        if has_block && !selection.is_empty() {
            return Err(verr("--selection 与 block-id/start/end 高级通道不能同时提供").into());
        }
        let mut params = json!({ "nodeId": node, "content": content });
        if let Some(m) = &o.mention {
            params["mentionedUserIds"] = json!(normalize_mentions(m)?);
        }
        let (tool, kind) = if has_block {
            let blocks = self
                .doc_rcall(
                    P,
                    "list_document_blocks",
                    json!({ "nodeId": node, "blockId": block, "format": "element" }),
                )
                .await?;
            let mut text = std::collections::HashMap::new();
            collect_block_text(&blocks, "", &mut text);
            let selected = slice_utf16(
                text.get(&block).map(String::as_str).unwrap_or_default(),
                start,
                end,
            )
            .ok_or_else(|| {
                verr(format!(
                    "INVALID_SELECTION_RANGE: block {block} 的 UTF-16 范围 [{start},{end}) 无效"
                ))
            })?;
            let supplied = opt(&o.selected_text);
            if !supplied.is_empty() && supplied != selected {
                return Err(verr("SELECTED_TEXT_MISMATCH: --selected-text 与 block/start/end 对应的真实原文不一致").into());
            }
            params["blockId"] = json!(block);
            params["start"] = json!(start);
            params["end"] = json!(end);
            params["selectedText"] = json!(selected);
            ("create_inline_comment", "inline")
        } else if !selection.is_empty() {
            let blocks = self
                .doc_rcall(
                    P,
                    "list_document_blocks",
                    json!({ "nodeId": node, "format": "element" }),
                )
                .await?;
            let ms = find_selection_matches(&blocks, &selection);
            if ms.len() != 1 {
                let cands: Vec<Value> = ms
                    .iter()
                    .map(|m| json!({ "blockId": m.block_id, "excerpt": m.text }))
                    .collect();
                return Err(fail_with(
                    verr(format!(
                        "AMBIGUOUS_SELECTION: selection 需要唯一匹配，实际 {} 处",
                        ms.len()
                    )),
                    json!({ "candidates": cands }),
                ));
            }
            params["blockId"] = json!(ms[0].block_id);
            params["start"] = json!(ms[0].start);
            params["end"] = json!(ms[0].end);
            params["selectedText"] = json!(ms[0].selected);
            ("create_inline_comment", "inline")
        } else {
            ("create_comment", "global")
        };
        if self.options().dry_run {
            return Err(dry(
                self,
                "创建文档评论",
                tool,
                json!({ "executed": false, "tool": tool, "arguments": params }),
            ));
        }
        let to = json!({ "nodeId": node });
        let result = self
            .doc_wcall("创建文档评论", &to, PC, tool, params)
            .await
            .map_err(|e| unknown_write("doc.comment_create", tool, &node, e))?;
        Ok(envelope(
            "doc.comment_create",
            json!({ "nodeId": node, "commentType": kind, "result": result }),
            vec![step(tool, "success")],
        ))
    }

    /// 回复一条评论（dws `doc +comment-reply`，`doc-comment/reply_comment`）。`emoji=true` 时 content 必须是钉钉表情名。写操作。
    pub async fn doc_comment_reply(&self, o: DocCommentReplyOptions) -> ApiResult {
        let args = (|| {
            let node = req(&o.node, "node")?;
            let content = req(&o.content, "content")?;
            let key = req(&o.comment_key, "comment-key")?;
            let mut a = json!({ "nodeId": node, "content": content, "replyCommentKey": key });
            if o.emoji {
                validate_reaction(&content)?;
                a["emoji"] = json!(true);
            }
            if let Some(m) = &o.mention {
                a["mentionedUserIds"] = json!(normalize_mentions(m)?);
            }
            Ok(a)
        })();
        self.doc_write("回复文档评论", PC, "reply_comment", args)
            .await
    }

    /// 更新评论正文和 mention（dws `doc +comment-update`，`doc-comment/update_comment`）。写操作。
    pub async fn doc_comment_update(&self, o: DocCommentUpdateOptions) -> ApiResult {
        let args = (|| {
            let node = req(&o.node, "node")?;
            let key = req(&o.comment_key, "comment-key")?;
            let content = req(&o.content, "content")?;
            let mut a = json!({ "nodeId": node, "commentKey": key, "content": content });
            if let Some(m) = &o.mention {
                a["mentionedUserIds"] = json!(normalize_mentions(m)?);
            }
            Ok(a)
        })();
        self.doc_write("更新文档评论", PC, "update_comment", args)
            .await
    }

    /// 永久删除评论（dws `doc +comment-delete`，`doc-comment/delete_comment`）。高风险写操作。
    pub async fn doc_comment_delete(&self, node: &str, comment_key: &str) -> ApiResult {
        let args = (|| {
            Ok(
                json!({ "nodeId": req(node, "node")?, "commentKey": req(comment_key, "comment-key")? }),
            )
        })();
        self.doc_write("删除文档评论", PC, "delete_comment", args)
            .await
    }

    /// 按 `topicId:commentKey` 批量查询评论详情（dws `doc comment batch-query`，`doc-comment/batch_query_comments`）。
    /// 最多 100 条，结果保持输入顺序。只读，原始响应。
    pub async fn doc_comment_batch_query(&self, node: &str, comment_refs: &[String]) -> ApiResult {
        let args = (|| {
            let node = req(node, "node")?;
            if comment_refs.is_empty() {
                return Err(verr("missing required flag(s): --comment-ref"));
            }
            if comment_refs.len() > 100 {
                return Err(verr(format!(
                    "--comment-ref 最多可传 100 条，当前为 {} 条",
                    comment_refs.len()
                )));
            }
            let mut refs = Vec::new();
            for (i, raw) in comment_refs.iter().enumerate() {
                match raw.trim().split_once(':') {
                    Some((a, b)) if !a.trim().is_empty() && !b.trim().is_empty() => {
                        refs.push(json!({ "topicId": a.trim(), "commentKey": b.trim() }))
                    }
                    _ => {
                        return Err(verr(format!(
                            "invalid --comment-ref[{i}] {raw:?}: expected topicId:commentKey"
                        )))
                    }
                }
            }
            Ok(json!({ "nodeId": node, "comments": refs }))
        })();
        self.doc_read(PC, "batch_query_comments", args).await
    }

    /// 将评论标记为已解决（dws `doc comment resolve`，`doc-comment/resolve_comment`）。写操作。
    pub async fn doc_comment_resolve(&self, node: &str, comment_key: &str) -> ApiResult {
        let args = (|| {
            Ok(
                json!({ "nodeId": req(node, "node")?, "commentKey": req(comment_key, "comment-key")? }),
            )
        })();
        self.doc_write("解决文档评论", PC, "resolve_comment", args)
            .await
    }

    /// 将已解决评论恢复为未解决（dws `doc comment restore`，`doc-comment/restore_comment`）。写操作。
    pub async fn doc_comment_restore(&self, node: &str, comment_key: &str) -> ApiResult {
        let args = (|| {
            Ok(
                json!({ "nodeId": req(node, "node")?, "commentKey": req(comment_key, "comment-key")? }),
            )
        })();
        self.doc_write("恢复文档评论", PC, "restore_comment", args)
            .await
    }

    /// 创建一条表情回复（dws `doc comment react-reply`，`doc-comment/reply_comment` + emoji=true）。写操作。
    pub async fn doc_comment_react_reply(
        &self,
        node: &str,
        comment_key: &str,
        reaction: &str,
    ) -> ApiResult {
        let args = (|| {
            let node = req(node, "node")?;
            let key = req(comment_key, "comment-key")?;
            if reaction.trim().is_empty() {
                return Err(verr("--reaction 不能为空"));
            }
            validate_reaction(reaction)?;
            Ok(
                json!({ "nodeId": node, "replyCommentKey": key, "content": reaction, "emoji": true }),
            )
        })();
        self.doc_write("表情回复文档评论", PC, "reply_comment", args)
            .await
    }

    /// 分页读取评论的直接子回复（dws `doc comment list-replies`，`doc-comment/list_replies`）。
    ///
    /// 校验响应：scope=DIRECT、complete 布尔、replyList 数组且每项有 commentKey/replyToCommentKey/isEmoji。只读。
    pub async fn doc_comment_list_replies(&self, o: DocCommentListRepliesOptions) -> ApiResult {
        let r = async {
            let node = req(&o.node, "node")?;
            let topic = req(&o.topic_id, "topic-id")?;
            let key = req(&o.comment_key, "comment-key")?;
            let size = o.page_size.unwrap_or(20);
            if !(1..=50).contains(&size) {
                return Err(verr("--page-size 必须在 1-50 之间").into());
            }
            let mut a =
                json!({ "nodeId": node, "topicId": topic, "commentKey": key, "pageSize": size });
            put_json(&mut a, "pageToken", &opt(&o.page_token));
            let raw = self.doc_rcall(PC, "list_replies", a).await?;
            let bad = |why: &str| DtError::api(format!("list_replies 返回结构异常：{why}"));
            let p = nested_map(&raw);
            if p.get("scope")
                .and_then(Value::as_str)
                .is_some_and(|s| s != "DIRECT")
            {
                return Err(bad("scope 必须为 DIRECT").into());
            }
            let complete = p
                .get("complete")
                .and_then(Value::as_bool)
                .ok_or_else(|| bad("缺少布尔字段 complete"))?;
            let list = ["replyList", "replies"]
                .iter()
                .find_map(|k| p.get(*k))
                .ok_or_else(|| bad("缺少 replyList 数组"))?
                .as_array()
                .ok_or_else(|| bad("回复列表不是数组"))?;
            let mut replies = Vec::new();
            for (i, r) in list.iter().enumerate() {
                let m = r
                    .as_object()
                    .ok_or_else(|| bad(&format!("replies[{i}] 不是对象")))?;
                for k in ["commentKey", "replyToCommentKey"] {
                    if m.get(k)
                        .and_then(Value::as_str)
                        .is_none_or(|s| s.trim().is_empty())
                    {
                        return Err(bad(&format!("replies[{i}] 缺少 {k}")).into());
                    }
                }
                if !m.get("isEmoji").is_some_and(Value::is_boolean) {
                    return Err(bad(&format!("replies[{i}] 缺少布尔字段 isEmoji")).into());
                }
                replies.push(r.clone());
            }
            let next = match p.get("nextPageToken") {
                None | Some(Value::Null) => String::new(),
                Some(Value::String(s)) => s.trim().to_string(),
                Some(_) => return Err(bad("nextPageToken 不是字符串").into()),
            };
            if !complete && next.is_empty() {
                return Err(DtError::api("list_replies 声明未完成但缺少 nextPageToken").into());
            }
            Ok(json!({
                "nodeId": node, "scope": "DIRECT", "topicId": topic, "commentKey": key,
                "replies": replies, "complete": complete, "nextPageToken": next,
                "scannedCount": p.get("scannedCount").cloned().unwrap_or(Value::Null),
                "stopReason": p.get("stopReason").cloned().unwrap_or(Value::Null),
            }))
        }
        .await;
        finish(PC, "list_replies", r)
    }

    /// 聚合未解决评论、引用原文和块上下文（dws `doc +review`）。
    ///
    /// `doc-comment/list_comments`（resolveStatus=unresolved）+ `doc/list_document_blocks`（element）。只读。
    pub async fn doc_review(&self, node: &str) -> ApiResult {
        let r = async {
            let node = req(node, "node")?;
            let comments = self
                .doc_rcall(PC, "list_comments", json!({ "nodeId": node, "resolveStatus": "unresolved" }))
                .await?;
            let blocks = self
                .doc_rcall(P, "list_document_blocks", json!({ "nodeId": node, "format": "element" }))
                .await?;
            let items = project_review(&comments, &blocks);
            let global = items.iter().filter(|i| i["blockId"] == json!("")).count();
            Ok(json!({ "status": "unresolved",
                       "counts": { "total": items.len(), "global": global, "inline": items.len() - global },
                       "comments": items }))
        }
        .await;
        finish(PC, "list_comments", r)
    }

    /// 手动保存当前文档版本快照（dws `doc +version-save` / `+history-save`，`save_doc_version`）。写操作。
    pub async fn doc_version_save(&self, node: &str) -> ApiResult {
        let args = req(node, "node").map(|n| json!({ "nodeId": n }));
        self.doc_write("保存文档版本", P, "save_doc_version", args)
            .await
    }

    /// 分页列出文档历史版本（dws `doc +version-list` / `+history-list`，`list_doc_versions`）。只读，原始响应。
    pub async fn doc_version_list(
        &self,
        node: &str,
        limit: Option<i64>,
        cursor: Option<&str>,
    ) -> ApiResult {
        let args = req(node, "node").map(|n| {
            let mut a = json!({ "nodeId": n });
            if let Some(l) = limit.filter(|l| *l > 0) {
                a["maxResults"] = json!(l);
            }
            put_json(&mut a, "nextCursor", cursor.unwrap_or_default().trim());
            a
        });
        self.doc_read(P, "list_doc_versions", args).await
    }

    /// 预检并回滚文档到指定历史版本（dws `doc +version-revert` / `+history-revert`）。
    ///
    /// 翻页 `list_doc_versions` 确认版本存在 → `revert_doc_version` → `get_document_info` 读回，要求响应里有目标版本证据。
    /// 高风险写操作（dry_run 时只做预检）。
    pub async fn doc_version_revert(&self, node: &str, version: i64) -> ApiResult {
        let r = async {
            let node = req(node, "node")?;
            let mut cursor = String::new();
            let mut seen = std::collections::HashSet::new();
            let mut found = false;
            let pag_err = |reason: &str, page: i64, cursor: &str| {
                fail_with(
                    DtError::api("文档版本预检无法证明分页已经完整，已停止回滚")
                        .with_code(format!("doc_history_version_{reason}")),
                    json!({ "page": page, "cursor": cursor, "targetVerified": false, "stage": "preflight" }),
                )
            };
            let mut page = 1;
            loop {
                if page > 20 {
                    return Err(pag_err("max_pages", 20, &cursor));
                }
                let mut params = json!({ "nodeId": node });
                put_json(&mut params, "nextCursor", &cursor);
                let versions = self.doc_rcall(P, "list_doc_versions", params).await?;
                if contains_version(&versions, version) {
                    found = true;
                    break;
                }
                let (has, known, next) = page_state(&versions);
                if known && !has {
                    break;
                }
                if next.is_empty() {
                    if known && has {
                        return Err(pag_err("missing_next_cursor", page, &cursor));
                    }
                    break;
                }
                if !seen.insert(next.clone()) {
                    return Err(pag_err("stalled_cursor", page, &next));
                }
                cursor = next;
                page += 1;
            }
            if !found {
                return Err(verr(format!("目标版本 {version} 不存在，已停止回滚")).into());
            }
            if self.options().dry_run {
                return Err(dry(
                    self,
                    "回滚文档版本",
                    "revert_doc_version",
                    envelope("doc.history_revert",
                        json!({ "executed": false, "nodeId": node, "version": version, "preflight": "version_exists" }), vec![]),
                ));
            }
            let to = json!({ "nodeId": node, "version": version });
            let reverted = self
                .doc_wcall("回滚文档版本", &to, P, "revert_doc_version", json!({ "nodeId": node, "version": version }))
                .await?;
            let steps_failed = vec![step("preflight", "success"), step("revert", "success"), step("verify", "failed")];
            let current = match self.doc_rcall(P, "get_document_info", json!({ "nodeId": node })).await {
                Ok(c) => c,
                Err(e) => {
                    return Err(partial(
                        "doc.history_revert",
                        "doc_history_revert_verification_failed",
                        "verify",
                        &format!("版本 {version} 已回滚，但读回验证失败（nodeId={node}）；不要直接重试回滚"),
                        Some(&e),
                        json!({ "nodeId": node, "version": version, "reverted": true }),
                        steps_failed,
                        json!({ "available": false, "reason": "the requested revert completed; verify the current document before any further write" }),
                    ))
                }
            };
            let verified = !revert_explicit_failure(&reverted)
                && (version_evidence(&reverted, version, &["targetversion", "appliedversion", "restoredversion", "revertedversion", "revertedtoversion", "sourceversion"])
                    || version_evidence(&current, version, &["restoredfromversion", "revertedfromversion", "sourceversion", "appliedversion", "targetversion"]));
            if !verified {
                return Err(partial(
                    "doc.history_revert",
                    "doc_history_revert_target_unproven",
                    "verify",
                    &format!("版本 {version} 的回滚请求已执行且文档可读，但响应没有提供目标版本证据；不要直接重试回滚"),
                    None,
                    json!({ "nodeId": node, "version": version, "reverted": true, "verified": false,
                            "revertResult": reverted, "current": current }),
                    steps_failed,
                    json!({ "available": false, "reason": "the revert may have completed; inspect version history before any further revert" }),
                ));
            }
            Ok(envelope(
                "doc.history_revert",
                json!({ "version": version, "revertResult": reverted, "current": current, "verified": true,
                        "verification": "target_version_proven" }),
                vec![step("preflight", "success"), step("revert", "success"), step("verify", "success")],
            ))
        }
        .await;
        finish(P, "revert_doc_version", r)
    }

    /// 浏览 MY / PUBLIC 文档模板（dws `doc +template-list`，`list_doc_templates`；maxResults / nextCursor 分页）。只读。
    pub async fn doc_template_list(&self, o: DocTemplateListOptions) -> ApiResult {
        let r = async {
            validate_auto_pagination(o.page_all, o.max_pages, o.max_items)?;
            let mut params = Map::new();
            let src = template_source(&o.source)?;
            put_str(&mut params, "templateSource", &src);
            self.doc_collect_pages(
                "list_doc_templates",
                "templates",
                params,
                template_project,
                PageOpts {
                    page_all: o.page_all,
                    page_size: o.limit.filter(|l| *l > 0).unwrap_or(20),
                    max_pages: o.max_pages.unwrap_or(20),
                    max_items: o.max_items.unwrap_or(500),
                    cursor: opt(&o.cursor),
                    size_param: "maxResults",
                    cursor_param: "nextCursor",
                    ..Default::default()
                },
            )
            .await
        }
        .await;
        finish(P, "list_doc_templates", r)
    }

    /// 按名称或关键词检索模板（dws `doc +template-search`，`search_doc_templates`）。
    ///
    /// 返回候选与 `selection.status`：resolved（全局唯一）/ not_found / selection_required。只读。
    pub async fn doc_template_search(&self, o: DocTemplateSearchOptions) -> ApiResult {
        let r = async {
            let q = req(&o.query, "query")?;
            let src = template_source(&o.source)?;
            let size = o.limit.filter(|l| *l > 0).unwrap_or(50);
            let mut params = json!({ "searchName": q, "maxResults": size });
            put_json(&mut params, "templateSource", &src);
            let cursor = opt(&o.cursor);
            put_json(&mut params, "nextCursor", &cursor);
            let found = self.doc_rcall(P, "search_doc_templates", params).await?;
            let cands = template_candidates(&found);
            let (has, known, next) = page_state(&found);
            let mut complete = known && !has;
            if !known && next.is_empty() && (cands.len() as i64) < size {
                complete = true;
            }
            let global = complete && cursor.is_empty();
            let status = if global && cands.is_empty() {
                "not_found"
            } else if global && cands.len() == 1 {
                "resolved"
            } else {
                "selection_required"
            };
            let tid = if status == "resolved" { cands[0]["templateId"].clone() } else { json!("") };
            let next_action = if !complete {
                "continue_search"
            } else {
                match status {
                    "resolved" => "create_once",
                    "not_found" => "stop",
                    _ => "ask_user",
                }
            };
            Ok(envelope(
                "doc.template_search",
                json!({ "query": q, "source": src, "count": cands.len(), "candidates": cands,
                        "complete": complete, "hasMore": !complete, "nextCursor": next,
                        "selection": { "status": status, "templateId": tid, "nextAction": next_action } }),
                vec![],
            ))
        }
        .await;
        finish(P, "search_doc_templates", r)
    }

    /// 使用指定模板创建新文档（dws `doc +template-apply`，`apply_doc_template`）。`template_id` 必填。写操作。
    pub async fn doc_template_apply(&self, o: DocTemplateApplyOptions) -> ApiResult {
        let args = (|| {
            let id = req(&opt(&o.template_id), "template-id")?;
            let mut a = json!({ "templateId": id });
            put_json(&mut a, "name", &opt(&o.name));
            if let Some(f) = &o.folder {
                a["folderId"] = json!(f.trim());
            }
            if let Some(w) = &o.workspace {
                a["workspaceId"] = json!(w.trim());
            }
            Ok(a)
        })();
        self.doc_write("按模板创建文档", P, "apply_doc_template", args)
            .await
    }

    /// 用已选定的 templateId（或 `query` 唯一命中）创建文档（dws `doc +create-from-template`）。
    ///
    /// `query` 时 `search_doc_templates`（每页 2 条翻页）必须唯一命中，否则 `ok=false` 并带候选；再 `apply_doc_template`。写操作。
    pub async fn doc_create_from_template(&self, o: DocTemplateApplyOptions) -> ApiResult {
        let r = async {
            let mut tid = opt(&o.template_id);
            let query = opt(&o.query);
            if tid.is_empty() == query.is_empty() {
                return Err(verr("--template-id 与 --query 必须且只能提供一个").into());
            }
            let src = template_source(&o.source)?;
            if tid.is_empty() {
                let cands = self.doc_search_templates_for_create(&query, &src).await?;
                if cands.len() != 1 {
                    let (status, msg) = if cands.is_empty() {
                        ("not_found", "模板搜索没有命中；已停止创建".to_string())
                    } else {
                        (
                            "selection_required",
                            format!(
                                "模板搜索返回 {} 个候选，必须先选择唯一 templateId",
                                cands.len()
                            ),
                        )
                    };
                    return Err(fail_with(
                        verr(msg).with_code(format!("template_{status}")),
                        json!({ "contractVersion": "doc.template-selection.v1", "status": status,
                                "query": query, "source": src, "candidates": cands }),
                    ));
                }
                tid = cands[0]["templateId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
            }
            let mut params = json!({ "templateId": tid });
            put_json(&mut params, "name", &opt(&o.name));
            put_json(&mut params, "folderId", &opt(&o.folder));
            put_json(&mut params, "workspaceId", &opt(&o.workspace));
            if self.options().dry_run {
                return Err(dry(
                    self,
                    "按模板创建文档",
                    "apply_doc_template",
                    envelope(
                        "doc.create_from_template",
                        json!({ "executed": false, "params": params }),
                        vec![],
                    ),
                ));
            }
            let to = json!({ "templateId": tid });
            let result = self
                .doc_wcall("按模板创建文档", &to, P, "apply_doc_template", params)
                .await
                .map_err(|e| unknown_write("doc.create_from_template", "apply_template", "", e))?;
            Ok(envelope(
                "doc.create_from_template",
                json!({ "templateId": tid, "result": result }),
                vec![step("apply_template", "success")],
            ))
        }
        .await;
        finish(P, "apply_doc_template", r)
    }

    /// dws `searchTemplateCandidatesForCreate`。
    async fn doc_search_templates_for_create(&self, query: &str, source: &str) -> R<Vec<Value>> {
        let mut cursor = String::new();
        let mut seen_c = std::collections::HashSet::new();
        let mut seen = std::collections::HashSet::new();
        let mut cands: Vec<Value> = Vec::new();
        let pag_err = |reason: &str, page: i64, cursor: &str, cands: &[Value]| {
            let mut c = cands.to_vec();
            sort_templates(&mut c);
            fail_with(
                DtError::api("模板搜索分页未完整结束；为避免基于非唯一候选创建文档，已停止执行")
                    .with_code(format!("template_pagination_{reason}")),
                json!({ "contractVersion": "doc.template-selection.v1", "status": "pagination_incomplete",
                        "reason": reason, "page": page, "nextCursor": cursor, "candidates": c }),
            )
        };
        for page in 1..=20 {
            let mut params = json!({ "searchName": query, "maxResults": 2 });
            put_json(&mut params, "templateSource", source);
            put_json(&mut params, "nextCursor", &cursor);
            let found = self.doc_rcall(P, "search_doc_templates", params).await?;
            let page_c = template_candidates(&found);
            for c in &page_c {
                let id = c["templateId"].as_str().unwrap_or_default().to_string();
                if !id.is_empty() && seen.insert(id) {
                    cands.push(c.clone());
                }
            }
            let (has, known, next) = page_state(&found);
            if cands.len() > 1 {
                sort_templates(&mut cands);
                return Ok(cands);
            }
            let complete = (known && !has) || (!known && next.is_empty() && page_c.len() < 2);
            if complete {
                return Ok(cands);
            }
            if next.is_empty() {
                return Err(pag_err("missing_next_cursor", page, &cursor, &cands));
            }
            if next == cursor || !seen_c.insert(next.clone()) {
                return Err(pag_err("stalled_cursor", page, &next, &cands));
            }
            cursor = next;
        }
        Err(pag_err("max_pages", 20, &cursor, &cands))
    }

    /// 读取文档当前封面 / 背景（dws `doc style get`，`get_document_style`）。只读，原始响应。
    pub async fn doc_style_get(&self, node: &str) -> ApiResult {
        let args = req(node, "node").map(|n| json!({ "nodeId": n }));
        self.doc_read(P, "get_document_style", args).await
    }

    /// 幂等清除文档封面（dws `doc +resource-delete`，`update_document_style` cover clear）。高风险写操作。
    pub async fn doc_resource_delete(&self, node: &str) -> ApiResult {
        let args =
            req(node, "node").map(|n| json!({ "nodeId": n, "cover": { "action": "clear" } }));
        self.doc_write("清除文档封面", P, "update_document_style", args)
            .await
    }

    /// 设置文档 #RRGGBB 背景纯色（dws `doc +background-update`，`update_document_style` background set）。写操作。
    pub async fn doc_background_update(&self, node: &str, color: &str) -> ApiResult {
        let args = (|| {
            let node = req(node, "node")?;
            let c = color.trim();
            if c.len() != 7 || !c.starts_with('#') || !c[1..].chars().all(|x| x.is_ascii_hexdigit())
            {
                return Err(verr("--color 必须是 #RRGGBB"));
            }
            Ok(json!({ "nodeId": node, "background": { "action": "set", "backgroundColor": c } }))
        })();
        self.doc_write("设置文档背景色", P, "update_document_style", args)
            .await
    }

    /// 清除文档背景色（dws `doc +background-delete`，`update_document_style` background clear）。写操作。
    pub async fn doc_background_delete(&self, node: &str) -> ApiResult {
        let args =
            req(node, "node").map(|n| json!({ "nodeId": n, "background": { "action": "clear" } }));
        self.doc_write("清除文档背景色", P, "update_document_style", args)
            .await
    }

    /// dws `resolveDocUsers`：每个姓名在通讯录唯一解析（去重）。
    async fn doc_resolve_users(&self, names: &[String], need_open_id: bool) -> R<Vec<DocUser>> {
        let mut out: Vec<DocUser> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for name in non_empty_list(names) {
            let need = if need_open_id {
                Need::OpenDingTalkId
            } else {
                Need::UserId
            };
            let u = resolver::resolve_user(self.caller(), &name, need).await?;
            if u.user_id.is_empty() && !need_open_id {
                return Err(verr(format!("{name} 缺少 userId，不能管理文档权限")).into());
            }
            let key = format!("{}\u{0}{}", u.user_id, u.open_dingtalk_id);
            if seen.insert(key) {
                out.push(DocUser {
                    user_id: u.user_id,
                    open_id: u.open_dingtalk_id,
                    name: if u.name.is_empty() { name } else { u.name },
                });
            }
        }
        if out.is_empty() {
            return Err(verr("--to 至少需要一个可唯一解析的姓名").into());
        }
        Ok(out)
    }

    /// 按姓名解析后批量授予文档权限（dws `doc +access-grant`，`add_permission`）。写操作。
    pub async fn doc_access_grant(&self, o: DocAccessOptions) -> ApiResult {
        let r = async {
            let node = req(&o.node, "node")?;
            let role = access_role(&o.role)?;
            let users = self.doc_resolve_users(&o.to, false).await?;
            let params = permission_params(&node, &role, &o.workspace, &users);
            let ledger = resolved_ledger(&users);
            if self.options().dry_run {
                return Err(dry(
                    self,
                    "授予文档权限",
                    "add_permission",
                    access_envelope(
                        "doc.access_grant",
                        json!({ "executed": false, "resolved": ledger, "params": params }),
                    ),
                ));
            }
            let to = json!({ "nodeId": node, "users": ledger });
            let result = self
                .doc_wcall("授予文档权限", &to, P, "add_permission", params)
                .await?;
            Ok(access_envelope(
                "doc.access_grant",
                json!({ "resolved": ledger, "result": result }),
            ))
        }
        .await;
        finish(P, "add_permission", r)
    }

    /// 预检已有协作者后变更文档角色（dws `doc +access-change`，`list_permission` → `update_permission`）。写操作。
    pub async fn doc_access_change(&self, o: DocAccessOptions) -> ApiResult {
        let r = async {
            let node = req(&o.node, "node")?;
            let role = access_role(&o.role)?;
            let users = self.doc_resolve_users(&o.to, false).await?;
            let current = self.doc_rcall(P, "list_permission", json!({ "nodeId": node })).await?;
            let missing = users_missing(&current, &users);
            if !missing.is_empty() {
                return Err(verr(format!(
                    "以下用户不是当前直接协作者，不能 change；请改用 access-grant: {missing:?}"
                ))
                .into());
            }
            let params = permission_params(&node, &role, &o.workspace, &users);
            if self.options().dry_run {
                return Err(dry(self, "变更文档权限", "update_permission",
                    access_envelope("doc.access_change", json!({ "executed": false, "preflight": "existing_collaborators", "params": params }))));
            }
            let to = json!({ "nodeId": node, "users": resolved_ledger(&users) });
            let result = self.doc_wcall("变更文档权限", &to, P, "update_permission", params).await?;
            Ok(access_envelope("doc.access_change", result))
        }
        .await;
        finish(P, "update_permission", r)
    }

    /// 预检并移除协作者的直接权限（dws `doc +access-revoke`，`list_permission` → `remove_permission`）。高风险写操作。
    pub async fn doc_access_revoke(&self, o: DocAccessOptions) -> ApiResult {
        let r = async {
            let node = req(&o.node, "node")?;
            let users = self.doc_resolve_users(&o.to, false).await?;
            let current = self.doc_rcall(P, "list_permission", json!({ "nodeId": node })).await?;
            let missing = users_missing(&current, &users);
            if !missing.is_empty() {
                return Err(verr(format!("以下用户没有可移除的直接权限: {missing:?}")).into());
            }
            let mut params = json!({ "nodeId": node, "userIds": users.iter().map(|u| u.user_id.clone()).collect::<Vec<_>>() });
            put_json(&mut params, "workspaceId", &opt(&o.workspace));
            if self.options().dry_run {
                return Err(dry(self, "移除文档权限", "remove_permission",
                    access_envelope("doc.access_revoke", json!({ "executed": false, "preflight": "existing_collaborators", "params": params }))));
            }
            let to = json!({ "nodeId": node, "users": resolved_ledger(&users) });
            let result = self.doc_wcall("移除文档权限", &to, P, "remove_permission", params).await?;
            Ok(access_envelope("doc.access_revoke", result))
        }
        .await;
        finish(P, "remove_permission", r)
    }

    /// 按姓名私信文档链接，不改变权限（dws `doc +share` / 兼容 `doc +share-doc`，`chat/send_personal_message`）。
    ///
    /// 先唯一解析全部姓名再逐人发 Markdown 消息；部分失败时 `ok=false`，`data` 带逐人 ledger。写操作。
    pub async fn doc_share(
        &self,
        to: &[String],
        url: &str,
        note: Option<&str>,
        ai_tag: Option<bool>,
    ) -> ApiResult {
        let r = async {
            let url = req(url, "url")?;
            if non_empty_list(to).is_empty() {
                return Err(verr("--to 不能为空").into());
            }
            let users = self.doc_resolve_users(to, true).await?;
            if self.options().dry_run {
                return Err(dry(self, "分享文档链接", "send_personal_message",
                    access_envelope("doc.share", json!({ "executed": false, "resolved": resolved_ledger(&users), "url": url }))));
            }
            self.doc_send_links(&users, &url, note.unwrap_or_default().trim(), ai_tag, "doc.share", None).await
        }
        .await;
        finish("chat", "send_personal_message", r)
    }

    /// 确保目标角色后按姓名逐人发送文档链接（dws `doc +grant-and-share`）。
    ///
    /// `list_permission` 规划：缺权限 → `add_permission`，角色不足 → `update_permission`，角色无法识别则停止；
    /// 再逐人 `chat/send_personal_message`。写操作。
    pub async fn doc_grant_and_share(&self, o: DocAccessOptions) -> ApiResult {
        let r = async {
            let node = req(&o.node, "node")?;
            let url = req(&opt(&o.url), "url")?;
            let role = access_role(&o.role)?;
            let users = self.doc_resolve_users(&o.to, false).await?;
            if let Some(u) = users.iter().find(|u| u.open_id.is_empty()) {
                return Err(verr(format!("{} 缺少 openDingTalkId，已在授权前停止", u.name)).into());
            }
            let current = self.doc_rcall(P, "list_permission", json!({ "nodeId": node })).await?;
            let mut present = std::collections::HashSet::new();
            collect_permission_user_ids(&current, &mut present);
            let mut roles = std::collections::HashMap::new();
            collect_permission_roles(&current, &mut roles);
            let target = role_rank(&role);
            let (mut missing, mut upgrade, mut unknown) = (Vec::new(), Vec::new(), Vec::new());
            for u in &users {
                if u.user_id.is_empty() || !present.contains(&u.user_id) {
                    missing.push(u.clone());
                    continue;
                }
                let cur = roles.get(&u.user_id).map(|r| role_rank(r)).unwrap_or(0);
                if cur == 0 || target == 0 {
                    unknown.push(u.clone());
                } else if cur < target {
                    upgrade.push(u.clone());
                }
            }
            let labels = |v: &[DocUser]| v.iter().map(user_label).collect::<Vec<_>>();
            if !unknown.is_empty() {
                return Err(verr(format!(
                    "以下用户的当前文档角色无法识别，已在授权和发消息前停止: {:?}",
                    labels(&unknown)
                ))
                .into());
            }
            if self.options().dry_run {
                return Err(dry(self, "授权并分享文档", "add_permission", access_envelope("doc.grant_and_share", json!({
                    "executed": false, "resolved": resolved_ledger(&users),
                    "wouldGrant": labels(&missing), "wouldUpgrade": labels(&upgrade), "wouldMessage": users.len(),
                }))));
            }
            let mut status: std::collections::HashMap<String, String> =
                users.iter().map(|u| (u.user_id.clone(), "unchanged".to_string())).collect();
            let to = json!({ "nodeId": node });
            if !missing.is_empty() {
                self.doc_wcall("授予文档权限", &to, P, "add_permission", permission_params(&node, &role, &o.workspace, &missing))
                    .await?;
                for u in &missing {
                    status.insert(u.user_id.clone(), "granted".into());
                }
            }
            if !upgrade.is_empty() {
                if let Err(e) = self
                    .doc_wcall("升级文档权限", &to, P, "update_permission", permission_params(&node, &role, &o.workspace, &upgrade))
                    .await
                {
                    if !missing.is_empty() {
                        return Err(fail_with(
                            DtError::api("部分新增权限已写入，但既有用户的角色升级失败；消息尚未发送，请勿直接重试整个命令")
                                .with_code("doc_grant_permission_partial_failure"),
                            json!({ "status": "partial_success", "cause": e.message,
                                    "steps": [step("add_permission", "success"), step("update_permission", "failed"), step("send_messages", "not_started")],
                                    "data": { "granted": labels(&missing), "upgradePending": labels(&upgrade), "messagesSent": 0 },
                                    "compensation": { "available": true, "action": "revoke_new_permissions", "users": labels(&missing) } }),
                        ));
                    }
                    return Err(e.into());
                }
                for u in &upgrade {
                    status.insert(u.user_id.clone(), "upgraded".into());
                }
            }
            self.doc_send_links(&users, &url, opt(&o.note).as_str(), o.ai_tag, "doc.grant_and_share", Some(&status))
                .await
        }
        .await;
        finish(P, "add_permission", r)
    }

    /// dws `sendDocLinks`：逐人私信；有失败时整体失败并带 ledger。
    async fn doc_send_links(
        &self,
        users: &[DocUser],
        url: &str,
        note: &str,
        ai_tag: Option<bool>,
        operation: &str,
        permission: Option<&std::collections::HashMap<String, String>>,
    ) -> R<Value> {
        let content = json!({ "title": "文档分享", "text": share_text(url, note) }).to_string();
        let tag = ai_tag.unwrap_or(self.options().ai_tag);
        let mut ledger = Vec::new();
        let mut failed = 0;
        for u in users {
            let mut params = json!({ "receiverOpenDingTalkId": u.open_id, "msgType": "markdown", "content": content });
            if tag {
                params["clawType"] = json!(crate::dingtalk::mcp::claw_type());
            }
            let perm = permission
                .and_then(|p| p.get(&u.user_id).cloned())
                .unwrap_or_else(|| "unchanged".into());
            let mut row = json!({ "name": u.name, "userId": u.user_id, "permission": perm, "message": "success" });
            let to = json!({ "name": u.name, "openDingTalkId": u.open_id });
            match self
                .doc_wcall("分享文档链接", &to, "chat", "send_personal_message", params)
                .await
            {
                Ok(r) => row["result"] = r,
                Err(e) => {
                    failed += 1;
                    row["message"] = json!("failed");
                    row["error"] = json!(e.to_string());
                }
            }
            ledger.push(row);
        }
        let n = users.len();
        let status = if failed == n {
            "failed"
        } else if failed > 0 {
            "partial_success"
        } else {
            "success"
        };
        let payload = json!({
            "ok": failed == 0, "status": status, "operation": operation,
            "data": { "requestedCount": n, "succeededCount": n - failed, "failedCount": failed, "recipients": ledger },
            "warnings": ["权限与消息不构成跨产品事务；消息失败不会自动撤销既有权限"],
        });
        if failed > 0 {
            return Err(fail_with(
                DtError::api(format!("文档链接发送未全部完成：{failed}/{n} 个接收人失败"))
                    .with_code("doc_share_message_failed"),
                payload,
            ));
        }
        Ok(payload)
    }

    /// 插入空白板卡片并返回 blockId / whiteboardId（dws `doc whiteboard insert`）。
    ///
    /// 本地生成块 UUID 与白板 ID → `insert_document_block`（JSONML hetu card）→ 回查 `list_document_blocks`
    /// 确认 `metadata.id` 落库（块暂不可见时 whiteboardId=null；回查本身失败则报错并带 blockId）。写操作。
    pub async fn doc_whiteboard_insert(&self, o: DocWhiteboardInsertOptions) -> ApiResult {
        let r = async {
            let node = req(&o.node, "node")?;
            let (reference, where_, parent) = (opt(&o.ref_block), opt(&o.where_), opt(&o.parent_block));
            if !parent.is_empty() && (!reference.is_empty() || !where_.is_empty()) {
                return Err(verr("--ref-block/--where 与 --parent-block 不能同时使用").into());
            }
            let block_uuid = uuid::Uuid::new_v4().to_string();
            let wb_id = uuid::Uuid::new_v4().to_string();
            let card = json!(["card",
                { "uuid": block_uuid, "cardType": "hetu", "height": 600,
                  "metadata": { "type": "application/x-alidocs-plugin-draw", "id": wb_id } },
                ["span", { "data-type": "text" }, ["span", { "data-type": "leaf" }, ""]]]);
            let mut args = json!({ "nodeId": node, "jsonml": card.to_string(), "format": "jsonml" });
            if !reference.is_empty() {
                args["referenceBlockId"] = json!(reference);
                args["where"] = json!(if where_.is_empty() { "after".to_string() } else { where_ });
            } else if !parent.is_empty() {
                args["referenceBlockId"] = json!(parent);
            }
            if let Some(i) = o.index {
                args["index"] = json!(i);
            }
            if self.options().dry_run {
                return Err(dry(self, "插入白板卡片", "insert_document_block",
                    json!({ "dry_run": true, "executed": false, "tool": "insert_document_block", "arguments": args })));
            }
            let to = json!({ "nodeId": node });
            self.doc_wcall("插入白板卡片", &to, P, "insert_document_block", args).await?;
            let mut persisted = String::new();
            let delays = [500u64, 1000, 2000];
            for attempt in 0..=delays.len() {
                let q = self
                    .doc_rcall(P, "list_document_blocks", json!({ "nodeId": node, "blockId": block_uuid, "format": "jsonml" }))
                    .await
                    .map_err(|e| {
                        fail_with(
                            DtError::api(format!("白板卡片已插入 (blockId={block_uuid})，但回查验证失败，无法确认 whiteboardId: {}", e.message)),
                            json!({ "blockId": block_uuid }),
                        )
                    })?;
                match whiteboard_attrs(&q, &block_uuid) {
                    Ok(Some(attrs)) => {
                        persisted = attrs["metadata"]["id"].as_str().unwrap_or_default().to_string();
                    }
                    Ok(None) => {}
                    Err(e) => {
                        return Err(fail_with(
                            DtError::api(format!("白板卡片已插入 (blockId={block_uuid})，但回查验证失败，无法确认 whiteboardId: {}", e.message)),
                            json!({ "blockId": block_uuid }),
                        ))
                    }
                }
                if !persisted.is_empty() {
                    break;
                }
                if attempt < delays.len() {
                    tokio::time::sleep(Duration::from_millis(delays[attempt])).await;
                }
            }
            let wb = if persisted.is_empty() { Value::Null } else { json!(persisted) };
            let mut out = json!({ "success": true, "result": { "blockId": block_uuid, "whiteboardId": wb } });
            if persisted.is_empty() {
                out["warnings"] = json!([format!(
                    "白板已插入但未验证到 whiteboardId 落库，可稍后回查: doc_block_list(node={node}, content_format=jsonml, block_id={block_uuid})"
                )]);
            }
            Ok(out)
        }
        .await;
        finish(P, "insert_document_block", r)
    }
}

/// 白板回查：Ok(None) 表示块暂不可见（最终一致性），Err 表示响应结构异常。
fn whiteboard_attrs(data: &Value, block_id: &str) -> DtResult<Option<Value>> {
    let d = data.get("result").filter(|x| x.is_object()).unwrap_or(data);
    let blocks = d
        .get("blocks")
        .ok_or_else(|| DtError::api("list_document_blocks 响应缺少 blocks 字段"))?
        .as_array()
        .ok_or_else(|| DtError::api("list_document_blocks 响应的 blocks 字段不是数组"))?;
    let raw = blocks
        .iter()
        .find(|b| b.get("blockId").and_then(Value::as_str) == Some(block_id))
        .and_then(|b| b.get("jsonml").and_then(Value::as_str))
        .unwrap_or_default();
    if raw.is_empty() {
        return Ok(None);
    }
    let node: Vec<Value> =
        serde_json::from_str(raw).map_err(|e| DtError::api(format!("parse block jsonml: {e}")))?;
    if node.len() < 2 {
        return Err(DtError::api(format!(
            "块 {block_id} 的 jsonml 节点缺少 attrs"
        )));
    }
    if !node[1].is_object() {
        return Err(DtError::api(format!(
            "块 {block_id} 的 jsonml attrs 不是对象"
        )));
    }
    Ok(Some(node[1].clone()))
}

fn put_json(a: &mut Value, key: &str, v: &str) {
    if !v.is_empty() {
        a[key] = json!(v);
    }
}

fn transfer_args(node: &str, folder: Option<&str>, workspace: Option<&str>) -> DtResult<Value> {
    let mut a = json!({ "nodeId": req(node, "node")? });
    if let Some(f) = folder {
        a["targetFolderId"] = json!(f.trim());
    }
    if let Some(w) = workspace {
        a["workspaceId"] = json!(w.trim());
    }
    Ok(a)
}

fn template_source(v: &Option<String>) -> DtResult<String> {
    let s = opt(v);
    if !s.is_empty() && s != "MY" && s != "PUBLIC" {
        return Err(verr("--source 必须是 MY 或 PUBLIC"));
    }
    Ok(s)
}

fn access_role(v: &Option<String>) -> DtResult<String> {
    let s = opt(v).to_uppercase();
    let s = if s.is_empty() {
        "READER".to_string()
    } else {
        s
    };
    if !["READER", "DOWNLOADER", "EDITOR", "MANAGER"].contains(&s.as_str()) {
        return Err(verr("--role 必须是 READER / DOWNLOADER / EDITOR / MANAGER"));
    }
    Ok(s)
}

fn permission_params(
    node: &str,
    role: &str,
    workspace: &Option<String>,
    users: &[DocUser],
) -> Value {
    let mut p = json!({ "nodeId": node, "roleId": role,
                        "userIds": users.iter().map(|u| u.user_id.clone()).collect::<Vec<_>>() });
    put_json(&mut p, "workspaceId", &opt(workspace));
    p
}

fn resolved_ledger(users: &[DocUser]) -> Vec<Value> {
    users
        .iter()
        .map(|u| json!({ "name": u.name, "userId": u.user_id, "openDingTalkId": u.open_id }))
        .collect()
}

fn users_missing(current: &Value, users: &[DocUser]) -> Vec<String> {
    let mut present = std::collections::HashSet::new();
    collect_permission_user_ids(current, &mut present);
    users
        .iter()
        .filter(|u| u.user_id.is_empty() || !present.contains(&u.user_id))
        .map(user_label)
        .collect()
}
