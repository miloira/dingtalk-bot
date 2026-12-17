# 收消息

## 监听 ListenSpec

```rust
use dingtalk_bot::{ListenEvent, ListenSpec};

bot.listen(ListenSpec::all_direct());                // 所有单聊

let mut spec = ListenSpec::group_name("项目群");      // 指定的群
spec.query = Some("上线,发布".into());               // 关键词过滤，服务端过滤
spec.events = vec![ListenEvent::Message, ListenEvent::Recall];
let handle = bot.listen(spec);
// ...
handle.stop().await;                                 // 单独停掉这个监听
```

| 构造方法 | `kind` | 监听范围 |
|---|---|---|
| `ListenSpec::all_direct()` | `ListenKind::AllDirect` | 你的所有单聊 |
| `ListenSpec::all_group()` | `ListenKind::AllGroup` | 你所在的所有群 |
| `ListenSpec::at_me()` | `ListenKind::AtMe` | @我的消息 |
| `ListenSpec::sender_name(name)` / `sender_open_id(id)` | `ListenKind::Sender` | 某个人发来的消息。也可以用 `new(ListenKind::Sender)` 再填 `user_id` |
| `ListenSpec::group_name(name)` / `group_id(cid)` | `ListenKind::Group` | 某个群 |

`events` 默认是 `[ListenEvent::Message]`。`Sender` 和 `Group` 还可以监听 `Reaction`（表情回应）、`Read`（已读）、`Recall`（撤回）；`AtMe` 和 `All*` 只支持 `Message`。

`listen` 可以多次调用，所有监听共用一条 WebSocket 长连接。

## 处理链

每条事件按下面的顺序处理：

1. 去重：同一事件 10 分钟内只处理一次。
2. 过滤自己发出的消息。`handle_self = true` 时放行，但仍跳过程序自己发出的回复。
3. 按注册顺序执行中间件。
4. 路由：按注册顺序匹配 `hear`，第一条命中就停；都没命中时执行 `fallback`。
5. 以本人身份回复。回复带幂等键，同一事件重复投递不会重发。

### 处理自己发的消息

`handle_self = true` 时，本程序发出的内容会记 2 分钟指纹，回流的相同内容按 `self-echo` 跳过，所以不会自己回自己。自己在单聊里发的消息，回复会发回这个会话，而不是发给自己。

`examples/echo.rs` 就是这样测试的：在钉钉里给“我自己”发一条消息，程序会回复。

## 路由 hear / fallback

| 写法 | 匹配方式 |
|---|---|
| `bot.hear("报价", ..)` | 包含匹配 |
| `bot.hear(Regex::new("^查(.+)")?, ..)` | 正则；用 `msg.cap(1)` 取第 1 个捕获组 |
| `bot.hear(Pattern::predicate(\|m\| m.is_group == Some(false)), ..)` | 自定义判断 |

```rust
bot.hear(Regex::new("^(在吗|在不在)")?, |msg| async move {
    msg.reply("在的，请说").await;
});
bot.hear("报价", |msg| async move {
    msg.quote("报价单稍后发你").await;
});
bot.fallback(|msg| async move {
    msg.reply(&format!("{}你好，我现在不在，稍后回复你。", msg.sender)).await;
});
```

### 返回错误

handler 和中间件可以返回三种值：

| 返回值 | 写法 | 失败时 |
|---|---|---|
| `()` | 以 `;` 结尾 | 框架不知道失败，自己处理 |
| `ApiResult` | 以 `msg.reply(..).await` 结尾，不加 `;` | `ok=false` 时按出错处理 |
| `anyhow::Result<()>` | 里面用 `?`，最后 `Ok(())` | 返回 `Err` 时按出错处理 |

出错时框架写一条 `dir=fail`、`action=handle` 的日志，并发出 `BotEvent::Error`，不影响其他消息。

```rust
// 直接返回回复的结果
bot.hear("在吗", |msg| async move { msg.reply("在的").await });

// 用 `?`
bot.hear(Regex::new("^查(.+)")?, |msg| async move {
    let r = msg.bot().contact().search_users(msg.cap(1).trim()).await.into_result()?;
    msg.reply(&format!("找到 {} 人", r["count"])).await.into_result()?;
    Ok(())
});
```

## 中间件

中间件可以检查、记录或拦截消息。调用 `next.run().await` 就继续往下走，不调用就是拦截：

```rust
bot.middleware(|msg, next| async move {
    if msg.text.len() > 2000 {
        msg.skip("too-long");      // 记录跳过原因，写进日志
        return;                    // 不调用 next，消息到此为止
    }
    next.run().await;
});
```

### 内置中间件

内置中间件在 `dingtalk_bot::guards`：

| 中间件 | 作用 |
|---|---|
| `direct_only()` | 只处理单聊 |
| `allow_groups(ids)` | 群消息只处理名单内的群，单聊不受影响。空列表会拦截全部群消息 |
| `allow_senders(ids)` | 只处理名单内的发送人（openDingTalkId）。空列表会拦截全部消息 |
| `block_senders(ids)` | 跳过名单内的发送人（openDingTalkId） |
| `block_name_keywords(words)` | 发送人昵称包含这些词时跳过，适合过滤通知号和机器人 |
| `quiet_hours(["23:30-08:00"])` | 静默时段内不处理，按本地时间判断，支持跨零点 |
| `rate_limit(RateLimit { cooldown_seconds, max_per_hour })` | 按会话限流 |

中间件按注册顺序执行，把过滤类放在限流前面：

```rust
use dingtalk_bot::guards::{self, RateLimit};

bot.middleware(guards::direct_only());
bot.middleware(guards::block_name_keywords(["机器人", "助手", "通知", "系统"]));
bot.middleware(guards::quiet_hours(["23:30-08:00"]));
bot.middleware(guards::rate_limit(RateLimit { cooldown_seconds: 30, max_per_hour: 40 }));
```

## Message

handler 和中间件收到的是 `Arc<Message>`。

### 字段

| 字段 | 说明 |
|---|---|
| `text` | 消息正文 |
| `sender` / `sender_id` | 发送人昵称 / openDingTalkId |
| `conversation_id` / `message_id` | 会话 ID / 消息 ID |
| `is_group` | 群聊为 `Some(true)`，单聊为 `Some(false)`，无法判断时为 `None` |
| `is_self` | 是否是自己发的 |
| `quoted` / `forwarded` | 引用 / 转发的原消息 |
| `msg_type` | `Message`、`Reaction`、`Read`、`Recall`、`Member`、`Other` |
| `kind` | 来自哪个监听（`all-direct` 等） |
| `raw` | 原始事件 JSON |

### 方法

| 方法 | 作用 |
|---|---|
| `reply(text)` / `reply_with(text, opts)` | 回复文本到当前会话 |
| `reply_markdown(md)` / `reply_markdown_with(md, opts)` | 回复 Markdown |
| `quote(text)` / `quote_with(text, opts)` | 引用这条消息回复 |
| `react(emoji)` / `unreact(emoji)` | 加 / 取消表情回应 |
| `mark_read()` | 标为已读 |
| `forward_to(cid)` | 转发到另一个会话 |
| `cap(i)` | 正则第 i 个捕获组，没有时返回空字符串 |
| `skip(reason)` | 记录跳过原因 |
| `state_get(key)` / `state_set(key, value)` | 在中间件和 handler 之间传数据 |

## 订阅框架事件 on

用 `bot.on` 订阅所有事件，适合打印日志，或处理表情、已读、撤回这类非文本事件：

```rust
use dingtalk_bot::BotEvent;

bot.on(|ev| match ev {
    BotEvent::Ready { user, .. } => println!("已启动：{:?}", user.name),
    BotEvent::Listener(s) => println!("[{}] {}", s.kind, s.state),
    BotEvent::Reaction(m) => println!("表情：{}", m.raw["reaction_name"]),
    BotEvent::Recall(m) => println!("撤回：{:?}", m.message_id),
    BotEvent::Log(r) => println!("{r}"),
    BotEvent::Error(e) => eprintln!("错误：{e}"),
    _ => {}
});
```

| 事件 | 触发时机 |
|---|---|
| `Ready` / `Stop` | 启动完成 / 已停止 |
| `Listener` | 监听状态变化：`subscribing`、`ready`、`info`、`error`、`exit` |
| `Message` | 进入处理链的文本消息 |
| `SelfMessage` | 自己发出的消息 |
| `Reaction` / `Read` / `Recall` / `Member` / `Other` | 表情回应 / 已读 / 撤回 / 群成员变化 / 其他 |
| `Event` | 每个去重后的事件（包括自己发出的） |
| `Log` | 每条日志记录 |
| `Error` | 错误。没有任何订阅者时会打印到 stderr |
| `Consumed` | `consume` 收到的非消息事件，见[事件订阅](./events) |
