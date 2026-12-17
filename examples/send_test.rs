//! 用自己的账号测试发送：文本、图片、文件，全部只发到“和自己的单聊”，不会发给别人。
//!
//!   cargo run --example send_test                          真发（自动生成测试图片和测试文件）
//!   cargo run --example send_test -- --dry-run             只打印参数，不发送
//!   cargo run --example send_test -- 图片.png 文件.pdf      用指定的本地图片 / 文件（工作目录内的相对路径）
//!
//! 图片：`send_image(本地路径)`；以及先 `dingtalk-file/upload_media` 拿 mediaId 再 `send_image_by_id`。
//! 文件：`send_file`（init → PUT 上传 → commit → 发文件消息）。

use std::path::Path;

use dingtalk_bot::dingtalk::files;
use dingtalk_bot::{ApiResult, BotEvent, BotOptions, DingTalkBot, SendOptions, Target};

const TEST_DIR: &str = "target/send_test";

fn show(title: &str, r: &ApiResult) {
    println!("\n== {title}: ok={} dry_run={} tool={:?}", r.ok, r.dry_run, r.tool);
    if let Some(e) = &r.error {
        println!("   error: {e} code={:?}", r.error_code);
    }
    if let Some(a) = &r.arguments {
        let s = a.to_string();
        println!("   arguments: {}", s.chars().take(800).collect::<String>());
    }
    if let Some(d) = &r.data {
        let s = d.to_string();
        println!("   data: {}", s.chars().take(1500).collect::<String>());
    }
}

/// 生成一张 240x120 的渐变 PNG。
fn make_test_image(path: &Path) -> anyhow::Result<()> {
    let img = image::RgbImage::from_fn(240, 120, |x, y| {
        image::Rgb([(x * 255 / 240) as u8, (y * 255 / 120) as u8, 160])
    });
    img.save(path)?;
    Ok(())
}

fn make_test_file(path: &Path, tag: &str) -> anyhow::Result<()> {
    let body = format!(
        "dingtalk-bot 文件发送测试\n标记: {tag}\n时间: {}\n",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
    );
    std::fs::write(path, body)?;
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let dry_run = args.iter().any(|a| a == "--dry-run");
    args.retain(|a| a != "--dry-run");

    let tag = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
    std::fs::create_dir_all(TEST_DIR)?;
    let image_path = match args.first() {
        Some(p) => p.clone(),
        None => {
            let p = format!("{TEST_DIR}/test_image_{tag}.png");
            make_test_image(Path::new(&p))?;
            p
        }
    };
    let file_path = match args.get(1) {
        Some(p) => p.clone(),
        None => {
            let p = format!("{TEST_DIR}/test_file_{tag}.txt");
            make_test_file(Path::new(&p), &tag)?;
            p
        }
    };

    let bot = DingTalkBot::new(BotOptions {
        dry_run,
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
    println!(
        "账号 {} ({:?}) selfOpenId={me} dry_run={dry_run}",
        user.name.unwrap_or_default(),
        user.user_id
    );
    let to_self = Target::OpenDingTalkId(me);

    let mut results: Vec<(&str, bool)> = Vec::new();

    // 1. 文本
    let r = bot
        .send_text(
            &to_self,
            &format!("dingtalk-bot 文本发送测试 {tag}"),
            SendOptions { wait_delivery: true, ..Default::default() },
        )
        .await;
    show("1. 发送文本", &r);
    results.push(("文本", r.ok));

    // 2a. 图片：直接传本地路径
    println!("\n图片: {image_path}");
    let r = bot.send_image(&to_self, &image_path, SendOptions::default()).await;
    show("2a. 发送图片 send_image(路径)", &r);
    results.push(("图片(路径)", r.ok));

    // 2b. 图片：先自己上传拿 mediaId，再按 ID 发
    let r = async {
        let abs = files::safe_input_path(&bot.options().cwd, &image_path)?;
        let img = files::prepare_image(&abs)?;
        if dry_run {
            return Ok::<_, dingtalk_bot::DtError>("<dry-run media id>".to_string());
        }
        files::upload_chat_image(bot.caller(), &img).await
    }
    .await;
    let r = match r {
        Ok(media_id) => {
            println!("\n   mediaId={media_id}");
            bot.send_image_by_id(&to_self, &media_id, SendOptions::default()).await
        }
        Err(e) => ApiResult::err(&e),
    };
    show("2b. 发送图片 send_image_by_id(mediaId)", &r);
    results.push(("图片(mediaId)", r.ok));

    // 3. 文件
    println!("\n文件: {file_path}");
    let r = bot.send_file(&to_self, &file_path, dingtalk_bot::FileOptions::default()).await;
    show("3. 发送文件", &r);
    results.push(("文件", r.ok));

    println!("\n==== 汇总（标记 {tag}）====");
    for (name, ok) in &results {
        println!("  {name}: {}", if *ok { "成功" } else { "失败" });
    }
    bot.stop().await;
    if results.iter().all(|(_, ok)| *ok) {
        println!("全部成功，去钉钉“我自己”的会话里看一下。");
        Ok(())
    } else {
        anyhow::bail!("有发送失败，见上面的 error")
    }
}
