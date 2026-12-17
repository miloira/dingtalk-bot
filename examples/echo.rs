//! 最小的监听回复例子：收到单聊消息就回一句“收到：<原文>”。
//!
//!   cargo run --example echo
//!
//! 默认会处理你自己发出的消息（`handle_self`），所以在钉钉里给“我自己”发一条消息就能测试；
//! 程序自己发出的回复会被识别并跳过，不会自己回自己。按 Ctrl+C 退出。

use dingtalk_bot::{BotOptions, DingTalkBot, ListenSpec};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let bot = DingTalkBot::new(BotOptions { handle_self: true, ..Default::default() });

    bot.fallback(|msg| async move {
        if msg.sender == "蓝鸽" {
            println!("[in] {}: {}", msg.sender, msg.text);
            msg.reply(&format!("收到：{}", msg.text)).await;
        }

    });

    bot.start().await?;
    bot.listen(ListenSpec::all_direct());
    println!("正在监听单聊消息，Ctrl+C 退出");

    tokio::signal::ctrl_c().await?;
    bot.stop().await;
    Ok(())
}
