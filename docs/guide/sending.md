# 发消息

所有发送方法都以你本人身份发出，返回 `ApiResult`。第一个参数是[发送目标 Target](./concepts#发送目标-target)。

## 方法一览

| 方法 | 内容 | MCP 工具 |
|---|---|---|
| `send_text(to, text, opts)` | 纯文本 | `chat/send_personal_message` |
| `send_markdown(to, md, opts)` | Markdown，正文里的本地图片会先上传 | 同上；本地图片经 `dingtalk-file/upload_media` |
| `send_image(to, path, opts)` | 本地图片，先上传再发送 | 同上 |
| `send_image_by_id(to, media_id, opts)` | 已有 mediaId 的图片 | `chat/send_personal_message` |
| `send_file(to, path, opts)` | 本地文件 | `im/init_conversation_file_upload` → HTTP PUT → `im/commit_conversation_file_upload` → `chat/send_personal_message` |
| `send_contact_card(to, open_id, opts)` | 名片 | `chat/send_personal_message` |
| `send_group_invite(to, cid, opts)` | 入群邀请链接 | `im/share_group_invite_url` |
| `send_card(to, messages, opts)` | A2UI 卡片 | `im/create_and_send_a2ui_card` |
| `send_stream_card(to, o)` / `update_stream_card(biz_id, content, flow_status)` | 流式卡片 | `im/create_and_send_card` → `im/update_streaming_card` |
| `send_to_name(name, content, opts)` | 按姓名查找后发送 | 先解析姓名，再 `send_personal_message` |
| `send_to_group_name(group, content, opts)` | 按群名查找后发送 | 先解析群名，再 `send_personal_message` |
| `broadcast(names, content)` | 按姓名批量发送 | 同上 |

## 文本与 Markdown

```rust
use dingtalk_bot::{SendOptions, Target};

let me = Target::OpenDingTalkId(bot.self_open_id().unwrap());

bot.send_text(&me, "你好", SendOptions { wait_delivery: true, ..Default::default() }).await;
bot.send_markdown(&me, "## 标题\n- 第一条\n- 第二条", SendOptions::default()).await;
```

Markdown 正文里可以用 `![说明](./本地图片.png)` 引用本地图片：

- 只支持行内写法 `![说明](路径)`，不支持引用式 `![说明][id]`。
- 路径必须是工作目录内的相对路径。
- 单条消息最多 9 张本地图片。相同路径、相同内容的图片只上传一次。
- 网络图片（http/https）原样保留，不上传。
- 有本地图片且没有设置 `title` 时，默认标题取 `![` 前面的第一行文字，没有文字时为“图文消息”。

## 图片

```rust
// 方式一：传本地路径，自动上传
bot.send_image(&me, "images/a.png", SendOptions::default()).await;

// 方式二：已经有 mediaId（例如 dingtalk-file/upload_media 返回的 mediaIdV2）
bot.send_image_by_id(&me, &media_id, SendOptions::default()).await;
```

自己上传拿 mediaId：

```rust
use dingtalk_bot::dingtalk::files;

let abs = files::safe_input_path(&bot.options().cwd, "images/a.png")?;
let img = files::prepare_image(&abs)?;
let media_id = files::upload_chat_image(bot.caller(), &img).await?;
```

图片的限制：

| 项目 | 限制 |
|---|---|
| 格式 | jpg、jpeg、png、gif、webp、bmp。文件头必须和扩展名一致 |
| 大小 | 超过 2 MiB 自动压缩（静态图转成 JPEG，GIF 抽帧缩放）；超过 10 MiB 直接拒绝 |
| 尺寸 | 单边不超过 8192 像素，总像素不超过 3200 万 |
| 路径 | 工作目录（`BotOptions::cwd`）内的相对路径 |

## 文件

```rust
bot.send_file(&me, "docs/报告.pdf", SendOptions::default()).await;
```

发送流程：初始化上传 → HTTP PUT 上传内容 → 提交 → 发文件消息。整个上传最长 10 分钟。

- `SendOptions::msg_type` 可以是 `file`、`audio`、`video`，服务端都按文件消息展示。
- 文件消息不支持 @ 人，设置了 `at_open_dingtalk_ids` 或 `at_all` 会直接报错。
- 成功时 `data` 里有 `file`（路径、文件名、大小）、`result`（服务端原始返回）和 `sendReceipt`。

## 流式卡片

适合 LLM 逐字输出：先创建卡片，再分段更新内容。

```rust
use dingtalk_bot::StreamCardOptions;

// 只创建卡片，不写内容
let r = bot.send_stream_card(&me, StreamCardOptions::default()).await;
let biz_id = r.data.as_ref()
    .and_then(|d| d["cardRef"]["bizId"].as_str())
    .unwrap_or_default()
    .to_string();

bot.update_stream_card(&biz_id, "已生成的内容…", 2).await;   // 2 = 输入中
bot.update_stream_card(&biz_id, "完整内容", 3).await;        // 3 = 完成
```

`flow_status`：1 处理中、2 输入中、3 完成（默认）、4 执行中、5 错误。

- `StreamCardOptions::content` 有值时，创建后会立即写入这段内容；`flow_status` 必须和 `content` 一起设置。
- 群聊里可以用 `at_open_dingtalk_ids` / `at_all` @ 人，会自动在内容前拼上服务端返回的 atTag。
- 每次更新后会校验服务端返回，确认更新确实生效；结果矛盾或无法确认时返回错误。
- 目标支持 `Group`、`OpenDingTalkId`、`UserId`（会经通讯录换成 openDingTalkId）。

## SendOptions

不同方法只用其中相关的字段：

| 字段 | 作用 |
|---|---|
| `wait_delivery` | `send_text` / `send_markdown` / `reply`：等待服务端确认送达（最多约 2 秒），确认后返回 `openMessageId` |
| `key` | 幂等键，同一个键服务端只接收一次；省略时随机生成 |
| `ai_tag` | 覆盖 `BotOptions::ai_tag` |
| `at_open_dingtalk_ids` / `at_all` | 群聊里 @ 人 / @所有人 |
| `title` | Markdown 标题 |
| `msg_type` | `send_file`：`file`、`audio` 或 `video` |
| `expires_seconds` | `send_group_invite`：有效秒数，0 为永久 |
| `card_summary` / `support_forward` | `send_card` |

`reply` 专用的字段（`in_thread`、`create_thread` 等）见[消息操作](./message-actions)。

## 送达确认

设置 `wait_delivery: true` 后，如果服务端只返回了任务 ID，会轮询 `im/query_message_send_status`（最多 8 次，总共约 2 秒）。返回的 `data`：

| 字段 | 说明 |
|---|---|
| `deliveryStatus` | `delivered` 或服务端返回的状态，查不到时为 `unknown` |
| `openMessageId` | 消息 ID，可以用于撤回、引用、表情等后续操作 |
| `conversationId` | 会话 ID |
| `idempotencyKey` | 本次使用的幂等键 |
| `sendReceipt` | 发送回执 |
| `result` | 服务端原始返回 |

::: warning 不要重发
2 秒内没有确认送达时，`error` 会写“消息已发出，但 2 秒内未确认送达（delivery_unknown）；不要重发”。这时消息很可能已经发出，重发会让对方收到两条。需要重试时用同一个 `SendOptions::key`，服务端会去重。
:::

不等待时，`data` 里也会附上 `sendReceipt`。

## 错误处理

```rust
let r = bot.send_file(&me, "docs/报告.pdf", SendOptions::default()).await;
if !r.ok {
    eprintln!("发送失败：{:?} code={:?}", r.error, r.error_code);
    eprintln!("参数：{:?}", r.arguments);
}
```

常见的参数错误在发请求前就会返回，不会发出任何东西：

| 错误信息 | 原因 |
|---|---|
| 文件路径必须是工作目录内的相对路径 | 传了绝对路径 |
| 文件路径 … 解析后位于工作目录之外 | 用 `..` 或符号链接越出了 `cwd` |
| 不支持的图片格式 | 扩展名不在支持列表里 |
| 图片内容与扩展名 … 不一致 | 文件头和扩展名对不上，例如把 PNG 改名成 `.jpg` |
| 图片 … 超过 10 MiB | 图片太大 |
| 单条消息最多支持 9 张本地图片 | Markdown 里的本地图片太多 |
| 文件消息不支持 @ | `send_file` 设置了 @ |

## 用自己的账号测试

`examples/send_test.rs` 会自动生成一张测试图片和一个测试文件，依次发送文本、图片（按路径和按 mediaId）、文件到“我自己”的单聊：

```bat
:: 真发
cargo run --example send_test

:: 只打印参数，不发送
cargo run --example send_test -- --dry-run

:: 用指定的本地图片和文件（工作目录内的相对路径）
cargo run --example send_test -- 图片.png 文件.pdf
```
