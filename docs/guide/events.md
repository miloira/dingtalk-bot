# 事件订阅

`listen` 只收 IM 消息，收到的消息进处理链。审批、待办、日程、会议、宜搭、文档、好友、群成员变化、应用事件等用 `consume` 接收。

## 接收非消息事件 consume

`consume` 收到的事件以 `BotEvent::Consumed` 发出，不进处理链，不会触发自动回复：

```rust
use dingtalk_bot::{BotEvent, ConsumeSpec, RuleOptions};

bot.on(|ev| {
    if let BotEvent::Consumed(e) = ev {
        println!("[{}] {} {}", e.label, e.event_type, e.record);
    }
});

let mut spec = ConsumeSpec::new(["user_todo_task_create", "user_oa_approval_task_created"]);
spec.rule = RuleOptions { role_types: vec!["executor".into()], ..Default::default() };
let handle = bot.consume(spec);   // 与 listen 共用一条长连接
// handle.stop().await;           // 单独取消
```

两个常用组合：

- `listen_meeting_invited()`：会议邀请
- `listen_yida()`：宜搭事件

`get_event_schema(key, None)` 可以查某个事件会输出哪些字段。

### 事件记录的格式

IM 消息、已读、撤回、表情，以及会议、日程变化会投影成稳定的顶层字段。审批、待办、宜搭、AI 表格、文档、好友、听记、群成员变化、互动卡片、应用事件保留原始 `payload`，没有做 dws 那样的细分字段整理。

## 管理订阅

| 方法 | 作用 | 接口 |
|---|---|---|
| `list_events(EventListOptions)` | 可订阅的事件目录（内置 75 个，与 dws 一致），可按类别、关键词过滤 | `GET /dws/event/catalog` |
| `list_event_subscriptions(EventStatusOptions)` | 当前账号的订阅，可按状态、事件、订阅 ID 过滤 | `GET /dws/event/sublist` |
| `cancel_event_subscription(Some(id))` | 取消一个订阅 | `POST /dws/subscription/cancel` |
| `send_app_event(AppEventSend)` | 发送应用事件，需要企业自建应用凭证 | |

`send_app_event` 只从参数或环境变量 `DWS_CLIENT_ID` / `DWS_CLIENT_SECRET` 读取凭证，不读 dws 的本机应用配置，只支持正式环境。

## 停止与清理

- `bot.stop().await` 会取消本进程创建的订阅，并释放 `BotOptions::lock_file`（配了的话）。
- 配了 `BotOptions::subscription_state_file` 时，进程被强杀后遗留的订阅会在下次第一次 `listen` / `consume` 时取消。
- 没有配 `subscription_state_file` 时，可以用 `list_event_subscriptions` 查出遗留的订阅，再用 `cancel_event_subscription` 取消。

## 没有移植的 dws 选项

`consume` 没有 dws 的 `--ttl`、`--name`、`--ephemeral`、`--subscribe-id`、`--preflight-base-id`、`--debug-raw-events`，也没有输出到目录、条数和时长上限这类命令行选项。库里用 `on` 回调和 `ListenerHandle::stop` 代替。
