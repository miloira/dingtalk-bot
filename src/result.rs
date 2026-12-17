//! 带类型地读取 [`ApiResult`]：转成 `Result` 以便使用 `?`，或者把常用返回解析成结构体。
//!
//! ```no_run
//! use dingtalk_bot::{DingTalkBot, GetMessagesOptions, SendOptions, Target};
//!
//! # async fn demo(bot: DingTalkBot) -> Result<(), dingtalk_bot::ApiError> {
//! let to = Target::UserQuery("张三".into());
//!
//! // 失败时返回 Err(ApiError)，可以直接用 `?`
//! let receipt = bot
//!     .send_text(&to, "你好", SendOptions { wait_delivery: true, ..Default::default() })
//!     .await
//!     .into_receipt()?;
//! println!("消息 ID：{:?}", receipt.message_id);
//!
//! // 读历史：解析成 ChatMessage 列表
//! let page = bot.get_messages(&to, GetMessagesOptions::default()).await.into_messages()?;
//! for m in &page.messages {
//!     println!("{}: {}", m.sender.as_deref().unwrap_or("?"), m.text.as_deref().unwrap_or(""));
//! }
//!
//! // 其他方法：解析成自己定义的结构体
//! #[derive(serde::Deserialize)]
//! struct Profile { name: Option<String> }
//! let me: Profile = bot.contact().get_my_profile().await.parse()?;
//! # Ok(()) }
//! ```

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::bot::ApiResult;

/// [`ApiResult`] 失败时的错误。
#[derive(Debug, Clone)]
pub struct ApiError {
    /// 失败原因。
    pub message: String,
    /// 服务端错误码（如有）。
    pub code: Option<String>,
    /// 调用的工具（`product/tool`）。
    pub tool: Option<String>,
    /// 失败前已经拿到的数据（读取类方法结果不完整时）。
    pub partial: Option<Value>,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(t) = &self.tool {
            write!(f, "{t}: ")?;
        }
        f.write_str(&self.message)?;
        if let Some(c) = &self.code {
            write!(f, "（错误码 {c}）")?;
        }
        Ok(())
    }
}

impl std::error::Error for ApiError {}

impl ApiResult {
    /// 成功时返回 `data`（没有数据时为 `Value::Null`），失败时返回 [`ApiError`]。
    ///
    /// dry-run 视为成功。`already_sent`（同一幂等键已经发过）也视为成功。
    pub fn into_result(self) -> Result<Value, ApiError> {
        if self.ok {
            return Ok(self.data.unwrap_or(Value::Null));
        }
        Err(ApiError {
            message: self.error.unwrap_or_else(|| "调用失败".into()),
            code: self.error_code,
            tool: self.tool,
            partial: self.data,
        })
    }

    /// 把 `data` 解析成 `T`。失败或者结构不匹配时返回 [`ApiError`]。
    pub fn parse<T: DeserializeOwned>(self) -> Result<T, ApiError> {
        let tool = self.tool.clone();
        let data = self.into_result()?;
        serde_json::from_value(data.clone()).map_err(|e| ApiError {
            message: format!("返回数据无法解析：{e}"),
            code: None,
            tool,
            partial: Some(data),
        })
    }

    /// 发送类方法的回执。没有回执（例如 dry-run）时返回 `None`。
    pub fn receipt(&self) -> Option<SendReceipt> {
        self.data.as_ref().and_then(SendReceipt::from_data)
    }

    /// 发送类方法：失败返回 [`ApiError`]，成功返回回执。dry-run 时回执的字段都为空。
    pub fn into_receipt(self) -> Result<SendReceipt, ApiError> {
        let dry_run = self.dry_run;
        let already_sent = self.already_sent;
        let data = self.into_result()?;
        let mut r = SendReceipt::from_data(&data).unwrap_or_default();
        r.dry_run = dry_run;
        r.already_sent = already_sent;
        Ok(r)
    }

    /// 读取消息类方法（`get_messages`、`search_messages`、`list_thread_replies` 等）：
    /// 把 `data.messages` 解析成 [`MessagePage`]。
    ///
    /// 结果不完整（例如补查表情失败）时返回 `Err`，已拿到的数据在 [`ApiError::partial`] 里，
    /// 可以用 [`MessagePage::from_value`] 解析。
    pub fn into_messages(self) -> Result<MessagePage, ApiError> {
        let data = self.into_result()?;
        Ok(MessagePage::from_value(data))
    }
}

/// 发送回执。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SendReceipt {
    /// 消息 ID，可用于撤回、引用、表情等后续操作。服务端异步发送且没等送达时可能为空。
    pub message_id: Option<String>,
    /// 会话 ID。
    pub conversation_id: Option<String>,
    /// 服务端异步发送任务 ID。
    pub task_id: Option<String>,
    /// `wait_delivery` 时的送达状态：`delivered`、`unknown` 或服务端返回的状态。
    pub delivery_status: Option<String>,
    /// 本次使用的幂等键。
    pub idempotency_key: Option<String>,
    /// dry-run，没有真正发送。
    pub dry_run: bool,
    /// 同一幂等键已经发过，这次没有重复发送。
    pub already_sent: bool,
}

fn s(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).filter(|x| !x.is_empty()).map(str::to_string)
}

impl SendReceipt {
    fn from_data(data: &Value) -> Option<SendReceipt> {
        let rc = data.get("sendReceipt")?;
        let mref = rc.get("messageRef").cloned().unwrap_or(Value::Null);
        Some(SendReceipt {
            message_id: s(data, "openMessageId").or_else(|| s(&mref, "openMessageId")),
            conversation_id: s(data, "conversationId").or_else(|| s(&mref, "openConversationId")),
            task_id: s(rc, "openTaskId"),
            delivery_status: s(data, "deliveryStatus"),
            idempotency_key: s(data, "idempotencyKey"),
            dry_run: false,
            already_sent: false,
        })
    }
}

/// 一页消息。
#[derive(Debug, Clone, Default)]
pub struct MessagePage {
    pub messages: Vec<ChatMessage>,
    /// 还有更多数据。
    pub has_more: bool,
    /// 续页参数（`nextPage` / `nextCursor`），原样保留。
    pub next_page: Option<Value>,
    /// 其余字段（`queryRange`、`failures`、`resourceDownloads` 等），原样保留。
    pub extra: Map<String, Value>,
}

impl MessagePage {
    /// 从读取类方法的 `data` 解析，例如结果不完整时的 [`ApiError::partial`]。
    pub fn from_value(data: Value) -> MessagePage {
        let mut obj = match data {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        let messages = match obj.remove("messages") {
            Some(Value::Array(a)) => a
                .into_iter()
                .filter_map(|m| serde_json::from_value(m).ok())
                .collect(),
            _ => Vec::new(),
        };
        let has_more = obj.get("hasMore").and_then(Value::as_bool).unwrap_or(false);
        let next_page = obj.remove("nextPage").or_else(|| obj.remove("nextCursor"));
        MessagePage { messages, has_more, next_page, extra: obj }
    }
}

/// 读取类方法返回的一条消息（统一投影后的字段）。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessage {
    pub message_id: Option<String>,
    pub conversation_id: Option<String>,
    pub thread_id: Option<String>,
    /// 发送人显示名。
    pub sender: Option<String>,
    pub sender_id: Option<String>,
    pub text: Option<String>,
    /// 服务端时间，原样保留（字符串或毫秒数）。
    pub create_time: Option<Value>,
    pub message_type: Option<Value>,
    /// 引用的原消息。
    pub quoted_message: Option<Value>,
    /// 表情回应汇总。
    pub reactions: Option<Value>,
    /// 其余字段（`conversation`、`thread`、`resourceRefs` 等），原样保留。
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
