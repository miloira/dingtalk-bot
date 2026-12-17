//! 数据源同步（datasource）：创建、更新、手动同步、同步状态、配置、可用来源、来源字段。
use serde_json::{json, Value};

use super::common::*;
use super::protocol::datasource_source_config;
use crate::bot::{ApiResult, WriteMeta};
use crate::dingtalk::{DtError, DtResult};
use crate::products::oa::common::{fail, verr};

/// `+datasource-create` / `datasource create` 参数。
#[derive(Debug, Clone, Default)]
pub struct DatasourceCreateOptions {
    /// 目标 Base ID（必填）。
    pub base_id: String,
    /// 数据源类型，目前支持审批 `OA`（必填，原样透传）。
    pub datasource_type: String,
    /// 源配置 JSON 对象字符串（必填，校验为对象后按字符串原样下发）。
    /// processCode / name / iconUrl / url 从 `list_datasource_sources` 结果原样透传；
    /// dataType（time_range / start_time / recent_time）、recentDays、startDate、endDate、keepRemovedFields 由调用方设置。
    pub source_config: String,
    /// 是否开启自动同步，默认 false；始终下发。
    pub auto: bool,
    /// 不受支持：当前仅支持全量同步；传 Some 会报错。
    pub field_ids: Option<Vec<String>>,
    /// 自动同步频率配置 JSON 对象字符串（仅 auto=true 时生效）；显式提供时不能为空。
    pub auto_sync_setting: Option<String>,
}

/// `+datasource-update` / `datasource update` 参数。
#[derive(Debug, Clone, Default)]
pub struct DatasourceUpdateOptions {
    /// 目标 Base ID（必填）。
    pub base_id: String,
    /// 已存在的数据源表 ID（必填，仅 sync=true 的表）。
    pub table_id: String,
    /// 完整源配置 JSON 对象字符串；省略时先读取当前 sourceConfig 原样提交，读取失败则不更新。
    pub source_config: Option<String>,
    /// 是否开启自动同步；仅 Some 时下发。
    pub auto: Option<bool>,
    /// 不受支持：当前仅支持全量同步；传 Some 会报错。
    pub field_ids: Option<Vec<String>>,
    /// 自动同步频率配置 JSON 对象字符串；显式提供时不能为空。
    pub auto_sync_setting: Option<String>,
}

fn check_json_obj(flag: &str, raw: &str) -> DtResult<()> {
    parse_obj(flag, raw).map(|_| ())
}

fn field_ids_unsupported() -> DtError {
    verr("--field-ids 不受支持：当前数据源仅支持全量同步，请移除此参数")
}

fn auto_sync(v: &Option<String>) -> DtResult<Option<String>> {
    match v {
        None => Ok(None),
        Some(s) if s.is_empty() => Err(verr(
            "--auto-sync-setting 显式提供时不能为空，如需保持默认请勿传入",
        )),
        Some(s) => {
            check_json_obj("auto-sync-setting", s)?;
            Ok(Some(s.clone()))
        }
    }
}

impl crate::products::AitableApi<'_> {
    /// 为指定 AI 表格创建数据源同步配置（创建数据源表并触发首次全量同步）
    /// （dws `aitable +datasource-create` / `aitable datasource create`）。
    ///
    /// 调用 `aitable/create_datasource {baseId, datasourceType, sourceConfig, auto, autoSyncSetting?}`；
    /// sourceConfig / autoSyncSetting 校验为 JSON 对象后按字符串下发。返回新建数据源表 ID 和同步任务 ID。
    pub async fn create_datasource(&self, o: DatasourceCreateOptions) -> ApiResult {
        let args = (|| {
            check_json_obj("source-config", &o.source_config)?;
            let mut a = json!({
                "baseId": o.base_id, "datasourceType": o.datasource_type,
                "sourceConfig": o.source_config, "auto": o.auto,
            });
            if o.field_ids.is_some() {
                return Err(field_ids_unsupported());
            }
            if let Some(s) = auto_sync(&o.auto_sync_setting)? {
                a["autoSyncSetting"] = json!(s);
            }
            Ok(a)
        })();
        self.write(
            WriteMeta::new("创建数据源").to(json!({ "baseId": o.base_id })),
            P_MAIN,
            "create_datasource",
            args,
        )
        .await
    }

    /// 更新已有数据源表的源配置或自动同步设置并触发一次全量同步
    /// （dws `aitable +datasource-update` / `aitable datasource update`）。
    ///
    /// `source_config` 省略时必须至少提供 `auto` 或 `auto_sync_setting`，并先调用
    /// `aitable/get_datasource_config` 读取当前 OA sourceConfig 原样提交（读取或校验失败时不更新，
    /// error_code=`datasource_config_unavailable`）。调用
    /// `aitable/update_datasource_config {baseId, tableId, sourceConfig, auto?, autoSyncSetting?}`。
    pub async fn update_datasource(&self, o: DatasourceUpdateOptions) -> ApiResult {
        const T: &str = "update_datasource_config";
        let prep = (|| {
            let mut a = json!({ "baseId": o.base_id, "tableId": o.table_id });
            if let Some(sc) = &o.source_config {
                check_json_obj("source-config", sc)?;
                a["sourceConfig"] = json!(sc);
            }
            if let Some(v) = o.auto {
                a["auto"] = json!(v);
            }
            if o.field_ids.is_some() {
                return Err(field_ids_unsupported());
            }
            if let Some(s) = auto_sync(&o.auto_sync_setting)? {
                a["autoSyncSetting"] = json!(s);
            }
            if o.source_config.is_none() && o.auto.is_none() && o.auto_sync_setting.is_none() {
                return Err(verr(
                    "至少需要一个配置变更：--source-config、--auto 或 --auto-sync-setting；仅触发同步请使用 +datasource-sync",
                ));
            }
            Ok(a)
        })();
        let mut args = match prep {
            Ok(a) => a,
            Err(e) => return fail(P_MAIN, T, e),
        };
        if o.source_config.is_none() {
            const R: &str = "get_datasource_config";
            let r = self
                .read(
                    P_MAIN,
                    R,
                    json!({ "baseId": o.base_id, "tableId": o.table_id }),
                )
                .await;
            if !r.ok {
                return r;
            }
            match datasource_source_config(r.data.as_ref().unwrap_or(&Value::Null)) {
                Ok(cfg) => args["sourceConfig"] = json!(cfg),
                Err(e) => {
                    return fail(
                        P_MAIN,
                        R,
                        DtError::api(format!(
                            "{e}；未执行数据源更新，请显式提供完整 --source-config"
                        ))
                        .with_code("datasource_config_unavailable"),
                    )
                }
            }
        }
        self.write(
            WriteMeta::new("更新数据源配置")
                .to(json!({ "baseId": o.base_id, "tableId": o.table_id })),
            P_MAIN,
            T,
            Ok(args),
        )
        .await
    }

    /// 对数据源表触发一次手动同步（单次 1～5 张表，仅触发即返回）
    /// （dws `aitable +datasource-sync` / `aitable datasource sync`）。
    ///
    /// `table_ids` 去空白、去空项后必须 1～5 个；调用 `aitable/run_datasource_sync {baseId, tableIds}`。
    /// 整体 success 时仍需逐项检查 `tasks[].status`（SYNC_RUNNING 视为稍后重试）。
    pub async fn sync_datasource(&self, base_id: &str, table_ids: &[String]) -> ApiResult {
        let ids = trim_non_empty(table_ids);
        let args = if ids.is_empty() || ids.len() > 5 {
            Err(verr(format!(
                "--table-ids 需要 1～5 个表 ID，收到 {}",
                ids.len()
            )))
        } else {
            Ok(json!({ "baseId": base_id, "tableIds": ids }))
        };
        self.write(
            WriteMeta::new("触发数据源同步").to(json!({ "baseId": base_id, "tableIds": ids })),
            P_MAIN,
            "run_datasource_sync",
            args,
        )
        .await
    }

    /// 按任务 ID 查询数据源表同步任务状态（单次 1～5 个）
    /// （dws `aitable +datasource-sync-status` / `aitable datasource sync-status`）。
    ///
    /// 调用 `aitable/get_datasource_sync_status {baseId, tableId, taskIds}`。仅 RUNNING 需要继续轮询；
    /// FINISHED / FAILED / NOT_FOUND 为终态；UNKNOWN 不可断言也不继续轮询。
    pub async fn get_datasource_sync_status(
        &self,
        base_id: &str,
        table_id: &str,
        task_ids: &[String],
    ) -> ApiResult {
        const T: &str = "get_datasource_sync_status";
        let ids = trim_non_empty(task_ids);
        if ids.is_empty() || ids.len() > 5 {
            return fail(
                P_MAIN,
                T,
                verr(format!(
                    "--task-ids 需要 1～5 个任务 ID，收到 {}",
                    ids.len()
                )),
            );
        }
        self.read(
            P_MAIN,
            T,
            json!({ "baseId": base_id, "tableId": table_id, "taskIds": ids }),
        )
        .await
    }

    /// 获取数据源表的同步配置信息（dws `aitable +datasource-get-config` / `aitable datasource get-config`）。
    ///
    /// 调用 `aitable/get_datasource_config {baseId, tableId}`；仅适用于 sync=true 的 OA 数据源表。
    pub async fn get_datasource_config(&self, base_id: &str, table_id: &str) -> ApiResult {
        self.read(
            P_MAIN,
            "get_datasource_config",
            json!({ "baseId": base_id, "tableId": table_id }),
        )
        .await
    }

    /// 列出指定 Base 下可用的数据源条目（dws `aitable +datasource-list-sources` / `aitable datasource list-sources`）。
    ///
    /// 调用 `aitable/list_datasource_sources {baseId, datasourceType}`；每条 result 是下游原始 JSON 字符串
    /// （OA 场景含 approvals 数组）。
    pub async fn list_datasource_sources(
        &self,
        base_id: &str,
        datasource_type: &str,
    ) -> ApiResult {
        self.read(
            P_MAIN,
            "list_datasource_sources",
            json!({ "baseId": base_id, "datasourceType": datasource_type }),
        )
        .await
    }

    /// 获取指定数据源来源的可同步字段列表（dws `aitable +datasource-get-fields` / `aitable datasource get-fields`）。
    ///
    /// `source_config` 校验为 JSON 对象后按字符串下发；调用
    /// `aitable/get_datasource_fields {baseId, datasourceType, sourceConfig}`。
    pub async fn get_datasource_fields(
        &self,
        base_id: &str,
        datasource_type: &str,
        source_config: &str,
    ) -> ApiResult {
        const T: &str = "get_datasource_fields";
        if let Err(e) = check_json_obj("source-config", source_config) {
            return fail(P_MAIN, T, e);
        }
        self.read(
            P_MAIN,
            T,
            json!({ "baseId": base_id, "datasourceType": datasource_type, "sourceConfig": source_config }),
        )
        .await
    }
}
