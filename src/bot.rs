//! [`DingTalkBot`]：把“收”和“发”封装在一起，全部原生实现，不调用 dws.exe。
//!
//! - 收：[`crate::dingtalk::event`] 个人事件订阅 + Stream 长连接 → [`BotEvent`] / 中间件 / 路由
//! - 发：[`crate::dingtalk::chat`] 构造参数 → MCP `send_personal_message` 等工具
//!
//! 处理链：原始事件 → [`Message`] → 去重 / 过滤自己 → 中间件 → 路由（hear / fallback）。
//! 写操作受 `dry_run` 控制：dry_run 时只解析目标、拼好参数并记日志，不发请求。

use crate::util::{MutexExt, RwLockExt};
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use regex::Regex;
use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::dingtalk::chat::{self, MsgOpts, ResolvedTarget};
use crate::dingtalk::event::{self, EventClient, EventHub, HubEvent, ListenTarget, StreamState};
use crate::dingtalk::resolver::{self, Need};
use crate::dingtalk::{DingTalk, DtError, DtResult, ToolCaller};
use crate::message::{Message, MessageType};
use crate::send::group_of;
use crate::types::{FileMessageType, ListenEvent, ListenKind};
use crate::util::{hash_key, now_iso, pid_alive, BoxFuture};

pub use crate::dingtalk::chat::Target;

/* ------------------------------------------------------------------ */
/* 类型                                                                */
/* ------------------------------------------------------------------ */

/// 构造参数。
#[derive(Debug, Clone)]
pub struct BotOptions {
    /// 登录态目录，默认与 dws 共用（`%DWS_CONFIG_DIR%` 或 `%USERPROFILE%\.dws`）。
    pub config_dir: Option<PathBuf>,
    /// profile 选择器（多组织时用），同 `dws --profile`。
    pub profile: Option<String>,
    /// true = 写操作只记日志不执行。
    pub dry_run: bool,
    /// 消息是否带 AI 角标，默认 false。
    pub ai_tag: bool,
    /// 设置后把 in/out/skip/fail 写成 `<log_dir>/YYYY-MM-DD.jsonl`。
    pub log_dir: Option<PathBuf>,
    /// 日志是否记录正文，默认 true。
    pub log_content: bool,
    /// 设置后启用单实例锁。
    pub lock_file: Option<PathBuf>,
    /// 记录本进程创建的事件订阅，下次启动时清理异常退出遗留的订阅。
    pub subscription_state_file: Option<PathBuf>,
    /// 是否把自己发出的消息也交给处理链，默认 false。
    pub handle_self: bool,
    /// 建订阅 / 长连接连续失败的最大重试次数，默认 5。
    pub max_restarts: u32,
    /// 单次 MCP 调用超时，默认 30 秒。
    pub timeout: Duration,
    /// 工作目录：发送本地文件 / Markdown 图片、下载资源的相对路径都相对它（且不能越出它）。
    pub cwd: PathBuf,
    /// 监听收到的消息最多同时处理多少条，默认 16；0 = 不限。
    /// 超出的按到达顺序排队，避免消息突发时同时发起大量 MCP 调用。
    pub max_concurrency: usize,
}

impl Default for BotOptions {
    fn default() -> Self {
        BotOptions {
            config_dir: None,
            profile: None,
            dry_run: false,
            ai_tag: false,
            log_dir: None,
            log_content: true,
            lock_file: None,
            subscription_state_file: None,
            handle_self: false,
            max_restarts: 5,
            timeout: Duration::from_secs(30),
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            max_concurrency: 16,
        }
    }
}

/// 发消息的选项：`send_text`、`send_markdown`、`send_image`、`send_image_by_id`、
/// `send_contact_card`、`send_to_name`、`send_to_group_name` 和 `Message::reply_with`。
#[derive(Debug, Clone, Default)]
pub struct SendOptions {
    /// 幂等键原文；同一个键服务端只接收一次。省略则随机。
    pub key: Option<String>,
    /// 覆盖 [`BotOptions::ai_tag`]。
    pub ai_tag: Option<bool>,
    /// 群聊 @ 的 openDingTalkId。
    pub at_open_dingtalk_ids: Vec<String>,
    /// 群聊 @所有人。
    pub at_all: bool,
    /// Markdown 标题（只对 Markdown 生效）。
    pub title: Option<String>,
    /// 等待服务端确认送达（最多约 2 秒，只对文本和 Markdown 生效）。
    pub wait_delivery: bool,
}

/// 引用回复的选项：`reply`、`reply_as_bot` 和 `Message::quote_with`。
#[derive(Debug, Clone, Default)]
pub struct ReplyOptions {
    /// 幂等键原文；同一个键服务端只接收一次。省略则随机。
    pub key: Option<String>,
    /// 覆盖 [`BotOptions::ai_tag`]。
    pub ai_tag: Option<bool>,
    /// 群聊 @ 的 openDingTalkId。
    pub at_open_dingtalk_ids: Vec<String>,
    /// 群聊 @所有人。
    pub at_all: bool,
    /// Markdown 标题（`reply_as_bot` 用）。
    pub title: Option<String>,
    /// 等待服务端确认送达（最多约 2 秒）。
    pub wait_delivery: bool,
    /// 源消息所在会话（校验用，可省略）。
    pub conversation_id: Option<String>,
    /// 单聊引用回复：对方 openDingTalkId（会校验与源消息会话一致）。
    pub open_dingtalk_id: Option<String>,
    /// 在话题（Thread）内回复。
    pub in_thread: bool,
    /// 源消息还不是话题时先转成话题（需同时设置 `in_thread`）。
    pub create_thread: bool,
    /// 期望的话题 ID（校验用）。
    pub thread_id: Option<String>,
}

impl From<SendOptions> for ReplyOptions {
    fn from(o: SendOptions) -> Self {
        ReplyOptions {
            key: o.key,
            ai_tag: o.ai_tag,
            at_open_dingtalk_ids: o.at_open_dingtalk_ids,
            at_all: o.at_all,
            title: o.title,
            wait_delivery: o.wait_delivery,
            ..Default::default()
        }
    }
}

/// `send_file` 的选项。文件消息不支持 @。
#[derive(Debug, Clone, Default)]
pub struct FileOptions {
    /// 幂等键原文；同一个键服务端只接收一次。省略则随机。
    pub key: Option<String>,
    /// 覆盖 [`BotOptions::ai_tag`]。
    pub ai_tag: Option<bool>,
    /// 消息类型，默认 `File`（服务端都按文件消息展示）。
    pub msg_type: Option<FileMessageType>,
}

/// `send_group_invite` 的选项。
#[derive(Debug, Clone, Default)]
pub struct InviteOptions {
    /// 幂等键原文；同一个键服务端只接收一次。省略则随机。
    pub key: Option<String>,
    /// 邀请链接有效秒数，省略或 0 为永久。
    pub expires_seconds: Option<u64>,
}

/// `send_card` 的选项。
#[derive(Debug, Clone, Default)]
pub struct CardOptions {
    /// 幂等键原文；同一个键服务端只接收一次。省略则随机。
    pub key: Option<String>,
    /// 覆盖 [`BotOptions::ai_tag`]。
    pub ai_tag: Option<bool>,
    /// 群聊 @ 的 openDingTalkId。
    pub at_open_dingtalk_ids: Vec<String>,
    /// 群聊 @所有人。
    pub at_all: bool,
    /// 会话列表里显示的卡片摘要。
    pub card_summary: Option<String>,
    /// 是否允许转发。
    pub support_forward: bool,
}

/// 内部统一的发送参数：各个公开选项类型都先转成它。
#[derive(Debug, Clone, Default)]
pub(crate) struct SendParams {
    pub key: Option<String>,
    pub ai_tag: Option<bool>,
    pub at_open_dingtalk_ids: Vec<String>,
    pub at_all: bool,
    pub title: Option<String>,
    pub conversation_id: Option<String>,
    pub open_dingtalk_id: Option<String>,
    pub in_thread: bool,
    pub create_thread: bool,
    pub thread_id: Option<String>,
    pub wait_delivery: bool,
    pub msg_type: Option<FileMessageType>,
    pub expires_seconds: Option<u64>,
    pub card_summary: Option<String>,
    pub support_forward: bool,
}

impl From<SendOptions> for SendParams {
    fn from(o: SendOptions) -> Self {
        SendParams {
            key: o.key,
            ai_tag: o.ai_tag,
            at_open_dingtalk_ids: o.at_open_dingtalk_ids,
            at_all: o.at_all,
            title: o.title,
            wait_delivery: o.wait_delivery,
            ..Default::default()
        }
    }
}

impl From<ReplyOptions> for SendParams {
    fn from(o: ReplyOptions) -> Self {
        SendParams {
            key: o.key,
            ai_tag: o.ai_tag,
            at_open_dingtalk_ids: o.at_open_dingtalk_ids,
            at_all: o.at_all,
            title: o.title,
            wait_delivery: o.wait_delivery,
            conversation_id: o.conversation_id,
            open_dingtalk_id: o.open_dingtalk_id,
            in_thread: o.in_thread,
            create_thread: o.create_thread,
            thread_id: o.thread_id,
            ..Default::default()
        }
    }
}

impl From<FileOptions> for SendParams {
    fn from(o: FileOptions) -> Self {
        SendParams { key: o.key, ai_tag: o.ai_tag, msg_type: o.msg_type, ..Default::default() }
    }
}

impl From<InviteOptions> for SendParams {
    fn from(o: InviteOptions) -> Self {
        SendParams { key: o.key, expires_seconds: o.expires_seconds, ..Default::default() }
    }
}

impl From<CardOptions> for SendParams {
    fn from(o: CardOptions) -> Self {
        SendParams {
            key: o.key,
            ai_tag: o.ai_tag,
            at_open_dingtalk_ids: o.at_open_dingtalk_ids,
            at_all: o.at_all,
            card_summary: o.card_summary,
            support_forward: o.support_forward,
            ..Default::default()
        }
    }
}

/// 企业机器人（`bot/*`）发送目标。
#[derive(Debug, Clone, Default)]
pub struct BotTarget {
    pub group: Option<String>,
    pub groups: Vec<String>,
    pub user_ids: Vec<String>,
    pub open_dingtalk_ids: Vec<String>,
}

/// 企业机器人发送内容。
#[derive(Debug, Clone)]
pub enum BotContent {
    /// 按 markdown 发送
    Text(String),
    Markdown(String),
    /// 网络图片（http/https，不含凭据）
    ImageUrl(String),
    /// 工作目录内的本地文件（只能发给一个群或一个人）
    File(String),
}

/// Webhook 发送内容。
#[derive(Debug, Clone)]
pub enum WebhookContent {
    Text(String),
    Markdown {
        title: Option<String>,
        markdown: String,
    },
}

#[derive(Debug, Clone, Default)]
pub struct WebhookOptions {
    pub at_mobiles: Vec<String>,
    pub at_user_ids: Vec<String>,
    pub at_all: bool,
}

/// 监听参数，对应 `dws event +listen-im`。
///
/// ```
/// use dingtalk_bot::{ListenEvent, ListenSpec};
///
/// let all = ListenSpec::all_direct();
/// let boss = ListenSpec::sender_name("张三");
/// let mut project = ListenSpec::group_name("项目群");
/// project.events = vec![ListenEvent::Message, ListenEvent::Recall];
/// project.query = Some("上线,发布".into());
/// ```
#[derive(Debug, Clone)]
pub struct ListenSpec {
    /// 监听范围
    pub kind: ListenKind,
    /// 监听的事件，默认只有 `Message`。`AtMe` 和 `All*` 只支持 `Message`
    pub events: Vec<ListenEvent>,
    /// kind=Sender 时三选一
    pub open_dingtalk_id: Option<String>,
    pub user_id: Option<String>,
    pub user_query: Option<String>,
    /// kind=Group 时二选一
    pub chat_id: Option<String>,
    pub chat_query: Option<String>,
    /// 关键词过滤（逗号分隔），仅 message，服务端过滤
    pub query: Option<String>,
}

impl ListenSpec {
    pub fn new(kind: ListenKind) -> Self {
        ListenSpec {
            kind,
            events: vec![ListenEvent::Message],
            open_dingtalk_id: None,
            user_id: None,
            user_query: None,
            chat_id: None,
            chat_query: None,
            query: None,
        }
    }

    /// 你的所有单聊。
    pub fn all_direct() -> Self {
        Self::new(ListenKind::AllDirect)
    }

    /// 你所在的所有群。
    pub fn all_group() -> Self {
        Self::new(ListenKind::AllGroup)
    }

    /// @我的消息。
    pub fn at_me() -> Self {
        Self::new(ListenKind::AtMe)
    }

    /// 某个人发来的消息，按姓名查找（必须只匹配到一个人）。
    pub fn sender_name(name: impl Into<String>) -> Self {
        Self { user_query: Some(name.into()), ..Self::new(ListenKind::Sender) }
    }

    /// 某个人发来的消息，按 openDingTalkId。
    pub fn sender_open_id(open_dingtalk_id: impl Into<String>) -> Self {
        Self { open_dingtalk_id: Some(open_dingtalk_id.into()), ..Self::new(ListenKind::Sender) }
    }

    /// 某个群，按群名查找（必须只匹配到一个群）。
    pub fn group_name(name: impl Into<String>) -> Self {
        Self { chat_query: Some(name.into()), ..Self::new(ListenKind::Group) }
    }

    /// 某个群，按 openConversationId。
    pub fn group_id(open_conversation_id: impl Into<String>) -> Self {
        Self { chat_id: Some(open_conversation_id.into()), ..Self::new(ListenKind::Group) }
    }
}

/// 当前登录用户。
#[derive(Debug, Clone, Serialize)]
pub struct UserInfo {
    pub user_id: Option<String>,
    pub name: Option<String>,
    pub corp_id: Option<String>,
    pub corp_name: Option<String>,
}

/// 监听状态变化。
#[derive(Debug, Clone)]
pub struct ListenerStatus {
    /// 监听 kind；长连接自身的状态用 `"stream"`。
    pub kind: String,
    /// subscribing | ready | info | error | exit
    pub state: &'static str,
    pub line: Option<String>,
    pub subscribe_ids: Vec<String>,
}

/// bot 发出的事件，用 [`Client::on`] 订阅。
#[derive(Debug, Clone)]
pub enum BotEvent {
    Ready {
        user: UserInfo,
        self_open_id: Option<String>,
    },
    Stop,
    Listener(ListenerStatus),
    /// 每条日志记录（in / out / skip / fail）。
    Log(Value),
    Error(String),
    /// 每个去重后的事件（含自己发出的）。
    Event(Arc<Message>),
    /// 自己发出的消息。
    SelfMessage(Arc<Message>),
    /// 进入处理链的文本消息。
    Message(Arc<Message>),
    Reaction(Arc<Message>),
    Read(Arc<Message>),
    Recall(Arc<Message>),
    Member(Arc<Message>),
    Other(Arc<Message>),
    /// [`DingTalkBot::consume`] 收到的事件（不进处理链，不会触发自动回复）。
    Consumed(ConsumedEvent),
}

/// `consume` 收到的一条事件。
#[derive(Debug, Clone)]
pub struct ConsumedEvent {
    /// 监听标签（[`crate::ConsumeSpec::label`]，默认 `consume`）
    pub label: String,
    /// EventKey，如 `user_todo_task_create`
    pub event_type: String,
    /// 扁平记录（`flatten=true`）或传输信封（`flatten=false`）
    pub record: Value,
}

/// 一次 API 调用的结果。
#[derive(Debug, Clone, Default, Serialize)]
pub struct ApiResult {
    pub ok: bool,
    /// 业务数据（MCP 工具返回的 JSON）。
    pub data: Option<Value>,
    pub error: Option<String>,
    /// 服务端错误码（如有）。
    pub error_code: Option<String>,
    /// dry_run 模式下未执行。
    pub dry_run: bool,
    /// 服务端返回 “Request is repeated”：同一幂等键已发过。
    pub already_sent: bool,
    /// 调用的工具（`product/tool`）。
    pub tool: Option<String>,
    /// 实际参数（写操作填写）。
    pub arguments: Option<Value>,
}

impl ApiResult {
    pub fn err(e: &DtError) -> ApiResult {
        ApiResult {
            ok: false,
            error: Some(e.message.clone()),
            error_code: e.code.clone(),
            ..Default::default()
        }
    }

    pub fn invalid(msg: &str) -> ApiResult {
        ApiResult {
            ok: false,
            error: Some(msg.to_string()),
            ..Default::default()
        }
    }
}

type Middleware = Arc<dyn Fn(Arc<Message>, Next) -> BoxFuture<anyhow::Result<()>> + Send + Sync>;
type Handler = Arc<dyn Fn(Arc<Message>) -> BoxFuture<anyhow::Result<()>> + Send + Sync>;

/// handler 和中间件的返回值：`()`、`anyhow::Result<()>`（可以在里面用 `?`），或者 [`ApiResult`]。
///
/// 返回 `Err` 时，框架写一条 `dir=fail` 日志并发出 [`BotEvent::Error`]，不会影响其他消息。
///
/// ```no_run
/// # async fn demo(bot: dingtalk_bot::DingTalkBot) {
/// bot.hear("报价", |msg| async move {
///     let r = msg.reply("报价单稍后发你").await;
///     anyhow::ensure!(r.ok, "回复失败：{:?}", r.error);
///     Ok(())
/// });
/// # }
/// ```
pub trait HandlerResult: Send + 'static {
    fn into_result(self) -> anyhow::Result<()>;
}

impl HandlerResult for () {
    fn into_result(self) -> anyhow::Result<()> {
        Ok(())
    }
}

impl HandlerResult for anyhow::Result<()> {
    fn into_result(self) -> anyhow::Result<()> {
        self
    }
}

/// handler 可以直接以 `msg.reply(..).await` 结尾：失败时按 handler 出错处理。
impl HandlerResult for ApiResult {
    fn into_result(self) -> anyhow::Result<()> {
        ApiResult::into_result(self).map(|_| ()).map_err(anyhow::Error::from)
    }
}
type Subscriber = Arc<dyn Fn(&BotEvent) + Send + Sync>;

/// 路由匹配方式。`&str` / `String` = 包含匹配，`Regex` = 正则，`Predicate` = 自定义。
pub enum Pattern {
    Contains(String),
    Regex(Regex),
    Predicate(Arc<dyn Fn(&Message) -> bool + Send + Sync>),
}

impl From<&str> for Pattern {
    fn from(s: &str) -> Self {
        Pattern::Contains(s.to_string())
    }
}

impl From<String> for Pattern {
    fn from(s: String) -> Self {
        Pattern::Contains(s)
    }
}

impl From<Regex> for Pattern {
    fn from(r: Regex) -> Self {
        Pattern::Regex(r)
    }
}

impl Pattern {
    pub fn predicate<F: Fn(&Message) -> bool + Send + Sync + 'static>(f: F) -> Self {
        Pattern::Predicate(Arc::new(f))
    }
}

struct Route {
    pattern: Pattern,
    handler: Handler,
}

/// 中间件里的“下一步”。调用 `next.run().await` 继续处理链；不调用即拦截。
pub struct Next {
    chain: Arc<Vec<Middleware>>,
    index: usize,
    msg: Arc<Message>,
    called: Arc<AtomicBool>,
}

impl Next {
    pub async fn run(self) {
        self.called.store(true, Ordering::SeqCst);
        run_chain(self.chain, self.index, self.msg).await;
    }
}

fn run_chain(chain: Arc<Vec<Middleware>>, i: usize, msg: Arc<Message>) -> BoxFuture<()> {
    Box::pin(async move {
        if i >= chain.len() {
            return;
        }
        let called = Arc::new(AtomicBool::new(false));
        let next = Next {
            chain: chain.clone(),
            index: i + 1,
            msg: msg.clone(),
            called: called.clone(),
        };
        if let Err(e) = (chain[i])(msg.clone(), next).await {
            msg.bot().handler_failed(&msg, &e);
        }
        if !called.load(Ordering::SeqCst) && i + 1 < chain.len() {
            if let Some(reason) = msg.skip_reason() {
                msg.bot().log_skip(&msg, &reason);
            }
        }
    })
}

struct ListenerEntry {
    id: u64,
    /// 状态事件和 `Message::kind` 用的标签：IM 监听是 kind 原值，consume 是 label
    label: String,
    spec: ListenSpec,
    /// `consume` 建的监听（任意 EventKey），否则是 IM 监听
    consume: Option<crate::event_ext::ConsumeSpec>,
    stopped: AtomicBool,
    subscribed: Mutex<Vec<String>>,
}

/// 监听句柄，可单独停止。
#[derive(Clone)]
pub struct ListenerHandle {
    entry: Arc<ListenerEntry>,
    bot: DingTalkBot,
}

impl ListenerHandle {
    /// 监听标签：IM 监听是 kind 原值（如 `all-direct`），consume 是它的 label。
    pub fn kind(&self) -> &str {
        &self.entry.label
    }

    /// 已创建的订阅 ID。
    pub fn subscribe_ids(&self) -> Vec<String> {
        self.entry.subscribed.lock_ok().clone()
    }

    /// 停止这个监听并取消它的订阅。
    pub async fn stop(&self) {
        let was_stopped = self.entry.stopped.swap(true, Ordering::SeqCst);
        if let Some(hub) = self.bot.hub() {
            hub.unsubscribe(self.entry.id).await;
        }
        self.entry.subscribed.lock_ok().clear();
        // 从监听表移除：长期运行时反复 listen / stop 不会让表无限增长，事件路由查找也不用扫已停止的项
        self.bot
            .inner
            .listeners
            .lock()
            .unwrap()
            .retain(|e| e.id != self.entry.id);
        if !was_stopped {
            self.bot.status(&self.entry.label, "exit", None, vec![]);
        }
    }
}

struct ClientInner {
    opts: BotOptions,
    caller: Arc<dyn ToolCaller>,
    dt: Option<DingTalk>,
    self_open_id: RwLock<Option<String>>,
    user: RwLock<Option<UserInfo>>,
    /// 本程序发出的正文指纹（sha1 → 时间），用来识别回流的自己的回复。
    echoes: Mutex<TtlMap>,
    subscribers: RwLock<Vec<Subscriber>>,
    /// 日志写入线程（首次写日志时启动）。
    log_writer: std::sync::OnceLock<LogWriter>,
    /// 个人事件控制面客户端（首次使用时构造，监听、事件目录 / 状态 / schema 共用）。
    event_client: tokio::sync::OnceCell<Arc<EventClient>>,
}

struct BotInner {
    middlewares: RwLock<Vec<Middleware>>,
    routes: RwLock<Vec<Arc<Route>>>,
    fallback: RwLock<Option<Handler>>,
    listeners: Mutex<Vec<Arc<ListenerEntry>>>,
    next_listener: AtomicU64,
    hub: Mutex<Option<Arc<EventHub>>>,
    hub_init: tokio::sync::Mutex<()>,
    connected: AtomicBool,
    stream_failures: AtomicU32,
    seen: Mutex<TtlMap>,
    stopping: AtomicBool,
    /// 持有单实例锁的文件句柄（关闭即释放）。
    lock_held: Mutex<Option<std::fs::File>>,
    /// 监听消息的并发上限（None = 不限）。
    dispatch_limit: Option<Arc<tokio::sync::Semaphore>>,
}

/// 按插入时间过期的键集合。过期只从队头弹出，单次操作均摊 O(1)，
/// 不必像 `HashMap::retain` 那样每次扫全表。
#[derive(Default)]
struct TtlMap {
    map: HashMap<String, Instant>,
    order: VecDeque<(Instant, String)>,
}

impl TtlMap {
    fn expire(&mut self, ttl: Duration) {
        while let Some((at, _)) = self.order.front() {
            if at.elapsed() < ttl {
                break;
            }
            let (at, k) = self.order.pop_front().unwrap();
            // 同一个键可能被重新插入过；只有时间对得上才是这条记录
            if self.map.get(&k) == Some(&at) {
                self.map.remove(&k);
            }
        }
    }

    fn insert(&mut self, k: String) {
        let now = Instant::now();
        self.map.insert(k.clone(), now);
        self.order.push_back((now, k));
    }

    fn contains(&self, k: &str, ttl: Duration) -> bool {
        self.map.get(k).is_some_and(|at| at.elapsed() < ttl)
    }
}

/// 后台日志写入：一个专用线程持有按日期打开的文件和 `BufWriter`，
/// `log()` 只做一次 channel 发送，不在调用方（通常是 tokio 工作线程）上做文件 IO。
struct LogWriter {
    tx: Mutex<std::sync::mpsc::Sender<LogLine>>,
}

enum LogLine {
    Write {
        file: PathBuf,
        line: String,
    },
    /// 写完之前排队的全部日志后回 ack。
    Flush(std::sync::mpsc::Sender<()>),
}

impl LogWriter {
    fn spawn() -> LogWriter {
        let (tx, rx) = std::sync::mpsc::channel::<LogLine>();
        let _ = std::thread::Builder::new()
            .name("dingtalk-bot-log".into())
            .spawn(move || {
                use std::io::Write;
                let mut cur: Option<(PathBuf, std::io::BufWriter<std::fs::File>)> = None;
                // 阻塞等第一条，再把已排队的一次写完、flush：突发时合并写，空闲时不留缓冲
                while let Ok(first) = rx.recv() {
                    let mut acks = Vec::new();
                    let mut next = Some(first);
                    while let Some(l) = next {
                        match l {
                            LogLine::Flush(ack) => acks.push(ack),
                            LogLine::Write { file, line } => {
                                if cur.as_ref().is_none_or(|(p, _)| *p != file) {
                                    if let Some((_, mut w)) = cur.take() {
                                        let _ = w.flush();
                                    }
                                    cur = std::fs::OpenOptions::new()
                                        .create(true)
                                        .append(true)
                                        .open(&file)
                                        .ok()
                                        .map(|f| (file, std::io::BufWriter::new(f)));
                                }
                                if let Some((_, w)) = cur.as_mut() {
                                    let _ = w.write_all(line.as_bytes());
                                }
                            }
                        }
                        next = rx.try_recv().ok();
                    }
                    if let Some((_, w)) = cur.as_mut() {
                        let _ = w.flush();
                    }
                    for a in acks {
                        let _ = a.send(());
                    }
                }
            });
        LogWriter { tx: Mutex::new(tx) }
    }

    fn send(&self, file: PathBuf, line: String) {
        let _ = self.tx.lock_ok().send(LogLine::Write { file, line });
    }

    /// 等已排队的日志落盘，最多等 `wait`。
    fn flush(&self, wait: Duration) {
        let (ack, done) = std::sync::mpsc::channel();
        if self.tx.lock_ok().send(LogLine::Flush(ack)).is_ok() {
            let _ = done.recv_timeout(wait);
        }
    }
}

impl Drop for ClientInner {
    fn drop(&mut self) {
        if let Some(w) = self.log_writer.get() {
            w.flush(Duration::from_secs(2));
        }
    }
}

impl Drop for BotInner {
    fn drop(&mut self) {
        release_lock(&self.lock_held);
    }
}

/* ------------------------------------------------------------------ */
/* DingTalkBot                                                         */
/* ------------------------------------------------------------------ */

/// 钉钉接口客户端：登录态、MCP 调用、dry-run、日志，以及全部收发和产品接口。
///
/// 只调接口、不需要收消息时用它；需要监听和自动回复时用 [`DingTalkBot`]，
/// 它包含一个 `Client`，`Client` 的方法都可以直接在 `DingTalkBot` 上调用。
/// 克隆开销很小（内部是 `Arc`），所有克隆共享同一份状态。
#[derive(Clone)]
pub struct Client {
    inner: Arc<ClientInner>,
}

/// 钉钉本人身份收发框架：[`Client`] 加上监听、中间件和路由。克隆开销很小（内部是 `Arc`）。
#[derive(Clone)]
pub struct DingTalkBot {
    client: Client,
    inner: Arc<BotInner>,
}

impl std::ops::Deref for DingTalkBot {
    type Target = Client;
    fn deref(&self) -> &Client {
        &self.client
    }
}

impl Client {
    /// 使用本机登录态（与 dws 共用）。
    pub fn new(opts: BotOptions) -> Self {
        let dt = DingTalk::new(opts.config_dir.clone(), opts.profile.clone(), opts.timeout);
        let caller: Arc<dyn ToolCaller> = Arc::new(dt.mcp().clone());
        Self::build(opts, caller, Some(dt))
    }

    /// 自定义工具调用（测试、代理等）。这种方式没有登录态，不能 `init`。
    pub fn with_caller(opts: BotOptions, caller: Arc<dyn ToolCaller>) -> Self {
        Self::build(opts, caller, None)
    }

    fn build(opts: BotOptions, caller: Arc<dyn ToolCaller>, dt: Option<DingTalk>) -> Self {
        Client {
            inner: Arc::new(ClientInner {
                caller,
                dt,
                self_open_id: RwLock::new(None),
                user: RwLock::new(None),
                echoes: Mutex::new(TtlMap::default()),
                subscribers: RwLock::new(Vec::new()),
                log_writer: std::sync::OnceLock::new(),
                event_client: tokio::sync::OnceCell::new(),
                opts,
            }),
        }
    }

    /// 校验登录态，获取当前用户并探测本人 openDingTalkId。
    ///
    /// 只调接口时可以不调用；需要 [`Client::user`] / [`Client::self_open_id`] 时调用一次。
    /// [`DingTalkBot::start`] 会自动调用。
    pub async fn init(&self) -> Result<UserInfo> {
        Ok(self.init_identity().await?.0)
    }

    pub(crate) async fn init_identity(&self) -> Result<(UserInfo, Option<String>)> {
        let Some(dt) = &self.inner.dt else {
            bail!("with_caller 构造的客户端没有登录态");
        };
        if let Some(dir) = &self.inner.opts.log_dir {
            std::fs::create_dir_all(dir)?;
        }
        let me = match dt.whoami().await {
            Ok(me) => me,
            Err(e) => bail!("未登录或登录已失效，先执行 dingtalk-bot login（{e}）"),
        };
        let nz = |s: &str| (!s.is_empty()).then(|| s.to_string());
        let user = UserInfo {
            user_id: nz(&me.user_id),
            name: nz(&me.user_name),
            corp_id: nz(&me.corp_id),
            corp_name: nz(&me.corp_name),
        };
        *self.inner.user.write_ok() = Some(user.clone());
        let self_id = match dt.self_open_dingtalk_id(&me).await {
            Ok(id) => Some(id),
            Err(e) => {
                self.emit_error(format!("探测本人 openDingTalkId 失败: {e}"));
                None
            }
        };
        self.set_self_open_id(self_id.clone());
        Ok((user, self_id))
    }

    pub fn options(&self) -> &BotOptions {
        &self.inner.opts
    }

    /// 底层钉钉客户端（`with_caller` 构造时为 None）。
    pub fn dingtalk(&self) -> Option<&DingTalk> {
        self.inner.dt.as_ref()
    }

    pub fn caller(&self) -> &dyn ToolCaller {
        self.inner.caller.as_ref()
    }

    pub fn self_open_id(&self) -> Option<String> {
        self.inner.self_open_id.read_ok().clone()
    }

    /// 手动设置本人 openDingTalkId（离线测试用；正常由 start() 探测）。
    pub fn set_self_open_id(&self, id: Option<String>) {
        *self.inner.self_open_id.write_ok() = id;
    }

    /// 手动设置当前登录用户（离线测试用；正常由 start() 获取）。
    pub fn set_user(&self, user: Option<UserInfo>) {
        *self.inner.user.write_ok() = user;
    }

    pub fn user(&self) -> Option<UserInfo> {
        self.inner.user.read_ok().clone()
    }

    /// 等已排队的日志写入文件（最多 2 秒）。`stop()` 会自动调用；进程直接退出前也可手动调用。
    pub fn flush_logs(&self) {
        if let Some(w) = self.inner.log_writer.get() {
            w.flush(Duration::from_secs(2));
        }
    }

    /* ---------------- 处理链注册 ---------------- */

    /// 订阅事件。没有任何订阅者时，Error 会打印到 stderr。
    pub fn on<F: Fn(&BotEvent) + Send + Sync + 'static>(&self, f: F) -> &Self {
        self.inner.subscribers.write_ok().push(Arc::new(f));
        self
    }

    pub fn emit(&self, ev: &BotEvent) {
        let subs: Vec<Subscriber> = self.inner.subscribers.read_ok().clone();
        if subs.is_empty() {
            if let BotEvent::Error(e) = ev {
                eprintln!("[bot:error] {e}");
            }
            return;
        }
        for s in subs {
            // 回调大多在 Hub 分发任务里同步执行；一个回调 panic 不能把整个分发循环带走。
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s(ev))).is_err() {
                eprintln!("[bot:error] on() 回调 panic，已忽略");
            }
        }
    }

    fn emit_error(&self, e: impl Into<String>) {
        self.emit(&BotEvent::Error(e.into()));
    }

    /// 个人事件控制面客户端：每个 bot 只构造一次（构造时可能还要请求一次 clientId），
    /// 监听和事件目录 / 状态 / 停止 / schema 共用。
    pub(crate) async fn event_client(&self) -> DtResult<Arc<EventClient>> {
        let dt = self
            .dingtalk()
            .ok_or_else(|| DtError::validation("with_caller 构造的 bot 没有登录态"))?;
        self.inner
            .event_client
            .get_or_try_init(|| async { EventClient::new(dt.session().clone()).await.map(Arc::new) })
            .await
            .cloned()
    }

    pub(crate) fn msg_opts(&self, opts: &SendParams) -> MsgOpts {
        let key = match &opts.key {
            Some(k) => hash_key("dtbot", k),
            None => format!("dtbot-{}", uuid::Uuid::new_v4()),
        };
        MsgOpts {
            ai_tag: opts.ai_tag.unwrap_or(self.inner.opts.ai_tag),
            uuid: Some(key),
            at_open_dingtalk_ids: opts.at_open_dingtalk_ids.clone(),
            at_all: opts.at_all,
            title: opts.title.clone(),
        }
    }

    async fn resolve(&self, to: &Target) -> DtResult<ResolvedTarget> {
        chat::resolve_target(self.caller(), to).await
    }

    /// 纯文本。`wait_delivery` 时等待服务端确认送达。
    pub async fn send_text(&self, to: &Target, text: &str, opts: SendOptions) -> ApiResult {
        let opts = SendParams::from(opts);
        let o = self.msg_opts(&opts);
        let target = self.resolve(to).await;
        let group = target.as_ref().ok().and_then(group_of);
        let args = match target {
            Ok(t) => chat::text_args(&t, text, &o),
            Err(e) => Err(e),
        };
        let r = self
            .write(
                WriteMeta::new("sendText").input(text).to(to.to_json()),
                "chat",
                "send_personal_message",
                args,
            )
            .await;
        self.after_send(r, opts.wait_delivery, group, o.uuid).await
    }

    /// Markdown。正文里的 `![说明](./本地图片.png)`（工作目录内的相对路径）会先上传再发送，
    /// 最多 9 张，超过 2 MiB 自动压缩。
    pub async fn send_markdown(&self, to: &Target, markdown: &str, opts: SendOptions) -> ApiResult {
        let opts = SendParams::from(opts);
        let mut o = self.msg_opts(&opts);
        let target = self.resolve(to).await;
        let group = target.as_ref().ok().and_then(group_of);
        let args = async {
            let t = target?;
            let imgs = crate::dingtalk::files::resolve_markdown_images(
                self.caller(),
                &self.inner.opts.cwd,
                markdown,
                self.inner.opts.dry_run,
            )
            .await?;
            if imgs.local_count > 0 && o.title.as_deref().is_none_or(|t| t.trim().is_empty()) {
                o.title = Some(crate::dingtalk::files::markdown_image_title(markdown));
            }
            let mut a = chat::markdown_args(&t, &imgs.body, &o)?;
            if imgs.local_count > 0 && self.inner.opts.dry_run {
                a["imageCount"] = json!(imgs.local_count);
                a["uniquePathCount"] = json!(imgs.unique_count);
            }
            Ok(a)
        }
        .await;
        let r = self
            .write(
                WriteMeta::new("sendMarkdown")
                    .input(markdown)
                    .to(to.to_json()),
                "chat",
                "send_personal_message",
                args,
            )
            .await;
        self.after_send(r, opts.wait_delivery, group, o.uuid).await
    }

    /// 本地图片（工作目录内的相对路径）：先经 `dingtalk-file/upload_media` 上传拿 mediaId 再发送。
    /// 支持 jpg/jpeg/png/gif/webp/bmp，超过 2 MiB 自动压缩，超过 10 MiB 拒绝。
    pub async fn send_image(&self, to: &Target, image_path: &str, opts: SendOptions) -> ApiResult {
        let opts = SendParams::from(opts);
        let o = self.msg_opts(&opts);
        let args = async {
            let t = self.resolve(to).await?;
            let abs = crate::dingtalk::files::safe_input_path(&self.inner.opts.cwd, image_path)?;
            let img = crate::dingtalk::files::prepare_image_async(abs).await?;
            if self.inner.opts.dry_run {
                let mut a = chat::image_args(&t, "<upload>", &o);
                a["image"] = json!({ "path": image_path, "imageType": img.image_type, "compressed": img.compressed });
                return Ok(a);
            }
            let media_id = crate::dingtalk::files::upload_chat_image(self.caller(), &img).await?;
            Ok(chat::image_args(&t, &media_id, &o))
        }
        .await;
        self.write(
            WriteMeta::new("sendImage")
                .input(image_path)
                .to(to.to_json()),
            "chat",
            "send_personal_message",
            args,
        )
        .await
    }

    /// 已有图片 mediaId（如 `dingtalk-file/upload_media` 返回的 mediaIdV2）。
    pub async fn send_image_by_id(
        &self,
        to: &Target,
        media_id: &str,
        opts: SendOptions,
    ) -> ApiResult {
        let opts = SendParams::from(opts);
        let o = self.msg_opts(&opts);
        let args = self
            .resolve(to)
            .await
            .map(|t| chat::image_args(&t, media_id, &o));
        self.write(
            WriteMeta::new("sendImageById").to(to.to_json()),
            "chat",
            "send_personal_message",
            args,
        )
        .await
    }

    /// 发名片。
    pub async fn send_contact_card(
        &self,
        to: &Target,
        contact_open_dingtalk_id: &str,
        opts: SendOptions,
    ) -> ApiResult {
        let opts = SendParams::from(opts);
        let o = self.msg_opts(&opts);
        let args = chat::resolve_target_open_id(self.caller(), to)
            .await
            .map(|t| chat::contact_card_args(&t, contact_open_dingtalk_id, &o));
        self.write(
            WriteMeta::new("sendContactCard").to(to.to_json()),
            "chat",
            "send_personal_message",
            args,
        )
        .await
    }

    /// 发群邀请。
    pub async fn send_group_invite(
        &self,
        to: &Target,
        share_chat_id: &str,
        opts: InviteOptions,
    ) -> ApiResult {
        let opts = SendParams::from(opts);
        let o = self.msg_opts(&opts);
        let args = chat::resolve_target_open_id(self.caller(), to)
            .await
            .map(|t| {
                chat::group_invite_args(
                    &t,
                    share_chat_id,
                    opts.expires_seconds.unwrap_or(0),
                    o.uuid.as_deref(),
                )
            });
        self.write(
            WriteMeta::new("sendGroupInvite").to(to.to_json()),
            "im",
            "share_group_invite_url",
            args,
        )
        .await
    }

    /// A2UI 互动卡片。`messages` 为 A2UI 消息数组（对象或 JSON 字符串）。
    pub async fn send_card(&self, to: &Target, messages: &Value, opts: CardOptions) -> ApiResult {
        let opts = SendParams::from(opts);
        let o = self.msg_opts(&opts);
        let args = match chat::resolve_target_open_id(self.caller(), to).await {
            Ok(t) => chat::a2ui_card_args(
                &t,
                messages,
                opts.card_summary.as_deref(),
                opts.support_forward,
                &o,
            ),
            Err(e) => Err(e),
        };
        self.write(
            WriteMeta::new("sendCard").to(to.to_json()),
            "im",
            "create_and_send_a2ui_card",
            args,
        )
        .await
    }

    /// 按姓名发单聊（dws `+dm`，markdown），重名会失败。
    pub async fn send_to_name(&self, name: &str, content: &str, opts: SendOptions) -> ApiResult {
        self.send_markdown(&Target::UserQuery(name.to_string()), content, opts)
            .await
    }

    /// 按群名或 cid 发群消息（dws `+send-to-group`，markdown），重名会失败。
    pub async fn send_to_group_name(
        &self,
        group: &str,
        content: &str,
        opts: SendOptions,
    ) -> ApiResult {
        self.send_markdown(&Target::ChatQuery(group.to_string()), content, opts)
            .await
    }

    /* ---------------- 发送：其他身份 ---------------- */

    /// 企业机器人发送（dws `--as bot`）。群发逐群调用，单聊批量调用。
    pub async fn send_as_bot(
        &self,
        robot_code: &str,
        to: &BotTarget,
        content: BotContent,
    ) -> ApiResult {
        let text = match &content {
            BotContent::Text(t) | BotContent::Markdown(t) => t.clone(),
            BotContent::ImageUrl(_) | BotContent::File(_) => {
                return self.send_bot_media(robot_code, to, content).await
            }
        };
        let title = chat::default_title(&text);
        let mut groups: Vec<String> = to.group.iter().cloned().collect();
        groups.extend(to.groups.iter().cloned());
        let meta = || {
            WriteMeta::new("sendAsBot").input(&text).to(json!({
                "groups": groups, "userIds": to.user_ids, "openDingTalkIds": to.open_dingtalk_ids
            }))
        };
        if groups.is_empty() && to.user_ids.is_empty() && to.open_dingtalk_ids.is_empty() {
            return self
                .write(
                    meta(),
                    "bot",
                    "send_robot_group_message",
                    Err(DtError::validation("没有发送目标")),
                )
                .await;
        }
        let mut results: Vec<ApiResult> = Vec::new();
        for g in &groups {
            let r = self
                .write(
                    meta(),
                    "bot",
                    "send_robot_group_message",
                    Ok(chat::bot_group_args(robot_code, g, &title, &text)),
                )
                .await;
            results.push(r);
        }
        if !to.user_ids.is_empty() || !to.open_dingtalk_ids.is_empty() {
            let args = chat::bot_users_args(
                robot_code,
                &to.user_ids,
                &to.open_dingtalk_ids,
                &title,
                &text,
            );
            results.push(
                self.write(meta(), "bot", "batch_send_robot_msg_to_users", Ok(args))
                    .await,
            );
        }
        if results.len() == 1 {
            return results.remove(0);
        }
        ApiResult {
            ok: results.iter().all(|r| r.ok),
            data: Some(json!({ "results": results })),
            dry_run: self.inner.opts.dry_run,
            ..Default::default()
        }
    }

    /// 自定义机器人 Webhook（dws `--as webhook`）。
    pub async fn send_webhook(
        &self,
        webhook_token: &str,
        content: WebhookContent,
        opts: WebhookOptions,
    ) -> ApiResult {
        let (title, text) = match content {
            WebhookContent::Text(t) => (chat::default_title(&t), t),
            WebhookContent::Markdown { title, markdown } => (
                title
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or_else(|| chat::default_title(&markdown)),
                markdown,
            ),
        };
        let args = chat::webhook_args(
            webhook_token,
            &title,
            &text,
            &opts.at_user_ids,
            &opts.at_mobiles,
            opts.at_all,
        );
        self.write(
            WriteMeta::new("sendWebhook").input(&text),
            "bot",
            "send_message_by_custom_robot",
            Ok(args),
        )
        .await
    }

    /* ---------------- 消息动作 ---------------- */

    /// 引用回复（自动从源消息取会话和发送人）。
    /// `in_thread` = 在话题内回复（`create_thread` 时先把源消息转成话题）；
    /// `open_dingtalk_id` = 单聊引用回复。
    pub async fn reply(&self, message_id: &str, text: &str, opts: ReplyOptions) -> ApiResult {
        let opts = SendParams::from(opts);
        if opts.in_thread || opts.create_thread {
            return self.reply_in_thread(message_id, text, opts).await;
        }
        if opts
            .open_dingtalk_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        {
            return self.reply_direct(message_id, text, opts).await;
        }
        let wait = opts.wait_delivery;
        let o = self.msg_opts(&opts);
        let mut group = None;
        let args = async {
            let m = chat::exact_message(self.caller(), opts.conversation_id.as_deref(), message_id)
                .await?;
            let sender = chat::sender_open_id_of(&m);
            if sender.is_empty() {
                return Err(DtError::validation(
                    "源消息缺少发送者 openDingTalkId，未回复",
                ));
            }
            let cid = chat::conversation_id_of(&m);
            group = Some(cid.clone());
            Ok(chat::reply_args(&cid, message_id, &sender, text, &o))
        }
        .await;
        let r = self
            .write(
                WriteMeta::new("reply")
                    .input(text)
                    .to(json!({ "messageId": message_id })),
                "chat",
                "send_personal_message",
                args,
            )
            .await;
        self.after_send(r, wait, group, o.uuid).await
    }

    /// 撤回（只能撤自己的）。不给会话 ID 时从源消息查。
    pub async fn recall(&self, message_id: &str, conversation_id: Option<&str>) -> ApiResult {
        let args = async {
            let cid = match conversation_id.filter(|c| !c.is_empty()) {
                Some(c) => c.to_string(),
                None => chat::conversation_id_of(
                    &chat::exact_message(self.caller(), None, message_id).await?,
                ),
            };
            Ok(json!({ "openConversationId": cid, "openMessageId": message_id }))
        }
        .await;
        self.write(WriteMeta::new("recall"), "im", "recall_message", args)
            .await
    }

    /// 逐条转发。
    pub async fn forward(
        &self,
        message_id: &str,
        src_conversation_id: &str,
        dest_conversation_id: &str,
    ) -> ApiResult {
        let uuid = hash_key("fwd", &format!("{message_id}>{dest_conversation_id}"));
        let args = json!({
            "srcOpenCid": src_conversation_id,
            "srcOpenMessageId": message_id,
            "destOpenCid": dest_conversation_id,
            "uuid": uuid,
        });
        self.write(WriteMeta::new("forward"), "im", "forward_message", Ok(args))
            .await
    }

    pub async fn add_reaction(
        &self,
        conversation_id: &str,
        message_id: &str,
        emoji: &str,
    ) -> ApiResult {
        let args = json!({ "openConversationId": conversation_id, "openMsgId": message_id, "emojiName": emoji });
        self.write(
            WriteMeta::new("addReaction"),
            "im",
            "add_emoji_reaction",
            Ok(args),
        )
        .await
    }

    pub async fn remove_reaction(
        &self,
        conversation_id: &str,
        message_id: &str,
        emoji: &str,
    ) -> ApiResult {
        let args = json!({ "openConversationId": conversation_id, "openMsgId": message_id, "emojiName": emoji });
        self.write(
            WriteMeta::new("removeReaction"),
            "im",
            "remove_emoji_reaction",
            Ok(args),
        )
        .await
    }

    /// 把这条及更早的消息标为已读。
    pub async fn mark_read(&self, conversation_id: &str, message_id: &str) -> ApiResult {
        let args = json!({ "openConversationId": conversation_id, "openMessageId": message_id });
        self.write(
            WriteMeta::new("markRead"),
            "im",
            "mark_message_read",
            Ok(args),
        )
        .await
    }

    /* ---------------- 底层 ---------------- */

    /// 任意只读 MCP 工具调用（不受 dry_run 控制，不写日志）。
    pub async fn read(&self, product: &str, tool: &str, args: Value) -> ApiResult {
        match self.inner.caller.call(product, tool, args).await {
            Ok(v) => ApiResult {
                ok: true,
                data: Some(v),
                tool: Some(format!("{product}/{tool}")),
                ..Default::default()
            },
            Err(e) => ApiResult {
                tool: Some(format!("{product}/{tool}")),
                ..ApiResult::err(&e)
            },
        }
    }

    /// 任意写操作 MCP 工具调用：受 dry_run 控制，结果写日志。
    pub async fn call_tool_write(
        &self,
        label: &str,
        product: &str,
        tool: &str,
        args: Value,
    ) -> ApiResult {
        self.write(WriteMeta::new(label), product, tool, Ok(args))
            .await
    }

    /// 执行写操作：dry_run 时不执行，结果写日志。
    pub async fn write(
        &self,
        meta: WriteMeta,
        product: &str,
        tool: &str,
        args: DtResult<Value>,
    ) -> ApiResult {
        let tool_name = format!("{product}/{tool}");
        let args = match args {
            Ok(a) => a,
            Err(e) => {
                let r = ApiResult {
                    tool: Some(tool_name),
                    ..ApiResult::err(&e)
                };
                self.log(
                    json!({ "dir": "fail", "action": meta.label, "to": meta.to, "reply": meta.input,
                    "error": truncate(&r.error.clone().unwrap_or_default(), 400) }),
                );
                self.emit_error(format!(
                    "{} 失败: {}",
                    meta.label,
                    r.error.clone().unwrap_or_default()
                ));
                return r;
            }
        };
        if self.inner.opts.dry_run {
            self.log(
                json!({ "dir": "out", "dryRun": true, "action": meta.label, "to": meta.to,
                "reply": meta.input, "tool": tool_name }),
            );
            return ApiResult {
                ok: true,
                dry_run: true,
                tool: Some(tool_name),
                arguments: Some(args),
                ..Default::default()
            };
        }
        let mut r = match self.inner.caller.call(product, tool, args.clone()).await {
            Ok(v) => ApiResult {
                ok: true,
                data: Some(v),
                ..Default::default()
            },
            Err(e) => ApiResult::err(&e),
        };
        r.tool = Some(tool_name);
        r.arguments = Some(args);
        let raw = format!(
            "{} {}",
            r.error.clone().unwrap_or_default(),
            r.error_code.clone().unwrap_or_default()
        );
        if !r.ok && raw.to_lowercase().contains("request is repeated") {
            // 同一幂等键服务端已接收过 = 已经发出，不再重发
            r.ok = true;
            r.already_sent = true;
        }
        if r.ok {
            if let Some(t) = &meta.input {
                self.mark_echo(t);
            }
        }
        let mut rec = json!({ "dir": if r.ok { "out" } else { "fail" }, "action": meta.label, "to": meta.to, "reply": meta.input });
        if r.already_sent {
            rec["alreadySent"] = Value::Bool(true);
        }
        if !r.ok {
            rec["error"] = Value::String(truncate(&r.error.clone().unwrap_or_default(), 400));
        }
        self.log(rec);
        if !r.ok {
            self.emit_error(format!(
                "{} 失败: {}",
                meta.label,
                r.error.clone().unwrap_or_default()
            ));
        }
        r
    }

    /* ---------------- 回流识别 ---------------- */

    /// 本程序发出内容的指纹保留时长。
    pub const ECHO_TTL: Duration = Duration::from_secs(120);

    /// 记下一段本程序发出的正文（`write` 成功后自动调用）。
    pub fn mark_echo(&self, text: &str) {
        let t = text.trim();
        if t.is_empty() {
            return;
        }
        let mut m = self.inner.echoes.lock_ok();
        m.expire(Self::ECHO_TTL);
        m.insert(crate::util::sha1_hex(t));
    }

    /// 这段正文是否是本程序最近（2 分钟内）发出的。
    pub fn is_echo(&self, text: &str) -> bool {
        let t = text.trim();
        !t.is_empty()
            && self
                .inner
                .echoes
                .lock()
                .unwrap()
                .contains(&crate::util::sha1_hex(t), Self::ECHO_TTL)
    }

    /* ---------------- 日志 / 锁 ---------------- */

    /// 写一条日志：补 ts、按配置脱敏、触发 [`BotEvent::Log`]、追加到 jsonl。值为 null 的字段会被省略。
    pub fn log(&self, record: Value) {
        let mut rec = Map::new();
        rec.insert("ts".into(), Value::String(now_iso()));
        if let Value::Object(m) = record {
            for (k, v) in m {
                if !v.is_null() {
                    rec.insert(k, v);
                }
            }
        }
        if !self.inner.opts.log_content {
            for k in ["text", "reply"] {
                if let Some(Value::String(s)) = rec.get(k) {
                    let n = s.chars().count();
                    rec.insert(k.into(), Value::String(format!("[redacted:{n}]")));
                }
            }
        }
        let rec = Value::Object(rec);
        self.emit(&BotEvent::Log(rec.clone()));
        let Some(dir) = &self.inner.opts.log_dir else {
            return;
        };
        let date: String = rec["ts"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(10)
            .collect();
        let file = dir.join(format!("{date}.jsonl"));
        self.inner
            .log_writer
            .get_or_init(LogWriter::spawn)
            .send(file, format!("{rec}\n"));
    }

    /// 记一条 `dir=skip` 日志。
    pub fn log_skip(&self, msg: &Message, reason: &str) {
        self.log(merge(
            json!({ "dir": "skip", "reason": reason }),
            msg.to_json(),
        ));
    }
}

impl DingTalkBot {
    /// 使用本机登录态（与 dws 共用）。
    pub fn new(opts: BotOptions) -> Self {
        Self::from_client(Client::new(opts))
    }

    /// 自定义工具调用（测试、代理等）。这种方式没有登录态，不能 `start` / `listen`。
    pub fn with_caller(opts: BotOptions, caller: Arc<dyn ToolCaller>) -> Self {
        Self::from_client(Client::with_caller(opts, caller))
    }

    /// 在已有的 [`Client`] 上加监听和路由。两者共用登录态、日志和事件订阅者。
    pub fn from_client(client: Client) -> Self {
        let n = client.options().max_concurrency;
        DingTalkBot {
            inner: Arc::new(BotInner {
                middlewares: RwLock::new(Vec::new()),
                routes: RwLock::new(Vec::new()),
                fallback: RwLock::new(None),
                listeners: Mutex::new(Vec::new()),
                next_listener: AtomicU64::new(1),
                hub: Mutex::new(None),
                hub_init: tokio::sync::Mutex::new(()),
                connected: AtomicBool::new(false),
                stream_failures: AtomicU32::new(0),
                seen: Mutex::new(TtlMap::default()),
                stopping: AtomicBool::new(false),
                lock_held: Mutex::new(None),
                dispatch_limit: (n > 0).then(|| Arc::new(tokio::sync::Semaphore::new(n))),
            }),
            client,
        }
    }

    /// 底层的接口客户端。也可以直接在 `DingTalkBot` 上调用 [`Client`] 的方法。
    pub fn client(&self) -> &Client {
        &self.client
    }

    fn hub(&self) -> Option<Arc<EventHub>> {
        self.inner.hub.lock_ok().clone()
    }

    /* ---------------- 生命周期 ---------------- */

    /// 校验登录、探测本人 openDingTalkId。监听前必须调用。
    pub async fn start(&self) -> Result<()> {
        let o = self.options();
        if self.dingtalk().is_none() {
            bail!("with_caller 构造的 bot 没有登录态，不能 start");
        }
        if let Some(f) = &o.lock_file {
            if !self.acquire_lock() {
                bail!("已有实例在运行（{}）", f.display());
            }
        }
        let (user, self_id) = self.client.init_identity().await?;
        if self_id.is_none() && !o.handle_self {
            bail!("无法探测本人 openDingTalkId，无法过滤自己发出的消息，拒绝启动");
        }
        self.emit(&BotEvent::Ready {
            user,
            self_open_id: self_id,
        });
        Ok(())
    }

    /// 停止全部监听、取消订阅并释放锁。
    pub async fn stop(&self) {
        self.inner.stopping.store(true, Ordering::SeqCst);
        let entries: Vec<_> = self.inner.listeners.lock_ok().clone();
        for e in &entries {
            e.stopped.store(true, Ordering::SeqCst);
        }
        if let Some(hub) = self.hub() {
            hub.shutdown().await;
        }
        for e in &entries {
            e.subscribed.lock_ok().clear();
            self.status(&e.label, "exit", None, vec![]);
        }
        release_lock(&self.inner.lock_held);
        self.emit(&BotEvent::Stop);
        self.flush_logs();
    }

    /// 中间件：`|msg, next| async move { ...; next.run().await; }`。不调 `next.run()` 即拦截。
    pub fn middleware<F, Fut>(&self, f: F) -> &Self
    where
        F: Fn(Arc<Message>, Next) -> Fut + Send + Sync + 'static,
        Fut: Future + Send + 'static,
        Fut::Output: HandlerResult,
    {
        let f = Arc::new(f);
        let mw: Middleware = Arc::new(move |m, n| {
            let fut = f(m, n);
            Box::pin(async move { fut.await.into_result() })
        });
        self.inner.middlewares.write_ok().push(mw);
        self
    }

    /// 文本路由，按注册顺序匹配，第一条命中即停。
    pub fn hear<P, F, Fut>(&self, pattern: P, handler: F) -> &Self
    where
        P: Into<Pattern>,
        F: Fn(Arc<Message>) -> Fut + Send + Sync + 'static,
        Fut: Future + Send + 'static,
        Fut::Output: HandlerResult,
    {
        let handler: Handler = Arc::new(move |m| {
            let fut = handler(m);
            Box::pin(async move { fut.await.into_result() })
        });
        self.inner.routes.write_ok().push(Arc::new(Route {
            pattern: pattern.into(),
            handler,
        }));
        self
    }

    /// 没有 hear 命中时执行。
    pub fn fallback<F, Fut>(&self, handler: F) -> &Self
    where
        F: Fn(Arc<Message>) -> Fut + Send + Sync + 'static,
        Fut: Future + Send + 'static,
        Fut::Output: HandlerResult,
    {
        let handler: Handler = Arc::new(move |m| {
            let fut = handler(m);
            Box::pin(async move { fut.await.into_result() })
        });
        *self.inner.fallback.write_ok() = Some(handler);
        self
    }

    fn status(&self, kind: &str, state: &'static str, line: Option<String>, ids: Vec<String>) {
        self.emit(&BotEvent::Listener(ListenerStatus {
            kind: kind.to_string(),
            state,
            line,
            subscribe_ids: ids,
        }));
    }

    /* ---------------- 监听 ---------------- */

    /// 开始一个监听（需在 tokio 运行时内调用）。可多次调用监听不同目标；所有监听共用一条长连接。
    pub fn listen(&self, spec: ListenSpec) -> ListenerHandle {
        let label = spec.kind.as_str().to_string();
        self.start_listener(label, spec, None)
    }

    /// 按 EventKey 订阅任意个人事件（dws `event consume`）：审批、待办、日程、会议、宜搭、AI 表格、
    /// 文档、好友、听记、群成员变化、互动卡片回调、应用事件等。事件以 [`BotEvent::Consumed`] 发出，
    /// **不进处理链**，用 [`Client::on`] 接收。与 `listen` 共用一条长连接，返回的句柄可单独停止。
    pub fn consume(&self, spec: crate::event_ext::ConsumeSpec) -> ListenerHandle {
        let kind = spec
            .label
            .clone()
            .filter(|l| !l.trim().is_empty())
            .unwrap_or_else(|| "consume".into());
        self.start_listener(kind, ListenSpec::all_direct(), Some(spec))
    }

    fn start_listener(
        &self,
        label: String,
        spec: ListenSpec,
        consume: Option<crate::event_ext::ConsumeSpec>,
    ) -> ListenerHandle {
        let entry = Arc::new(ListenerEntry {
            id: self.inner.next_listener.fetch_add(1, Ordering::SeqCst),
            label,
            spec,
            consume,
            stopped: AtomicBool::new(false),
            subscribed: Mutex::new(Vec::new()),
        });
        self.inner.listeners.lock_ok().push(entry.clone());
        let bot = self.clone();
        let e = entry.clone();
        tokio::spawn(async move { bot.listener_task(e).await });
        ListenerHandle {
            entry,
            bot: self.clone(),
        }
    }

    fn should_stop(&self, entry: &ListenerEntry) -> bool {
        self.inner.stopping.load(Ordering::SeqCst) || entry.stopped.load(Ordering::SeqCst)
    }

    /// 首次监听时建立 EventHub（一条长连接）。
    async fn ensure_hub(&self) -> DtResult<Arc<EventHub>> {
        let _g = self.inner.hub_init.lock().await;
        if self.inner.stopping.load(Ordering::SeqCst) {
            return Err(DtError::validation("bot 已停止"));
        }
        if let Some(h) = self.hub() {
            if !h.is_stopped() {
                return Ok(h);
            }
            // 连续失败后已 shutdown 的 Hub 不能复用，否则订阅建好了却没有长连接收事件
            *self.inner.hub.lock_ok() = None;
        }
        if self.client.inner.dt.is_none() {
            return Err(DtError::validation("with_caller 构造的 bot 不能监听"));
        }
        let client = self.event_client().await?;
        let (hub, mut rx) = EventHub::new(client, self.client.inner.opts.subscription_state_file.clone());
        hub.cleanup_leftovers().await;
        hub.start();
        *self.inner.hub.lock_ok() = Some(hub.clone());
        let bot = self.clone();
        let hub2 = hub.clone();
        let mut stop = hub.stop_signal();
        // 任务持有 hub2，而 hub 持有本 rx 的 Sender：必须在 shutdown 后主动退出，否则互相引用永不释放
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    ev = rx.recv() => match ev {
                        Some(ev) => bot.on_hub_event(&hub2, ev).await,
                        None => break,
                    },
                    // 值只会从 false 变 true；Sender 被丢弃时 changed() 也会返回
                    _ = stop.changed() => break,
                }
            }
        });
        Ok(hub)
    }

    async fn on_hub_event(&self, hub: &Arc<EventHub>, ev: HubEvent) {
        match ev {
            HubEvent::Record {
                kind,
                record,
                listener,
            } => {
                let entry = self
                    .inner
                    .listeners
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|e| e.id == listener && !e.stopped.load(Ordering::SeqCst))
                    .cloned();
                let Some(entry) = entry else { return };
                if self.inner.stopping.load(Ordering::SeqCst) {
                    return;
                }
                if entry.consume.is_some() {
                    let event_type = record
                        .get("type")
                        .and_then(Value::as_str)
                        .filter(|t| *t != "EVENT")
                        .or_else(|| record.get("event_type").and_then(Value::as_str))
                        .unwrap_or_default()
                        .to_string();
                    // consume 事件不写 in 日志：记录里可能有敏感凭证（会议 sdk_token 等）
                    self.emit(&BotEvent::Consumed(ConsumedEvent {
                        label: kind,
                        event_type,
                        record,
                    }));
                } else {
                    let bot = self.clone();
                    let limit = self.inner.dispatch_limit.clone();
                    tokio::spawn(async move {
                        // 在任务里等许可，不阻塞 Hub 事件循环（状态事件照常处理）；
                        // Semaphore 公平排队，按到达顺序开始处理。限流只加在监听入口，
                        // handler 里再调 dispatch 不会因为等许可而死锁。
                        let _permit = match limit {
                            Some(s) => match s.acquire_owned().await {
                                Ok(p) => Some(p),
                                Err(_) => return,
                            },
                            None => None,
                        };
                        bot.dispatch(record, &kind).await
                    });
                }
            }
            HubEvent::Warn(w) => self.status("stream", "info", Some(w), vec![]),
            HubEvent::State(StreamState::Connected) => {
                self.inner.connected.store(true, Ordering::SeqCst);
                self.inner.stream_failures.store(0, Ordering::SeqCst);
                self.status("stream", "ready", Some("长连接已建立".into()), vec![]);
                let entries: Vec<_> = self.inner.listeners.lock_ok().clone();
                for e in entries {
                    let ids = e.subscribed.lock_ok().clone();
                    if !ids.is_empty() && !e.stopped.load(Ordering::SeqCst) {
                        self.status(&e.label, "ready", None, ids);
                    }
                }
            }
            HubEvent::State(StreamState::Reconnecting { reason, delay }) => {
                self.inner.connected.store(false, Ordering::SeqCst);
                self.status(
                    "stream",
                    "info",
                    Some(format!("{reason}，{:.1} 秒后重连", delay.as_secs_f64())),
                    vec![],
                );
            }
            HubEvent::State(StreamState::Fatal(reason)) => {
                self.inner.connected.store(false, Ordering::SeqCst);
                let n = self.inner.stream_failures.fetch_add(1, Ordering::SeqCst) + 1;
                self.emit_error(format!("[stream] {reason}"));
                if n > self.client.inner.opts.max_restarts && !self.inner.stopping.load(Ordering::SeqCst) {
                    self.emit_error(format!(
                        "[stream] 连续失败 {n} 次，停止监听；用 dingtalk-bot status 检查登录态"
                    ));
                    hub.shutdown().await;
                    {
                        let mut cur = self.inner.hub.lock_ok();
                        if cur.as_ref().is_some_and(|h| Arc::ptr_eq(h, hub)) {
                            *cur = None;
                        }
                    }
                    // 这些监听的订阅已随 Hub 一起取消；标记停止，避免看起来仍在监听
                    let entries: Vec<_> = self.inner.listeners.lock_ok().clone();
                    for e in &entries {
                        if !e.stopped.swap(true, Ordering::SeqCst) {
                            e.subscribed.lock_ok().clear();
                            self.status(&e.label, "exit", None, vec![]);
                        }
                    }
                    self.status("stream", "exit", Some(reason), vec![]);
                }
            }
        }
    }

    async fn listener_task(&self, entry: Arc<ListenerEntry>) {
        let kind = entry.label.clone();
        let mut attempt: u32 = 0;
        loop {
            if self.should_stop(&entry) {
                return;
            }
            self.status(&kind, "subscribing", None, vec![]);
            let r = async {
                let hub = self.ensure_hub().await?;
                let plan = match &entry.consume {
                    Some(c) => self.consume_plan(&entry.label, c).await?,
                    None => self.plan_for(&entry.spec).await?,
                };
                let ids = hub.subscribe(entry.id, &plan).await?;
                Ok::<_, DtError>((hub, ids))
            }
            .await;
            match r {
                Ok((hub, ids)) => {
                    if self.should_stop(&entry) {
                        hub.unsubscribe(entry.id).await;
                        return;
                    }
                    *entry.subscribed.lock_ok() = ids.clone();
                    let line = Some(format!("已订阅 {}", ids.join(",")));
                    if self.inner.connected.load(Ordering::SeqCst) {
                        self.status(&kind, "ready", line, ids);
                    } else {
                        self.status(&kind, "info", line, ids);
                    }
                    return;
                }
                Err(e) => {
                    attempt += 1;
                    self.emit_error(format!("[{kind}] 建立监听失败: {e}"));
                    let fatal = matches!(
                        e.kind,
                        crate::dingtalk::ErrorKind::Validation
                            | crate::dingtalk::ErrorKind::Resolution
                    );
                    if fatal || attempt > self.client.inner.opts.max_restarts {
                        self.status(&kind, "exit", Some(e.to_string()), vec![]);
                        return;
                    }
                    tokio::time::sleep(crate::util::jitter(Duration::from_secs(
                        u64::from(attempt * 3).min(30),
                    )))
                    .await;
                }
            }
        }
    }

    async fn plan_for(&self, spec: &ListenSpec) -> DtResult<event::ListenPlan> {
        let caller = self.caller();
        let mut target = ListenTarget {
            user_id: spec.user_id.clone(),
            open_dingtalk_id: spec.open_dingtalk_id.clone(),
            chat_id: spec.chat_id.clone(),
        };
        if let Some(q) = spec.user_query.as_deref().filter(|q| !q.trim().is_empty()) {
            if target.user_id.is_some() || target.open_dingtalk_id.is_some() {
                return Err(DtError::validation(
                    "user_query 不能和 user_id / open_dingtalk_id 同时指定",
                ));
            }
            let u = resolver::resolve_user(caller, q, Need::Any).await?;
            if u.user_id.is_empty() {
                target.open_dingtalk_id = Some(u.open_dingtalk_id);
            } else {
                target.user_id = Some(u.user_id);
            }
        }
        if let Some(q) = spec.chat_query.as_deref().filter(|q| !q.trim().is_empty()) {
            if target.chat_id.is_some() {
                return Err(DtError::validation("chat_query 不能和 chat_id 同时指定"));
            }
            target.chat_id = Some(
                resolver::resolve_chat(caller, q)
                    .await?
                    .open_conversation_id,
            );
        }
        let events: Vec<String> = spec.events.iter().map(|e| e.as_str().to_string()).collect();
        event::compile_plan(spec.kind.as_str(), &events, &target, spec.query.as_deref())
    }

    /// 把一条扁平事件送进处理链。监听内部调用；也可用于测试或接入其他来源。
    pub async fn dispatch(&self, raw: Value, kind: &str) {
        let msg = Arc::new(Message::new(self, raw, kind));
        let bot = self.clone();
        // 在独立任务里跑，handler panic 不会带崩监听
        let r = tokio::spawn(async move { bot.handle(msg).await }).await;
        if let Err(e) = r {
            self.emit_error(format!("处理消息时出错: {e}"));
        }
    }

    async fn handle(&self, msg: Arc<Message>) {
        {
            let mut seen = self.inner.seen.lock_ok();
            let ttl = Duration::from_secs(600);
            seen.expire(ttl);
            if seen.contains(&msg.event_id, ttl) {
                drop(seen);
                return self.log_skip(&msg, "duplicate");
            }
            seen.insert(msg.event_id.clone());
        }

        self.emit(&BotEvent::Event(msg.clone()));
        if msg.is_self {
            self.emit(&BotEvent::SelfMessage(msg.clone()));
            if !self.client.inner.opts.handle_self {
                return self.log_skip(&msg, "self-message");
            }
            // 本程序刚发出去的回复会作为“自己的消息”回流，跳过，避免自己回自己形成循环
            if self.is_echo(&msg.text) {
                return self.log_skip(&msg, "self-echo");
            }
        }
        let typed = match msg.msg_type {
            MessageType::Message => None,
            MessageType::Reaction => Some(BotEvent::Reaction(msg.clone())),
            MessageType::Read => Some(BotEvent::Read(msg.clone())),
            MessageType::Recall => Some(BotEvent::Recall(msg.clone())),
            MessageType::Member => Some(BotEvent::Member(msg.clone())),
            MessageType::Other => Some(BotEvent::Other(msg.clone())),
        };
        if let Some(ev) = typed {
            return self.emit(&ev);
        }
        if msg.text.is_empty() {
            return;
        }

        self.log(merge(json!({ "dir": "in" }), msg.to_json()));
        self.emit(&BotEvent::Message(msg.clone()));

        let mut chain: Vec<Middleware> = self.inner.middlewares.read_ok().clone();
        let bot = self.clone();
        chain.push(Arc::new(move |m, _next| {
            let bot = bot.clone();
            Box::pin(async move { bot.route(m).await })
        }));
        run_chain(Arc::new(chain), 0, msg).await;
    }

    async fn route(&self, msg: Arc<Message>) -> anyhow::Result<()> {
        let routes: Vec<Arc<Route>> = self.inner.routes.read_ok().clone();
        for r in routes {
            let hit = match &r.pattern {
                Pattern::Predicate(f) => f(&msg),
                Pattern::Contains(s) => msg.text.contains(s.as_str()),
                Pattern::Regex(re) => match re.captures(&msg.text) {
                    Some(c) => {
                        msg.set_captures(Some(
                            c.iter()
                                .map(|m| m.map(|m| m.as_str().to_string()))
                                .collect(),
                        ));
                        true
                    }
                    None => false,
                },
            };
            if hit {
                return (r.handler)(msg).await;
            }
        }
        let fb = self.inner.fallback.read_ok().clone();
        match fb {
            Some(h) => h(msg).await,
            None => Ok(()),
        }
    }

    /// handler / 中间件返回了 `Err`：写 `dir=fail` 日志并发出 `Error` 事件。
    fn handler_failed(&self, msg: &Message, e: &anyhow::Error) {
        let err = format!("{e:#}");
        self.log(json!({
            "dir": "fail",
            "action": "handle",
            "kind": msg.kind,
            "conversationId": msg.conversation_id,
            "messageId": msg.message_id,
            "sender": msg.sender,
            "error": err,
        }));
        self.emit_error(format!("处理消息 {} 时出错：{err}", msg.message_id.as_deref().unwrap_or("-")));
    }

    /* ---------------- 发送：以本人身份 ---------------- */

    fn acquire_lock(&self) -> bool {
        let Some(f) = &self.client.inner.opts.lock_file else {
            return true;
        };
        let mut held = self.inner.lock_held.lock_ok();
        if held.is_some() {
            return true; // 本实例已持有（重复 start）
        }
        match acquire_lock_file(f, std::process::id()) {
            Some(file) => {
                *held = Some(file);
                true
            }
            None => false,
        }
    }
}

/// 单实例锁：对锁文件加操作系统级排他锁（Windows `LockFileEx` / Unix `flock`），持有期间保持文件打开。
/// 进程退出时系统自动释放，不需要判断"旧锁是否失效"，也就没有删旧锁、再创建之间的竞争。
/// 文件内容写本进程 PID；拿到锁后若发现里面的 PID 仍存活且不是自己，说明是只认 PID 文件的旧版本实例在运行，同样视为占用。
fn acquire_lock_file(f: &std::path::Path, me: u32) -> Option<std::fs::File> {
    use std::io::{Read, Seek, Write};
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(f)
        .ok()?;
    file.try_lock().ok()?;
    let mut old = String::new();
    let _ = file.read_to_string(&mut old);
    if let Ok(pid) = old.trim().parse::<u32>() {
        if pid != me && pid_alive(pid) {
            return None;
        }
    }
    file.set_len(0).ok()?;
    file.rewind().ok()?;
    file.write_all(me.to_string().as_bytes()).ok()?;
    let _ = file.flush();
    Some(file)
}

/// 释放单实例锁：关闭文件即解锁。锁文件本身保留，删除它会让别的进程锁到不同的文件上。
fn release_lock(held: &Mutex<Option<std::fs::File>>) {
    held.lock_ok().take();
}
/// write() 的附加信息（日志用）。
#[derive(Debug, Clone, Default)]
pub struct WriteMeta {
    pub label: String,
    /// 正文。
    pub input: Option<String>,
    pub to: Option<Value>,
}

impl WriteMeta {
    pub fn new(label: &str) -> Self {
        WriteMeta {
            label: label.to_string(),
            ..Default::default()
        }
    }

    pub fn input(mut self, input: &str) -> Self {
        self.input = Some(input.to_string());
        self
    }

    pub fn to(mut self, to: Value) -> Self {
        self.to = Some(to);
        self
    }
}

fn truncate(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// 把 b 的字段合并到 a（a 中已有的键保持在前）。
pub(crate) fn merge(mut a: Value, b: Value) -> Value {
    if let (Value::Object(am), Value::Object(bm)) = (&mut a, b) {
        for (k, v) in bm {
            am.insert(k, v);
        }
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ttl_map_expires_from_front_and_keeps_reinserted_keys() {
        let mut m = TtlMap::default();
        m.insert("a".into());
        std::thread::sleep(Duration::from_millis(30));
        m.insert("b".into());
        m.insert("a".into()); // 重新插入：旧的队头记录过期时不能把它删掉
        let ttl = Duration::from_millis(20);
        m.expire(ttl);
        assert!(m.contains("a", ttl));
        assert!(m.contains("b", ttl));
        assert_eq!(m.order.len(), 2);
        std::thread::sleep(Duration::from_millis(30));
        m.expire(ttl);
        assert!(m.map.is_empty() && m.order.is_empty());
    }

    #[test]
    fn lock_file_is_exclusive_and_ignores_stale_content() {
        let f = std::env::temp_dir().join(format!("dtbot-lock-{}", uuid::Uuid::new_v4().simple()));
        let me = std::process::id();
        let held = acquire_lock_file(&f, me).expect("首次获取");
        // 持有期间任何人（包括本进程的另一个句柄）都拿不到：操作系统级排他锁
        assert!(acquire_lock_file(&f, me).is_none());
        drop(held);
        // 关闭即释放；残留文件里是失效 PID 或乱码都不影响获取
        std::fs::write(&f, "4294967290").unwrap();
        let held = acquire_lock_file(&f, me).expect("失效 PID");
        drop(held);
        assert_eq!(std::fs::read_to_string(&f).unwrap(), me.to_string());
        std::fs::write(&f, "garbage").unwrap();
        drop(acquire_lock_file(&f, me).expect("乱码内容"));
        // 文件里是另一个仍存活的进程（这里用本进程 PID 冒充）：视为旧版本实例占用
        assert!(acquire_lock_file(&f, me.wrapping_add(1)).is_none());
        let _ = std::fs::remove_file(&f);
    }
}
