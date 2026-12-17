# 方法对照表

按产品列出全部方法。“旧名”是改名前的方法名，从旧版本升级时按它查找新名字。

消息、群聊和事件的方法直接挂在 `DingTalkBot` 上，见[消息与群聊](#消息与群聊)。

## 通讯录 `bot.contact()`

| 方法 | 旧名 | 说明 |
|---|---|---|
| `accept_friend_request` | `contact_friend_request_accept` | 同意好友申请（dws `contact +friend-request-accept`）。写操作。 |
| `add_label_members` | `contact_label_add_members` | 给成员批量添加角色（dws `contact label add-members`）。写操作。 |
| `approve_org_application` | `contact_org_apply_approve` | 同意加入企业申请（dws `contact org apply-approve`）。写操作，`id` 来自 apply-list。 |
| `block_org_application` | `contact_org_apply_block` | 屏蔽加入企业申请（dws `contact org apply-block`）。高风险写操作，`reason` 必填。 |
| `create_account` | `contact_account_create` | 创建企业专属账号（dws `contact account create`）。写操作。 |
| `create_dept` | `contact_dept_create` | 创建部门（dws `contact dept create`）。写操作。`create_dept_group` 必须显式给出。 |
| `create_ext_field` | `contact_ext_field_create` | 创建自定义成员字段（dws `contact ext-field create`）。写操作。 |
| `create_label` | `contact_label_create` | 创建角色或角色组（dws `contact label create`）。写操作。 |
| `create_org` | `contact_org_create` | 创建企业（dws `contact org create`）。写操作。 |
| `delete_ext_field` | `contact_ext_field_delete` | 删除自定义成员字段（dws `contact ext-field delete`）。写操作。 |
| `delete_label` | `contact_label_delete` | 删除角色或角色组（删除组会连带删除组下角色）（dws `contact label delete`）。写操作。 |
| `disable_exclusive_account` | `contact_exclusive_account_disable` | 停用企业专属账号（dws `contact exclusive-account disable`）。写操作。 |
| `enable_exclusive_account` | `contact_exclusive_account_enable` | 启用企业专属账号（dws `contact exclusive-account enable`）。写操作。 |
| `get_current_user` | `contact_get_self` | 当前登录用户信息（dws `contact user get-self`）。原样返回。 |
| `get_dept_info` | `contact_dept_get_info` | 部门详情：ID、名称、人数（dws `contact dept get-info`）。原样返回。 |
| `get_label` | `contact_label_get` | 按角色名称精确查询角色（dws `contact label get`）。多个名称一次查。 |
| `get_my_profile` | `contact_me` | 我自己的通讯录资料（dws `contact +me`）：`{userId, name, mobile, email, org, dept}`。只读。 |
| `get_open_dingtalk_id` | `contact_get_open_dingtalk_id` | 按手机号或钉钉号获取 openDingTalkId（dws `contact user get-open-dingtalk-id`）。 |
| `get_org_invite_info` | `contact_org_invite_info` | 企业邀请信息：邀请链接、邀请码、开关状态、审核类型（dws `contact org invite-info`）。 |
| `get_roster` | `contact_get_roster` | 员工花名册字段信息（dws `contact +get-roster`；也覆盖 `contact user profile get`）。原样返回。 |
| `get_user_by_dingtalk_id` | `contact_user_by_dingtalk_id` | 按钉钉号（dingtalkId）获取 userId（dws `contact user get-by-dingtalk-id`）。 |
| `get_user_by_open_dingtalk_id` | `contact_user_by_open_dingtalk_id` | 按开放钉钉号ID（openDingTalkId）获取 userId（dws `contact user get-by-open-dingtalk-id`）。 |
| `get_user_main_dept` | `contact_org` | 按姓名查某人主部门的详情（dws `contact +org`）。返回 `{department}`。只读。 |
| `get_users` | `contact_get_users` | 批量获取用户详情：部门、主管、管理员权限（dws `contact user get`）。 |
| `invite_user` | `contact_user_invite` | 邀请员工加入企业（dws `contact user invite`）。写操作。 |
| `list_dept_members` | `contact_list_dept_members` | 部门本级成员，不含下级（dws `contact +list-dept-members`；也覆盖 `contact dept list-members`）。 |
| `list_dept_members_by_name` | `contact_dept_members` | 按部门名列出部门直属成员（dws `contact +dept-members`）：部门名必须唯一命中，多个命中时列出候选。 |
| `list_dismissed_users` | `contact_dismission_search` | 分页获取离职员工列表（dws `contact user dismission search`，hrmregister）。 |
| `list_ext_fields` | `contact_ext_field_list` | 列出企业自定义成员字段（dws `contact ext-field list`）。 |
| `list_followings` | `contact_list_followings` | 特别关注列表（dws `contact +list-followings`；也覆盖 `contact relation list-my-followings`）。 |
| `list_friend_requests` | `contact_friend_request_list` | 收到的好友申请列表（dws `contact +friend-request-list`）。服务端会把未读申请标记为已读。 |
| `list_friends` | `contact_friend_list` | 当前用户的好友列表（dws `contact +friend-list`）。 |
| `list_org_applications` | `contact_org_apply_list` | 用户申请加入企业的记录（dws `contact org apply-list`）。服务端会把未读申请标记为已读。 |
| `list_org_invites` | `contact_org_invite_list` | 企业已发出的邀请记录（dws `contact org invite-list`）。 |
| `list_role_members` | `contact_list_role_members` | 角色下的成员（dws `contact +list-role-members`；也覆盖 `contact label list-members`）。 |
| `list_roles` | `contact_list_roles` | 企业全部角色（标签）列表（dws `contact +list-roles`；也覆盖 `contact label list`）。 |
| `list_roster_fields` | `contact_list_roster_fields` | 花名册有权限的字段列表（dws `contact +list-roster-fields`；也覆盖 `contact user profile fields`）。原样返回。 |
| `list_sub_depts` | `contact_list_sub_depts` | 直属子部门（dws `contact +list-sub-depts`；也覆盖 `contact dept list-children`）。 |
| `list_user_team_members` | `contact_team` | 按姓名列出某人主部门的直属成员，不含下级部门（dws `contact +team`）。返回 `{count, members}`。只读。 |
| `lookup_user` | `contact_lookup` | 按姓名查某人的完整资料（dws `contact +lookup`）：先唯一解析 userId，再取详情。返回 `{profile}`。只读。 |
| `lookup_user_by_mobile` | `contact_by_mobile` | 按手机号查某人的完整资料（dws `contact +by-mobile`）。返回 `{profile}`；没人绑定该手机号时报错。只读。 |
| `reject_friend_request` | `contact_friend_request_reject` | 忽略（删除）好友申请（dws `contact +friend-request-reject`）。写操作。 |
| `reject_org_application` | `contact_org_apply_reject` | 拒绝加入企业申请（dws `contact org apply-reject`）。写操作，`reason` 必填。 |
| `remove_friend` | `contact_friend_remove` | 删除好友（dws `contact +friend-remove`）。高风险写操作。 |
| `remove_label_members` | `contact_label_remove_members` | 从成员批量移除角色（dws `contact label remove-members`）。写操作。 |
| `remove_org_application` | `contact_org_apply_remove` | 删除加入企业申请（dws `contact org apply-remove`）。高风险写操作。 |
| `resolve_dept` | `contact_resolve_dept` | 按名称搜部门并解析唯一 deptId（dws `contact +resolve-dept`）。只读。 |
| `search_depts` | `contact_dept_search` | 按关键词搜索部门（dws `contact dept search`）。原样返回。 |
| `search_user_by_mobile` | `contact_search_mobile` | 按手机号精确查找用户（dws `contact +search-mobile`；也覆盖 `contact user search-mobile`）。 |
| `search_users` | `contact_search_user` | 按关键词搜索通讯录用户（dws `contact +search-user`；也覆盖 `contact user search`）。 |
| `send_friend_request` | `contact_friend_request_send` | 发起好友申请（dws `contact +friend-request-send`）。写操作。 |
| `set_dept_invite_audit` | `contact_dept_invite_audit` | 部门级申请免审核（dws `contact dept invite-audit`）。写操作。 |
| `set_org_invite_audit` | `contact_org_invite_audit` | 企业级申请免审核（dws `contact org invite-audit`）。写操作。`no_audit=true` → auditType=0。 |
| `set_org_invite_switch` | `contact_org_invite_switch` | 设置加入企业申请开关（dws `contact org invite-switch`）。写操作，返回更新后的邀请信息。 |
| `update_account` | `contact_account_update` | 更新企业账号用户信息（dws `contact account update`）。写操作，至少一个修改项。 |
| `update_dept` | `contact_dept_update` | 更新部门名称，可选调整父部门（dws `contact dept update`）。写操作。 |
| `update_ext_field` | `contact_ext_field_update` | 更新自定义字段的 clientDisplay / isSearch（dws `contact ext-field update`）。写操作。 |
| `update_label` | `contact_label_update` | 修改角色名称（dws `contact label update`）。写操作。 |
| `update_label_member_scope` | `contact_label_update_member_scope` | 修改成员在某角色下的管理范围（部门列表）（dws `contact label update-member-scope`）。写操作。 |
| `update_my_profile` | `contact_user_update_self` | 更新当前用户自己的昵称 / 头像（dws `contact user update-self`）。写操作。 |
| `update_user` | `contact_user_update` | 修改员工企业内姓名 / 部门 / 直属主管（dws `contact user update`）。写操作。 |
| `update_user_status` | `contact_user_update_ownness` | 更新用户个人状态文本，如「居家办公中」（dws `contact user update-ownness`）。写操作。 |

## 日历 `bot.calendar()`

| 方法 | 旧名 | 说明 |
|---|---|---|
| `add_acl` | `calendar_acl_add` | 把我的日历共享给某人（dws `calendar acl add`）： privilege 为 `free_busy_reader\|title_reader\|reader\|writer`；`no_notification` 不发提醒。 |
| `add_attachment` | `calendar_attachment_add` | 添加日程附件（dws `calendar attachment add`）。`files` 每项为 `<fileId>:<name>`（先用钉盘上传拿 fileId）。 |
| `add_attendee` | `calendar_attendee_add` | 添加参会人（dws `calendar attendee add`）。`optional=true` 时为可选参会人。 |
| `add_room` | `calendar_room_add` | 预定会议室（dws `calendar room add`）：把会议室加入日程。 |
| `book_event` | `calendar_smart_book` | 创建日程并可按姓名邀请参会人（dws `calendar +book`）。写操作。 |
| `cancel_event` | `calendar_smart_cancel_event` | 取消（删除）一个已有日程（dws `calendar +cancel-event`）。高危写操作。 |
| `create_event` | `calendar_create` | 创建日程并读回验证（dws `calendar +create`）：创建响应必须有 success=true 和 eventId， 且 `get_calendar_detail` 读回的标题 / 起止时间（及传了的描述、时区、地点、忙闲）与 |
| `create_event_atomic` | `calendar_event_create` | 创建日程（dws `calendar event create`）。 |
| `delete_acl` | `calendar_acl_delete` | 删除日历访问权限（dws `calendar acl delete`）。aclId 来自 `calendar_acl_list`。 |
| `delete_attendee` | `calendar_attendee_delete` | 移除参会人（dws `calendar attendee delete`）。 |
| `delete_event` | `calendar_event_delete` | 删除日程（dws `calendar event delete`）。组织者删除会通知所有参与者。 |
| `delete_room` | `calendar_room_delete` | 移除会议室（dws `calendar room delete`）。 |
| `find_available_rooms` | `calendar_smart_find_room` | 查询指定时间段内所有可用的会议室（dws `calendar +find-room`）。 |
| `find_available_rooms_strict` | `calendar_room_find` | 按时间段严格搜索可用会议室（dws `calendar +room-find`）：默认当前时间 +1 分钟起 1 小时， limit 1-100（默认 20）、page ≥0（默认 0），返回当前页与页码信息。 |
| `find_conflicts` | `calendar_smart_conflicts` | 检测某天日程的时间冲突（dws `calendar +conflicts`），`in_days` 0=今天（默认）、1=明天…。 |
| `find_my_free_slots` | `calendar_smart_free_slots` | 找我某天工作时段内的空闲时间段（dws `calendar +free-slots`），默认今天 09:00-18:00。 |
| `get_agenda` | `calendar_agenda` | 查询日程列表（dws `calendar +agenda`）：严格校验、投影为 eventId/summary/start/end/status/location， 并给出分页终态（complete / hasMore / nextCurs |
| `get_book` | `calendar_book_get` | 查询指定日历本（dws `calendar book get`）。 |
| `get_event` | `calendar_get` | 严格获取日程详情（dws `calendar +get`）：拒绝空响应 / 缺对象 / id 不符，补 `eventId`。 |
| `get_event_atomic` | `calendar_event_get` | 获取日程详情（dws `calendar event get`）。 |
| `get_event_share_info` | `calendar_event_share_info` | 获取日程分享信息（dws `calendar event share-info`）：主题、组织人、地点、入会信息。 |
| `get_next_event` | `calendar_smart_next_event` | 查看接下来最近的一个日程（dws `calendar +next-event`），扫描当前时间起 7 天。 |
| `invite_attendees` | `calendar_smart_invite` | 按姓名把参会人加入已有日程（dws `calendar +invite`）。写操作。 |
| `list_acls` | `calendar_acl_list` | 查询主日历共享给了谁（dws `calendar acl list`）。 |
| `list_attendees` | `calendar_attendee_list` | 查看参会人（dws `calendar attendee list`）：返回服务端原始响应。 |
| `list_attendees_projected` | `calendar_attendee_list_projected` | 查看日程参会人（dws `calendar +attendee-list`）：投影为 displayName/userId/responseStatus/self。 |
| `list_books` | `calendar_book_list` | 查询用户的日历本列表（dws `calendar book list`）：返回原始响应。主日历 id 固定为 `primary`。 |
| `list_books_projected` | `calendar_book_list_projected` | 查询日历本列表（dws `calendar +book-list`）：投影为 calendarId/summary/privilege/type/description。 |
| `list_event_instances` | `calendar_event_instances` | 查询循环日程的实例列表（dws `calendar event instances`）。后处理同 `calendar_event_list`。 |
| `list_events` | `calendar_event_list` | 查询日程列表（dws `calendar event list`）。 |
| `list_room_groups` | `calendar_room_list_groups` | 会议室分组列表（dws `calendar room list-groups`）。 |
| `list_room_groups_projected` | `calendar_room_groups` | 会议室分组列表（dws `calendar +room-groups`）：投影为 groupId/groupName。 |
| `list_today_events` | `calendar_smart_today` | 列出我今天的日程（dws `calendar +today`）。返回 `{count, events:[{title, eventId, start, end, location?}], complete:true}`。 |
| `list_tomorrow_events` | `calendar_smart_tomorrow` | 列出我明天的日程（dws `calendar +tomorrow`）。返回同 [`DingTalkBot::calendar_smart_today`]。 |
| `list_week_events` | `calendar_smart_week` | 列出我本周（周一为周首）的日程（dws `calendar +week`）。返回同 [`DingTalkBot::calendar_smart_today`]。 |
| `query_busy` | `calendar_busy_search` | 查询用户 / 会议室闲忙（dws `calendar busy search`）：丢掉 status 为空的 scheduleItems。 |
| `query_busy_by_name` | `calendar_smart_free` | 按姓名查询某人在指定时间段内的忙闲（dws `calendar +free`）。 |
| `query_freebusy` | `calendar_freebusy` | 查询用户 / 会议室闲忙（dws `calendar +freebusy`）：展开为忙碌时段列表 `busy: [{start,end}]`，`free` = 无忙碌时段。 |
| `query_my_busy` | `calendar_smart_my_free` | 查我自己在某时间段的忙闲（dws `calendar +my-free`），默认今天 00:00 到次日 00:00。 |
| `reply_event_invitation` | `calendar_smart_respond_event` | 接受 / 拒绝 / 暂定回复日程邀请（dws `calendar +respond-event`）。写操作。 |
| `reschedule_event` | `calendar_smart_reschedule` | 改一个已有日程的时间（dws `calendar +reschedule`）。写操作。 |
| `respond_event` | `calendar_rsvp` | 响应日程邀请并读取终态（dws `calendar +rsvp`）：status 为 `accept\|decline\|tentative\|needs-action`， 映射成 `accepted\|declined\|tentativ |
| `respond_event_atomic` | `calendar_event_respond` | 响应日程（dws `calendar event respond`）：status 为 `needsAction\|accepted\|declined\|tentative`。 |
| `search_books` | `calendar_book_search` | 按名称搜索日历本（dws `calendar book search`）：返回原始响应。 |
| `search_books_projected` | `calendar_book_search_projected` | 按名称模糊搜索日历本（dws `calendar +book-search`）：投影为 calendarId/summary/privilege/type。 |
| `search_events` | `calendar_search_event` | 在一个日程页内搜索（dws `calendar +search-event`）：钉钉没有日程全文搜索接口，这里在 `list_calendar_events` 当前页按标题 / 描述 / 地点过滤，并保留 nextCursor/hasMor |
| `search_rooms` | `calendar_room_search` | 搜索会议室（dws `calendar room search`）。 |
| `search_rooms_by_name` | `calendar_room_search_by_name` | 按名称模糊搜索会议室（dws `calendar +room-search`，不检查可用性）：投影为 roomId/roomName/capacity/location。 |
| `suggest_common_free_times` | `calendar_suggestion` | 按 userId 推荐共同空闲时间（dws `calendar +suggestion`）：显式 `recommendEventTimes: []` 才算没有建议。 |
| `suggest_common_times_by_name` | `calendar_smart_suggest_time` | 按姓名解析多位参与者，推荐大家都有空的时间段（dws `calendar +suggest-time`）。 |
| `suggest_event_times` | `calendar_event_suggest` | 建议日程时间（dws `calendar event suggest`）。参数原样透传。 |
| `update_book` | `calendar_book_update` | 更新日历本（dws `calendar book update`）：需 owner 权限；主日历和他人共享的日历不支持。 |
| `update_event` | `calendar_update` | 分阶段更新日程并读回验证（dws `calendar +update`）：先读详情确认日程存在，再依次 `update_calendar_event` → `remove_calendar_participant` → `add_calen |
| `update_event_atomic` | `calendar_event_update` | 修改日程（dws `calendar event update`）。改参会人 / 会议室请用 attendee / room 命令。 |

## 待办 `bot.todo()`

| 方法 | 旧名 | 说明 |
|---|---|---|
| `add_comment` | `todo_comment` | 添加待办评论并读回验证（dws `todo +comment`）：写前后各读一遍完整评论列表， 唯一识别出新增评论才算成功。返回 `{taskId, commentId, content, verified}`。写操作。 |
| `add_comment_atomic` | `todo_comment_add` | 新增待办评论（dws `todo comment add`，`add_todo_comment`）。写操作。 |
| `add_tag_to_task` | `todo_tag_add` | 给待办打标（dws `todo tag add`，`tag_todo`）。写操作。 |
| `add_task_attachment` | `todo_task_add_attachment` | 上传待办附件（dws `todo task add-attachment`）：`init_todo_file_upload` → PUT → `commit_todo_file_upload` → `add_todo_attachment` |
| `add_task_executor` | `todo_task_add_executor` | 添加待办执行人（dws `todo task add-executor`，`add_task_executors`）。写操作。 |
| `add_task_participant` | `todo_task_add_participant` | 添加待办参与人（dws `todo task add-participant`，`add_task_participants`）。写操作。 |
| `add_task_reminder` | `todo_task_add_reminder` | 添加待办提醒（dws `todo task add-reminder`，`add_todo_reminder`）。 |
| `assign_task` | `todo_assign` | 按姓名给某人创建并指派一条待办（dws `todo +assign`）。`due` 是 RFC3339，可省略。写入后读回核对标题。写操作。 |
| `assign_task_to_many` | `todo_assign_multi` | 把一条待办按姓名一次指派给多个人（dws `todo +assign-multi`）。 |
| `complete_task` | `todo_complete` | 完成待办并读回验证（dws `todo +complete`，`update_todo_done_status` isDone="true"）。写操作。 |
| `complete_task_by_title` | `todo_done_by_title` | 按标题关键词把我（执行人）的某条待办标记完成（dws `todo +todo-done`）。 |
| `create_self_reminder` | `todo_remind` | 给自己建一条待办（dws `todo +remind`）。`at` 是 RFC3339 截止时间，写入 dueTime，**不是**提醒规则。写操作。 |
| `create_subtask` | `todo_task_create_sub` | 创建子待办（dws `todo task create-sub`，`create_personal_sub_todo`）。`parent_id` 必须是纯数字。写操作。 |
| `create_tag` | `todo_tag_create` | 创建待办标签（dws `todo tag create`，`create_todo_tag`）。写操作。 |
| `create_task` | `todo_create` | 创建待办并读回验证（dws `todo +create`，`create_personal_todo` + `get_todo_detail`）。 |
| `create_task_atomic` | `todo_task_create` | 创建待办（dws `todo task create`，`create_personal_todo`）。写操作。 |
| `delete_comment` | `todo_comment_delete` | 删除待办评论（dws `todo comment delete`，`delete_todo_comment`）。不可逆，写操作。 |
| `delete_tag` | `todo_tag_delete` | 删除待办标签定义（dws `todo tag delete`，`delete_todo_tag`）。不可逆，写操作。 |
| `delete_task` | `todo_task_delete` | 删除待办（dws `todo task delete`，`delete_todo`）。不可逆，写操作。 |
| `get_task` | `todo_get` | 查询待办详情（dws `todo +get`，`get_todo_detail`）。返回经严格校验的详情对象（taskId 必须与请求一致）。 |
| `get_task_atomic` | `todo_task_get` | 待办详情（dws `todo task get`，`get_todo_detail`）。原始响应； `result.todoDetailModel.detailUrl.appUrl / pcUrl` 改写成 `dingtalk://` 侧边 |
| `list_attachments` | `todo_list_attachment` | 查询待办附件列表（dws `todo +list-attachment`，`list_todo_attachment`）。 |
| `list_attachments_atomic` | `todo_task_list_attachment` | 查询待办附件列表（dws `todo task list-attachment`，`list_todo_attachment`）。先确认待办存在。原始响应。 |
| `list_comments` | `todo_list_comment` | 查询待办评论列表（dws `todo +list-comment`，`list_todo_comment`）。page > 0（默认 1），size 1-20（默认 20）。 |
| `list_comments_atomic` | `todo_comment_list` | 查询待办评论列表（dws `todo comment list`，`list_todo_comment`）。page 默认 1，size 默认 20。原始响应。 |
| `list_created_tasks` | `todo_created` | 我创建的待办（dws `todo +created-todos`）。返回 `{created: [{subject, taskId, dueTime}]}`。只读。 |
| `list_due_today` | `todo_due_today` | 今天（本地时区）到期的待办（dws `todo +due-today`）。`role_types` 省略 = executor。只读。 |
| `list_my_tasks` | `todo_get_my_tasks` | 查询当前组织下我的待办（dws `todo +get-my-tasks`，`get_user_todos_in_current_org`）。 |
| `list_overdue` | `todo_overdue` | 我（执行人）已过期且未完成的待办（dws `todo +overdue`）。返回 `{overdue: [{subject, dueTime, taskId}]}`。只读。 |
| `list_related_tasks` | `todo_related_tasks` | 与我相关的全部待办：创建人 / 执行人 / 参与人的并集，按 taskId 去重（dws `todo +get-related-tasks`）。只读。 |
| `list_subtasks` | `todo_list_sub` | 查询子待办列表（dws `todo +list-sub`，`list_sub_tasks`）。返回 `{count, subTasks:[{taskId, subject, dueTime}]}`。 |
| `list_subtasks_atomic` | `todo_task_list_sub` | 查询子待办列表（dws `todo task list-sub`，`list_sub_tasks`）。原始响应。 |
| `list_tags` | `todo_tag_list` | 查询待办标签列表（dws `todo tag list`，`list_todo_tags`）。原始响应。 |
| `list_tasks` | `todo_task_list` | 查询待办列表（dws `todo task list`，`get_user_todos_in_current_org` / `query_all` 时 `get_user_todos`）。 |
| `remove_task_attachment` | `todo_task_remove_attachment` | 删除待办附件（dws `todo task remove-attachment`，`remove_todo_attachment`）。不可逆，写操作。 |
| `remove_task_executor` | `todo_task_remove_executor` | 移除待办执行人（dws `todo task remove-executor`，`remove_task_executors`）。写操作。 |
| `remove_task_participant` | `todo_task_remove_participant` | 移除待办参与人（dws `todo task remove-participant`，`remove_task_participants`）。写操作。 |
| `reopen_task` | `todo_reopen` | 重新打开待办并读回验证（dws `todo +reopen`，`update_todo_done_status` isDone="false"）。写操作。 |
| `reset_task_reminder` | `todo_task_reset_reminder` | 重置待办提醒（dws `todo task reset-reminder`，`reset_todo_reminder`）。 |
| `search_tasks` | `todo_search` | 搜索与我相关的全部待办（dws `todo +search`）：以 creator/executor/participant 角色遍历 `get_user_todos_in_current_org` 全部分页，按标题关键词（忽略大小写）本地 |
| `set_reminder` | `todo_reminder` | 设置或清除待办提醒（dws `todo +reminder`）：`clear` → `reset_todo_reminder`（reminderRules=[]）， 否则 `add_todo_reminder`。上游无提醒读接口，返回 `{ |
| `set_task_done` | `todo_task_done` | 修改执行者的待办完成状态（dws `todo task done`，`update_todo_done_status`）。 |
| `update_tag` | `todo_tag_update` | 更新待办标签定义（dws `todo tag update`，`update_todo_tag`）。 |
| `update_task` | `todo_update` | 更新待办并读回验证（dws `todo +update`，`update_todo_task` + `get_todo_detail`）。 |
| `update_task_atomic` | `todo_task_update` | 修改待办（dws `todo task update`，`update_todo_task`）。只发送给了的字段。写操作。 |
| `upload_attachment` | `todo_upload_attachment` | 上传待办附件（dws `todo +upload-attachment`）。dws 的快捷命令只提示改用原子命令； 这里直接调用同一个上传流程 [`Self::todo_task_add_attachment`]。写操作。 |

## 文档 `bot.doc()`

| 方法 | 旧名 | 说明 |
|---|---|---|
| `append_text` | `doc_append` | 在文档末尾追加一段文本（dws `doc +doc-append`，兼容入口；新场景用 [`Self::doc_update`] append）。 |
| `apply_template` | `doc_template_apply` | 使用指定模板创建新文档（dws `doc +template-apply`，`apply_doc_template`）。`template_id` 必填。写操作。 |
| `batch_get_comments` | `doc_comment_batch_query` | 按 `topicId:commentKey` 批量查询评论详情（dws `doc comment batch-query`，`doc-comment/batch_query_comments`）。 |
| `change_access` | `doc_access_change` | 预检已有协作者后变更文档角色（dws `doc +access-change`，`list_permission` → `update_permission`）。写操作。 |
| `copy_doc` | `doc_copy` | 复制文档 / 文件到指定文件夹或知识库（dws `doc +copy`，`copy_document`）。写操作。 |
| `create_comment` | `doc_comment_create` | 创建全文评论，或按 selection / block+start+end 创建划词评论（dws `doc +comment-create`）。 |
| `create_doc` | `doc_create` | 从 Markdown 或 JSONML 创建在线文字文档（dws `doc +create`）。 |
| `create_doc_with_media` | `doc_create_with_media` | 创建文档并按顺序上传本地图片 / 附件追加到正文末尾（dws `doc +create-with-media`）。写操作。 |
| `create_from_template` | `doc_create_from_template` | 用已选定的 templateId（或 `query` 唯一命中）创建文档（dws `doc +create-from-template`）。 |
| `create_inline_comment` | `doc_comment_create_inline` | 兼容入口：按 block/start/end 创建划词评论（dws `doc +comment-create-inline`）。`block_id/start/end` 必填。写操作。 |
| `delete_background` | `doc_background_delete` | 清除文档背景色（dws `doc +background-delete`，`update_document_style` background clear）。写操作。 |
| `delete_block` | `doc_block_delete` | 删除块元素（dws `doc block delete`，`delete_document_block`）。`block_id` 支持逗号分隔（去重后 ≤50）。写操作。 |
| `delete_comment` | `doc_comment_delete` | 永久删除评论（dws `doc +comment-delete`，`doc-comment/delete_comment`）。高风险写操作。 |
| `delete_cover` | `doc_resource_delete` | 幂等清除文档封面（dws `doc +resource-delete`，`update_document_style` cover clear）。高风险写操作。 |
| `download_cover` | `doc_resource_download` | 读取并安全下载当前文档封面（dws `doc +resource-download`）。 |
| `download_media` | `doc_media_download` | 安全下载正文附件到工作目录（dws `doc +media-download`，`download_doc_attachment`）。默认不覆盖。只读。 |
| `download_media_overwrite` | `doc_download_overwrite` | 下载正文媒体或封面，允许原子覆盖已有普通文件（dws `doc +download-overwrite`）。写操作（本地文件）。 |
| `export_doc` | `doc_export` | 提交、轮询并安全下载导出文件（dws `doc +export`）。 |
| `find_docs` | `doc_find` | 按关键词搜索云文档并投影为 标题/URL/类型/token（dws `doc +find-doc`，兼容入口；新场景用 [`Self::doc_search`]）。 |
| `get_content` | `doc_fetch` | 读取完整或局部文档内容（dws `doc +fetch`）。 |
| `get_export` | `doc_export_get` | 按 jobId 查询导出任务（dws `doc +export-get`，`query_export_job`）；给 `output` 且已完成时安全下载到工作目录。只读。 |
| `get_import` | `doc_import_get` | 按 taskId 查询导入任务（dws `doc import get`，`query_import_task`）。 |
| `get_info` | `doc_info` | 获取文档元信息（dws `doc info`，`get_document_info`）。只读，原始响应。 |
| `get_style` | `doc_style_get` | 读取文档当前封面 / 背景（dws `doc style get`，`get_document_style`）。只读，原始响应。 |
| `grant_access` | `doc_access_grant` | 按姓名解析后批量授予文档权限（dws `doc +access-grant`，`add_permission`）。写操作。 |
| `grant_and_share` | `doc_grant_and_share` | 确保目标角色后按姓名逐人发送文档链接（dws `doc +grant-and-share`）。 |
| `import_doc` | `doc_import` | 上传本地文件并等待转换成在线文档（dws `doc +import`）。 |
| `insert_block` | `doc_block_insert` | 向文档插入块元素（dws `doc block insert`，`insert_document_block`）。写操作，原始响应。 |
| `insert_media` | `doc_media_insert` | 上传本地图片 / 文件并插入正文（dws `doc +media-insert`）。 |
| `insert_whiteboard` | `doc_whiteboard_insert` | 插入空白板卡片并返回 blockId / whiteboardId（dws `doc whiteboard insert`）。 |
| `inspect_doc` | `doc_inspect` | 聚合文档元信息，并按需附带样式、权限、历史、媒体和评论（dws `doc +inspect`）。 |
| `list_blocks` | `doc_block_list` | 查询文档一级块元素（dws `doc block list`，`list_document_blocks`）。只读，原始响应。 |
| `list_children` | `doc_list` | 列出文件夹或知识库下的直接子节点（dws `doc +list`；兼容 dws `doc list`）。 |
| `list_comment_replies` | `doc_comment_list_replies` | 分页读取评论的直接子回复（dws `doc comment list-replies`，`doc-comment/list_replies`）。 |
| `list_comments` | `doc_comment_list` | 查询文档评论列表（dws `doc +comment-list`，`doc-comment/list_comments`）。只读，原始响应。 |
| `list_media` | `doc_media_list` | 列出正文中的图片和附件（dws `doc +media-list`，`list_document_blocks` element）。返回 blockId / resourceId。只读。 |
| `list_templates` | `doc_template_list` | 浏览 MY / PUBLIC 文档模板（dws `doc +template-list`，`list_doc_templates`；maxResults / nextCursor 分页）。只读。 |
| `list_versions` | `doc_version_list` | 分页列出文档历史版本（dws `doc +version-list` / `+history-list`，`list_doc_versions`）。只读，原始响应。 |
| `move_doc` | `doc_move` | 移动文档 / 文件到指定文件夹或知识库（dws `doc +move`，`move_document`）。写操作。 |
| `prepare_script` | `doc_script` | 初始化本地文档草稿，或检查 Markdown / JSONML 结构和字数（dws `doc +script`）。 |
| `preview_media` | `doc_media_preview` | 把正文媒体下载到受控临时目录并返回本地预览路径（dws `doc +media-preview`）；给 `output` 时等同 [`Self::doc_media_download`]。只读。 |
| `react_comment` | `doc_comment_react_reply` | 创建一条表情回复（dws `doc comment react-reply`，`doc-comment/reply_comment` + emoji=true）。写操作。 |
| `reply_comment` | `doc_comment_reply` | 回复一条评论（dws `doc +comment-reply`，`doc-comment/reply_comment`）。`emoji=true` 时 content 必须是钉钉表情名。写操作。 |
| `resolve_comment` | `doc_comment_resolve` | 将评论标记为已解决（dws `doc comment resolve`，`doc-comment/resolve_comment`）。写操作。 |
| `restore_comment` | `doc_comment_restore` | 将已解决评论恢复为未解决（dws `doc comment restore`，`doc-comment/restore_comment`）。写操作。 |
| `revert_version` | `doc_version_revert` | 预检并回滚文档到指定历史版本（dws `doc +version-revert` / `+history-revert`）。 |
| `review_comments` | `doc_review` | 聚合未解决评论、引用原文和块上下文（dws `doc +review`）。 |
| `revoke_access` | `doc_access_revoke` | 预检并移除协作者的直接权限（dws `doc +access-revoke`，`list_permission` → `remove_permission`）。高风险写操作。 |
| `save_version` | `doc_version_save` | 手动保存当前文档版本快照（dws `doc +version-save` / `+history-save`，`save_doc_version`）。写操作。 |
| `search_docs` | `doc_search` | 按关键词或过滤条件搜索有权限的文档（dws `doc +search`；兼容 dws `doc search`）。 |
| `search_templates` | `doc_template_search` | 按名称或关键词检索模板（dws `doc +template-search`，`search_doc_templates`）。 |
| `share_doc` | `doc_share` | 按姓名私信文档链接，不改变权限（dws `doc +share` / 兼容 `doc +share-doc`，`chat/send_personal_message`）。 |
| `submit_export` | `doc_export_submit` | 提交导出任务（dws `doc +export-submit`，`submit_export_job`），返回 jobId。只能用 [`Self::doc_export_get`] 恢复。 |
| `update_background` | `doc_background_update` | 设置文档 #RRGGBB 背景纯色（dws `doc +background-update`，`update_document_style` background set）。写操作。 |
| `update_block` | `doc_block_update` | 更新指定块或顶层闭区间（dws `doc block update`，`update_document_block`）。写操作，原始响应。 |
| `update_comment` | `doc_comment_update` | 更新评论正文和 mention（dws `doc +comment-update`，`doc-comment/update_comment`）。写操作。 |
| `update_content` | `doc_update` | 追加、覆盖或按 block 精确更新文档内容（dws `doc +update`）。 |
| `update_content_with_checkpoint` | `doc_checkpoint_update` | 先保存可回滚版本，再更新并读回验证（dws `doc +checkpoint-update`）。 |
| `update_cover` | `doc_resource_update` | 从本地图片或 HTTPS URL 设置文档封面（dws `doc +resource-update`，`update_document_style` cover set）。 |
| `upload_media` | `doc_media_upload` | 上传同文档可复用媒体并下载校验 SHA256，不插入正文（dws `doc +media-upload`）。 |

## 钉盘 `bot.drive()`

| 方法 | 旧名 | 说明 |
|---|---|---|
| `add_permission` | `drive_permission_add` | 添加协作者（dws `drive permission add` → `doc/add_permission`）。旧格式 `users` + `role`，新格式 `members`。 |
| `add_star` | `drive_star_add` | 收藏（dws `drive star add` → `drive/mark_star`）。 |
| `add_star_verified` | `drive_star_add_verified` | 收藏指定节点（dws `drive +star-add` → `drive/mark_star`，需 `success=true`）。 |
| `apply_permission` | `drive_permission_apply` | 申请权限（dws `drive permission apply` → `drive/apply_permission`）。 |
| `batch_get_comments` | `drive_comment_batch_query` | 按 commentKey 批量查询全局评论（dws `drive comment batch-query` → `doc-comment/batch_query_comments`， 每项补 topicId=global，最多 100 条） |
| `commit_upload` | `drive_commit` | 提交已上传的文件（dws `drive commit` → `drive/commit_upload`）。 |
| `compare_folder` | `drive_status` | 比较本地文件夹与钉盘文件夹（dws `drive status`）。只读。 |
| `copy_file` | `drive_copy` | 复制文件 / 文档（dws `drive copy` → `doc/copy_document`）；返回 taskId 时自动轮询 `drive/query_task`（type=copy），成功返回任务结果，PARTIAL_FAILED  |
| `copy_file_verified` | `drive_copy_verified` | 复制在线文档到指定位置并读回验证（dws `drive +copy` → `doc/copy_document`）。 |
| `create_comment` | `drive_comment_create` | 旧评论体系创建全文评论（dws `drive comment create`，已废弃 → `doc-comment/create_file_comment`）。 |
| `create_comment_v2` | `drive_comment_create_v2` | 新体系创建全局评论（dws `drive comment create-v2` → `doc-comment/create_comment`）。 |
| `create_folder` | `drive_create_folder` | 创建钉盘文件夹并读回验证名称（dws `drive +create-folder` → `drive/create_folder`）。 |
| `create_folder_atomic` | `drive_folder_create` | 在文档空间建文件夹（dws `drive folder create`，已废弃 → `doc/create_folder`）。 |
| `create_shortcut` | `drive_create_shortcut` | 为已有节点创建快捷方式并验证新节点（dws `drive +create-shortcut` → `drive/create_shortcut`）。 |
| `create_shortcut_atomic` | `drive_shortcut` | 创建快捷方式（dws `drive shortcut` → `drive/create_shortcut`）。 |
| `delete_comment` | `drive_comment_delete` | 永久删除评论或回复（dws `drive comment delete` → `doc-comment/delete_comment`）。 |
| `delete_file` | `drive_delete` | 删除文件 / 文件夹到回收站（dws `drive delete` → `doc/delete_document`）。 |
| `delete_file_verified` | `drive_delete_verified` | 将已确认节点移入回收站（dws `drive +delete` → `doc/delete_document`，需 `success=true`）。 |
| `download_file` | `drive_download` | 下载钉盘文件到工作目录（dws `drive download`：`drive/download_file` → HTTP GET）。 |
| `download_file_strict` | `drive_download_strict` | 安全下载钉盘文件到工作目录（dws `drive +download` → `drive/download_file` + HTTP GET）。 |
| `download_version` | `drive_version_download` | 下载历史版本到工作目录（dws `drive +version-download`：先确认版本存在 → `drive/download_file_version`）。 |
| `download_version_atomic` | `drive_download_version` | 下载文件历史版本（dws `drive download-version` → `drive/download_file_version`）。`version` 必须为正整数。 |
| `export_file` | `drive_export` | 导出通用文档（dws `drive export`：`doc/submit_export_job` → 轮询 `drive/query_task` → 可选下载）。 |
| `find_file` | `drive_find_file` | 按文件名关键词找钉盘文件（dws `drive +find-file` → `drive/search_files` searchTarget=file）， 投影为 `{files: [{name, type, dentryId, file |
| `get_cover` | `drive_cover` | 封面（dws `drive cover` → `drive/get_cover`）。只读。 |
| `get_cover_strict` | `drive_cover_strict` | 节点封面或缩略图地址（dws `drive +cover` → `drive/get_cover`）。只读。 |
| `get_export` | `drive_export_get` | 查询导出任务（dws `drive export get` → `drive/query_task` type=export）。只读。 |
| `get_file_info` | `drive_info` | 文件元数据（dws `drive info` → `drive/get_file_info`）。钉钉在线文档自动补查 `doc/get_document_info`， 并把钉盘独有字段（dentryId / path / fileSize  |
| `get_file_info_strict` | `drive_info_strict` | 获取钉盘文件 / 文件夹元数据（dws `drive +info` → `drive/get_file_info`）。只读，返回业务对象。 |
| `get_permission_apply_info` | `drive_permission_apply_info` | 权限申请信息（dws `drive permission apply-info` → `drive/query_permission_apply_info`）。只读。 |
| `get_permission_setting` | `drive_permission_get_setting` | 分享设置（dws `drive permission get-setting` → `drive/get_permission_setting`）。只读。 |
| `get_publish` | `drive_publish_get` | 互联网公开状态（dws `drive publish get` → `drive/get_file_publish_status`）。只读。 |
| `get_publish_strict` | `drive_publish_get_strict` | 互联网公开状态（dws `drive +publish-get` → `drive/get_file_publish_status`）。只读。 |
| `get_quota` | `drive_quota` | 存储配额（dws `drive quota` → `drive/get_storage_quota`）。`app` 与 `space` 互斥。只读。 |
| `get_stats` | `drive_stats` | 节点统计（dws `drive stats` → `drive/get_node_stats`）。只读。 |
| `get_stats_strict` | `drive_stats_strict` | 节点访问和协作统计（dws `drive +stats` → `drive/get_node_stats`）。只读。 |
| `get_task` | `drive_task_get` | 查询异步任务（dws `drive task get` → `drive/query_task`）。`task_type`：export \| import \| copy \| move。只读。 |
| `get_upload_info` | `drive_upload_info` | 获取上传凭证（dws `drive upload-info` → `drive/get_upload_info`）。只读（不写入钉盘）。 |
| `get_version` | `drive_version_get` | 查找指定历史版本（dws `drive +version-get`，翻完整版本历史）。只读。 |
| `inspect_node` | `drive_inspect` | 聚合检查节点元数据及可选统计 / 公开状态 / 封面（dws `drive +inspect`）。只读。 |
| `list_app_quotas` | `drive_quota_apps` | 各应用存储用量（dws `drive quota apps` → `drive/list_storage_apps`）。只读。 |
| `list_comment_replies` | `drive_comment_list_replies` | 评论的直接子回复（dws `drive comment list-replies` → `doc-comment/list_replies`，topicId=global）。只读。 |
| `list_comments` | `drive_comment_list` | 旧评论体系列表（dws `drive comment list`，已废弃 → `doc-comment/list_file_comments`）。只读。 |
| `list_comments_v2` | `drive_comment_list_v2` | 新体系全局评论列表（dws `drive comment list-v2` → `doc-comment/list_comments`，commentType=global）。只读。 |
| `list_files` | `drive_list` | 文件 / 文件夹列表（dws `drive list`）。路由： 默认 `drive/list_files`；`workspace` → `doc/list_nodes`；`versions` → `drive/list_file_vers |
| `list_files_strict` | `drive_list_strict` | 严格分页列出钉盘文件和文件夹（dws `drive +list` → `drive/list_files`）。只读。 |
| `list_permissions` | `drive_permission_list` | 协作者列表（dws `drive permission list` → `doc/list_permission`）。`limit` 1-50，`filter_role` 逗号分隔。只读。 |
| `list_recent` | `drive_recent` | 最近文档（dws `drive recent` → `doc/get_recent_list`）。只读。 |
| `list_recent_strict` | `drive_recent_strict` | 最近访问 / 编辑的文档（dws `drive +recent` → `doc/get_recent_list`）。只读，严格分页。 |
| `list_recycle_bin` | `drive_recycle_list` | 回收站列表（dws `drive recycle list` → `drive/list_recycle_items`）。只读。 |
| `list_recycle_bin_strict` | `drive_recycle_list_strict` | 回收站列表（dws `drive +recycle-list` → `drive/list_recycle_items`）。只读，`limit` 默认 20。 |
| `list_spaces` | `drive_list_spaces` | 钉盘空间列表（dws `drive list-spaces`，已废弃 → `drive/list_spaces`）。只读。 |
| `list_stars` | `drive_star_list` | 收藏列表（dws `drive star list` → `drive/get_star_list`）。只读。 |
| `list_stars_strict` | `drive_star_list_strict` | 收藏列表（dws `drive +star-list` → `drive/get_star_list`）。只读，`limit` 默认 20。 |
| `list_versions` | `drive_version_history` | 文件历史版本（dws `drive +version-history` → `drive/list_file_versions`）。只读，`limit` 默认 20。 |
| `make_dir` | `drive_mkdir` | 创建钉盘文件夹（dws `drive mkdir` → `drive/create_folder`）。 |
| `move_file` | `drive_move` | 移动文件 / 文档（dws `drive move` → `doc/move_document`，异步任务自动轮询，type=move）。 |
| `move_file_verified` | `drive_move_verified` | 移动文件 / 文档并读回验证位置（dws `drive +move` → `doc/move_document`）。 |
| `pull_folder` | `drive_pull` | 把钉盘文件夹拉取到本地（dws `drive pull`）。`if_exists`：skip（默认）\| smart \| overwrite。 |
| `push_folder` | `drive_push` | 把本地文件夹推送到钉盘文件夹（dws `drive push`）。`if_exists`：skip（默认）\| smart \| overwrite。 |
| `react_comment` | `drive_comment_react_reply` | 表情回复（dws `drive comment react-reply` → `doc-comment/reply_comment`，emoji=true）。 |
| `remove_permission` | `drive_permission_remove` | 移除协作者（dws `drive permission remove` → `doc/remove_permission`；`members` 只需 type / id）。 |
| `remove_star` | `drive_star_remove` | 取消收藏（dws `drive star remove` → `drive/unmark_star`）。 |
| `remove_star_verified` | `drive_star_remove_verified` | 取消收藏（dws `drive +star-remove` → `drive/unmark_star`，需 `success=true`）。 |
| `rename_file` | `drive_rename` | 重命名（dws `drive rename` → `doc/rename_document`）。执行前读 `drive/get_file_info`， 只去掉与当前扩展名完全匹配的一层后缀；dry_run 时不预读。 |
| `rename_file_verified` | `drive_rename_verified` | 重命名文件 / 文件夹并读回验证（dws `drive +rename` → `doc/rename_document`）。 |
| `reply_comment` | `drive_comment_reply` | 回复评论（dws `drive comment reply` → `doc-comment/reply_comment`，emoji=false）。 |
| `resolve_comment` | `drive_comment_resolve` | 标记评论已解决（dws `drive comment resolve` → `doc-comment/resolve_comment`）。 |
| `restore_comment` | `drive_comment_restore` | 恢复为未解决（dws `drive comment restore` → `doc-comment/restore_comment`）。 |
| `restore_from_recycle_bin` | `drive_recycle_restore` | 恢复回收项（dws `drive recycle restore` → `drive/restore_recycle_item`）。 |
| `restore_from_recycle_bin_verified` | `drive_recycle_restore_verified` | 恢复回收项并读回（dws `drive +recycle-restore` → `drive/restore_recycle_item`）。 |
| `revert_version` | `drive_version_revert` | 回滚到历史版本并读回（dws `drive +version-revert`：先确认版本存在 → `drive/revert_file_version`）。 |
| `revert_version_atomic` | `drive_revert` | 回滚到历史版本（dws `drive revert` → `drive/revert_file_version`）。`version` 必须为正整数。 |
| `search_docs` | `drive_search_docs` | 搜索文档空间文档（dws `drive +search-docs` → `doc/search_documents`）。只读。 |
| `search_files` | `drive_search` | 搜索（dws `drive search`）。`target` 为 file / space 时只调 `drive/search_files`； 默认（all）聚合 `drive/search_files` + `doc/search_do |
| `search_files_strict` | `drive_search_strict` | 搜索钉盘文件（dws `drive +search` → `drive/search_files`）。只读，严格分页。 |
| `set_publish` | `drive_publish_set` | 设置互联网公开（dws `drive publish set` → `drive/set_file_publish` published=true）。 |
| `set_publish_verified` | `drive_publish_set_verified` | 开启文件互联网公开并读回（dws `drive +publish-set` → `drive/set_file_publish`）。 |
| `set_share_scope` | `drive_permission_set_share_scope` | 设置分享范围（dws `drive permission set-share-scope` → `drive/set_share_scope`）。 |
| `sync_folder` | `drive_sync` | 本地与钉盘文件夹双向同步（dws `drive sync`）。新远端文件拉取、新本地文件推送； 两侧都改了的按 `on_conflict`：skip（默认，两边都保留）\| remote-wins \| local-wins \| keep |
| `transfer_owner` | `drive_permission_transfer_owner` | 转交所有者（dws `drive permission transfer-owner` → `doc/transfer_owner`）。`node` 与 `workspace` 二选一。 |
| `unset_publish` | `drive_publish_unset` | 关闭互联网公开（dws `drive publish unset` → `drive/set_file_publish` published=false）。 |
| `unset_publish_verified` | `drive_publish_unset_verified` | 关闭文件互联网公开并读回（dws `drive +publish-unset` → `drive/set_file_publish` published=false）。 |
| `update_comment` | `drive_comment_update` | 修改评论内容（dws `drive comment update` → `doc-comment/update_comment`）。 |
| `update_permission` | `drive_permission_update` | 修改协作者角色（dws `drive permission update` → `doc/update_permission`）。 |
| `upload_file` | `drive_upload` | 上传本地文件（dws `drive upload`）：钉盘 `get_upload_info` → PUT → `commit_upload`； 传 `workspace` 时走文档空间 `get_file_upload_info` → P |
| `upload_file_verified` | `drive_upload_verified` | 从工作目录上传普通文件到钉盘或文档空间并读回验证（dws `drive +upload`）。 |

## 知识库 `bot.wiki()`

| 方法 | 旧名 | 说明 |
|---|---|---|
| `add_member` | `wiki_member_add` | 添加知识库成员（dws `wiki member add` → `wiki/add_member`）。OWNER 角色不可添加。 |
| `add_member_verified` | `wiki_member_add_verified` | 添加知识库成员（dws `wiki +member-add` → `wiki/add_member`，1-30 个 userId，以 `success=true` 为终态证据）。 |
| `copy_node` | `wiki_node_copy` | 复制节点（dws `wiki node copy` → `doc/copy_document`）。 |
| `copy_node_verified` | `wiki_node_copy_verified` | 复制知识库节点并验证独立副本（dws `wiki +node-copy` → `doc/copy_document`）。`node` 必须是稳定节点 ID（不接受 URL）。 |
| `create_doc` | `wiki_new_doc` | 在指定名称的知识库根目录新建文档（dws `wiki +wiki-new-doc`）：`search_wikiSpaces` 只接受精确同名 （忽略大小写）的唯一候选 → `doc/create_file`（type=adoc）→ `doc |
| `create_node` | `wiki_node_create` | 创建节点（dws `wiki node create` → `doc/create_file`）。`node_type` 默认 adoc： adoc / axls / able / appt / adraw / amind / folder |
| `create_node_verified` | `wiki_node_create_verified` | 创建知识库节点并严格读回（dws `wiki +node-create` → `doc/create_file`）：nodeId、workspace、名称、类型、 显式父文件夹都要一致。`node_type` 默认 adoc（adoc /  |
| `create_space` | `wiki_space_create` | 创建知识库（dws `wiki space create` → `wiki/create_wikiSpace`）。 |
| `create_space_verified` | `wiki_space_create_verified` | 创建知识库并读回验证空间类型（dws `wiki +space-create`）。`name` ≤ 32 字符，`desc` ≤ 500 字符。 |
| `delete_node` | `wiki_node_delete` | 删除节点（dws `wiki node delete` → `doc/delete_document`；`workspace` 必填，仅用于确认范围）。 |
| `delete_node_verified` | `wiki_node_delete_verified` | 删除知识库节点（dws `wiki +node-delete`）：预读确认节点属于 `workspace`，删除响应必须 `success=true`。 |
| `delete_space` | `wiki_space_delete` | 删除知识库（dws `wiki space delete` → `wiki/delete_wikiSpace`）。 |
| `delete_space_verified` | `wiki_delete_space_verified` | 删除知识库（dws `wiki +delete-space` / `+space-delete`）：先读取目标，删除响应必须 `success=true`。 |
| `get_node` | `wiki_node_get` | 节点详情（dws `wiki +node-get` → `doc/get_document_info`，要求有 nodeId，补规范字段）。只读。 |
| `get_space` | `wiki_space_get` | 知识库详情（dws `wiki space get` → `wiki/get_wikiSpace`）。只读。 |
| `get_space_strict` | `wiki_space_get_strict` | 知识库详情并校验 workspaceId（dws `wiki +space-get` → `wiki/get_wikiSpace`）。只读。 |
| `list_feeds` | `wiki_feed_list` | 知识库动态（dws `wiki feed list` → `wiki/list_workspace_feeds`）。为每条动态补 `timeFormatted` （东八区 `YYYY-MM-DD HH:MM`）与 `typeLabel`。` |
| `list_feeds_strict` | `wiki_feed_list_strict` | 严格分页列出知识库动态（dws `wiki +feed-list` → `wiki/list_workspace_feeds`，`limit` 默认 10）。只读。 |
| `list_members` | `wiki_member_list` | 知识库成员列表（dws `wiki member list` → `wiki/list_member`）。`limit` 1-50；`filter_role` 逗号分隔。只读。 |
| `list_members_strict` | `wiki_member_list_strict` | 严格列出知识库成员（dws `wiki +member-list` → `wiki/list_member`，`limit` 1-50 默认 30）。只读。 |
| `list_nodes` | `wiki_node_list` | 知识库节点列表（dws `wiki node list` → `doc/list_nodes`）。只读。 |
| `list_nodes_strict` | `wiki_node_list_strict` | 严格分页列出知识库节点（dws `wiki +node-list` → `doc/list_nodes`，保留原字段并补规范字段）。只读。 |
| `list_spaces` | `wiki_space_list` | 知识库列表（dws `wiki space list`）。`space_type`：orgWikiSpace（默认）/ myWikiSpace → `wiki/list_wikiSpaces`；orgSpace / mySpace（钉盘空间 |
| `list_spaces_strict` | `wiki_space_list_strict` | 严格分页列出知识库（dws `wiki +space-list` → `wiki/list_wikiSpaces`）。只读。 |
| `move_node` | `wiki_node_move` | 移动节点（dws `wiki node move` → `doc/move_document`）。 |
| `move_node_to_drive` | `wiki_move_to_drive` | 移动 Wiki 节点到「我的文档」并验证目标域（dws `wiki +move-to-drive`）。 |
| `move_node_verified` | `wiki_move_verified` | 移动节点到知识库并读回验证（dws `wiki +move` / `+node-move` → `doc/move_document`）。 |
| `remove_member` | `wiki_member_remove` | 移除知识库成员（dws `wiki member remove` → `wiki/remove_member`；`members` 只需 type / id）。 |
| `remove_member_verified` | `wiki_member_remove_verified` | 移除知识库成员（dws `wiki +member-remove` → `wiki/remove_member`）。 |
| `resolve_space` | `wiki_resolve_space` | 按名称解析知识库 spaceId（dws `wiki +resolve-space` → `wiki/search_wikiSpaces`）。只读。 |
| `search_nodes` | `wiki_node_search` | 知识库内搜索（dws `wiki node search` → `doc/search_documents`，`workspaceIds=[workspace]`）。只读。 |
| `search_nodes_strict` | `wiki_node_search_strict` | 严格分页搜索知识库节点（dws `wiki +node-search` → `doc/search_documents`，`limit` 1-30 默认 10）。只读。 |
| `search_spaces` | `wiki_space_search` | 搜索知识库（dws `wiki space search` → `wiki/search_wikiSpaces`）。`space_type=myWikiSpace` 时直接返回 「我的文档」（`list_wikiSpaces`）。`limi |
| `search_spaces_strict` | `wiki_space_search_strict` | 严格搜索知识库（dws `wiki +space-search` → `wiki/search_wikiSpaces`）。`limit` 为 1-20 的字符串（默认 10）。只读。 |
| `set_share_scope` | `wiki_permission_set_share_scope` | 设置知识库分享范围（dws `wiki permission set-share-scope` → `wiki/set_space_share_scope`）。 |
| `update_member` | `wiki_member_update` | 更新知识库成员角色（dws `wiki member update` → `wiki/update_member`）。 |
| `update_member_verified` | `wiki_member_update_verified` | 更新知识库成员角色（dws `wiki +member-update` → `wiki/update_member`）。 |

## 邮箱 `bot.mail()`

| 方法 | 旧名 | 说明 |
|---|---|---|
| `add_allowed_senders` | `mail_allow_list_add` | 添加白名单（dws `mail allow-list add` → `mail/add_mailbox_allowlist`）。`entries` 是邮件地址或 `@域名`。 |
| `add_blocked_senders` | `mail_block_list_add` | 添加黑名单（dws `mail block-list add` → `mail/add_mailbox_blocklist`）。 |
| `batch_delete_contacts` | `mail_contact_batch_delete` | 批量删除邮件联系人（dws `mail contact batch-delete` → `mail/batch_delete_user_mail_contacts`）。 |
| `batch_delete_mails` | `mail_batch_delete` | 批量删除邮件（dws `mail message batch-delete` → `mail/batch_delete_message`）。 |
| `batch_get_mails` | `mail_batch_get` | 批量获取邮件详情，最多 20 个（dws `mail message batch-get`，循环 `get_email_by_message_id`）。只读。 |
| `batch_get_users` | `mail_user_batch_get` | 按 1-100 个完整企业邮箱批量查员工（dws `mail user batch-get` → `mail/batch_get_users_by_org_emails`）。只读。 |
| `batch_move_mails` | `mail_batch_move` | 批量移动邮件（dws `mail message batch-move` → `mail/batch_move_message`）。 |
| `batch_trash_threads` | `mail_thread_batch_trash` | 批量删除会话，最多 100 个，**不可撤销**（dws `mail thread batch-trash` → `mail/batch_trash_mailbox_threads`）。 |
| `batch_update_mails` | `mail_batch_update` | 批量改邮件状态（dws `mail message batch-update` → `mail/batch_update_message`）。 |
| `batch_update_threads` | `mail_thread_batch_update` | 批量修改会话，最多 100 个（dws `mail thread batch-update` → `mail/batch_update_mailbox_threads`）。 |
| `create_contact` | `mail_contact_create` | 创建邮件联系人（dws `mail contact create` → `mail/create_user_mail_contact`）。`contact_email` 必填。 |
| `create_draft` | `mail_draft_create` | 创建草稿（dws `mail draft create` → `mail/create_draft`）。有附件时建草稿 → 上传附件 → 返回 `mail/get_email_by_message_id` 的草稿详情。 |
| `create_draft_verified` | `mail_draft_create_verified` | 创建草稿并按 messageId 读回核对主题 / 正文 / 发件人 / 收件人（dws `mail +draft-create`）。 |
| `create_folder` | `mail_folder_create` | 创建文件夹（dws `mail folder create` → `mail/create_mail_folder`）。`parent` 省略建顶层文件夹。 |
| `create_rule` | `mail_rule_create` | 创建收信规则（dws `mail rule create` → `mail/create_mail_rule`）。 |
| `create_tag` | `mail_tag_create` | 创建标签（dws `mail tag create` → `mail/create_mail_tag`）。`parent_id` 省略建顶层标签。 |
| `create_template` | `mail_template_create` | 创建邮件模板（dws `mail template create` → `mail/create_user_message_template`）。 |
| `create_template_verified` | `mail_template_create_verified` | 创建模板并按模板 ID 读回核对名称 / 主题 / 正文 / 草稿状态（dws `mail +template-create`）。 |
| `delete_folder` | `mail_folder_delete` | 删除文件夹（dws `mail folder delete` → `mail/delete_mail_folder`）。 |
| `delete_rule` | `mail_rule_delete` | 删除收信规则（dws `mail rule delete` → `mail/delete_mail_rule`）。 |
| `delete_tag` | `mail_tag_delete` | 删除标签（dws `mail tag delete` → `mail/delete_mail_tag`）。 |
| `delete_template` | `mail_template_delete` | 删除模板（dws `mail template delete` → `mail/delete_user_message_template`）。 |
| `download_attachment` | `mail_attachment_download` | 下载邮件附件（dws `mail attachment download`：查邮箱类型 → `mail/create_download_session` → HTTP GET 保存）。 |
| `edit_draft` | `mail_draft_edit` | 修改草稿并按原 messageId 读回核对（dws `mail +draft-edit` → `mail/update_draft`）。 |
| `export_mail` | `mail_export` | 导出邮件为 EML 文件（dws `mail message export`：`get_email_by_message_id` → `export_message_mime` → 写本地）。 |
| `find_user` | `mail_find_user` | 按姓名 / 花名 / 邮箱片段搜邮箱联系人并投影（dws `mail +find-mail-user` → `mail/search_mail_users`）。只读。 |
| `forward_mail` | `mail_forward` | 转发邮件（dws `mail message forward`：`create_forward_draft` → 上传附件 → `send_draft`）。 |
| `get_auto_reply` | `mail_auto_reply_get` | 自动回复配置（dws `mail auto-reply get` → `mail/get_auto_reply`）。只读。 |
| `get_mail` | `mail_message` | 读一封邮件的完整正文（dws `mail +message` / `mail message get` → `mail/get_email_by_message_id`）。只读。 |
| `get_mailbox_profile` | `mail_mailbox_profile` | 邮箱详细信息：容量、别名等（dws `mail mailbox profile` → `mail/get_mailbox_profile`）。只读。 |
| `get_mails` | `mail_messages` | 按顺序读多封邮件并逐封校验身份（dws `mail +messages`）。只读。`ids` 1-100 个。 |
| `get_recall_detail` | `mail_recall_detail` | 撤回进度（dws `mail sent-message recall-detail` → `mail/get_recall_detail`）。只读。`id` 是撤回任务 ID。 |
| `get_template` | `mail_template_get` | 模板详情（dws `mail template get` → `mail/get_user_message_template`）。只读。 |
| `get_thread` | `mail_thread` | 读完整会话并校验 conversationId（dws `mail +thread` / `mail thread get` → `mail/get_thread`）。只读。 |
| `get_user` | `mail_user_get` | 按完整企业邮箱精确查员工（dws `mail user get` → `mail/get_user_by_org_email`）。只读。 |
| `list_allowed_senders` | `mail_allow_list` | 个人收信白名单（dws `mail allow-list list` → `mail/list_mailbox_allowlist`）。只读。 |
| `list_attachments` | `mail_attachment_list` | 列出邮件附件（dws `mail attachment list` → `mail/list_mail_attachments`）。只读。 |
| `list_blocked_senders` | `mail_block_list` | 个人收信黑名单（dws `mail block-list list` → `mail/list_mailbox_blocklist`）。只读。 |
| `list_calendar_events` | `mail_calendar_events` | 日历时间范围内的日程（dws `mail calendar-event list` → `mail/list_mailbox_calendar_events`）。只读。 |
| `list_calendars` | `mail_calendar_list` | 用户可访问的邮箱日历（dws `mail calendar list` → `mail/list_mailbox_calendars`）。只读。 |
| `list_contacts` | `mail_contact_list` | 列出邮件联系人（dws `mail +contact-list` / `mail contact list` → `mail/list_user_mail_contacts`）。只读。 |
| `list_folders` | `mail_folder_list` | 列出顶层或某父文件夹下的子文件夹（dws `mail +folder-list` / `mail folder list` → `mail/list_folders`）。只读。 |
| `list_mailboxes` | `mail_mailbox_list` | 当前用户的邮箱地址（dws `mail mailbox list` → `mail/list_user_mailboxes`）。只读。 |
| `list_mails` | `mail_message_list` | 列出文件夹里的邮件（dws `mail message list`：拼 `folderId:<id>` 调 `mail/search_emails`）。只读。 |
| `list_recent` | `mail_recent` | 近期邮件会话摘要（dws `mail +recent-mail` → `mail/list_mailbox_threads`）。只读。 |
| `list_rules` | `mail_rule_list` | 个人收信规则（dws `mail rule list` → `mail/list_mail_rules`）。只读。 |
| `list_shared_mailboxes` | `mail_shared_with_me` | 共享给我的邮箱（dws `mail mailbox shared-with-me` → `mail/list_shared_with_me`）。只读。 |
| `list_tags` | `mail_tag_list` | 列出邮件标签（dws `mail +tag-list` / `mail tag list` → `mail/list_tags`）。只读。 |
| `list_templates` | `mail_template_list` | 列出邮件模板（dws `mail +template-list` / `mail template list` → `mail/list_user_message_templates`）。只读。 |
| `list_threads` | `mail_thread_list` | 列出文件夹下的邮件会话（dws `mail +thread-list` / `mail thread list` → `mail/list_mailbox_threads`）。只读。 |
| `list_unread` | `mail_unread` | 未读邮件摘要（dws `mail +unread-mail`：KQL `isRead:false` 调 `mail/search_emails`）。只读，不改已读状态。 |
| `recall_mail` | `mail_recall` | 撤回已发送的邮件（dws `mail sent-message recall` → `mail/recall_sent_message`）。 |
| `remove_allowed_senders` | `mail_allow_list_remove` | 移除白名单（dws `mail allow-list remove` → `mail/remove_mailbox_allowlist`）。 |
| `remove_blocked_senders` | `mail_block_list_remove` | 移除黑名单（dws `mail block-list remove` → `mail/remove_mailbox_blocklist`）。 |
| `reorder_rules` | `mail_rule_adjust` | 调整收信规则顺序（dws `mail rule adjust` → `mail/adjust_mail_rule`）。`direction`：up / down。 |
| `reply_all_mail` | `mail_reply_all` | 回复所有人（dws `mail message reply-all`：`create_replyall_draft` → 上传附件 → `send_draft`）。 |
| `reply_mail` | `mail_reply` | 回复邮件（dws `mail message reply`：`create_reply_draft` → 上传附件 → `send_draft`）。 |
| `search_mail_ids` | `mail_message_search` | KQL 搜索邮件，只返回 ID 与元信息（dws `mail message search` → `mail/search_emails`）。只读。 |
| `search_mails` | `mail_search` | 按 KQL 搜邮件并投影摘要（dws `mail +search-mail` → `mail/search_emails`）。只读。`size` 1-100，默认 20。 |
| `search_users` | `mail_user_search` | 按关键词或工号搜企业邮箱用户（dws `mail +user-search` / `mail user search` → `mail/search_mail_users`）。只读。 |
| `send_draft` | `mail_draft_send` | 发送草稿（dws `mail draft send` → `mail/send_draft`，saveToSentItems=true）。 |
| `send_mail` | `mail_send` | 发邮件（dws `mail message send`）。无附件时调 `mail/send_email`；有 `attachments` / `inline_attachments` 时 建草稿 → 上传附件 → `mail/send_dr |
| `share_mail_to_chat` | `mail_share_to_chat` | 把邮件分享到 IM 聊天（dws `mail message share-to-chat` → `mail/share_message_to_chat`）。 |
| `trash_thread` | `mail_thread_trash` | 删除会话，**不可撤销**（dws `mail thread trash` → `mail/trash_mailbox_thread`）。 |
| `triage_inbox` | `mail_triage` | 收件箱摘要或按 KQL 筛选（dws `mail +triage` → `mail/search_emails`）。只读。 |
| `update_auto_reply` | `mail_auto_reply_update` | 设置自动回复（dws `mail auto-reply update` → `mail/update_auto_reply`）。 |
| `update_contact` | `mail_contact_update` | 更新邮件联系人（dws `mail contact update` → `mail/update_user_mail_contact`）。 |
| `update_draft` | `mail_draft_update` | 更新草稿（dws `mail draft update` → `mail/update_draft`）。有附件时更新草稿 → 上传附件 → 返回 `mail/get_email_by_message_id` 的草稿详情。 |
| `update_folder` | `mail_folder_update` | 重命名文件夹（dws `mail folder update` → `mail/update_mail_folder`）。 |
| `update_rule` | `mail_rule_update` | 更新收信规则（dws `mail rule update` → `mail/update_mail_rule`）。 |
| `update_tag` | `mail_tag_update` | 重命名标签（dws `mail tag update` → `mail/update_mail_tag`）。 |
| `update_template` | `mail_template_update` | 更新模板（dws `mail template update` → `mail/update_user_message_template`），仅草稿模板可更新。 |
| `update_template_verified` | `mail_template_update_verified` | 更新草稿模板并按原 ID 读回核对（dws `mail +template-update`）。name / subject / body 至少一个是 Some。 |
| `update_thread` | `mail_thread_update` | 修改单个会话（dws `mail thread update` → `mail/update_mailbox_thread`）。 |
| `verify_mail` | `mail_verify` | 按 internetMessageId 查邮件发送状态（dws `mail message verify` → `mail/get_email_by_internet_message_id`）。只读。 |

## 审批 `bot.oa()`

| 方法 | 旧名 | 说明 |
|---|---|---|
| `add_cc` | `oa_cc_noticer` | 给审批实例追加抄送人（dws `oa approval oa-cc-noticer`）→ `oa/oa_cc_noticer`。写操作。 |
| `add_comment` | `oa_comment` | 给审批实例添加评论（dws `oa approval oa-comments`）→ `oa/dingflow_comments`。写操作。 |
| `append_task` | `oa_append_task` | 对审批任务加签（dws `oa approval append-task`）→ `oa/append_task`。写操作。 |
| `approve` | `oa_approve` | 同意审批（dws `oa approval approve`）→ `oa/approve_processInstance`。写操作；taskId 以数字传给服务端。 |
| `approve_by_keyword` | `oa_approve_by` | 按关键词一键同意我的一条待审批单据（dws `oa +approve-by`）。高风险写操作。 |
| `authorize_attachment_download` | `oa_attachment_authorize_download` | 授权当前用户下载审批钉盘文件（dws `oa approval attachment authorize-download`）→ `oa/auth_download_file`。写操作。 |
| `authorize_attachment_preview` | `oa_attachment_authorize_preview` | 授权当前用户预览审批附件（dws `oa approval attachment authorize-preview`）→ `oa/auth_preview_attachment`。写操作。 |
| `create_instance` | `oa_create_instance` | 发起审批实例（dws `oa approval create-instance`）→ `oa/start_process_instance`。高风险写操作（会创建真实业务数据）。 |
| `create_template` | `oa_template_create` | 创建审批模板（dws `oa approval template create`）→ `oa/create_process_template`。写操作。 |
| `get_approval` | `oa_approval_detail` | 获取审批实例详情（dws `oa approval detail`）→ `oa/get_processInstance_detail`，原样返回。 |
| `get_attachment_download_url` | `oa_attachment_download_url` | 获取审批附件临时下载链接（dws `oa approval attachment download-url`）→ `oa/get_attachment_download_url`。 |
| `get_ding_info` | `oa_ding_info` | 获取审批任务的被催办人 userId（dws `oa approval ding-info`）→ `oa/oa_ding_user`，原样返回。 |
| `get_done_summary` | `oa_done_approvals` | 我已处理审批的首页摘要（dws `oa +done-approvals`）→ `oa/get_done_tasks`。 |
| `get_forecast_process` | `oa_forecast_process` | 根据表单值预测审批流程与自选节点（dws `oa approval forecast-process`）→ `oa/forecast_process`，原样返回。 |
| `get_form_schema` | `oa_form_schema` | 查询审批模板的表单 Schema（dws `oa approval form-schema`）→ `oa/get_process_schema`，原样返回。 |
| `get_pending_summary` | `oa_pending` | 近 90 天待我审批的首页摘要（dws `oa +pending`）→ `oa/get_todo_tasks`。 |
| `get_template` | `oa_template_detail` | 获取审批模板详情（表单 Schema 与流程配置）（dws `oa approval template detail`）→ `oa/get_template_detail` （`processCodes: [code]`）。返回 `{tem |
| `list_approval_records` | `oa_approval_records` | 获取审批操作记录（dws `oa approval records`）→ `oa/get_processInstance_records`，原样返回。 |
| `list_approval_tasks` | `oa_approval_tasks` | 查询某实例里待我审批的任务 ID（dws `oa approval tasks`）→ `oa/list_pending_tasks`，原样返回。 |
| `list_cc_approvals` | `oa_list_cc` | 查询抄送我的审批（dws `oa +list-cc` / `oa approval list-cc`）→ `oa/get_noticed_instances`。 |
| `list_executed_approvals` | `oa_list_executed` | 查询我已处理过的审批（dws `oa +list-executed` / `oa approval list-executed`）→ `oa/get_done_tasks`。 |
| `list_forms` | `oa_list_forms` | 列出我可见的审批表单（dws `oa +list-forms` / `oa approval list-forms`）→ `oa/list_user_visible_process`。 |
| `list_initiated_approvals` | `oa_list_initiated` | 按 processCode 与时间窗查询我发起的实例（dws `oa approval list-initiated`）→ `oa/list_initiated_instances`。 |
| `list_instances_by_admin` | `oa_list_by_admin` | 以管理员身份查询某模板的审批实例（dws `oa approval list-by-admin`）→ `oa/get_process_instances_by_admin`，原样返回。 |
| `list_my_initiated` | `oa_my_initiated` | 列出我发起的审批（dws `oa +my-initiated`）→ `oa/get_submitted_instances`。 |
| `list_pending_approvals` | `oa_list_pending` | 查询待我处理的审批（dws `oa +list-pending` / `oa approval list-pending`）→ `oa/get_todo_tasks`。 |
| `list_revert_activities` | `oa_revert_activities` | 查询审批任务可退回的节点（dws `oa approval revert-activities`）→ `oa/get_inst_revert_activities`，原样返回。 |
| `list_submitted_approvals` | `oa_list_submitted` | 查询我已发起的审批（dws `oa +list-submitted` / `oa approval list-submitted`）→ `oa/get_submitted_instances`。 |
| `list_templates` | `oa_template_list` | 查询我在当前组织可管理的审批模板（dws `oa approval template list`）→ `oa/list_manage_templates`。 |
| `redirect_task` | `oa_redirect_task` | 转交审批任务（dws `oa approval redirect-task`）→ `oa/redirect_task`。写操作。 |
| `reject` | `oa_reject` | 拒绝审批（dws `oa approval reject`）→ `oa/reject_processInstance`。写操作。 |
| `revert_task` | `oa_revert_task` | 退回审批任务到审批人或发起人（dws `oa approval revert-task`）→ `oa/revert_task`。写操作。 |
| `revoke` | `oa_revoke` | 撤销我已发起的审批（dws `oa approval revoke`）→ `oa/revoke_processInstance`。高风险写操作。 |
| `search_forms` | `oa_search_forms` | 按关键字搜索我可见的审批表单（dws `oa +search-forms` / `oa approval search-forms`）→ `oa/search_form`。 |
| `update_template` | `oa_template_update` | 更新审批模板（dws `oa approval template update`）→ `oa/update_process_template`。写操作。 |
| `upload_attachment` | `oa_attachment_upload` | 上传本地文件为审批附件（dws `oa approval attachment upload`）：`oa/init_attachment_upload_info` → HTTP PUT → `oa/commit_attachment_upl |
| `upload_image` | `oa_image_upload` | 上传本地图片供审批图片控件（DDPhotoField）使用（dws `oa approval image upload`）→ `dingtalk-file/upload_media`（bizType `approval_image`）。写操 |

## 日志 `bot.report()`

| 方法 | 旧名 | 说明 |
|---|---|---|
| `cancel_scheduled_report` | `report_scheduled_cancel` | 取消一条未发送的定时日志（dws `report +scheduled-cancel` / `report scheduled cancel`） |
| `get_latest_report` | `report_latest` | 读取我最近提交的一篇日志详情（dws `report +report-latest`）。 |
| `get_report` | `report_entry_get` | 读取单份日志正文（dws `report entry get` / 废弃别名 `report detail`）→ `report/get_report_entry_details`。 |
| `get_report_stats` | `report_entry_stats` | 读取单份日志的已读统计（dws `report entry stats` / 废弃别名 `report stats`）→ `report/get_report_statistics_by_id`。 |
| `get_template` | `report_template_get` | 读取单个日志模板的字段定义（dws `report template get` / 废弃别名 `report template detail`） |
| `list_received_reports` | `report_inbox_list` | 列出我收到的日志（dws `report +inbox-list`，兼容 `report inbox list` / 废弃别名 `report list`） |
| `list_scheduled_reports` | `report_scheduled_list` | 列出我未发送的定时日志（dws `report +scheduled-list` / `report scheduled list`） |
| `list_sent_reports` | `report_outbox_list` | 列出我发出的日志（dws `report +outbox-list`，兼容 `report outbox list` / 废弃别名 `report sent`、`report created`） |
| `list_templates` | `report_template_list` | 获取当前用户可用的日志模板列表（dws `report template list`）→ `report/get_available_report_templates`，原样返回。 |
| `search_templates` | `report_template_search` | 按名称搜索可用日志模板（dws `report +template-search`）→ `report/get_available_report_templates`， 本地按名称不区分大小写包含匹配。返回 `{count, templat |
| `submit_report` | `report_entry_submit` | 按模板提交一份日志（dws `report entry submit` / 废弃别名 `report create`）→ `report/create_report`。写操作。 |

## 考勤 `bot.attendance()`

| 方法 | 旧名 | 说明 |
|---|---|---|
| `calculate_approval_duration` | `attendance_calculate_approve_duration` | 按考勤规则计算审批时长（dws `attendance +calculate-approve-duration`）。返回 `{value}`。 |
| `calculate_leave_duration` | `attendance_leave_duration` | 计算请假时长（dws `attendance approve leave-duration`）。原样返回服务端时长、detailList 与 compressedValue。 |
| `correct_check_record` | `attendance_boss_check` | BOSS 改签打卡记录（dws `attendance +boss-check` / `attendance boss-check`）。写操作，原样返回。 |
| `create_class` | `attendance_create_class` | 创建班次（dws `attendance +create-class` / `attendance class create`）。写操作，原样返回。 |
| `create_group` | `attendance_create_group` | 创建考勤组（dws `attendance +create-group` / `attendance group create`）。写操作，原样返回。 |
| `get_adjustment_rule` | `attendance_get_adjustment_rule` | 查询补卡规则详情（dws `attendance +get-adjustment-rule` / `attendance adjustment get`）。返回 `{value}`。 |
| `get_approval_template` | `attendance_get_approve_template` | 查询考勤审批提交链接（dws `attendance +get-approve-template` / `attendance approve templates`）。 |
| `get_check_companion_schedules` | `attendance_check_companion_schedules` | 校验出差 / 外出同行人班次（dws `attendance +check-companion-schedules`）。 |
| `get_class` | `attendance_get_class` | 查询班次详情（dws `attendance +get-class` / `attendance class get`）。返回 `{value}`。 |
| `get_complex_overtime_setting` | `attendance_get_complex_overtime_setting` | 查询员工适用的复杂加班规则（dws `attendance +get-complex-overtime-setting`）。返回 `{value}`。 |
| `get_global_setting` | `attendance_get_global_setting` | 查询全局规则设置（dws `attendance +get-global-setting` / `attendance globalsetting get`，仅管理员）。原样返回。 |
| `get_group` | `attendance_get_group` | 查询考勤组全量信息（dws `attendance +get-group` / `attendance group get`）。原样返回。 |
| `get_group_filtered` | `attendance_get_group_filtered` | 按需查询考勤组成员 / 地址 / 蓝牙 / Wifi（dws `attendance +get-group-filtered` / `attendance group filtered-get`）。原样返回。 |
| `get_leave_balance` | `attendance_get_leave_balance` | 查询员工假期余额（dws `attendance +get-leave-balance` / `attendance vacation balance`）。原样返回。 |
| `get_leave_check` | `attendance_leave_check` | 提交前校验请假资格（dws `attendance approve leave-check`）。 |
| `get_my_attendance` | `attendance_my_attendance` | 我今天的打卡流水（dws `attendance +my-attendance`）。 |
| `get_my_attendance_this_month` | `attendance_this_month` | 我本月的打卡流水（dws `attendance +this-month`）。 |
| `get_overtime_rule` | `attendance_get_overtime_rule` | 查询加班规则详情（dws `attendance +get-overtime-rule` / `attendance overtime get`）。返回 `{value}`。 |
| `get_record` | `attendance_get_record` | 查询个人某天考勤详情（dws `attendance record get`，`attendance` 服务）。原样返回。 |
| `get_rules` | `attendance_get_rules` | 查询考勤组与考勤规则（dws `attendance rules`，`attendance` 服务）。原样返回。 |
| `get_schedule` | `attendance_get_schedule` | 获取指定用户的排班记录（dws `attendance +get-schedule` / `attendance schedule get`）。 |
| `get_self_setting` | `attendance_get_self_setting` | 查询个人规则设置（dws `attendance +get-self-setting` / `attendance selfsetting get`）。返回 `{value}`。 |
| `get_summary` | `attendance_get_summary` | 查询个人考勤统计摘要（dws `attendance +get-summary` / `attendance summary`）。返回 `{value}`。 |
| `get_supply_check` | `attendance_supply_check` | 提交前校验补卡资格（dws `attendance approve supply-check`）。 |
| `import_schedule` | `attendance_import_schedule` | 导入排班记录到排班制考勤组（dws `attendance +import-schedule` / `attendance schedule import`）。写操作。 |
| `list_approvals` | `attendance_list_approve` | 查询用户考勤审批单（dws `attendance +list-approve` / `attendance approve list`）。 |
| `list_check_records` | `attendance_check_record` | 查询打卡流水（dws `attendance +check-record` / `attendance check record`）。 |
| `list_check_results` | `attendance_check_result` | 查询打卡结果（dws `attendance +check-result` / `attendance check result`）。 |
| `list_checkin_records` | `attendance_get_checkin_record` | 查询员工签到记录（dws `attendance +get-checkin-record` / `attendance checkin records`）。 |
| `list_leave_records` | `attendance_get_leave_records` | 查询员工假期余额变更记录（dws `attendance +get-leave-records` / `attendance vacation records`）。 |
| `list_leave_types` | `attendance_list_leave_types` | 查询当前用户假期规则列表（dws `attendance +list-leave-types` / `attendance vacation types`）。 |
| `list_leave_types_with_balance` | `attendance_leave_types_with_balance` | 查询可用假期类型及余额（dws `attendance approve leave-types`）。原样返回。 |
| `list_report_columns` | `attendance_list_report_columns` | 获取企业考勤报表字段列表（dws `attendance +list-report-columns` / `attendance report columns`）。原样返回。 |
| `list_shifts` | `attendance_list_shifts` | 批量查询员工班次信息（dws `attendance shift list`，`attendance` 服务）。原样返回。 |
| `list_supply_plans` | `attendance_supply_plans` | 匹配补卡目标异常班次（dws `attendance approve supply-plans`）。原样返回。 |
| `query_report_data` | `attendance_query_report_data` | 按字段查询考勤报表数据（dws `attendance +query-report-data` / `attendance report query-data`）。 |
| `query_report_leave` | `attendance_query_report_leave` | 查询用户假期数据（dws `attendance +query-report-leave` / `attendance report query-leave`）。原样返回。 |
| `save_global_setting` | `attendance_save_global_setting` | 更新全局规则设置（dws `attendance globalsetting save`，仅管理员）。写操作，原样返回。 |
| `save_leave_balance` | `attendance_save_leave_balance` | 设置员工假期余额（dws `attendance +save-leave-balance` / `attendance vacation save-balance`）。写操作，原样返回。 |
| `save_self_setting` | `attendance_save_self_setting` | 更新本人个人规则设置（dws `attendance selfsetting save`）。写操作，原样返回。 |
| `search_adjustment_rules` | `attendance_search_adjustment_rule` | 搜索补卡规则（dws `attendance +search-adjustment-rule` / `attendance adjustment search`）。 |
| `search_classes` | `attendance_search_class` | 搜索可管理的班次（dws `attendance +search-class` / `attendance class search`）。 |
| `search_groups` | `attendance_search_group` | 搜索可管理的考勤组（dws `attendance +search-group` / `attendance group search`）。 |
| `search_overtime_rules` | `attendance_search_overtime_rule` | 搜索加班规则（dws `attendance +search-overtime-rule` / `attendance overtime search`）。 |
| `update_class` | `attendance_update_class` | 更新班次（dws `attendance +update-class` / `attendance class update`）。写操作，原样返回。 |
| `update_group` | `attendance_update_group` | 更新考勤组配置（dws `attendance +update-group` / `attendance group update`）。写操作，原样返回。 |
| `update_group_members` | `attendance_update_group_members` | 更新考勤组成员（dws `attendance +update-group-members` / `attendance group update-members`）。写操作，原样返回。 |
| `update_leave_type` | `attendance_update_leave_type` | 更新假期规则（dws `attendance +update-leave-type` / `attendance vacation update-type`）。写操作，原样返回。 |

## AI 表格 `bot.aitable()`

| 方法 | 旧名 | 说明 |
|---|---|---|
| `add_role_members` | `aitable_role_members_add` | 向自定义角色增量追加成员，不移除现有成员（dws `aitable +role-members-add` / `aitable advperm role-members-add`）。 |
| `apply_view_preset` | `aitable_view_preset_apply` | 按视图精确名称幂等创建或更新预设（dws `aitable +view-preset-apply`）。 |
| `arrange_dashboard` | `aitable_dashboard_arrange` | 统一按行重排仪表盘图表位置和尺寸（dws `aitable +dashboard-arrange` / `aitable dashboard arrange`）。 |
| `ask_question` | `aitable_ask` | 用自然语言向 AI 表格提问统计类问题（dws `aitable ask`）。 |
| `batch_create_charts` | `aitable_chart_batch_create` | 批量提交图表，保留逐项状态，不读回（dws 原子命令 `aitable chart batch-create`）。 |
| `batch_create_records` | `aitable_record_batch_create` | 批量新增记录（dws `aitable +record-batch-create`）：不接受 recordId；100 条分片，每批固定 clientToken， 回执不确定时只读 `get_record_write_result` 对账， |
| `batch_read` | `aitable_read_batch` | 集中执行 1～20 个同一 Base 的独立只读查询（dws `aitable +read-batch`）：工具限于 get_base / get_tables / get_fields / get_views / get_dashboar |
| `batch_update_records` | `aitable_record_batch_update` | 把同一份 cells 应用到多条记录（dws `aitable record batch-update` → `update_records`）：1～100 个 recordId。 |
| `bootstrap_base` | `aitable_base_bootstrap` | 一次创建 Base、数据表和字段，逐层读回验证（dws `aitable +base-bootstrap`）。 |
| `bootstrap_table` | `aitable_table_bootstrap` | 在已有 Base 中一次创建数据表和字段，按 15 个分片并读回验证（dws `aitable +table-bootstrap`）。 |
| `bulk_patch_records` | `aitable_record_bulk_patch` | 完整查询目标记录后批量合并同一组 cells（dws `aitable +record-bulk-patch`）：必须显式提供 filters / query / record_ids / all 之一，`max_matches` 写前上限 |
| `copy_base` | `aitable_base_copy` | 复制 Base，可选重命名，并读回验证新 Base（dws `aitable +base-copy`；也覆盖 `aitable base copy`）。 |
| `copy_role` | `aitable_role_copy` | 复制自定义角色配置（不复制成员）（dws `aitable +role-copy` / `aitable advperm role-copy`）。 |
| `copy_table` | `aitable_table_copy` | 跨 Base 复制一张表的可重建字段结构，可选复制全部记录（dws `aitable +table-copy`）。 |
| `create_api_key` | `aitable_api_key_create` | 为 Base 创建 SQL Sheet API Key（dws `aitable supabase api-key create`，旧路径 `aitable api-key create`）。 |
| `create_app_block` | `aitable_app_block_create` | 创建应用 Widget 并独立核对配置和 48 列布局（dws `aitable +app-block-create`）。 |
| `create_app_page` | `aitable_app_page_create` | 新建应用仪表盘页面并按返回 ID 读回名称（dws `aitable +app-page-create`）。 |
| `create_app_page_raw` | `aitable_app_page_create_raw` | 创建应用页面（dws 原子命令 `aitable app page create`，不读回核对）。 |
| `create_app_widget` | `aitable_app_widget_create` | 创建应用页面 Widget（dws 原子命令 `aitable app widget create`，不读回核对）。 |
| `create_base` | `aitable_base_create` | 创建 Base（dws `aitable base create` / `aitable create`）。 |
| `create_chart` | `aitable_chart_create` | 创建图表并独立核对配置和布局（dws `aitable +chart-create`）。 |
| `create_chart_raw` | `aitable_chart_create_raw` | 创建图表，不读回核对（dws 原子命令 `aitable chart create`）。 |
| `create_charts` | `aitable_charts_create` | 一次编排 1～20 张图表并按真实 ID 验证完整配置与显式布局（dws `aitable +charts-create`）。 |
| `create_comment` | `aitable_comment_create` | 在记录上创建评论（dws `aitable comment create` → `create_comment`，非幂等；超时先 list 对账）。 |
| `create_dashboard` | `aitable_dashboard_create` | 创建仪表盘并独立核对新 ID 与名称（dws `aitable +dashboard-create`）。 |
| `create_dashboard_raw` | `aitable_dashboard_create_raw` | 创建仪表盘，不读回核对（dws 原子命令 `aitable dashboard create`）。 |
| `create_datasource` | `aitable_datasource_create` | 为指定 AI 表格创建数据源同步配置（创建数据源表并触发首次全量同步） |
| `create_field` | `aitable_field_create` | 批量新增字段：15 个分片，核对新字段 ID、类型与配置（dws `aitable +field-create`）。 |
| `create_field_atomic` | `aitable_field_create_atomic` | 在已有表中批量新增字段，单次最多 15 个，允许部分成功（dws 原子命令 `aitable field create`，含 `--wait`）。 |
| `create_field_group` | `aitable_field_group_create` | 为指定字段创建列编组（dws `aitable field-group create`）。 |
| `create_form` | `aitable_form_create` | 创建表单视图（dws `aitable form create`）：表单专用接口 create_form_view。 |
| `create_form_questions` | `aitable_form_questions_create` | 向表单添加题目，即在数据表中创建字段（dws `aitable form questions create`，等价于 `aitable field create`）。 |
| `create_form_verified` | `aitable_form_create_verified` | 创建表单并按新 viewId 核对名称（dws `aitable +form-create`）。 |
| `create_import_upload` | `aitable_import_upload` | 为导入任务申请 OSS 直传地址（dws `aitable import upload` / `+import-upload` → `prepare_import_upload`）： `file_size` 必须 > 0；可选 tableN |
| `create_record` | `aitable_record_create` | 新增记录（dws `aitable record create` → `create_records`）：records 为 JSON 数组（单次最多 100，服务端校验）； 可选 UUID v4 clientToken；回执中 `newR |
| `create_record_primary_doc` | `aitable_record_primary_doc_create` | 为记录创建主键文档（dws `aitable +record-primary-doc-create` / `record primary-doc-create` → `create_cell_doc`，幂等；fieldId 须为 prima |
| `create_role` | `aitable_role_create` | 创建自定义角色（dws `aitable +role-create` / `aitable advperm role-create`）。`name` 必填。 |
| `create_section` | `aitable_section_create` | 创建文件夹（分区）（dws `aitable +section-create` / `aitable section create`）。 |
| `create_sub_record` | `aitable_record_create_sub` | 在父记录下创建子记录（dws `aitable record create-sub` → `create_sub_records`）：1～100 条，每项 cells 为对象。 |
| `create_table` | `aitable_table_create` | 在 Base 中新建数据表（可附带初始字段）（dws `aitable table create`，含 `--wait`）。 |
| `create_view` | `aitable_view_create` | 创建视图（dws `aitable view create`）：校验 viewType，--config 写入前做与 view update filter 相同的校验归一。 |
| `create_workflow` | `aitable_workflow_create` | 创建并发布自动化工作流（dws `aitable workflow create`）。 |
| `delete_app_block` | `aitable_app_block_delete` | 删除应用 Widget 并核对其所属页面列表（dws `aitable +app-block-delete` / `aitable app widget delete`）。 |
| `delete_app_page` | `aitable_app_page_delete` | 删除应用页面并核对完整页面目录中已不存在（dws `aitable +app-page-delete` / `aitable app page delete`）。 |
| `delete_base` | `aitable_base_delete` | 删除 Base（不可逆）（dws `aitable +base-delete` / `aitable base delete`）。dws 的 `--yes` 确认未移植。 |
| `delete_chart` | `aitable_chart_delete` | 删除图表及其布局项（不可逆）（dws `aitable +chart-delete` / `aitable chart delete`）。 |
| `delete_comment` | `aitable_comment_delete` | 删除本人评论（dws `aitable comment delete` → `delete_comment`，不可恢复）。 |
| `delete_dashboard` | `aitable_dashboard_delete` | 删除仪表盘（级联删除其 chart，不可逆）（dws `aitable +dashboard-delete` / `aitable dashboard delete`）。 |
| `delete_field` | `aitable_field_delete` | 删除字段（不可逆）（dws `aitable +field-delete` / `aitable field delete`）。 |
| `delete_form` | `aitable_form_delete` | 删除表单视图（dws `aitable +form-delete` / `aitable form delete`，不可逆）。 |
| `delete_form_questions` | `aitable_form_questions_delete` | 从表单删除题目，即删除表字段，不可逆（dws `aitable form questions delete`，等价于 `aitable field delete`）。 |
| `delete_record` | `aitable_record_delete` | 删除行记录（dws `aitable record delete` → `delete_records`，`confirm=true`，不可逆）。 |
| `delete_records_verified` | `aitable_record_delete_verified` | 批量删除记录（dws `aitable +record-delete`）：先按 ID 预查实际存在的记录，按 100 条分片 `delete_records`，每批读回确认已不存在；失败时给出 nextOffset。 |
| `delete_role` | `aitable_role_delete` | 删除自定义角色（不可逆）（dws `aitable +role-delete` / `aitable advperm role-delete`）。 |
| `delete_section` | `aitable_section_delete` | 删除文件夹（dws `aitable +section-delete` / `aitable section delete`）。 |
| `delete_table` | `aitable_table_delete` | 删除数据表（不可逆）（dws `aitable +table-delete` / `aitable table delete`）。 |
| `delete_view` | `aitable_view_delete` | 删除视图（dws `aitable +view-delete` / `aitable view delete`，不可逆；不可删最后一个 / 锁定视图）。 |
| `deploy_workflow` | `aitable_workflow_deploy` | 创建或更新完整 workflow-dsl/v1 并验证（dws `aitable +workflow-deploy`）。 |
| `diagnose_dashboard` | `aitable_dashboard_diagnose` | 只读检查根布局几何、指定区域覆盖及声明设计差异（dws `aitable +dashboard-diagnose`）。 |
| `disable_advperm` | `aitable_advperm_disable` | 关闭 Base 高级权限总开关，所有自定义角色失效（dws `aitable +advperm-disable` / `aitable advperm disable`）。 |
| `disable_workflow` | `aitable_workflow_disable` | 禁用工作流（dws `aitable +workflow-disable` / `aitable workflow disable`，影响业务自动化）。 |
| `download_record_attachment` | `aitable_record_download_attachment` | 按单元格中的准确 resourceId 下载附件（dws `aitable +record-download-attachment`）：重新读取该附件的 签名地址，下载到工作目录内（不覆盖），校验字节数并返回 SHA256。 |
| `duplicate_view` | `aitable_view_duplicate` | 复制视图（dws `aitable +view-duplicate` / `aitable view duplicate`）：`new_name` 可选。 |
| `enable_advperm` | `aitable_advperm_enable` | 开启 Base 高级权限总开关（dws `aitable +advperm-enable` / `aitable advperm enable`）。 |
| `enable_workflow` | `aitable_workflow_enable` | 启用工作流（dws `aitable +workflow-enable` / `aitable workflow enable`）。 |
| `export_data` | `aitable_export_data` | 导出 AI 表格数据（dws `aitable export data` / `+export-data` → `export_data`）：不传 task_id 时按 scope / format 创建任务；未显式 `timeout_ms |
| `find_record` | `aitable_find_record` | 在指定数据表里按关键词全文查记录（dws `aitable +find-record`）；`query` 省略时返回前若干条。 |
| `get_app` | `aitable_app_get` | 获取 Base 唯一应用模式 App（dws `aitable +app-get` / `aitable app get`）。 |
| `get_app_block` | `aitable_app_block_get` | 读取准确应用 Widget 配置与布局（dws `aitable +app-block-get` / `aitable app widget get`）。 |
| `get_app_page` | `aitable_app_page_get` | 读取准确应用页面及组件摘要（dws `aitable +app-page-get` / `aitable app page get`）。 |
| `get_base` | `aitable_base_get` | Base 目录信息：tables / dashboards 摘要（dws `aitable +base-get` / `aitable base get` / `aitable info`）。 |
| `get_base_primary_doc_id` | `aitable_base_get_primary_doc_id` | 查询记录主键文档是否存在及其 dentryUuid（dws `aitable +base-get-primary-doc-id` / `aitable base get-primary-doc-id`）。优先 `get_cell_doc`， |
| `get_chart` | `aitable_chart_get` | 获取图表详情（dws `aitable +chart-get` / `aitable chart get`）。 |
| `get_chart_share` | `aitable_chart_share_get` | 查询图表分享配置（dws `aitable +chart-share-get` / `aitable chart share get`）。 |
| `get_chart_widgets_example` | `aitable_chart_widgets_example` | 获取所有图表类型的 widget config 示例（dws `aitable +chart-widgets-example` / `aitable chart widgets-example`）。 |
| `get_dashboard` | `aitable_dashboard_get` | 获取仪表盘详情（dws `aitable +dashboard-get` / `aitable dashboard get`）。 |
| `get_dashboard_config_example` | `aitable_dashboard_config_example` | 获取 dashboard config 的结构示例（dws `aitable +dashboard-config-example` / `aitable dashboard config-example`）。 |
| `get_dashboard_share` | `aitable_dashboard_share_get` | 查询仪表盘分享配置（dws `aitable +dashboard-share-get` / `aitable dashboard share get`）。 |
| `get_datasource_config` | `aitable_datasource_get_config` | 获取数据源表的同步配置信息（dws `aitable +datasource-get-config` / `aitable datasource get-config`）。 |
| `get_datasource_fields` | `aitable_datasource_get_fields` | 获取指定数据源来源的可同步字段列表（dws `aitable +datasource-get-fields` / `aitable datasource get-fields`）。 |
| `get_datasource_sync_status` | `aitable_datasource_sync_status` | 按任务 ID 查询数据源表同步任务状态（单次 1～5 个） |
| `get_field_task_status` | `aitable_field_task_status` | 一次只读查询本轮 AI 固定目标的逐行状态，不重新触发 AI（dws `aitable field task-status`）。返回 MCP `data`。 |
| `get_fields` | `aitable_field_get` | 批量获取字段详情（含类型相关完整配置）（dws `aitable +field-get` / `aitable field get` / `field list`）。 |
| `get_form` | `aitable_form_get` | 获取单个表单视图（dws `aitable form get`）：拉 list_form_views 后按 viewId 精确筛出单条，data 即该表单对象。 |
| `get_form_share` | `aitable_form_share_get` | 读取表单分享配置（dws `aitable +form-share-get` / `aitable form share get`）。 |
| `get_form_share_url` | `aitable_form_share_url` | 获取可复制的表单分享链接（dws `aitable form share url`）。 |
| `get_form_verified` | `aitable_form_get_verified` | 按准确 viewId 获取表单及可见题目（dws `aitable +form-get`）。 |
| `get_record` | `aitable_record_get` | 按 recordId 精确获取记录（dws `aitable record get`，`record query --record-ids` 的窄别名，单次最多 100 条）。 |
| `get_record_group_stats` | `aitable_record_group_stats` | 分组 / 去重 / 高级聚合统计（dws `aitable record group-stats` → `query_stats`）： `group` / `sort` 以 JSON 字符串传（sort → `sortDsl`，字段必须出现 |
| `get_record_primary_doc` | `aitable_record_primary_doc_get` | 查询记录主键文档 nodeId（dws `aitable record primary-doc-get`）：`get_cell_doc`，工具不存在时回退 `get_base_primary_doc_id`。 |
| `get_record_primary_doc_strict` | `aitable_record_primary_doc_get_strict` | 查询记录主键文档（dws `aitable +record-primary-doc-get`）：先读字段找 primaryDoc 列、按 ID 确认记录存在， 再调用 `get_cell_doc`（工具不存在时回退 `get_base_pr |
| `get_record_share_links` | `aitable_record_share_links` | 批量获取记录分享链接（dws `aitable +record-share-links`）：去重后每 20 条一批调用 `aitable-helper/get_record_share_url`，合并成 `{base, table, tot |
| `get_record_share_urls` | `aitable_record_share_url` | 批量获取记录分享链接（dws `aitable record share-url` / `+record-share-url` → aitable-helper `get_record_share_url`）：1-20 个 recordId |
| `get_record_stats` | `aitable_record_stats` | 整表或过滤后的字段聚合统计（dws `aitable record stats` → `query_records_stats`）： `stats` 1-20 项、fieldId 不重复、statsType 大写；`sort` 以 JSON |
| `get_role` | `aitable_role_get` | 获取单个角色配置（dws `aitable +role-get` / `aitable advperm role-get`）。 |
| `get_tables` | `aitable_table_get` | 批量获取数据表的表级信息、字段目录与视图目录（dws `aitable +table-get` / `aitable table get` / `table list`）。 |
| `get_view` | `aitable_view_get` | 获取视图完整信息（dws `aitable +view-get`）：返回 `{count, views}`，每项补齐 viewId / viewName / viewType。 |
| `get_view_aggregate` | `aitable_view_get_aggregate` | 获取字段聚合配置（dws `aitable view get aggregate`，仅 Grid）。 |
| `get_view_card` | `aitable_view_get_card` | 获取卡片配置（dws `aitable view get card`）：Kanban→kanbanCard，Gallery→galleryCard。 |
| `get_view_field_widths` | `aitable_view_get_field_widths` | 获取 Grid 列宽（dws `aitable view get field-widths`）：返回 custom.widthMap。 |
| `get_view_fill_color_rule` | `aitable_view_get_fill_color_rule` | 获取条件填色规则（dws `aitable view get fill-color-rule`）：返回 conditionalFormats。 |
| `get_view_filter` | `aitable_view_get_filter` | 获取筛选配置（dws `aitable view get filter`）。 |
| `get_view_frozen_cols` | `aitable_view_get_frozen_cols` | 获取视图冻结列数（dws `aitable +view-get-frozen-cols` / `aitable view get frozen-cols`）。 |
| `get_view_group` | `aitable_view_get_group` | 获取分组配置（dws `aitable view get group`）。 |
| `get_view_hidden_fields` | `aitable_view_get_hidden_fields` | 获取视图隐藏字段（dws `aitable view get hidden-fields`，服务端直接计算）。 |
| `get_view_lock` | `aitable_view_get_lock` | 获取视图锁定状态（dws `aitable +view-get-lock` / `aitable view get lock`）。 |
| `get_view_raw` | `aitable_view_get_raw` | 获取视图详情原始响应（dws `aitable view get`）：不做投影，原样返回 get_views。 |
| `get_view_row_height` | `aitable_view_get_row_height` | 获取视图行高（dws `aitable +view-get-row-height` / `aitable view get row-height`）。 |
| `get_view_sort` | `aitable_view_get_sort` | 获取排序配置（dws `aitable view get sort`）。 |
| `get_view_timebar` | `aitable_view_get_timebar` | 获取时间条配置（dws `aitable view get timebar`，仅 Gantt）：返回 ganttTimebar。 |
| `get_view_visible_fields` | `aitable_view_get_visible_fields` | 获取可见字段及顺序（dws `aitable view get visible-fields`）：返回 columns。 |
| `get_workflow` | `aitable_workflow_get` | 获取单个工作流详情（dws `aitable +workflow-get` / `aitable workflow get`，含 flowSchema）。 |
| `get_workflow_edit_example` | `aitable_workflow_edit_example` | 获取工作流编辑文档与 workflow-dsl/v1 示例（dws `aitable workflow edit-example`）。 |
| `get_write_result` | `aitable_record_write_result` | 按原 clientToken 只读核对创建分组（dws `aitable +record-write-result` → `get_record_write_result`）： 回执必须绑定原 baseId / tableId / clie |
| `hide_form_field` | `aitable_form_field_hide` | 切换表单字段隐藏 / 显示（dws `aitable +form-field-hide` / `aitable form field hide`）。 |
| `import_data` | `aitable_import_data` | 将已上传文件导入（dws `aitable import data` / `+import-data` → `import_data`）：status=success 成功； pending 返回 `ok=true`、`error_code |
| `import_file` | `aitable_import_file` | 本地文件导入闭环（dws `aitable +import-file`）：`prepare_import_upload` → PUT 文件（只接受审阅过的 OSS 主机与对象路径，不跟随重定向）→ 同一 importId `import_d |
| `inspect_app` | `aitable_app_inspect` | 只读查看已初始化 App（dws 原子命令 `aitable app inspect`）。 |
| `list_api_keys` | `aitable_api_key_list` | 查询 Base 的有效 SQL Sheet API Key 元数据（dws `aitable supabase api-key list`，旧路径 `aitable api-key list`）。 |
| `list_app_blocks` | `aitable_app_block_list` | 列出准确应用页面中的全部 Widget（dws `aitable +app-block-list` / `aitable app widget list`）。 |
| `list_app_pages` | `aitable_app_page_list` | 列出 Base 应用页面（dws `aitable +app-page-list` / `aitable app page list`）。 |
| `list_app_pages_readonly` | `aitable_app_page_list_readonly` | 只读列出应用页面（dws 原子命令 `aitable app page list-readonly`）。 |
| `list_bases` | `aitable_base_list` | 最近访问的 Base 列表（dws `aitable +base-list` / `aitable base list` / `aitable list`）。 |
| `list_chart_templates` | `aitable_chart_templates` | 按类型读取结构化图表模板及服务端原文说明（dws `aitable +chart-templates`）。 |
| `list_chart_templates_raw` | `aitable_chart_templates_raw` | 按类型读取图表模板（dws 原子命令 `aitable chart templates`）。 |
| `list_comments` | `aitable_comment_list` | 分页查询记录评论（dws `aitable comment list` → `list_comments`）：`limit` 1-100（默认 50）→ pageSize， `cursor` → nextToken；返回 `comments |
| `list_dashboards` | `aitable_dashboard_list` | 从完整 Base 目录读取仪表盘列表并验证每项 ID（dws `aitable +dashboard-list`）。 |
| `list_datasource_sources` | `aitable_datasource_list_sources` | 列出指定 Base 下可用的数据源条目（dws `aitable +datasource-list-sources` / `aitable datasource list-sources`）。 |
| `list_empty_sections` | `aitable_section_list_empty` | 列出空文件夹（dws `aitable +section-list-empty` / `aitable section list-empty`）。 |
| `list_field_ai_plugins` | `aitable_field_ai_plugins` | 发现当前数据表可配置的内置 AI 字段插件与配置结构（dws `aitable field ai-plugins`）。返回 MCP `data`。 |
| `list_field_groups` | `aitable_field_group_list` | 查询数据表字段编组及组内字段 ID（dws `aitable field-group list`）。返回 MCP `data`。 |
| `list_form_fields` | `aitable_form_field_list` | 列出表单当前可见字段及配置（dws `aitable +form-field-list` / `aitable form field list`）。 |
| `list_forms` | `aitable_form_list` | 列出数据表下的表单视图（dws `aitable +form-list`）：返回 `{count, forms:[{viewId, viewName, viewType}]}`。 |
| `list_forms_raw` | `aitable_form_list_raw` | 列出表单视图原始响应（dws `aitable form list`）：含 title、createdAt、shareFormUuid、shareFormUrl 等。 |
| `list_nodes` | `aitable_section_list_nodes` | 列出 Base 全部节点（dws `aitable +section-list-nodes` / `aitable section list-nodes`）。 |
| `list_record_history` | `aitable_record_history_list` | 查询单条记录变更历史（dws `aitable record history-list` / `+record-history-list` → aitable-helper `query_record_history`）：`offset`  |
| `list_record_ids` | `aitable_record_ids` | 分页获取记录 ID（dws `aitable record ids` → `query_record_ids`）：`limit` 1-100； 返回 `recordIds` 与 `pagination{endpointExhausted,n |
| `list_roles` | `aitable_role_list` | 列出 Base 下全部角色（含系统角色，`system` 区分）（dws `aitable +role-list` / `aitable advperm role-list`）。 |
| `list_tables` | `aitable_list_tables` | 列出 Base 里的全部数据表（dws `aitable +list-tables`），投影成 `{tables: [{tableId, tableName}]}`。 |
| `list_workflow_history` | `aitable_workflow_history` | 查询工作流执行历史（dws `aitable workflow history`）：返回 totalCount 与 list； run 返回的 executionId 与历史项 instanceId 相同。 |
| `list_workflows` | `aitable_workflow_list` | 列出工作流（dws `aitable +workflow-list`）：投影为 `{count, workflows, hasMore, nextOffset?}`； `all=true` 时有界遍历全部页（附 complete / sca |
| `list_workflows_raw` | `aitable_workflow_list_raw` | 列出工作流原始响应（dws `aitable workflow list`）：`limit` 1-100、`offset` >= 0，均可选，原样透传。 |
| `lock_view` | `aitable_view_lock` | 锁定（默认）或解锁（`off=true`）视图（dws `aitable +view-lock` / `aitable view lock`）。 |
| `move_app_page` | `aitable_app_page_move` | 调整应用页面导航顺序（dws 原子命令 `aitable app page move`）。 |
| `move_fields_to_group` | `aitable_field_group_move_fields` | 把字段移入编组或移出编组（dws `aitable field-group move-fields`）。 |
| `move_node` | `aitable_section_move_node` | 移动节点到其他文件夹 / 位置（dws `aitable +section-move-node` / `aitable section move-node`）。 |
| `notify_form_fillers` | `aitable_form_share_notify` | 通知表单填写人（dws `aitable form share notify`）。会真实触达用户，超时或结果不明时不要重发。 |
| `preview_dashboard` | `aitable_dashboard_preview` | 读取真实布局，预览服务端按行重排的逐卡位置和尺寸变化（dws `aitable +dashboard-preview` / `aitable dashboard preview`）。 |
| `put_attachment` | `aitable_attachment_put` | 上传本地文件并落到附件单元格（dws `aitable +attachment-put`）：读现有单元格（append 要求现有项都有 fileToken）→ 逐个 `prepare_attachment_upload` + HTTP PU |
| `query_data` | `aitable_data_query` | DWS JSON DSL 统一聚合（dws `aitable +data-query`）：`stats` 1-20 项；`group` 非空走 `query_stats` （group / sort 编码为字符串，sort → sortDs |
| `query_empty_records` | `aitable_record_query_empty` | 查询完全没填用户字段的空行（dws `aitable record query-empty` / `+record-query-empty` → aitable-helper `query_empty_records`）：`limit` 为 |
| `query_psql` | `aitable_psql` | 以 PostgreSQL 逻辑表方式查询（dws `aitable psql`）：`list`（-l）→ `otable_pg_list_tables`， `table`（-t）→ `otable_pg_describe_table`，`c |
| `query_records` | `aitable_record_query` | 获取行记录（dws `aitable record query`）：按 ID 取或条件查；`view_id` 先转换为筛选 / 排序； `all` 自动翻页合并（`page_limit` 默认 50，0 不限；未读完返回 `record_q |
| `query_records_strict` | `aitable_record_query_strict` | 查询单表记录（dws `aitable +record-query`）：默认一页（大页 100，失败时回退 20），`all` 在 `max_records` 内完整读取，按 ID 查询按 20 条分片并报告缺失 / 未查询 ID；`exp |
| `query_user_role` | `aitable_role_query_user` | 查询用户在 Base 中实际命中的高级权限角色（dws `aitable +role-query-user` / `aitable advperm role-query-user`）。 |
| `remove_attachment` | `aitable_attachment_remove` | 删除记录附件（dws `aitable attachment remove` → `remove_attachments`）：至少指定 field_id 或 resource_ids； 仅 field_id 清空该字段，仅 resource |
| `remove_attachment_verified` | `aitable_attachment_remove_verified` | 清空附件字段或按文件名 / resourceId 删除并读回（dws `aitable +attachment-remove`）：优先 `remove_attachments`（按 resourceId）；目标缺 resourceId 时仅 |
| `remove_form_questions` | `aitable_form_questions_remove` | 只从表单隐藏题目并核对表字段仍存在、题目已不可见（dws `aitable +form-questions-remove`，不删除整列）。 |
| `rename_section` | `aitable_section_rename` | 重命名文件夹（dws `aitable +section-rename` / `aitable section rename`）。 |
| `reorder_sections` | `aitable_section_reorder` | 调整文件夹顺序（dws `aitable +section-reorder` / `aitable section reorder`）。`target_index` 为 0-based。 |
| `reply_comment` | `aitable_comment_reply` | 回复记录评论（dws `aitable comment reply` → `reply_comment`；comment_key → replyCommentKey）。 |
| `resolve_base` | `aitable_resolve_base` | 按名称解析唯一的 Base（dws `aitable +resolve-base`）。 |
| `resolve_field` | `aitable_resolve_field` | 按精确名称唯一定位字段（dws `aitable +resolve-field`）。 |
| `resolve_table` | `aitable_resolve_table` | 在某个 Base 里按名称解析唯一的数据表（dws `aitable +resolve-table`）。 |
| `resolve_url` | `aitable_url_resolve` | 解析 AI 表格表 / 视图 / 记录 / 字段 / 表单 / App Page / Application / 流程 URL（dws `aitable +url-resolve`）。 |
| `resolve_view` | `aitable_resolve_view` | 按精确名称唯一定位视图（dws `aitable +resolve-view`）。规则同 [`Self::aitable_resolve_field`]，读取 `get_views`。 |
| `revoke_api_key` | `aitable_api_key_revoke` | 撤销 Base 的 SQL Sheet API Key（dws `aitable supabase api-key revoke`，旧路径 `aitable api-key revoke`）。 |
| `run_build_plan` | `aitable_build_plan` | 按依赖计划串行搭建 AI 表格，逐步独立回读断言并保存检查点（dws `aitable +build-plan`）。写操作。 |
| `run_field_ai` | `aitable_field_run_ai` | 提交 AI 字段运行请求（dws `aitable +field-run-ai`；也覆盖原子 `aitable field run-ai`）。 |
| `run_workflow` | `aitable_workflow_run` | 立即执行工作流（dws `aitable workflow run`，真实异步执行、非幂等、不自动重试）。 |
| `search_bases` | `aitable_base_search` | 按名称关键词搜索 Base（dws `aitable +base-search` / `aitable base search` / `aitable search`）。 |
| `search_entities` | `aitable_entity_search` | 搜索 AI 表格人员 / 部门 / 群组实体候选（dws `aitable entity search`）。 |
| `search_field_options` | `aitable_field_search_options` | 搜索单选 / 多选字段的选项（dws `aitable field search-options`）。 |
| `search_templates` | `aitable_template_search` | 按名称关键词搜索 AI 表格模板（dws `aitable +template-search` / `aitable template search`）。 |
| `set_view_fill_color_rule` | `aitable_view_set_fill_color_rule` | 全量覆盖条件填色规则（dws `aitable +view-set-fill-color-rule` / `aitable view update fill-color-rule`）。 |
| `set_view_frozen_cols` | `aitable_view_set_frozen_cols` | 设置冻结列数（dws `aitable +view-set-frozen-cols` / `aitable view update frozen-cols`）：0 取消冻结，须 >= 0。 |
| `set_view_row_height` | `aitable_view_set_row_height` | 设置行高（dws `aitable +view-set-row-height` / `aitable view update row-height`）：像素，须 > 0，合法档位 32/56/88/128。 |
| `snapshot_base_schema` | `aitable_base_schema_snapshot` | 读取 Base、全部数据表、字段和视图的结构快照并严格校验每层响应（dws `aitable +base-schema-snapshot`）。 |
| `submit_form` | `aitable_form_submit` | 向已分享表单提交一条记录（dws `aitable form submit`）。 |
| `submit_form_verified` | `aitable_form_submit_verified` | 提交已分享表单并按返回 rowId 精确读回核对写入值（dws `aitable +form-submit`）。 |
| `summarize_task_report` | `aitable_task_report` | 离线汇总 build-plan / AI 等待检查点的调用、等待和客户端模型统计（dws `aitable +task-report`）。 |
| `sync_datasource` | `aitable_datasource_sync` | 对数据源表触发一次手动同步（单次 1～5 张表，仅触发即返回） |
| `ungroup_fields` | `aitable_field_group_ungroup` | 取消字段编组，保留字段和数据（dws `aitable field-group ungroup`）。 |
| `update_app` | `aitable_app_update` | 更新应用外观配置（dws 原子命令 `aitable app update`）。 |
| `update_app_block` | `aitable_app_block_update` | 更新应用 Widget 并独立核对名称、配置或布局（dws `aitable +app-block-update`）。 |
| `update_app_page` | `aitable_app_page_update` | 重命名应用页面并按准确 ID 读回（dws `aitable +app-page-update`）。 |
| `update_app_page_raw` | `aitable_app_page_update_raw` | 更新应用页面（dws 原子命令 `aitable app page update`）。 |
| `update_app_widget` | `aitable_app_widget_update` | 更新应用页面 Widget（dws 原子命令 `aitable app widget update`，不读回核对）。 |
| `update_base` | `aitable_base_update` | 更新 Base 名称（可选备注）（dws `aitable +base-update` / `aitable base update`）。 |
| `update_chart` | `aitable_chart_update` | 更新图表配置或布局（dws `aitable +chart-update` / `aitable chart update`）。 |
| `update_chart_share` | `aitable_chart_share_update` | 开启 / 关闭图表分享并可设置分享类型（dws `aitable +chart-share-update` / `aitable chart share update`）。 |
| `update_comment` | `aitable_comment_update` | 完整替换本人评论正文（dws `aitable comment update` → `update_comment`；content 会移除原 mention 和图片）。 |
| `update_dashboard` | `aitable_dashboard_update` | 更新仪表盘配置（dws `aitable +dashboard-update` / `aitable dashboard update`）。 |
| `update_dashboard_share` | `aitable_dashboard_share_update` | 开启 / 关闭仪表盘分享并可设置分享类型（dws `aitable +dashboard-share-update` / `aitable dashboard share update`）。 |
| `update_datasource` | `aitable_datasource_update` | 更新已有数据源表的源配置或自动同步设置并触发一次全量同步 （dws `aitable +datasource-update` / `aitable datasource update`）。 |
| `update_field` | `aitable_field_update` | 更新字段名称 / 说明 / 配置 / AI 配置，类型不可改（dws `aitable +field-update` / `aitable field update`）。 |
| `update_field_group` | `aitable_field_group_update` | 更新字段编组名称或说明（dws `aitable field-group update`）。至少给 `name` / `description` 之一。 |
| `update_form` | `aitable_form_update` | 更新表单标题 / 描述（dws `aitable +form-update` / `aitable form update`）。 |
| `update_form_field` | `aitable_form_field_update` | 更新表单字段必填、描述或条件显隐（dws `aitable +form-field-update` / `aitable form field update`）。 |
| `update_form_share` | `aitable_form_share_update` | 部分更新表单分享配置（dws `aitable +form-share-update` / `aitable form share update`）。 |
| `update_record` | `aitable_record_update` | 更新记录（dws `aitable record update` → `update_records`）：records 为 `[{recordId, cells}]` 数组。 |
| `update_records_verified` | `aitable_record_update_verified` | 批量更新记录（dws `aitable +record-update`）：每条须带 recordId，按 100 条分片写 `update_records` 并逐批读回验证；null 视为省略；结果不明时保持 unknown、不重放。 |
| `update_role` | `aitable_role_update` | 增量更新自定义角色，未传字段保持不变（dws `aitable +role-update` / `aitable advperm role-update`，工具 `patch_role`）。 |
| `update_role_members` | `aitable_role_members_update` | 以完整成员列表替换自定义角色成员，并显式保留默认角色（dws `aitable +role-members-update` / `aitable advperm role-members-update`）。返回 MCP `data`。 |
| `update_table` | `aitable_table_update` | 更新数据表名称 / 备注 / 行命名规则（dws `aitable +table-update` / `aitable table update`）。 |
| `update_view` | `aitable_view_update` | 更新视图名称 / 描述 / 配置（dws `aitable +view-update` / `aitable view update`）。 |
| `update_view_aggregate` | `aitable_view_update_aggregate` | 更新字段聚合统计（dws `aitable view update aggregate`，仅 Grid）：值为 `map[fieldId]→action`，null 清除。 |
| `update_view_card` | `aitable_view_update_card` | 更新卡片配置（dws `aitable view update card`）：先读 viewType，Kanban→kanbanCard、Gallery→galleryCard。 |
| `update_view_field_widths` | `aitable_view_update_field_widths` | 更新 Grid 列宽（dws `aitable view update field-widths`，仅 Grid）：值为 `map[fieldId]→width`。 |
| `update_view_filter` | `aitable_view_update_filter` | 更新视图筛选（dws `aitable view update filter`）。 |
| `update_view_group` | `aitable_view_update_group` | 更新分组（dws `aitable view update group`）：`[{"fieldId":"fldX","direction":"asc"}]`，整组替换。 |
| `update_view_name` | `aitable_view_update_name` | 重命名视图（dws `aitable view update name`）。 |
| `update_view_sort` | `aitable_view_update_sort` | 更新排序（dws `aitable view update sort`）：`[{"fieldId":"fldX","direction":"asc"}]`，整组替换。 |
| `update_view_timebar` | `aitable_view_update_timebar` | 更新时间条配置（dws `aitable view update timebar`，仅 Gantt）。 |
| `update_view_visible_fields` | `aitable_view_update_visible_fields` | 更新可见字段及顺序（dws `aitable view update visible-fields`）：整组替换；`json`（字符串数组）优先于 `field_ids`。 |
| `update_workflow` | `aitable_workflow_update` | 用完整 DSL 更新并发布已有自动化工作流（dws `aitable workflow update`）。 |
| `upload_attachment` | `aitable_attachment_upload` | 为 attachment 字段申请 OSS 直传地址（dws `aitable attachment upload` / `+attachment-upload` → `prepare_attachment_upload`）：返回 uplo |
| `upsert_records` | `aitable_record_upsert` | 批量创建或更新（dws `aitable record upsert` → aitable-helper `record_upsert`）：1～100 条， 可选 UUID v4 clientToken（仅作用于创建分组）。 |
| `upsert_records_by_key` | `aitable_record_upsert_by_key` | 按唯一字段值有则更新、无则创建（dws `aitable +record-upsert-by-key`）：先查键值（limit=2）， 0 条创建、1 条更新、≥2 条停止；写后再按键查询并验证所有 cells。 |
| `upsert_records_verified` | `aitable_record_upsert_verified` | 按 recordId 拆分 create / update（dws `aitable +record-upsert` → aitable-helper `record_upsert`）： 100 条分片并读回；含创建的批次自动生成 clie |
| `verify_build_plan` | `aitable_build_plan_verify` | 按原计划和检查点只读续验已执行的步骤（dws `aitable +build-plan-verify`）。只读，不会执行尚未执行的步骤。 |
| `wait_field_ai_task` | `aitable_field_wait_ai` | 按本轮 taskId 和固定记录集合只读等待终态（dws `aitable +field-wait-ai`）。 |

## AI 听记 `bot.minutes()`

| 方法 | 旧名 | 说明 |
|---|---|---|
| `add_hot_word` | `minutes_hot_word_add` | 添加个人热词（dws `minutes hot-word add`）。 |
| `add_permissions` | `minutes_permission_add` | 批量添加听记成员并设置权限（dws `minutes permission add`）。 |
| `add_tag_to_minutes` | `minutes_tag_add` | 为一条听记添加标签（dws `minutes tag add`）：增量关联，逐项结果不完整时 `ok=false`。 |
| `apply_permission` | `minutes_apply_permission` | 为当前用户申请语义化的听记访问权限（dws `minutes +apply-permission`）：`view` / `download` / `edit`。 |
| `apply_permission_atomic` | `minutes_permission_apply` | 为当前用户申请听记权限（dws `minutes permission apply`）：policy 2=可编辑, 3=可查看/下载, 4=仅查看。 |
| `batch_get_minutes` | `minutes_get_batch` | 批量查询听记详情（dws `minutes get batch`）：标题、时长、参与人、创建时间、状态。 |
| `batch_replace_text` | `minutes_replace_batch` | 预检并批量执行多组文字替换（dws `minutes +replace-batch`）。写操作，会同时影响逐字稿和摘要。 |
| `cancel_upload` | `minutes_upload_cancel` | 取消文件上传会话（dws `minutes upload cancel`）。 |
| `complete_upload` | `minutes_upload_complete` | 完成文件上传并创建听记（dws `minutes upload complete`）：同一 sessionId 重复调用幂等。 |
| `create_mind_graph` | `minutes_mind_graph_create` | 创建思维导图（dws `minutes mind-graph create`）。 |
| `create_speaker_summary` | `minutes_speaker_summary_create` | 触发创建发言人段落总结任务（dws `minutes speaker summary create`）。 |
| `create_tag` | `minutes_tag_create` | 创建听记自定义标签（dws `minutes tag create`）：名称非空白且最多 50 个 UTF-16 单元。 |
| `create_template` | `minutes_template_create` | 创建个人纪要模板（dws `minutes template create`）。`brief_intro` 省略或空串由服务异步生成。 |
| `create_upload` | `minutes_upload_create` | 创建文件上传会话（dws `minutes upload create`）：返回 sessionId 与 presignedUrl（HTTP PUT 目标）。 |
| `create_upload_and_notify` | `minutes_upload_create_and_notify` | 创建上传会话并在生成后推送闪记卡片（dws `minutes upload create-and-notify`）。 |
| `delete_hot_word` | `minutes_hot_word_delete` | 批量删除个人热词（dws `minutes hot-word delete`）。 |
| `delete_tag` | `minutes_tag_delete` | 删除听记自定义标签定义（dws `minutes tag delete`）：随后异步清理所有关联，幂等。 |
| `delete_template` | `minutes_template_delete` | 删除个人纪要模板（dws `minutes template delete`）：幂等；`wasDefault=null` 表示原默认状态未知。 |
| `download_media` | `minutes_download` | 批量取得听记音视频地址并下载到工作目录（dws `minutes +download`）。 |
| `export_pack` | `minutes_export_pack` | 把听记文本产物清理签名凭据后写入工作目录内的新目录，并生成清理台账（dws `minutes +export-pack`）。 |
| `generate_mind_graph` | `minutes_mindmap` | 创建听记思维导图并轮询到明确成功、失败或超时（dws `minutes +mindmap`）。 |
| `generate_speaker_insights` | `minutes_speaker_insights` | 创建发言人段落总结并轮询结果（dws `minutes +speaker-insights`）。 |
| `get_action_items` | `minutes_action_items` | 指定或最新一条听记里已抽取的行动项（dws `minutes +action-items`）。只读，不会创建钉钉待办。 |
| `get_audio` | `minutes_get_audio` | 听记音频 / 视频地址（dws `minutes get audio`）：需要读权限；已删除、无痕、临存过期时不返回。 |
| `get_info` | `minutes_get_info` | 听记基础信息（dws `minutes get info`）：创建人、起止时间、标题、访问链接。 |
| `get_keywords` | `minutes_get_keywords` | 听记关键字列表（dws `minutes get keywords`）。 |
| `get_latest_minutes` | `minutes_latest` | 我最新一条听记的基础信息（dws `minutes +latest`）。只读。 |
| `get_mind_graph_status` | `minutes_mind_graph_status` | 查询思维导图状态（dws `minutes mind-graph status`）：taskStatus 0=处理中，1=成功，2=失败。 |
| `get_speaker_summary` | `minutes_speaker_summary_get` | 查询发言人段落总结结果（dws `minutes speaker summary get`）。 |
| `get_summary` | `minutes_get_summary` | 听记 AI 摘要（dws `minutes get summary`），Markdown。 |
| `get_todos` | `minutes_get_todos` | 听记中提取的待办事项（dws `minutes get todos`）。 |
| `get_transcript` | `minutes_transcript` | 读取指定或最新一条听记的完整逐字稿（dws `minutes +transcript`）。 |
| `get_transcription` | `minutes_get_transcription` | 听记语音转写原文的一页（dws `minutes get transcription`）。 |
| `list_all_minutes` | `minutes_list_all` | 查询我有权限访问的全部听记（dws `minutes list all` / `minutes +list-all`）。 |
| `list_audio_memos` | `minutes_audio_memo_list` | 查询语音备忘、AI 通话与 AI 对话列表（dws `minutes audio-memo list`）。 |
| `list_custom_templates` | `minutes_template_list_custom` | 分页查询个人纪要模板（dws `minutes template list-custom`）：`limit` 1..=10（默认 5）。 |
| `list_hot_words` | `minutes_hot_word_list` | 查询我的热词列表（dws `minutes hot-word list`）。 |
| `list_minutes_by_tag` | `minutes_tag_query` | 根据标签 ID 查询听记列表（dws `minutes tag query`）：`limit` → maxResults，`cursor` → nextToken。 |
| `list_my_minutes` | `minutes_list_mine` | 查询我创建的听记（dws `minutes list mine` / `minutes +list-mine`）。 |
| `list_shared_minutes` | `minutes_list_shared` | 查询他人共享给我的听记（dws `minutes list shared` / `minutes +list-shared`）。 |
| `list_system_templates` | `minutes_template_list_system` | 分页查询系统纪要模板（dws `minutes template list-system`）：`limit` 1..=50（默认 20）， `locale` 默认 `zh_CN`；续页原样传入上一页的 `nextToken` 并保持相同 l |
| `list_tags` | `minutes_tag_list` | 查询我的听记标签 / 分组列表（dws `minutes tag list`）。 |
| `pause_record` | `minutes_record_pause` | 暂停听记录音（dws `minutes record pause` / `minutes +record-pause`）。 |
| `prepare_hot_words` | `minutes_prepare_asr` | 读取个人热词、只新增缺失项并读回验证（dws `minutes +prepare-asr`）。不删除任何现有热词。 |
| `remove_permissions` | `minutes_permission_remove` | 批量移除听记成员权限（dws `minutes permission remove`）。 |
| `remove_tag_from_minutes` | `minutes_tag_remove` | 从一条听记移除标签关联（dws `minutes tag remove`）：不删除标签定义。 |
| `replace_speaker` | `minutes_speaker_replace` | 替换发言人（dws `minutes speaker replace`）。 |
| `replace_speaker_verified` | `minutes_speaker_replace_verified` | 预检逐字稿中的发言人昵称、替换后重新读回验证（dws `minutes +speaker-replace`）。 |
| `replace_text` | `minutes_replace_text` | 查找替换段落和纪要中匹配的文字（dws `minutes replace-text`）。 |
| `resume_record` | `minutes_record_resume` | 恢复听记录音（dws `minutes record resume` / `minutes +record-resume`）。 |
| `search_minutes` | `minutes_search` | 按范围、标题关键词和时间搜索听记（dws `minutes +search`）。 |
| `search_my_minutes` | `minutes_search_mine` | 按关键词搜索我创建的听记，最多 20 条（dws `minutes +minutes-search`）。返回 `{count, minutes}`。只读。 |
| `set_default_template` | `minutes_template_set_default` | 设置后续听记的默认纪要模板（dws `minutes template set-default`）：系统 `template_id` 与个人 `template_key` 二选一；个人模板回执 `templateId=diy`。 |
| `share_minutes` | `minutes_share` | 按成员逐项授予一个或多个听记权限，输出可审计的部分写入台账（dws `minutes +share`）。 |
| `start_record` | `minutes_record_start` | 发起听记并开始录音（dws `minutes record start` / `minutes +record-start`）。 |
| `stop_record` | `minutes_record_stop` | 结束听记录音（dws `minutes record stop` / `minutes +record-stop`）：结束后不能再恢复。 |
| `sync_hot_words` | `minutes_sync_asr` | 把个人热词精确同步为目标集合：新增缺失项、删除多余项并读回验证（dws `minutes +sync-asr`）。 |
| `unshare_minutes` | `minutes_unshare` | 按成员逐项移除一个或多个听记权限（dws `minutes +unshare`）。 |
| `update_summary` | `minutes_update_summary` | 更新纪要内容（dws `minutes update summary`）：全量覆盖，不做读回校验。 |
| `update_summary_verified` | `minutes_update_summary_verified` | 读取当前纪要、校验图片引用、全量覆盖并读回验证（dws `minutes +summary`）。 |
| `update_template` | `minutes_template_update` | 修改个人纪要模板（dws `minutes template update`）：省略的字段保留旧值，不重新生成已有听记。 |
| `update_title` | `minutes_update_title` | 修改听记标题（dws `minutes update title`）。 |
| `update_title_verified` | `minutes_update_title_verified` | 读取现状、更新听记标题并读回验证（dws `minutes +update`）。 |
| `upload_file` | `minutes_upload` | 把本地音视频完整上传并创建听记（dws `minutes +upload`）。 |
| `upload_file_and_analyze` | `minutes_upload_and_analyze` | 本地音视频直传听记并等待分析产物，可选思维导图和发言人洞察（dws `minutes +upload-and-analyze`）。 |
| `upload_file_and_notify` | `minutes_upload_and_notify` | 上传本地音视频创建听记并在生成后推送闪记卡片（dws `minutes +upload-and-notify`）。 |
| `wrap_up_record` | `minutes_record_wrap_up` | 停止实时录音并有界等待听记产物（dws `minutes +record-wrap-up`）。 |

## 电子表格 `bot.sheet()`

| 方法 | 旧名 | 说明 |
|---|---|---|
| `add_dimension` | `sheet_add_dimension` | 在末尾追加行或列（dws `sheet add-dimension`）。写操作。`length` 1-5000。 |
| `append_rows` | `sheet_append` | 在数据末尾追加行（dws `sheet append`）。写操作。`values` 为二维 JSON 数组。 |
| `apply_template` | `sheet_template_apply` | 用模板新建表格（dws `sheet template apply`）。写操作。`apply_sheet_template {templateId, name?, folderId?, workspaceId?}`。 |
| `batch_clear_ranges` | `sheet_range_batch_clear` | 批量清除多个区域（dws `sheet range batch-clear`）。写操作。 |
| `batch_get_comments` | `sheet_comment_batch_query` | 按 topicId:commentKey 批量查询评论详情（dws `sheet comment batch-query`），最多 100 条。 |
| `batch_set_range_styles` | `sheet_range_batch_set_style` | 批量设置多个区域样式（dws `sheet range batch-set-style`）。写操作。 |
| `batch_update` | `sheet_batch_update` | 批量执行多个子操作（dws `sheet batch-update`）。写操作。 |
| `clear_filter_criteria` | `sheet_filter_clear_criteria` | 清除某列筛选条件（dws `sheet filter clear-criteria`）。写操作。`clear_filter_criteria {nodeId, sheetId, column}`。 |
| `clear_range` | `sheet_range_clear` | 清除区域（dws `sheet range clear`）。写操作。`clear_range {nodeId, sheetId, range, type?}` （type：content 默认 / format / all）。 |
| `copy_range` | `sheet_range_copy_to` | 复制区域（dws `sheet range copy-to`）。写操作。 |
| `copy_sheet` | `sheet_copy` | 复制工作表（dws `sheet copy`）。写操作。`copy_sheet {nodeId, sheetId, title?, index?}`。 |
| `create_chart` | `sheet_chart_create` | 创建浮动图表（dws `sheet chart create`）。写操作。`properties` 为完整配置 JSON 或 `@文件路径` （须含 position / dimensions / chart）。`create_float_ |
| `create_comment` | `sheet_comment_create` | 在单元格上创建评论（dws `sheet comment create`）。写操作。 |
| `create_cond_format` | `sheet_cond_format_create` | 创建条件格式（dws `sheet cond-format create`）。写操作。 |
| `create_filter` | `sheet_filter_create` | 创建全局筛选（dws `sheet filter create`）。写操作。`criteria` 为 JSON 数组（可选）。 |
| `create_filter_view` | `sheet_filter_view_create` | 创建筛选视图（dws `sheet filter-view create`）。写操作。`create_filter_view {sheetId, name, range, criteria?, nodeId}`。 |
| `create_float_image` | `sheet_create_float_image` | 创建浮动图片（dws `sheet create-float-image`）。写操作。 |
| `create_pivot_table` | `sheet_pivot_table_create` | 创建透视表（dws `sheet pivot-table create`）。写操作。 |
| `create_sheet` | `sheet_new` | 新建工作表（dws `sheet new`）。写操作。`create_sheet {name, nodeId}`。 |
| `create_spreadsheet` | `sheet_create` | 新建在线电子表格文档（dws `sheet create`）。写操作。 |
| `create_spreadsheet_with_data` | `sheet_create_with_data` | 创建表格并写入初始数据（dws `sheet create-with-data`）。写操作。 |
| `delete_chart` | `sheet_chart_delete` | 删除浮动图表（dws `sheet chart delete`）。高危写操作。`delete_float_chart {sheetId, floatChartId, nodeId}`。 |
| `delete_comment` | `sheet_comment_delete` | 删除评论（dws `sheet comment delete`）。高危写操作。`doc-comment/delete_comment {nodeId, commentKey}`。 |
| `delete_cond_format` | `sheet_cond_format_delete` | 删除条件格式（dws `sheet cond-format delete`）。高危写操作。`delete_cond_format {sheetId, ruleId, nodeId}`。 |
| `delete_dimension` | `sheet_delete_dimension` | 删除行或列（dws `sheet delete-dimension`）。高危写操作。 |
| `delete_dropdown` | `sheet_delete_dropdown` | 删除下拉列表（dws `sheet delete-dropdown`）。高危写操作。`delete_dropdown_lists {nodeId, sheetId, range}`。 |
| `delete_filter` | `sheet_filter_delete` | 删除全局筛选（dws `sheet filter delete`）。高危写操作。`delete_filter {sheetId, nodeId}`。 |
| `delete_filter_view` | `sheet_filter_view_delete` | 删除筛选视图（dws `sheet filter-view delete`）。高危写操作。`delete_filter_view {sheetId, filterViewId, nodeId}`。 |
| `delete_filter_view_criteria` | `sheet_filter_view_delete_criteria` | 清除筛选视图某列条件（dws `sheet filter-view delete-criteria`）。高危写操作。 |
| `delete_float_image` | `sheet_delete_float_image` | 删除浮动图片（dws `sheet delete-float-image`）。高危写操作。`delete_float_image {nodeId, sheetId, floatImageId}`。 |
| `delete_pivot_table` | `sheet_pivot_table_delete` | 删除透视表（dws `sheet pivot-table delete`）。高危写操作。`delete_pivot_table {sheetId, pivotTableId, nodeId}`。 |
| `delete_sheet` | `sheet_delete_sheet` | 删除工作表（dws `sheet delete-sheet`）。高危写操作。`delete_sheet {sheetId, nodeId}`。 |
| `export_csv` | `sheet_export_csv` | 导出工作表为 CSV（dws `sheet export-csv`）。 |
| `export_xlsx` | `sheet_export` | 导出表格为 xlsx（dws `sheet export`）。 |
| `fill_range` | `sheet_range_fill` | 自动填充（dws `sheet range fill`）。写操作。 |
| `find_cells` | `sheet_find` | 查找单元格（dws `sheet find`）。 |
| `get_changeset` | `sheet_changeset_get` | 获取 revision 区间 (start, end] 内的前向语义 changeset（dws `sheet changeset-get`），单次最多 20 个 revision。 |
| `get_csv` | `sheet_csv_get` | 以 CSV 读取区域（dws `sheet csv-get`）。 |
| `get_dropdown` | `sheet_get_dropdown` | 查询下拉列表（dws `sheet get-dropdown`）。`get_dropdown_lists {nodeId, sheetId, range}`。 |
| `get_filter` | `sheet_filter_get` | 获取全局筛选（dws `sheet filter get`）。`get_filter {nodeId, sheetId}`。 |
| `get_filter_view` | `sheet_filter_view_info` | 获取单个筛选视图详情（dws `sheet filter-view info`）：读取 `get_filter_views` 后按 id / filterViewId 查找。 |
| `get_filter_view_criteria` | `sheet_filter_view_get_criteria` | 获取筛选视图单列条件（dws `sheet filter-view get-criteria`）：返回 `criteria["<column>"]`。 |
| `get_float_image` | `sheet_get_float_image` | 获取浮动图片（dws `sheet get-float-image`）。`get_float_image {nodeId, sheetId, floatImageId}`。 |
| `get_import` | `sheet_import_get` | 查询表格导入任务结果（dws `sheet import get`）。`doc/query_import_task {taskId}`； completed 时补 `nodeId`；processing 原样返回；其他状态返回 ok=fal |
| `get_revision` | `sheet_revision_get` | 获取工作簿当前持久化 revision（dws `sheet revision-get`）。`get_sheet_revision {nodeId}`； 校验 success=true、logId 非空、revision 为非负整数。 |
| `get_sheet_info` | `sheet_info` | 获取工作表信息（dws `sheet info`）。 |
| `get_table` | `sheet_table_get` | 按表格结构读取（dws `sheet table-get`）。`table_get {nodeId, sheetId?, range?, noHeader?}`。 |
| `group_dimension` | `sheet_group_dimension` | 创建行 / 列分组（dws `sheet group-dimension`）。写操作。`range` 为整行 / 整列（如 "3:7"、"C:F"）； `group_state`：expand（默认）/ fold。`group_dimens |
| `hide_gridline` | `sheet_hide_gridline` | 隐藏网格线（dws `sheet hide-gridline`）。写操作。`set_gridline_visibility {sheetId, visibility:"hidden", nodeId}`。 |
| `import_xlsx` | `sheet_import` | 导入本地 xlsx / xls 为新的在线电子表格（dws `sheet import` / `sheet import create`）。写操作。 |
| `insert_dimension` | `sheet_insert_dimension` | 插入行或列（dws `sheet insert-dimension`）。写操作。 |
| `list_charts` | `sheet_chart_list` | 列出浮动图表（dws `sheet chart list`）。`list_float_charts {nodeId, sheetId, floatChartId?}`。 |
| `list_comment_replies` | `sheet_comment_list_replies` | 分页读取评论的直接子回复（dws `sheet comment list-replies`）。 |
| `list_comments` | `sheet_comment_list` | 列出表格评论（dws `sheet comment list`）。 |
| `list_cond_formats` | `sheet_cond_format_list` | 查询条件格式（dws `sheet cond-format list`）。`get_cond_format {nodeId, sheetId, ruleId?}`。 |
| `list_filter_view_criteria` | `sheet_filter_view_list_criteria` | 列出筛选视图所有列条件（dws `sheet filter-view list-criteria`）：返回 criteria 对象（无条件时为 `{}`）。 |
| `list_filter_views` | `sheet_filter_view_list` | 列出筛选视图（dws `sheet filter-view list`）。`get_filter_views {nodeId, sheetId}`。 |
| `list_float_images` | `sheet_list_float_images` | 列出浮动图片（dws `sheet list-float-images`）。`list_float_images {nodeId, sheetId}`。 |
| `list_pivot_tables` | `sheet_pivot_table_list` | 列出透视表（dws `sheet pivot-table list`）。`list_pivot_tables {nodeId, sheetId, pivotTableId?}`。 |
| `list_sheets` | `sheet_list_sheets` | 严格列出工作表，可按完整标题精确筛选（dws `sheet +list-sheets`）。 |
| `list_sheets_atomic` | `sheet_list` | 列出工作表（dws `sheet list`）。`get_all_sheets {nodeId}`，返回原始数据。 |
| `list_templates` | `sheet_template_list` | 列出表格模板（dws `sheet template list`）。`list_sheet_templates {templateSource?, maxResults?, nextCursor?}`。 |
| `list_versions` | `sheet_version_list` | 列出表格历史版本（dws `sheet version list`）。`doc/list_doc_versions {nodeId, maxResults?, nextCursor?}`。 |
| `merge_cells` | `sheet_merge_cells` | 合并单元格（dws `sheet merge-cells`）。写操作。 |
| `move_dimension` | `sheet_move_dimension` | 移动行或列（dws `sheet move-dimension`）。写操作。 |
| `move_range` | `sheet_range_move_to` | 移动区域（dws `sheet range move-to`）。写操作。 |
| `put_csv` | `sheet_csv_put` | 从 CSV 写入区域（dws `sheet csv-put`）。写操作。 |
| `put_table` | `sheet_table_put` | 按 typed table 写入（dws `sheet table-put`）。写操作。 |
| `react_comment` | `sheet_comment_react_reply` | 用钉钉表情回复评论（dws `sheet comment react-reply`）。写操作。 |
| `read_range` | `sheet_range_read` | 读取区域单元格（dws `sheet range read`）。返回服务端原始数据（可能被截断，见 hasMore）， 去掉全空的 dataValidation / hyperlink。严格读取请用 [`DingTalkBot::sheet |
| `read_range_strict` | `sheet_read` | 完整读取并严格校验工作表范围（dws `sheet +read`）；结果被截断时失败。 |
| `replace_text` | `sheet_replace` | 查找并全部替换（dws `sheet replace`）。写操作。 |
| `reply_comment` | `sheet_comment_reply` | 回复评论（dws `sheet comment reply`）。写操作。`emoji`=true 时 content 必须是钉钉表情名称。 |
| `resolve_comment` | `sheet_comment_resolve` | 将评论标记为已解决（dws `sheet comment resolve`）。写操作。`doc-comment/resolve_comment {nodeId, commentKey}`。 |
| `restore_comment` | `sheet_comment_restore` | 将已解决评论恢复为未解决（dws `sheet comment restore`）。写操作。`doc-comment/restore_comment {nodeId, commentKey}`。 |
| `revert_version` | `sheet_version_revert` | 回滚到历史版本（dws `sheet version revert`）。高危写操作。`doc/revert_doc_version {nodeId, version}`。 |
| `save_version` | `sheet_version_save` | 保存表格版本（dws `sheet version save`）。写操作。`doc/save_doc_version {nodeId}`。 |
| `search_templates` | `sheet_template_search` | 搜索表格模板（dws `sheet template search`）。`search_sheet_templates {searchName, templateSource?, maxResults?, nextCursor?}`。 |
| `set_dropdown` | `sheet_set_dropdown` | 设置下拉列表（dws `sheet set-dropdown`）。写操作。 |
| `set_range_style` | `sheet_range_set_style` | 设置区域样式（dws `sheet range set-style`）。写操作。 |
| `show_gridline` | `sheet_show_gridline` | 显示网格线（dws `sheet show-gridline`）。写操作。`set_gridline_visibility {sheetId, visibility:"visible", nodeId}`。 |
| `sort_by_filter` | `sheet_filter_sort` | 按列排序筛选区域（dws `sheet filter sort`）。写操作。`ascending` 默认 true。 |
| `sort_range` | `sheet_range_sort` | 区域排序（dws `sheet range sort`）。写操作。 |
| `ungroup_dimension` | `sheet_ungroup_dimension` | 取消行 / 列分组（dws `sheet ungroup-dimension`）。写操作。`ungroup_dimension {nodeId, sheetId, range}`。 |
| `unmerge_cells` | `sheet_unmerge_cells` | 取消合并（dws `sheet unmerge-cells`）。写操作。`unmerge_range {nodeId, sheetId, rangeAddress}`。 |
| `update_chart` | `sheet_chart_update` | 更新浮动图表（dws `sheet chart update`，PUT 语义整体覆盖）。写操作。 |
| `update_comment` | `sheet_comment_update` | 更新评论内容（dws `sheet comment update`）。写操作。`doc-comment/update_comment {nodeId, commentKey, content}`。 |
| `update_cond_format` | `sheet_cond_format_update` | 更新条件格式（dws `sheet cond-format update`）。写操作；ranges / condition / cell_style / data_bar_style 至少一个。 |
| `update_dimension` | `sheet_update_dimension` | 更新行高列宽或显隐（dws `sheet update-dimension`）。写操作。 |
| `update_filter` | `sheet_filter_update` | 更新全局筛选条件（dws `sheet filter update`）。写操作。`criteria` 为 JSON 数组（必填，可为空数组）。 |
| `update_filter_view` | `sheet_filter_view_update` | 更新筛选视图（dws `sheet filter-view update`）。写操作；name / range / criteria 至少一个。 |
| `update_filter_view_criteria` | `sheet_filter_view_update_criteria` | 设置筛选视图某列条件（dws `sheet filter-view update-criteria`）。写操作。`filter_criteria` 为 JSON 对象。 |
| `update_float_image` | `sheet_update_float_image` | 更新浮动图片（dws `sheet update-float-image`）。写操作。 |
| `update_pivot_table` | `sheet_pivot_table_update` | 更新透视表（dws `sheet pivot-table update`）。写操作。`update_pivot_table {nodeId, sheetId, pivotTableId, properties}`。 |
| `update_range` | `sheet_range_update` | 写入区域单元格（dws `sheet range update`）。写操作。 |
| `update_sheet` | `sheet_update` | 更新工作表属性（dws `sheet update`）。写操作。 |
| `upload_media` | `sheet_media_upload` | 上传附件到表格（dws `sheet media-upload`）。写操作（会上传文件）。 |
| `verify_formula` | `sheet_formula_verify` | 扫描公式错误（dws `sheet formula-verify`）。`verify_formula {nodeId, targets?, maxLocationsPerError?, maxCells?}`。 |
| `write_image` | `sheet_write_image` | 上传图片并写入单元格（dws `sheet write-image`）。写操作。 |

## 白板 `bot.whiteboard()`

| 方法 | 旧名 | 说明 |
|---|---|---|
| `create_board` | `whiteboard_create_with_content` | 用 OpenNodes 内容创建独立白板（dws `whiteboard create-with-content`）。 |
| `create_board_from_template` | `whiteboard_template_create` | 从模板创建独立白板（dws `whiteboard template personal\|team\|public create`）。 |
| `export_board` | `whiteboard_export` | 导出独立白板并下载（dws `whiteboard export`）。 |
| `get_export` | `whiteboard_export_get` | 查询导出任务并下载（dws `whiteboard export-get`，用于恢复）。 |
| `get_nodes` | `whiteboard_query` | 严格读取文档内嵌或独立白板的 OpenNodes 快照（dws `whiteboard +query`）。 |
| `get_nodes_atomic` | `whiteboard_query_atomic` | 读取白板原始结果（dws `whiteboard query`，原子命令，透传）。参数语义同 [`Self::whiteboard_query`]。 |
| `insert_image` | `whiteboard_insert_image` | 把本地 PNG/JPEG 插入已有文档内嵌或独立白板（dws `whiteboard +insert-image`）。 |
| `list_templates` | `whiteboard_template_list` | 查询白板模板（dws `whiteboard template personal\|team\|public list`）。 |
| `preview_diff` | `whiteboard_diff` | 读取当前白板并预览 proposed OpenNodes 更新的节点、媒体与风险变化（dws `whiteboard +diff`）。 |
| `render_svg` | `whiteboard_render` | 把 OpenNodes V1 本地预渲染为确定性 SVG（dws `whiteboard render`）。 |
| `save_template` | `whiteboard_template_save` | 把独立白板保存为模板（dws `whiteboard template personal\|team save`）。 |
| `update_nodes` | `whiteboard_update` | 确认后更新文档内嵌或独立白板并精确读回（dws `whiteboard +update`）。 |
| `update_nodes_atomic` | `whiteboard_update_atomic` | 更新白板（dws `whiteboard update`，原子命令：本地校验 source 后写入，不读回）。 |

## AI 搜索 `bot.aisearch()`

| 方法 | 旧名 | 说明 |
|---|---|---|
| `search_behaviors` | `aisearch_search_behavior` | 搜索企业行为记录（dws `aisearch +search-behavior`）。 |
| `search_behaviors_atomic` | `aisearch_behavior` | 搜索发送 / 接收 / 创建 / 分享 / 编辑等行为记录（dws `aisearch behavior`）。 |
| `search_enterprise` | `aisearch_search_enterprise` | 按主题搜索企业即时消息（dws `aisearch +search-enterprise`）。 |
| `search_enterprise_atomic` | `aisearch_enterprise` | 搜索企业内部知识内容（dws `aisearch enterprise`）。 |
| `search_people` | `aisearch_search_person` | 语义搜索企业人员并严格投影（dws `aisearch +search-person`）。 |
| `search_people_atomic` | `aisearch_person` | 企业内找人（dws `aisearch person`，别名 `aisearch search` 等）。 |

## DING `bot.ding()`

| 方法 | 旧名 | 说明 |
|---|---|---|
| `get_receiver_status` | `ding_receiver_status` | 查询 DING 接收人已读状态（dws `ding +receiver-status`，兼容 `ding message receiver-status`） |
| `list_dings` | `ding_list` | 查询 DING 消息列表（dws `ding +list`，兼容 `ding message list`）→ `im/list_ding_messages`。 |
| `recall_ding` | `ding_recall_personal` | 撤回本人发起的 DING（dws `ding +recall-personal` / `ding message recall-personal`） |
| `recall_robot_ding` | `ding_robot_recall` | 撤回机器人 DING（dws `ding message recall` → `ding/recall_ding_message`）。写操作。 |
| `send_ding` | `ding_send_personal` | 以本人身份发送 DING（dws `ding +send-personal` / `ding message send-personal`） |
| `send_ding_by_message` | `ding_send_by_message` | 把一条聊天消息转成 DING（dws `ding message send-by-message` → `im/send_ding_by_message`）。写操作。 |
| `send_robot_ding` | `ding_robot_send` | 以企业机器人发送应用内 / 短信 / 电话 DING（dws `ding message send` → `ding/send_ding_message`）。写操作。 |

## 目标 `bot.agoal()`

| 方法 | 旧名 | 说明 |
|---|---|---|
| `get_contract` | `agoal_contract_detail` | 获取经营合约详情（dws `agoal contract detail`）。 |
| `get_report_statistics` | `agoal_report_statistics` | 查询周月报规则提交统计（dws `agoal +report-statistics-list`）。 |
| `get_report_statistics_atomic` | `agoal_report_statistics_atomic` | 获取周月报数据跟催列表（dws `agoal report list-statistics`，原子命令，结果透传）。 |
| `get_report_submit_detail` | `agoal_report_submit_detail` | 分页查询周月报人员提交详情（dws `agoal +report-submit-detail`）。 |
| `get_report_submit_detail_atomic` | `agoal_report_submit_detail_atomic` | 获取周月报规则提交详情（dws `agoal report submit-detail`，原子命令，结果透传）。 |
| `get_scorecard` | `agoal_scorecard_detail` | 获取计分卡详情（dws `agoal scorecard detail`）。`selected_time` 为 ISO-8601，转毫秒。 |
| `get_scorecard_entity` | `agoal_scorecard_entity_detail` | 获取计分卡实体详情（dws `agoal scorecard entity-detail`）。 |
| `get_strategy` | `agoal_strategy_detail` | 获取战略解码详情（dws `agoal strategy detail`）。 |
| `list_contract_fields` | `agoal_contract_fields` | 查询经营合约字段配置（dws `agoal +contract-fields`）。 |
| `list_contract_fields_atomic` | `agoal_contract_fields_atomic` | 获取经营合约字段列表（dws `agoal contract fields`，原子命令，结果透传）。 |
| `list_contracts` | `agoal_contract_list` | 获取经营合约列表（dws `agoal contract list`）。`scope_type`：`DEPT` \| `PERSONAL`。 |
| `list_obj_templates` | `agoal_obj_templates` | 分页查询 Agoal 目标模板（dws `agoal +obj-template-list`）。 |
| `list_obj_templates_atomic` | `agoal_obj_templates_atomic` | 获取目标模板列表（dws `agoal obj-template list`，原子命令，结果透传）。 |
| `list_strategies` | `agoal_strategy_list` | 获取战略解码列表（dws `agoal strategy list`）。`scope_type`：`DEPT` \| `PERSONAL`。 |
| `list_user_objectives` | `agoal_user_objectives` | 查询用户目标列表（dws `agoal user objectives`）。`period_ids` 为逗号分隔或 JSON 数组。 |
| `list_user_rules` | `agoal_user_rules` | 查询用户 Agoal 规则周期（dws `agoal +user-rules`）。 |
| `list_user_rules_atomic` | `agoal_user_rules_atomic` | 获取用户的规则周期列表（dws `agoal user rules`，原子命令，结果透传）。 |
| `search_scorecard_entities` | `agoal_scorecard_search_entities` | 搜索计分卡指标与关键事项（dws `agoal scorecard search-entities`）。`keyword` 必填。 |
| `update_contract` | `agoal_contract_update` | 更新经营合约（dws `agoal contract update`，覆盖写）。 |
| `update_scorecard` | `agoal_scorecard_update` | 更新计分卡（dws `agoal scorecard update`）。 |
| `update_strategy` | `agoal_strategy_update` | 更新战略解码（dws `agoal strategy update`，覆盖写）。`content` 为实体 JSON 数组。 |
| `upsert_obj_template` | `agoal_obj_template_upsert` | 新增或更新目标模板（dws `agoal obj-template create-or-update`，覆盖写）。 |

## 人才档案 `bot.hrbrain()`

| 方法 | 旧名 | 说明 |
|---|---|---|
| `get_pool` | `hrbrain_get_pool` | 根据 poolCode 查询人才池详情（dws `hrbrain +get-pool` / `hrbrain talent-pool detail`）。 |
| `get_profile_career` | `hrbrain_profile_career` | 查询员工公司内职业历程（dws `hrbrain +profile-career` / `hrbrain profile career`）。 |
| `get_profile_metadata` | `hrbrain_profile_metadata` | 查询员工档案元数据结构（dws `hrbrain +profile-metadata` / `hrbrain profile metadata`）。 |
| `list_pool_employees` | `hrbrain_list_pool_employees` | 查询人才池内员工列表（dws `hrbrain +list-pool-employees` / `hrbrain talent-pool employees`）。 |
| `list_pools` | `hrbrain_list_pools` | 查询人才池列表（dws `hrbrain +list-pools` / `hrbrain talent-pool list`）。 |
| `list_profile_labels` | `hrbrain_profile_labels` | 批量查询员工档案标签（dws `hrbrain +profile-labels` / `hrbrain profile labels`）。 |
| `list_profile_performance` | `hrbrain_profile_performance` | 查询员工历史绩效记录（dws `hrbrain +profile-performance` / `hrbrain profile performance`）。 |
| `move_pool_members` | `hrbrain_pool_move_members` | 人才池人员出入池（dws `hrbrain talent-pool move-members`）。写操作。 |
| `query_profiles` | `hrbrain_query_profile` | 按模块批量查询员工档案数据（dws `hrbrain +query-profile` / `hrbrain profile query`）。 |
| `save_pool` | `hrbrain_pool_save` | 创建或更新人才池（dws `hrbrain talent-pool save`）。写操作。 |
| `search_employees` | `hrbrain_search_employees` | 按关键词、部门、职务、职级或人才池搜索员工（dws `hrbrain +search-employees` / `hrbrain search employees`）。 |
| `search_employees_structured` | `hrbrain_search_employees_structured` | 使用高级条件表达式搜索员工 （dws `hrbrain +search-employees-structured` / `hrbrain search employees-structured`）。 |
| `search_fields` | `hrbrain_search_fields` | 获取当前身份可用的高级人才搜索字段（dws `hrbrain +search-fields` / `hrbrain search fields`）。 |

## 开发者应用 `bot.devapp()`

| 方法 | 旧名 | 说明 |
|---|---|---|
| `add_app_members` | `devapp_member_add` | 添加应用成员（dws `devapp +member-add`）。`user_ids` 不能为空、不能重复；写后读回确认全部存在。 |
| `add_app_members_atomic` | `dev_app_member_add` | 添加应用成员（dws `dev app member add`）。`user_ids` 逗号 / 分号分隔或 JSON 数组。 |
| `add_app_permission` | `dev_app_permission_add` | 申请应用权限（dws `dev app permission add`）。`scope_values` 逗号 / 分号分隔。 |
| `add_mcp_member` | `dev_mcp_member_add` | 添加开发协作者（dws `dev mcp member add`）。`user_ids` 逗号 / 分号分隔的 staffId。 |
| `bind_mcp_credential` | `dev_mcp_credential_bind` | 绑定凭证到服务（dws `dev mcp credential bind`；带鉴权服务须在发布工具前绑定）。 |
| `check_version_approval` | `devapp_version_check_approval` | 检查版本发布审批要求（dws `devapp +version-check-approval`）： `publish_dev_app_version` + `precheckOnly=true`，只预检不发布。 |
| `check_version_approval_atomic` | `dev_app_version_check_approval` | 发布前预检审批要求（dws `dev app version check-approval`，`precheckOnly=true`，只读）。 |
| `configure_app_security` | `dev_app_security_config` | 更新应用安全配置（dws `dev app security config`，整组覆盖）。 |
| `configure_robot` | `devapp_robot_config` | 创建或更新应用机器人配置（dws `devapp +robot-config`，upsert），写后读回逐项校验。 |
| `configure_robot_atomic` | `dev_app_robot_config` | 创建或更新机器人配置（dws `dev app robot config`，upsert）。 |
| `configure_webapp` | `devapp_webapp_config` | 配置网页应用（dws `devapp +webapp-config`），写后读回逐项校验。 |
| `configure_webapp_atomic` | `dev_app_webapp_config` | 配置网页应用（dws `dev app webapp config`），至少一项非空。 |
| `create_app` | `devapp_create` | 创建开放平台企业内部应用（dws `devapp +create`）。创建后按回执的 unifiedAppId 读回校验名称等字段。 |
| `create_app_atomic` | `dev_app_create` | 创建应用（dws `dev app create`）。 |
| `create_event_definition` | `dev_event_create` | 创建事件定义草稿（dws `dev event create --file`）。 |
| `create_hsf_mcp_tool` | `dev_mcp_tool_create_hsf` | 创建 HSF 型 MCP 工具（dws `dev mcp tool create-hsf`）。 |
| `create_liteapp` | `dev_liteapp_create` | 创建轻应用（dws `dev liteapp create`）。 |
| `create_mcp_service` | `dev_mcp_service_create` | 创建 MCP 服务（dws `dev mcp service create`）。`server_name` 为 kebab-case 英文标识（建议传）。 |
| `create_mcp_tool` | `dev_mcp_tool_create` | 创建 HTTP 型 MCP 工具（dws `dev mcp tool create`，远端 `mcp_tool_create_http`）。 |
| `create_version` | `devapp_version_create` | 创建应用版本（dws `devapp +version-create`）。按回执 versionId 读回版本详情校验。 |
| `create_version_atomic` | `dev_app_version_create` | 创建应用版本（dws `dev app version create`）。 |
| `debug_event_definition` | `dev_event_debug` | 调试事件定义（dws `dev event debug`）。成功时还要求四个阶段全部为 true 且 `debugPassed=true`， 并补 `nextCommand`（下一步 publish 命令）。 |
| `debug_mcp_credential` | `dev_mcp_credential_debug` | 调试凭证账号（dws `dev mcp credential debug`）。 |
| `debug_mcp_tool` | `dev_mcp_tool_debug` | 调试 MCP 工具（dws `dev mcp tool debug`）。必须给 `credential_id` 或 `no_credential=true`。 |
| `delete_app` | `devapp_delete` | 删除开放平台企业内部应用（dws `devapp +delete`，不可逆）。 |
| `delete_app_atomic` | `dev_app_delete` | 删除应用（dws `dev app delete`，不可逆）。 |
| `delete_liteapp` | `dev_liteapp_delete` | 删除轻应用（dws `dev liteapp delete <unifiedAppId>`）。 |
| `delete_mcp_credential` | `dev_mcp_credential_delete` | 删除凭证账号（dws `dev mcp credential delete`）。 |
| `delete_mcp_service` | `dev_mcp_service_delete` | 删除 MCP 服务（dws `dev mcp service delete`）。 |
| `delete_mcp_tool` | `dev_mcp_tool_delete` | 删除 MCP 工具（dws `dev mcp tool delete`）。 |
| `disable_app` | `devapp_disable` | 停用开放平台企业内部应用（dws `devapp +disable`），读回状态须为 `disabled`。 |
| `disable_app_atomic` | `dev_app_disable` | 停用应用（dws `dev app disable`）。 |
| `disable_robot` | `devapp_robot_disable` | 停用应用机器人（dws `devapp +robot-disable`），读回 robotStatus 须为 `UNCONFIGURED`。 |
| `disable_robot_atomic` | `dev_app_robot_disable` | 停用机器人（dws `dev app robot disable`）。 |
| `enable_app` | `devapp_enable` | 启用开放平台企业内部应用（dws `devapp +enable`），读回状态须为 `normal`。 |
| `enable_app_atomic` | `dev_app_enable` | 启用应用（dws `dev app enable`）。 |
| `enable_robot` | `devapp_robot_enable` | 启用应用机器人（dws `devapp +robot-enable`），读回 robotStatus 须为 `ONLINE`。 |
| `enable_robot_atomic` | `dev_app_robot_enable` | 启用机器人（dws `dev app robot enable`）。 |
| `get_app` | `devapp_get` | 查询开放平台企业内部应用详情（dws `devapp +get`）。返回原始响应（已校验 unifiedAppId 回显）。 |
| `get_app_atomic` | `dev_app_get` | 查询应用详情（dws `dev app get`）。`unified_app_id` 与 `app_key` 二选一。 |
| `get_app_credentials` | `devapp_credentials_get` | 读取开放平台应用凭证（dws `devapp +credentials-get`）。返回凭证对象（含密钥，注意不要外泄）。 |
| `get_app_credentials_atomic` | `dev_app_credentials_get` | 读取应用凭证（dws `dev app credentials get`）。 |
| `get_app_scope` | `dev_app_scope_get` | 查询应用可见范围（dws `dev app scope get`，远端工具 `get_dev_app_visible_scope`）。 |
| `get_event_definition` | `dev_event_get` | 查询事件定义（dws `dev event get`）。`view`：`draft` \| `published`。 |
| `get_liteapp` | `dev_liteapp_detail` | 查询轻应用详情（dws `dev liteapp detail <unifiedAppId>`）。 |
| `get_liteapp_credential` | `dev_liteapp_credential` | 查询轻应用凭证（dws `dev liteapp credential <unifiedAppId>`，含密钥）。 |
| `get_mcp_auth` | `dev_mcp_auth_get` | 查询下游鉴权配置（dws `dev mcp auth get`）。 |
| `get_mcp_credential` | `dev_mcp_credential_get` | 查询凭证账号详情（dws `dev mcp credential get`）。 |
| `get_mcp_service` | `dev_mcp_service_get` | 查询 MCP 服务开发配置（dws `dev mcp service get`）。 |
| `get_mcp_tool` | `dev_mcp_tool_get` | 查询工具详情（dws `dev mcp tool get`）。 |
| `get_mcp_url` | `dev_mcp_url_get` | 获取 MCP 实例接入地址（dws `dev mcp url get`）。`source`：`MARKET`（默认）\| `PUBLISHED`。 |
| `get_robot` | `devapp_robot_get` | 查询应用机器人配置（dws `devapp +robot-get`）。 |
| `get_robot_atomic` | `dev_app_robot_get` | 查询机器人配置（dws `dev app robot get`）。 |
| `get_robot_creation_result` | `dev_app_robot_result` | 查询机器人建号结果（dws `dev app robot result`）。 |
| `get_version` | `devapp_version_get` | 查询应用版本详情（dws `devapp +version-get`）。 |
| `get_version_atomic` | `dev_app_version_get` | 查询版本详情（dws `dev app version get`）。 |
| `get_version_status` | `devapp_version_status` | 查询版本发布 / 审批状态（dws `devapp +version-status`）。 |
| `get_version_status_atomic` | `dev_app_version_status` | 查询版本发布 / 审批状态（dws `dev app version status`）。 |
| `get_webapp` | `devapp_webapp_get` | 查询网页应用配置（dws `devapp +webapp-get`）。 |
| `get_webapp_atomic` | `dev_app_webapp_get` | 查询网页应用配置（dws `dev app webapp get`）。 |
| `lint_event_definition` | `dev_event_lint` | 本地检查事件定义文件（dws `dev event lint`，不访问网络）。返回 `{valid, issues}`。 |
| `list_app_events` | `devapp_event_list` | 查询应用已订阅事件（dws `devapp +event-list`）。返回 `{count, events, hasMore, nextCursor?}`。 |
| `list_app_events_atomic` | `dev_app_event_list` | 查询应用订阅事件（dws `dev app event list`）。 |
| `list_app_members` | `devapp_member_list` | 查询应用成员（dws `devapp +member-list`）。`user_id` 在本地精确筛选。返回 `{count, members}`。 |
| `list_app_members_atomic` | `dev_app_member_list` | 查询应用成员（dws `dev app member list`）。 |
| `list_app_permissions` | `devapp_permission_list` | 查询应用权限点（dws `devapp +permission-list`）。返回 `{count, permissions, hasMore, nextCursor?}`。 |
| `list_app_permissions_atomic` | `dev_app_permission_list` | 查询应用权限点（dws `dev app permission list`）。 |
| `list_apps` | `devapp_list` | 查询开放平台企业内部应用列表（dws `devapp +list`）。返回 `{count, apps, hasMore, nextCursor?}`。 |
| `list_apps_atomic` | `dev_app_list` | 查询开放平台企业内部应用列表（dws `dev app list`）。 |
| `list_event_definitions` | `dev_event_list` | 查询应用事件定义列表（dws `dev event list`）。 |
| `list_hsf_methods` | `dev_mcp_hsf_method_list` | 查询 HSF 接口方法与 DTO 字段（dws `dev mcp hsf method-list`）。 |
| `list_liteapps` | `dev_liteapp_list` | 查询我创建的轻应用（dws `dev liteapp list`）。`size` 1-50（默认 20），`offset` >= 0。 |
| `list_mcp_credentials` | `dev_mcp_credential_list` | 查询凭证账号（dws `dev mcp credential list`）。 |
| `list_mcp_members` | `dev_mcp_member_list` | 查询开发协作者（dws `dev mcp member list`）。 |
| `list_mcp_services` | `dev_mcp_service_list` | 查询有开发权限的 MCP 服务（dws `dev mcp service list`）。`cursor` 从 1 开始，`page_size` ≤ 100。 |
| `list_mcp_tool_versions` | `dev_mcp_tool_versions` | 查询工具版本（dws `dev mcp tool versions`）。 |
| `list_mcp_tools` | `dev_mcp_tool_list` | 查询服务下的工具（dws `dev mcp tool list`）。 |
| `list_versions` | `devapp_version_list` | 查询应用版本列表（dws `devapp +version-list`）。返回 `{count, versions, hasMore, nextCursor?}`。 |
| `list_versions_atomic` | `dev_app_version_list` | 查询应用版本列表（dws `dev app version list`）。 |
| `offline_event_definition` | `dev_event_offline` | 下线事件定义（dws `dev event offline`，远端工具 `remove_event_definition`）。 |
| `publish_event_definition` | `dev_event_publish` | 启用事件定义（dws `dev event publish`）。 |
| `publish_mcp_tool` | `dev_mcp_tool_publish` | 发布 MCP 工具（dws `dev mcp tool publish`）。 |
| `publish_version` | `dev_app_version_publish` | 发布版本（dws `dev app version publish`，`precheckOnly=false`）。 |
| `remove_app_members` | `devapp_member_remove` | 移除应用成员（dws `devapp +member-remove`）。写后读回确认全部已移除。 |
| `remove_app_members_atomic` | `dev_app_member_remove` | 移除应用成员（dws `dev app member remove`）。 |
| `remove_app_permission` | `dev_app_permission_remove` | 移除应用权限（dws `dev app permission remove`）。 |
| `remove_mcp_member` | `dev_mcp_member_remove` | 移除开发协作者（dws `dev mcp member remove`）。 |
| `save_mcp_auth` | `dev_mcp_auth_save` | 保存下游鉴权配置（dws `dev mcp auth save`）。 |
| `save_mcp_credential` | `dev_mcp_credential_save` | 保存凭证账号（dws `dev mcp credential save`）。dry_run 时 content 以 `{"redacted":true}` 代替。 |
| `set_app_scope` | `dev_app_scope_set` | 设置应用可见范围（dws `dev app scope set`，远端工具 `update_dev_app_visible_scope`）。 |
| `submit_robot_creation` | `dev_app_robot_submit` | 异步提交机器人建号任务（dws `dev app robot submit`）。之后用 [`Self::dev_app_robot_result`] 轮询。 |
| `subscribe_app_events` | `devapp_event_subscribe` | 订阅应用事件（dws `devapp +event-subscribe`）。写后最多 20 页（100 条/页）读回确认全部 eventCode。 |
| `subscribe_app_events_atomic` | `dev_app_event_subscribe` | 订阅应用事件（dws `dev app event subscribe`）。`event_codes` 逗号 / 分号分隔或 JSON 数组。 |
| `unbind_mcp_credential` | `dev_mcp_credential_unbind` | 解绑服务凭证（dws `dev mcp credential unbind`）。 |
| `unsubscribe_app_events` | `dev_app_event_unsubscribe` | 退订应用事件（dws `dev app event unsubscribe`）。 |
| `update_app` | `devapp_update` | 修改开放平台企业内部应用基础信息（dws `devapp +update`），写后读回校验。 |
| `update_app_atomic` | `dev_app_update` | 修改应用基础信息（dws `dev app update`），至少一项非空。 |
| `update_event_definition` | `dev_event_update` | 更新事件定义草稿（dws `dev event update`）。文件里的 eventKey 必须与 `event_key` 一致。 |
| `update_hsf_mcp_tool` | `dev_mcp_tool_update_hsf` | 更新 HSF 型 MCP 工具（dws `dev mcp tool update-hsf`，部分更新）。 |
| `update_liteapp` | `dev_liteapp_update` | 修改轻应用（dws `dev liteapp update <unifiedAppId>`）。 |
| `update_mcp_service` | `dev_mcp_service_update` | 更新 MCP 服务（dws `dev mcp service update`），至少一项。 |
| `update_mcp_tool` | `dev_mcp_tool_update` | 更新 HTTP 型 MCP 工具（dws `dev mcp tool update`，远端 `mcp_tool_update_http`，全量提交）。 |
| `validate_event_definition` | `dev_event_validate` | 静态校验事件定义（dws `dev event validate`，远端）。 |

## 开发文档 `bot.devdoc()`

| 方法 | 旧名 | 说明 |
|---|---|---|
| `search_docs` | `devdoc_search` | 搜索钉钉开放平台开发文档（dws `devdoc +search-docs` / `devdoc article search` / `dev doc search`）。 |

## 直播 `bot.live()`

| 方法 | 旧名 | 说明 |
|---|---|---|
| `list_my_lives` | `live_list_my_lives` | 查看当前用户发起的直播列表与基础统计（dws `live +list-my-lives` / `live stream list`）。 |

## 授权 `bot.pat()`

| 方法 | 旧名 | 说明 |
|---|---|---|
| `grant_scopes` | `pat_chmod` | 授予 PAT 行为 scope（dws `pat chmod`）。写操作。 |
| `set_browser_policy` | `pat_browser_policy` | 配置 PAT 授权时是否允许打开本地浏览器（dws `pat +browser-policy` / `pat browser-policy`）。 |

## 消息与群聊

这些方法直接挂在 `DingTalkBot` 上。下表只列出改过名的方法。

| 方法 | 旧名 |
|---|---|
| `list_unread_chats` | `unread_chats` |
| `list_chats` | `chat_list` |
| `list_my_groups` | `my_groups` |
| `get_conversation_info` | `conversation_info` |
| `list_group_members` | `chat_members` |
| `list_top_conversations` | `top_conversations` |
| `set_conversation_top` | `set_top` |
| `create_group` | `chat_create` |
| `rename_group` | `chat_rename` |
| `list_events` | `event_list` |
| `list_event_subscriptions` | `event_status` |
| `cancel_event_subscription` | `event_stop` |
| `get_read_status` | `read_status` |
| `get_message_send_status` | `message_send_status` |
| `get_resource_url` | `resource_url` |
| `get_resource_folder` | `resource_folder` |
| `list_categories` | `category_list` |
| `list_category_conversations` | `category_conversations` |
| `query_category` | `category_query` |
| `create_category` | `category_create` |
| `delete_category` | `category_delete` |
| `rename_category` | `category_rename` |
| `add_conversation_to_category` | `category_add_conversation` |
| `remove_conversation_from_category` | `category_remove_conversation` |
| `search_groups` | `chat_search` |
| `get_group_by_id` | `chat_get_by_group_id` |
| `get_group_members` | `chat_members_get` |
| `get_group_invite_url` | `chat_invite_url` |
| `list_my_chats` | `chat_list_mine` |
| `list_join_requests` | `chat_join_requests` |
| `audit_join_request` | `chat_audit_join` |
| `batch_audit_join_requests` | `chat_batch_audit_join` |
| `transfer_group_owner` | `chat_transfer_owner` |
| `quit_group` | `chat_quit` |
| `dismiss_group` | `chat_dismiss` |
| `update_group_icon` | `chat_update_icon` |
| `update_group_nick` | `chat_update_nick` |
| `update_group_alias` | `chat_update_alias` |
| `set_group_history` | `chat_set_history` |
| `update_group_settings` | `chat_update_settings` |
| `mute_group` | `chat_mute` |
| `mute_group_members` | `chat_mute_members` |
| `set_group_admin` | `chat_set_admin` |
| `list_group_bots` | `chat_bots` |
| `list_group_roles` | `chat_roles` |
| `add_group_role` | `chat_role_add` |
| `update_group_role` | `chat_role_update` |
| `remove_group_role` | `chat_role_remove` |
| `query_user_group_roles` | `chat_role_query_user` |
| `set_user_group_role` | `chat_role_set_user` |
| `remove_user_group_role` | `chat_role_remove_user` |
| `search_my_bots` | `bot_search_mine` |
| `find_bot` | `bot_find` |
| `get_event_schema` | `event_schema` |
| `send_app_event` | `event_send` |
| `list_flagged_messages` | `flag_list` |
| `list_thread_replies` | `thread_replies` |
| `list_recent_conversations` | `recent_conversations` |
| `list_at_me_messages` | `at_me_messages` |
