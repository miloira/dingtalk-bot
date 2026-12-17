# 与 dws 功能对比

本文列出钉钉 Workspace CLI（dws）的快捷命令有哪些已经移植到 dingtalk-bot、还缺哪些。

- 对比的 dws 版本：[dingtalk-workspace-cli](https://github.com/DingTalk-Real-AI/dingtalk-workspace-cli) main 分支，提交 `02d0a18`。
- 统计方法：dws 的快捷命令（`+xxx`）声明在 `internal/shortcut/<产品>/` 和 `internal/shortcut/smart/`（跨产品的组合命令，按它声明的 `Service` 归到对应产品）。逐条在 dingtalk-bot 源码里找对应实现。
- 不计入：dws 的内部辅助目录（`targetresolver`、`docresolver`、`usage` 等），以及 dws 按 MCP 元数据自动生成的原子命令。原子命令在 dingtalk-bot 里可以用 `read` / `call_tool_write` 直接调用。
- 更新时间：2026-12-16。

## 总览

dws 共 562 个快捷命令，dingtalk-bot 已全部实现。

| 产品 | dws 命令数 | 已实现 | 缺 | dingtalk-bot 模块 |
|---|---|---|---|---|
| 登录 `auth` | — | ✅ | | `dingtalk::login` / `auth`，`dingtalk-bot login` / `status` / `logout` |
| 消息与群聊 `chat` | 107 | 107 | 0 | `bot.rs`、`send.rs`、`api.rs`、`history/`、`im_ext.rs` |
| 事件 `event` | 9 个子命令 | 9 | 0 | `event_ext.rs`、`dingtalk/event.rs` |
| AI 表格 `aitable` | 124 | 124 | 0 | `products/aitable_base`、`aitable_record`、`aitable_view`、`aitable_dash`、`aitable_misc`、`aitable_smart.rs` |
| 考勤 `attendance` | 38 | 38 | 0 | `products/attendance.rs` |
| 日历 `calendar` | 29 | 29 | 0 | `products/calendar.rs`、`calendar_smart.rs` |
| 开发者应用 `devapp` | 30 | 30 | 0 | `products/devapp/` |
| 文档 `doc` | 48 | 48 | 0 | `products/doc/` |
| 钉盘 `drive` | 27 | 27 | 0 | `products/drive/` |
| 知识库 `wiki` | 20 | 20 | 0 | `products/wiki.rs` |
| 邮箱 `mail` | 18 | 18 | 0 | `products/mail.rs` |
| 审批 `oa` | 10 | 10 | 0 | `products/oa.rs` |
| 日志 `report` | 6 | 6 | 0 | `products/report.rs` |
| 人才档案 `hrbrain` | 11 | 11 | 0 | `products/hrbrain.rs` |
| DING `ding` | 5 | 5 | 0 | `products/ding.rs` |
| 目标 `agoal` | 5 | 5 | 0 | `products/agoal.rs` |
| 白板 `whiteboard` | 4 | 4 | 0 | `products/whiteboard/` |
| AI 搜索 `aisearch` | 3 | 3 | 0 | `products/aisearch.rs` |
| 电子表格 `sheet` | 2 | 2 | 0 | `products/sheet/` |
| 授权 `pat` | 2 | 2 | 0 | `products/pat.rs` |
| 开发文档 `devdoc` | 1 | 1 | 0 | `products/devdoc.rs` |
| 直播 `live` | 1 | 1 | 0 | `products/live.rs` |
| 通讯录 `contact` | 22 | 22 | 0 | `products/contact.rs` |
| AI 听记 `minutes` | 30 | 30 | 0 | `products/minutes.rs`、`minutes/` |
| 待办 `todo` | 19 | 19 | 0 | `products/todo.rs` |
| **合计** | **562** | **562** | **0** | |

消息、群聊和事件的方法直接挂在 `DingTalkBot` 上；其他产品的方法按产品分组，例如 `bot.contact().search_users(..)`。方法注释里写了对应的 dws 命令，完整清单见[方法对照表](./methods)。

## AI 表格搭建计划 build-plan

| dws 命令 | dingtalk-bot |
|---|---|
| `aitable +build-plan` | `aitable().run_build_plan(AitableBuildPlanOptions { plan, checkpoint, resume, timeout })` |
| `aitable +build-plan-verify` | `aitable().verify_build_plan(...)`，只读，不执行尚未执行的步骤 |

实现在 `products/aitable_base/build_plan.rs`。计划格式、`$ref` 引用、`fieldBindings`、图表模板展开、计划摘要、检查点字段都与 dws 一致，检查点可以用 `aitable().summarize_task_report` 汇总。和 dws 的差异：

- 计划和检查点路径限制在 `BotOptions::cwd` 内。
- 检查点锁是 `<检查点>.lock` 文件里的进程号，持有进程退出后可以接管；dws 用操作系统文件锁。
- dingtalk-bot 的错误不带“请求是否已发出”的标记：写入返回参数校验或鉴权错误时按“未发出”处理，其余错误按“结果未知”处理。dws 从结构化错误详情里恢复仪表盘 / 图表候选 ID 的逻辑没有移植，这类情况会停在 unknown，需要人工核对后再续验。
## smart 组合命令

dws `internal/shortcut/smart/` 里按姓名、按“我”组合已有接口的命令，对应方法如下：

| dws 命令 | dingtalk-bot |
|---|---|
| `contact +me` / `+lookup` / `+by-mobile` | `contact().get_my_profile` / `contact().lookup_user` / `contact().lookup_user_by_mobile` |
| `contact +org` / `+team` | `contact().get_user_main_dept` / `contact().list_user_team_members` |
| `contact +resolve-dept` / `+dept-members` | `contact().resolve_dept` / `contact().list_dept_members_by_name` |
| `todo +assign` / `+assign-multi` / `+remind` | `todo().assign_task` / `todo().assign_task_to_many` / `todo().create_self_reminder` |
| `todo +todo-done` | `todo().complete_task_by_title` |
| `todo +created-todos` / `+get-related-tasks` / `+due-today` / `+overdue` | `todo().list_created_tasks` / `todo().list_related_tasks` / `todo().list_due_today` / `todo().list_overdue` |
| `todo +upload-attachment` | `todo().upload_attachment`（dws 只提示改用原子命令；这里直接走同一上传流程） |
| `minutes +latest` / `+minutes-search` | `minutes().get_latest_minutes` / `minutes().search_my_minutes` |
| `minutes +transcript` / `+action-items` | `minutes().get_transcript` / `minutes().get_action_items` |
| `minutes +replace-batch` | `minutes().batch_replace_text`（先预检全部原文，逐条写入并读回核对，默认首错即停） |
| `aitable +resolve-base` / `+resolve-table` | `aitable().resolve_base` / `aitable().resolve_table` |
| `aitable +list-tables` / `+find-record` / `+record-share-links` | `aitable().list_tables` / `aitable().find_record` / `aitable().get_record_share_links` |

## 消息与群聊 chat

基础收发在 `bot.rs`、`send.rs`、`api.rs`、`history/`，其余在 `im_ext.rs`。

### 消息

| dws 命令 | dingtalk-bot |
|---|---|
| `+messages-send` | `send_text` / `send_markdown` / `send_image` / `send_image_by_id` / `send_file` / `send_contact_card` / `send_card` / `send_group_invite` |
| `+dm` / `+send-to-group` / `+broadcast` | `send_to_name` / `send_to_group_name` / `broadcast` |
| `+messages-send-card` / `+messages-update-card` | `send_stream_card` / `update_stream_card` |
| `+messages-send-by-bot` / `+messages-batch-send-by-bot` / `+messages-send-by-webhook` | `send_as_bot` / `send_webhook` |
| `+messages-reply` | `reply`（个人引用、话题回复、单聊引用）；`reply_as_bot`（机器人群引用） |
| `+messages-edit` | `edit_message` |
| `+messages-recall` | `recall` / `recall_many` |
| `+messages-recall-by-bot` / `+messages-batch-recall-by-bot` | `recall_as_bot` / `recall_as_bot_direct` |
| `+messages-forward` / `+messages-combine-forward` / `+messages-forward-topic` | `forward` / `combine_forward` / `forward_topic` |
| `+messages-add-emoji` / `+messages-remove-emoji` | `add_reaction` / `remove_reaction` |
| `+messages-create-text-emotion` / `+messages-add-text-emotion` / `+messages-remove-text-emotion` | `create_text_emotion` / `add_text_emotion` / `remove_text_emotion` |
| `+messages-set-pin` / `+messages-unset-pin` / `+messages-list-pin` | `pin_message` / `unpin_message` / `list_pins` |
| `+messages-set-top` / `+messages-unset-top` | `top_message` / `untop_message` |
| `+messages-read-status` / `+message-read-users` | `get_read_status` |
| `+messages-query-send-status` / `+messages-send-status` | `get_message_send_status`；发送时也可以用 `SendOptions::wait_delivery` |
| `+chat-messages` / `+messages-list` / `+messages-list-direct` | `get_messages` |
| `+messages-mget` | `get_messages_by_ids` / `get_messages_by_ids_with` |
| `+search-msg` / `+at-me` / `+thread-replies` | `search_messages` / `list_at_me_messages` / `list_thread_replies` |
| `+messages-resource-download` / `+messages-resources-download` | `download_resource`，以及读取类方法的 `download` 选项 |
| `+messages-resource-url` / `+messages-resource-folder` | `get_resource_url` / `get_resource_folder` |
| `+flag-create` / `+flag-cancel` / `+flag-list` | `flag_messages` / `unflag_messages` / `list_flagged_messages` |

### 会话

| dws 命令 | dingtalk-bot |
|---|---|
| `+unread-chats` / `+messages-list-unread-conversations` | `list_unread_chats` |
| `+recent-conversations` / `+active-conversations` | `list_recent_conversations` |
| `+chat-list` / `+conversation-list` | `list_chats` |
| `+conversation-list-top` | `list_top_conversations` |
| `+conversation-set-top` / `+feed-shortcut-create` / `+feed-shortcut-remove` | `set_conversation_top` |
| `+conversation-info` | `get_conversation_info` |
| `+conversation-mark-read` / `+conversation-mark-unread` | `mark_read` / `mark_unread` |
| `+conversation-clear-red-point` / `+conversation-clear-all-red-point` | `clear_red_point` / `clear_all_red_points` |
| `+conversation-clear-messages` | `clear_messages`（不可逆） |
| `+conversation-hide` | `hide_conversation` |
| `+conversation-mute` / `+conversation-mute-at-all` / `+conversation-mute-red-envelope` | `mute_conversation` / `mute_at_all` / `mute_red_envelope` |
| `+category-list` / `+feed-group-list` | `list_categories` |
| `+category-list-conversations` / `+feed-group-list-item` / `+feed-group-query-item` | `list_category_conversations` / `query_category` |
| `+category-create` / `+category-rename` / `+category-delete` | `create_category` / `rename_category` / `delete_category` |
| `+category-add-conversation` / `+category-remove-conversation` | `add_conversation_to_category` / `remove_conversation_from_category` |

### 群

| dws 命令 | dingtalk-bot |
|---|---|
| `+my-groups` / `+chat-list-all` / `+chat-list-mine` | `list_my_groups` / `list_my_chats` |
| `+chat-search` / `+chat-group-search` | `search_groups` |
| `+chat-get-by-id` | `get_group_by_id` |
| `+chat-members-list` / `+group-members` / `+chat-members-get` | `list_group_members` / `get_group_members` |
| `+chat-create` / `+chat-update` | `create_group` / `rename_group` |
| `+chat-invite-url` | `get_group_invite_url` |
| `+chat-quit` / `+chat-dismiss` / `+chat-transfer-owner` | `quit_group` / `dismiss_group`（不可逆）/ `transfer_group_owner` |
| `+chat-set-admin` / `+chat-mute` / `+chat-mute-member` | `set_group_admin` / `mute_group` / `mute_group_members` |
| `+chat-update-icon` / `+chat-update-nick` / `+chat-update-alias` | `update_group_icon` / `update_group_nick` / `update_group_alias` |
| `+chat-update-settings` / `+chat-set-history` | `update_group_settings` / `set_group_history` |
| `+chat-list-join-requests` / `+chat-audit-join` / `+chat-batch-audit-join` | `list_join_requests` / `audit_join_request` / `batch_audit_join_requests` |
| `+chat-role-*`（7 个） | `list_group_roles` / `add_group_role` / `update_group_role` / `remove_group_role` / `query_user_group_roles` / `set_user_group_role` / `remove_user_group_role` |
| `+chat-bots` / `+chat-add-bot` / `+chat-remove-bot` | `list_group_bots` / `add_bot_to_group` / `remove_bot_from_group` |
| `+bot-search` / `+bot-find` | `search_my_bots` / `find_bot` |

`+messages-send` 里不常用的 `xpn-content`、`biz-card-id`、`request-id` 没有单独封装，需要时用 `call_tool_write` 直接调 `chat/send_personal_message`。

## 事件 event

| dws 命令 | dingtalk-bot |
|---|---|
| `event +listen-im` | `listen(ListenSpec)`，收到的消息进处理链 |
| `event consume [event_key...]` | `consume(ConsumeSpec)`，事件以 `BotEvent::Consumed` 发出，不进处理链 |
| `event +listen-meeting-invited` / `event +listen-yida` | `listen_meeting_invited()` / `listen_yida()` |
| `event list` / `event status` / `event stop` | `list_events` / `list_event_subscriptions` / `cancel_event_subscription` |
| `event schema <event_key>` | `get_event_schema` |
| `event send` | `send_app_event`（企业自建应用凭证） |

和 dws 的差异：

- **扁平投影**：IM 消息 / 已读 / 撤回 / 表情、会议、日程变化投影成稳定的顶层字段。审批、待办、宜搭、AI 表格、文档、好友、听记、群成员变化、互动卡片、应用事件保留原始 `payload`，没有做 dws 那样的细分字段整理。
- **没移植的 consume 选项**：`--ttl`、`--name`、`--ephemeral`、`--subscribe-id`、`--preflight-base-id`、`--debug-raw-events`；以及输出到目录、条数和时长上限这类命令行选项（库里用 `on` 回调和 `ListenerHandle::stop` 代替）。
- **`event send` 的凭证**：只读参数或环境变量 `DWS_CLIENT_ID` / `DWS_CLIENT_SECRET`，不读 dws 的本机应用配置，只支持正式环境。

## 测试与验证状态

- 离线测试：`cargo test` 共 751 个，全部通过（smart 组合命令在 `tests/product_smart.rs`，搭建计划在 `tests/product_build_plan.rs`）。每个产品在 `tests/product_<产品>.rs` 里有一组，用假的 `ToolCaller` 核对发出的工具名和参数。
- 真实账号验证：只对 chat 和 event 做过（`examples/send_test.rs`、`quote_test.rs`、`react_test.rs`、`port_check.rs`），覆盖发送、引用、表情和一批只读接口，以及 `consume` 建立和取消订阅。`products/` 下的产品接口还没有在真实账号上跑过。

## 建议的后续工作

对 `products/` 写一个只读的真实账号冒烟测试，类似 `examples/port_check.rs`。目前 `products/` 下的接口都只做过离线测试。
