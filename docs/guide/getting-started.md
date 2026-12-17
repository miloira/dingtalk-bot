# 快速开始

## 前置条件

- Rust 工具链 1.89 或更高版本
- Windows。登录态用 DPAPI 加密存在注册表，与 dws 相同；其他系统只适合开发调试
- 你的组织允许钉钉 CLI 访问。否则登录时会报“当前组织未开放钉钉 CLI 访问”，需要管理员在钉钉开放平台开启

## 1. 登录

已经 `dws auth login` 过可以跳过这一步。

```bat
cargo build --release

:: 浏览器授权（默认）
target\release\dingtalk-bot.exe login

:: 没有浏览器的环境用设备码
target\release\dingtalk-bot.exe login --device

:: 确认登录的是哪个组织、哪个账号
target\release\dingtalk-bot.exe status
```

更多参数见[账号工具](./cli)。

## 2. 跑一个示例

先用 dry-run，只记日志不发消息：

```bat
cargo run --example quickstart -- --dry-run
```

`examples/` 下的示例只在和自己的单聊里操作，不会发给别人。`quickstart` 和 `send_test` 支持加 `-- --dry-run` 只看参数：

| 示例 | 内容 |
|---|---|
| `cargo run --example quickstart` | 最小的自动回复程序（中间件 + 路由），可以照着写自己的 |
| `cargo run --example echo` | 收到单聊消息就回一句“收到：原文” |
| `cargo run --example send_test` | 发送文本、图片、文件，见[发消息](./sending) |
| `cargo run --example quote_test` | 引用回复 |
| `cargo run --example react_test` | 加 / 取消表情回应 |

::: warning
不要同时运行两个自动回复程序（例如 quickstart 和你自己的程序）。两个实例会对同一条消息各回复一次。
:::

## 3. 在自己的项目里使用

在 `Cargo.toml` 里按路径引用：

```toml
[dependencies]
dingtalk-bot = { path = "../dingtalk-bot" }
tokio = { version = "1", features = ["macros", "rt-multi-thread", "signal"] }
regex = "1"
anyhow = "1"
```

最小示例：

```rust
use dingtalk_bot::guards::{self, RateLimit};
use dingtalk_bot::{BotOptions, DingTalkBot, ListenSpec};
use regex::Regex;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let bot = DingTalkBot::new(BotOptions {
        dry_run: true,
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
    bot.listen(ListenSpec::new("all-direct"));  // 开始监听单聊

    tokio::signal::ctrl_c().await?;
    bot.stop().await;                           // 取消订阅
    Ok(())
}
```

确认日志里的回复内容没问题后，把 `dry_run` 改成 `false` 才会真正发出。上线前的建议步骤见[使用边界与安全](./safety)。

接下来：

- [核心概念](./concepts)：生命周期、`BotOptions`、发送目标
- [收消息](./receiving)：监听、处理链、中间件
- [发消息](./sending)：文本、Markdown、图片、文件
