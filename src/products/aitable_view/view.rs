//! 视图：查询 / 创建 / 更新 / 按属性读写 / 锁定 / 冻结列 / 行高 / 条件填色 / 复制 / 删除。
//!
//! 移植自 dws `internal/shortcut/aitable/aitable.go` 的 `+view-*` 快捷命令与
//! `internal/helpers/aitable.go` 的 `aitable view ...` 原子命令（含 `runAitableViewGetAttr`、
//! `viewUpdateCommonPreflight`、`mergeUpdateBlock`、`callUpdateViewWithBlock`、`getViewRaw`）。
use serde_json::{json, Map, Value};

use super::common::*;
use super::view_filter::{
    annotate_view_update_error, filtered_view_update, normalize_view_config,
    normalize_view_config_block,
};
use crate::bot::{ApiResult, DingTalkBot};
use crate::dingtalk::DtResult;
use crate::products::oa::common::{post_write, rerr, verr};

/* ------------------------------------------------------------------ */
/* 选项                                                                */
/* ------------------------------------------------------------------ */

/// `create_view` 选项（`aitable view create`）。
#[derive(Debug, Clone, Default)]
pub struct AitableViewCreateOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Table ID（必填）
    pub table_id: String,
    /// 视图类型（必填，区分大小写）：Grid / Kanban / Gantt / Calendar / Gallery / FormDesigner
    pub view_type: String,
    /// 视图名称（可选，不传按类型自动生成不重名名称）
    pub name: Option<String>,
    /// 视图子类型（可选）
    pub view_sub_type: Option<String>,
    /// 视图描述 JSON 对象（可选）
    pub desc: Option<String>,
    /// 视图配置 JSON 对象（可选，如 `{"visibleFieldIds":["fld1"]}`；含 filter 时做字段类型校验与实体解析）
    pub config: Option<String>,
}

/// `update_view` 选项（`+view-update` / `aitable view update`）。
#[derive(Debug, Clone, Default)]
pub struct AitableViewUpdateOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Table ID（必填）
    pub table_id: String,
    /// View ID（必填）
    pub view_id: String,
    /// 新视图名（可选；`Some("")` 也会作为 newViewName 发送，与 dws `rt.Changed` 一致）
    pub name: Option<String>,
    /// 视图描述 JSON 对象（可选）
    pub desc: Option<String>,
    /// 视图配置更新项 JSON 对象（可选）；含 `filter` 时走类型校验 + 写后读回核对
    pub config: Option<String>,
}

/// `update_view_card` 选项（`aitable view update card`，Kanban / Gallery）。
#[derive(Debug, Clone, Default)]
pub struct AitableViewUpdateCardOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Table ID（必填）
    pub table_id: String,
    /// View ID（必填）
    pub view_id: String,
    /// 不显示封面（coverFieldId=NONE），与 `cover_field_id` 互斥
    pub no_cover: bool,
    /// 封面字段 ID
    pub cover_field_id: Option<String>,
    /// 封面缩放方式（如 contain / cover）
    pub cover_resize_mode: Option<String>,
    /// 是否隐藏字段标题（Kanban）
    pub hidden_field_title: Option<bool>,
    /// 封面模式（Gallery，如 auto）
    pub cover_mode: Option<String>,
    /// 是否显示字段名（Gallery）
    pub display_field_name: Option<bool>,
    /// 子块 JSON 对象；与上面的字段同时设置同一键时，上面的字段优先
    pub json: Option<String>,
}

/// `update_view_timebar` 选项（`aitable view update timebar`，仅 Gantt）。
#[derive(Debug, Clone, Default)]
pub struct AitableViewUpdateTimebarOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Table ID（必填）
    pub table_id: String,
    /// View ID（必填）
    pub view_id: String,
    /// 开始日期字段 ID
    pub start_field: Option<String>,
    /// 结束日期字段 ID
    pub end_field: Option<String>,
    /// 时间条显示字段 ID
    pub display_field_id: Option<String>,
    /// 时间刻度：year / quarter / month / weeks
    pub timeline_scale: Option<String>,
    /// 是否显示法定节假日
    pub official_holiday: Option<bool>,
    /// 颜色配置 JSON 数组
    pub color_configs: Option<String>,
    /// ganttTimebar 子块 JSON 对象；与上面的字段同时设置同一键时，上面的字段优先
    pub json: Option<String>,
}

/// `update_view_aggregate` 选项（`aitable view update aggregate`，仅 Grid）。
#[derive(Debug, Clone, Default)]
pub struct AitableViewUpdateAggregateOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Table ID（必填）
    pub table_id: String,
    /// View ID（必填）
    pub view_id: String,
    /// 单字段写入：字段 ID（与 `action` 同时指定或同时省略）
    pub field_id: Option<String>,
    /// 单字段写入：聚合方式（如 SUM / AVG / MAX）
    pub action: Option<String>,
    /// 清除这些字段的聚合（写 null）
    pub clear_field_ids: Vec<String>,
    /// `map[fieldId]→action` 的 JSON 对象；与上面的字段同时设置同一键时，上面的字段优先
    pub json: Option<String>,
}

/// `update_view_field_widths` 选项（`aitable view update field-widths`，仅 Grid）。
#[derive(Debug, Clone, Default)]
pub struct AitableViewUpdateFieldWidthsOptions {
    /// Base ID（必填）
    pub base_id: String,
    /// Table ID（必填）
    pub table_id: String,
    /// View ID（必填）
    pub view_id: String,
    /// 单字段写入：字段 ID（与 `width` 同时指定或同时省略）
    pub field_id: Option<String>,
    /// 单字段写入：列宽
    pub width: Option<i64>,
    /// `map[fieldId]→width` 的 JSON 对象；与上面的字段同时设置同一键时，上面的字段优先
    pub json: Option<String>,
}

/* ------------------------------------------------------------------ */
/* 工具函数                                                            */
/* ------------------------------------------------------------------ */

/// 视图三元组参数（dws `commonViewArgs`）。
fn view_args(base_id: &str, table_id: &str, view_id: &str) -> DtResult<Value> {
    let base = need(base_id, "base-id")?;
    let table = need(table_id, "table-id")?;
    let view = need(view_id, "view-id")?;
    Ok(json!({ "baseId": base, "tableId": table, "viewId": view }))
}

/// dws `validateAitableViewType`。
fn validate_view_type(value: &str) -> DtResult<()> {
    const ALLOWED: [&str; 6] = [
        "Grid",
        "Kanban",
        "Gantt",
        "Calendar",
        "Gallery",
        "FormDesigner",
    ];
    for c in ALLOWED {
        if value == c {
            return Ok(());
        }
        if value.eq_ignore_ascii_case(c) {
            return Err(verr(format!(
                "--view-type is case-sensitive: got {value:?}; did you mean {c:?}?"
            )));
        }
    }
    Err(verr(format!(
        "--view-type must be one of: {}",
        ALLOWED.join(", ")
    )))
}

/// dws `viewGetProject`：保留完整配置，补齐 viewId / viewName / viewType 别名。
fn view_get_project(data: &Value) -> DtResult<Vec<Value>> {
    let raw = resolve_named_list(
        "get_views",
        data,
        &["views", "result", "data", "list", "items"],
        &["views", "list", "items", "result", "data"],
    )?;
    let mut out = Vec::with_capacity(raw.len());
    for (i, item) in raw.iter().enumerate() {
        let Value::Object(m) = item else {
            return Err(rerr(
                "malformed_response",
                format!(
                    "get_views response item {i} must be an object, got {}",
                    type_name(item)
                ),
            ));
        };
        let mut row = m.clone();
        for (key, aliases) in [
            ("viewId", &["viewId", "view_id", "id"][..]),
            ("viewName", &["viewName", "view_name", "name", "title"][..]),
            ("viewType", &["viewType", "view_type", "type"][..]),
        ] {
            if let Some(v) = first_present(m, aliases) {
                row.insert(key.into(), v.clone());
            }
        }
        if !row.contains_key("viewId") {
            return Err(rerr(
                "malformed_response",
                format!("get_views response item {i} is missing viewId"),
            ));
        }
        out.push(Value::Object(row));
    }
    Ok(out)
}

/// dws `getViewRaw`：get_views 过滤单个 viewId，返回 (视图, viewType)。
async fn get_view_raw(
    bot: &DingTalkBot,
    base_id: &str,
    table_id: &str,
    view_id: &str,
) -> DtResult<(Map<String, Value>, String)> {
    let raw = call(
        bot,
        MAIN,
        "get_views",
        json!({ "baseId": base_id, "tableId": table_id, "viewIds": [view_id] }),
    )
    .await?;
    let views = raw
        .get("data")
        .and_then(|d| d.get("views"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let Some(first) = views.first() else {
        return Err(rerr(
            "view_not_found",
            format!(
                "view {view_id} not found in table {table_id}（用 aitable().get_view 查看可用 viewId 列表）"
            ),
        ));
    };
    let Value::Object(view) = first else {
        return Err(rerr(
            "malformed_response",
            "get_views[0] is not a JSON object",
        ));
    };
    let vt = view
        .get("viewType")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    Ok((view.clone(), vt))
}

/// dws `requireViewType`。
fn require_view_type(actual: &str, attr: &str, expected: &[&str]) -> DtResult<()> {
    if expected.contains(&actual) {
        return Ok(());
    }
    Err(rerr(
        "unsupported_view_type",
        format!(
            "view type {actual:?} does not support attribute {attr:?} (only [{}])（请选择一个 [{}] 类型的视图 viewId 后重试，或用 view get 查看完整视图配置）",
            expected.join(" "),
            expected.join(" ")
        ),
    ))
}

/// dws `dispatchCardKey`：Kanban→kanbanCard，Gallery→galleryCard。
fn card_key(view_type: &str) -> DtResult<&'static str> {
    match view_type {
        "Kanban" => Ok("kanbanCard"),
        "Gallery" => Ok("galleryCard"),
        _ => Err(require_view_type(view_type, "card", &["Kanban", "Gallery"]).unwrap_err()),
    }
}

/// dws `walkViewPath`：按点分路径（如 `custom.widthMap`）投影子字段。
fn walk_path(view: &Map<String, Value>, path: &str) -> Value {
    let mut cur = Value::Object(view.clone());
    for seg in path.split('.') {
        match cur {
            Value::Object(m) => cur = m.get(seg).cloned().unwrap_or(Value::Null),
            _ => return Value::Null,
        }
    }
    cur
}

/// dws `mergeUpdateBlock`：--json 对象打底，typed 字段覆盖同名键。
fn merge_block(json_str: Option<&str>, typed: Map<String, Value>) -> DtResult<Map<String, Value>> {
    let mut out = match json_str.filter(|s| !s.is_empty()) {
        Some(s) => parse_object_flag("json", s, false)?,
        None => Map::new(),
    };
    for (k, v) in typed {
        out.insert(k, v);
    }
    Ok(out)
}

fn put_str(out: &mut Map<String, Value>, key: &str, v: &Option<String>) {
    if let Some(s) = v.as_deref().filter(|s| !s.is_empty()) {
        out.insert(key.into(), json!(s));
    }
}

fn put_bool(out: &mut Map<String, Value>, key: &str, v: Option<bool>) {
    if let Some(b) = v {
        out.insert(key.into(), json!(b));
    }
}

impl crate::products::AitableApi<'_> {
    /* ---------------- 内部：按属性读写 ---------------- */

    #[allow(clippy::too_many_arguments)]
    /// dws `runAitableViewGetAttr`：读 get_views，按 viewType 校验后投影一个属性子块（缺失时为 `{}`）。
    async fn aitable_view_get_attr(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
        attr: &str,
        block_key: &str,
        whitelist: &[&str],
        dynamic: bool,
    ) -> ApiResult {
        let run = async {
            let args = view_args(base_id, table_id, view_id)?;
            let (view, vt) = get_view_raw(
                self,
                args["baseId"].as_str().unwrap_or_default(),
                args["tableId"].as_str().unwrap_or_default(),
                args["viewId"].as_str().unwrap_or_default(),
            )
            .await?;
            let key = if dynamic {
                card_key(&vt)?
            } else {
                if !whitelist.is_empty() {
                    require_view_type(&vt, attr, whitelist)?;
                }
                block_key
            };
            let block = walk_path(&view, key);
            Ok::<Value, crate::dingtalk::DtError>(if block.is_null() { json!({}) } else { block })
        };
        match run.await {
            Ok(v) => ok_at(MAIN, "get_views", v),
            Err(e) => fail_at(MAIN, "get_views", &e),
        }
    }

    #[allow(clippy::too_many_arguments)]
    /// dws `viewUpdateCommonPreflight` + `callUpdateViewWithBlock`：必要时先读 viewType，再 update_view。
    /// `block` 拿到 (分发后的 blockKey) 生成子块值。
    async fn aitable_view_update_block(
        &self,
        label: &str,
        base_id: &str,
        table_id: &str,
        view_id: &str,
        attr: &str,
        whitelist: &[&str],
        dynamic: bool,
        block: DtResult<Value>,
    ) -> ApiResult {
        let args = async {
            let args = view_args(base_id, table_id, view_id)?;
            let block = block?;
            let mut key = attr.to_string();
            if dynamic || !whitelist.is_empty() {
                let (_, vt) = get_view_raw(
                    self,
                    args["baseId"].as_str().unwrap_or_default(),
                    args["tableId"].as_str().unwrap_or_default(),
                    args["viewId"].as_str().unwrap_or_default(),
                )
                .await?;
                if dynamic {
                    key = card_key(&vt)?.to_string();
                } else {
                    require_view_type(&vt, attr, whitelist)?;
                }
            }
            let mut a = args;
            a["config"] = json!({ key: block });
            Ok(a)
        }
        .await;
        write(self, label, MAIN, "update_view", args).await
    }

    /* ---------------- 查询 ---------------- */

    /// 获取视图完整信息（dws `aitable +view-get`）：返回 `{count, views}`，每项补齐 viewId / viewName / viewType。
    ///
    /// `view_ids` 可选（单次最多 10 个）；为空时返回全表视图。
    pub async fn get_view(
        &self,
        base_id: &str,
        table_id: &str,
        view_ids: &[String],
    ) -> ApiResult {
        let args = (|| {
            let mut a = json!({ "baseId": need(base_id, "base-id")?, "tableId": need(table_id, "table-id")? });
            let ids = flat_list(view_ids);
            if !ids.is_empty() {
                a["viewIds"] = json!(ids);
            }
            Ok::<Value, crate::dingtalk::DtError>(a)
        })();
        let args = match args {
            Ok(a) => a,
            Err(e) => return fail_at(MAIN, "get_views", &e),
        };
        let r = self.read(MAIN, "get_views", args).await;
        post_write(r, |raw| {
            let views = view_get_project(raw)?;
            Ok(json!({ "count": views.len(), "views": views }))
        })
    }

    /// 获取视图详情原始响应（dws `aitable view get`）：不做投影，原样返回 get_views。
    pub async fn get_view_raw(
        &self,
        base_id: &str,
        table_id: &str,
        view_ids: &[String],
    ) -> ApiResult {
        let base = match need(base_id, "base-id")
            .and_then(|b| need(table_id, "table-id").map(|t| (b, t)))
        {
            Ok(x) => x,
            Err(e) => return fail_at(MAIN, "get_views", &e),
        };
        let mut a = json!({ "baseId": base.0, "tableId": base.1 });
        let ids = flat_list(view_ids);
        if !ids.is_empty() {
            a["viewIds"] = json!(ids);
        }
        self.read(MAIN, "get_views", a).await
    }

    /// 获取卡片配置（dws `aitable view get card`）：Kanban→kanbanCard，Gallery→galleryCard。
    pub async fn get_view_card(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
    ) -> ApiResult {
        self.aitable_view_get_attr(base_id, table_id, view_id, "card", "", &[], true)
            .await
    }

    /// 获取时间条配置（dws `aitable view get timebar`，仅 Gantt）：返回 ganttTimebar。
    pub async fn get_view_timebar(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
    ) -> ApiResult {
        self.aitable_view_get_attr(
            base_id,
            table_id,
            view_id,
            "timebar",
            "ganttTimebar",
            &["Gantt"],
            false,
        )
        .await
    }

    /// 获取字段聚合配置（dws `aitable view get aggregate`，仅 Grid）。
    pub async fn get_view_aggregate(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
    ) -> ApiResult {
        self.aitable_view_get_attr(
            base_id,
            table_id,
            view_id,
            "aggregate",
            "aggregate",
            &["Grid"],
            false,
        )
        .await
    }

    /// 获取筛选配置（dws `aitable view get filter`）。
    pub async fn get_view_filter(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
    ) -> ApiResult {
        self.aitable_view_get_attr(base_id, table_id, view_id, "filter", "filter", &[], false)
            .await
    }

    /// 获取排序配置（dws `aitable view get sort`）。
    pub async fn get_view_sort(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
    ) -> ApiResult {
        self.aitable_view_get_attr(base_id, table_id, view_id, "sort", "sort", &[], false)
            .await
    }

    /// 获取分组配置（dws `aitable view get group`）。
    pub async fn get_view_group(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
    ) -> ApiResult {
        self.aitable_view_get_attr(base_id, table_id, view_id, "group", "group", &[], false)
            .await
    }

    /// 获取可见字段及顺序（dws `aitable view get visible-fields`）：返回 columns。
    pub async fn get_view_visible_fields(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
    ) -> ApiResult {
        self.aitable_view_get_attr(
            base_id,
            table_id,
            view_id,
            "visible-fields",
            "columns",
            &[],
            false,
        )
        .await
    }

    /// 获取 Grid 列宽（dws `aitable view get field-widths`）：返回 custom.widthMap。
    pub async fn get_view_field_widths(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
    ) -> ApiResult {
        self.aitable_view_get_attr(
            base_id,
            table_id,
            view_id,
            "field-widths",
            "custom.widthMap",
            &["Grid"],
            false,
        )
        .await
    }

    /// 获取条件填色规则（dws `aitable view get fill-color-rule`）：返回 conditionalFormats。
    pub async fn get_view_fill_color_rule(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
    ) -> ApiResult {
        self.aitable_view_get_attr(
            base_id,
            table_id,
            view_id,
            "fill-color-rule",
            "conditionalFormats",
            &[],
            false,
        )
        .await
    }

    /// 获取视图隐藏字段（dws `aitable view get hidden-fields`，服务端直接计算）。
    pub async fn get_view_hidden_fields(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
    ) -> ApiResult {
        match view_args(base_id, table_id, view_id) {
            Ok(a) => self.read(MAIN, "get_hidden_fields_of_view", a).await,
            Err(e) => fail_at(MAIN, "get_hidden_fields_of_view", &e),
        }
    }

    /// 获取视图锁定状态（dws `aitable +view-get-lock` / `aitable view get lock`）。
    pub async fn get_view_lock(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
    ) -> ApiResult {
        match view_args(base_id, table_id, view_id) {
            Ok(a) => self.read(HELPER, "get_view_lock_status", a).await,
            Err(e) => fail_at(HELPER, "get_view_lock_status", &e),
        }
    }

    /// 获取视图冻结列数（dws `aitable +view-get-frozen-cols` / `aitable view get frozen-cols`）。
    pub async fn get_view_frozen_cols(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
    ) -> ApiResult {
        match view_args(base_id, table_id, view_id) {
            Ok(a) => self.read(HELPER, "get_frozen_columns_of_view", a).await,
            Err(e) => fail_at(HELPER, "get_frozen_columns_of_view", &e),
        }
    }

    /// 获取视图行高（dws `aitable +view-get-row-height` / `aitable view get row-height`）。
    pub async fn get_view_row_height(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
    ) -> ApiResult {
        match view_args(base_id, table_id, view_id) {
            Ok(a) => self.read(HELPER, "get_cell_height_of_view", a).await,
            Err(e) => fail_at(HELPER, "get_cell_height_of_view", &e),
        }
    }

    /* ---------------- 创建 / 更新 ---------------- */

    /// 创建视图（dws `aitable view create`）：校验 viewType，--config 写入前做与 view update filter 相同的校验归一。
    pub async fn create_view(&self, o: AitableViewCreateOptions) -> ApiResult {
        let args = async {
            let base = need(&o.base_id, "base-id")?;
            let table = need(&o.table_id, "table-id")?;
            let vt = need(&o.view_type, "view-type")?;
            validate_view_type(&vt)?;
            let mut a = json!({ "baseId": base, "tableId": table, "viewType": vt });
            if let Some(n) = o.name.as_deref().filter(|s| !s.is_empty()) {
                a["viewName"] = json!(n);
            }
            if let Some(s) = o.view_sub_type.as_deref().filter(|s| !s.is_empty()) {
                a["viewSubType"] = json!(s);
            }
            if let Some(d) = o.desc.as_deref().filter(|s| !s.is_empty()) {
                a["viewDescription"] = Value::Object(parse_object_flag("desc", d, false)?);
            }
            if let Some(c) = o.config.as_deref().filter(|s| !s.is_empty()) {
                let mut cfg = parse_object_flag("config", c, false)?;
                normalize_view_config(self, &base, &table, &mut cfg).await?;
                a["config"] = Value::Object(cfg);
            }
            Ok(a)
        }
        .await;
        write(self, "创建视图", MAIN, "create_view", args).await
    }

    /// 更新视图名称 / 描述 / 配置（dws `aitable +view-update` / `aitable view update`）。
    ///
    /// config 含 `filter` 时：字段类型校验 + 实体名称解析，写前写后各读一次 get_views，
    /// 读回与请求不一致时报错（不自动重放）。服务端返回 INVALID_UPDATE_VIEW_REQUEST 时补充排错建议。
    pub async fn update_view(&self, o: AitableViewUpdateOptions) -> ApiResult {
        let prepared = (|| {
            let base = need(&o.base_id, "base-id")?;
            let table = need(&o.table_id, "table-id")?;
            let view = need(&o.view_id, "view-id")?;
            let mut p = Map::new();
            p.insert("baseId".into(), json!(base));
            p.insert("tableId".into(), json!(table));
            p.insert("viewId".into(), json!(view));
            if let Some(n) = &o.name {
                p.insert("newViewName".into(), json!(n.trim()));
            }
            if let Some(d) = &o.desc {
                p.insert(
                    "viewDescription".into(),
                    Value::Object(parse_json_object("desc", d)?),
                );
            }
            let cfg = match &o.config {
                Some(c) => Some(parse_json_object("config", c)?),
                None => None,
            };
            Ok::<_, crate::dingtalk::DtError>((p, cfg))
        })();
        let (mut params, cfg) = match prepared {
            Ok(x) => x,
            Err(e) => return fail_at(MAIN, "update_view", &e),
        };
        if let Some(cfg) = cfg {
            if cfg.contains_key("filter") {
                return filtered_view_update(self, params, cfg).await;
            }
            params.insert("config".into(), Value::Object(cfg));
        }
        let r = write(
            self,
            "更新视图",
            MAIN,
            "update_view",
            Ok(Value::Object(params)),
        )
        .await;
        annotate_view_update_error(r)
    }

    /// 更新卡片配置（dws `aitable view update card`）：先读 viewType，Kanban→kanbanCard、Gallery→galleryCard。
    pub async fn update_view_card(&self, o: AitableViewUpdateCardOptions) -> ApiResult {
        let block = (|| {
            let cover = o.cover_field_id.as_deref().unwrap_or_default();
            if o.no_cover && !cover.is_empty() {
                return Err(verr("--no-cover 与 --cover-field-id 互斥，请只指定一个"));
            }
            let mut typed = Map::new();
            if o.no_cover {
                typed.insert("coverFieldId".into(), json!("NONE"));
            } else if !cover.is_empty() {
                typed.insert("coverFieldId".into(), json!(cover));
            }
            put_str(&mut typed, "coverResizeMode", &o.cover_resize_mode);
            put_bool(&mut typed, "hiddenFieldTitle", o.hidden_field_title);
            put_str(&mut typed, "coverMode", &o.cover_mode);
            put_bool(&mut typed, "displayFieldName", o.display_field_name);
            Ok(Value::Object(merge_block(o.json.as_deref(), typed)?))
        })();
        // 互斥校验先于 preflight GET，避免无效请求触发读取
        if let Err(e) = &block {
            return fail_at(MAIN, "update_view", e);
        }
        self.aitable_view_update_block(
            "更新视图卡片配置",
            &o.base_id,
            &o.table_id,
            &o.view_id,
            "card",
            &[],
            true,
            block,
        )
        .await
    }

    /// 更新时间条配置（dws `aitable view update timebar`，仅 Gantt）。
    pub async fn update_view_timebar(
        &self,
        o: AitableViewUpdateTimebarOptions,
    ) -> ApiResult {
        let block = (|| {
            let mut typed = Map::new();
            put_str(&mut typed, "startField", &o.start_field);
            put_str(&mut typed, "endField", &o.end_field);
            put_str(&mut typed, "displayFieldId", &o.display_field_id);
            put_str(&mut typed, "timelineScale", &o.timeline_scale);
            put_bool(&mut typed, "officialHoliday", o.official_holiday);
            if let Some(c) = o.color_configs.as_deref().filter(|s| !s.is_empty()) {
                match serde_json::from_str::<Value>(c) {
                    Ok(Value::Array(a)) => {
                        typed.insert("colorConfigs".into(), Value::Array(a));
                    }
                    Ok(Value::Null) => {
                        typed.insert("colorConfigs".into(), Value::Null);
                    }
                    Ok(other) => {
                        return Err(verr(format!(
                            "--color-configs 必须是 JSON 数组: cannot unmarshal {} into []interface {{}}",
                            type_name(&other)
                        )))
                    }
                    Err(e) => return Err(verr(format!("--color-configs 必须是 JSON 数组: {e}"))),
                }
            }
            Ok(Value::Object(merge_block(o.json.as_deref(), typed)?))
        })();
        self.aitable_view_update_block(
            "更新视图时间条",
            &o.base_id,
            &o.table_id,
            &o.view_id,
            "ganttTimebar",
            &["Gantt"],
            false,
            block,
        )
        .await
    }

    /// 更新字段聚合统计（dws `aitable view update aggregate`，仅 Grid）：值为 `map[fieldId]→action`，null 清除。
    pub async fn update_view_aggregate(
        &self,
        o: AitableViewUpdateAggregateOptions,
    ) -> ApiResult {
        let block = (|| {
            let fid = o.field_id.as_deref().unwrap_or_default();
            let action = o.action.as_deref().unwrap_or_default();
            if fid.is_empty() != action.is_empty() {
                return Err(verr("--field-id 与 --action 必须同时指定（或同时省略）"));
            }
            let mut typed = Map::new();
            if !fid.is_empty() {
                typed.insert(fid.to_string(), json!(action));
            }
            for k in flat_list(&o.clear_field_ids) {
                typed.insert(k, Value::Null);
            }
            Ok(Value::Object(merge_block(o.json.as_deref(), typed)?))
        })();
        self.aitable_view_update_block(
            "更新视图聚合",
            &o.base_id,
            &o.table_id,
            &o.view_id,
            "aggregate",
            &["Grid"],
            false,
            block,
        )
        .await
    }

    /// 更新 Grid 列宽（dws `aitable view update field-widths`，仅 Grid）：值为 `map[fieldId]→width`。
    pub async fn update_view_field_widths(
        &self,
        o: AitableViewUpdateFieldWidthsOptions,
    ) -> ApiResult {
        let block = (|| {
            let fid = o.field_id.as_deref().unwrap_or_default();
            if fid.is_empty() != o.width.is_none() {
                return Err(verr("--field-id 与 --width 必须同时指定（或同时省略）"));
            }
            let mut typed = Map::new();
            if let (false, Some(w)) = (fid.is_empty(), o.width) {
                typed.insert(fid.to_string(), json!(w));
            }
            Ok(Value::Object(merge_block(o.json.as_deref(), typed)?))
        })();
        self.aitable_view_update_block(
            "更新视图列宽",
            &o.base_id,
            &o.table_id,
            &o.view_id,
            "fieldWidths",
            &["Grid"],
            false,
            block,
        )
        .await
    }

    /// 更新可见字段及顺序（dws `aitable view update visible-fields`）：整组替换；`json`（字符串数组）优先于 `field_ids`。
    pub async fn update_view_visible_fields(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
        field_ids: &[String],
        json_array: Option<&str>,
    ) -> ApiResult {
        let block = (|| {
            let mut ids = flat_list(field_ids);
            if let Some(s) = json_array.filter(|s| !s.is_empty()) {
                let arr = match serde_json::from_str::<Value>(s) {
                    Ok(Value::Array(a)) => a,
                    Ok(Value::Null) => Vec::new(),
                    Ok(other) => {
                        return Err(verr(format!(
                            "--json 必须是字符串数组: cannot unmarshal {} into []interface {{}}",
                            type_name(&other)
                        )))
                    }
                    Err(e) => return Err(verr(format!("--json 必须是字符串数组: {e}"))),
                };
                ids = Vec::new();
                for e in arr {
                    match e {
                        Value::String(s) => ids.push(s),
                        other => {
                            return Err(verr(format!(
                                "--json 数组元素必须是字符串，got {}",
                                type_name(&other)
                            )))
                        }
                    }
                }
            }
            if ids.is_empty() {
                return Err(verr("必须指定 --field-ids 或 --json 之一"));
            }
            Ok(json!(ids))
        })();
        self.aitable_view_update_block(
            "更新视图可见字段",
            base_id,
            table_id,
            view_id,
            "visibleFieldIds",
            &[],
            false,
            block,
        )
        .await
    }

    /// dws `runAitableViewUpdateArray`：sort / group 整组替换（对象自动包成数组）。
    async fn aitable_view_update_array(
        &self,
        label: &str,
        base_id: &str,
        table_id: &str,
        view_id: &str,
        key: &str,
        json_array: &str,
    ) -> ApiResult {
        let block = (|| {
            if json_array.is_empty() {
                return Err(verr(format!("必须指定 --json 传入 {key} JSON 数组")));
            }
            let parsed: Value = serde_json::from_str(json_array)
                .map_err(|e| verr(format!("--json 解析失败: {e}")))?;
            let mut cfg = Map::new();
            cfg.insert(key.into(), parsed);
            normalize_view_config_block(&mut cfg)?;
            Ok(cfg.remove(key).unwrap_or(Value::Null))
        })();
        self.aitable_view_update_block(label, base_id, table_id, view_id, key, &[], false, block)
            .await
    }

    /// 更新排序（dws `aitable view update sort`）：`[{"fieldId":"fldX","direction":"asc"}]`，整组替换。
    pub async fn update_view_sort(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
        json_array: &str,
    ) -> ApiResult {
        self.aitable_view_update_array(
            "更新视图排序",
            base_id,
            table_id,
            view_id,
            "sort",
            json_array,
        )
        .await
    }

    /// 更新分组（dws `aitable view update group`）：`[{"fieldId":"fldX","direction":"asc"}]`，整组替换。
    pub async fn update_view_group(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
        json_array: &str,
    ) -> ApiResult {
        self.aitable_view_update_array(
            "更新视图分组",
            base_id,
            table_id,
            view_id,
            "group",
            json_array,
        )
        .await
    }

    /// 重命名视图（dws `aitable view update name`）。
    pub async fn update_view_name(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
        name: &str,
    ) -> ApiResult {
        let args = view_args(base_id, table_id, view_id).and_then(|mut a| {
            a["newViewName"] = json!(need(name, "name")?);
            Ok(a)
        });
        write(self, "重命名视图", MAIN, "update_view", args).await
    }

    /* ---------------- 锁定 / 冻结列 / 行高 / 填色 ---------------- */

    /// 锁定（默认）或解锁（`off=true`）视图（dws `aitable +view-lock` / `aitable view lock`）。
    pub async fn lock_view(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
        off: bool,
    ) -> ApiResult {
        let args = view_args(base_id, table_id, view_id).map(|mut a| {
            a["action"] = json!(if off { "unlock" } else { "lock" });
            a
        });
        let label = if off { "解锁视图" } else { "锁定视图" };
        write(self, label, HELPER, "lock_or_unlock_view", args).await
    }

    /// 设置冻结列数（dws `aitable +view-set-frozen-cols` / `aitable view update frozen-cols`）：0 取消冻结，须 >= 0。
    pub async fn set_view_frozen_cols(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
        count: i64,
    ) -> ApiResult {
        let args = view_args(base_id, table_id, view_id).and_then(|mut a| {
            if count < 0 {
                return Err(verr(format!("--count 必须 >= 0，got {count}")));
            }
            a["count"] = json!(count);
            Ok(a)
        });
        write(
            self,
            "设置视图冻结列",
            HELPER,
            "set_frozen_columns_of_view",
            args,
        )
        .await
    }

    /// 设置行高（dws `aitable +view-set-row-height` / `aitable view update row-height`）：像素，须 > 0，合法档位 32/56/88/128。
    pub async fn set_view_row_height(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
        cell_height: i64,
    ) -> ApiResult {
        let args = view_args(base_id, table_id, view_id).and_then(|mut a| {
            if cell_height <= 0 {
                return Err(verr(format!("--cell-height 必须 > 0，got {cell_height}")));
            }
            a["cellHeight"] = json!(cell_height);
            Ok(a)
        });
        write(
            self,
            "设置视图行高",
            HELPER,
            "set_cell_height_of_view",
            args,
        )
        .await
    }

    /// 全量覆盖条件填色规则（dws `aitable +view-set-fill-color-rule` / `aitable view update fill-color-rule`）。
    ///
    /// `json_array` 为 conditionalFormats JSON 数组（最多 40 条，每项是对象；`[]` 清空）。
    pub async fn set_view_fill_color_rule(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
        json_array: &str,
    ) -> ApiResult {
        let args = view_args(base_id, table_id, view_id).and_then(|mut a| {
            if json_array.trim().is_empty() {
                return Err(verr("必须指定 --json 传入 conditionalFormats JSON 数组"));
            }
            a["conditionalFormats"] = Value::Array(parse_conditional_formats(json_array)?);
            Ok(a)
        });
        write(
            self,
            "设置视图条件填色",
            MAIN,
            "set_view_fill_color_rule",
            args,
        )
        .await
    }

    /* ---------------- 复制 / 删除 ---------------- */

    /// 复制视图（dws `aitable +view-duplicate` / `aitable view duplicate`）：`new_name` 可选。
    pub async fn duplicate_view(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
        new_name: Option<&str>,
    ) -> ApiResult {
        let args = (|| {
            let mut a = json!({
                "baseId": need(base_id, "base-id")?,
                "tableId": need(table_id, "table-id")?,
                "sourceViewId": need(view_id, "view-id")?,
            });
            if let Some(n) = new_name.map(str::trim).filter(|s| !s.is_empty()) {
                a["newViewName"] = json!(n);
            }
            Ok(a)
        })();
        write(self, "复制视图", HELPER, "duplicate_view", args).await
    }

    /// 删除视图（dws `aitable +view-delete` / `aitable view delete`，不可逆；不可删最后一个 / 锁定视图）。
    pub async fn delete_view(
        &self,
        base_id: &str,
        table_id: &str,
        view_id: &str,
    ) -> ApiResult {
        let args = view_args(base_id, table_id, view_id).map(|mut a| {
            a["confirm"] = json!(true);
            a
        });
        write(self, "删除视图", MAIN, "delete_view", args).await
    }
}

/// dws `aitableprotocol.ParseConditionalFormatsJSON`：保留 JSON 值类型，最多 40 条，每项必须是对象。
fn parse_conditional_formats(raw: &str) -> DtResult<Vec<Value>> {
    let v: Value = serde_json::from_str(raw).map_err(|e| verr(format!("--json 解析失败: {e}")))?;
    let Value::Array(items) = v else {
        return Err(verr("--json 必须是 conditionalFormats JSON 数组"));
    };
    if items.len() > 40 {
        return Err(verr("conditionalFormats 最多 40 条"));
    }
    for (i, it) in items.iter().enumerate() {
        if !it.is_object() {
            return Err(verr(format!("conditionalFormats[{i}] 必须是 JSON 对象")));
        }
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_type() {
        assert!(validate_view_type("Grid").is_ok());
        assert!(validate_view_type("grid")
            .unwrap_err()
            .message
            .contains("case-sensitive"));
        assert!(validate_view_type("Table").is_err());
    }

    #[test]
    fn project() {
        let v = view_get_project(
            &json!({"data":{"views":[{"id":"v1","name":"N","type":"Grid","x":1}]}}),
        )
        .unwrap();
        assert_eq!(v[0]["viewId"], "v1");
        assert_eq!(v[0]["viewName"], "N");
        assert_eq!(v[0]["x"], 1);
        assert!(view_get_project(&json!({"views":[{"name":"orphan"}]})).is_err());
    }

    #[test]
    fn formats() {
        assert!(parse_conditional_formats("[]").unwrap().is_empty());
        assert!(parse_conditional_formats("{}").is_err());
        assert!(parse_conditional_formats("[1]").is_err());
        let many = format!("[{}]", vec!["{}"; 41].join(","));
        assert!(parse_conditional_formats(&many).is_err());
    }

    #[test]
    fn path() {
        let m = json!({"custom":{"widthMap":{"f":1}}});
        assert_eq!(
            walk_path(m.as_object().unwrap(), "custom.widthMap"),
            json!({"f":1})
        );
        assert!(walk_path(m.as_object().unwrap(), "a.b").is_null());
    }
}
