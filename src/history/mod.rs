//! 读取消息：会话历史、搜索、@我、收藏、话题回复、批量取详情、最近会话。
//!
//! 移植自 dws `internal/shortcut/smart/{chat_messages,search_msg,at_me,thread_replies}.go`、
//! `internal/shortcut/chat/{lark_alignment,active_conversations,messages_mget,chat_message}.go`：
//! 自动翻页（游标 / 时间边界续页、页数上限、条数上限、防游标停滞）、去重、
//! reaction / 话题回复 / 详情补查、资源下载，输出与 dws 相同的账本字段。

mod chat_messages;
mod misc;
mod search;

pub use chat_messages::GetMessagesOptions;
pub use misc::{FlagListOptions, MgetOptions, RecentConversationsOptions, ThreadRepliesOptions};
pub use search::{AtMeOptions, SearchMessagesOptions};

use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, Client};
use crate::dingtalk::{files, DtError};

/// 资源下载参数（`--download-resources --output-dir --overwrite`）。
#[derive(Debug, Clone, Default)]
pub struct DownloadTo {
    /// 自动下载消息里可识别的图片 / 文件。
    pub download_resources: bool,
    /// 输出目录，必须是工作目录内的相对路径（默认 ./downloads）。
    pub output_dir: Option<String>,
    pub overwrite: bool,
}

impl DownloadTo {
    pub(crate) fn validate(&self) -> Result<(), DtError> {
        if self.download_resources {
            files::validate_output(self.output_dir.as_deref().unwrap_or("./downloads"))?;
        }
        Ok(())
    }
}

pub(crate) fn ok(data: Map<String, Value>, tool: &str) -> ApiResult {
    ApiResult {
        ok: true,
        data: Some(Value::Object(data)),
        tool: Some(tool.into()),
        ..Default::default()
    }
}

/// 有 failures 时：ok=false（数据照常返回），与 dws 打印载荷后非零退出一致。
pub(crate) fn finish(data: Map<String, Value>, tool: &str) -> ApiResult {
    let failed = data
        .get("failures")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let mut r = ok(data, tool);
    if failed > 0 {
        r.ok = false;
        r.error = Some(format!("结果不完整：{failed} 项失败，见 data.failures"));
    }
    r
}

pub(crate) fn fail(e: DtError, tool: &str) -> ApiResult {
    ApiResult {
        tool: Some(tool.into()),
        ..ApiResult::err(&e)
    }
}

pub(crate) fn failure(page: usize, stage: &str, err: impl std::fmt::Display) -> Value {
    json!({ "page": page, "stage": stage, "error": err.to_string() })
}

pub(crate) async fn page_delay(ms: u64, pages: usize) {
    if pages > 0 && ms > 0 {
        tokio::time::sleep(Duration::from_millis(ms.min(60_000))).await;
    }
}

/// 剩余额度小于页大小时按剩余额度请求（dws `AutoPageRequestSize`）。
pub(crate) fn request_size(page: u64, max_items: u64, have: u64) -> u64 {
    if max_items > 0 && max_items > have && max_items - have < page {
        max_items - have
    } else {
        page
    }
}

/// 设置账本的收尾字段。
pub(crate) fn ledger(p: &mut Map<String, Value>, l: &PageLedger) {
    let failed = l.failures.len();
    p.insert("pagesFetched".into(), json!(l.pages));
    p.insert("paginationKnown".into(), json!(l.pagination_known));
    p.insert("complete".into(), json!(l.complete && failed == 0));
    p.insert("hasMore".into(), json!(l.has_more));
    p.insert("stopReason".into(), json!(l.stop_reason));
    p.insert("truncatedByPageLimit".into(), json!(l.truncated_page));
    p.insert("truncatedByResultLimit".into(), json!(l.truncated_result));
    p.insert(
        "truncated".into(),
        json!(l.truncated_page || l.truncated_result),
    );
    p.insert("failedCount".into(), json!(failed));
    p.insert("failures".into(), Value::Array(l.failures.clone()));
    let rows = p.get("count").and_then(Value::as_u64).unwrap_or(0);
    p.insert("partial".into(), json!(failed > 0 && rows > 0));
}

/// 分页循环状态。
#[derive(Debug, Clone)]
pub(crate) struct PageLedger {
    pub pages: usize,
    pub pagination_known: bool,
    pub complete: bool,
    pub has_more: bool,
    pub stop_reason: String,
    pub truncated_page: bool,
    pub truncated_result: bool,
    pub failures: Vec<Value>,
}

impl Default for PageLedger {
    fn default() -> Self {
        PageLedger {
            pages: 0,
            pagination_known: true,
            complete: false,
            has_more: false,
            stop_reason: "source_complete".into(),
            truncated_page: false,
            truncated_result: false,
            failures: vec![],
        }
    }
}

impl PageLedger {
    pub fn stop(&mut self, reason: &str, f: Option<Value>) {
        self.stop_reason = reason.into();
        if let Some(f) = f {
            self.failures.push(f);
        }
    }

    /// 循环结束后：还有下一页、没出错、达到页数上限 → page_limit。
    pub fn after_loop(&mut self, page_limit: usize) {
        if !self.complete
            && self.has_more
            && self.failures.is_empty()
            && self.pages >= page_limit
            && !self.truncated_result
        {
            self.truncated_page = true;
            self.stop_reason = "page_limit".into();
        }
    }
}

impl Client {
    /// 按需下载资源并挂到载荷上。
    pub(crate) async fn maybe_download(
        &self,
        p: &mut Map<String, Value>,
        raw: &[Value],
        fallback_cid: &str,
        d: &DownloadTo,
    ) {
        if !d.download_resources {
            return;
        }
        let ledger = files::download_message_resources(
            self.caller(),
            &self.options().cwd,
            raw,
            fallback_cid,
            d.output_dir.as_deref().unwrap_or("./downloads"),
            d.overwrite,
            self.options().dry_run,
        )
        .await;
        files::attach_downloads(p, ledger);
    }
}
