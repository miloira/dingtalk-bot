# 项目结构

```
dingtalk-bot/
├─ src/
│  ├─ main.rs            账号工具：login / status / logout
│  ├─ lib.rs             库入口，导出公共类型
│  ├─ bot.rs             DingTalkBot：生命周期、监听、处理链、基础发送、消息操作
│  ├─ message.rs         Message：入站事件和它的 reply / quote / react 等方法
│  ├─ guards.rs          内置中间件
│  ├─ send.rs            发送扩展：文件、送达确认、话题回复、流式卡片、资源下载
│  ├─ api.rs             会话、群、收藏、事件订阅管理
│  ├─ im_ext.rs          其余 chat 命令：编辑、置顶、Pin、会话分组、群设置、群角色等
│  ├─ event_ext.rs       consume、事件 schema、应用事件发送
│  ├─ history/           读历史、按 ID 读取、搜索、话题回复、收藏列表
│  ├─ products/          其他钉钉产品：通讯录、日历、待办、文档、AI 表格等
│  ├─ util.rs            工具函数
│  └─ dingtalk/          从 dws 移植的底层实现
│     ├─ login.rs / auth.rs / keychain.rs / config.rs   登录与登录态
│     ├─ mcp.rs          MCP JSON-RPC 客户端
│     ├─ event.rs / registry.rs                         事件订阅与 Stream 长连接、事件目录
│     ├─ chat.rs / chatmsg.rs                           消息参数构造与解析
│     ├─ files.rs        文件 / 图片上传、资源下载
│     ├─ resolver.rs     姓名、群名解析
│     └─ error.rs        错误类型
├─ examples/             quickstart、echo、send_test、quote_test、react_test、port_check
├─ tests/                离线测试
└─ docs/                 本文档（VitePress）
```

## 本地预览文档

```bat
cd docs
npm install
npm run dev
```

构建静态站点：`npm run build`，产物在 `docs/.vitepress/dist`。默认 `base` 是 `/dingtalk-bot/`，部署到域名根目录时设置环境变量 `DOCS_BASE=/`。
