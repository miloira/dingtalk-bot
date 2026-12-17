//! 工作簿 / 工作表、区域读写、查找替换、CSV、行列与下拉、样式、批量更新
//! （dws `sheet_workbook.go`、`sheet_info.go`、`sheet_range_ops.go`、`sheet_data.go`、`sheet_dimension.go`、
//! `sheet_style.go`、`sheet_batch.go`）。
use serde_json::{json, Map, Value};

use super::builders::{self as b, Obj};
use super::{opt, read_at_file, req, verr, P};
use crate::bot::ApiResult;
use crate::dingtalk::{files, DtResult};
use crate::products::oa::common::{done, fail};

/* ------------------------------------------------------------------ */
/* 选项                                                                */
/* ------------------------------------------------------------------ */

/// `update_sheet` 选项（`sheet update`）。name / index / hidden / frozen_* / tab_color 至少一个。
#[derive(Debug, Clone, Default)]
pub struct SheetUpdateOptions {
    /// 表格文档 ID 或 URL（必填）
    pub node: String,
    /// 工作表 ID 或名称（必填）
    pub sheet_id: String,
    /// 工作表新名称（最长 100 字符；dws `--name` / `--title`）
    pub name: Option<String>,
    /// 新位置索引，0-based，不能为负
    pub index: Option<i64>,
    /// 是否隐藏
    pub hidden: Option<bool>,
    /// 冻结行数，0 表示取消冻结
    pub frozen_row_count: Option<i64>,
    /// 冻结列数，0 表示取消冻结
    pub frozen_column_count: Option<i64>,
    /// 标签颜色 `#RRGGBB`；空字符串清除颜色
    pub tab_color: Option<String>,
}

/// `get_sheet_info` 选项（`sheet info`）。
#[derive(Debug, Clone, Default)]
pub struct SheetInfoOptions {
    /// 表格文档 ID 或 URL（必填）
    pub node: String,
    /// 工作表 ID 或名称（不传则第一个工作表）
    pub sheet_id: Option<String>,
    /// 扩展信息：groups / row_heights / col_widths / hidden_rows / hidden_cols / frozen
    pub include: Vec<String>,
}

/// `copy_range` / `move_range` 选项（`sheet range copy-to` / `move-to`）。
#[derive(Debug, Clone, Default)]
pub struct SheetRangeTransferOptions {
    /// 表格文档 ID 或 URL（必填）
    pub node: String,
    /// 源工作表 ID 或名称（必填）
    pub sheet_id: String,
    /// 源范围 A1（必填）
    pub source_range: String,
    /// 目标位置 A1（必填，支持 `Sheet2!A1`）
    pub target_range: String,
    /// 目标工作表 ID 或名称（不传则同一工作表）
    pub target_sheet_id: Option<String>,
    /// 粘贴类型（仅 copy-to）：values / formulas / formats / all（默认）
    pub paste_type: Option<String>,
}

/// 样式参数（`range set-style` / `range batch-set-style`）；`Some` 表示传了该参数。
/// 标量与对应的 `*_json`（二维数组，维度须与区域一致）二选一。
#[derive(Debug, Clone, Default)]
pub struct SheetStyle {
    /// 背景色 `#RRGGBB`
    pub bg_color: Option<String>,
    /// 背景色二维 JSON 数组
    pub bg_colors_json: Option<String>,
    /// 字号（正整数）
    pub font_size: Option<i64>,
    /// 字号二维 JSON 数组
    pub font_sizes_json: Option<String>,
    /// 水平对齐：left / center / right / general
    pub h_align: Option<String>,
    /// 水平对齐二维 JSON 数组
    pub h_aligns_json: Option<String>,
    /// 垂直对齐：top / middle / bottom
    pub v_align: Option<String>,
    /// 垂直对齐二维 JSON 数组
    pub v_aligns_json: Option<String>,
    /// 字体颜色 `#RRGGBB`
    pub font_color: Option<String>,
    /// 字体颜色二维 JSON 数组
    pub font_colors_json: Option<String>,
    /// 字体粗细：bold / normal
    pub font_weight: Option<String>,
    /// 字体粗细二维 JSON 数组
    pub font_weights_json: Option<String>,
    /// 换行：overflow / clip / autoWrap
    pub word_wrap: Option<String>,
    /// 数字格式 code（如 `@`、`#,##0.00`、`0%`）
    pub number_format: Option<String>,
    /// 字体样式：normal / italic
    pub font_style: Option<String>,
    /// 字体线条：none / underline / line-through
    pub font_line: Option<String>,
    /// 字体族（如 Arial）
    pub font_family: Option<String>,
    /// 四边边框 JSON，如 `{"top":{"style":"solid","color":"#000"}}`
    pub border_styles_json: Option<String>,
}

impl SheetStyle {
    /// 已设置的参数 → CLI 风格输入（kebab-case 键）。
    fn to_input(&self) -> Obj {
        let mut m = Obj::new();
        let pairs: [(&str, &Option<String>); 17] = [
            ("bg-color", &self.bg_color),
            ("bg-colors-json", &self.bg_colors_json),
            ("font-sizes-json", &self.font_sizes_json),
            ("h-align", &self.h_align),
            ("h-aligns-json", &self.h_aligns_json),
            ("v-align", &self.v_align),
            ("v-aligns-json", &self.v_aligns_json),
            ("font-color", &self.font_color),
            ("font-colors-json", &self.font_colors_json),
            ("font-weight", &self.font_weight),
            ("font-weights-json", &self.font_weights_json),
            ("word-wrap", &self.word_wrap),
            ("number-format", &self.number_format),
            ("font-style", &self.font_style),
            ("font-line", &self.font_line),
            ("font-family", &self.font_family),
            ("border-styles-json", &self.border_styles_json),
        ];
        for (k, v) in pairs {
            if let Some(s) = v {
                m.insert(k.into(), json!(s));
            }
        }
        if let Some(n) = self.font_size {
            m.insert("font-size".into(), json!(n));
        }
        m
    }

    /// dws `readStyleSpecFromFlags`（未设置 = 空 / 0）。
    fn to_spec(&self) -> b::StyleSpec {
        let s = |v: &Option<String>| v.clone().unwrap_or_default();
        b::StyleSpec {
            bg_color: s(&self.bg_color),
            bg_colors_json: s(&self.bg_colors_json),
            font_size: self.font_size.unwrap_or(0),
            font_sizes_json: s(&self.font_sizes_json),
            h_align: s(&self.h_align),
            h_aligns_json: s(&self.h_aligns_json),
            v_align: s(&self.v_align),
            v_aligns_json: s(&self.v_aligns_json),
            font_color: s(&self.font_color),
            font_colors_json: s(&self.font_colors_json),
            font_weight: s(&self.font_weight),
            font_weights_json: s(&self.font_weights_json),
            word_wrap: s(&self.word_wrap),
            number_format: s(&self.number_format),
            font_style: s(&self.font_style),
            font_line: s(&self.font_line),
            font_family: s(&self.font_family),
            border_styles_json: s(&self.border_styles_json),
        }
    }

    fn changed_flags(&self) -> Vec<String> {
        let mut keys: Vec<String> = self.to_input().keys().map(|k| format!("--{k}")).collect();
        keys.sort_by_key(|k| b::STYLE_FLAGS.iter().position(|f| format!("--{f}") == *k));
        keys
    }
}

/// `set_range_style` 选项（`sheet range set-style`）。
#[derive(Debug, Clone, Default)]
pub struct SheetSetStyleOptions {
    /// 表格文档 ID 或 URL（必填）
    pub node: String,
    /// 工作表 ID 或名称（必填）
    pub sheet_id: String,
    /// 目标区域，如 `A1:B3`（必填；最多 1000 行、30000 格）
    pub range: String,
    /// 样式参数（至少一个）
    pub style: SheetStyle,
}

/// `batch_set_range_styles` 选项（`sheet range batch-set-style`）。`ranges` 与 `batch` 二选一。
#[derive(Debug, Clone, Default)]
pub struct SheetBatchSetStyleOptions {
    /// 表格文档 ID 或 URL（必填）
    pub node: String,
    /// 区域 JSON 字符串数组，每项须带工作表前缀，最多 20 项，如 `["Sheet1!A1:B2"]`；同一组样式应用到所有区域
    pub ranges: Option<String>,
    /// 批次配置 JSON 文件路径（相对 cwd），最多 20 项；每项 `{sheetId, range, bgColor, fontSize, ...}`
    pub batch: Option<String>,
    /// 样式参数（仅 `ranges` 模式）
    pub style: SheetStyle,
    /// 遇到失败继续执行其余项（默认整批回滚）
    pub continue_on_error: bool,
}

/// `find_cells` 选项（`sheet find`）。
#[derive(Debug, Clone, Default)]
pub struct SheetFindOptions {
    /// 表格文档 ID 或 URL（必填）
    pub node: String,
    /// 工作表 ID 或名称（必填）
    pub sheet_id: String,
    /// 搜索文本（必填）
    pub query: String,
    /// 搜索范围 A1
    pub range: Option<String>,
    /// 区分大小写（默认 true）
    pub match_case: Option<bool>,
    /// 精确匹配整个单元格
    pub match_entire_cell: bool,
    /// 正则搜索
    pub use_regexp: bool,
    /// 搜索公式文本
    pub match_formula: bool,
    /// 包含隐藏单元格
    pub include_hidden: bool,
}

/// `replace_text` 选项（`sheet replace`）。
#[derive(Debug, Clone, Default)]
pub struct SheetReplaceOptions {
    /// 表格文档 ID 或 URL（必填）
    pub node: String,
    /// 工作表 ID 或名称（必填）
    pub sheet_id: String,
    /// 查找文本（必填）
    pub find: String,
    /// 替换文本（可为空字符串表示删除）
    pub replacement: String,
    /// 替换范围 A1
    pub range: Option<String>,
    /// 区分大小写（默认 false）
    pub match_case: bool,
    /// 完整单元格匹配
    pub match_entire_cell: bool,
    /// 正则匹配
    pub use_regexp: bool,
    /// 在公式文本中查找替换
    pub match_formula: bool,
    /// 包含隐藏行 / 列
    pub include_hidden: bool,
}

/// `put_csv` 选项（`sheet csv-put`）。
#[derive(Debug, Clone, Default)]
pub struct SheetCsvPutOptions {
    /// 表格文档 ID 或 URL（必填）
    pub node: String,
    /// 工作表 ID 或名称（必填）
    pub sheet_id: String,
    /// CSV 文本，或 `@文件路径`（相对 cwd）（必填）
    pub csv: String,
    /// 起始单元格 A1（必填）
    pub start_cell: String,
    /// 允许覆盖已有数据（`Some` 时发送）
    pub allow_overwrite: Option<bool>,
    /// 自动推断数字 / 日期 / 布尔（`Some` 时发送；false 按文本写入）
    pub auto_convert: Option<bool>,
}

/// `get_csv` 选项（`sheet csv-get`）。
#[derive(Debug, Clone, Default)]
pub struct SheetCsvGetOptions {
    /// 表格文档 ID 或 URL（必填）
    pub node: String,
    /// 工作表 ID 或名称
    pub sheet_id: Option<String>,
    /// 读取范围 A1（不传则全部非空数据）
    pub range: Option<String>,
    /// 取值模式：formatted_value / raw_value / formula
    pub value_render_option: Option<String>,
    /// CSV 最大字符数（服务端默认 200000）
    pub max_chars: Option<i64>,
}

/// `move_dimension` 选项（`sheet move-dimension`）。
#[derive(Debug, Clone, Default)]
pub struct SheetMoveDimensionOptions {
    /// 表格文档 ID 或 URL
    pub node: String,
    /// 工作表 ID 或名称
    pub sheet_id: String,
    /// ROWS / COLUMNS（也接受 ROW / COLUMN）（必填）
    pub dimension: String,
    /// 源起始位置 A1（行号或列字母）（必填）
    pub start_index: String,
    /// 源结束位置 A1（必填）
    pub end_index: String,
    /// 目标位置 A1（必填）
    pub destination_index: String,
}

/// `update_dimension` 选项（`sheet update-dimension`）。
#[derive(Debug, Clone, Default)]
pub struct SheetUpdateDimensionOptions {
    /// 表格文档 ID 或 URL（必填）
    pub node: String,
    /// 工作表 ID 或名称（必填）
    pub sheet_id: String,
    /// ROWS / COLUMNS（必填）
    pub dimension: String,
    /// 起始位置 A1：ROWS 为行号如 "3"，COLUMNS 为列字母如 "A"（必填）
    pub start_index: String,
    /// 数量，正整数字符串，最大 5000（必填）
    pub length: String,
    /// 是否隐藏
    pub hidden: Option<bool>,
    /// 行高 / 列宽像素（非负）
    pub pixel_size: Option<i64>,
    /// 尺寸模式：pixel / standard / auto（auto 仅 ROWS）
    pub size_type: Option<String>,
}

/// `set_dropdown` 选项（`sheet set-dropdown`）。`options` 与 `source_range` 二选一。
#[derive(Debug, Clone, Default)]
pub struct SheetSetDropdownOptions {
    /// 表格文档 ID 或 URL（必填）
    pub node: String,
    /// 工作表 ID 或名称（必填）
    pub sheet_id: String,
    /// 目标范围 A1（必填）
    pub range: String,
    /// Inline 选项 JSON 数组，如 `[{"value":"选项1","color":"#ff0000"}]`（value 不能含英文逗号）
    pub options: Option<String>,
    /// SourceRange 来源工作表 ID（与 source_range 同时提供）
    pub source_sheet_id: Option<String>,
    /// SourceRange 来源区域（不含工作表前缀，如 `T1:T3`）
    pub source_range: Option<String>,
    /// 允许多选
    pub multi_select: bool,
}

/* ------------------------------------------------------------------ */
/* 工具                                                                */
/* ------------------------------------------------------------------ */

fn with_node(mut a: Obj, node: &str) -> Value {
    a.insert("nodeId".into(), json!(node));
    Value::Object(a)
}

fn obj(pairs: Vec<(&str, Value)>) -> Obj {
    pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

/// dws `normalizeSheetInfoCoordinatesForAgent`。
fn normalize_sheet_info(m: &mut Map<String, Value>) {
    let nn = |v: Option<&Value>| -> Option<i64> {
        let v = v?;
        let f = v.as_f64()?;
        (f >= 0.0 && f.fract() == 0.0).then_some(f as i64)
    };
    let from_obj = m.get("nonEmptyRange").and_then(Value::as_object).and_then(|r| {
        let range = r.get("range")?.as_str()?;
        let last_cell = r.get("lastCell")?.as_str()?;
        let last_row = nn(r.get("lastRow"))?;
        let last_col = r.get("lastColumn")?.as_str()?;
        Some(json!({ "range": range, "lastCell": last_cell, "lastRow": last_row, "lastColumn": last_col }))
    });
    let v = from_obj.or_else(|| {
        let row = nn(m.get("lastNonEmptyRow"))?;
        let col = nn(m.get("lastNonEmptyColumn"))?;
        let letter = column_letter(col);
        let cell = format!("{letter}{}", row + 1);
        Some(json!({ "range": format!("A1:{cell}"), "lastCell": cell, "lastRow": row + 1, "lastColumn": letter }))
    });
    m.insert("nonEmptyRange".into(), v.unwrap_or(Value::Null));
    for k in [
        "lastNonEmptyRow",
        "lastNonEmptyColumn",
        "lastNonEmptyIndexBase",
        "lastNonEmptyRowNumber",
        "lastNonEmptyColumnLetter",
        "nonEmptyRangeA1",
    ] {
        m.remove(k);
    }
}

/// dws `sheetColumnLetterFromZeroBased`。
pub(crate) fn column_letter(index: i64) -> String {
    if index < 0 {
        return String::new();
    }
    let mut i = index + 1;
    let mut out = Vec::new();
    while i > 0 {
        i -= 1;
        out.push(b'A' + (i % 26) as u8);
        i /= 26;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

fn all_null(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Object(m) => m.values().all(Value::is_null),
        _ => false,
    }
}

/// dws `callMCPToolCellInfos` 的清理：去掉空的 dataValidation / hyperlink
///（与 dws 一致，只有带 dataValidation 键的单元格才会检查 hyperlink）。
fn clean_cell_infos(v: &mut Value) {
    let Some(rows) = v.get_mut("cells").and_then(Value::as_array_mut) else {
        return;
    };
    for row in rows {
        let Some(r) = row.as_array_mut() else {
            continue;
        };
        for cell in r {
            let Some(c) = cell.as_object_mut() else {
                continue;
            };
            let Some(dv) = c.get("dataValidation") else {
                continue;
            };
            if all_null(dv) {
                c.remove("dataValidation");
            }
            if c.get("hyperlink").is_some_and(all_null) {
                c.remove("hyperlink");
            }
        }
    }
}

fn parse_positive_length(raw: &str) -> DtResult<i64> {
    match raw.parse::<i64>() {
        Ok(n) if n >= 1 => {
            if n > 5000 {
                Err(verr(format!("--length 最大为 5000，当前值: {n}")))
            } else {
                Ok(n)
            }
        }
        _ => Err(verr(format!(
            "--length 必须为正整数（>= 1），当前值: {raw}"
        ))),
    }
}

fn dimension_strict(d: &str) -> DtResult<()> {
    if d != "ROWS" && d != "COLUMNS" {
        return Err(verr(format!(
            "--dimension 必须为 ROWS 或 COLUMNS，当前值: {d}"
        )));
    }
    Ok(())
}

fn parse_json<T: serde::de::DeserializeOwned>(raw: &str, flag: &str) -> DtResult<T> {
    serde_json::from_str(raw).map_err(|e| verr(format!("--{flag} JSON 解析失败: {e}")))
}

impl crate::products::SheetApi<'_> {
    /* ---------------- 工作簿 / 工作表 ---------------- */

    /// 新建在线电子表格文档（dws `sheet create`）。写操作。
    ///
    /// `create_workspace_sheet {name, folderId?, workspaceId?}`。
    pub async fn create_spreadsheet(
        &self,
        name: &str,
        folder: Option<&str>,
        workspace: Option<&str>,
    ) -> ApiResult {
        let args = req(name, "name").map(|n| {
            let mut a = obj(vec![("name", json!(n))]);
            if let Some(f) = folder.filter(|s| !s.is_empty()) {
                a.insert("folderId".into(), json!(f));
            }
            if let Some(w) = workspace.filter(|s| !s.is_empty()) {
                a.insert("workspaceId".into(), json!(w));
            }
            Value::Object(a)
        });
        self.sheet_write("sheet.create", "create_workspace_sheet", args)
            .await
    }

    /// 列出工作表（dws `sheet list`）。`get_all_sheets {nodeId}`，返回原始数据。
    pub async fn list_sheets_atomic(&self, node: &str) -> ApiResult {
        let a = req(node, "node").map(|n| json!({ "nodeId": n }));
        self.sheet_read_raw("get_all_sheets", a).await
    }

    /// 获取工作表信息（dws `sheet info`）。
    ///
    /// `get_sheet {nodeId, sheetId?, include?}`；把服务端的 lastNonEmpty* 字段统一成
    /// `nonEmptyRange:{range, lastCell, lastRow, lastColumn}`（无法得出时为 null）。
    pub async fn get_sheet_info(&self, o: SheetInfoOptions) -> ApiResult {
        let tool = "get_sheet";
        if let Err(e) = req(&o.node, "node") {
            return fail(P, tool, e);
        }
        let mut a = obj(vec![("nodeId", json!(o.node))]);
        if let Some(s) = opt(&o.sheet_id) {
            a.insert("sheetId".into(), json!(s));
        }
        let inc = crate::products::oa::common::clean_list(&o.include);
        if !inc.is_empty() {
            a.insert("include".into(), json!(inc));
        }
        let r = self.read(P, tool, Value::Object(a)).await;
        if !r.ok {
            return r;
        }
        let err = |m: &str| {
            fail(
                P,
                tool,
                crate::dingtalk::DtError::api(m).with_code("MCP_TOOL_ERROR"),
            )
        };
        match r.data {
            Some(Value::Object(mut m)) if !m.is_empty() => {
                normalize_sheet_info(&mut m);
                done(P, tool, Value::Object(m))
            }
            Some(Value::Object(_)) | None => err("get_sheet returned an empty response"),
            Some(Value::Null) => err("get_sheet returned a null response"),
            Some(_) => err("get_sheet returned a non-object response"),
        }
    }

    /// 新建工作表（dws `sheet new`）。写操作。`create_sheet {name, nodeId}`。
    pub async fn create_sheet(&self, node: &str, name: &str) -> ApiResult {
        let args = req(node, "node").and_then(|_| {
            let mut i = Obj::new();
            i.insert("name".into(), json!(name));
            b::create_sheet(&i).map(|a| with_node(a, node))
        });
        self.sheet_write("sheet.new", "create_sheet", args).await
    }

    /// 更新工作表属性（dws `sheet update`）。写操作。
    ///
    /// `update_sheet {sheetId, title?, index?, hidden?, frozenRowCount?, frozenColumnCount?, tabColor?, nodeId}`。
    pub async fn update_sheet(&self, o: SheetUpdateOptions) -> ApiResult {
        let args = (|| {
            req(&o.node, "node")?;
            if o.name.is_none()
                && o.index.is_none()
                && o.hidden.is_none()
                && o.frozen_row_count.is_none()
                && o.frozen_column_count.is_none()
                && o.tab_color.is_none()
            {
                return Err(verr("--name、--index、--hidden、--frozen-row-count、--frozen-column-count、--tab-color 至少必须提供一个"));
            }
            let mut i = Obj::new();
            i.insert("sheet-id".into(), json!(o.sheet_id));
            if let Some(n) = &o.name {
                i.insert("title".into(), json!(n));
            }
            for (v, k) in [
                (o.index, "index"),
                (o.frozen_row_count, "frozen-row-count"),
                (o.frozen_column_count, "frozen-column-count"),
            ] {
                if let Some(n) = v {
                    if n < 0 {
                        return Err(verr(format!("--{k} 不能为负数，当前值: {n}")));
                    }
                    i.insert(k.into(), json!(n));
                }
            }
            if let Some(h) = o.hidden {
                i.insert("hidden".into(), json!(h));
            }
            if let Some(c) = &o.tab_color {
                i.insert("tab-color".into(), json!(c));
            }
            b::update_sheet(&i, false).map(|a| with_node(a, &o.node))
        })();
        self.sheet_write("sheet.update", "update_sheet", args).await
    }

    /// 复制工作表（dws `sheet copy`）。写操作。`copy_sheet {nodeId, sheetId, title?, index?}`。
    pub async fn copy_sheet(
        &self,
        node: &str,
        sheet_id: &str,
        name: Option<&str>,
        index: Option<i64>,
    ) -> ApiResult {
        let args = (|| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            let mut a = obj(vec![("nodeId", json!(node)), ("sheetId", json!(sheet_id))]);
            if let Some(n) = name {
                a.insert("title".into(), json!(n));
            }
            if let Some(i) = index {
                if i < 0 {
                    return Err(verr(format!("--index 不能为负数，当前值: {i}")));
                }
                a.insert("index".into(), json!(i));
            }
            Ok(Value::Object(a))
        })();
        self.sheet_write("sheet.copy", "copy_sheet", args).await
    }

    /// 删除工作表（dws `sheet delete-sheet`）。高危写操作。`delete_sheet {sheetId, nodeId}`。
    pub async fn delete_sheet(&self, node: &str, sheet_id: &str) -> ApiResult {
        let args = req(node, "node").and_then(|_| {
            b::sheet_id_only(&obj(vec![("sheet-id", json!(sheet_id))])).map(|a| with_node(a, node))
        });
        self.sheet_write("sheet.delete_sheet", "delete_sheet", args)
            .await
    }

    async fn sheet_gridline(&self, node: &str, sheet_id: &str, vis: &str) -> ApiResult {
        let args = (|| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            b::gridline(&obj(vec![("sheet-id", json!(sheet_id))]), vis).map(|a| with_node(a, node))
        })();
        self.sheet_write("sheet.gridline", "set_gridline_visibility", args)
            .await
    }

    /// 显示网格线（dws `sheet show-gridline`）。写操作。`set_gridline_visibility {sheetId, visibility:"visible", nodeId}`。
    pub async fn show_gridline(&self, node: &str, sheet_id: &str) -> ApiResult {
        self.sheet_gridline(node, sheet_id, "visible").await
    }

    /// 隐藏网格线（dws `sheet hide-gridline`）。写操作。`set_gridline_visibility {sheetId, visibility:"hidden", nodeId}`。
    pub async fn hide_gridline(&self, node: &str, sheet_id: &str) -> ApiResult {
        self.sheet_gridline(node, sheet_id, "hidden").await
    }

    /* ---------------- 区域 ---------------- */

    /// 读取区域单元格（dws `sheet range read`）。返回服务端原始数据（可能被截断，见 hasMore），
    /// 去掉全空的 dataValidation / hyperlink。严格读取请用 [`Self::read_range_strict`]。
    pub async fn read_range(&self, o: super::SheetReadOptions) -> ApiResult {
        let tool = "get_cell_infos";
        if let Err(e) = req(&o.node, "node") {
            return fail(P, tool, e);
        }
        let mut a = obj(vec![("nodeId", json!(o.node))]);
        for (k, v) in [
            ("sheetId", &o.sheet_id),
            ("range", &o.range),
            ("valueRenderOption", &o.value_render_option),
        ] {
            if let Some(s) = opt(v) {
                a.insert(k.into(), json!(s));
            }
        }
        let mut r = self.read(P, tool, Value::Object(a)).await;
        if let Some(d) = r.data.as_mut() {
            clean_cell_infos(d);
        }
        r
    }

    /// 写入区域单元格（dws `sheet range update`）。写操作。
    ///
    /// `values` 为二维 JSON 数组，每格是 `{type:"text",text}`、`{type:"richText",texts:[...]}`、
    /// `{dataValidation}`、`{cellStyles}`、`{hyperlink}` 或 `{}`（保留原值）。
    /// `set_cell_range {nodeId, sheetId, rangeAddress, cells}`。
    pub async fn update_range(
        &self,
        node: &str,
        sheet_id: &str,
        range: &str,
        values: &str,
    ) -> ApiResult {
        let args = (|| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            req(range, "range")?;
            req(values, "values")?;
            let cells = b::parse_update_values(values)?;
            Ok(
                json!({ "nodeId": node, "sheetId": sheet_id, "rangeAddress": range, "cells": cells }),
            )
        })();
        self.sheet_write("sheet.range_update", "set_cell_range", args)
            .await
    }

    /// 清除区域（dws `sheet range clear`）。写操作。`clear_range {nodeId, sheetId, range, type?}`
    ///（type：content 默认 / format / all）。
    pub async fn clear_range(
        &self,
        node: &str,
        sheet_id: &str,
        range: &str,
        clear_type: Option<&str>,
    ) -> ApiResult {
        let args = (|| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            req(range, "range")?;
            let mut a = obj(vec![
                ("nodeId", json!(node)),
                ("sheetId", json!(sheet_id)),
                ("range", json!(range)),
            ]);
            if let Some(t) = clear_type.filter(|s| !s.is_empty()) {
                a.insert("type".into(), json!(t));
            }
            Ok(Value::Object(a))
        })();
        self.sheet_write("sheet.range_clear", "clear_range", args)
            .await
    }

    /// 区域排序（dws `sheet range sort`）。写操作。
    ///
    /// `sort_keys` 为 JSON 数组（如 `[{"column":"A","ascending":true}]`）。
    /// `sort_range {sheetId, range, sortKeys, hasHeader?, nodeId}`（has_header=true 时才发送）。
    pub async fn sort_range(
        &self,
        node: &str,
        sheet_id: &str,
        range: &str,
        sort_keys: &str,
        has_header: bool,
    ) -> ApiResult {
        let args = (|| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            req(range, "range")?;
            req(sort_keys, "sort-keys")?;
            let keys: Vec<Value> = parse_json(sort_keys, "sort-keys")?;
            let mut i = obj(vec![
                ("sheet-id", json!(sheet_id)),
                ("range", json!(range)),
                ("sort-keys", Value::Array(keys)),
            ]);
            if has_header {
                i.insert("has-header".into(), json!(true));
            }
            b::sort_range(&i).map(|a| with_node(a, node))
        })();
        self.sheet_write("sheet.range_sort", "sort_range", args)
            .await
    }

    /// 自动填充（dws `sheet range fill`）。写操作。
    /// `fill_range {nodeId, sheetId, sourceRange, destinationRange, fillType?}`（copy / onlystyle / withoutstyle）。
    pub async fn fill_range(
        &self,
        node: &str,
        sheet_id: &str,
        source_range: &str,
        target_range: &str,
        fill_type: Option<&str>,
    ) -> ApiResult {
        let args = (|| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            req(source_range, "source-range")?;
            req(target_range, "target-range")?;
            let mut a = obj(vec![
                ("nodeId", json!(node)),
                ("sheetId", json!(sheet_id)),
                ("sourceRange", json!(source_range)),
                ("destinationRange", json!(target_range)),
            ]);
            if let Some(t) = fill_type.filter(|s| !s.is_empty()) {
                a.insert("fillType".into(), json!(t));
            }
            Ok(Value::Object(a))
        })();
        self.sheet_write("sheet.range_fill", "fill_range", args)
            .await
    }

    /// 复制区域（dws `sheet range copy-to`）。写操作。
    /// `copy_range {nodeId, sheetId, sourceRange, destinationRange, targetSheetId?, pasteType?}`。
    pub async fn copy_range(&self, o: SheetRangeTransferOptions) -> ApiResult {
        let args = (|| {
            req(&o.node, "node")?;
            req(&o.sheet_id, "sheet-id")?;
            req(&o.source_range, "source-range")?;
            req(&o.target_range, "target-range")?;
            let mut a = obj(vec![
                ("nodeId", json!(o.node)),
                ("sheetId", json!(o.sheet_id)),
                ("sourceRange", json!(o.source_range)),
                ("destinationRange", json!(o.target_range)),
            ]);
            if let Some(t) = opt(&o.target_sheet_id) {
                a.insert("targetSheetId".into(), json!(t));
            }
            if let Some(t) = opt(&o.paste_type) {
                a.insert("pasteType".into(), json!(t));
            }
            Ok(Value::Object(a))
        })();
        self.sheet_write("sheet.range_copy_to", "copy_range", args)
            .await
    }

    /// 移动区域（dws `sheet range move-to`）。写操作。
    /// `move_range {sheetId, sourceRange, destinationRange, targetSheetId?, nodeId}`（paste_type 不使用）。
    pub async fn move_range(&self, o: SheetRangeTransferOptions) -> ApiResult {
        let args = (|| {
            req(&o.node, "node")?;
            req(&o.sheet_id, "sheet-id")?;
            req(&o.source_range, "source-range")?;
            req(&o.target_range, "target-range")?;
            let mut i = obj(vec![
                ("sheet-id", json!(o.sheet_id)),
                ("source-range", json!(o.source_range)),
                ("target-range", json!(o.target_range)),
            ]);
            if let Some(t) = opt(&o.target_sheet_id) {
                i.insert("target-sheet-id".into(), json!(t));
            }
            b::move_range(&i).map(|a| with_node(a, &o.node))
        })();
        self.sheet_write("sheet.range_move_to", "move_range", args)
            .await
    }

    /// 设置区域样式（dws `sheet range set-style`）。写操作。
    ///
    /// 按区域展开成 cells（每格 `{cellStyles, borderStyles?}`）后 `set_cell_range {sheetId, rangeAddress, cells, nodeId}`。
    pub async fn set_range_style(&self, o: SheetSetStyleOptions) -> ApiResult {
        let args = (|| {
            req(&o.node, "node")?;
            req(&o.sheet_id, "sheet-id")?;
            req(&o.range, "range")?;
            let mut i = o.style.to_input();
            i.insert("sheet-id".into(), json!(o.sheet_id));
            i.insert("range".into(), json!(o.range));
            b::set_style(&i).map(|a| with_node(a, &o.node))
        })();
        self.sheet_write("sheet.range_set_style", "set_cell_range", args)
            .await
    }

    /// 批量设置多个区域样式（dws `sheet range batch-set-style`）。写操作。
    ///
    /// 展开成多个 `set_cell_range` 子操作，一次 `batch_update {nodeId, operationsJson, continueOnError?}`；
    /// 最多 20 个区域、累计 200000 格。
    pub async fn batch_set_range_styles(&self, o: SheetBatchSetStyleOptions) -> ApiResult {
        let args = (|| {
            req(&o.node, "node")?;
            let ranges = opt(&o.ranges);
            let batch = opt(&o.batch);
            match (ranges, batch) {
                (None, None) => return Err(verr("--ranges 与 --batch 至少提供一个")),
                (Some(_), Some(_)) => return Err(verr("--ranges 与 --batch 二选一，不能同时指定")),
                _ => {}
            }
            let mut total: i64 = 0;
            let mut add = |rows: i64, cols: i64| -> DtResult<()> {
                total += rows * cols;
                if total > 200_000 {
                    return Err(verr(format!("所有区域累计展开 {total} 个单元格，超过 200000 的安全上限；请减少区域数量或缩小区域范围")));
                }
                Ok(())
            };
            let mut ops = Vec::new();
            if let Some(rs) = ranges {
                let list: Vec<String> = serde_json::from_str(rs).map_err(|e| {
                    verr(format!("--ranges JSON 解析失败: {e}\n  hint: --ranges 必须是 JSON 字符串数组，如 '[\"Sheet1!A1:B3\"]'"))
                })?;
                if list.is_empty() {
                    return Err(verr("--ranges 不能为空数组"));
                }
                if list.len() > 20 {
                    return Err(verr(format!(
                        "--ranges 最多 20 项，当前 {} 项；请拆成多次调用",
                        list.len()
                    )));
                }
                let spec = o.style.to_spec();
                for (i, rng) in list.iter().enumerate() {
                    let (s, r) = b::split_sheet_prefixed(rng, i)?;
                    let (rows, cols) = b::parse_a1_range(&r).map_err(|e| {
                        verr(format!("--ranges[{i}] ({rng:?}) 解析失败: {}", e.message))
                    })?;
                    add(rows, cols)
                        .map_err(|e| verr(format!("--ranges[{i}] ({rng:?}): {}", e.message)))?;
                    let cells = b::build_style_cells(&spec, rows, cols)
                        .map_err(|e| verr(format!("--ranges[{i}] ({rng:?}): {}", e.message)))?;
                    ops.push(json!({ "toolName": "set_cell_range", "input": { "sheetId": s, "rangeAddress": r, "cells": cells } }));
                }
            } else if let Some(path) = batch {
                let used = o.style.changed_flags();
                if !used.is_empty() {
                    return Err(verr(format!(
                        "--batch 模式下样式来自配置文件，{} 不会生效；请把样式写进配置文件，或改用 --ranges",
                        used.join(" / ")
                    )));
                }
                let p = files::safe_input_path(&self.options().cwd, path)?;
                let text = std::fs::read_to_string(&p)
                    .map_err(|e| verr(format!("读取 --batch 文件失败: {e}")))?;
                let items: Vec<Value> = serde_json::from_str(&text)
                    .map_err(|e| verr(format!("--batch JSON 解析失败: {e}")))?;
                if items.is_empty() {
                    return Err(verr("--batch 配置为空"));
                }
                let n = items.len();
                if n > 20 {
                    return Err(verr(format!(
                        "--batch 最多 20 条，当前 {n} 条；请拆成多次调用"
                    )));
                }
                let mut parsed = Vec::with_capacity(n);
                for it in &items {
                    parsed.push(
                        b::style_item_from_json(it)
                            .map_err(|e| verr(format!("--batch JSON 解析失败: {}", e.message)))?,
                    );
                }
                for (i, (sid, range, spec)) in parsed.into_iter().enumerate() {
                    if sid.trim().is_empty() || range.trim().is_empty() {
                        return Err(verr(format!(
                            "--batch 第 {}/{n} 条缺少 sheetId 或 range",
                            i + 1
                        )));
                    }
                    let (rows, cols) = b::parse_a1_range(&range).map_err(|e| {
                        verr(format!(
                            "--batch 第 {}/{n} 条 range 解析失败: {}",
                            i + 1,
                            e.message
                        ))
                    })?;
                    add(rows, cols)
                        .map_err(|e| verr(format!("--batch 第 {}/{n} 条: {}", i + 1, e.message)))?;
                    let cells = b::build_style_cells(&spec, rows, cols).map_err(|e| {
                        verr(format!(
                            "--batch 第 {}/{n} 条样式校验失败: {}",
                            i + 1,
                            e.message
                        ))
                    })?;
                    ops.push(json!({ "toolName": "set_cell_range", "input": { "sheetId": sid, "rangeAddress": range, "cells": cells } }));
                }
            }
            Ok(b::batch_update_args(&o.node, &ops, o.continue_on_error))
        })();
        self.sheet_write("sheet.range_batch_set_style", "batch_update", args)
            .await
    }

    /// 批量清除多个区域（dws `sheet range batch-clear`）。写操作。
    ///
    /// `ranges` 为 JSON 字符串数组，每项带工作表前缀（如 `["Sheet1!A1:B3"]`）；`clear_type` 默认 content。
    /// 展开成 `clear_range` 子操作后 `batch_update {nodeId, operationsJson}`。
    pub async fn batch_clear_ranges(
        &self,
        node: &str,
        ranges: &str,
        clear_type: Option<&str>,
    ) -> ApiResult {
        let args = (|| {
            req(node, "node")?;
            req(ranges, "ranges")?;
            let list: Vec<String> = serde_json::from_str(ranges).map_err(|e| {
                verr(format!("--ranges JSON 解析失败: {e}\n  hint: --ranges 必须是 JSON 字符串数组，如 '[\"Sheet1!A1:B3\"]'"))
            })?;
            if list.is_empty() {
                return Err(verr("--ranges 不能为空数组"));
            }
            let t = clear_type.filter(|s| !s.is_empty()).unwrap_or("content");
            let mut ops = Vec::new();
            for (i, rng) in list.iter().enumerate() {
                let (s, r) = b::split_sheet_prefixed(rng, i)?;
                ops.push(json!({ "toolName": "clear_range", "input": { "sheetId": s, "range": r, "type": t } }));
            }
            Ok(b::batch_update_args(node, &ops, false))
        })();
        self.sheet_write("sheet.range_batch_clear", "batch_update", args)
            .await
    }

    /// 批量执行多个子操作（dws `sheet batch-update`）。写操作。
    ///
    /// `operations` 为 JSON 数组，每项 `{toolName:<CLI 命令名，如 "range clear"、"merge-cells"、"update">,
    /// input:{kebab-case 参数，如 "sheet-id"}}`；逐项按单命令的同一套规则翻译成 MCP 工具与参数，再
    /// `batch_update {nodeId, operationsJson, continueOnError?}`。默认严格事务。
    pub async fn batch_update(
        &self,
        node: &str,
        operations: &str,
        continue_on_error: bool,
    ) -> ApiResult {
        let args = (|| {
            req(node, "node")?;
            req(operations, "operations")?;
            let ops: Vec<Value> = serde_json::from_str(operations).map_err(|e| {
                verr(format!(
                    "--operations JSON 解析失败: {e}\n  hint: --operations 必须是 JSON 数组"
                ))
            })?;
            if ops.is_empty() {
                return Err(verr("--operations 不能为空数组"));
            }
            let mut out = Vec::with_capacity(ops.len());
            for (i, op) in ops.iter().enumerate() {
                let m = op.as_object().ok_or_else(|| {
                    verr(format!("operations[{i}] 不是 object: {}", b::go_fmt(op)))
                })?;
                out.push(
                    b::translate_op(m)
                        .map_err(|e| verr(format!("operations[{i}] 翻译失败: {}", e.message)))?,
                );
            }
            Ok(b::batch_update_args(node, &out, continue_on_error))
        })();
        self.sheet_write("sheet.batch_update", "batch_update", args)
            .await
    }

    /* ---------------- 数据 ---------------- */

    /// 查找单元格（dws `sheet find`）。
    /// `find_cells {nodeId, sheetId, text, range?, matchCase, matchEntireCell, useRegExp, matchFormulaText, includeHidden}`。
    pub async fn find_cells(&self, o: SheetFindOptions) -> ApiResult {
        let args = (|| {
            req(&o.node, "node")?;
            req(&o.sheet_id, "sheet-id")?;
            req(&o.query, "query")?;
            let mut a = obj(vec![
                ("nodeId", json!(o.node)),
                ("sheetId", json!(o.sheet_id)),
                ("text", json!(o.query)),
            ]);
            if let Some(r) = opt(&o.range) {
                a.insert("range".into(), json!(r));
            }
            a.insert("matchCase".into(), json!(o.match_case.unwrap_or(true)));
            a.insert("matchEntireCell".into(), json!(o.match_entire_cell));
            a.insert("useRegExp".into(), json!(o.use_regexp));
            a.insert("matchFormulaText".into(), json!(o.match_formula));
            a.insert("includeHidden".into(), json!(o.include_hidden));
            Ok(Value::Object(a))
        })();
        self.sheet_read_raw("find_cells", args).await
    }

    /// 查找并全部替换（dws `sheet replace`）。写操作。
    /// `replace_all {sheetId, text, replaceText, range?, matchCase, matchEntireCell, useRegExp, matchFormulaText, includeHidden, nodeId}`。
    pub async fn replace_text(&self, o: SheetReplaceOptions) -> ApiResult {
        let args = (|| {
            req(&o.node, "node")?;
            let mut i = obj(vec![
                ("sheet-id", json!(o.sheet_id)),
                ("find", json!(o.find)),
                ("replacement", json!(o.replacement)),
                ("match-case", json!(o.match_case)),
                ("match-entire-cell", json!(o.match_entire_cell)),
                ("use-regexp", json!(o.use_regexp)),
                ("match-formula", json!(o.match_formula)),
                ("include-hidden", json!(o.include_hidden)),
            ]);
            if let Some(r) = opt(&o.range) {
                i.insert("range".into(), json!(r));
            }
            b::replace(&i).map(|a| with_node(a, &o.node))
        })();
        self.sheet_write("sheet.replace", "replace_all", args).await
    }

    /// 在数据末尾追加行（dws `sheet append`）。写操作。`values` 为二维 JSON 数组。
    /// `append_rows {nodeId, sheetId, values}`。
    pub async fn append_rows(&self, node: &str, sheet_id: &str, values: &str) -> ApiResult {
        let args = (|| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            req(values, "values")?;
            let v: Vec<Vec<Value>> = parse_json(values, "values")?;
            Ok(json!({ "nodeId": node, "sheetId": sheet_id, "values": v }))
        })();
        self.sheet_write("sheet.append", "append_rows", args).await
    }

    /// 从 CSV 写入区域（dws `sheet csv-put`）。写操作。
    ///
    /// `csv` 可为 `@文件路径`；去掉 `\r` 和 UTF-8 BOM。
    /// `set_range_from_csv {nodeId, sheetId, csv, startCell, allowOverwrite?, autoConvert?}`。
    pub async fn put_csv(&self, o: SheetCsvPutOptions) -> ApiResult {
        let args = (|| {
            req(&o.node, "node")?;
            req(&o.sheet_id, "sheet-id")?;
            req(&o.csv, "csv")?;
            req(&o.start_cell, "start-cell")?;
            let text = read_at_file(&self.options().cwd, &o.csv, "csv", " CSV 文件")?;
            let mut a = obj(vec![
                ("nodeId", json!(o.node)),
                ("sheetId", json!(o.sheet_id)),
                ("csv", json!(b::normalize_csv(&text))),
                ("startCell", json!(o.start_cell)),
            ]);
            if let Some(v) = o.allow_overwrite {
                a.insert("allowOverwrite".into(), json!(v));
            }
            if let Some(v) = o.auto_convert {
                a.insert("autoConvert".into(), json!(v));
            }
            Ok(Value::Object(a))
        })();
        self.sheet_write("sheet.csv_put", "set_range_from_csv", args)
            .await
    }

    /// 以 CSV 读取区域（dws `sheet csv-get`）。
    /// `get_range_as_csv {nodeId, sheetId?, range?, valueRenderOption?, maxChars?}`。
    pub async fn get_csv(&self, o: SheetCsvGetOptions) -> ApiResult {
        let args = req(&o.node, "node").map(|_| {
            let mut a = obj(vec![("nodeId", json!(o.node))]);
            for (k, v) in [
                ("sheetId", &o.sheet_id),
                ("range", &o.range),
                ("valueRenderOption", &o.value_render_option),
            ] {
                if let Some(s) = opt(v) {
                    a.insert(k.into(), json!(s));
                }
            }
            if let Some(n) = o.max_chars {
                a.insert("maxChars".into(), json!(n));
            }
            Value::Object(a)
        });
        self.sheet_read_raw("get_range_as_csv", args).await
    }

    /* ---------------- 行列 / 合并 / 下拉 ---------------- */

    /// 插入行或列（dws `sheet insert-dimension`）。写操作。
    ///
    /// `dimension`：ROWS / COLUMNS；`position`：ROWS 为行号如 "3"，COLUMNS 为列字母如 "A"；
    /// `length`：正整数字符串，最大 5000。`insert_dimension {sheetId, dimension, position, length, nodeId}`。
    pub async fn insert_dimension(
        &self,
        node: &str,
        sheet_id: &str,
        dimension: &str,
        position: &str,
        length: &str,
    ) -> ApiResult {
        let args = (|| {
            for (v, f) in [
                (node, "node"),
                (sheet_id, "sheet-id"),
                (dimension, "dimension"),
                (position, "position"),
                (length, "length"),
            ] {
                req(v, f)?;
            }
            dimension_strict(dimension)?;
            let n = parse_positive_length(length)?;
            let i = obj(vec![
                ("sheet-id", json!(sheet_id)),
                ("dimension", json!(dimension)),
                ("position", json!(position)),
                ("length", json!(n)),
            ]);
            b::insert_dimension(&i).map(|a| with_node(a, node))
        })();
        self.sheet_write("sheet.insert_dimension", "insert_dimension", args)
            .await
    }

    /// 移动行或列（dws `sheet move-dimension`）。写操作。
    /// `move_dimension {nodeId, sheetId, dimension, startIndex, endIndex, destinationIndex}`（位置原样字符串）。
    pub async fn move_dimension(&self, o: SheetMoveDimensionOptions) -> ApiResult {
        let args = (|| {
            let dim = match o.dimension.as_str() {
                "ROW" => "ROWS",
                "COLUMN" => "COLUMNS",
                d => d,
            };
            if dim != "ROWS" && dim != "COLUMNS" {
                return Err(verr(format!(
                    "--dimension 必须为 ROWS 或 COLUMNS，当前值: {dim}。请使用 --help 查看参数说明"
                )));
            }
            for (v, f) in [
                (&o.start_index, "start-index"),
                (&o.end_index, "end-index"),
                (&o.destination_index, "destination-index"),
            ] {
                if v.is_empty() {
                    return Err(verr(format!(
                        "--{f} 为必填参数，请使用 --help 查看参数说明"
                    )));
                }
            }
            req(&o.node, "node")?;
            req(&o.sheet_id, "sheet-id")?;
            Ok(json!({
                "nodeId": o.node, "sheetId": o.sheet_id, "dimension": dim,
                "startIndex": o.start_index, "endIndex": o.end_index, "destinationIndex": o.destination_index,
            }))
        })();
        self.sheet_write("sheet.move_dimension", "move_dimension", args)
            .await
    }

    /// 在末尾追加行或列（dws `sheet add-dimension`）。写操作。`length` 1-5000。
    /// `add_dimension {nodeId, sheetId, dimension, length}`。
    pub async fn add_dimension(
        &self,
        node: &str,
        sheet_id: &str,
        dimension: &str,
        length: i64,
    ) -> ApiResult {
        let args = (|| {
            dimension_strict(dimension)?;
            if length < 1 {
                return Err(verr(format!(
                    "--length 必须为正整数（>= 1），当前值: {length}"
                )));
            }
            if length > 5000 {
                return Err(verr(format!("--length 最大为 5000，当前值: {length}")));
            }
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            Ok(
                json!({ "nodeId": node, "sheetId": sheet_id, "dimension": dimension, "length": length }),
            )
        })();
        self.sheet_write("sheet.add_dimension", "add_dimension", args)
            .await
    }

    /// 合并单元格（dws `sheet merge-cells`）。写操作。
    /// `merge_cells {nodeId, sheetId, rangeAddress, mergeType?}`（mergeAll 默认 / mergeRows / mergeColumns）。
    pub async fn merge_cells(
        &self,
        node: &str,
        sheet_id: &str,
        range: &str,
        merge_type: Option<&str>,
    ) -> ApiResult {
        let args = (|| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            req(range, "range")?;
            let mut a = obj(vec![
                ("nodeId", json!(node)),
                ("sheetId", json!(sheet_id)),
                ("rangeAddress", json!(range)),
            ]);
            if let Some(t) = merge_type.filter(|s| !s.is_empty()) {
                a.insert("mergeType".into(), json!(t));
            }
            Ok(Value::Object(a))
        })();
        self.sheet_write("sheet.merge_cells", "merge_cells", args)
            .await
    }

    /// 取消合并（dws `sheet unmerge-cells`）。写操作。`unmerge_range {nodeId, sheetId, rangeAddress}`。
    pub async fn unmerge_cells(&self, node: &str, sheet_id: &str, range: &str) -> ApiResult {
        let args = (|| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            req(range, "range")?;
            Ok(json!({ "nodeId": node, "sheetId": sheet_id, "rangeAddress": range }))
        })();
        self.sheet_write("sheet.unmerge_cells", "unmerge_range", args)
            .await
    }

    /// 删除行或列（dws `sheet delete-dimension`）。高危写操作。
    /// `delete_dimension {nodeId, sheetId, dimension, position, length}`。
    pub async fn delete_dimension(
        &self,
        node: &str,
        sheet_id: &str,
        dimension: &str,
        position: &str,
        length: &str,
    ) -> ApiResult {
        let args = (|| {
            for (v, f) in [
                (node, "node"),
                (sheet_id, "sheet-id"),
                (dimension, "dimension"),
                (position, "position"),
                (length, "length"),
            ] {
                req(v, f)?;
            }
            dimension_strict(dimension)?;
            let n = parse_positive_length(length)?;
            Ok(
                json!({ "nodeId": node, "sheetId": sheet_id, "dimension": dimension, "position": position, "length": n }),
            )
        })();
        self.sheet_write("sheet.delete_dimension", "delete_dimension", args)
            .await
    }

    /// 更新行高列宽或显隐（dws `sheet update-dimension`）。写操作。
    /// `update_dimension {nodeId, sheetId, dimension, startIndex, length, hidden?, pixelSize?, sizeType?}`。
    pub async fn update_dimension(&self, o: SheetUpdateDimensionOptions) -> ApiResult {
        let args = (|| {
            for (v, f) in [
                (&o.node, "node"),
                (&o.sheet_id, "sheet-id"),
                (&o.dimension, "dimension"),
                (&o.start_index, "start-index"),
                (&o.length, "length"),
            ] {
                req(v, f)?;
            }
            dimension_strict(&o.dimension)?;
            let n = parse_positive_length(&o.length)?;
            let st = o
                .size_type
                .clone()
                .unwrap_or_default()
                .trim()
                .to_lowercase();
            match st.as_str() {
                "" | "pixel" | "standard" => {}
                "auto" if o.dimension == "ROWS" => {}
                "auto" => {
                    return Err(verr(
                        "--size-type 对 COLUMNS 仅支持 pixel / standard（列宽不提供自适应）",
                    ))
                }
                other => {
                    let hint = if o.dimension == "ROWS" {
                        "pixel / standard / auto"
                    } else {
                        "pixel / standard"
                    };
                    return Err(verr(format!("--size-type 必须为 {hint}，当前值: {other}")));
                }
            }
            let drives = st == "standard" || st == "auto";
            if o.hidden.is_none() && o.pixel_size.is_none() && !drives {
                return Err(verr("--hidden 与 --pixel-size 至少必须提供一个（或用 --size-type standard/auto 让服务端决定尺寸）"));
            }
            if drives && o.pixel_size.is_some() {
                return Err(verr(format!("--size-type {st} 表示尺寸由服务端决定，不能同时指定 --pixel-size；要指定固定像素请用 --size-type pixel（或省略 --size-type）")));
            }
            if st == "pixel" && o.pixel_size.is_none() {
                return Err(verr("--size-type pixel 必须配合 --pixel-size 指定像素值；若本次只改显隐，请省略 --size-type"));
            }
            let mut a = obj(vec![
                ("nodeId", json!(o.node)),
                ("sheetId", json!(o.sheet_id)),
                ("dimension", json!(o.dimension)),
                ("startIndex", json!(o.start_index)),
                ("length", json!(n)),
            ]);
            if let Some(h) = o.hidden {
                a.insert("hidden".into(), json!(h));
            }
            if let Some(px) = o.pixel_size {
                if px < 0 {
                    return Err(verr(format!("--pixel-size 必须为非负整数，当前值: {px}")));
                }
                a.insert("pixelSize".into(), json!(px));
            }
            if !st.is_empty() {
                a.insert("sizeType".into(), json!(st));
            }
            Ok(Value::Object(a))
        })();
        self.sheet_write("sheet.update_dimension", "update_dimension", args)
            .await
    }

    /// 创建行 / 列分组（dws `sheet group-dimension`）。写操作。`range` 为整行 / 整列（如 "3:7"、"C:F"）；
    /// `group_state`：expand（默认）/ fold。`group_dimension {nodeId, sheetId, range, groupState}`。
    pub async fn group_dimension(
        &self,
        node: &str,
        sheet_id: &str,
        range: &str,
        group_state: Option<&str>,
    ) -> ApiResult {
        let args = (|| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            req(range, "range")?;
            let gs = match group_state.unwrap_or("") {
                "" | "expand" => "expand",
                "fold" => "fold",
                other => {
                    return Err(verr(format!(
                        "--group-state 必须为 expand 或 fold，当前值: {other}"
                    )))
                }
            };
            Ok(json!({ "nodeId": node, "sheetId": sheet_id, "range": range, "groupState": gs }))
        })();
        self.sheet_write("sheet.group_dimension", "group_dimension", args)
            .await
    }

    /// 取消行 / 列分组（dws `sheet ungroup-dimension`）。写操作。`ungroup_dimension {nodeId, sheetId, range}`。
    pub async fn ungroup_dimension(
        &self,
        node: &str,
        sheet_id: &str,
        range: &str,
    ) -> ApiResult {
        let args = (|| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            req(range, "range")?;
            Ok(json!({ "nodeId": node, "sheetId": sheet_id, "range": range }))
        })();
        self.sheet_write("sheet.ungroup_dimension", "ungroup_dimension", args)
            .await
    }

    /// 设置下拉列表（dws `sheet set-dropdown`）。写操作。
    /// `set_dropdown_lists {nodeId, sheetId, range, options? | sourceRange:{sheetId, a1Notation}, enableMultiSelect?}`。
    pub async fn set_dropdown(&self, o: SheetSetDropdownOptions) -> ApiResult {
        let args = (|| {
            req(&o.node, "node")?;
            req(&o.sheet_id, "sheet-id")?;
            req(&o.range, "range")?;
            let options = o.options.clone().unwrap_or_default();
            let ss = o.source_sheet_id.clone().unwrap_or_default();
            let sr = o.source_range.clone().unwrap_or_default();
            if options.is_empty() == sr.is_empty() {
                return Err(verr("--options 与 --source-range 必须且只能指定一个"));
            }
            if !sr.is_empty() && ss.is_empty() {
                return Err(verr("使用 --source-range 时必须同时指定 --source-sheet-id"));
            }
            if sr.is_empty() && !ss.is_empty() {
                return Err(verr("使用 --source-sheet-id 时必须同时指定 --source-range"));
            }
            let mut a = obj(vec![
                ("nodeId", json!(o.node)),
                ("sheetId", json!(o.sheet_id)),
                ("range", json!(o.range)),
            ]);
            if !options.is_empty() {
                let list: Vec<Map<String, Value>> = parse_json(&options, "options")?;
                if list.is_empty() {
                    return Err(verr("--options 至少包含 1 个选项"));
                }
                for (i, it) in list.iter().enumerate() {
                    let v = it.get("value").and_then(Value::as_str).unwrap_or_default();
                    if v.is_empty() {
                        return Err(verr(format!(
                            "--options[{i}] 缺少必填的 value 字段或 value 为空"
                        )));
                    }
                    if v.contains(',') {
                        return Err(verr(format!(
                            "--options[{i}].value 不能包含英文逗号: {v:?}"
                        )));
                    }
                }
                a.insert("options".into(), json!(list));
            } else {
                b::validate_dropdown_source(&ss, &sr)?;
                a.insert(
                    "sourceRange".into(),
                    json!({ "sheetId": ss, "a1Notation": sr }),
                );
            }
            if o.multi_select {
                a.insert("enableMultiSelect".into(), json!(true));
            }
            Ok(Value::Object(a))
        })();
        self.sheet_write("sheet.set_dropdown", "set_dropdown_lists", args)
            .await
    }

    /// 查询下拉列表（dws `sheet get-dropdown`）。`get_dropdown_lists {nodeId, sheetId, range}`。
    pub async fn get_dropdown(&self, node: &str, sheet_id: &str, range: &str) -> ApiResult {
        let args = (|| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            req(range, "range")?;
            Ok(json!({ "nodeId": node, "sheetId": sheet_id, "range": range }))
        })();
        self.sheet_read_raw("get_dropdown_lists", args).await
    }

    /// 删除下拉列表（dws `sheet delete-dropdown`）。高危写操作。`delete_dropdown_lists {nodeId, sheetId, range}`。
    pub async fn delete_dropdown(
        &self,
        node: &str,
        sheet_id: &str,
        range: &str,
    ) -> ApiResult {
        let args = (|| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            req(range, "range")?;
            Ok(json!({ "nodeId": node, "sheetId": sheet_id, "range": range }))
        })();
        self.sheet_write("sheet.delete_dropdown", "delete_dropdown_lists", args)
            .await
    }
}
