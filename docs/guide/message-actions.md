# 消息操作

回复、撤回、转发、表情、已读、收藏。在 handler 里处理当前消息时，优先用 `Message` 上的方法（`msg.quote`、`msg.react` 等，见[收消息](./receiving#方法)）；下面这些 `DingTalkBot` 方法用于按 ID 操作任意消息。

| 方法 | 作用 | MCP 工具 |
|---|---|---|
| `reply(message_id, text, opts)` | 引用回复 | `im/list_messages_by_ids` →（`im/convert_message_to_thread`）→ `chat/send_personal_message` |
| `recall(message_id, conversation_id)` | 撤回消息 | `im/recall_message` |
| `forward(message_id, src_cid, dest_cid)` | 转发消息 | `im/forward_message` |
| `add_reaction(cid, message_id, emoji)` / `remove_reaction(..)` | 加 / 取消表情回应 | `im/add_emoji_reaction` / `im/remove_emoji_reaction` |
| `mark_read(cid, message_id)` | 标为已读 | `im/mark_message_read` |
| `flag_messages(ids, cid)` / `unflag_messages(ids, cid)` | 收藏 / 取消收藏 | `im/add_message_favorite` / `im/remove_message_favorite` |

```rust
use dingtalk_bot::SendOptions;

use dingtalk_bot::ReplyOptions;

bot.reply(&mid, "收到", ReplyOptions { wait_delivery: true, ..Default::default() }).await;
bot.reply(&mid, "在话题里回复", ReplyOptions { in_thread: true, create_thread: true, ..Default::default() }).await;
bot.add_reaction(&cid, &mid, "赞").await;
```

## 引用回复的选项

`reply` 用 `ReplyOptions`。除了 `SendOptions` 的通用字段（`key`、`ai_tag`、`at_open_dingtalk_ids`、`at_all`），还有：

| 字段 | 作用 |
|---|---|
| `in_thread` | 在话题（Thread）里回复 |
| `create_thread` | 源消息还不是话题时先转成话题，需要同时设置 `in_thread` |
| `thread_id` | 期望的话题 ID，用于校验 |
| `conversation_id` | 源消息所在会话，用于校验，可以省略 |
| `open_dingtalk_id` | 单聊引用回复时对方的 openDingTalkId，会校验与源消息会话一致 |
| `wait_delivery` | 等待送达确认 |

## 更多操作

编辑、批量撤回、合并转发、置顶、Pin、文字表情、已读状态等也都有对应方法，例如 `edit_message`、`recall_many`、`combine_forward`、`pin_message`、`get_read_status`。完整清单见[与 dws 功能对比](../reference/porting#消息)。

## 用自己的账号测试

两个示例都只在“和自己的单聊”里操作，会真实发送：

```bat
:: 发 1 条标记消息给自己，再引用回复它
cargo run --example quote_test
:: 直接引用一条已有消息
cargo run --example quote_test -- <消息ID>

:: 发 1 条标记消息给自己，加表情、读回确认、取消表情、再读回确认
cargo run --example react_test
:: 对已有消息操作，表情默认“赞”
cargo run --example react_test -- <消息ID> [表情]
```
