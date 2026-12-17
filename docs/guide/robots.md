# 企业机器人与 Webhook

这两个接口以“机器人”身份发消息，和前面以本人身份发送是两回事。

## 企业机器人

需要机器人的 robotCode。

```rust
use dingtalk_bot::{BotContent, BotTarget};

bot.send_as_bot(
    "your-robot-code",
    &BotTarget { group: Some(cid.clone()), ..Default::default() },
    BotContent::Markdown("**构建成功**".into()),
).await;
```

`BotContent`：

| 变体 | 内容 |
|---|---|
| `Text` | 文本（按 Markdown 发送） |
| `Markdown` | Markdown |
| `ImageUrl` | http / https 网络图片 |
| `File` | 本地文件，只能发给一个群或一个人 |

`BotTarget`：

- 群：`group` / `groups`，最多 100 个。
- 单聊：`user_ids`。
- 群和单聊不能同时填。

对应的 MCP 工具是 `bot/send_robot_group_message` 和 `bot/batch_send_robot_msg_to_users`。机器人引用回复用 `reply_as_bot`，撤回用 `recall_as_bot` / `recall_as_bot_direct`。

## 自定义机器人 Webhook

```rust
use dingtalk_bot::{WebhookContent, WebhookOptions};

bot.send_webhook(
    "webhook-token",
    WebhookContent::Text("告警：CPU 过高".into()),
    WebhookOptions::default(),
).await;
```

对应的 MCP 工具是 `bot/send_message_by_custom_robot`。

::: warning
robotCode 和 Webhook token 属于凭证，放在环境变量或配置文件里，不要写进代码仓库。
:::
