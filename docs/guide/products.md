# 其他钉钉产品

消息、群聊和事件之外，dws 其他产品的快捷命令都移植到了 `src/products/` 下。方法按产品分组：先用 `DingTalkBot` 上的产品入口（例如 `bot.contact()`）拿到分组，再调用组内的方法。方法名是“动词_名词”。

```rust
// 通讯录：我是谁
let me = bot.contact().get_my_profile().await;

// 通讯录：按关键词找人
let users = bot.contact().search_users("张三").await;

// 待办：今天到期的
let todos = bot.todo().list_due_today(None).await;

// 待办：按姓名指派，截止时间是 RFC3339，可省略
bot.todo().assign_task("张三", "整理周报", Some("2025-01-10T18:00:00+08:00")).await;

// 知识库：删除节点
bot.wiki().delete_node(&space_id, &node_id).await;
```

产品入口返回的分组对象很轻，只持有一个 `&DingTalkBot` 引用，每次调用时现取即可。它也能直接使用 `DingTalkBot` 的全部方法。

方法的选项结构体不在 crate 根导出，从对应模块引入：

```rust
use dingtalk_bot::products::calendar::CalendarEventListOptions;

// 省略时间时默认今天（东八区）
let events = bot.calendar().list_events(CalendarEventListOptions::default()).await;
```

## 产品入口

| 产品 | 入口 | 选项结构体所在模块 |
|---|---|---|
| 通讯录 | `bot.contact()` | `products::contact` |
| 日历 | `bot.calendar()` | `products::calendar`、`calendar_smart` |
| 待办 | `bot.todo()` | `products::todo` |
| 文档 | `bot.doc()` | `products::doc` |
| 钉盘 | `bot.drive()` | `products::drive` |
| 知识库 | `bot.wiki()` | `products::wiki` |
| 邮箱 | `bot.mail()` | `products::mail` |
| 审批 | `bot.oa()` | `products::oa` |
| 日志 | `bot.report()` | `products::report` |
| 考勤 | `bot.attendance()` | `products::attendance` |
| AI 表格 | `bot.aitable()` | `products::aitable_base`、`aitable_record`、`aitable_view`、`aitable_dash`、`aitable_misc`、`aitable_smart` |
| AI 听记 | `bot.minutes()` | `products::minutes` |
| 电子表格 | `bot.sheet()` | `products::sheet` |
| 白板 | `bot.whiteboard()` | `products::whiteboard` |
| AI 搜索 | `bot.aisearch()` | `products::aisearch` |
| DING | `bot.ding()` | `products::ding` |
| 目标 | `bot.agoal()` | `products::agoal` |
| 人才档案 | `bot.hrbrain()` | `products::hrbrain` |
| 开发者应用 | `bot.devapp()` | `products::devapp` |
| 开发文档 | `bot.devdoc()` | `products::devdoc` |
| 直播 | `bot.live()` | `products::live` |
| 授权 | `bot.pat()` | `products::pat` |

全部方法见[方法对照表](../reference/methods)。每个方法的文档注释里写了对应的 dws 命令，用 `cargo doc --open` 也可以浏览。

## 命名规则

方法名是“动词_名词”，例如 `get_filter`、`delete_node`、`list_comments`。列表和搜索类的名词用复数。

dws 的同一个功能常有两种命令：一种是原子命令（直接对应一个 MCP 工具，如 `dws todo task create`），一种是快捷命令（`+xxx`，会做参数解析、读回校验等）。两者都保留，用后缀区分：

| 后缀 | 含义 | 例子 |
|---|---|---|
| 无 | 首选用法，通常对应快捷命令 | `todo().create_task` |
| `_atomic` | 原子命令，原样调用 MCP 工具 | `todo().create_task_atomic` |
| `_verified` | 写入后读回核对 | `wiki().create_node_verified` |
| `_strict` | 严格读取：分页读全、校验返回的 ID | `wiki().list_spaces_strict` |
| `_raw` | 返回服务端原始响应 | `aitable().get_view_raw` |
| `_projected` | 投影成精简字段 | `calendar().list_attendees_projected` |

批量操作用 `batch_` 开头，例如 `mail().batch_move_mails`、`aitable().batch_create_records`。

## 验证状态

`products/` 下的接口都有离线测试（`tests/product_<产品>.rs`，用假的 `ToolCaller` 核对发出的工具名和参数），但**还没有在真实账号上跑过**。写操作建议先开 `dry_run` 看 `arguments`。
