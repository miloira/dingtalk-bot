# 核心概念

## DingTalkBot 的生命周期

| 方法 | 作用 |
|---|---|
| `DingTalkBot::new(opts)` | 创建实例，此时不联网 |
| `start().await` | 获取单实例锁（配了 `lock_file` 时）、校验登录态、获取本人信息、探测本人 openDingTalkId。监听前必须调用 |
| `listen(spec)` | 开始一个监听，可以多次调用，所有监听共用一条长连接。第一次调用时建立长连接，并清理上次异常退出遗留的订阅（配了 `subscription_state_file` 时） |
| `stop().await` | 停止所有监听、取消订阅、释放锁，并等待已排队的日志写入文件 |
| `flush_logs()` | 等已排队的日志写入文件（最多 2 秒）。日志由后台线程写入，进程直接 `exit` 前可以手动调用 |
| `user()` | 当前登录用户：`user_id`、`name`、`corp_id`、`corp_name` |
| `self_open_id()` | 本人的 openDingTalkId |
| `options()` | 当前的 `BotOptions` |

`DingTalkBot` 可以 clone。它内部是 `Arc`，clone 开销很小，所有 clone 共享同一份状态，可以直接传进各个 handler。

## BotOptions

| 字段 | 默认值 | 说明 |
|---|---|---|
| `config_dir` | 与 dws 共用 | 登录态目录 |
| `profile` | 无 | 多组织时的账号选择器 `corpId` 或 `corpId:userId` |
| `dry_run` | `false` | `true` 时写操作只记日志、不执行 |
| `ai_tag` | `false` | 消息是否带 AI 角标 |
| `log_dir` | 无 | 设置后把收发记录写到 `<log_dir>/YYYY-MM-DD.jsonl` |
| `log_content` | `true` | 日志是否记录正文 |
| `lock_file` | 无 | 设置后启用单实例锁 |
| `subscription_state_file` | 无 | 记录本进程创建的订阅，下次启动时清理异常退出遗留的订阅 |
| `handle_self` | `false` | 自己发出的消息是否也进处理链 |
| `max_restarts` | 5 | 建订阅 / 长连接连续失败的最大重试次数 |
| `timeout` | 30 秒 | 单次 MCP 调用超时 |
| `cwd` | 进程当前目录 | 工作目录。发送本地文件、图片和下载资源时，路径都相对它，且不能越出它 |
| `max_concurrency` | 16 | 监听收到的消息最多同时处理多少条，超出的按到达顺序排队；0 表示不限 |

一个适合长期运行的配置：

```rust
let bot = DingTalkBot::new(BotOptions {
    log_dir: Some("logs".into()),
    lock_file: Some(".bot.lock".into()),
    subscription_state_file: Some(".bot.subscriptions.json".into()),
    ..Default::default()
});
```

## 发送目标 Target

所有发送方法的第一个参数是 `Target`：

| 写法 | 含义 |
|---|---|
| `Target::OpenDingTalkId(id)` | 单聊，对方的 openDingTalkId |
| `Target::UserId(id)` | 单聊，对方的 userId（staffId） |
| `Target::Group(cid)` | 群聊，群的 openConversationId |
| `Target::UserQuery(name)` | 单聊，按姓名查找，必须只匹配到一个人 |
| `Target::ChatQuery(name)` | 群聊，按群名查找，必须只匹配到一个群 |

发给自己（测试时最常用）：

```rust
let me = Target::OpenDingTalkId(bot.self_open_id().unwrap());
```

## 返回值

发送、读取、管理类方法都返回 `ApiResult`，不返回 `Result`，失败信息都在 `ApiResult` 里。只有 `start()` 返回 `anyhow::Result`。字段说明见[返回值、dry-run 与日志](./results)。
