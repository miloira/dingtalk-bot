//! dws `whiteboard +query` / `whiteboard +update`（`internal/shortcut/whiteboard/whiteboard.go`）。
//!
//! 显式给出 `part_id` 时操作文档内嵌白板（`read_whiteboard_content` / `update_whiteboard`），
//! 否则操作独立白板（`get_whiteboard_detail` / `update_whiteboard_content`）。
//! `+update` 在本地校验 OpenNodes V1 source，写后校验终态回执与 request→real ID 映射，
//! 再按同一目标读回逐节点比对；读回失败时结果带 `commitState=committed`（已提交，不要重试）。
use serde_json::{json, Value};

use super::core::{self, Kind, Obj, ParsedUpdate, Receipt, UpdateTarget, SERVER};
use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::files::safe_input_path;
use crate::dingtalk::{DtError, DtResult};
use crate::products::oa::common::{done, fail, rerr, verr};

/// `whiteboard +query`
#[derive(Debug, Clone, Default)]
pub struct WhiteboardQueryOptions {
    /// 文档或独立白板节点 ID / URL（必填）
    pub node: String,
    /// 文档内白板 part ID；给出则选内嵌分支（并禁止 view / page_id）
    pub part_id: Option<String>,
    /// 独立白板视图：`summary`（默认）| `page` | `all`
    pub view: Option<String>,
    /// 独立白板页面 ID（view=page 必填）
    pub page_id: Option<String>,
}

/// `whiteboard +update`
#[derive(Debug, Clone, Default)]
pub struct WhiteboardUpdateOptions {
    pub target: UpdateTarget,
    /// OpenNodes V1 JSON：`{"overwrite":false,"source":{"schemaVersion":"1.0","catalogVersion":"dml-v1","nodes":[...]}}`；
    /// 以 `@` 开头表示读取 cwd 内的相对文件
    pub source: String,
    /// `+diff` 给出的 sourceDigest；给出时本地校验 source 未变化
    pub expected_source_digest: Option<String>,
}

impl DingTalkBot {
    /// `--source` 字面量或 `@相对文件`。
    pub(crate) fn wb_source_text(&self, raw: &str) -> DtResult<String> {
        match raw.trim().strip_prefix('@') {
            Some(p) => {
                let path = safe_input_path(&self.options().cwd, p)?;
                std::fs::read_to_string(&path)
                    .map_err(|e| verr(format!("无法读取 --source 文件 {p:?}: {e}")))
            }
            None => Ok(raw.to_string()),
        }
    }

    /// 严格读取文档内嵌或独立白板的 OpenNodes 快照（dws `whiteboard +query`）。
    ///
    /// 内嵌返回 `{nodeId, partId, source, summary, message?}`；
    /// 独立返回 `{nodeId, revision, view, summary, source? | resultDownloadUrl?, message?}`。
    pub async fn whiteboard_query(&self, o: WhiteboardQueryOptions) -> ApiResult {
        let call = match core::build_query_call(
            &o.node,
            o.part_id.as_deref(),
            o.view.as_deref(),
            o.page_id.as_deref(),
        ) {
            Ok(c) => c,
            Err(e) => return fail(SERVER, core::STANDALONE_QUERY_TOOL, e),
        };
        let r = async {
            let data = self
                .caller()
                .call(SERVER, call.tool, Value::Object(call.args.clone()))
                .await?;
            match call.kind {
                Kind::Embedded => {
                    core::project_embedded_query(&data, &o.node, o.part_id.as_deref().unwrap_or(""))
                }
                Kind::Standalone => core::project_standalone_query(&data, &call.args, false),
            }
        }
        .await;
        match r {
            Ok(d) => done(SERVER, call.tool, Value::Object(d)),
            Err(e) => fail(SERVER, call.tool, e),
        }
    }

    /// 确认后更新文档内嵌或独立白板并精确读回（dws `whiteboard +update`）。
    ///
    /// dws 要求 Agent 先 `+diff` 展示差异并获用户确认再执行；`expected_source_digest` 可锁定确认过的 source。
    /// dry_run 返回请求预览（`verified=false`，`receipt={dryRun:true,executed:false}`）。
    pub async fn whiteboard_update(&self, o: WhiteboardUpdateOptions) -> ApiResult {
        let prep = (|| {
            let text = self.wb_source_text(&o.source)?;
            let parsed = core::parse_source(&text)?;
            core::check_expected_digest(o.expected_source_digest.as_deref(), &parsed)?;
            let mode = if parsed.overwrite {
                "overwrite"
            } else {
                "append"
            };
            let call = core::build_update_call(&o.target, mode, &parsed.nodes_json)?;
            Ok::<_, DtError>((parsed, call))
        })();
        let (parsed, call) = match prep {
            Ok(x) => x,
            Err(e) => return fail(SERVER, core::STANDALONE_UPDATE_TOOL, e),
        };
        let mode = if parsed.overwrite {
            "overwrite"
        } else {
            "append"
        };
        let target = call.args.clone();
        let mut meta_to = Obj::new();
        for k in ["nodeId", "partId", "pageId"] {
            if let Some(v) = target.get(k) {
                meta_to.insert(k.into(), v.clone());
            }
        }
        let mut r = self
            .write(
                WriteMeta::new("更新白板").to(Value::Object(meta_to)),
                SERVER,
                call.tool,
                Ok(Value::Object(call.args.clone())),
            )
            .await;
        if r.dry_run {
            let mut p = Obj::new();
            p.insert("nodeId".into(), target["nodeId"].clone());
            p.insert("mode".into(), json!(mode));
            p.insert("verified".into(), json!(false));
            p.insert("verifiedNodeCount".into(), json!(0));
            p.insert(
                "source".into(),
                json!({ "schemaVersion": "1.0", "catalogVersion": "dml-v1", "nodes": parsed.nodes }),
            );
            p.insert("summary".into(), json!({ "preview": true }));
            p.insert(
                "receipt".into(),
                json!({ "dryRun": true, "executed": false }),
            );
            for k in ["partId", "pageId", "expectedRevision", "requestId"] {
                if let Some(v) = target.get(k) {
                    p.insert(k.into(), v.clone());
                }
            }
            r.data = Some(Value::Object(p));
            return r;
        }
        if !r.ok || r.already_sent {
            return r;
        }
        let raw = r.data.clone().unwrap_or(Value::Null);
        let standalone = call.kind == Kind::Standalone;
        let receipt = if standalone {
            core::require_standalone_receipt(&raw, &target, &parsed)
        } else {
            core::require_embedded_receipt(&raw, &target, mode, &parsed)
        };
        let receipt = match receipt {
            Ok(x) => x,
            Err(e) => return set_err(r, e, None),
        };
        let verified = if standalone {
            self.wb_verify_standalone(&target, &parsed, &receipt).await
        } else {
            self.wb_verify_embedded(&target, &parsed, &receipt).await
        };
        match verified {
            Ok(summary) => {
                let mut m = Obj::new();
                m.insert("nodeId".into(), target["nodeId"].clone());
                if standalone {
                    m.insert("pageId".into(), json!(receipt.page_id));
                    m.insert("requestId".into(), json!(receipt.request_id));
                } else {
                    m.insert("partId".into(), target["partId"].clone());
                }
                m.insert("mode".into(), json!(mode));
                if standalone {
                    m.insert("previousRevision".into(), json!(receipt.previous_revision));
                    m.insert(
                        "committedRevision".into(),
                        json!(receipt.committed_revision),
                    );
                }
                m.insert("verified".into(), json!(true));
                m.insert("verifiedNodeCount".into(), json!(parsed.nodes.len()));
                m.insert("summary".into(), summary);
                m.insert("receipt".into(), receipt.to_json(standalone));
                r.data = Some(Value::Object(m));
                r
            }
            Err(e) => {
                let mut d = Obj::new();
                d.insert("nodeId".into(), target["nodeId"].clone());
                if standalone {
                    d.insert("pageId".into(), json!(receipt.page_id));
                    d.insert("requestId".into(), target["requestId"].clone());
                    d.insert("previousRevision".into(), json!(receipt.previous_revision));
                    d.insert(
                        "committedRevision".into(),
                        json!(receipt.committed_revision),
                    );
                } else {
                    d.insert("partId".into(), target["partId"].clone());
                }
                d.insert("mode".into(), json!(mode));
                d.insert("commitState".into(), json!("committed"));
                d.insert("verified".into(), json!(false));
                d.insert("receipt".into(), receipt.to_json(standalone));
                let prefix = if standalone {
                    "独立白板写入已有成功回执，但读回校验失败："
                } else {
                    "白板写入已有成功回执，但读回校验失败："
                };
                let e = DtError {
                    message: format!("{prefix}{}（已提交，停止重提并只读对账）", e.message),
                    ..e
                };
                set_err(r, e, Some(Value::Object(d)))
            }
        }
    }

    async fn wb_verify_embedded(
        &self,
        target: &Obj,
        parsed: &ParsedUpdate,
        receipt: &Receipt,
    ) -> DtResult<Value> {
        let args = json!({ "nodeId": target["nodeId"], "partId": target["partId"] });
        let data = self
            .caller()
            .call(SERVER, core::EMBEDDED_QUERY_TOOL, args)
            .await?;
        let projected = core::project_embedded_query(
            &data,
            target["nodeId"].as_str().unwrap_or(""),
            target["partId"].as_str().unwrap_or(""),
        )?;
        core::verify_update(parsed, &projected, receipt)?;
        Ok(projected.get("summary").cloned().unwrap_or(Value::Null))
    }

    async fn wb_read_page(&self, args: &Obj, append: bool) -> DtResult<Obj> {
        let data = self
            .caller()
            .call(
                SERVER,
                core::STANDALONE_QUERY_TOOL,
                Value::Object(args.clone()),
            )
            .await?;
        core::project_standalone_query(&data, args, append)
    }

    async fn wb_verify_standalone(
        &self,
        target: &Obj,
        parsed: &ParsedUpdate,
        receipt: &Receipt,
    ) -> DtResult<Value> {
        let mut args = Obj::new();
        args.insert("nodeId".into(), target["nodeId"].clone());
        args.insert("view".into(), json!("page"));
        args.insert("pageId".into(), json!(receipt.page_id));
        let mut projected = self.wb_read_page(&args, !parsed.overwrite).await?;
        let mut rev = core::non_neg_int(projected.get("revision"));
        if let Some(rv) = rev {
            if !parsed.overwrite
                && rv > receipt.committed_revision
                && receipt.committed_revision <= i32::MAX as i64
            {
                let mut exact = args.clone();
                exact.insert("revision".into(), json!(receipt.committed_revision));
                projected = self.wb_read_page(&exact, true).await?;
                rev = core::non_neg_int(projected.get("revision"));
            }
        }
        if rev != Some(receipt.committed_revision) {
            return Err(rerr(
                "readback_revision_mismatch",
                "读回 revision 与 committedRevision 不一致",
            ));
        }
        core::verify_update(parsed, &projected, receipt)?;
        Ok(projected.get("summary").cloned().unwrap_or(Value::Null))
    }
}

pub(crate) fn set_err(mut r: ApiResult, e: DtError, details: Option<Value>) -> ApiResult {
    r.ok = false;
    r.error = Some(e.message.clone());
    r.error_code = e.code;
    if let Some(d) = details {
        r.data = Some(d);
    }
    r
}
