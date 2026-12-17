# 其他钉钉产品

消息、群聊和事件之外，dws 其他产品的快捷命令都移植到了 `src/products/` 下。每个子模块对应 dws 的 `internal/shortcut/<产品>`，以 `DingTalkBot` 方法的形式提供，方法名带产品前缀。

```rust
// 通讯录：我是谁
let me = bot.contact_me().await;

// 通讯录：按关键词找人
let users = bot.contact_search_user("张三").await;

// 待办：今天到期的
let todos = bot.todo_due_today(None).await;

// 待办：按姓名指派
// 待办：按姓名指派，截止时间是 RFC3339，可省略
bot.todo_assign("张三", "整理周报", Some("2025-01-10T18:00:00+08:00")).await;
```

方法的选项结构体不在 crate 根导出，从对应模块引入：

```rust
use dingtalk_bot::products::calendar::CalendarEventListOptions;

// 省略时间时默认今天（东八区）
let events = bot.calendar_event_list(CalendarEventListOptions::default()).await;
```

## 产品与模块

| 产品 | 方法前缀 | 模块 |
|---|---|---|
| 通讯录 | `contact_` | `products::contact` |
| 日历 | `calendar_` | `products::calendar`、`calendar_smart` |
| 待办 | `todo_` | `products::todo` |
| 文档 | `doc_` | `products::doc` |
| 钉盘 | `drive_` | `products::drive` |
| 知识库 | `wiki_` | `products::wiki` |
| 邮箱 | `mail_` | `products::mail` |
| 审批 | `oa_` | `products::oa` |
| 日志 | `report_` | `products::report` |
| 考勤 | `attendance_` | `products::attendance` |
| AI 表格 | `aitable_` | `products::aitable_base`、`aitable_record`、`aitable_view`、`aitable_dash`、`aitable_misc`、`aitable_smart` |
| AI 听记 | `minutes_` | `products::minutes` |
| 电子表格 | `sheet_` | `products::sheet` |
| 白板 | `whiteboard_` | `products::whiteboard` |
| AI 搜索 | `aisearch_` | `products::aisearch` |
| DING | `ding_` | `products::ding` |
| 目标 | `agoal_` | `products::agoal` |
| 人才档案 | `hrbrain_` | `products::hrbrain` |
| 开发者应用 | `devapp_` | `products::devapp` |
| 开发文档 | `devdoc_` | `products::devdoc` |
| 直播 | `live_` | `products::live` |
| 授权 | `pat_` | `products::pat` |

每个方法的文档注释里写了对应的 dws 命令，例如 `contact_search_user` 的注释是“按关键词搜索通讯录用户（dws `contact +search-user`；也覆盖 `contact user search`）”。用 `cargo doc --open` 可以浏览全部方法。按 dws 命令查对应方法，见[与 dws 功能对比](../reference/porting)。

## 验证状态

`products/` 下的接口都有离线测试（`tests/product_<产品>.rs`，用假的 `ToolCaller` 核对发出的工具名和参数），但**还没有在真实账号上跑过**。写操作建议先开 `dry_run` 看 `arguments`。
