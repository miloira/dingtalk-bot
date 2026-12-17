# 常见问题

| 现象 | 处理 |
|---|---|
| 启动报“未登录” | 运行 `dingtalk-bot login` |
| 登录报“组织未开放钉钉 CLI 访问” | 请组织管理员在钉钉开放平台开启 CLI 访问 |
| 报“已有实例在运行” | 另一个实例持有 `BotOptions::lock_file`。确认那个进程已经退出后再启动 |
| 收得到消息但不回复 | 检查中间件是否把消息拦掉了（日志里 `dir=skip` 的 `reason`），以及是否注册了 `hear` / `fallback` |
| 收不到事件 | 用 `bot.on` 看 `BotEvent::Listener` 的状态是否到了 `ready`；用 `dingtalk-bot status` 确认登录的是你要的组织 |
| 发送失败 | 看 `ApiResult.error`，或日志 `dir=fail` 的 `error`；先用 `dry_run` 看 `arguments` |
| 启动时报探测不到本人 openDingTalkId | 程序拒绝启动是为了避免自己回复自己。确认登录态有效、通讯录能查到本人 |
| 和 dws 同时监听 | 两边各有自己的订阅，可以并存。但不要让两个程序都自动回复同一批消息 |
| quickstart 和自己的程序同时跑 | 不要这样做。两个实例会对同一条消息各回复一次 |
| 进程被强杀后订阅还在 | 配 `subscription_state_file`，下次启动自动清理；或者用 `list_event_subscriptions` + `cancel_event_subscription` 手动取消 |
