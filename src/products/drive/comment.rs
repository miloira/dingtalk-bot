//! dws `drive comment *`（`internal/helpers/file_comment.go`、`drive_comment_lifecycle.go`、`comment_base.go`），
//! 全部走 `doc-comment` MCP。Drive 本地文件评论固定 topicId=global。

use std::collections::HashSet;

use serde_json::{json, Map, Value};

use super::common::*;
use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::{DtError, DtResult};

const SERVER: &str = "doc-comment";

/// `drive comment list`（旧评论体系）
#[derive(Debug, Clone, Default)]
pub struct DriveCommentListOptions {
    /// 文件 ID（dentryUuid）、数字 dentry ID 或文件 URL（必填）
    pub node: String,
    /// 钉盘空间 ID；`node` 为数字 dentry ID 时必填
    pub space_id: Option<String>,
    /// 每页 1-200（默认 200）；与 `all` 互斥
    pub limit: Option<i64>,
    /// 服务端返回的数字游标；与 `all` 互斥
    pub cursor: Option<String>,
    /// 自动拉取全部（最多 10 页 / 2000 条）
    pub all: bool,
    /// all（默认）| whole（全文）| partial（历史局部）
    pub scope: Option<String>,
}

const REACTIONS: &[&str] = &[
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

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn invalid_resp(tool: &str, reason: &str) -> DtError {
    DtError::api(format!("{tool} 返回结构异常：{reason}")).with_code("mcp_tool_error")
}

fn trunc_err(msg: &str) -> DtError {
    DtError::api(msg).with_code("content_truncated")
}

/// dws `decodeFileCommentPayload`：最多下钻两层 result / data，直到出现 fileId。
fn decode_file_comment(v: &Value) -> Obj {
    let mut p = obj(v);
    for _ in 0..2 {
        if p.contains_key("fileId") {
            break;
        }
        let Some(n) = ["result", "data"]
            .iter()
            .find_map(|k| p.get(*k).and_then(Value::as_object).cloned())
        else {
            break;
        };
        p = n;
    }
    p
}

fn nonempty(m: &Obj, k: &str) -> Option<String> {
    m.get(k)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// dws `projectFileComment`。
fn project_comment(c: &Obj) -> Value {
    let mut out = Map::new();
    for k in [
        "commentId",
        "parentCommentId",
        "content",
        "createdAt",
        "updatedAt",
        "options",
        "anchor",
    ] {
        if let Some(v) = c.get(k) {
            out.insert(k.into(), v.clone());
        }
    }
    if let Some(v) = c.get("commentCustomType") {
        out.insert("customType".into(), v.clone());
    }
    let mut creator = Map::new();
    for (s, t) in [
        ("creatorId", "userId"),
        ("creatorName", "name"),
        ("creatorAvatar", "avatar"),
    ] {
        if let Some(v) = c.get(s) {
            creator.insert(t.into(), v.clone());
        }
    }
    if !creator.is_empty() {
        out.insert("creator".into(), Value::Object(creator));
    }
    Value::Object(out)
}

fn validate_comment(tool: &str, path: &str, c: &Obj) -> DtResult<()> {
    if nonempty(c, "commentId").is_none() {
        return Err(invalid_resp(tool, &format!("{path} 缺少 commentId")));
    }
    if !c.get("anchor").is_some_and(Value::is_object) {
        return Err(invalid_resp(tool, &format!("{path} 缺少 anchor 对象")));
    }
    Ok(())
}

struct Page {
    node: String,
    total: Value,
    has_more: bool,
    next: String,
    comments: Vec<Value>,
}

fn parse_page(tool: &str, v: &Value) -> DtResult<Page> {
    if v.is_null() {
        return Err(invalid_resp(tool, "返回为空"));
    }
    let p = decode_file_comment(v);
    let node = nonempty(&p, "fileId").ok_or_else(|| invalid_resp(tool, "缺少 fileId"))?;
    let total = p
        .get("total")
        .cloned()
        .ok_or_else(|| invalid_resp(tool, "缺少 total"))?;
    let has_more = p
        .get("hasMore")
        .and_then(Value::as_bool)
        .ok_or_else(|| invalid_resp(tool, "缺少布尔字段 hasMore"))?;
    let next = match p.get("nextToken") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.trim().to_string(),
        Some(_) => return Err(invalid_resp(tool, "nextToken 不是字符串")),
    };
    let items = match p.get("items") {
        None => return Err(invalid_resp(tool, "缺少 items")),
        Some(Value::Null) => vec![],
        Some(Value::Array(a)) => a.clone(),
        Some(_) => return Err(invalid_resp(tool, "items 不是数组")),
    };
    let mut comments = Vec::new();
    for (i, it) in items.iter().enumerate() {
        let Value::Object(c) = it else {
            return Err(invalid_resp(tool, &format!("items[{i}] 不是对象")));
        };
        validate_comment(tool, &format!("items[{i}]"), c)?;
        comments.push(project_comment(c));
    }
    Ok(Page {
        node,
        total,
        has_more,
        next,
        comments,
    })
}

fn validate_next(p: &Page, current: &str) -> DtResult<()> {
    if !p.has_more {
        return Ok(());
    }
    if p.next.is_empty() {
        return Err(trunc_err(
            "服务端返回 hasMore=true 但 nextCursor 为空，结果可能不完整",
        ));
    }
    if !digits(&p.next) {
        return Err(trunc_err(
            "服务端返回的 nextCursor 不是非负数字游标，结果可能不完整",
        ));
    }
    if p.next.parse::<i64>().is_err() {
        return Err(trunc_err(
            "服务端返回的 nextCursor 超出 64 位整数范围，结果可能不完整",
        ));
    }
    if p.next == current {
        return Err(trunc_err("服务端分页游标未前进，结果可能不完整"));
    }
    Ok(())
}

fn filter_scope(c: Vec<Value>, scope: &str) -> Vec<Value> {
    if scope.is_empty() || scope == "all" {
        return c;
    }
    c.into_iter()
        .filter(|x| x["anchor"]["scope"].as_str() == Some(scope))
        .collect()
}

fn list_payload(
    node: &str,
    total: &Value,
    has_more: bool,
    next: &str,
    comments: Vec<Value>,
    scope: &str,
) -> Value {
    json!({ "nodeId": node, "total": total, "count": comments.len(), "hasMore": has_more,
        "nextCursor": if next.is_empty() { Value::Null } else { json!(next) },
        "complete": !has_more, "scope": scope, "comments": comments })
}

fn node_space(node: &str, space: &Option<String>) -> DtResult<(String, Option<String>)> {
    let n = node.trim().to_string();
    if n.is_empty() {
        return Err(verr("flag --node is required"));
    }
    let s = some(space);
    if digits(&n) && s.is_none() {
        return Err(verr("--node 为数字 dentry ID 时必须同时提供 --space-id"));
    }
    Ok((n, s))
}

use crate::products::common::utf16_len;

impl DingTalkBot {
    async fn comment_write(&self, label: &str, tool: &str, a: DtResult<Value>) -> ApiResult {
        let to = a
            .as_ref()
            .ok()
            .map(|a| json!({ "nodeId": a["nodeId"] }))
            .unwrap_or(Value::Null);
        self.write(WriteMeta::new(label).to(to), SERVER, tool, a)
            .await
    }

    /// 旧评论体系列表（dws `drive comment list`，已废弃 → `doc-comment/list_file_comments`）。只读。
    /// 严格校验 fileId / total / hasMore / items；`all` 自动翻页最多 10 页（每页 200）。
    pub async fn drive_comment_list(&self, o: DriveCommentListOptions) -> ApiResult {
        const OP: &str = "doc-comment/list_file_comments";
        let r = async {
            let (node, space) = node_space(&o.node, &o.space_id)?;
            let scope = some(&o.scope).unwrap_or_else(|| "all".into());
            if !matches!(scope.as_str(), "all" | "whole" | "partial") {
                return Err(verr("--scope 只能是 all / whole / partial").into());
            }
            let cursor = some(&o.cursor);
            if o.all && cursor.is_some() {
                return Err(verr("--all 与 --cursor 互斥").into());
            }
            if o.all && o.limit.is_some() {
                return Err(verr("--all 与显式 --limit/--page-size 互斥").into());
            }
            let limit = o.limit.unwrap_or(200);
            if !(1..=200).contains(&limit) {
                return Err(verr("--limit/--page-size 必须在 1-200 之间").into());
            }
            if let Some(c) = &cursor {
                if !digits(c) {
                    return Err(verr("--cursor 必须是服务端返回的非负数字游标").into());
                }
                if c.parse::<i64>().is_err() {
                    return Err(verr("--cursor 超出 64 位整数范围").into());
                }
            }
            let mut req = json!({ "fileId": node, "maxResults": if o.all { 200 } else { limit } });
            if let Some(s) = &space {
                req["spaceId"] = json!(s);
            }
            if !o.all {
                if let Some(c) = &cursor {
                    req["nextToken"] = json!(c);
                }
                let d = self
                    .caller()
                    .call(SERVER, "list_file_comments", req)
                    .await?;
                let p = parse_page("list_file_comments", &d)?;
                validate_next(&p, cursor.as_deref().unwrap_or_default())?;
                let c = filter_scope(p.comments, &scope);
                return Ok(list_payload(
                    &p.node, &p.total, p.has_more, &p.next, c, &scope,
                ));
            }
            let mut all = Vec::new();
            let (mut nid, mut total) = (String::new(), Value::Null);
            let mut seen = HashSet::new();
            let mut current = String::new();
            for page_no in 0..10 {
                let mut r2 = req.clone();
                if !current.is_empty() {
                    r2["nextToken"] = json!(current);
                }
                let d = self.caller().call(SERVER, "list_file_comments", r2).await?;
                let p = parse_page("list_file_comments", &d)?;
                if page_no == 0 {
                    nid = p.node.clone();
                    total = p.total.clone();
                }
                all.extend(filter_scope(p.comments.clone(), &scope));
                if !p.has_more {
                    return Ok(list_payload(&nid, &total, false, "", all, &scope));
                }
                validate_next(&p, &current)?;
                if !seen.insert(p.next.clone()) {
                    return Err(trunc_err("分页游标发生循环，结果可能不完整").into());
                }
                current = p.next;
            }
            Err::<Value, Fail>(
                trunc_err("自动翻页达到 10 页上限但服务端仍返回 hasMore=true，结果可能不完整")
                    .into(),
            )
        }
        .await;
        finish(OP, r)
    }

    /// 旧评论体系创建全文评论（dws `drive comment create`，已废弃 → `doc-comment/create_file_comment`）。
    /// `content` 去空白后非空，UTF-16 长度 ≤ 2099。返回 `{nodeId, commentId, ...}`。
    pub async fn drive_comment_create(
        &self,
        node: &str,
        space_id: Option<&str>,
        content: &str,
    ) -> ApiResult {
        const T: &str = "create_file_comment";
        let a = (|| {
            let (n, s) = node_space(node, &space_id.map(str::to_string))?;
            if content.trim().is_empty() {
                return Err(verr("--content 去除首尾空白后不能为空"));
            }
            let len = utf16_len(content);
            if len > 2099 {
                return Err(verr(format!(
                    "--content 最多 2099 个 UTF-16 代码单元，当前为 {len}"
                ))
                .with_code("input_too_large"));
            }
            let mut a = json!({ "fileId": n, "content": content });
            if let Some(s) = s {
                a["spaceId"] = json!(s);
            }
            Ok(a)
        })();
        let to = a
            .as_ref()
            .ok()
            .map(|a| json!({ "fileId": a["fileId"] }))
            .unwrap_or(Value::Null);
        let r = self
            .write(WriteMeta::new("driveCommentCreate").to(to), SERVER, T, a)
            .await;
        if !proceed(&r) {
            return r;
        }
        let v = (|| {
            let raw = r.data.as_ref().unwrap_or(&Value::Null);
            if raw.is_null() {
                return Err(invalid_resp(T, "返回为空"));
            }
            let p = decode_file_comment(raw);
            let nid = nonempty(&p, "fileId").ok_or_else(|| invalid_resp(T, "缺少 fileId"))?;
            let c = p
                .get("comment")
                .and_then(Value::as_object)
                .ok_or_else(|| invalid_resp(T, "缺少 comment 对象"))?;
            validate_comment(T, "comment", c)?;
            let mut out = json!({ "nodeId": nid });
            if let Value::Object(m) = project_comment(c) {
                for (k, v) in m {
                    out[k] = v;
                }
            }
            Ok(out)
        })()
        .map_err(Fail::from);
        settle(r, v)
    }

    /// 新体系全局评论列表（dws `drive comment list-v2` → `doc-comment/list_comments`，commentType=global）。只读。
    /// `limit` 1-50（默认 50）；`resolve_status`：resolved | unresolved。
    pub async fn drive_comment_list_v2(
        &self,
        node: &str,
        limit: Option<i64>,
        cursor: Option<&str>,
        resolve_status: Option<&str>,
    ) -> ApiResult {
        let a = (|| {
            let n = required(node, "node")?;
            let l = limit.unwrap_or(50);
            if !(1..=50).contains(&l) {
                return Err(verr("--limit/--page-size 必须在 1-50 之间"));
            }
            let mut a = json!({ "nodeId": n, "pageSize": l });
            if let Some(c) = cursor.map(str::trim).filter(|s| !s.is_empty()) {
                a["nextToken"] = json!(c);
            }
            if let Some(s) = resolve_status.map(str::trim).filter(|s| !s.is_empty()) {
                if s != "resolved" && s != "unresolved" {
                    return Err(verr("--resolve-status 只能是 resolved / unresolved"));
                }
                a["resolveStatus"] = json!(s);
            }
            a["commentType"] = json!("global");
            Ok(a)
        })();
        match a {
            Ok(a) => self.read(SERVER, "list_comments", a).await,
            Err(e) => finish("doc-comment/list_comments", Err(e.into())),
        }
    }

    /// 新体系创建全局评论（dws `drive comment create-v2` → `doc-comment/create_comment`）。
    pub async fn drive_comment_create_v2(&self, node: &str, content: &str) -> ApiResult {
        let a = (|| {
            let n = required(node, "node")?;
            if content.trim().is_empty() {
                return Err(verr("--content 去除首尾空白后不能为空"));
            }
            Ok(json!({ "nodeId": n, "content": content }))
        })();
        self.comment_write("driveCommentCreateV2", "create_comment", a)
            .await
    }

    /// 回复评论（dws `drive comment reply` → `doc-comment/reply_comment`，emoji=false）。
    pub async fn drive_comment_reply(
        &self,
        node: &str,
        comment_key: &str,
        content: &str,
    ) -> ApiResult {
        let a = (|| {
            let n = required(node, "node")?;
            let k = required(comment_key, "comment-key")?;
            if content.trim().is_empty() {
                return Err(verr("--content 去除首尾空白后不能为空"));
            }
            Ok(json!({ "nodeId": n, "replyCommentKey": k, "content": content, "emoji": false }))
        })();
        self.comment_write("driveCommentReply", "reply_comment", a)
            .await
    }

    /// 修改评论内容（dws `drive comment update` → `doc-comment/update_comment`）。
    pub async fn drive_comment_update(
        &self,
        node: &str,
        comment_key: &str,
        content: &str,
    ) -> ApiResult {
        let a = (|| {
            let n = required(node, "node")?;
            let k = required(comment_key, "comment-key")?;
            if content.trim().is_empty() {
                return Err(verr("--content 去除首尾空白后不能为空"));
            }
            Ok(json!({ "nodeId": n, "commentKey": k, "content": content }))
        })();
        self.comment_write("driveCommentUpdate", "update_comment", a)
            .await
    }

    /// 永久删除评论或回复（dws `drive comment delete` → `doc-comment/delete_comment`）。
    pub async fn drive_comment_delete(&self, node: &str, comment_key: &str) -> ApiResult {
        let a = (|| {
            Ok(
                json!({ "nodeId": required(node, "node")?, "commentKey": required(comment_key, "comment-key")? }),
            )
        })();
        self.comment_write("driveCommentDelete", "delete_comment", a)
            .await
    }

    /// 按 commentKey 批量查询全局评论（dws `drive comment batch-query` → `doc-comment/batch_query_comments`，
    /// 每项补 topicId=global，最多 100 条）。只读。
    pub async fn drive_comment_batch_query(
        &self,
        node: &str,
        comment_keys: &[String],
    ) -> ApiResult {
        let a = (|| {
            let n = required(node, "node")?;
            if comment_keys.is_empty() {
                return Err(verr("missing required flag(s): --comment-key"));
            }
            if comment_keys.len() > 100 {
                return Err(verr(format!(
                    "--comment-key 最多可传 100 条，当前为 {} 条",
                    comment_keys.len()
                )));
            }
            let mut refs = Vec::new();
            for (i, k) in comment_keys.iter().enumerate() {
                let k = k.trim();
                if k.is_empty() {
                    return Err(verr(format!("invalid --comment-key[{i}]: value is empty")));
                }
                refs.push(json!({ "topicId": "global", "commentKey": k }));
            }
            Ok(json!({ "nodeId": n, "comments": refs }))
        })();
        match a {
            Ok(a) => self.read(SERVER, "batch_query_comments", a).await,
            Err(e) => finish("doc-comment/batch_query_comments", Err(e.into())),
        }
    }

    /// 标记评论已解决（dws `drive comment resolve` → `doc-comment/resolve_comment`）。
    pub async fn drive_comment_resolve(&self, node: &str, comment_key: &str) -> ApiResult {
        let a = (|| {
            Ok(
                json!({ "nodeId": required(node, "node")?, "commentKey": required(comment_key, "comment-key")? }),
            )
        })();
        self.comment_write("driveCommentResolve", "resolve_comment", a)
            .await
    }

    /// 恢复为未解决（dws `drive comment restore` → `doc-comment/restore_comment`）。
    pub async fn drive_comment_restore(&self, node: &str, comment_key: &str) -> ApiResult {
        let a = (|| {
            Ok(
                json!({ "nodeId": required(node, "node")?, "commentKey": required(comment_key, "comment-key")? }),
            )
        })();
        self.comment_write("driveCommentRestore", "restore_comment", a)
            .await
    }

    /// 表情回复（dws `drive comment react-reply` → `doc-comment/reply_comment`，emoji=true）。
    /// `reaction` 必须是受支持的钉钉表情名称（如 憨笑、鼓掌、比心、赞），不是 Unicode Emoji。
    pub async fn drive_comment_react_reply(
        &self,
        node: &str,
        comment_key: &str,
        reaction: &str,
    ) -> ApiResult {
        let a = (|| {
            let n = required(node, "node")?;
            let k = required(comment_key, "comment-key")?;
            let name = reaction.trim();
            if reaction != name || !REACTIONS.contains(&name) {
                return Err(verr("--reaction/--content 必须是受支持的钉钉表情名称（如 憨笑、鼓掌、比心、赞），不要传 Unicode Emoji 或任意文本")
                    .with_code("unsupported_comment_reaction"));
            }
            Ok(json!({ "nodeId": n, "replyCommentKey": k, "content": name, "emoji": true }))
        })();
        self.comment_write("driveCommentReact", "reply_comment", a)
            .await
    }

    /// 评论的直接子回复（dws `drive comment list-replies` → `doc-comment/list_replies`，topicId=global）。只读。
    /// `page_size` 1-50（默认 20）。返回 `{nodeId, scope: DIRECT, topicId, commentKey, replies, complete,
    /// scannedCount, stopReason, nextToken?}`。
    pub async fn drive_comment_list_replies(
        &self,
        node: &str,
        comment_key: &str,
        page_size: Option<i64>,
        page_token: Option<&str>,
    ) -> ApiResult {
        const T: &str = "list_replies";
        let r = async {
            let n = required(node, "node")?;
            let k = required(comment_key, "comment-key")?;
            let ps = page_size.unwrap_or(20);
            if !(1..=50).contains(&ps) {
                return Err(verr("--page-size 必须在 1-50 之间").into());
            }
            let tok = page_token.map(str::trim).filter(|s| !s.is_empty());
            let mut a = json!({ "nodeId": n, "commentKey": k, "pageSize": ps });
            if let Some(t) = tok {
                a["pageToken"] = json!(t);
            }
            a["topicId"] = json!("global");
            let d = self.caller().call(SERVER, T, a).await?;
            if d.is_null() {
                return Err(invalid_resp(T, "返回为空").into());
            }
            let p = unwrap_result(&d);
            if nonempty(&p, "scope").as_deref() != Some("DIRECT") {
                return Err(invalid_resp(T, "scope 必须为 DIRECT").into());
            }
            let complete = p
                .get("complete")
                .and_then(Value::as_bool)
                .ok_or_else(|| invalid_resp(T, "缺少布尔字段 complete"))?;
            let items = match p.get("replyList") {
                None => return Err(invalid_resp(T, "缺少 replyList 数组").into()),
                Some(Value::Null) => vec![],
                Some(Value::Array(a)) => a.clone(),
                Some(_) => return Err(invalid_resp(T, "回复列表不是数组").into()),
            };
            let mut replies = Vec::new();
            for (i, it) in items.iter().enumerate() {
                let Value::Object(m) = it else {
                    return Err(invalid_resp(T, &format!("replies[{i}] 不是对象")).into());
                };
                let ck = nonempty(m, "commentKey")
                    .ok_or_else(|| invalid_resp(T, &format!("replies[{i}] 缺少 commentKey")))?;
                let rk = nonempty(m, "replyToCommentKey")
                    .ok_or_else(|| invalid_resp(T, &format!("replies[{i}] 缺少 replyToCommentKey")))?;
                let emoji = m
                    .get("isEmoji")
                    .and_then(Value::as_bool)
                    .ok_or_else(|| invalid_resp(T, &format!("replies[{i}] 缺少布尔字段 isEmoji")))?;
                let mut pr = json!({ "commentKey": ck, "replyToCommentKey": rk, "isEmoji": emoji });
                for key in ["content", "creatorId", "createTime", "updateTime"] {
                    if let Some(v) = m.get(key) {
                        pr[key] = v.clone();
                    }
                }
                replies.push(pr);
            }
            let next = match p.get("nextPageToken") {
                None | Some(Value::Null) => String::new(),
                Some(Value::String(s)) => s.trim().to_string(),
                Some(_) => return Err(invalid_resp(T, "nextPageToken 不是字符串").into()),
            };
            let next = if complete { String::new() } else { next };
            if !complete && next.is_empty() {
                return Err(trunc_err("服务端返回 complete=false 但没有 nextPageToken").into());
            }
            if !complete && tok == Some(next.as_str()) {
                return Err(trunc_err("服务端分页游标未前进").into());
            }
            let scanned = p
                .get("scannedCount")
                .and_then(Value::as_f64)
                .filter(|f| *f >= 0.0 && f.fract() == 0.0)
                .ok_or_else(|| invalid_resp(T, "scannedCount 必须为非负整数"))?;
            let stop = nonempty(&p, "stopReason")
                .filter(|s| matches!(s.as_str(), "END" | "PAGE_SIZE" | "SCAN_LIMIT" | "TIME_LIMIT"))
                .ok_or_else(|| invalid_resp(T, "stopReason 非法"))?;
            let mut out = json!({ "nodeId": n, "scope": "DIRECT", "topicId": "global", "commentKey": k,
                "replies": replies, "complete": complete, "scannedCount": scanned as i64, "stopReason": stop });
            if !next.is_empty() {
                out["nextToken"] = json!(next);
            }
            Ok::<Value, Fail>(out)
        }
        .await;
        finish("doc-comment/list_replies", r)
    }
}
