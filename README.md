# dingtalk-bot

以你本人的钉钉身份收发消息、操作钉钉各产品的 Rust 框架（库）。**消息以你本人身份发出**，对方看到的是你，不是机器人。自动回复、规则、限流等由你在代码里用中间件和路由组合。

和 [dws-bot](../dws-bot) 的区别：dws-bot 通过子进程调用 `dws.exe`；dingtalk-bot 把钉钉官方 Workspace CLI（[dingtalk-workspace-cli](https://github.com/DingTalk-Real-AI/dingtalk-workspace-cli)）里用到的那部分 Go 代码**直接移植成了 Rust**，运行时不需要 dws.exe，也不需要 Node.js。

| 能力 | 移植自 dws 源码 | dingtalk-bot 模块 |
|---|---|---|
| 登录（浏览器授权 / 设备码） | `internal/auth/oauth_provider.go`、`device_flow.go` | `dingtalk::login` |
| 登录态读写、自动刷新 | `internal/auth/token.go`、`profiles.go`、`filelock.go`、`internal/keychain/keychain_windows.go` | `dingtalk::auth`、`dingtalk::keychain` |
| MCP 工具调用 | `internal/transport/client.go`、`internal/app/runner.go` | `dingtalk::mcp` |
| 以本人身份收消息 | `event +listen-im`：`internal/event/personal`、`internal/event/source/personal.go` | `dingtalk::event` |
| 以本人身份发消息 | `chat +messages-send` 等：`internal/shortcut/chat`、`internal/helpers/chat.go` | `dingtalk::chat` |
| 姓名 / 群名解析 | `internal/shortcut/targetresolver` | `dingtalk::resolver` |

完整文档在 [docs/](docs/)（VitePress 站点，`cd docs && npm install && npm run dev` 本地预览）：[介绍](docs/guide/introduction.md)、[发消息](docs/guide/sending.md)（文本、图片、文件）、[与 dws 功能对比](docs/reference/porting.md)。

## 前置

- Rust 工具链（`cargo`，1.89+）
- Windows（登录态用 DPAPI 加密存在注册表，与 dws 相同；其他系统只适合开发调试）

## 登录

```bat
cargo build --release
:: 浏览器授权（默认）
target\release\dingtalk-bot.exe login
:: 没有浏览器的环境用设备码
target\release\dingtalk-bot.exe login --device
:: 查看登录态
target\release\dingtalk-bot.exe status
```

登录态和 dws **完全共用**：

- 密文 token：`HKCU\Software\DwsCli\keychain\dws-cli`（DPAPI，当前 Windows 用户）
- 元数据：`%USERPROFILE%\.dws\profiles.json`、`token.json`（或 `%DWS_CONFIG_DIR%`）
- 刷新时持有 `%USERPROFILE%\.dws\.data.lock`，和 dws 互斥

所以已经 `dws auth login` 过的话不用再登录；dingtalk-bot 刷新 token 后 dws 也能继续用（刷新会轮换 refresh token，两边写的是同一处）。

组织需要允许钉钉 CLI 访问，否则登录会报“当前组织未开放钉钉 CLI 访问”，需要管理员在开放平台开启。

## 工作原理

收消息（等价 `dws event +listen-im --kind all-direct -f ndjson`，但在进程内完成，没有 dws 的 `_bus` 守护进程）：

1. `POST https://mcp.dingtalk.com/dws/subscription/user` 按 EventKey 建订阅（如 `user_im_message_receive_o2o_all`）
2. `POST https://mcp.dingtalk.com/stream/connections/ticket` 取票，连 WebSocket
3. 每帧回 ACK；`SYSTEM ping` 原样回显，`disconnect` 重新取票重连；断线 1s→30s 指数退避
4. 按事件 ID 去重（8192 条），按 subscribe_id 路由，投影成与 dws NDJSON 相同的扁平记录
5. 退出时逆序取消订阅；配了 `BotOptions::subscription_state_file` 时，异常退出遗留的订阅下次启动先清理

发消息：MCP `tools/call` → `chat` 服务的 `send_personal_message`（JSON-RPC 2.0，`Authorization: Bearer` + `x-user-access-token`）。

处理顺序：原始事件 → 去重（10 分钟）→ 过滤自己发出的消息（`BotOptions::handle_self=true` 时放行，但跳过程序自己发出的回复）→ 你注册的中间件（如内置的 `guards::*`）→ `hear` 路由 / `fallback` → 以本人身份回复（带幂等键 `uuid`，同一事件重复投递不会重发；服务端返回 “Request is repeated” 视为已发送）。

本人 openDingTalkId 通过通讯录搜索本人 userId 获得；探测不到时 `start()` **拒绝启动**（`handle_self=true` 时只发出 `Error` 事件），避免误回自己的消息。

## 用自己的账号测试

`examples/` 下的示例只在和自己的单聊里操作，不会发给别人。`send_test` 和 `quickstart` 可以加 `-- --dry-run` 只看参数：

- `cargo run --example send_test`：发送文本、图片、文件，详见 [docs/guide/sending.md](docs/guide/sending.md)
- `cargo run --example quote_test` / `react_test`：引用回复、表情回应
- `cargo run --example quickstart -- --dry-run`：一个最小的自动回复程序（中间件 + 路由），可以照着写自己的
## 作为库使用

```rust
use dingtalk_bot::guards::{self, RateLimit};
use dingtalk_bot::{BotOptions, DingTalkBot, ListenSpec};
use regex::Regex;

let bot = DingTalkBot::new(BotOptions { dry_run: true, log_dir: Some("logs".into()), ..Default::default() });
bot.middleware(guards::direct_only());
bot.middleware(guards::rate_limit(RateLimit { cooldown_seconds: 30, max_per_hour: 40 }));
bot.hear(Regex::new(r"^查(.+)")?, |msg| async move { msg.reply(&format!("查 {}", msg.cap(1))).await; });
bot.fallback(|msg| async move { msg.reply("稍后回复").await; });
bot.start().await?;                          // 校验登录 + 探测本人 openDingTalkId
bot.listen(ListenSpec::new("all-direct"));   // 可多次调用，共用一条长连接
// ...
bot.stop().await;                            // 取消订阅
```

完整示例：`cargo run --example quickstart -- --dry-run`。加 `--include-self` 会连自己发的消息也处理（对应 `BotOptions::handle_self = true`）。

`handle_self` 开启后，本程序发出的内容会记 2 分钟指纹，回流的相同内容按 `self-echo` 跳过，所以不会自己回自己；自己在单聊里发的消息，回复会发回这个会话，而不是发给自己。

只想用底层能力（不要 bot 框架）：

```rust
let dt = dingtalk_bot::DingTalk::new(None, None, std::time::Duration::from_secs(30));
let me = dt.whoami().await?;
let v = dt.call_tool("contact", "get_current_user_profile", serde_json::Value::Null).await?;
```

**Message**：字段 `text`、`sender`、`sender_id`、`conversation_id`、`message_id`、`is_group`、`is_self`、`quoted`、`forwarded`、`raw`；方法 `reply`、`reply_markdown`、`quote`（引用回复）、`react`、`unreact`、`mark_read`、`forward_to`、`cap(i)`、`skip(reason)`。

**DingTalkBot**（目标 `Target::OpenDingTalkId / UserId / Group / UserQuery / ChatQuery`），返回 `ApiResult { ok, data, error, error_code, dry_run, already_sent, tool, arguments }`：

| 方法 | MCP 工具 |
|---|---|
| `send_text` / `send_markdown` / `send_image` / `send_image_by_id` / `send_contact_card` | `chat/send_personal_message`（text / markdown / image / profile）；`send_image` 传本地图片路径，`send_image_by_id` 传已有 mediaId；`send_image` 和 markdown 里的本地图片先经 `dingtalk-file/upload_media` 上传（markdown ≤9 张，>2MiB 自动压缩） |
| `send_file` | `im/init_conversation_file_upload` → HTTP PUT → `im/commit_conversation_file_upload` → `send_personal_message`（file） |
| `send_group_invite` / `send_card` | `im/share_group_invite_url` / `im/create_and_send_a2ui_card` |
| `send_stream_card` / `update_stream_card` | `im/create_and_send_card` → `im/update_streaming_card`（自动拼 atTag、校验更新是否生效） |
| `send_to_name` / `send_to_group_name` / `broadcast` | 先解析姓名 / 群名，再 `send_personal_message` |
| `send_as_bot`（文本 / markdown / 图片 URL / 本地文件）/ `send_webhook` | `bot/send_robot_group_message`、`bot/batch_send_robot_msg_to_users` / `bot/send_message_by_custom_robot` |
| `reply`（引用；`in_thread` / `create_thread` 话题回复；`open_dingtalk_id` 单聊引用） | `im/list_messages_by_ids` →（`im/convert_message_to_thread`）→ `chat/send_personal_message` |
| `SendOptions.wait_delivery` | 轮询 `im/query_message_send_status`（≤8 次 / 2 秒），返回送达状态与 openMessageId |
| `recall` / `forward` / `add_reaction` / `remove_reaction` / `mark_read` | `im/recall_message` / `im/forward_message` / `im/add_emoji_reaction` / `im/remove_emoji_reaction` / `im/mark_message_read` |
| `get_messages` | `chat/list_conversation_message_v2`、`chat/list_individual_chat_message`：时间范围、升降序、自动翻页（毫秒游标续页、防停滞）、`max_items`、发送人过滤、reaction / 话题补查、资源下载 |
| `get_messages_by_ids` / `get_messages_by_ids_with` | `im/list_messages_by_ids`（无效 ID 二分隔离）+ 话题回复 / reaction 补查 |
| `search_messages` / `list_at_me_messages` | `im/search_messages`（自动翻页、姓名 / 群名解析、`list_messages_by_ids` 详情补全、reaction / 话题补查、has_reactions 过滤）/ `chat/search_at_me_message`（自动翻页、max_items） |
| `list_thread_replies` | `chat/list_topic_replies`（自动翻页、正序、reaction 补查） |
| `flag_messages` / `unflag_messages` / `list_flagged_messages` | `im/add_message_favorite` / `im/remove_message_favorite` / `im/list_message_favorites`（自动翻页 + 详情 / reaction / 话题补查） |
| `download_resource` | `im/get_resource_download_url` 或 `drive/download_file` → HTTPS 下载（校验资源属于消息、只写工作目录内、默认不覆盖、可分段续传） |
| 读取类的 `download: DownloadTo` | 自动识别消息里的图片 / 文件并批量下载，结果挂在 `resourceDownloads` |
| `list_unread_chats` / `list_recent_conversations` / `list_chats` / `list_my_groups` / `get_conversation_info` / `list_group_members` / `list_top_conversations` | `chat/unread_message_conversation_list` / `chat/search_messages_by_time_range`（自动翻页、按会话聚合、总超时）/ `im/list_all_conversations`（自动翻页、类型过滤、排序）/ `im/list_my_groups_pagination`（自动翻页、类型过滤、max_items）/ `chat/get_conversation_info` / `chat/get_group_members` + `bot/list_group_bots` / `chat/list_top_conversations`（+ 逐个详情） |
| `set_conversation_top` / `create_group`（含 `bots`）/ `add_bot_to_group` / `rename_group` | `im/set_top_conversation` / `im/create_group_conversation` + `bot/add_robot_to_group` / `chat/update_group_name` |
| `list_events` / `list_event_subscriptions` / `cancel_event_subscription` | 内置事件目录（75 个，与 dws 一致）+ `GET /dws/event/catalog` / `GET /dws/event/sublist`（状态 / 事件 / ID 过滤）/ `POST /dws/subscription/cancel` |
| `read(product, tool, args)` / `call_tool_write(label, product, tool, args)` | 任意 MCP 工具；后者受 `dry_run` 控制并写日志 |

内置中间件 `guards`：`direct_only`、`allow_groups`、`allow_senders`、`block_senders`、`block_name_keywords`、`quiet_hours`、`rate_limit`。

其他产品（通讯录、日历、待办、文档、AI 表格等）的方法按产品分组，方法名是“动词_名词”：

```rust
bot.contact().search_users("张三").await;
bot.todo().list_comments(&task_id, None, None).await;
bot.wiki().delete_node(&space_id, &node_id).await;
```

全部方法和改名前的旧名见 [docs/reference/methods.md](docs/reference/methods.md)。

### 与 dws-bot 的 API 差异

- `BotOptions` 去掉 `dws_path` / `long_timeout`，新增 `config_dir`、`subscription_state_file`；`cwd` 是本地文件、图片、下载的根目录（只能访问它里面的相对路径）。`stop()`、`ListenerHandle::stop()` 变成 `async`。
- `RunResult` 改名 `ApiResult`，没有 `stdout` / `stderr` / `args`，改为 `tool` / `arguments`。读取类结果不完整时 `ok=false`，已拿到的数据仍在 `data`（`failures` / `stopReason` 说明原因），和 dws 打印结果后非零退出一致。
- `run(args)` / `write(args)` 换成 `read(product, tool, args)` / `call_tool_write(..)`。
- dws-bot 的全部方法都已原生实现。dws 的 `--page-token` 历史游标（dws 自己编码的 token）没有照搬；续页请用返回里的 `nextPage.time` / `nextCursor`。

## 测试

```bat
:: 离线测试，不联网
cargo test
```

## 停止与清理

- `bot.stop().await` 会取消本进程创建的订阅，并释放 `BotOptions::lock_file`（配了的话）。
- 配了 `BotOptions::subscription_state_file` 时，进程被强杀后遗留的订阅会在下次第一次 `listen` / `consume` 时取消。
- 也可以 `bot.list_event_subscriptions()` 查订阅、`bot.cancel_event_subscription(Some(id))` 取消。

## 常见问题

| 现象 | 处理 |
|---|---|
| 启动报「未登录」 | `dingtalk-bot login` |
| 登录报「组织未开放钉钉 CLI 访问」 | 组织管理员在钉钉开放平台开启 CLI 访问 |
| 报「已有实例在运行」 | 另一个实例持有 `BotOptions::lock_file`；确认进程已退出后再启动 |
| 收不到事件 | 用 `bot.on` 看 `BotEvent::Listener` 的 `stream` 是否 `ready`；`dingtalk-bot status` 确认组织是你要的那个 |
| 发送失败 | 看 `ApiResult.error`，或日志 `dir=fail` 的 error；先用 `BotOptions::dry_run` 看 `arguments` |
| 和 dws 同时监听 | 两边各有自己的订阅，可以并存；但不要两个程序都自动回复同一批消息 |

## 边界

- 能收到：你账号的全部单聊；开了 `all-group` 则是你所在所有群的消息。
- 回复身份是你本人，**别人看不出是自动的**。写自动回复时务必加上白名单、静默时段、限流等中间件，避免对老板、客户乱回。
- 依赖钉钉开放的 MCP 网关与个人事件接口；协议是从 dws 源码移植的，服务端改协议时需要同步更新。
- 不是官方「机器人」产品：没有机器人资料卡，本质是程序代你收发。
