# 账号工具

仓库自带一个命令行程序 `dingtalk-bot`，只管理登录态，不做收发消息。

```
dingtalk-bot login  [--device] [--intl] [--no-browser] [--config-dir <目录>]
dingtalk-bot status [--profile <corpId[:userId]>] [--config-dir <目录>]
dingtalk-bot logout [--profile <corpId[:userId]>] [--config-dir <目录>]
```

| 参数 | 作用 |
|---|---|
| `--device` | 用设备码登录，适合没有浏览器的环境 |
| `--intl` | 国际版钉钉 |
| `--no-browser` | 不自动打开浏览器，只打印授权链接 |
| `--profile` | 多组织时选择账号：`corpId` 或 `corpId:userId` |
| `--config-dir` | 登录态目录，默认与 dws 共用 |

开发时也可以不编译 release，直接用 `cargo run --release -- login`。

## 在代码里登录

登录也可以在代码里完成：`dingtalk_bot::dingtalk::login::login_browser` / `login_device`。

## 登录态保存在哪里

| 内容 | 位置 |
|---|---|
| 加密的 token | `HKCU\Software\DwsCli\keychain\dws-cli`（DPAPI，当前 Windows 用户） |
| 元数据 | `%USERPROFILE%\.dws\profiles.json`、`token.json`，或 `%DWS_CONFIG_DIR%` |
| 刷新锁 | `%USERPROFILE%\.dws\.data.lock`，和 dws 互斥 |

这些位置与 dws 相同，所以 dws 和 dingtalk-bot 的登录态是同一份。
