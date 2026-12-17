# 介绍

dingtalk-bot 是一个 Rust 框架（库），让程序以**你本人的钉钉身份**收消息、发消息，并操作钉钉的各个产品（通讯录、日历、待办、文档、审批、AI 表格等）。对方看到的发送人是你，不是机器人。

自动回复、关键词规则、限流、接 LLM 等应用逻辑由你在代码里用中间件和路由组合。仓库里只附带一个账号工具 `dingtalk-bot`，用来登录、查看登录态和退出登录。

## 它是怎么做到的

钉钉官方有一个命令行工具 Workspace CLI（[dws](https://github.com/DingTalk-Real-AI/dingtalk-workspace-cli)），它通过钉钉开放的 MCP 网关和个人事件接口，以用户身份操作钉钉。dingtalk-bot 把 dws 里用到的那部分 Go 代码**直接移植成了 Rust**，所以运行时不需要 dws.exe，也不需要 Node.js。

| 能力 | 移植自 dws | dingtalk-bot 模块 |
|---|---|---|
| 登录（浏览器授权 / 设备码） | `internal/auth/oauth_provider.go`、`device_flow.go` | `dingtalk::login` |
| 登录态读写、自动刷新 | `internal/auth/token.go`、`profiles.go`、`filelock.go`、`internal/keychain` | `dingtalk::auth`、`dingtalk::keychain` |
| MCP 工具调用 | `internal/transport/client.go`、`internal/app/runner.go` | `dingtalk::mcp` |
| 以本人身份收消息 | `event +listen-im` | `dingtalk::event` |
| 以本人身份发消息 | `chat +messages-send` 等 | `dingtalk::chat`、`send` |
| 文件 / 图片上传下载 | `internal/shortcut/chat` | `dingtalk::files` |
| 姓名 / 群名解析 | `internal/shortcut/targetresolver` | `dingtalk::resolver` |

dws 共 562 个快捷命令，dingtalk-bot 已全部实现。消息、群聊和事件之外的产品在 `src/products/` 下，见[其他钉钉产品](./products)。逐项清单见[与 dws 功能对比](../reference/porting)。

## 登录态与 dws 共用

已经 `dws auth login` 过就不用再登录。dingtalk-bot 刷新 token 后，dws 也能继续用，因为刷新会轮换 refresh token，两边写的是同一处。

- 加密的 token 存在注册表 `HKCU\Software\DwsCli\keychain\dws-cli`，用 Windows DPAPI 加密，绑定当前 Windows 用户。
- 元数据存在 `%USERPROFILE%\.dws\profiles.json` 和 `token.json`。设置了 `%DWS_CONFIG_DIR%` 时改用那个目录。
- 刷新 token 时持有 `%USERPROFILE%\.dws\.data.lock`，和 dws 互斥，避免两边同时刷新。

## 收消息的流程

收消息等价于 `dws event +listen-im --kind all-direct -f ndjson`，但在进程内完成，没有 dws 的 `_bus` 守护进程。

1. 按事件类型创建个人事件订阅：`POST https://mcp.dingtalk.com/dws/subscription/user`，例如 EventKey `user_im_message_receive_o2o_all`。
2. 获取连接票据（`POST https://mcp.dingtalk.com/stream/connections/ticket`），建立 WebSocket 长连接。
3. 每收到一帧就回 ACK；收到 `SYSTEM ping` 原样回显；收到 `disconnect` 重新取票重连。断线后按 1 秒到 30 秒指数退避重连。
4. 按事件 ID 去重（保留 8192 条），按订阅 ID 分发，转换成 `Message`。
5. `stop()` 时逆序取消本进程创建的订阅。配了 `BotOptions::subscription_state_file` 时，进程被强杀后遗留的订阅会在下次第一次监听时先清理。

## 发消息的流程

通过 MCP 的 `tools/call`（JSON-RPC 2.0，请求头带 `Authorization: Bearer` 和 `x-user-access-token`）调用钉钉的工具，例如 `chat` 服务的 `send_personal_message`。每次发送都带幂等键 `uuid`，同一个键服务端只接收一次。

## 本人身份的探测

`start()` 会通过通讯录查出你本人的 openDingTalkId。**查不到就拒绝启动**，因为不知道哪些消息是自己发的，就可能自己回复自己。设置了 `handle_self = true` 时，查不到只会发出 `Error` 事件，不会拒绝启动。

## 和 dws-bot 的区别

dws-bot 通过子进程调用 `dws.exe`；dingtalk-bot 把协议直接实现在进程内。API 上的差异：

- `BotOptions` 去掉了 `dws_path` / `long_timeout`，新增 `config_dir`、`subscription_state_file`。`cwd` 是本地文件、图片、下载的根目录，只能访问它里面的相对路径。`stop()`、`ListenerHandle::stop()` 变成了 `async`。
- `RunResult` 改名为 `ApiResult`，没有 `stdout` / `stderr` / `args`，改为 `tool` / `arguments`。读取类结果不完整时 `ok=false`，已拿到的数据仍在 `data` 里（`failures` / `stopReason` 说明原因），和 dws 打印结果后非零退出一致。
- `run(args)` / `write(args)` 换成了 `read(product, tool, args)` / `call_tool_write(..)`。
- dws 的 `--page-token` 历史游标（dws 自己编码的 token）没有照搬，续页请用返回里的 `nextPage.time` / `nextCursor`。
