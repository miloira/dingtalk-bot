# 使用边界与安全

## 能收到什么

你账号的所有单聊；开了 `all-group` 还包括你所在所有群的消息。

## 别人看不出是自动回复

回复以你本人身份发出。务必配好白名单、静默时段和限流，避免对领导、客户乱回。

建议的上线顺序：

1. 开 `dry_run`，看日志里的回复内容和 `arguments`。
2. 在和自己的单聊里测。`examples/` 下的示例都只发给自己。
3. 用 `guards::allow_senders` 只放一两个熟人试用。
4. 再考虑扩大范围。

```rust
use dingtalk_bot::guards;

bot.middleware(guards::allow_senders(["DKxxxx"]));   // 只处理这些 openDingTalkId
```

## 文件访问

发送和下载只能访问工作目录（`BotOptions::cwd`）内的相对路径。绝对路径、`..` 越界和指向外部的符号链接都会被拒绝，程序不会读写工作目录外的文件。

## 凭证

- 登录态由 DPAPI 加密，绑定当前 Windows 用户，不要把 `%USERPROFILE%\.dws` 拷给别人。
- robotCode、Webhook token、`DWS_CLIENT_SECRET` 放在环境变量或配置文件里，不要写进代码仓库。
- `log_content = false` 可以让日志不记录消息正文。

## 依赖钉钉的接口

协议是从 dws 源码移植的，依赖钉钉开放的 MCP 网关与个人事件接口。钉钉服务端改协议时需要同步更新。

## 不是官方机器人产品

没有机器人资料卡，本质是程序代你收发消息。
