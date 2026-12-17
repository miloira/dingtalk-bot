# dingtalk-bot

以你本人的钉钉身份收发消息、操作钉钉各产品的 Rust 库。

消息以你本人身份发出，对方看到的是你，不是机器人。自动回复、关键词规则、限流、接 LLM 等逻辑由你在代码里用中间件和路由组合。

dingtalk-bot 把钉钉官方命令行工具 [Workspace CLI（dws）](https://github.com/DingTalk-Real-AI/dingtalk-workspace-cli) 里的登录、MCP 调用、个人事件订阅等代码直接移植成了 Rust，运行时不需要 dws.exe，也不需要 Node.js。

## 特点

- **本人身份**：收你账号的单聊和群消息，以你的名义回复。
- **中间件 + 路由**：`middleware`、`hear`、`fallback` 组合处理逻辑；内置白名单、静默时段、限流等中间件。
- **与 dws 共用登录态**：已经 `dws auth login` 过就不用再登录，两边刷新 token 互斥。
- **覆盖 dws 全部 562 个快捷命令**：消息、群聊、事件之外，还有通讯录、日历、待办、文档、钉盘、邮箱、审批、考勤、AI 表格等。
- **dry-run 与日志**：写操作可以只拼参数不发送；收发记录按天写成 JSONL。
- **可离线测试**：用假的 `ToolCaller` 代替真实 MCP 调用。

## 前置条件

- Rust 1.89 或更高版本
- Windows。登录态用 DPAPI 加密存在注册表，与 dws 相同；其他系统只适合开发调试
- 组织允许钉钉 CLI 访问。否则登录会报“当前组织未开放钉钉 CLI 访问”，需要管理员在钉钉开放平台开启

## 快速开始

### 1. 登录

已经 `dws auth login` 过可以跳过。

```bat
cargo build --release
target\release\dingtalk-bot.exe login            :: 浏览器授权
target\release\dingtalk-bot.exe login --device   :: 没有浏览器时用设备码
target\release\dingtalk-bot.exe status           :: 确认登录的组织和账号
```

### 2. 跑示例

示例只在和自己的单聊里操作，不会发给别人。

```bat
cargo run --example quickstart -- --dry-run   :: 最小的自动回复程序，只记日志不发送
cargo run --example send_test -- --dry-run    :: 发送文本、图片、文件，只打印参数
```

去掉 `--dry-run` 就会真实发送。

### 3. 在自己的项目里使用

```toml
[dependencies]
dingtalk-bot = { git = "https://github.com/miloira/dingtalk-bot" }
tokio = { version = "1", features = ["macros", "rt-multi-thread", "signal"] }
regex = "1"
anyhow = "1"
```

```rust
use dingtalk_bot::guards::{self, RateLimit};
use dingtalk_bot::{BotOptions, DingTalkBot, ListenSpec};
use regex::Regex;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let bot = DingTalkBot::new(BotOptions {
        dry_run: true,                    // 确认日志没问题后改成 false
        log_dir: Some("logs".into()),
        ..Default::default()
    });

    bot.middleware(guards::direct_only());
    bot.middleware(guards::rate_limit(RateLimit { cooldown_seconds: 30, max_per_hour: 40 }));

    bot.hear(Regex::new(r"^查(.+)")?, |msg| async move {
        msg.reply(&format!("收到，正在查「{}」", msg.cap(1))).await;
    });
    bot.fallback(|msg| async move {
        msg.reply("我现在不在，稍后回复你。").await;
    });

    bot.start().await?;                         // 校验登录，探测本人 openDingTalkId
    bot.listen(ListenSpec::all_direct());       // 监听所有单聊

    tokio::signal::ctrl_c().await?;
    bot.stop().await;                           // 取消订阅
    Ok(())
}
```

## 常用操作

发消息：

```rust
use dingtalk_bot::{SendOptions, Target};

let to = Target::UserQuery("张三".into());
bot.send_text(&to, "你好", SendOptions::default()).await;
bot.send_markdown(&to, "## 周报\n- 第一条", SendOptions::default()).await;
bot.send_image(&to, "images/a.png", SendOptions::default()).await;
bot.send_file(&to, "docs/报告.pdf", SendOptions::default()).await;
```

读历史、管理会话：

```rust
use dingtalk_bot::{GetMessagesOptions, MyGroupsOptions, Target};

bot.get_messages(&Target::ChatQuery("项目群".into()), GetMessagesOptions::default()).await;
bot.list_my_groups(MyGroupsOptions::default()).await;
```

其他产品的方法按产品分组，方法名是“动词_名词”：

```rust
bot.contact().search_users("张三").await;
bot.todo().list_comments(&task_id, None, None).await;
bot.wiki().delete_node(&space_id, &node_id).await;
```

这些方法都返回 `ApiResult`（`ok`、`data`、`error`、`arguments` 等）。需要 `Result` 时用 `into_result()`、`into_receipt()`、`into_messages()` 或 `parse::<T>()`，失败时返回 `ApiError`，可以直接用 `?`：

```rust
let receipt = bot.send_text(&to, "你好", SendOptions::default()).await.into_receipt()?;
let page = bot.get_messages(&to, GetMessagesOptions::default()).await.into_messages()?;
```

只调接口、不收消息时，用 `Client` 代替 `DingTalkBot`。`Client` 有上面所有的方法，`DingTalkBot` 是 `Client` 加上监听和路由：

```rust
let client = dingtalk_bot::Client::new(BotOptions::default());
client.contact().search_users("张三").await;
```

## 文档

完整文档在 [docs/](docs/)，是一个 VitePress 站点：

```bat
cd docs
npm install
npm run dev
```

| 主题 | 文档 |
|---|---|
| 工作原理、与 dws 的关系 | [介绍](docs/guide/introduction.md) |
| 生命周期、`BotOptions`、发送目标 | [核心概念](docs/guide/concepts.md) |
| 监听、处理链、中间件、`Message` | [收消息](docs/guide/receiving.md) |
| 文本、Markdown、图片、文件、流式卡片 | [发消息](docs/guide/sending.md) |
| 审批、待办、日程等非消息事件 | [事件订阅](docs/guide/events.md) |
| 通讯录、日历、文档、AI 表格等 | [其他钉钉产品](docs/guide/products.md) |
| 全部方法及改名前的旧名 | [方法对照表](docs/reference/methods.md) |
| 与 dws 命令的逐项对应 | [与 dws 功能对比](docs/reference/porting.md) |
| 常见报错 | [常见问题](docs/guide/faq.md) |

## 测试

```bat
cargo test
```

离线测试不联网、不发消息。

## 注意

- 回复以你本人身份发出，**别人看不出是自动的**。上线前先用 `dry_run` 看日志，再用 `guards::allow_senders` 只放一两个熟人试用，并配好静默时段和限流。
- 不要同时运行两个自动回复程序，它们会对同一条消息各回复一次。
- 协议是从 dws 源码移植的，依赖钉钉开放的 MCP 网关和个人事件接口。钉钉服务端改协议时需要同步更新。
- 这不是钉钉官方的机器人产品，没有机器人资料卡，本质是程序代你收发消息。

## 许可

[MIT](LICENSE)
