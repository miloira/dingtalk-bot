//! dws `whiteboard +insert-image`（`internal/shortcut/whiteboard/insert_image.go`）。
//!
//! 本地校验 PNG/JPEG（≤20MiB、≤1 亿像素、单边 ≤32768px、JPEG EXIF 方向必须为默认）与显示尺寸
//! （保持原图比例），只读预览目标页；dry_run 到此为止（不上传）。正式执行：复核文件摘要 →
//! `doc/get_doc_attachment_upload_info` + PUT 上传私有快照 → 写本地恢复回执 → 再读目标并跑真实 diff
//! （快照摘要 / 目标 / revision 未变、无 blocker）→ append 一个 managed image 节点 → 校验回执并读回。
//! 上传后的任何失败都会带上回执路径（资源已上传，勿盲目重复追加）。
use std::io::Cursor;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::core::{self, non_neg_int, Call, Kind, Obj, ParsedUpdate, UpdateTarget, SERVER};
use super::diff::{self, DEFAULT_DETAIL_LIMIT};
use crate::bot::{ApiResult, WriteMeta};
use crate::dingtalk::auth::atomic_write;
use crate::dingtalk::files::{
    local_file_meta, put_file, safe_input_path, UploadInfo, FILE_PUT_TIMEOUT,
};
use crate::dingtalk::{DtError, DtResult};
use crate::products::oa::common::{done, fail, rerr, verr};

const MAX_IMAGE_BYTES: u64 = 20 * 1024 * 1024;
const MAX_IMAGE_PIXELS: u64 = 100 * 1000 * 1000;
const MAX_IMAGE_SIDE: i64 = 32768;
const UPLOAD_TOOL: &str = "get_doc_attachment_upload_info";
/// 本地恢复回执目录（相对 cwd）。dws 放在用户配置目录 `dws/whiteboard-image-receipts`。
pub const IMAGE_RECEIPT_DIR: &str = ".dws/whiteboard-image-receipts";

/// `whiteboard +insert-image`
#[derive(Debug, Clone, Default)]
pub struct WhiteboardInsertImageOptions {
    /// 承载文档或独立白板节点 ID（必填）
    pub node: String,
    /// 文档内白板 part ID；与 page_id 二选一
    pub part_id: Option<String>,
    /// 独立白板目标页面 ID；与 part_id 二选一
    pub page_id: Option<String>,
    /// cwd 内的本地 PNG/JPEG 相对路径（必填；不支持 SVG）
    pub file: String,
    /// 画布横坐标（整数像素，默认 0）
    pub x: i64,
    /// 画布纵坐标（整数像素，默认 0）
    pub y: i64,
    /// 显示宽度；都不给时取 min(原图宽, 800)
    pub width: Option<i64>,
    /// 显示高度；只给一边时另一边按原图比例计算
    pub height: Option<i64>,
}

/// 本地图片检查结果（dws `imagePreflight` 的文件部分）。
#[derive(Debug, Clone)]
pub(crate) struct LocalImage {
    pub bytes: Vec<u8>,
    pub digest: String,
    pub size: u64,
    pub mime: &'static str,
    pub width: i64,
    pub height: i64,
}

/// dws `inspectLocalImage` / `inspectImageContents`。
pub(crate) fn inspect_image(path: &Path) -> DtResult<LocalImage> {
    let md = std::fs::metadata(path).map_err(|e| verr(format!("无法打开图片文件: {e}")))?;
    if !md.is_file() || md.len() == 0 || md.len() > MAX_IMAGE_BYTES {
        return Err(verr("图片必须是 1 字节至 20MiB 的常规文件"));
    }
    let data = std::fs::read(path).map_err(|e| verr(format!("无法打开图片文件: {e}")))?;
    if data.len() as u64 != md.len() {
        return Err(verr("读取图片失败或文件在读取时发生变化"));
    }
    let not_image =
        || verr("图片内容必须是 PNG 或 JPEG，不支持 SVG 等其他格式；修改扩展名不能转换图片格式");
    let format = image::guess_format(&data).map_err(|_| not_image())?;
    let (is_png, mime) = match format {
        image::ImageFormat::Png => (true, "image/png"),
        image::ImageFormat::Jpeg => (false, "image/jpeg"),
        _ => return Err(not_image()),
    };
    let (w, h) = image::ImageReader::with_format(Cursor::new(&data), format)
        .into_dimensions()
        .map_err(|_| not_image())?;
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if (is_png && ext != "png") || (!is_png && ext != "jpg" && ext != "jpeg") {
        return Err(verr("图片扩展名与实际 PNG/JPEG 内容不符"));
    }
    let (w, h) = (i64::from(w), i64::from(h));
    if w <= 0
        || h <= 0
        || w > MAX_IMAGE_SIDE
        || h > MAX_IMAGE_SIDE
        || (w as u64) * (h as u64) > MAX_IMAGE_PIXELS
    {
        return Err(verr("图片像素尺寸超过首版限制"));
    }
    if !is_png && non_default_exif_orientation(&data) {
        return Err(verr("JPEG 的 EXIF 方向不是默认方向；请先旋转并保存后重试"));
    }
    Ok(LocalImage {
        digest: hex::encode(Sha256::digest(&data)),
        size: md.len(),
        bytes: data,
        mime,
        width: w,
        height: h,
    })
}

/// dws `imageDisplaySize`：保持原图比例的显示尺寸。
pub fn image_display_size(
    iw: i64,
    ih: i64,
    width: Option<i64>,
    height: Option<i64>,
) -> DtResult<(i64, i64)> {
    let bad = |v: Option<i64>| v.is_some_and(|v| v <= 0 || v > MAX_IMAGE_SIDE);
    if bad(width) || bad(height) {
        return Err(verr("显示宽高必须在 1..32768 范围内"));
    }
    let (mut w, mut h) = (width.unwrap_or(0), height.unwrap_or(0));
    let (mut has_w, has_h) = (width.is_some(), height.is_some());
    if !has_w && !has_h {
        w = iw.min(800);
        has_w = true;
    }
    if has_w && !has_h {
        h = (w as f64 * ih as f64 / iw as f64).round() as i64;
    }
    if !has_w && has_h {
        w = (h as f64 * iw as f64 / ih as f64).round() as i64;
    }
    if w <= 0 || h <= 0 {
        return Err(verr(
            "按原图比例计算的显示尺寸退化为 0；请改指定另一边或调整显示尺寸",
        ));
    }
    if w > MAX_IMAGE_SIDE || h > MAX_IMAGE_SIDE {
        return Err(verr("按原图比例计算的显示尺寸超出范围"));
    }
    if has_w
        && has_h
        && ((w as f64) * (ih as f64) - (h as f64) * (iw as f64)).abs() > iw.max(ih) as f64
    {
        return Err(verr("显示宽高不能拉伸图片，请只指定其中一边或保持原图比例"));
    }
    Ok((w, h))
}

/// dws `hasNonDefaultEXIFOrientation`：EXIF 方向缺失或为 1 才放行；EXIF 畸形时失败关闭。
pub fn non_default_exif_orientation(data: &[u8]) -> bool {
    let mut cur = 2usize;
    while cur + 4 < data.len() && data[cur] == 0xff {
        let marker = data[cur + 1];
        if marker == 0xda || marker == 0xd9 {
            break;
        }
        let len = (usize::from(data[cur + 2]) << 8) | usize::from(data[cur + 3]);
        if len < 2 || cur + 2 + len > data.len() {
            return true;
        }
        let seg = &data[cur + 4..cur + 2 + len];
        if marker == 0xe1 && seg.starts_with(b"Exif\x00\x00") {
            return exif_not_default(&seg[6..]);
        }
        cur += 2 + len;
    }
    false
}

fn exif_not_default(tiff: &[u8]) -> bool {
    if tiff.len() < 8 {
        return true;
    }
    let le = &tiff[..2] == b"II";
    if !le && &tiff[..2] != b"MM" {
        return true;
    }
    let r16 = |b: &[u8]| -> usize {
        if le {
            usize::from(b[0]) | (usize::from(b[1]) << 8)
        } else {
            (usize::from(b[0]) << 8) | usize::from(b[1])
        }
    };
    let r32 = |b: &[u8]| -> usize {
        let v = if le {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        };
        v as usize
    };
    if r16(&tiff[2..4]) != 42 {
        return true;
    }
    let off = r32(&tiff[4..8]);
    if off.checked_add(2).is_none_or(|e| e > tiff.len()) {
        return true;
    }
    let count = r16(&tiff[off..off + 2]);
    if count > (tiff.len() - off - 2) / 12 {
        return true;
    }
    for i in 0..count {
        let e = &tiff[off + 2 + i * 12..off + 14 + i * 12];
        if r16(&e[..2]) == 0x112 {
            return r16(&e[2..4]) != 3 || r32(&e[4..8]) != 1 || r16(&e[8..10]) != 1;
        }
    }
    false
}

/// 上传后失败：资源已上传，带上本地回执路径（dws `imageRecoveryError`）。
fn recovery(e: DtError, receipt: &Path) -> DtError {
    DtError {
        message: format!(
            "图片资源已上传，白板最终状态需核对: {}；资源回执保存在 {}；核对目标状态后再恢复，勿盲目重复追加",
            e.message,
            receipt.display()
        ),
        ..e
    }
}

fn update_receipt(path: &Path, committed: bool, verified: bool) -> DtResult<()> {
    let raw =
        std::fs::read(path).map_err(|e| DtError::api(format!("读取本地图片资源回执失败: {e}")))?;
    let mut v: Value = serde_json::from_slice(&raw)
        .map_err(|e| DtError::api(format!("本地图片资源回执不是合法 JSON: {e}")))?;
    let Some(m) = v.as_object_mut() else {
        return Err(DtError::api("本地图片资源回执必须是 JSON 对象"));
    };
    m.insert("committed".into(), json!(committed));
    m.insert("verified".into(), json!(verified));
    atomic_write(
        path,
        serde_json::to_string_pretty(&v)
            .unwrap_or_default()
            .as_bytes(),
    )
}

/// 删除私有上传快照目录（dws `defer os.RemoveAll(privateDir)`）。
struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl crate::products::WhiteboardApi<'_> {
    async fn wb_read_target(&self, call: &Call, node: &str, part: &str) -> DtResult<Obj> {
        let data = self
            .caller()
            .call(SERVER, call.tool, Value::Object(call.args.clone()))
            .await?;
        diff::project_for(call, &data, node, part)
    }

    /// 把本地 PNG/JPEG 插入已有文档内嵌或独立白板（dws `whiteboard +insert-image`）。
    ///
    /// dws 在上传前展示预览并要求用户确认；本方法不做交互，调用方应先用 dry_run 取得预览并确认。
    /// dry_run：只读查询目标，返回 `{nodeId, uploaded:false, committed:false, verified:false, dryRun:true, preview}`。
    /// 成功：`{nodeId, uploaded, committed, verified, resourceId, receiptFile, preview, update}`；
    /// 恢复回执写在 cwd 下 [`IMAGE_RECEIPT_DIR`]。
    pub async fn insert_image(&self, o: WhiteboardInsertImageOptions) -> ApiResult {
        let tool = core::STANDALONE_QUERY_TOOL;
        let part = o.part_id.as_deref().map(str::trim);
        let page = o.page_id.as_deref().map(str::trim);
        let prep = (|| {
            if part.is_some() == page.is_some() {
                return Err(verr("必须且只能提供 --part-id 或 --page-id"));
            }
            if part == Some("") || page == Some("") {
                return Err(verr("目标 part-id/page-id 不能为空"));
            }
            if o.file.trim().is_empty() {
                return Err(verr("--file 不能为空"));
            }
            let path = safe_input_path(&self.options().cwd, o.file.trim())?;
            let img = inspect_image(&path)?;
            let (w, h) = image_display_size(img.width, img.height, o.width, o.height)?;
            let call = diff::diff_query_call(&o.node, part, page)?;
            Ok::<_, DtError>((path, img, w, h, call))
        })();
        let (path, img, w, h, call) = match prep {
            Ok(x) => x,
            Err(e) => return fail(SERVER, tool, e),
        };
        let part_s = part.unwrap_or("").to_string();
        let pre = async {
            let projected = self.wb_read_target(&call, &o.node, &part_s).await?;
            diff::snapshot_target(&projected, &call)
        }
        .await;
        let (target, _nodes, snap) = match pre {
            Ok(x) => x,
            Err(e) => return fail(SERVER, call.tool, e),
        };
        let preview = json!({
            "target": target, "fileSize": img.size, "intrinsicWidth": img.width,
            "intrinsicHeight": img.height, "x": o.x, "y": o.y, "width": w, "height": h,
            "approximate": true, "snapshotDigest": snap,
        });
        let node_id = o.node.trim().to_string();
        if self.options().dry_run {
            return ApiResult {
                dry_run: true,
                ..done(
                    SERVER,
                    call.tool,
                    json!({ "nodeId": node_id, "uploaded": false, "committed": false,
                            "verified": false, "dryRun": true, "preview": preview }),
                )
            };
        }
        // 预览后文件不能变化
        match inspect_image(&path) {
            Ok(c) if c.digest == img.digest && c.size == img.size => {}
            Ok(_) => {
                return fail(
                    SERVER,
                    UPLOAD_TOOL,
                    verr("图片在预览后发生变化；请重新执行插图命令"),
                )
            }
            Err(e) => return fail(SERVER, UPLOAD_TOOL, e),
        }
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        // 私有快照：上传的是预览时校验过的字节
        let tmp = TempDir(
            std::env::temp_dir().join(format!("dws-whiteboard-image-{}", uuid::Uuid::new_v4())),
        );
        let private = tmp.0.join(&file_name);
        if let Err(e) =
            std::fs::create_dir_all(&tmp.0).and_then(|_| std::fs::write(&private, &img.bytes))
        {
            return fail(
                SERVER,
                UPLOAD_TOOL,
                DtError::api(format!("写入图片上传快照失败: {e}")),
            );
        }
        let upload_args = json!({
            "nodeId": node_id, "fileName": file_name,
            "fileSize": img.size, "mimeType": img.mime,
        });
        let r = self
            .write(
                WriteMeta::new("白板图片上传凭证")
                    .to(json!({ "nodeId": node_id, "file": file_name })),
                "doc",
                UPLOAD_TOOL,
                Ok(upload_args),
            )
            .await;
        if !r.ok {
            return r;
        }
        let upload = async {
            let raw = r.data.clone().unwrap_or(Value::Null);
            let d = match raw.get("result") {
                Some(Value::Object(m)) => m.clone(),
                _ => raw.as_object().cloned().unwrap_or_default(),
            };
            let s = |k: &str| d.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            let (url, rid, rurl) = (s("uploadUrl"), s("resourceId"), s("resourceUrl"));
            if url.trim().is_empty() || rid.trim().is_empty() {
                return Err(DtError::api(format!(
                    "incomplete attachment upload info: uploadUrl={:?}, resourceId={rid:?}",
                    !url.trim().is_empty()
                )));
            }
            if rurl.trim().is_empty() {
                return Err(DtError::api(
                    "incomplete attachment upload info: missing resourceUrl",
                ));
            }
            let meta = local_file_meta(&private)?;
            let info = UploadInfo {
                resource_url: url.clone(),
                upload_key: String::new(),
                headers: vec![("Content-Type".into(), img.mime.into())],
            };
            put_file(&info, &meta, FILE_PUT_TIMEOUT)
                .await
                .map_err(|e| DtError {
                    message: format!(
                        "document media upload failed: {}",
                        e.message.replace(&url, "<redacted upload URL>")
                    ),
                    ..e
                })?;
            Ok::<_, DtError>((rid, rurl))
        }
        .await;
        drop(tmp);
        let (rid, rurl) = match upload {
            Ok(x) => x,
            Err(e) => return fail("doc", UPLOAD_TOOL, e),
        };
        let upload_rec = json!({
            "nodeId": node_id, "resourceId": rid, "resourceUrl": rurl,
            "fileName": file_name, "mimeType": img.mime, "size": img.size,
        });
        // 本地恢复回执
        let receipt = self
            .options()
            .cwd
            .join(IMAGE_RECEIPT_DIR)
            .join(format!("{}.json", uuid::Uuid::new_v4()));
        let rec = json!({
            "nodeId": node_id, "partId": part.unwrap_or(""), "pageId": page.unwrap_or(""),
            "fileDigest": img.digest, "upload": upload_rec,
            "uploaded": true, "committed": false, "verified": false,
        });
        if let Err(e) = atomic_write(
            &receipt,
            serde_json::to_string_pretty(&rec)
                .unwrap_or_default()
                .as_bytes(),
        ) {
            return fail(
                SERVER,
                call.tool,
                DtError::api(format!(
                    "图片资源已上传，但无法保存本地回执（资源 ID {rid}）: {}；请先核对白板与上传资源状态，勿盲目重复追加",
                    e.message
                )),
            );
        }
        let with_state = |e: DtError, committed: bool| ApiResult {
            data: Some(json!({
                "nodeId": node_id, "uploaded": true, "committed": committed, "verified": false,
                "resourceId": rid, "receiptFile": receipt.display().to_string(),
            })),
            ..fail(SERVER, call.tool, recovery(e, &receipt))
        };
        match inspect_image(&path) {
            Ok(c) if c.digest == img.digest => {}
            _ => return with_state(verr("图片在上传期间发生变化；已停止写入白板"), false),
        }
        let mut node = Obj::new();
        node.insert(
            "id".into(),
            json!(format!("image-{}", uuid::Uuid::new_v4())),
        );
        node.insert("type".into(), json!("image"));
        node.insert("x".into(), json!(o.x));
        node.insert("y".into(), json!(o.y));
        node.insert("width".into(), json!(w));
        node.insert("height".into(), json!(h));
        node.insert("intrinsicWidth".into(), json!(img.width));
        node.insert("intrinsicHeight".into(), json!(img.height));
        node.insert(
            "resource".into(),
            json!({ "kind": "managed", "resourceId": rid, "url": rurl }),
        );
        let nodes = vec![node];
        let parsed = ParsedUpdate {
            overwrite: false,
            nodes_json: serde_json::to_string(&nodes).unwrap_or_default(),
            nodes,
        };
        // 真实 diff：目标未变且无 blocker 才提交
        let checked = async {
            let projected = self.wb_read_target(&call, &o.node, &part_s).await?;
            let d = diff::build_diff(
                &projected,
                &call,
                &parsed,
                None,
                "semantic",
                DEFAULT_DETAIL_LIMIT,
            )?;
            if d.get("snapshotDigest").and_then(Value::as_str) != Some(snap.as_str()) {
                return Err(verr("目标白板在预览后发生变化；必须重新确认差异"));
            }
            let dt = d
                .get("target")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            for k in ["kind", "nodeId", "partId", "pageId", "revision"] {
                if dt.get(k) != target.get(k) {
                    return Err(verr(
                        "白板目标或 revision 在预览后发生变化；必须重新确认差异",
                    ));
                }
            }
            if non_neg_int(d.get("summary").and_then(|s| s.get("blockerCount"))) != Some(0) {
                return Err(verr("真实 diff 存在 blocker，已停止提交"));
            }
            let warnings = d.get("warningSummary").and_then(Value::as_array);
            if warnings.is_some_and(|w| {
                w.iter().any(|x| {
                    x.get("reason").and_then(Value::as_str) != Some("embedded_preview_not_atomic")
                })
            }) {
                return Err(verr("真实 diff 出现预览之外的风险；必须重新确认差异"));
            }
            let mut t = UpdateTarget {
                node: o.node.clone(),
                part_id: part.map(String::from),
                ..Default::default()
            };
            if call.kind == Kind::Standalone {
                t.page_id = page.map(String::from);
                t.expected_revision = non_neg_int(dt.get("revision"));
                t.request_id = Some(format!("wb-image-{}", uuid::Uuid::new_v4()));
            }
            core::build_update_call(&t, "append", &parsed.nodes_json)
        }
        .await;
        let ucall = match checked {
            Ok(c) => c,
            Err(e) => return with_state(e, false),
        };
        let wr = self
            .write(
                WriteMeta::new("白板插入图片").to(json!({ "nodeId": node_id, "resourceId": rid })),
                SERVER,
                ucall.tool,
                Ok(Value::Object(ucall.args.clone())),
            )
            .await;
        if !wr.ok {
            let e = DtError {
                message: wr.error.clone().unwrap_or_default(),
                code: wr.error_code.clone(),
                ..DtError::api("")
            };
            return with_state(e, false);
        }
        let raw = wr.data.clone().unwrap_or(Value::Null);
        let standalone = ucall.kind == Kind::Standalone;
        let rcpt = if standalone {
            core::require_standalone_receipt(&raw, &ucall.args, &parsed)
        } else {
            core::require_embedded_receipt(&raw, &ucall.args, "append", &parsed)
        };
        let rcpt = match rcpt {
            Ok(x) => x,
            Err(e) => return with_state(e, false),
        };
        if let Err(e) = update_receipt(&receipt, true, false) {
            return with_state(e, true);
        }
        let verified = async {
            let args = ucall.args.clone();
            if standalone {
                let mut read = Obj::new();
                read.insert("nodeId".into(), args["nodeId"].clone());
                read.insert("view".into(), json!("page"));
                read.insert("pageId".into(), json!(rcpt.page_id));
                let data = self
                    .caller()
                    .call(
                        SERVER,
                        core::STANDALONE_QUERY_TOOL,
                        Value::Object(read.clone()),
                    )
                    .await?;
                let projected = core::project_standalone_query(&data, &read, false)?;
                if non_neg_int(projected.get("revision")) != Some(rcpt.committed_revision) {
                    return Err(rerr(
                        "readback_revision_mismatch",
                        "读回 revision 与提交回执不一致",
                    ));
                }
                core::verify_update(&parsed, &projected, &rcpt)?;
                Ok(json!({
                    "nodeId": args["nodeId"], "pageId": rcpt.page_id, "requestId": rcpt.request_id,
                    "mode": args["mode"], "previousRevision": rcpt.previous_revision,
                    "committedRevision": rcpt.committed_revision, "verified": true,
                    "verifiedNodeCount": parsed.nodes.len(),
                    "summary": projected.get("summary").cloned().unwrap_or(Value::Null),
                    "receipt": rcpt.to_json(true),
                }))
            } else {
                let data = self
                    .caller()
                    .call(
                        SERVER,
                        core::EMBEDDED_QUERY_TOOL,
                        json!({ "nodeId": args["nodeId"], "partId": args["partId"] }),
                    )
                    .await?;
                let projected = core::project_embedded_query(&data, &o.node, &part_s)?;
                core::verify_update(&parsed, &projected, &rcpt)?;
                Ok(json!({
                    "nodeId": args["nodeId"], "partId": args["partId"], "mode": "append",
                    "verified": true, "verifiedNodeCount": parsed.nodes.len(),
                    "summary": projected.get("summary").cloned().unwrap_or(Value::Null),
                    "receipt": rcpt.to_json(false),
                }))
            }
        }
        .await;
        let update = match verified {
            Ok(v) => v,
            Err(e) => {
                let e = DtError {
                    message: format!(
                        "写入已有成功回执，但读回校验失败：{}（已提交，停止重提并只读对账）",
                        e.message
                    ),
                    ..e
                };
                return with_state(e, true);
            }
        };
        if let Err(e) = update_receipt(&receipt, true, true) {
            return with_state(e, true);
        }
        ApiResult {
            arguments: wr.arguments.clone(),
            ..done(
                SERVER,
                ucall.tool,
                json!({
                    "nodeId": node_id, "uploaded": true, "committed": true, "verified": true,
                    "resourceId": rid, "receiptFile": receipt.display().to_string(),
                    "preview": preview, "update": update,
                }),
            )
        }
    }
}
