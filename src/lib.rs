//! # dingtalk-bot
//!
//! 把自己的钉钉号变成自动回复机器人。消息以你本人身份发出。
//!
//! 登录、MCP 工具调用、个人事件订阅与 Stream 长连接、文件上传下载全部是钉钉 Workspace CLI（dws）
//! 源码的原生 Rust 移植（见 [`dingtalk`]），运行时不需要 dws.exe 或 Node.js；登录态与 dws 共用。
//!
//! 两个入口：
//!
//! - [`Client`]：调接口。收发消息、读历史、管理群，以及按产品分组的其他接口（`client.contact()` 等）。
//! - [`DingTalkBot`]：`Client` 加上监听、中间件和路由，用来写自动回复。`Client` 的方法都能直接在它上面调用。
//!
//! 返回值是 [`ApiResult`]，可以用 [`ApiResult::into_result`]、[`ApiResult::parse`]、
//! [`ApiResult::into_receipt`]、[`ApiResult::into_messages`] 转成带类型的 `Result`。
//!
//! ```no_run
//! use dingtalk_bot::{guards, BotOptions, DingTalkBot, ListenSpec};
//! use regex::Regex;
//!
//! # async fn demo() -> anyhow::Result<()> {
//! let bot = DingTalkBot::new(BotOptions { dry_run: true, ..Default::default() });
//! bot.middleware(guards::direct_only());
//! bot.middleware(guards::rate_limit(guards::RateLimit { cooldown_seconds: 30, max_per_hour: 40 }));
//! bot.hear(Regex::new(r"^查(.+)").unwrap(), |msg| async move {
//!     msg.reply(&format!("查 {}", msg.cap(1))).await;
//! });
//! bot.fallback(|msg| async move { msg.reply("稍后回复").await; });
//! bot.start().await?;
//! bot.listen(ListenSpec::all_direct());
//! # Ok(()) }
//! ```

pub mod api;
pub mod bot;
pub mod dingtalk;
pub mod event_ext;
pub mod guards;
pub mod history;
pub mod im_ext;
pub mod message;
pub mod products;
pub mod result;
pub mod send;
pub mod types;
pub mod util;

pub use api::{
    ChatCreateOptions, ChatListOptions, ChatMembersOptions, EventListOptions, EventStatusOptions,
    MyGroupsOptions, TopConversationsOptions, UnreadChatsOptions,
};
pub use bot::ConsumedEvent;
pub use bot::{
    ApiResult, BotContent, BotEvent, BotOptions, BotTarget, Client, DingTalkBot, ListenSpec, ListenerHandle,
    ListenerStatus, Next, Pattern, SendOptions, Target, ReplyOptions, FileOptions, InviteOptions, CardOptions, HandlerResult, UserInfo, WebhookContent, WebhookOptions,
    WriteMeta,
};
pub use dingtalk::event::RuleOptions;
pub use dingtalk::{DingTalk, DtError, ErrorKind, ToolCaller};
pub use event_ext::{AppEventSend, ConsumeSpec};
pub use history::{
    AtMeOptions, DownloadTo, FlagListOptions, GetMessagesOptions, MgetOptions,
    RecentConversationsOptions, SearchMessagesOptions, ThreadRepliesOptions,
};
pub use im_ext::{
    ChatListMineOptions, ChatSearchOptions, EditMessageOptions, JoinAudit, TextEmotion,
};
pub use message::{Message, MessageType};
pub use result::{ApiError, ChatMessage, MessagePage, SendReceipt};
pub use send::{DownloadResourceOptions, StreamCardOptions};
pub use types::{
    ChatSort, ConversationFilter, ConversationKind, EventCategory, FileMessageType, GroupType,
    ListenEvent, ListenKind, MemberType, ResourceType, SortOrder, SubscriptionStatus,
};
pub use util::BoxFuture;
