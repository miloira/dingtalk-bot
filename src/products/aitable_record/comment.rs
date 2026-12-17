//! 记录评论：`aitable comment list / create / reply / update / delete`（dws `helpers/aitable_comment.go`）。
//! 评论绑定 baseId / tableId / recordId，不是电子表格单元格批注。

use serde_json::{json, Value};

use super::common::*;
use super::query::unified_data;
use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::DtResult;

const MAX_NODES: usize = 100;
const MAX_TEXT_UNITS: usize = 10000;
const MAX_MENTIONS: usize = 20;
const MAX_IMAGES: usize = 9;
const MAX_IMAGE_SIZE: i64 = 20000;

/// 评论正文写入参数（`content` 与 `rich_content` 必须且只能提供一个）。
#[derive(Debug, Clone, Default)]
pub struct AitableCommentWriteOptions {
    pub base_id: String,
    pub table_id: String,
    pub record_id: String,
    /// 话题 ID（reply / update 必填，来自 comment create / list）
    pub topic_id: Option<String>,
    /// 评论标识（reply → replyCommentKey，update → commentKey）
    pub comment_key: Option<String>,
    /// 纯文本正文
    pub content: Option<String>,
    /// text / mention / image 有序节点 JSON 数组
    pub rich_content: Option<Value>,
}

use crate::products::common::utf16_len;

fn text_content(raw: &str) -> DtResult<Value> {
    if raw.trim().is_empty() {
        return Err(verr("--content 不能为空"));
    }
    if utf16_len(raw) > MAX_TEXT_UNITS {
        return Err(verr(format!(
            "--content 文本长度不能超过 {MAX_TEXT_UNITS} 个 UTF-16 字符"
        )));
    }
    Ok(json!([{ "type": "text", "text": raw }]))
}

fn image_url_ok(v: &str) -> bool {
    let Some(id) = v
        .strip_prefix("/core/api/resources/")
        .and_then(|s| s.strip_suffix("/detail"))
    else {
        return false;
    };
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// dws `parseAitableCommentRichContent`。
fn rich_content(v: &Value) -> DtResult<Value> {
    let nodes = v
        .as_array()
        .ok_or_else(|| verr("--rich-content 必须是有效的 JSON 对象数组"))?;
    if nodes.is_empty() || nodes.len() > MAX_NODES {
        return Err(verr(format!(
            "--rich-content 节点数必须在 1-{MAX_NODES} 之间"
        )));
    }
    let (mut text_units, mut mentions, mut images, mut has) = (0usize, 0usize, 0usize, false);
    for (i, n) in nodes.iter().enumerate() {
        let m = n
            .as_object()
            .ok_or_else(|| verr("--rich-content 必须是有效的 JSON 对象数组"))?;
        let t = m
            .get("type")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| verr(format!("--rich-content[{i}].type 必须是非空字符串")))?;
        let allowed: &[&str] = match t {
            "text" => &["type", "text"],
            "mention" => &["type", "userId", "corpId"],
            "image" => &["type", "url", "width", "height"],
            _ => {
                return Err(verr(format!(
                    "--rich-content[{i}].type 只允许 text、mention 或 image"
                )))
            }
        };
        let mut unknown: Vec<&String> = m
            .keys()
            .filter(|k| !allowed.contains(&k.as_str()))
            .collect();
        unknown.sort();
        if let Some(k) = unknown.first() {
            return Err(verr(format!(
                "--rich-content[{i}] {t} 节点包含未声明字段 {k}"
            )));
        }
        match t {
            "text" => {
                let s = m.get("text").and_then(Value::as_str).ok_or_else(|| {
                    verr(format!("--rich-content[{i}] text 节点必须包含字符串 text"))
                })?;
                text_units += utf16_len(s);
                has |= !s.trim().is_empty();
            }
            "mention" => {
                if !m
                    .get("userId")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty())
                {
                    return Err(verr(format!(
                        "--rich-content[{i}] mention 节点必须包含非空外部 userId"
                    )));
                }
                if let Some(c) = m.get("corpId") {
                    if !c.as_str().is_some_and(|s| !s.trim().is_empty()) {
                        return Err(verr(format!("--rich-content[{i}].corpId 必须是非空字符串")));
                    }
                }
                mentions += 1;
                has = true;
            }
            _ => {
                if !m
                    .get("url")
                    .and_then(Value::as_str)
                    .is_some_and(image_url_ok)
                {
                    return Err(verr(format!(
                        "--rich-content[{i}].url 必须匹配 /core/api/resources/<resourceId>/detail"
                    )));
                }
                for f in ["width", "height"] {
                    if let Some(v) = m.get(f) {
                        if !int64(v).is_some_and(|n| (1..=MAX_IMAGE_SIZE).contains(&n)) {
                            return Err(verr(format!(
                                "--rich-content[{i}].{f} 必须是 1-{MAX_IMAGE_SIZE} 的整数"
                            )));
                        }
                    }
                }
                images += 1;
                has = true;
            }
        }
    }
    if !has {
        return Err(verr("--rich-content 必须包含非空文本、mention 或 image"));
    }
    if text_units > MAX_TEXT_UNITS {
        return Err(verr(format!(
            "--rich-content 文本总长度不能超过 {MAX_TEXT_UNITS} 个 UTF-16 字符"
        )));
    }
    if mentions > MAX_MENTIONS {
        return Err(verr(format!(
            "--rich-content mention 节点不能超过 {MAX_MENTIONS} 个"
        )));
    }
    if images > MAX_IMAGES {
        return Err(verr(format!(
            "--rich-content image 节点不能超过 {MAX_IMAGES} 个"
        )));
    }
    Ok(v.clone())
}

/// dws `normalizeAitableCommentItem`。
fn check_item(tool: &str, v: &Value) -> DtResult<()> {
    let bad = |d: String| {
        rerr(
            "invalid_comment_result",
            format!("aitable/{tool} 返回无效评论结果: {d}"),
        )
    };
    let m = v
        .as_object()
        .ok_or_else(|| bad("data 不是 JSON 对象".into()))?;
    for k in ["topicId", "commentKey"] {
        if !m
            .get(k)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            return Err(bad(format!("data.{k} 不是非空字符串")));
        }
    }
    for k in [
        "replyCommentKey",
        "content",
        "creatorUserId",
        "creatorCorpId",
    ] {
        if m.get(k).is_some_and(|v| !v.is_null() && !v.is_string()) {
            return Err(bad(format!("data.{k} 不是字符串或 null")));
        }
    }
    if let Some(rc) = m.get("richContent").filter(|v| !v.is_null()) {
        let a = rc
            .as_array()
            .ok_or_else(|| bad("data.richContent 不是数组或 null".into()))?;
        if let Some(i) = a.iter().position(|n| !n.is_object()) {
            return Err(bad(format!("data.richContent[{i}] 不是 JSON 对象")));
        }
    }
    for k in ["createTime", "updateTime"] {
        if m.get(k).is_some_and(|v| !v.is_null() && int64(v).is_none()) {
            return Err(bad(format!("data.{k} 不是整数或 null")));
        }
    }
    Ok(())
}

impl DingTalkBot {
    /// 分页查询记录评论（dws `aitable comment list` → `list_comments`）：`limit` 1-100（默认 50）→ pageSize，
    /// `cursor` → nextToken；返回 `comments` 与 `pagination{endpointExhausted,nextToken}`，comments 为空不代表结束。
    pub async fn aitable_comment_list(
        &self,
        base_id: &str,
        table_id: &str,
        record_id: &str,
        limit: Option<i64>,
        cursor: Option<&str>,
    ) -> ApiResult {
        const T: &str = "list_comments";
        let limit = limit.unwrap_or(50);
        if !(1..=100).contains(&limit) {
            return fail(P, T, verr("--limit 必须在 1-100 之间"));
        }
        if [base_id, table_id, record_id]
            .iter()
            .any(|v| v.trim().is_empty())
        {
            return fail(P, T, verr("--base-id / --table-id / --record-id 不能为空"));
        }
        let cursor = cursor.map(str::trim).filter(|c| !c.is_empty());
        let mut a = json!({ "baseId": base_id.trim(), "tableId": table_id.trim(), "recordId": record_id.trim(), "pageSize": limit });
        if let Some(c) = cursor {
            a["nextToken"] = json!(c);
        }
        let data = match call(self, P, T, a).await {
            Ok(d) => unified_data(&d),
            Err(e) => return fail(P, T, e),
        };
        let bad = |d: &str| {
            fail(
                P,
                T,
                rerr(
                    "invalid_comment_result",
                    format!("aitable/list_comments 返回无效评论结果: {d}"),
                ),
            )
        };
        let Some(page) = data.as_object() else {
            return bad("data 不是 JSON 对象");
        };
        let Some(comments) = page.get("comments").and_then(Value::as_array) else {
            return bad("data.comments 不是数组");
        };
        for (i, c) in comments.iter().enumerate() {
            if let Err(e) = check_item(T, c) {
                return bad(&format!("data.comments[{i}] 无效: {}", e.message));
            }
        }
        let Some(has_more) = page.get("hasMore").and_then(Value::as_bool) else {
            return bad("data.hasMore 不是布尔值");
        };
        let next = match page.get("nextToken") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.trim().to_string(),
            _ => return bad("data.nextToken 不是字符串或 null"),
        };
        if has_more && cursor.unwrap_or_default() == next {
            return bad("data.nextToken 未前进");
        }
        if has_more && next.is_empty() {
            return bad("分页状态无效: 未结束但缺少 nextToken");
        }
        let mut out: Obj = page
            .iter()
            .filter(|(k, _)| !["hasMore", "nextToken", "success"].contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        out.insert(
            "pagination".into(),
            json!({ "endpointExhausted": !has_more, "nextToken": next, "pages": 1, "items": comments.len() }),
        );
        ok(P, T, Value::Object(out))
    }

    /// 在记录上创建评论（dws `aitable comment create` → `create_comment`，非幂等；超时先 list 对账）。
    pub async fn aitable_comment_create(&self, o: AitableCommentWriteOptions) -> ApiResult {
        self.aitable_rec_comment_write("create_comment", None, o)
            .await
    }

    /// 回复记录评论（dws `aitable comment reply` → `reply_comment`；comment_key → replyCommentKey）。
    pub async fn aitable_comment_reply(&self, o: AitableCommentWriteOptions) -> ApiResult {
        self.aitable_rec_comment_write("reply_comment", Some("replyCommentKey"), o)
            .await
    }

    /// 完整替换本人评论正文（dws `aitable comment update` → `update_comment`；content 会移除原 mention 和图片）。
    pub async fn aitable_comment_update(&self, o: AitableCommentWriteOptions) -> ApiResult {
        self.aitable_rec_comment_write("update_comment", Some("commentKey"), o)
            .await
    }

    /// 删除本人评论（dws `aitable comment delete` → `delete_comment`，不可恢复）。
    pub async fn aitable_comment_delete(
        &self,
        base_id: &str,
        table_id: &str,
        record_id: &str,
        topic_id: &str,
        comment_key: &str,
    ) -> ApiResult {
        const T: &str = "delete_comment";
        let a = json!({ "baseId": base_id.trim(), "tableId": table_id.trim(), "recordId": record_id.trim(),
            "topicId": topic_id.trim(), "commentKey": comment_key.trim() });
        let args = if [base_id, table_id, record_id, topic_id, comment_key]
            .iter()
            .any(|v| v.trim().is_empty())
        {
            Err(verr(
                "--base-id / --table-id / --record-id / --topic-id / --comment-key 不能为空",
            ))
        } else {
            Ok(a.clone())
        };
        let r = self
            .write(WriteMeta::new("aitableCommentDelete").to(a), P, T, args)
            .await;
        comment_post(T, r)
    }

    async fn aitable_rec_comment_write(
        &self,
        tool: &str,
        key_prop: Option<&str>,
        o: AitableCommentWriteOptions,
    ) -> ApiResult {
        let args = (|| {
            for (f, v) in [
                ("base-id", &o.base_id),
                ("table-id", &o.table_id),
                ("record-id", &o.record_id),
            ] {
                required(v, f)?;
            }
            let mut a = obj(
                json!({ "baseId": o.base_id.trim(), "tableId": o.table_id.trim(), "recordId": o.record_id.trim() }),
            );
            if let Some(k) = key_prop {
                let topic = required(o.topic_id.as_deref().unwrap_or_default(), "topic-id")?;
                let key = required(o.comment_key.as_deref().unwrap_or_default(), "comment-key")?;
                a.insert("topicId".into(), json!(topic));
                a.insert(k.into(), json!(key));
            }
            let body = match (&o.content, &o.rich_content) {
                (Some(c), None) => text_content(c)?,
                (None, Some(r)) => rich_content(r)?,
                _ => return Err(verr("--content 与 --rich-content 必须且只能提供一个")),
            };
            a.insert("richContent".into(), body);
            Ok(Value::Object(a))
        })();
        let to = json!({ "recordId": o.record_id, "topicId": o.topic_id });
        let r = self
            .write(WriteMeta::new("aitableComment").to(to), P, tool, args)
            .await;
        comment_post(tool, r)
    }
}

/// 写成功后取统一信封 data 并校验评论结构。
fn comment_post(tool: &str, mut r: ApiResult) -> ApiResult {
    if !r.ok || r.dry_run || r.already_sent {
        return r;
    }
    let d = unified_data(r.data.as_ref().unwrap_or(&Value::Null));
    if let Err(e) = check_item(tool, &d) {
        r.ok = false;
        r.error = Some(e.message);
        r.error_code = e.code;
        return r;
    }
    r.data = Some(d);
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rich() {
        assert!(rich_content(
            &json!([{"type":"text","text":"hi"},{"type":"mention","userId":"u"}])
        )
        .is_ok());
        assert!(rich_content(&json!([{"type":"text","text":"  "}])).is_err());
        assert!(rich_content(
            &json!([{"type":"image","url":"/core/api/resources/r_1/detail","width":10}])
        )
        .is_ok());
        assert!(rich_content(&json!([{"type":"image","url":"https://x"}])).is_err());
        assert!(rich_content(&json!([{"type":"text","text":"a","x":1}])).is_err());
    }
}
