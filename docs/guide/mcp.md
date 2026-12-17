# 调用任意 MCP 工具

库没有封装的工具可以直接调用：

```rust
// 读操作：不受 dry_run 影响
let r = bot.read("contact", "get_current_user_profile", serde_json::Value::Null).await;

// 写操作：受 dry_run 控制，并写日志
let r = bot.call_tool_write("myAction", "im", "some_tool", serde_json::json!({ "k": "v" })).await;
```

`call_tool_write` 的第一个参数是日志里的 `action` 标签。

`chat/send_personal_message` 里不常用的 `xpn-content`、`biz-card-id`、`request-id` 没有单独封装，需要时用 `call_tool_write` 直接调用。

## 不用 bot 框架

只调接口、不收消息时用 `Client`，它有 dry-run、日志和全部封装好的接口，见[核心概念](./concepts#client-和-dingtalkbot)：

```rust
let client = dingtalk_bot::Client::new(dingtalk_bot::BotOptions::default());
let v = client.read("contact", "get_current_user_profile", serde_json::Value::Null).await.into_result()?;
```

更底层的是 `DingTalk`，只负责登录态和 MCP 调用：

```rust
let dt = dingtalk_bot::DingTalk::new(None, None, std::time::Duration::from_secs(30));
let me = dt.whoami().await?;
let v = dt.call_tool("contact", "get_current_user_profile", serde_json::Value::Null).await?;
```

`DingTalk` 负责登录态读取、自动刷新 token 和 MCP JSON-RPC 调用，返回 `Result`，没有处理链、日志和 dry-run。
