# 测试

## 离线测试

离线测试不联网、不发消息：

```bat
cargo test
```

`tests/` 下的测试用假的 `ToolCaller` 代替真实的 MCP 调用，用 `bot.dispatch(raw, kind)` 注入事件。每个产品在 `tests/product_<产品>.rs` 里有一组，核对发出的工具名和参数。

自己写测试时也可以这样做：

```rust
use std::sync::Arc;
use dingtalk_bot::{BotOptions, DingTalkBot};

let bot = DingTalkBot::with_caller(BotOptions::default(), Arc::new(my_mock_caller));
// 只测接口时也可以用 Client::with_caller
bot.set_self_open_id(Some("DKself".into()));
bot.dispatch(serde_json::json!({ "event_id": "e1", "content": "你好", /* ... */ }), "all-direct").await;
```

`my_mock_caller` 是你实现了 `ToolCaller` trait 的类型，按工具名返回预设的 JSON，并记录收到的参数供断言。

## 用自己的账号测试

这些示例只发到“我自己”的单聊：

| 示例 | 测试内容 |
|---|---|
| `cargo run --example send_test` | 发送文本、图片（按路径 / 按 mediaId）、文件 |
| `cargo run --example quote_test` | 引用回复 |
| `cargo run --example react_test` | 加 / 取消表情回应 |
| `cargo run --example echo` | 收到自己发的单聊消息后回复 |
| `cargo run --example quickstart -- --dry-run` | 完整的自动回复流程 |
| `cargo run --example port_check` | 一批只读接口和 `consume` 订阅的建立与取消 |

`quickstart` 和 `send_test` 支持加 `-- --dry-run` 只看参数；其余示例会真实调用接口。`port_check` 只调只读接口，外加一次建好后立即取消的事件订阅，不发消息、不改群或会话设置。
