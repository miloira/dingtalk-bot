---
layout: home

hero:
  name: dingtalk-bot
  text: 以你本人的钉钉身份收发消息
  tagline: Rust 框架。原生移植钉钉 Workspace CLI（dws），运行时不需要 dws.exe 和 Node.js
  actions:
    - theme: brand
      text: 快速开始
      link: /guide/getting-started
    - theme: alt
      text: 介绍
      link: /guide/introduction
    - theme: alt
      text: GitHub
      link: https://github.com/miloira/dingtalk-bot

features:
  - title: 本人身份
    details: 消息以你本人身份发出，对方看到的是你，不是机器人。
  - title: 中间件 + 路由
    details: 用 middleware、hear、fallback 组合自动回复；内置白名单、静默时段、限流等中间件。
  - title: 与 dws 共用登录态
    details: 已经 dws auth login 过就不用再登录；两边刷新 token 互斥，不会互相踩。
  - title: 覆盖 dws 全部 562 个快捷命令
    details: 消息、群聊、事件之外，还有通讯录、日历、待办、文档、钉盘、邮箱、审批、考勤、AI 表格等。
  - title: dry-run 与日志
    details: 写操作可以只拼参数不发送；收发记录按天写成 JSONL，便于排查。
  - title: 可离线测试
    details: 用假的 ToolCaller 代替真实 MCP 调用，用 dispatch 注入事件。
---
