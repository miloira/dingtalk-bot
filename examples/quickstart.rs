//! 最小示例：监听全部单聊，几条关键词规则 + 兜底回复。
//!
//!   cargo run --example quickstart -- --dry-run    只记日志不发
//!   cargo run --example quickstart                 真发
//!   cargo run --example quickstart -- --include-self 自己发的消息也处理（会对它们按规则回复）
//!
//! 注意：不要和 dingtalk-bot 主程序同时跑（共用 .bot.lock），两个实例会对同一条消息各回一次。

use dingtalk_bot::guards::{self, RateLimit};
use dingtalk_bot::{BotEvent, BotOptions, DingTalkBot, ListenSpec};
use regex::Regex;
use serde_json::Value;

/// 日志字段转成不带引号的文本。
fn s(v: &Value) -> String {
    match v {
        Value::String(x) => x.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let bot = DingTalkBot::new(BotOptions {
        dry_run: std::env::args().any(|a| a == "--dry-run"),
        ai_tag: false,
        log_dir: Some("logs".into()),
        lock_file: Some(".bot.lock".into()),
        subscription_state_file: Some(".bot.subscriptions.json".into()),
        // 自己发出的消息也进处理链；本程序发出的回复会按指纹自动跳过，不会自己回自己
        handle_self: std::env::args().any(|a| a == "--include-self"),
        ..Default::default()
    });

    // 过滤 + 限流（顺序即执行顺序）
    bot.middleware(guards::direct_only());
    bot.middleware(guards::block_name_keywords([
        "机器人",
        "助手",
        "通知",
        "系统",
    ]));
    bot.middleware(guards::quiet_hours(["23:30-08:00"]));
    bot.middleware(guards::rate_limit(RateLimit {
        cooldown_seconds: 30,
        max_per_hour: 40,
    }));

    // 路由：第一条命中即停
    bot.hear(Regex::new("^(在吗|在不在)")?, |msg| async move {
        msg.reply("在的，请说").await;
    });
    bot.hear("报价", |msg| async move {
        msg.quote("报价单稍后发你").await;
    });
    bot.hear(Regex::new("^查(.+)")?, |msg| async move {
        let keyword = msg.cap(1).trim().to_string();
        msg.reply(&format!("收到，正在查「{keyword}」")).await;
    });
    bot.fallback(|msg| async move {
        msg.reply(&format!("{}你好，我现在不在，稍后回复你。", msg.sender))
            .await;
    });

    // 其他事件
    bot.on(|ev| match ev {
        BotEvent::Reaction(m) => println!(
            "[reaction] {} {}",
            m.raw["reaction_name"], m.raw["operation_type"]
        ),
        BotEvent::Listener(s) => println!(
            "[listener] {} {} {}",
            s.kind,
            s.state,
            s.line.clone().unwrap_or_default()
        ),
        BotEvent::Log(r) => match r["dir"].as_str() {
            Some("in") => println!("[in] {}: {}", s(&r["sender"]), s(&r["text"])),
            Some("out") => println!(
                "[out{}] {} {}",
                if r.get("dryRun").is_some() {
                    ":dry"
                } else {
                    ""
                },
                s(&r["action"]),
                s(&r["reply"])
            ),
            Some("skip") => println!("[skip] {} {}", s(&r["reason"]), s(&r["sender"])),
            _ => {}
        },
        BotEvent::Error(e) => eprintln!("[error] {e}"),
        _ => {}
    });

    bot.start().await?;
    let user = bot.user().unwrap();
    println!(
        "账号 {} selfOpenId={} dryRun={}",
        user.name.unwrap_or_default(),
        bot.self_open_id().unwrap_or_default(),
        bot.options().dry_run
    );
    bot.listen(ListenSpec::all_direct());

    tokio::signal::ctrl_c().await?;
    bot.stop().await;
    Ok(())
}
