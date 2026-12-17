# 会话与群管理

| 方法 | 作用 | MCP 工具 |
|---|---|---|
| `list_unread_chats(UnreadChatsOptions)` | 有未读消息的会话（只读，不改变已读状态） | `chat/unread_message_conversation_list` |
| `list_chats(ChatListOptions)` | 我加入的会话，可按 `group` / `p2p` 过滤，按创建时间或最近消息排序 | `im/list_all_conversations` |
| `list_my_groups(MyGroupsOptions)` | 我加入的群 | `im/list_my_groups_pagination` |
| `list_top_conversations(TopConversationsOptions)` | 置顶会话 | `chat/list_top_conversations` |
| `get_conversation_info(to)` | 会话基础信息，只支持 `Group` 和 `OpenDingTalkId` | `chat/get_conversation_info` |
| `list_group_members(group, ChatMembersOptions)` | 群成员和群里的机器人；`group` 可以是群名或 cid | `chat/get_group_members` + `bot/list_group_bots` |
| `set_conversation_top(cids, top)` | 置顶 / 取消置顶 | `im/set_top_conversation` |
| `create_group(ChatCreateOptions)` | 建群，可以同时拉人、加机器人、建成话题群 | `im/create_group_conversation` + `bot/add_robot_to_group` |
| `rename_group(group, name)` | 改群名 | `chat/update_group_name` |
| `add_bot_to_group(cid, robot_code)` | 往群里加机器人 | `bot/add_robot_to_group` |

```rust
use dingtalk_bot::{MyGroupsOptions, UnreadChatsOptions};

let unread = bot.list_unread_chats(UnreadChatsOptions::default()).await;
let groups = bot.list_my_groups(MyGroupsOptions::default()).await;
```

## 更多操作

免打扰、隐藏会话、会话分组、退群、解散群、转让群主、设置管理员、群禁言、入群审批、群角色等也都有对应方法，例如 `mute_conversation`、`create_category`、`quit_group`、`transfer_group_owner`、`set_group_admin`、`audit_join_request`。完整清单见[与 dws 功能对比](../reference/porting#会话)。

::: danger 不可逆操作
`clear_messages`（清空会话消息）和 `dismiss_group`（解散群）无法撤销。调用前先用 `dry_run` 确认参数。
:::
