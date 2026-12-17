//! 本地文件发送、Markdown 本地图片、消息资源下载。
//!
//! 移植自 dws：
//! - `internal/errors/validate.go` SafeInputPath（只允许工作目录内的相对路径）
//! - `internal/helpers/chat.go` 会话文件上传（init → PUT → commit）
//! - `internal/helpers/chat_markdown_images.go`、`chat_image_upload.go`、`chat_personal_emotion.go`
//!   Markdown 本地图片（`dingtalk-file/upload_media`，>2MiB 自动压缩）
//! - `internal/shortcut/chat/resource_download.go`、`resource_recovery.go`、`chat_message.go`
//!   资源下载（整文件 / 分段续传）与批量下载账本

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use md5::{Digest, Md5};
use serde_json::{json, Map, Value};
use sha2::Sha256;

use super::chatmsg;
use super::error::{DtError, DtResult};
use super::ToolCaller;

/// 上传 PUT 的超时。
pub const FILE_PUT_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// 下载超时。
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(10 * 60);
pub const MAX_LOCAL_IMAGES: usize = 9;
pub const IMAGE_MAX_BYTES: u64 = 2 * 1024 * 1024;
pub const IMAGE_AUTO_COMPRESS_BYTES: u64 = 10 * 1024 * 1024;
const MIN_COMPRESS_SIDE: u32 = 64;
const MAX_DIMENSION: u32 = 8192;
const MAX_PIXELS: u64 = 32_000_000;
const GIF_MAX_FRAME_PIXELS: u64 = 64_000_000;

fn io_err(what: &str, e: impl std::fmt::Display) -> DtError {
    DtError::validation(format!("{what}: {e}"))
}

/* ------------------------------------------------------------------ */
/* SafeInputPath                                                       */
/* ------------------------------------------------------------------ */

fn has_bad_chars(s: &str) -> bool {
    s.chars().any(|c| {
        (c < ' ' && c != '\t' && c != '\n')
            || c == '\u{7f}'
            || ('\u{200b}'..='\u{200d}').contains(&c)
            || c == '\u{feff}'
            || ('\u{202a}'..='\u{202e}').contains(&c)
            || ('\u{2028}'..='\u{2029}').contains(&c)
            || ('\u{2066}'..='\u{2069}').contains(&c)
    })
}

fn is_abs_like(p: &str) -> bool {
    let q = p.replace('\\', "/");
    Path::new(p).is_absolute()
        || Path::new(p).has_root()
        || q.starts_with('/')
        || (q.len() >= 2 && q.as_bytes()[1] == b':' && q.as_bytes()[0].is_ascii_alphabetic())
}

fn canonical_existing_prefix(p: &Path) -> std::io::Result<PathBuf> {
    let mut tail = Vec::new();
    let mut cur = p.to_path_buf();
    loop {
        if cur.exists() {
            let mut c = std::fs::canonicalize(&cur)?;
            for t in tail.iter().rev() {
                c.push(t);
            }
            return Ok(c);
        }
        match (cur.file_name().map(|f| f.to_os_string()), cur.parent()) {
            (Some(f), Some(parent)) => {
                tail.push(f);
                cur = parent.to_path_buf();
            }
            _ => return Ok(p.to_path_buf()),
        }
    }
}

/// 只接受工作目录内（解析符号链接后）的相对路径，返回绝对路径。
pub fn safe_input_path(cwd: &Path, raw: &str) -> DtResult<PathBuf> {
    if has_bad_chars(raw) {
        return Err(DtError::validation(format!(
            "文件路径 {raw:?} 含有控制字符"
        )));
    }
    if raw.trim().is_empty() {
        return Err(DtError::validation("文件路径不能为空"));
    }
    if is_abs_like(raw) {
        return Err(DtError::validation(format!(
            "文件路径必须是工作目录内的相对路径，收到 {raw:?}"
        )));
    }
    let base = std::fs::canonicalize(cwd).map_err(|e| io_err("无法解析工作目录", e))?;
    let joined = base.join(raw);
    let resolved = canonical_existing_prefix(&joined).map_err(|e| io_err("无法解析路径", e))?;
    let resolved = normalize(&resolved);
    if !resolved.starts_with(&base) {
        return Err(DtError::validation(format!(
            "文件路径 {raw:?} 解析后位于工作目录之外"
        )));
    }
    Ok(resolved)
}

fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/* ------------------------------------------------------------------ */
/* 会话文件上传                                                         */
/* ------------------------------------------------------------------ */

/// 本地文件元数据。
#[derive(Debug, Clone)]
pub struct LocalFile {
    pub path: PathBuf,
    pub name: String,
    /// 扩展名（不含点，保留大小写）。
    pub file_type: String,
    pub size: u64,
    pub md5: String,
}

pub fn local_file_meta(abs: &Path) -> DtResult<LocalFile> {
    let md = std::fs::metadata(abs)
        .map_err(|e| io_err(&format!("无法读取文件 {}", abs.display()), e))?;
    if md.is_dir() {
        return Err(DtError::validation(format!(
            "{} 是目录，不是文件",
            abs.display()
        )));
    }
    let name = abs
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let file_type = Path::new(&name)
        .extension()
        .map(|e| e.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut f = std::fs::File::open(abs).map_err(|e| io_err("无法打开文件", e))?;
    let mut h = Md5::new();
    std::io::copy(&mut f, &mut h).map_err(|e| io_err("读取文件失败", e))?;
    Ok(LocalFile {
        path: abs.to_path_buf(),
        name,
        file_type,
        size: md.len(),
        md5: hex::encode(h.finalize()),
    })
}

/// 上传目标（`init/commit_conversation_file_upload` 的目标字段）。
#[derive(Debug, Clone)]
pub enum UploadTarget {
    Conversation(String),
    OpenDingTalkId(String),
    UserId(String),
}

impl UploadTarget {
    fn apply(&self, a: &mut Map<String, Value>) {
        let (k, v) = match self {
            UploadTarget::Conversation(v) => ("openConversationId", v),
            UploadTarget::OpenDingTalkId(v) => ("openDingTalkId", v),
            UploadTarget::UserId(v) => ("userId", v),
        };
        a.insert(k.into(), json!(v));
    }
}

/// init / commit 上传凭证。
#[derive(Debug, Clone, PartialEq)]
pub struct UploadInfo {
    pub resource_url: String,
    pub upload_key: String,
    pub headers: Vec<(String, String)>,
}

pub fn parse_upload_info(data: &Value) -> DtResult<UploadInfo> {
    let d = match data.get("result") {
        Some(r) if r.is_object() => r,
        _ => data,
    };
    let s = |keys: &[&str]| chatmsg::first_string(d, keys);
    let mut url = s(&["resourceUrl", "resourceURL", "url"]);
    if url.is_empty() {
        url = d
            .get("resourceUrls")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .map(chatmsg::scalar_string)
            .unwrap_or_default();
    }
    let key = s(&["uploadKey", "key"]);
    if url.is_empty() || key.is_empty() {
        return Err(DtError::api(format!(
            "上传凭证不完整：resourceUrl={:?}, uploadKey={:?}",
            !url.is_empty(),
            key
        )));
    }
    let mut headers = Vec::new();
    for hk in ["headers", "ossHeaders"] {
        if let Some(Value::Object(m)) = d.get(hk) {
            for (k, v) in m {
                let v = chatmsg::scalar_string(v);
                if !v.is_empty() {
                    headers.retain(|(x, _): &(String, String)| !x.eq_ignore_ascii_case(k));
                    headers.push((k.clone(), v));
                }
            }
        }
    }
    Ok(UploadInfo {
        resource_url: url,
        upload_key: key,
        headers,
    })
}

fn find_i64(v: &Value, keys: &[&str], depth: u8) -> Option<i64> {
    if depth > 16 {
        return None;
    }
    let num = |x: &Value| match x {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    };
    match v {
        Value::Object(m) => {
            for k in keys {
                if let Some(n) = m.get(*k).and_then(num) {
                    return Some(n);
                }
            }
            m.values().find_map(|c| find_i64(c, keys, depth + 1))
        }
        Value::Array(a) => a.iter().find_map(|c| find_i64(c, keys, depth + 1)),
        Value::String(s) if s.trim_start().starts_with('{') || s.trim_start().starts_with('[') => {
            serde_json::from_str::<Value>(s)
                .ok()
                .and_then(|x| find_i64(&x, keys, depth + 1))
        }
        _ => None,
    }
}

/// commit 结果里的 (dentryId, spaceId)。
pub fn parse_dentry_space(commit: &Value) -> DtResult<(i64, i64)> {
    let d = find_i64(commit, &["dentryId", "dentryID"], 0).unwrap_or(0);
    let s = find_i64(commit, &["spaceId", "spaceID"], 0).unwrap_or(0);
    if d == 0 || s == 0 {
        return Err(DtError::api("上传结果缺少 dentryId 或 spaceId"));
    }
    Ok((d, s))
}

/// commit 结果里的 downloadUrl（机器人发文件用）。
pub fn parse_download_url(commit: &Value) -> DtResult<String> {
    let d = match commit.get("result") {
        Some(r) if r.is_object() => r,
        _ => commit,
    };
    let u = chatmsg::first_string(d, &["downloadUrl"]);
    if u.is_empty() {
        return Err(DtError::api("上传结果缺少 downloadUrl"));
    }
    Ok(u)
}

/// 发送文件消息的 content（键顺序固定，与 dws 一致）。
pub fn file_content(f: &LocalFile, dentry: i64, space: i64) -> String {
    format!(
        "{{\"dentryId\":{dentry},\"spaceId\":{space},\"fileName\":{},\"fileType\":{},\"filePath\":{},\"fileSize\":{}}}",
        serde_json::to_string(&f.name).unwrap(),
        serde_json::to_string(&f.file_type).unwrap(),
        serde_json::to_string(&format!("/{}", f.name)).unwrap(),
        f.size
    )
}

/// 文件上传/下载共用的 HTTP 客户端：进程内只建一次，复用连接池。
///
/// 不跟随重定向（PUT 遇到 301/302 会被改成不带请求体的 GET，还会把签名头带到新主机；
/// 下载的重定向由 [`get_following`] 手动处理）。没有全局总超时，调用方用
/// `RequestBuilder::timeout` 按请求设置。
pub(crate) fn transfer_http() -> DtResult<&'static reqwest::Client> {
    static CLIENT: std::sync::LazyLock<Result<reqwest::Client, String>> =
        std::sync::LazyLock::new(|| {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(30))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|e| e.to_string())
        });
    CLIENT
        .as_ref()
        .map_err(|e| DtError::network(format!("HTTP 客户端不可用: {e}")))
}

/// 把文件 PUT 到预签名地址（原始字节、显式 Content-Length、无 Content-Type，只认 200）。
pub async fn put_file(info: &UploadInfo, f: &LocalFile, timeout: Duration) -> DtResult<()> {
    let file = tokio::fs::File::open(&f.path)
        .await
        .map_err(|e| io_err("打开文件失败", e))?;
    let body = reqwest::Body::wrap_stream(tokio_util::io::ReaderStream::new(file));
    let mut req = transfer_http()?
        .put(&info.resource_url)
        .timeout(timeout)
        .header("Content-Length", f.size.to_string());
    for (k, v) in &info.headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let resp = req.body(body).send().await?;
    let status = resp.status().as_u16();
    if status != 200 {
        let t: String = resp
            .text()
            .await
            .unwrap_or_default()
            .chars()
            .take(300)
            .collect();
        return Err(DtError::api(format!("文件上传失败: HTTP {status} {t}")).with_status(status));
    }
    Ok(())
}

/// init → PUT → commit，返回 commit 结果。
pub async fn upload_conversation_file(
    caller: &dyn ToolCaller,
    target: &UploadTarget,
    f: &LocalFile,
    uuid: Option<&str>,
    put_timeout: Duration,
) -> DtResult<Value> {
    let mut init = Map::new();
    target.apply(&mut init);
    init.insert("fileName".into(), json!(f.name));
    init.insert("fileSize".into(), json!(f.size));
    init.insert("md5".into(), json!(f.md5));
    if let Some(u) = uuid.filter(|u| !u.trim().is_empty()) {
        init.insert("uuid".into(), json!(u.trim()));
    }
    let data = caller
        .call("im", "init_conversation_file_upload", Value::Object(init))
        .await?;
    let info = parse_upload_info(&data)?;
    put_file(&info, f, put_timeout).await?;
    let mut commit = Map::new();
    target.apply(&mut commit);
    commit.insert("uploadKey".into(), json!(info.upload_key));
    commit.insert("fileName".into(), json!(f.name));
    commit.insert("fileSize".into(), json!(f.size));
    commit.insert("md5".into(), json!(f.md5));
    if let Some(u) = uuid.filter(|u| !u.trim().is_empty()) {
        commit.insert("uuid".into(), json!(u.trim()));
    }
    caller
        .call(
            "im",
            "commit_conversation_file_upload",
            Value::Object(commit),
        )
        .await
}

/* ------------------------------------------------------------------ */
/* 图片：校验 / 压缩 / 上传                                             */
/* ------------------------------------------------------------------ */

/// 准备好的图片（base64 + 类型）。
#[derive(Debug, Clone)]
pub struct PreparedImage {
    pub image_type: String,
    pub base64: String,
    pub compressed: bool,
}

fn image_type_of(p: &Path) -> DtResult<String> {
    let ext = p
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" => Ok(ext),
        _ => Err(DtError::validation(format!(
            "不支持的图片格式 {}（支持 jpg/jpeg/png/gif/webp/bmp）",
            p.display()
        ))),
    }
}

fn magic_ok(t: &str, b: &[u8]) -> bool {
    match t {
        "jpg" | "jpeg" => b.starts_with(&[0xFF, 0xD8, 0xFF]),
        "png" => b.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]),
        "gif" => b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a"),
        "webp" => b.len() >= 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP",
        "bmp" => b.starts_with(b"BM"),
        _ => false,
    }
}

fn format_of(t: &str) -> image::ImageFormat {
    match t {
        "png" => image::ImageFormat::Png,
        "gif" => image::ImageFormat::Gif,
        "webp" => image::ImageFormat::WebP,
        "bmp" => image::ImageFormat::Bmp,
        _ => image::ImageFormat::Jpeg,
    }
}

fn gif_frames(b: &[u8]) -> DtResult<Vec<image::Frame>> {
    use image::AnimationDecoder;
    let d = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(b))
        .map_err(|e| io_err("GIF 解码失败", e))?;
    d.into_frames()
        .collect_frames()
        .map_err(|e| io_err("GIF 解码失败", e))
}

/// 校验魔数与像素预算。
pub fn validate_image(t: &str, b: &[u8]) -> DtResult<()> {
    if !magic_ok(t, b) {
        return Err(DtError::validation(format!("图片内容与扩展名 {t} 不一致")));
    }
    let (w, h) = image::ImageReader::with_format(std::io::Cursor::new(b), format_of(t))
        .into_dimensions()
        .map_err(|e| io_err("无法读取图片尺寸", e))?;
    if w == 0
        || h == 0
        || w > MAX_DIMENSION
        || h > MAX_DIMENSION
        || u64::from(w) * u64::from(h) > MAX_PIXELS
    {
        return Err(DtError::validation(format!(
            "图片尺寸 {w}x{h} 超出限制（单边 ≤ {MAX_DIMENSION}，总像素 ≤ 3200 万）"
        )));
    }
    if t == "gif" {
        let total: u64 = gif_frames(b)?
            .iter()
            .map(|f| u64::from(f.buffer().width()) * u64::from(f.buffer().height()))
            .sum();
        if total > GIF_MAX_FRAME_PIXELS {
            return Err(DtError::validation("GIF 帧像素总量超出限制"));
        }
    }
    Ok(())
}

const QUALITIES: &[u8] = &[88, 84, 80, 76, 72, 68];
const SCALES: &[u32] = &[100, 92, 84, 76, 68, 60, 52, 44, 36, 30, 25];

fn scaled(w: u32, h: u32, pct: u32) -> (u32, u32) {
    let s = |x: u32| {
        ((u64::from(x) * u64::from(pct) / 100) as u32)
            .max(MIN_COMPRESS_SIDE)
            .min(x.max(1))
    };
    (s(w), s(h))
}

/// 静态图压缩为 JPEG（≤ 2 MiB）。
pub fn compress_still(b: &[u8], t: &str) -> DtResult<Vec<u8>> {
    let img = image::load_from_memory_with_format(b, format_of(t))
        .map_err(|e| io_err("图片解码失败", e))?;
    let rgb = image::DynamicImage::ImageRgb8(img.to_rgb8());
    for &pct in SCALES {
        let (w, h) = scaled(rgb.width(), rgb.height(), pct);
        let im = if pct == 100 {
            rgb.clone()
        } else {
            rgb.resize_exact(w, h, image::imageops::FilterType::Triangle)
        };
        for &q in QUALITIES {
            let mut out = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, q)
                .encode_image(&im)
                .map_err(|e| io_err("JPEG 编码失败", e))?;
            if out.len() as u64 <= IMAGE_MAX_BYTES {
                return Ok(out);
            }
        }
    }
    Err(DtError::validation("图片压缩后仍超过 2 MiB"))
}

/// GIF 抽帧 + 缩放压缩（≤ 2 MiB）。
pub fn compress_gif(b: &[u8]) -> DtResult<Vec<u8>> {
    let frames = gif_frames(b)?;
    if frames.is_empty() {
        return Err(DtError::validation("GIF 没有帧"));
    }
    for step in 1..=4usize {
        for &pct in SCALES {
            let mut out = Vec::new();
            {
                let mut enc = image::codecs::gif::GifEncoder::new(&mut out);
                let _ = enc.set_repeat(image::codecs::gif::Repeat::Infinite);
                for chunk in frames.chunks(step) {
                    let f = &chunk[0];
                    let delay_ms: u32 = chunk
                        .iter()
                        .map(|x| {
                            let (n, d) = x.delay().numer_denom_ms();
                            n / d.max(1)
                        })
                        .sum();
                    let buf = f.buffer();
                    let (w, h) = scaled(buf.width(), buf.height(), pct);
                    let img = if pct == 100 {
                        buf.clone()
                    } else {
                        image::imageops::resize(buf, w, h, image::imageops::FilterType::Triangle)
                    };
                    let nf = image::Frame::from_parts(
                        img,
                        0,
                        0,
                        image::Delay::from_numer_denom_ms(delay_ms, 1),
                    );
                    enc.encode_frame(nf)
                        .map_err(|e| io_err("GIF 编码失败", e))?;
                }
            }
            if out.len() as u64 <= IMAGE_MAX_BYTES {
                return Ok(out);
            }
        }
    }
    Err(DtError::validation("GIF 压缩后仍超过 2 MiB"))
}

/// 读取并准备一张本地图片（>2MiB 自动压缩，>10MiB 拒绝）。
pub fn prepare_image(abs: &Path) -> DtResult<PreparedImage> {
    let mut t = image_type_of(abs)?;
    let md = std::fs::metadata(abs)
        .map_err(|e| io_err(&format!("无法读取图片 {}", abs.display()), e))?;
    if !md.is_file() {
        return Err(DtError::validation(format!("{} 不是文件", abs.display())));
    }
    if md.len() > IMAGE_AUTO_COMPRESS_BYTES {
        return Err(DtError::validation(format!(
            "图片 {} 超过 10 MiB",
            abs.display()
        )));
    }
    let mut b = std::fs::read(abs).map_err(|e| io_err("读取图片失败", e))?;
    let mut compressed = false;
    if md.len() > IMAGE_MAX_BYTES {
        if !magic_ok(&t, &b) {
            return Err(DtError::validation(format!("图片内容与扩展名 {t} 不一致")));
        }
        b = if t == "gif" {
            compress_gif(&b)?
        } else {
            let out = compress_still(&b, &t)?;
            t = "jpg".into();
            out
        };
        compressed = true;
    }
    validate_image(&t, &b)?;
    Ok(PreparedImage {
        image_type: t,
        base64: STANDARD.encode(&b),
        compressed,
    })
}

/// [`prepare_image`] 的异步版本：读文件和解码/压缩（最坏几十次 JPEG 编码）放到阻塞线程池，
/// 不占 tokio 工作线程。
pub async fn prepare_image_async(abs: PathBuf) -> DtResult<PreparedImage> {
    tokio::task::spawn_blocking(move || prepare_image(&abs))
        .await
        .map_err(|e| DtError::api(format!("处理图片时出错: {e}")))?
}

/// `dingtalk-file/upload_media`（bizType CHAT_IMAGE），返回 mediaIdV2。
pub async fn upload_chat_image(caller: &dyn ToolCaller, img: &PreparedImage) -> DtResult<String> {
    let d = caller
        .call(
            "dingtalk-file",
            "upload_media",
            json!({ "content": img.base64, "imageType": img.image_type, "bizType": "CHAT_IMAGE" }),
        )
        .await
        .map_err(|e| DtError::api(format!("图片上传失败，消息未发送：{e}")))?;
    let d = match d.get("result") {
        Some(r) if r.is_object() => r.clone(),
        _ => d,
    };
    if d.get("success").and_then(Value::as_bool) == Some(false) {
        return Err(DtError::api(format!(
            "dingtalk-file/upload_media 上传失败: {} (errorCode={})",
            chatmsg::first_string(&d, &["errorMsg", "message"]),
            chatmsg::first_string(&d, &["errorCode"])
        )));
    }
    let id = chatmsg::first_string(&d, &["mediaIdV2"]);
    if id.is_empty() {
        return Err(DtError::api("图片上传未返回 mediaIdV2"));
    }
    Ok(id)
}

/* ------------------------------------------------------------------ */
/* Markdown 本地图片                                                    */
/* ------------------------------------------------------------------ */

#[derive(Debug, Clone, PartialEq)]
enum ImgDest {
    Remote,
    Media(String),
    Local(String),
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(h) =
                u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16)
            {
                out.push(h);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn classify_dest(d: &str) -> DtResult<ImgDest> {
    let d = d.trim();
    if (d.starts_with('@') || d.starts_with('$')) && !d.contains('/') && !d.contains('\\') {
        return Ok(ImgDest::Media(d.to_string()));
    }
    if let Some(rest) = d.strip_prefix("mediaid:") {
        if rest.trim().is_empty() {
            return Err(DtError::validation("图片 mediaid 不能为空"));
        }
        return Ok(ImgDest::Media(rest.trim().to_string()));
    }
    let b = d.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'/' || b[2] == b'\\')
    {
        return Ok(ImgDest::Local(percent_decode(d)));
    }
    if let Some(idx) = d.find("://") {
        let scheme = d[..idx].to_lowercase();
        return match scheme.as_str() {
            "http" | "https" => Ok(ImgDest::Remote),
            "file" => {
                let u = url::Url::parse(d).map_err(|_| DtError::validation("图片地址格式无效"))?;
                if !matches!(u.host_str(), None | Some("") | Some("localhost")) {
                    return Err(DtError::validation("file 图片地址只允许本机"));
                }
                let mut p = percent_decode(u.path());
                if p.len() >= 3 && p.starts_with('/') && p.as_bytes()[2] == b':' {
                    p = p[1..].to_string();
                }
                if p.is_empty() {
                    return Err(DtError::validation("file 图片路径无效"));
                }
                Ok(ImgDest::Local(p))
            }
            other => Err(DtError::validation(format!(
                "不支持的图片地址协议: {other}"
            ))),
        };
    }
    if d.is_empty() {
        return Err(DtError::validation("本地图片路径不能为空"));
    }
    Ok(ImgDest::Local(percent_decode(d)))
}

/// 在 `![alt](dest "title")` 源码里定位 dest 的字节区间（相对 src 起点）。
fn dest_span(src: &str) -> Option<(usize, usize)> {
    let b = src.as_bytes();
    let mut i = src.find('!')? + 1;
    if b.get(i) != Some(&b'[') {
        return None;
    }
    let mut depth = 0i32;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 1,
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            _ => {}
        }
        i += 1;
    }
    i += 1;
    if b.get(i) != Some(&b'(') {
        return None;
    }
    i += 1;
    while i < b.len() && (b[i] == b' ' || b[i] == b'\n' || b[i] == b'\t' || b[i] == b'\r') {
        i += 1;
    }
    if b.get(i) == Some(&b'<') {
        let start = i + 1;
        let end = start + src[start..].find('>')?;
        return Some((start, end));
    }
    let start = i;
    let mut paren = 0i32;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 1,
            b'(' => paren += 1,
            b')' => {
                if paren == 0 {
                    break;
                }
                paren -= 1;
            }
            b' ' | b'\n' | b'\t' | b'\r' if paren == 0 => break,
            _ => {}
        }
        i += 1;
    }
    Some((start, i.min(b.len())))
}

struct ImgRef {
    /// 正文里的绝对字节区间
    span: (usize, usize),
    dest: ImgDest,
    abs: Option<PathBuf>,
}

fn collect_image_refs(cwd: &Path, body: &str) -> DtResult<Vec<ImgRef>> {
    use pulldown_cmark::{Event, LinkType, Parser, Tag};
    let mut out = Vec::new();
    for (ev, range) in Parser::new(body).into_offset_iter() {
        let Event::Start(Tag::Image {
            link_type,
            dest_url,
            ..
        }) = ev
        else {
            continue;
        };
        let dest = classify_dest(&dest_url)?;
        if dest == ImgDest::Remote {
            continue;
        }
        let inline = matches!(link_type, LinkType::Inline);
        if !inline {
            return Err(DtError::validation(
                "引用式本地图片暂不支持，请使用 ![说明](路径) 行内写法",
            ));
        }
        let src = &body[range.clone()];
        let Some((s, e)) = dest_span(src) else {
            continue;
        };
        let abs = match &dest {
            ImgDest::Local(p) => Some(safe_input_path(cwd, p).map_err(|_| {
                if is_abs_like(p) {
                    DtError::validation("本地图片路径校验失败：需要工作目录内的相对路径")
                } else {
                    DtError::validation(
                        "本地图片路径校验失败。请检查路径格式及符号链接，并确认文件位于工作目录内",
                    )
                }
            })?),
            _ => None,
        };
        out.push(ImgRef {
            span: (range.start + s, range.start + e),
            dest,
            abs,
        });
    }
    Ok(out)
}

/// Markdown 本地图片处理结果。
#[derive(Debug, Clone, Default)]
pub struct MarkdownImages {
    pub body: String,
    pub local_count: usize,
    pub unique_count: usize,
    pub compressed_count: usize,
}

/// 把正文里的本地图片上传后替换成 mediaId。`dry_run` 时只统计不上传。
pub async fn resolve_markdown_images(
    caller: &dyn ToolCaller,
    cwd: &Path,
    body: &str,
    dry_run: bool,
) -> DtResult<MarkdownImages> {
    let mut r = MarkdownImages {
        body: body.to_string(),
        ..Default::default()
    };
    if !body.contains("![") {
        return Ok(r);
    }
    let refs = collect_image_refs(cwd, body)?;
    r.local_count = refs.iter().filter(|x| x.abs.is_some()).count();
    if r.local_count > MAX_LOCAL_IMAGES {
        return Err(DtError::validation(format!(
            "单条消息最多支持 {MAX_LOCAL_IMAGES} 张本地图片"
        )));
    }
    let paths: Vec<PathBuf> = {
        let mut v: Vec<PathBuf> = Vec::new();
        for p in refs.iter().filter_map(|x| x.abs.clone()) {
            if !v.contains(&p) {
                v.push(p);
            }
        }
        v
    };
    r.unique_count = paths.len();
    if dry_run {
        return Ok(r);
    }
    // 读取 + 按内容去重。最多 MAX_LOCAL_IMAGES 张，在阻塞线程池里并行处理；结果按原顺序收集
    let prepared =
        futures_util::future::join_all(paths.iter().cloned().map(prepare_image_async)).await;
    let mut by_path: HashMap<PathBuf, String> = HashMap::new();
    let mut by_hash: HashMap<String, (PreparedImage, Option<String>)> = HashMap::new();
    for (p, img) in paths.iter().zip(prepared) {
        let img = img?;
        if img.compressed {
            r.compressed_count += 1;
        }
        let h = hex::encode(Sha256::digest(img.base64.as_bytes()));
        by_path.insert(p.clone(), h.clone());
        by_hash.entry(h).or_insert((img, None));
    }
    r.unique_count = by_hash.len();
    let keys: Vec<String> = by_hash.keys().cloned().collect();
    for chunk in keys.chunks(3) {
        let futs = chunk.iter().map(|k| {
            let img = by_hash[k].0.clone();
            async move { (k.clone(), upload_chat_image(caller, &img).await) }
        });
        for (k, res) in futures_util::future::join_all(futs).await {
            let id = res?;
            by_hash.get_mut(&k).unwrap().1 = Some(id);
        }
    }
    let mut out = String::with_capacity(body.len());
    let mut last = 0;
    for x in &refs {
        let rep = match (&x.dest, &x.abs) {
            (_, Some(p)) => by_hash[&by_path[p]].1.clone().unwrap_or_default(),
            (ImgDest::Media(m), None) => m.clone(),
            _ => continue,
        };
        out.push_str(&body[last..x.span.0]);
        out.push_str(&rep);
        last = x.span.1;
    }
    out.push_str(&body[last..]);
    r.body = out;
    Ok(r)
}

/// 有本地图片时的默认标题：`![` 之前的文字首行，为空则“图文消息”。
pub fn markdown_image_title(original: &str) -> String {
    let prefix = original.split("![").next().unwrap_or_default().trim();
    if prefix.is_empty() {
        "图文消息".into()
    } else {
        super::chat::default_title(prefix)
    }
}

/* ------------------------------------------------------------------ */
/* 资源下载                                                            */
/* ------------------------------------------------------------------ */

/// 下载地址。
#[derive(Debug, Clone)]
pub struct DownloadInfo {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub preferred_name: String,
}

fn is_oss_host(h: &str) -> bool {
    let h = h.to_lowercase();
    let h = h.trim_end_matches('.');
    h.ends_with(".aliyuncs.com")
        && h.split('.')
            .any(|l| (l == "oss" || l.starts_with("oss-")) && !l.contains("internal"))
}

pub fn parse_download_info(data: &Value) -> DtResult<DownloadInfo> {
    let mut d = data;
    while let Some(r) = d.get("result").filter(|r| r.is_object()) {
        d = r;
    }
    let url = match d.get("resourceUrl") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .find(|s| !s.is_empty())
            .unwrap_or_default()
            .to_string(),
        _ => chatmsg::first_string(d, &["downloadUrl"]),
    };
    let mut u = url::Url::parse(&url).map_err(|_| DtError::api("下载地址无效"))?;
    if u.host_str().is_none_or(str::is_empty) {
        return Err(DtError::api("下载地址无效"));
    }
    if u.scheme() == "http" && is_oss_host(u.host_str().unwrap()) {
        let _ = u.set_scheme("https");
    }
    if u.scheme() != "https" || !u.username().is_empty() || u.password().is_some() {
        return Err(DtError::api("下载地址必须是不含凭据的 https"));
    }
    let headers = d
        .get("headers")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter(|(k, _)| !k.trim().is_empty())
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default();
    Ok(DownloadInfo {
        url: u.to_string(),
        headers,
        preferred_name: chatmsg::first_string(d, &["fileName"]),
    })
}

/// 取临时下载地址：fileId → `drive/download_file`；mediaId → `im/get_resource_download_url`。
pub async fn resource_download_info(
    caller: &dyn ToolCaller,
    resource_type: &str,
    resource_id: &str,
    message_id: &str,
    conversation_id: &str,
) -> DtResult<DownloadInfo> {
    let data = if resource_type == "fileId" {
        caller
            .call("drive", "download_file", json!({ "fileId": resource_id }))
            .await?
    } else {
        caller
            .call(
                "im",
                "get_resource_download_url",
                json!({ "resourceType": "mediaId", "resourceId": resource_id, "openMessageId": message_id, "openConversationId": conversation_id }),
            )
            .await?
    };
    parse_download_info(&data)
}

/// 文件名清洗（Windows 安全；不合法返回空串）。
pub fn safe_filename(name: &str) -> String {
    let n = name.replace('\\', "/");
    if n.trim() != n {
        return String::new();
    }
    let base = n.rsplit('/').next().unwrap_or_default();
    if base.is_empty() || base == "." || base == ".." || base.ends_with('.') || base.ends_with(' ')
    {
        return String::new();
    }
    if base
        .chars()
        .any(|c| c < ' ' || c == '\u{7f}' || "<>:\"/\\|?*".contains(c))
    {
        return String::new();
    }
    let stem = base
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches([' ', '.'])
        .to_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str())
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0');
    if reserved {
        return String::new();
    }
    base.to_string()
}

pub fn download_filename(url: &str, preferred: &str) -> String {
    let s = safe_filename(preferred);
    if !s.is_empty() {
        return s;
    }
    let from_url = url::Url::parse(url)
        .ok()
        .and_then(|u| {
            u.path_segments()
                .and_then(|mut s| s.next_back().map(percent_decode))
        })
        .map(|n| safe_filename(&n))
        .unwrap_or_default();
    if from_url.is_empty() {
        "download".into()
    } else {
        from_url
    }
}

/// `--output` 必须是工作目录内的相对路径。
pub fn validate_output(output: &str) -> DtResult<()> {
    let o = output.trim();
    if o.is_empty() {
        return Err(DtError::validation("输出路径不能为空"));
    }
    if is_abs_like(o) {
        return Err(DtError::validation("输出路径必须是工作目录内的相对路径"));
    }
    let mut depth: i32 = 0;
    for part in o.replace('\\', "/").split('/') {
        match part {
            ".." => depth -= 1,
            "." | "" => {}
            _ => depth += 1,
        }
        if depth < 0 {
            return Err(DtError::validation("输出路径不能离开工作目录"));
        }
    }
    Ok(())
}

/// 解析最终输出文件路径（建父目录、拒绝符号链接与越界、默认不覆盖）。
pub fn resolve_output_path(
    cwd: &Path,
    output: &str,
    url: &str,
    overwrite: bool,
    preferred: &str,
) -> DtResult<PathBuf> {
    validate_output(output)?;
    let base = std::fs::canonicalize(cwd).map_err(|e| io_err("无法解析工作目录", e))?;
    let mut out = output.trim().to_string();
    let ends_sep = out.ends_with('/') || out.ends_with('\\');
    if Path::new(&out).extension().is_none() && out != "." && !ends_sep {
        let name = if preferred.is_empty() {
            url::Url::parse(url)
                .ok()
                .and_then(|u| {
                    u.path_segments()
                        .and_then(|mut s| s.next_back().map(str::to_string))
                })
                .unwrap_or_default()
        } else {
            preferred.to_string()
        };
        if let Some(ext) = Path::new(&name).extension() {
            if !base.join(&out).is_dir() {
                out = format!("{out}.{}", ext.to_string_lossy());
            }
        }
    }
    let joined = base.join(&out);
    let dir_intent =
        ends_sep || normalize(Path::new(&out)).as_os_str().is_empty() || joined.is_dir();
    let target = if dir_intent {
        joined.join(download_filename(url, preferred))
    } else {
        joined
    };
    let target = normalize(&target);
    let parent = target
        .parent()
        .ok_or_else(|| DtError::validation("输出路径无效"))?
        .to_path_buf();
    let rel = parent
        .strip_prefix(&base)
        .map_err(|_| DtError::validation("输出路径不能离开工作目录"))?
        .to_path_buf();
    let mut cur = base.clone();
    for c in rel.components() {
        cur.push(c);
        match std::fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(DtError::validation("输出路径的父目录不能是符号链接"))
            }
            Ok(m) if !m.is_dir() => return Err(DtError::validation("输出路径的父路径不是目录")),
            Ok(_) => {}
            Err(_) => {
                if let Err(e) = std::fs::create_dir(&cur) {
                    if !cur.is_dir() {
                        return Err(io_err("创建目录失败", e));
                    }
                }
            }
        }
    }
    let real_parent = std::fs::canonicalize(&parent).map_err(|e| io_err("无法解析输出目录", e))?;
    if !real_parent.starts_with(&base) {
        return Err(DtError::validation("输出路径不能离开工作目录"));
    }
    let file = real_parent.join(
        target
            .file_name()
            .ok_or_else(|| DtError::validation("输出路径无效"))?,
    );
    match std::fs::symlink_metadata(&file) {
        Ok(m) if m.file_type().is_symlink() => Err(DtError::validation("目标文件是符号链接")),
        Ok(m) if m.is_dir() => Err(DtError::validation("目标路径是目录")),
        Ok(_) if !overwrite => Err(DtError::validation(
            "目标文件已存在；如确认覆盖请设置 overwrite",
        )),
        _ => Ok(file),
    }
}

fn origin(u: &url::Url) -> String {
    format!(
        "{}://{}:{}",
        u.scheme(),
        u.host_str().unwrap_or_default(),
        u.port_or_known_default().unwrap_or(443)
    )
}

/// GET，手动跟随最多 5 次 https 重定向；离开原始源时丢弃服务端给的 header。
async fn get_following(
    info: &DownloadInfo,
    extra: &[(&str, String)],
) -> DtResult<reqwest::Response> {
    let http = transfer_http()?;
    let first = url::Url::parse(&info.url).map_err(|_| DtError::api("下载地址无效"))?;
    let mut cur = first.clone();
    for _ in 0..=5 {
        let mut req = http.get(cur.as_str()).timeout(DOWNLOAD_TIMEOUT);
        if origin(&cur) == origin(&first) {
            for (k, v) in &info.headers {
                req = req.header(k.as_str(), v.as_str());
            }
        }
        for (k, v) in extra {
            req = req.header(*k, v.as_str());
        }
        let resp = req.send().await?;
        if !resp.status().is_redirection() {
            return Ok(resp);
        }
        let loc = resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| DtError::api("重定向缺少 Location"))?;
        let next = cur.join(loc).map_err(|_| DtError::api("重定向地址无效"))?;
        if next.scheme() != "https" || !next.username().is_empty() || next.password().is_some() {
            return Err(DtError::api("下载重定向必须是不含凭据的 https"));
        }
        cur = next;
    }
    Err(DtError::api("下载重定向次数过多"))
}

fn temp_in(dir: &Path, base: &str, tag: &str) -> PathBuf {
    dir.join(format!(".{base}.{tag}-{}", uuid::Uuid::new_v4().simple()))
}

fn publish(temp: &Path, dest: &Path, overwrite: bool) -> DtResult<()> {
    let r = if overwrite {
        std::fs::rename(temp, dest).map_err(|e| io_err("保存文件失败", e))
    } else {
        match std::fs::hard_link(temp, dest) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(DtError::validation(
                "目标文件已存在；如确认覆盖请设置 overwrite",
            )),
            Err(_) if !dest.exists() => {
                std::fs::rename(temp, dest).map_err(|e| io_err("保存文件失败", e))
            }
            Err(e) => Err(io_err("保存文件失败", e)),
        }
    };
    let _ = std::fs::remove_file(temp);
    r
}

/// 整文件下载到临时文件再原子发布，返回字节数。
pub async fn download_atomically(
    info: &DownloadInfo,
    dest: &Path,
    overwrite: bool,
) -> DtResult<u64> {
    let resp = get_following(info, &[]).await?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(DtError::api(format!("下载消息资源失败: HTTP {status}")).with_status(status));
    }
    let expected = resp.content_length();
    let dir = dest.parent().unwrap_or_else(|| Path::new("."));
    let base = dest
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let temp = TempFile(temp_in(dir, &base, "part"));
    let n = write_body(resp, &temp.0).await?;
    if let Some(exp) = expected {
        if exp != n {
            return Err(DtError::api(format!("下载不完整：{n}/{exp} 字节")));
        }
    }
    publish(&temp.0, dest, overwrite)?;
    Ok(n)
}

/// 下载用的临时文件：离开作用域时删除。出错返回、`?` 提前返回、调用方取消 future
/// 都会走到这里，不会在用户目录里留下 `.xxx.part-*` / `.xxx.range-*`。
/// 发布成功后 `publish` 已移走或删除了它，这里再删一次是无害的空操作。
struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

async fn create_temp(path: &Path) -> DtResult<tokio::fs::File> {
    tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .await
        .map_err(|e| io_err("创建临时文件失败", e))
}

async fn finish_temp(mut f: tokio::fs::File) -> DtResult<()> {
    use tokio::io::AsyncWriteExt;
    f.flush().await.map_err(|e| io_err("写入失败", e))?;
    f.sync_all().await.map_err(|e| io_err("写入失败", e))
}

async fn write_body(mut resp: reqwest::Response, path: &Path) -> DtResult<u64> {
    use tokio::io::AsyncWriteExt;
    let mut f = create_temp(path).await?;
    let mut n = 0u64;
    while let Some(chunk) = resp.chunk().await? {
        f.write_all(&chunk)
            .await
            .map_err(|e| io_err("写入失败", e))?;
        n += chunk.len() as u64;
    }
    finish_temp(f).await?;
    Ok(n)
}

/// 分段下载选项。
#[derive(Debug, Clone, Copy)]
pub struct RangeOptions {
    /// 4096..=32MiB
    pub part_size: u64,
    /// 0..=3
    pub retries: u32,
    /// 毫秒 0..=10000
    pub retry_delay_ms: u64,
}

fn parse_content_range(v: &str) -> Option<(u64, u64, u64)> {
    let r = v.trim().strip_prefix("bytes ")?;
    let (range, total) = r.split_once('/')?;
    let (s, e) = range.split_once('-')?;
    Some((s.parse().ok()?, e.parse().ok()?, total.parse().ok()?))
}

/// 分段下载（Range + If-Range 校验 ETag），服务端不支持时退回整文件。
/// `refresh` 用于失败重试前重新获取临时地址。
pub async fn download_ranged<F, Fut>(
    mut info: DownloadInfo,
    dest: &Path,
    overwrite: bool,
    o: RangeOptions,
    refresh: F,
) -> DtResult<u64>
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = DtResult<DownloadInfo>>,
{
    let dir = dest
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let base = dest
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let temp = TempFile(temp_in(&dir, &base, "range"));
    let mut f = create_temp(&temp.0).await?;
    let mut offset = 0u64;
    let mut total: Option<u64> = None;
    let mut etag: Option<String> = None;
    loop {
        if total == Some(offset) {
            break;
        }
        let end = offset + o.part_size - 1;
        let mut attempt = 0;
        let resp = loop {
            let mut extra = vec![
                ("Range", format!("bytes={offset}-{end}")),
                ("Accept-Encoding", "identity".to_string()),
            ];
            if let Some(t) = &etag {
                extra.push(("If-Range", t.clone()));
            }
            let r = get_following(&info, &extra).await;
            let retry = match &r {
                Err(_) => true,
                Ok(resp) => {
                    matches!(resp.status().as_u16(), 403 | 429) || resp.status().as_u16() >= 500
                }
            };
            if retry && attempt < o.retries {
                attempt += 1;
                tokio::time::sleep(Duration::from_millis(o.retry_delay_ms)).await;
                info = refresh().await?;
                continue;
            }
            break r;
        };
        let resp = resp?;
        let status = resp.status().as_u16();
        if offset == 0 && (status == 200 || status == 416) {
            // 先删掉分段临时文件，再退回整文件下载
            drop(f);
            drop(temp);
            return download_atomically(&info, dest, overwrite).await;
        }
        if status != 206 {
            return Err(DtError::api(format!("分段下载失败: HTTP {status}")).with_status(status));
        }
        let cr = resp
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range);
        let tag = resp
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let Some((s, e, size)) = cr else {
            return Err(DtError::api("分段响应缺少有效的 Content-Range"));
        };
        if offset == 0 && tag.as_deref().is_none_or(|t| t.starts_with("W/")) {
            drop(f);
            drop(temp);
            return download_atomically(&info, dest, overwrite).await;
        }
        let unstable = s != offset
            || e - s + 1 > o.part_size
            || size <= e
            || total.is_some_and(|t| t != size)
            || (etag.is_some() && etag != tag);
        if unstable {
            return Err(DtError::api("资源版本、总长或字节范围变化，停止以防混拼"));
        }
        if size > o.part_size * 10000 {
            return Err(DtError::validation("分段数量超过 10000，请增大 part_size"));
        }
        total = Some(size);
        etag = tag;
        let expect = e - s + 1;
        let cl = resp.content_length();
        let bytes = resp.bytes().await?;
        if bytes.len() as u64 != expect || cl.is_some_and(|c| c != expect) {
            return Err(DtError::api("分段长度与 Content-Range 不一致"));
        }
        {
            use tokio::io::AsyncWriteExt;
            f.write_all(&bytes)
                .await
                .map_err(|e| io_err("写入失败", e))?;
        }
        offset += expect;
    }
    finish_temp(f).await?;
    publish(&temp.0, dest, overwrite)?;
    Ok(offset)
}
/// 相对工作目录、正斜杠的路径。
pub fn rel_path(cwd: &Path, p: &Path) -> String {
    let base = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    p.strip_prefix(&base)
        .unwrap_or(p)
        .to_string_lossy()
        .replace('\\', "/")
}

/// 批量下载消息里的资源（dws `DownloadMessageResourcesWithCause`），返回账本。
pub async fn download_message_resources(
    caller: &dyn ToolCaller,
    cwd: &Path,
    messages: &[Value],
    fallback_conversation: &str,
    output_dir: &str,
    overwrite: bool,
    dry_run: bool,
) -> Value {
    let mut entries: Vec<Value> = Vec::new();
    for m in messages {
        entries.extend(chatmsg::resources_deep(m));
    }
    let discovered = entries.len();
    let mut seen = HashSet::new();
    let entries: Vec<Value> = entries
        .into_iter()
        .filter(|e| {
            let id = e["resourceId"].as_str().unwrap_or_default();
            if id.is_empty() {
                return true;
            }
            let ty = e["type"].as_str().unwrap_or_default().to_lowercase();
            let a = &e["download"]["arguments"];
            let key = if ty == "mediaid" {
                format!(
                    "{ty}\0{id}\0{}\0{}",
                    a["message-id"].as_str().unwrap_or_default(),
                    a["open-conversation-id"].as_str().unwrap_or_default()
                )
            } else {
                format!("{ty}\0{id}")
            };
            seen.insert(key)
        })
        .collect();
    if dry_run {
        return json!({ "dryRun": true, "discoveredCount": discovered, "requestedCount": entries.len(),
            "deduplicatedCount": discovered - entries.len(), "resources": entries });
    }
    let mut downloads = Vec::new();
    let mut failures = Vec::new();
    let mut used: HashSet<String> = HashSet::new();
    let out_dir = output_dir.trim_end_matches(['/', '\\']);
    // (type, resourceId, messageId, conversationId, 引用是否完整)
    let parsed: Vec<(String, String, String, String, bool)> = entries
        .iter()
        .map(|e| {
            let ty = e["type"].as_str().unwrap_or_default().to_string();
            let id = e["resourceId"].as_str().unwrap_or_default().to_string();
            let a = &e["download"]["arguments"];
            let mid = a["message-id"].as_str().unwrap_or_default().to_string();
            let mut cid = a["open-conversation-id"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            if cid.is_empty() {
                cid = fallback_conversation.to_string();
            }
            let ok = !(id.is_empty() || (ty == "mediaId" && (mid.is_empty() || cid.is_empty())));
            (ty, id, mid, cid, ok)
        })
        .collect();
    // 获取下载地址（MCP 往返）最多提前 4 个并发进行；下载本身仍按顺序，
    // 因为文件名去重依赖前面的下载结果。预取是惰性的，临时地址不会提前太久拿到。
    let mut infos = {
        use futures_util::StreamExt;
        futures_util::stream::iter(parsed.iter().map(|(ty, id, mid, cid, ok)| async move {
            if *ok {
                Some(resource_download_info(caller, ty, id, mid, cid).await)
            } else {
                None
            }
        }))
        .buffered(4)
    };
    for (e, (ty, id, mid, _cid, _)) in entries.iter().zip(&parsed) {
        let info = futures_util::StreamExt::next(&mut infos).await.flatten();
        let fail = |err: String| json!({ "resourceType": ty, "resourceId": id, "messageId": mid, "error": err });
        let Some(info) = info else {
            failures.push(fail(
                "资源引用缺少 resource-id，或 mediaId 缺少 message-id/open-conversation-id".into(),
            ));
            continue;
        };
        let r = async {
            let info = info?;
            let preferred = if info.preferred_name.is_empty() {
                e["name"].as_str().unwrap_or_default().to_string()
            } else {
                info.preferred_name.clone()
            };
            let mut name = download_filename(&info.url, &preferred);
            if used.contains(&name.to_lowercase()) {
                let p = Path::new(&name);
                let stem = p
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                let ext = p
                    .extension()
                    .map(|s| format!(".{}", s.to_string_lossy()))
                    .unwrap_or_default();
                let mut n = 2;
                loop {
                    let cand = format!("{stem} ({n}){ext}");
                    if !used.contains(&cand.to_lowercase()) {
                        name = cand;
                        break;
                    }
                    n += 1;
                }
            }
            let out = if out_dir.is_empty() {
                name.clone()
            } else {
                format!("{out_dir}/{name}")
            };
            let dest = resolve_output_path(cwd, &out, &info.url, overwrite, &preferred)?;
            let size = download_atomically(&info, &dest, overwrite).await?;
            Ok::<_, DtError>((dest, size))
        }
        .await;
        match r {
            Ok((dest, size)) => {
                used.insert(
                    dest.file_name()
                        .map(|n| n.to_string_lossy().to_lowercase())
                        .unwrap_or_default(),
                );
                downloads.push(
                    json!({ "resourceType": ty, "resourceId": id, "messageId": mid,
                    "localPath": rel_path(cwd, &dest), "sizeBytes": size }),
                );
            }
            Err(err) => failures.push(fail(err.to_string())),
        }
    }
    json!({
        "ok": failures.is_empty(),
        "partial": !downloads.is_empty() && !failures.is_empty(),
        "discoveredCount": discovered,
        "requestedCount": entries.len(),
        "deduplicatedCount": discovered - entries.len(),
        "downloadedCount": downloads.len(),
        "failedCount": failures.len(),
        "downloads": downloads,
        "failures": failures,
    })
}

/// 把下载账本挂到载荷上；有失败时标记不完整（dws `AttachMessageResourceDownloads`）。
pub fn attach_downloads(payload: &mut Map<String, Value>, ledger: Value) {
    let failed = ledger["failedCount"].as_u64().unwrap_or(0);
    if failed > 0 {
        payload.insert("complete".into(), json!(false));
        let mut list = payload
            .get("failures")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for f in ledger["failures"].as_array().cloned().unwrap_or_default() {
            let mut f = f.as_object().cloned().unwrap_or_default();
            if let Some(s) = f.remove("stage") {
                f.insert("resourceStage".into(), s);
            }
            f.insert("stage".into(), json!("resource-download"));
            list.push(Value::Object(f));
        }
        payload.insert("failedCount".into(), json!(list.len()));
        payload.insert("failures".into(), Value::Array(list));
    }
    payload.insert("resourceDownloads".into(), ledger);
}

#[cfg(test)]
mod tests {
    use super::*;
    /// 本机 HTTP 服务：第 i 个连接回 `responses[i]`（超出则回最后一个），然后关闭连接。
    async fn canned_server(responses: Vec<Vec<u8>>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            let mut i = 0;
            loop {
                let (mut s, _) = l.accept().await.unwrap();
                let resp = responses[i.min(responses.len() - 1)].clone();
                i += 1;
                let mut buf = Vec::new();
                let mut tmp = [0u8; 1024];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut tmp).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&tmp[..n]),
                    }
                }
                let _ = s.write_all(&resp).await;
                let _ = s.shutdown().await;
            }
        });
        format!("http://{addr}/f")
    }

    fn part(range: &str, body: &[u8]) -> Vec<u8> {
        let mut v = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {range}\r\nETag: \"v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        v.extend_from_slice(body);
        v
    }

    fn leftovers(d: &Path) -> Vec<String> {
        std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .filter(|n| n.starts_with('.'))
            .collect()
    }

    fn info(url: String) -> DownloadInfo {
        DownloadInfo {
            url,
            headers: vec![],
            preferred_name: String::new(),
        }
    }

    #[tokio::test]
    async fn ranged_download_assembles_parts() {
        let url = canned_server(vec![part("0-3/6", b"abcd"), part("4-5/6", b"ef")]).await;
        let d = tmpdir();
        let dest = d.join("out.bin");
        let o = RangeOptions {
            part_size: 4,
            retries: 0,
            retry_delay_ms: 0,
        };
        let u2 = url.clone();
        let n = download_ranged(info(url), &dest, false, o, || {
            let u = u2.clone();
            async move { Ok(info(u)) }
        })
        .await
        .unwrap();
        assert_eq!(n, 6);
        assert_eq!(std::fs::read(&dest).unwrap(), b"abcdef");
        assert!(leftovers(&d).is_empty(), "{:?}", leftovers(&d));
    }

    #[tokio::test]
    async fn ranged_download_error_removes_temp() {
        // 第二段声明 4 字节、只给 2 字节就断开：读响应体出错（旧实现在这里会遗留临时文件）
        let err = b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 4-7/8\r\nETag: \"v1\"\r\nContent-Length: 4\r\nConnection: close\r\n\r\nef"
            .to_vec();
        let url = canned_server(vec![part("0-3/8", b"abcd"), err]).await;
        let d = tmpdir();
        let dest = d.join("out.bin");
        let o = RangeOptions {
            part_size: 4,
            retries: 0,
            retry_delay_ms: 0,
        };
        let u2 = url.clone();
        let r = download_ranged(info(url), &dest, false, o, || {
            let u = u2.clone();
            async move { Ok(info(u)) }
        })
        .await;
        assert!(r.is_err());
        assert!(!dest.exists());
        assert!(
            leftovers(&d).is_empty(),
            "临时文件未清理: {:?}",
            leftovers(&d)
        );
    }

    fn tmpdir() -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("dingtalk-bot-files-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn safe_paths() {
        let d = tmpdir();
        std::fs::write(d.join("a.txt"), "hello").unwrap();
        assert!(safe_input_path(&d, "a.txt").is_ok());
        assert!(safe_input_path(&d, "sub/../a.txt").is_ok());
        assert!(safe_input_path(&d, "../x.txt").is_err());
        assert!(safe_input_path(&d, "C:\\x.txt").is_err());
        assert!(safe_input_path(&d, "/etc/passwd").is_err());
        let f = local_file_meta(&safe_input_path(&d, "a.txt").unwrap()).unwrap();
        assert_eq!(f.md5, "5d41402abc4b2a76b9719d911017c592");
        assert_eq!(f.file_type, "txt");
        assert_eq!(
            file_content(&f, 1, 2),
            "{\"dentryId\":1,\"spaceId\":2,\"fileName\":\"a.txt\",\"fileType\":\"txt\",\"filePath\":\"/a.txt\",\"fileSize\":5}"
        );
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn upload_parsing() {
        let i = parse_upload_info(&json!({ "result": { "resourceUrls": ["https://oss/x"], "key": "k", "headers": { "x-oss-a": 1 }, "ossHeaders": { "X-Oss-A": "2" } } })).unwrap();
        assert_eq!(i.resource_url, "https://oss/x");
        assert_eq!(i.headers, vec![("X-Oss-A".to_string(), "2".to_string())]);
        assert!(parse_upload_info(&json!({ "url": "u" })).is_err());
        assert_eq!(
            parse_dentry_space(&json!({ "result": { "dentryId": 1, "spaceId": "2" } })).unwrap(),
            (1, 2)
        );
        assert_eq!(
            parse_dentry_space(&json!({ "text": "{\"dentryId\":3,\"spaceId\":4}" })).unwrap(),
            (3, 4)
        );
        assert!(parse_dentry_space(&json!({})).is_err());
    }

    #[test]
    fn markdown_dest() {
        assert_eq!(dest_span("![a](./x.png)"), Some((5, 12)));
        assert_eq!(dest_span("![a](<./my pic.png> \"t\")"), Some((6, 18)));
        assert_eq!(classify_dest("https://a/b.png").unwrap(), ImgDest::Remote);
        assert_eq!(
            classify_dest("@lADP").unwrap(),
            ImgDest::Media("@lADP".into())
        );
        assert_eq!(
            classify_dest("mediaid:abc").unwrap(),
            ImgDest::Media("abc".into())
        );
        assert_eq!(
            classify_dest("my%20pic.png").unwrap(),
            ImgDest::Local("my pic.png".into())
        );
        assert!(classify_dest("ftp://x").is_err());
    }

    #[test]
    fn markdown_refs_skip_code_and_remote() {
        let d = tmpdir();
        std::fs::write(d.join("a.png"), [0u8]).unwrap();
        let body = "看图 ![x](a.png) `![y](b.png)` ![r](https://x/y.png)\n```\n![z](c.png)\n```";
        let refs = collect_image_refs(&d, body).unwrap();
        assert_eq!(refs.len(), 1);
        assert_eq!(&body[refs[0].span.0..refs[0].span.1], "a.png");
        assert!(collect_image_refs(&d, "![x](../out.png)").is_err());
        assert_eq!(markdown_image_title("看图 ![x](a.png)"), "看图");
        assert_eq!(markdown_image_title("![x](a.png)"), "图文消息");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn image_prepare_and_compress() {
        let d = tmpdir();
        let img = image::RgbImage::from_fn(1200, 900, |x, y| {
            image::Rgb([
                (x * 7 % 256) as u8,
                (y * 13 % 256) as u8,
                ((x ^ y) % 256) as u8,
            ])
        });
        let p = d.join("big.bmp");
        img.save(&p).unwrap();
        assert!(std::fs::metadata(&p).unwrap().len() > IMAGE_MAX_BYTES);
        let r = prepare_image(&p).unwrap();
        assert!(r.compressed);
        assert_eq!(r.image_type, "jpg");
        assert!(STANDARD.decode(&r.base64).unwrap().len() as u64 <= IMAGE_MAX_BYTES);
        let small = d.join("s.png");
        image::RgbImage::new(10, 10).save(&small).unwrap();
        let r = prepare_image(&small).unwrap();
        assert!(!r.compressed);
        assert_eq!(r.image_type, "png");
        std::fs::write(d.join("fake.png"), b"not a png").unwrap();
        assert!(prepare_image(&d.join("fake.png")).is_err());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn download_paths() {
        assert_eq!(safe_filename("a/b/c.txt"), "c.txt");
        assert_eq!(safe_filename("CON.txt"), "");
        assert_eq!(safe_filename("a?.txt"), "");
        assert_eq!(download_filename("https://x/y/%E6%96%87.pdf", ""), "文.pdf");
        assert_eq!(download_filename("https://x/", ""), "download");
        assert!(validate_output("../x").is_err());
        assert!(validate_output("a/../../x").is_err());
        assert!(validate_output("a/../x").is_ok());
        let d = tmpdir();
        let p = resolve_output_path(&d, "out/", "https://x/a.bin", false, "报告.pdf").unwrap();
        assert!(p.ends_with("out/报告.pdf") || p.ends_with("out\\报告.pdf"));
        std::fs::write(&p, "x").unwrap();
        assert!(resolve_output_path(&d, "out/", "https://x/a.bin", false, "报告.pdf").is_err());
        assert!(resolve_output_path(&d, "out/", "https://x/a.bin", true, "报告.pdf").is_ok());
        let p2 = resolve_output_path(&d, "report", "https://x/a.bin", false, "r.pdf").unwrap();
        assert!(p2.to_string_lossy().ends_with("report.pdf"));
        let _ = std::fs::remove_dir_all(d);
        let i = parse_download_info(&json!({ "result": { "result": { "resourceUrl": "http://bucket.oss-cn-hangzhou.aliyuncs.com/a" } } })).unwrap();
        assert!(i.url.starts_with("https://"));
        assert!(parse_download_info(&json!({ "downloadUrl": "http://evil.com/a" })).is_err());
        assert_eq!(parse_content_range("bytes 0-9/100"), Some((0, 9, 100)));
    }
}
