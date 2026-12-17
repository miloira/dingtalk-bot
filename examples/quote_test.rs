//! 用自己的账号测试引用回复：只在“和自己的单聊”里操作，不会发给别人。
//!
//!   cargo run --example quote_test               真发（发 1 条标记消息 + 1 条引用回复）
//!   cargo run --example quote_test -- <消息ID>   直接引用一条已有消息
//!
//! 步骤：发一条带随机标记的文本给自己 → 拿到它的 openMessageId（送达回执，拿不到就翻会话历史找）
//! → `bot.reply(消息ID, ..)` 引用回复 → 打印每一步的参数和结果。

use std::time::Duration;

use dingtalk_bot::{BotEvent, BotOptions, DingTalkBot, GetMessagesOptions, SendOptions, Target};
use serde_json::Value;

fn show(title: &str, r: &dingtalk_bot::ApiResult) {
    println!("\n== {title}: ok={} tool={:?}", r.ok, r.tool);
    if let Some(e) = &r.error {
        println!("   error: {e} code={:?}", r.error_code);
    }
    if let Some(a) = &r.arguments {
        println!("   arguments: {a}");
    }
    if let Some(d) = &r.data {
        let s = d.to_string();
        println!("   data: {}", s.chars().take(1500).collect::<String>());
    }
}

fn find_str(v: &Value, key: &str) -> Option<String> {
    match v {
        Value::Object(m) => m
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| m.values().find_map(|x| find_str(x, key))),
        Value::Array(a) => a.iter().find_map(|x| find_str(x, key)),
        _ => None,
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let bot = DingTalkBot::new(BotOptions {
        log_dir: Some("logs".into()),
        ..Default::default()
    });
    bot.on(|ev| {
        if let BotEvent::Error(e) = ev {
            eprintln!("[error] {e}");
        }
    });
    bot.start().await?;
    let me = bot.self_open_id().expect("start 已保证探测到本人 openDingTalkId");
    let user = bot.user().unwrap();
    println!("账号 {} ({:?}) selfOpenId={me}", user.name.unwrap_or_default(), user.user_id);
    let to_self = Target::OpenDingTalkId(me.clone());

    let mid = match std::env::args().nth(1) {
        Some(id) => id,
        None => {
            let marker = format!("dingtalk-bot 引用测试 {}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
            let r = bot
                .send_text(&to_self, &marker, SendOptions { wait_delivery: true, ..Default::default() })
                .await;
            show("1. 发标记消息给自己", &r);
            if !r.ok && r.data.is_none() {
                anyhow::bail!("发送失败，停止");
            }
            let mut mid = r.data.as_ref().and_then(|d| find_str(d, "openMessageId"));
            if mid.is_none() {
                println!("\n回执里没有 openMessageId，翻自聊历史找标记消息…");
                for attempt in 1..=5 {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    let h = bot
                        .get_messages(&to_self, GetMessagesOptions { limit: Some(20), no_reactions: true, ..Default::default() })
                        .await;
                    if attempt == 1 {
                        show("2. 读自聊历史", &h);
                    }
                    mid = h.data.as_ref().and_then(|d| d["messages"].as_array().cloned()).and_then(|ms| {
                        ms.iter()
                            .find(|m| m["text"].as_str() == Some(marker.as_str()))
                            .and_then(|m| m["messageId"].as_str().map(str::to_string))
                    });
                    if mid.is_some() {
                        break;
                    }
                }
            }
            mid.ok_or_else(|| anyhow::anyhow!("找不到标记消息的 openMessageId"))?
        }
    };
    println!("\n要引用的消息 ID: {mid}");

    let q = bot
        .reply(&mid, "这是 dingtalk-bot 对上一条的引用回复", dingtalk_bot::ReplyOptions { wait_delivery: true, ..Default::default() })
        .await;
    show("3. 引用回复 reply()", &q);
    println!("\n{}", if q.ok { "引用回复成功，去钉钉“我自己”的会话里看一下。" } else { "引用回复失败，见上面的 error。" });
    Ok(())
}
