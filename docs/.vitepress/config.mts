import { defineConfig } from 'vitepress'

export default defineConfig({
  lang: 'zh-CN',
  title: 'dingtalk-bot',
  description: '以本人钉钉身份收发消息、操作钉钉各产品的 Rust 框架',
  // 部署到 GitHub Pages 项目页；部署到域名根目录时设置 DOCS_BASE=/
  base: process.env.DOCS_BASE ?? '/dingtalk-bot/',
  cleanUrls: true,
  lastUpdated: true,

  themeConfig: {
    nav: [
      { text: '指南', link: '/guide/introduction', activeMatch: '/guide/' },
      { text: '参考', link: '/reference/porting', activeMatch: '/reference/' },
    ],

    sidebar: {
      '/guide/': [
        {
          text: '开始',
          items: [
            { text: '介绍', link: '/guide/introduction' },
            { text: '快速开始', link: '/guide/getting-started' },
            { text: '账号工具', link: '/guide/cli' },
            { text: '核心概念', link: '/guide/concepts' },
          ],
        },
        {
          text: '消息',
          items: [
            { text: '收消息', link: '/guide/receiving' },
            { text: '发消息', link: '/guide/sending' },
            { text: '消息操作', link: '/guide/message-actions' },
            { text: '读历史与搜索', link: '/guide/history' },
            { text: '会话与群管理', link: '/guide/conversations' },
            { text: '企业机器人与 Webhook', link: '/guide/robots' },
          ],
        },
        {
          text: '进阶',
          items: [
            { text: '事件订阅', link: '/guide/events' },
            { text: '其他钉钉产品', link: '/guide/products' },
            { text: '调用任意 MCP 工具', link: '/guide/mcp' },
            { text: '返回值、dry-run 与日志', link: '/guide/results' },
            { text: '测试', link: '/guide/testing' },
          ],
        },
        {
          text: '其他',
          items: [
            { text: '常见问题', link: '/guide/faq' },
            { text: '使用边界与安全', link: '/guide/safety' },
          ],
        },
      ],
      '/reference/': [
        {
          text: '参考',
          items: [
            { text: '方法对照表', link: '/reference/methods' },
            { text: '与 dws 功能对比', link: '/reference/porting' },
            { text: '项目结构', link: '/reference/structure' },
          ],
        },
      ],
    },

    socialLinks: [{ icon: 'github', link: 'https://github.com/miloira/dingtalk-bot' }],

    editLink: {
      pattern: 'https://github.com/miloira/dingtalk-bot/edit/main/docs/:path',
      text: '在 GitHub 上编辑此页',
    },

    search: {
      provider: 'local',
      options: {
        translations: {
          button: { buttonText: '搜索文档', buttonAriaLabel: '搜索文档' },
          modal: {
            noResultsText: '没有找到结果',
            resetButtonTitle: '清除查询',
            footer: { selectText: '选择', navigateText: '切换', closeText: '关闭' },
          },
        },
      },
    },

    outline: { level: [2, 3], label: '本页目录' },
    docFooter: { prev: '上一页', next: '下一页' },
    lastUpdated: { text: '最后更新' },
    returnToTopLabel: '回到顶部',
    sidebarMenuLabel: '菜单',
    darkModeSwitchLabel: '主题',
    lightModeSwitchTitle: '切换到浅色模式',
    darkModeSwitchTitle: '切换到深色模式',

    footer: {
      message: '基于 MIT 许可发布',
    },
  },
})
