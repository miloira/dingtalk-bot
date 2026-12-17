# 返回值、dry-run 与日志

## ApiResult

发送、读取、管理类方法都返回 `ApiResult`，失败信息都在 `ApiResult` 里。只有 `start()` 和 `Client::init()` 返回 `anyhow::Result`。需要 `Result` 时用下面的[转换方法](#转成-result)。

| 字段 | 说明 |
|---|---|
| `ok` | 是否成功 |
| `data` | 服务端返回的数据（JSON） |
| `error` / `error_code` | 失败原因 / 服务端错误码 |
| `dry_run` | 是否为 dry-run（没有真正执行） |
| `already_sent` | 服务端返回“Request is repeated”，同一幂等键已经发过 |
| `tool` | 调用的 MCP 工具，例如 `chat/send_personal_message` |
| `arguments` | 实际参数（写操作才有），排查问题时最有用 |

读取类结果不完整时 `ok=false`，但已拿到的数据仍在 `data` 里，`failures` / `stopReason` 说明原因。

## 转成 Result

| 方法 | 返回 | 用于 |
|---|---|---|
| `into_result()` | `Result<Value, ApiError>` | 任何方法，成功时返回 `data` |
| `parse::<T>()` | `Result<T, ApiError>` | 任何方法，把 `data` 解析成自己定义的结构体 |
| `into_receipt()` | `Result<SendReceipt, ApiError>` | 发送类方法，见[送达确认](./sending#送达确认) |
| `receipt()` | `Option<SendReceipt>` | 同上，不消耗 `ApiResult` |
| `into_messages()` | `Result<MessagePage, ApiError>` | 读消息类方法：`get_messages`、`search_messages`、`list_thread_replies` 等 |

```rust
// 失败时返回 Err(ApiError)，可以用 `?`；ApiError 也能转成 anyhow::Error
let receipt = bot.send_text(&to, "你好", SendOptions::default()).await.into_receipt()?;

let page = bot.get_messages(&to, GetMessagesOptions::default()).await.into_messages()?;
for m in &page.messages {
    println!("{:?}: {:?}", m.sender, m.text);
}

#[derive(serde::Deserialize)]
struct Profile { name: Option<String> }
let me: Profile = bot.contact().get_my_profile().await.parse()?;
```

`ApiError` 有 `message`、`code`、`tool` 和 `partial` 字段。dry-run 和 `already_sent` 都视为成功。

读取结果不完整时 `into_messages()` 返回 `Err`，已拿到的数据在 `ApiError::partial` 里，用 `MessagePage::from_value(partial)` 还能解析出来。

`ChatMessage` 的常用字段：`message_id`、`conversation_id`、`thread_id`、`sender`、`sender_id`、`text`、`create_time`、`quoted_message`、`reactions`。其余字段在 `extra` 里。

## dry-run

`dry_run = true` 时，写操作会照常解析目标、校验参数、拼好请求并写日志，但不发出请求，也不上传文件。读操作照常执行。

上线前先跑一遍 dry-run，看 `arguments` 对不对。

## 日志

设置 `log_dir` 后，每条记录写成一行 JSON，文件按 UTC 日期命名为 `YYYY-MM-DD.jsonl`。`dir` 字段表示类型：

| dir | 含义 |
|---|---|
| `in` | 收到的消息 |
| `out` | 发出的消息 |
| `skip` | 被中间件跳过的消息，`reason` 是原因 |
| `fail` | 失败的操作，`error` 是原因 |

值为 null 的字段不写入。`log_content = false` 时不记录正文，只记长度。

日志由后台线程写入。`stop()` 会等待排队的日志写完；进程直接退出前可以调用 `flush_logs()`。每条记录也会以 `BotEvent::Log` 发出，可以用 `bot.on` 打印到控制台。

## 幂等与不重复发送

- 每次发送都带幂等键 `uuid`。自动回复的幂等键由事件决定，同一事件重复投递不会重复回复。
- 自己调用发送接口时，可以用 `SendOptions::key` 固定幂等键，重试就不会重复发送。
- 服务端返回“Request is repeated”时视为已发送，`already_sent = true`。
- `wait_delivery` 等不到送达确认时，错误信息会写“不要重发”。这时消息很可能已经发出。
