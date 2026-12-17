# 读历史与搜索

读取类方法不受 `dry_run` 影响。大部分支持自动翻页（`page_all`）、条数上限（`max_items`）、翻页间隔（`page_delay_ms`）。

::: tip 结果不完整时
结果不完整时 `ok=false`，但已经拿到的数据仍在 `data` 里，`stopReason` 和 `failures` 会说明原因。不要只看 `ok` 就丢掉数据。用 `into_messages()` 时，这些数据在 `ApiError::partial` 里，见[转成 Result](./results#转成-result)。
:::

## 方法一览

| 方法 | 作用 | MCP 工具 |
|---|---|---|
| `get_messages(to, GetMessagesOptions)` | 读一个会话的历史：时间范围、升序 / 降序、按发送人过滤、补查表情和话题回复 | `chat/list_conversation_message_v2`、`chat/list_individual_chat_message` |
| `get_messages_by_ids(ids)` / `get_messages_by_ids_with(ids, MgetOptions)` | 按消息 ID 批量读取，无效 ID 会被二分隔离 | `im/list_messages_by_ids` |
| `search_messages(SearchMessagesOptions)` | 搜索消息：关键词、群、发送人、@对象、时间范围、会话类型 | `im/search_messages` |
| `list_at_me_messages(AtMeOptions)` | @我的消息 | `chat/search_at_me_message` |
| `list_thread_replies(ThreadRepliesOptions)` | 话题里的回复，正序 | `chat/list_topic_replies` |
| `list_flagged_messages(FlagListOptions)` | 我的收藏 | `im/list_message_favorites` |
| `list_recent_conversations(RecentConversationsOptions)` | 一段时间内有消息的会话，按会话聚合 | `chat/search_messages_by_time_range` |
| `download_resource(id, DownloadResourceOptions)` | 下载消息里的图片、视频、语音、文件 | `im/get_resource_download_url` 或 `drive/download_file` |

## 示例

```rust
use dingtalk_bot::{GetMessagesOptions, SearchMessagesOptions, Target};

let r = bot.get_messages(&Target::ChatQuery("项目群".into()), GetMessagesOptions {
    start: Some("2025-01-01".into()),
    page_all: true,
    max_items: Some(500),
    ..Default::default()
}).await;

let r = bot.search_messages(SearchMessagesOptions {
    query: Some("发布".into()),
    days: Some(30),
    ..Default::default()
}).await;
```

时间参数支持 RFC3339、`YYYY-MM-DD HH:mm:ss`、`YYYY-MM-DD`，没有时区时按东八区。

`GetMessagesOptions` 的字段：

| 字段 | 说明 |
|---|---|
| `start` / `end` | 开始时间（含）/ 结束时间（不含） |
| `order` | `SortOrder::Asc` 或 `SortOrder::Desc`（默认）。`Asc` 且没给 `start` 时，群聊自动从建群时间开始 |
| `limit` | 每页条数，`page_all` 时默认 100 |
| `page_all` | 自动翻页 |
| `page_limit` | 自动翻页的页数上限，默认 50，最大 500 |
| `max_items` | 最多返回条数，只在 `page_all` 时生效 |
| `page_delay_ms` | 翻页间隔毫秒，只在 `page_all` 时生效 |
| `sender` | 只保留这些发送人（userId、openDingTalkId 或姓名） |
| `no_reactions` | 不补查表情回应 |
| `with_threads` | 补查话题回复（同时补查表情回应） |
| `download` | 顺便下载消息里的资源，见下文 |

续页用返回里的 `nextPage.time` / `nextCursor`。dws 自己编码的 `--page-token` 游标没有照搬。

## 下载消息里的资源

读取类方法的 `download: DownloadTo` 字段可以顺便下载消息里的图片和文件：

```rust
use dingtalk_bot::DownloadTo;

let r = bot.get_messages(&target, GetMessagesOptions {
    download: DownloadTo {
        download_resources: true,
        output_dir: Some("downloads".into()),
        overwrite: false,
    },
    ..Default::default()
}).await;
```

`output_dir` 默认是 `./downloads`，必须在工作目录内。结果挂在返回数据的 `resourceDownloads` 下。

单独下载一个资源用 `download_resource`：

```rust
use dingtalk_bot::DownloadResourceOptions;

bot.download_resource(&media_id, DownloadResourceOptions {
    message_id: Some(mid.clone()),
    conversation_id: Some(cid.clone()),
    output: Some("downloads".into()),
    ..Default::default()
}).await;
```

| 字段 | 说明 |
|---|---|
| `message_id` / `conversation_id` | 资源所属消息。mediaId 必须给 `message_id`；fileId 可以省略 |
| `resource_type` | `mediaId`（默认）、`fileId`、`image`、`file` |
| `output` | 输出路径，工作目录内的相对路径，默认 `.` |
| `overwrite` | 是否覆盖已有文件，默认不覆盖 |
| `part_size` | 分段下载每段字节数，4096 到 33554432；不设为整文件下载 |
| `retries` / `retry_delay_ms` | 分段失败重试次数（0 到 3，默认 2）/ 重试间隔（0 到 10000 毫秒，默认 200） |

下载会校验资源属于这条消息，只写到工作目录内，默认不覆盖已有文件。
