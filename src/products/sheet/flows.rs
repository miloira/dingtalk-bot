//! 多步流程：导出 xlsx、导出 CSV、导入本地表格文件、建表并写入初始数据
//!（dws `sheet_export.go`、`sheet_export_csv.go`、`sheet_import.go` + `import_flow.go`、`sheet_create_with_data.go`）。
use std::time::Duration;

use serde_json::{json, Map, Value};

use super::basic::column_letter;
use super::builders::{self as b, Obj};
use super::{opt, put_file, req, verr, P};
use crate::bot::{ApiResult, DingTalkBot};
use crate::dingtalk::{files, DtError, DtResult};
use crate::products::oa::common::{done, fail};

/* ------------------------------------------------------------------ */
/* 选项                                                                */
/* ------------------------------------------------------------------ */

/// `sheet_export_csv` 选项（`sheet export-csv`）。
#[derive(Debug, Clone, Default)]
pub struct SheetExportCsvOptions {
    /// 表格文档 ID 或 URL（必填）
    pub node: String,
    /// 工作表 ID 或名称（不传则第一个工作表）
    pub sheet_id: Option<String>,
    /// 导出范围 A1（不传则整表）
    pub range: Option<String>,
    /// formatted_value（默认）/ raw_value / formula
    pub value_render_option: Option<String>,
    /// 保存路径（相对 cwd，文件或已存在的目录）；不传则 CSV 放在返回的 `data.csv`
    pub output: Option<String>,
    /// 数据被截断时仍然导出（默认截断即报错）
    pub allow_truncated: bool,
}

/// `sheet_import` 选项（`sheet import` / `sheet import create`）。folder_token 与 workspace 至少一个。
#[derive(Debug, Clone, Default)]
pub struct SheetImportOptions {
    /// 本地表格文件（xlsx / xls，≤20MB，相对 cwd）（必填）
    pub file: String,
    /// 目标文件夹 ID 或 URL（dws `--folder-token` / `--folder`）
    pub folder_token: Option<String>,
    /// 目标知识库 ID 或 URL
    pub workspace: Option<String>,
    /// 导入后名称（默认取文件名去扩展名）
    pub name: Option<String>,
}

/// `sheet_create_with_data` 选项（`sheet create-with-data`）。`values` 与 `sheets` 二选一。
#[derive(Debug, Clone, Default)]
pub struct SheetCreateWithDataOptions {
    /// 表格名称（必填）
    pub name: String,
    /// 目标文件夹 ID 或 URL
    pub folder: Option<String>,
    /// 目标知识库 ID
    pub workspace: Option<String>,
    /// 初始数据：二维 JSON 数组（标量），写入默认工作表
    pub values: Option<String>,
    /// 多工作表 typed table JSON：`[{"name":"表名","columns":[...],"data":[[...]]}]`
    pub sheets: Option<String>,
    /// 写入后应用的样式 JSON：`{"styles":[{"name":"表名","cell_styles":[...],"row_sizes":[...],"col_sizes":[...],"cell_merges":[...]}]}`
    pub styles: Option<String>,
}

/* ------------------------------------------------------------------ */
/* 工具                                                                */
/* ------------------------------------------------------------------ */

fn unwrap_result(v: &Value) -> &Value {
    match v.get("result") {
        Some(r) if r.is_object() => r,
        _ => v,
    }
}

fn s_of(v: &Value, k: &str) -> String {
    v.get(k)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// dws `exportPollIntervals` / `defaultImportPollPolicy`：5×2s、5×5s、10×10s、10×15s。
fn poll_interval(attempt: usize) -> Duration {
    Duration::from_secs(match attempt {
        0..=5 => 2,
        6..=10 => 5,
        11..=20 => 10,
        _ => 15,
    })
}

/// dws `inferSheetExportFilename`。
fn export_filename(url: &str) -> String {
    let Some(idx) = url.rfind('/') else {
        return String::new();
    };
    if idx + 1 >= url.len() {
        return String::new();
    }
    let mut name = url[idx + 1..].to_string();
    if let Some(q) = name.find('?') {
        name.truncate(q);
    }
    if name.is_empty() {
        return String::new();
    }
    if let Ok(d) = percent_decode(&name) {
        if !d.is_empty() {
            name = d;
        }
    }
    let name = name.replace('\\', "/");
    let base = name.rsplit('/').next().unwrap_or_default().to_string();
    if base.is_empty() || base == "." {
        return String::new();
    }
    base
}

fn percent_decode(s: &str) -> Result<String, ()> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = s.get(i + 1..i + 3).ok_or(())?;
            out.push(u8::from_str_radix(h, 16).map_err(|_| ())?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| ())
}

/// 输出路径：相对 cwd；已存在的目录则拼上文件名。
fn output_path(cwd: &std::path::Path, raw: &str, file_name: &str) -> DtResult<std::path::PathBuf> {
    let p = files::safe_input_path(cwd, raw)?;
    if p.is_dir() {
        return Ok(p.join(file_name));
    }
    Ok(p)
}

/// dws `extractNodeIDFromDocURL`。
fn node_from_doc_url(raw: &str) -> String {
    let Ok(u) = url::Url::parse(raw) else {
        return String::new();
    };
    let path = u.path().trim_end_matches('/');
    let base = path.rsplit('/').next().unwrap_or_default();
    if base.is_empty() || base == "." {
        return String::new();
    }
    base.to_string()
}

/* ---------------- create-with-data 校验 ---------------- */

const TABLE_FIELDS: &[&str] = &[
    "name",
    "startCell",
    "mode",
    "header",
    "allowOverwrite",
    "columns",
    "data",
    "dtypes",
    "formats",
    "cellStyles",
];
const MAX_TABLE_CELLS: usize = 30000;
const MAX_CSV_CHARS: usize = 2_000_000;

fn is_scalar(v: &Value) -> bool {
    !matches!(v, Value::Array(_) | Value::Object(_))
}

/// dws `cellToString`。
fn cell_str(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        other => b::go_fmt(other),
    }
}

/// dws `valuesToCSV`（Go encoding/csv 规则）。
fn values_to_csv(values: &[Vec<Value>]) -> String {
    let mut out = String::new();
    for row in values {
        let rec: Vec<String> = row
            .iter()
            .map(|c| {
                let f = cell_str(c);
                let needs = !f.is_empty()
                    && (f == "\\."
                        || f.contains([',', '"', '\r', '\n'])
                        || f.chars().next().is_some_and(char::is_whitespace));
                if needs {
                    format!("\"{}\"", f.replace('"', "\"\""))
                } else {
                    f
                }
            })
            .collect();
        out.push_str(&rec.join(","));
        out.push('\n');
    }
    out
}

fn type_go(v: &Value) -> &'static str {
    match v {
        Value::Number(_) => "json.Number",
        other => b::go_type(other),
    }
}

fn spec_writes_header(spec: &Obj) -> bool {
    spec.get("header").and_then(Value::as_bool).unwrap_or(true)
}

fn normalize_start_cell(s: &str) -> String {
    s.trim().replace('$', "").to_uppercase()
}

/// dws `parseA1Cell`（只用于合法性和列 / 行号）。
fn a1_cell(s: &str) -> Option<(i64, i64)> {
    let bs = s.as_bytes();
    let mut i = 0;
    let mut col = 0i64;
    while i < bs.len() && bs[i].is_ascii_uppercase() {
        col = col * 26 + (bs[i] - b'A' + 1) as i64;
        i += 1;
    }
    if i == 0 || i == bs.len() {
        return None;
    }
    let mut row = 0i64;
    for &c in &bs[i..] {
        if !c.is_ascii_digit() {
            return None;
        }
        row = row * 10 + (c - b'0') as i64;
    }
    (row > 0 && col > 0).then_some((col, row))
}

/// dws `validateCreateSheetSpec`。
fn validate_spec(spec: &Obj) -> DtResult<()> {
    let mut keys: Vec<&String> = spec.keys().collect();
    keys.sort();
    if keys
        .iter()
        .any(|k| k.replace(['_', '-'], "").to_lowercase() == "sheetid")
    {
        return Err(verr(
            "不支持 sheetId：文档尚未创建，工作表 ID 无从得知；请只用 name 指定工作表",
        ));
    }
    b::reject_unknown(spec, "sheet spec ", TABLE_FIELDS)?;
    let cols = match spec.get("columns") {
        None | Some(Value::Null) => {
            return Err(verr(
                "缺少必填的 columns（table_put 要求每个工作表给出非空的列名数组）",
            ))
        }
        Some(Value::Array(a)) => a,
        Some(v) => {
            return Err(verr(format!(
                "columns 必须是字符串数组，实际是 {}",
                type_go(v)
            )))
        }
    };
    if cols.is_empty() {
        return Err(verr("columns 不能为空数组"));
    }
    let mut columns: Vec<String> = Vec::new();
    for (i, c) in cols.iter().enumerate() {
        let s = c
            .as_str()
            .ok_or_else(|| verr(format!("columns[{i}] 必须是字符串，实际是 {}", type_go(c))))?;
        let n = s.trim();
        if n.is_empty() {
            return Err(verr(format!("columns[{i}] 不能为空字符串（列名不可为空）")));
        }
        if let Some(p) = columns.iter().position(|x| x == n) {
            return Err(verr(format!(
                "columns[{i}]={n:?} 与 columns[{p}] 重复（列名不可重复）"
            )));
        }
        columns.push(n.to_string());
    }
    let data_rows = match spec.get("data") {
        None | Some(Value::Null) => 0,
        Some(Value::Array(rows)) => {
            for (i, r) in rows.iter().enumerate() {
                let row = r
                    .as_array()
                    .ok_or_else(|| verr(format!("data[{i}] 必须是数组，实际是 {}", type_go(r))))?;
                if row.len() != columns.len() {
                    return Err(verr(format!(
                        "data[{i}] 有 {} 列，与 columns 的 {} 列不一致（每行长度必须与 columns 一致）",
                        row.len(),
                        columns.len()
                    )));
                }
                for (j, c) in row.iter().enumerate() {
                    if !is_scalar(c) {
                        return Err(verr(format!(
                            "data[{i}][{j}] 必须是字符串/数字/布尔/null，实际是 {}（不支持嵌套数组或对象）",
                            type_go(c)
                        )));
                    }
                }
            }
            rows.len()
        }
        Some(v) => return Err(verr(format!("data 必须是二维数组，实际是 {}", type_go(v)))),
    };
    for field in ["dtypes", "formats"] {
        match spec.get(field) {
            None | Some(Value::Null) => {}
            Some(Value::Object(m)) => {
                let mut ks: Vec<&String> = m.keys().collect();
                ks.sort();
                for k in ks {
                    if !m[k].is_string() {
                        return Err(verr(format!(
                            "{field}[{k:?}] 必须是字符串，实际是 {}",
                            type_go(&m[k])
                        )));
                    }
                    if !columns.contains(k) {
                        return Err(verr(format!(
                            "{field} 的键 {k:?} 不是 columns 中的列名（服务端按列名查表，会静默忽略）"
                        )));
                    }
                }
            }
            Some(v) => {
                return Err(verr(format!(
                    "{field} 必须是对象（列名 → 字符串），实际是 {}",
                    type_go(v)
                )))
            }
        }
    }
    match spec.get("cellStyles") {
        None | Some(Value::Null) | Some(Value::Object(_)) | Some(Value::Array(_)) => {}
        Some(v) => {
            return Err(verr(format!(
                "cellStyles 必须是对象或二维数组，实际是 {}",
                type_go(v)
            )))
        }
    }
    match spec.get("mode") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) => {
            if !s.trim().is_empty() && s != "overwrite" && s != "append" {
                return Err(verr(format!(
                    "mode={s:?} 非法（合法值: overwrite / append）"
                )));
            }
        }
        Some(v) => return Err(verr(format!("mode 必须是字符串，实际是 {}", type_go(v)))),
    }
    for field in ["header", "allowOverwrite"] {
        if let Some(v) = spec.get(field).filter(|v| !v.is_null()) {
            if !v.is_boolean() {
                return Err(verr(format!("{field} 必须是布尔值，实际是 {}", type_go(v))));
            }
        }
    }
    match spec.get("startCell") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) => {
            let n = normalize_start_cell(s);
            if !n.is_empty() && a1_cell(&n).is_none() {
                return Err(verr(format!(
                    "startCell={s:?} 不是合法的单元格地址（应形如 A1，单个单元格）"
                )));
            }
        }
        Some(v) => {
            return Err(verr(format!(
                "startCell 必须是字符串，实际是 {}",
                type_go(v)
            )))
        }
    }
    let rows = data_rows + usize::from(spec_writes_header(spec));
    let total = rows * columns.len();
    if total > MAX_TABLE_CELLS {
        return Err(verr(format!(
            "单个工作表写入单元格总数上限为 {MAX_TABLE_CELLS}（当前 {rows} 行 × {} 列 = {total}）",
            columns.len()
        )));
    }
    Ok(())
}

/// dws `parseCreateSheetSpecs`。
fn parse_specs(raw: &str) -> DtResult<Vec<Obj>> {
    let v: Value = serde_json::from_str(raw).map_err(|e| {
        if e.is_syntax() && e.to_string().contains("trailing characters") {
            verr("--sheets 只接受单个 JSON 值，末尾有多余内容")
        } else {
            verr(format!("--sheets JSON 解析失败: {e}"))
        }
    })?;
    let arr = match v {
        Value::Array(a) => a,
        Value::Object(m) => match m.get("sheets") {
            Some(Value::Array(a)) => a.clone(),
            Some(x) => {
                return Err(verr(format!(
                    "--sheets.sheets 必须是数组，实际是 {}",
                    type_go(x)
                )))
            }
            None => vec![Value::Object(m)],
        },
        _ => {
            return Err(verr(
                "--sheets 必须是 JSON 数组、{\"sheets\":[...]} 或单个 sheet spec 对象",
            ))
        }
    };
    if arr.is_empty() {
        return Err(verr("--sheets 不能为空数组"));
    }
    let mut out: Vec<Obj> = Vec::new();
    for (i, it) in arr.into_iter().enumerate() {
        let Value::Object(m) = it else {
            return Err(verr(format!("--sheets[{i}] 不是对象")));
        };
        if let Some(n) = m.get("name").filter(|v| !v.is_null()) {
            if !n.is_string() {
                return Err(verr(format!(
                    "--sheets[{i}].name 必须是字符串，实际是 {}",
                    type_go(n)
                )));
            }
        }
        let name = m
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if name.trim().is_empty() {
            return Err(verr(format!(
                "--sheets[{i}] 缺少必填的 name 字段（创建带数据时每个工作表必须命名）"
            )));
        }
        if let Some(p) = out
            .iter()
            .position(|s| s.get("name").and_then(Value::as_str) == Some(name.as_str()))
        {
            return Err(verr(format!("--sheets[{i}].name={name:?} 与 --sheets[{p}] 重复；工作表名必须唯一，否则 --styles 按名称定位时会落到不确定的工作表上")));
        }
        validate_spec(&m).map_err(|e| verr(format!("--sheets[{i}]: {}", e.message)))?;
        out.push(m);
    }
    Ok(out)
}

fn parse_values(raw: &str) -> DtResult<Vec<Vec<Value>>> {
    let values: Vec<Vec<Value>> = serde_json::from_str(raw).map_err(|e| {
        if e.to_string().contains("trailing characters") {
            verr("--values 只接受单个 JSON 值，末尾有多余内容")
        } else {
            verr(format!("--values JSON 解析失败: {e}"))
        }
    })?;
    if values.is_empty() {
        return Err(verr(
            "--values 不能为空（需要形如 '[[\"姓名\",\"分数\"],[\"张三\",90]]' 的二维数组）",
        ));
    }
    for (i, row) in values.iter().enumerate() {
        for (j, c) in row.iter().enumerate() {
            if !is_scalar(c) {
                return Err(verr(format!("--values[{i}][{j}] 必须是字符串/数字/布尔/null，实际是 {}（不支持嵌套数组或对象；富格式单元格请用 sheet range update）", type_go(c))));
            }
        }
    }
    if !values.iter().flatten().any(|c| !cell_str(c).is_empty()) {
        return Err(verr(
            "--values 全部单元格为空，写不出任何数据（需要至少一个非空单元格）",
        ));
    }
    let cols = values.iter().map(Vec::len).max().unwrap_or(0);
    let total = values.len() * cols;
    if total > MAX_TABLE_CELLS {
        return Err(verr(format!(
            "--values 单元格总数上限为 {MAX_TABLE_CELLS}（当前 {} 行 × {cols} 列 = {total}）",
            values.len()
        )));
    }
    let n = values_to_csv(&values).chars().count();
    if n > MAX_CSV_CHARS {
        return Err(verr(format!(
            "--values 编码为 CSV 后长度为 {n} 字符，超过上限 {MAX_CSV_CHARS}"
        )));
    }
    Ok(values)
}

/// dws `sheetStyleOps`。
#[derive(Debug, Clone, Default)]
struct StyleOps {
    name: String,
    cell_styles: Vec<Obj>,
    row_sizes: Vec<Obj>,
    col_sizes: Vec<Obj>,
    cell_merges: Vec<Obj>,
}

fn obj_list(v: Option<&Value>) -> DtResult<Vec<Obj>> {
    match v {
        None | Some(Value::Null) => Ok(vec![]),
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| match x {
                Value::Object(m) => Ok(m.clone()),
                Value::Null => Ok(Obj::new()),
                _ => Err(verr("--styles 解析失败: 列表元素必须是对象")),
            })
            .collect(),
        Some(_) => Err(verr("--styles 解析失败: 字段必须是数组")),
    }
}

/// dws `parseCreateStyles`。
fn parse_styles(raw: &str, expected: &[String]) -> DtResult<Vec<StyleOps>> {
    let v: Value =
        serde_json::from_str(raw).map_err(|e| verr(format!("--styles JSON 解析失败: {e}")))?;
    let arr = match v {
        Value::Object(m) => match m.get("styles") {
            Some(x) => x.clone(),
            None => return Err(verr("--styles 对象形式必须含 styles 数组")),
        },
        a @ Value::Array(_) => a,
        _ => return Err(verr("--styles 必须是 {\"styles\":[...]} 或 JSON 数组")),
    };
    let items = match arr {
        Value::Array(a) => a,
        Value::Null => vec![],
        _ => return Err(verr("--styles 解析失败: styles 必须是数组")),
    };
    let mut out = Vec::new();
    for (i, it) in items.iter().enumerate() {
        let m = it
            .as_object()
            .ok_or_else(|| verr("--styles 解析失败: 每项必须是对象"))?;
        b::reject_unknown(
            m,
            "--styles 单项",
            &[
                "name",
                "cell_styles",
                "row_sizes",
                "col_sizes",
                "cell_merges",
            ],
        )
        .map_err(|e| verr(format!("--styles[{i}]: {}", e.message)))?;
        let name = match m.get("name") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.clone(),
            Some(_) => return Err(verr("--styles 解析失败: name 必须是字符串")),
        };
        out.push(StyleOps {
            name,
            cell_styles: obj_list(m.get("cell_styles"))?,
            row_sizes: obj_list(m.get("row_sizes"))?,
            col_sizes: obj_list(m.get("col_sizes"))?,
            cell_merges: obj_list(m.get("cell_merges"))?,
        });
    }
    if out.is_empty() {
        return Err(verr("--styles 不能为空数组"));
    }
    for (i, o) in out.iter().enumerate() {
        if o.cell_styles.is_empty()
            && o.row_sizes.is_empty()
            && o.col_sizes.is_empty()
            && o.cell_merges.is_empty()
        {
            return Err(verr(format!(
                "--styles[{i}] 至少需要 cell_styles / row_sizes / col_sizes / cell_merges 之一"
            )));
        }
    }
    if !expected.is_empty() {
        if out.len() != expected.len() {
            return Err(verr(format!(
                "--styles 项数({})必须与 --sheets 子表数({})一致且顺序对应",
                out.len(),
                expected.len()
            )));
        }
        for (i, o) in out.iter().enumerate() {
            if o.name != expected[i] {
                return Err(verr(format!(
                    "--styles[{i}].name={:?} 与 --sheets[{i}].name={:?} 不一致（需顺序对应）",
                    o.name, expected[i]
                )));
            }
        }
    } else if out.len() != 1 {
        return Err(verr(format!(
            "--values 搭配 --styles 时只能有 1 项（当前 {} 项）",
            out.len()
        )));
    }
    Ok(out)
}

fn pick_str(m: &Obj, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|k| m.get(*k).and_then(Value::as_str).filter(|s| !s.is_empty()))
        .unwrap_or_default()
        .to_string()
}

/// dws `pickNum`：(值, 是否存在)。
fn pick_num(m: &Obj, keys: &[&str]) -> DtResult<Option<i64>> {
    for k in keys {
        match m.get(*k) {
            None | Some(Value::Null) => continue,
            Some(Value::Number(n)) => {
                let f = n.as_f64().unwrap_or(f64::NAN);
                if !f.is_finite() {
                    return Err(verr(format!("{k}={f} 不是有限数值")));
                }
                if f.fract() != 0.0 {
                    return Err(verr(format!(
                        "{k}={f} 必须是整数，不接受小数（静默取整会得到与配置不符的结果）"
                    )));
                }
                if f > i32::MAX as f64 || f < i32::MIN as f64 {
                    return Err(verr(format!("{k}={f} 超出取值范围")));
                }
                return Ok(Some(f as i64));
            }
            Some(v) => return Err(verr(format!("{k} 必须是数字，实际是 {}", b::go_type(v)))),
        }
    }
    Ok(None)
}

const CELL_STYLE_FIELDS: &[&str] = &[
    "range",
    "background_color",
    "backgroundColor",
    "bgColor",
    "font_color",
    "fontColor",
    "font_family",
    "fontFamily",
    "font_style",
    "fontStyle",
    "font_weight",
    "fontWeight",
    "font_line",
    "fontLine",
    "font_size",
    "fontSize",
    "horizontal_alignment",
    "horizontalAlignment",
    "hAlign",
    "vertical_alignment",
    "verticalAlignment",
    "vAlign",
    "word_wrap",
    "wordWrap",
    "number_format",
    "numberFormat",
    "border_styles",
    "borderStyles",
];

fn cell_style_spec(item: &Obj) -> DtResult<(b::StyleSpec, String)> {
    b::reject_unknown(item, "cell_styles 项", CELL_STYLE_FIELDS)?;
    let range = pick_str(item, &["range"]);
    if range.is_empty() {
        return Err(verr("cell_styles 项缺少必填的 range"));
    }
    let ww = pick_str(item, &["word_wrap", "wordWrap"]);
    let mut spec = b::StyleSpec {
        bg_color: pick_str(item, &["background_color", "backgroundColor", "bgColor"]),
        font_color: pick_str(item, &["font_color", "fontColor"]),
        font_family: pick_str(item, &["font_family", "fontFamily"]),
        font_style: pick_str(item, &["font_style", "fontStyle"]),
        font_weight: pick_str(item, &["font_weight", "fontWeight"]),
        font_line: pick_str(item, &["font_line", "fontLine"]),
        h_align: pick_str(
            item,
            &["horizontal_alignment", "horizontalAlignment", "hAlign"],
        ),
        v_align: pick_str(item, &["vertical_alignment", "verticalAlignment", "vAlign"]),
        word_wrap: match ww.as_str() {
            "auto-wrap" => "autoWrap".into(),
            "word-clip" => "clip".into(),
            _ => ww,
        },
        number_format: pick_str(item, &["number_format", "numberFormat"]),
        ..Default::default()
    };
    if let Some(n) = pick_num(item, &["font_size", "fontSize"])
        .map_err(|e| verr(format!("cell_styles.{}", e.message)))?
    {
        spec.font_size = n;
    }
    for k in ["border_styles", "borderStyles"] {
        if let Some(bs) = item.get(k).filter(|v| !v.is_null()) {
            spec.border_styles_json = bs.to_string();
            break;
        }
    }
    Ok((spec, range))
}

/// dws `parseRowColRange`。
fn row_col_range(addr: &str, is_row: bool) -> DtResult<(String, i64)> {
    let mut addr = addr.trim();
    if let Some(i) = addr.find('!') {
        addr = &addr[i + 1..];
    }
    if addr.is_empty() {
        return Err(verr("range 不能为空"));
    }
    let mut parts = addr.splitn(2, ':');
    let a = parts.next().unwrap_or_default().trim();
    let bb = parts.next().map(str::trim).unwrap_or(a);
    if is_row {
        match (a.parse::<i64>(), bb.parse::<i64>()) {
            (Ok(mut r1), Ok(mut r2)) if r1 >= 1 && r2 >= 1 => {
                if r2 < r1 {
                    std::mem::swap(&mut r1, &mut r2);
                }
                Ok((r1.to_string(), r2 - r1 + 1))
            }
            _ => Err(verr(format!("行范围非法: {addr}（应形如 \"1:3\"）"))),
        }
    } else {
        let letters = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphabetic());
        if !letters(a) || !letters(bb) {
            return Err(verr(format!("列范围非法: {addr}（应形如 \"A:C\"）")));
        }
        let col = |s: &str| {
            s.to_uppercase()
                .bytes()
                .fold(0i64, |acc, c| acc * 26 + (c - b'A' + 1) as i64)
        };
        let (mut c1, mut c2) = (col(a), col(bb));
        let mut start = a.to_uppercase();
        if c2 < c1 {
            std::mem::swap(&mut c1, &mut c2);
            start = bb.to_uppercase();
        }
        Ok((start, c2 - c1 + 1))
    }
}

/// dws `planStyleOps`：样式配置 → (工具, 参数) 列表。
fn plan_style_ops(node: &str, sheet: &str, ops: &StyleOps) -> DtResult<Vec<(&'static str, Value)>> {
    let mut calls = Vec::new();
    for (i, item) in ops.cell_styles.iter().enumerate() {
        let (spec, range) =
            cell_style_spec(item).map_err(|e| verr(format!("cell_styles[{i}]: {}", e.message)))?;
        let (rows, cols) = b::parse_a1_range(&range)
            .map_err(|e| verr(format!("cell_styles[{i}].range: {}", e.message)))?;
        let cells = b::build_style_cells(&spec, rows, cols)
            .map_err(|e| verr(format!("cell_styles[{i}]: {}", e.message)))?;
        calls.push((
            "set_cell_range",
            json!({ "nodeId": node, "sheetId": sheet, "rangeAddress": range, "cells": cells }),
        ));
    }
    for (list, is_row, label) in [
        (&ops.row_sizes, true, "row_sizes"),
        (&ops.col_sizes, false, "col_sizes"),
    ] {
        for (i, item) in list.iter().enumerate() {
            b::reject_unknown(item, &format!("{label} 项"), &["range", "type", "size"])
                .map_err(|e| verr(format!("{label}[{i}]: {}", e.message)))?;
            let range = pick_str(item, &["range"]);
            if range.is_empty() {
                return Err(verr(format!("{label}[{i}] 缺少必填的 range")));
            }
            let mut typ = pick_str(item, &["type"]).to_lowercase();
            if typ.is_empty() {
                typ = "pixel".into();
            }
            let dim = if is_row { "ROWS" } else { "COLUMNS" };
            let mut a = Map::new();
            a.insert("nodeId".into(), json!(node));
            a.insert("sheetId".into(), json!(sheet));
            a.insert("dimension".into(), json!(dim));
            a.insert("sizeType".into(), json!(typ));
            let size = pick_num(item, &["size"])
                .map_err(|e| verr(format!("{label}[{i}].{}", e.message)))?;
            match typ.as_str() {
                "pixel" => match size {
                    Some(n) if n > 0 => {
                        a.insert("pixelSize".into(), json!(n));
                    }
                    _ => {
                        return Err(verr(format!(
                            "{label}[{i}] type=pixel 时必须提供正整数 size"
                        )))
                    }
                },
                "standard" => {
                    if size.is_some() {
                        return Err(verr(format!("{label}[{i}] type=standard 表示恢复默认尺寸，不能同时给 size；要指定固定像素请用 type=pixel")));
                    }
                }
                "auto" if is_row => {
                    if size.is_some() {
                        return Err(verr(format!("{label}[{i}] type=auto 表示按内容自适应，不能同时给 size；要指定固定像素请用 type=pixel")));
                    }
                }
                _ => {
                    let hint = if is_row {
                        "pixel / standard / auto"
                    } else {
                        "pixel / standard"
                    };
                    return Err(verr(format!(
                        "{label}[{i}].type={typ:?} 非法（合法值: {hint}）"
                    )));
                }
            }
            let (start, len) = row_col_range(&range, is_row)
                .map_err(|e| verr(format!("{label}[{i}].range: {}", e.message)))?;
            a.insert("startIndex".into(), json!(start));
            a.insert("length".into(), json!(len));
            calls.push(("update_dimension", Value::Object(a)));
        }
    }
    for (i, item) in ops.cell_merges.iter().enumerate() {
        b::reject_unknown(
            item,
            "cell_merges 项",
            &["range", "merge_type", "mergeType"],
        )
        .map_err(|e| verr(format!("cell_merges[{i}]: {}", e.message)))?;
        let range = pick_str(item, &["range"]);
        if range.is_empty() {
            return Err(verr(format!("cell_merges[{i}] 缺少必填的 range")));
        }
        b::parse_a1_range(&range)
            .map_err(|e| verr(format!("cell_merges[{i}].range: {}", e.message)))?;
        let mt = match pick_str(item, &["merge_type", "mergeType"]).as_str() {
            "" | "all" => "mergeAll".to_string(),
            "rows" => "mergeRows".to_string(),
            "columns" => "mergeColumns".to_string(),
            v @ ("mergeAll" | "mergeRows" | "mergeColumns") => v.to_string(),
            v => {
                return Err(verr(format!(
                    "cell_merges[{i}]: merge_type 非法: {v:?}（合法值: all / rows / columns，或原生 mergeAll / mergeRows / mergeColumns）"
                )))
            }
        };
        calls.push((
            "merge_cells",
            json!({ "nodeId": node, "sheetId": sheet, "rangeAddress": range, "mergeType": mt }),
        ));
    }
    Ok(calls)
}

fn first_nonempty_values_cell(values: &[Vec<Value>]) -> String {
    for (i, row) in values.iter().enumerate() {
        for (j, c) in row.iter().enumerate() {
            if !cell_str(c).is_empty() {
                return format!("{}{}", column_letter(j as i64), i + 1);
            }
        }
    }
    "A1".into()
}

/// dws `firstNonEmptySheetSpecCell`。
fn first_nonempty_spec_cell(spec: &Obj) -> Option<String> {
    let (mut col0, mut row0) = (1i64, 1i64);
    let sc = normalize_start_cell(&pick_str(spec, &["startCell"]));
    if let Some((c, r)) = a1_cell(&sc) {
        col0 = c;
        row0 = r;
    }
    if spec.get("mode").and_then(Value::as_str) == Some("append") {
        row0 = 1;
    }
    let mut grid: Vec<Vec<Value>> = Vec::new();
    if let Some(cols) = spec
        .get("columns")
        .and_then(Value::as_array)
        .filter(|c| !c.is_empty())
    {
        if spec_writes_header(spec) {
            grid.push(cols.clone());
        }
    }
    if let Some(d) = spec.get("data").and_then(Value::as_array) {
        grid.extend(d.iter().filter_map(Value::as_array).cloned());
    }
    for (i, row) in grid.iter().enumerate() {
        for (j, c) in row.iter().enumerate() {
            if !cell_str(c).is_empty() {
                return Some(format!(
                    "{}{}",
                    column_letter(col0 - 1 + j as i64),
                    row0 + i as i64
                ));
            }
        }
    }
    None
}

/// create-with-data 阶段失败（表格已经创建，不能重试创建）。`data` 带 dws 的 details。
#[allow(clippy::too_many_arguments)]
fn cwd_state_error(
    node: &str,
    sheet: &str,
    stage: &str,
    reason: &str,
    status: &str,
    msg: String,
    cause: Option<&DtError>,
    extra: Value,
) -> ApiResult {
    let mut d = json!({
        "contractVersion": "sheet.create_with_data.v1", "status": status, "nodeId": node,
        "failedStage": stage, "created": true, "retryCreateSafe": false,
    });
    if !sheet.is_empty() {
        d["sheetId"] = json!(sheet);
    }
    if let Value::Object(m) = extra {
        for (k, v) in m {
            d[k] = v;
        }
    }
    let message = match cause {
        Some(c) => format!("{msg}: {}", c.message),
        None => msg,
    };
    ApiResult {
        ok: false,
        error: Some(message),
        error_code: Some(reason.into()),
        data: Some(d),
        tool: Some("sheet/create_with_data".into()),
        ..Default::default()
    }
}

/// dws `addCreatedSheetID`。
fn add_created_ids(create: &Value, node: &str, sheet: &str) -> Value {
    let mut env = create.as_object().cloned().unwrap_or_default();
    if let Some(Value::Object(mut biz)) = env.get("result").cloned() {
        biz.insert("nodeId".into(), json!(node));
        biz.insert("sheetId".into(), json!(sheet));
        for (k, v) in &biz {
            if !env.contains_key(k) {
                env.insert(k.clone(), v.clone());
            }
        }
        env.insert("result".into(), Value::Object(biz));
    }
    env.insert("nodeId".into(), json!(node));
    env.insert("sheetId".into(), json!(sheet));
    Value::Object(env)
}

impl DingTalkBot {
    async fn sheet_call(&self, tool: &str, args: Value) -> DtResult<Value> {
        self.caller().call(P, tool, args).await
    }

    /* ---------------- 导出 ---------------- */

    /// 导出表格为 xlsx（dws `sheet export`）。
    ///
    /// `submit_export_job {nodeId, exportFormat:"xlsx"}` → 轮询 `query_export_job {jobId}`（渐进退避，最多 30 次约 5 分钟）
    /// → 有 `output`（相对 cwd，文件或已存在目录）时下载。返回 `{success, jobId, downloadUrl, outputPath?}`。
    /// dry_run 时不提交任务。
    pub async fn sheet_export(&self, node: &str, output: Option<&str>) -> ApiResult {
        let tool = "submit_export_job";
        if node.is_empty() {
            return fail(P, tool, verr("flag --node is required"));
        }
        let args = json!({ "nodeId": node, "exportFormat": "xlsx" });
        if self.options().dry_run {
            return ApiResult {
                ok: true,
                dry_run: true,
                tool: Some(format!("{P}/{tool}")),
                arguments: Some(args),
                ..Default::default()
            };
        }
        let sub = match self.sheet_call(tool, args).await {
            Ok(v) => v,
            Err(e) => {
                return fail(
                    P,
                    tool,
                    DtError {
                        message: format!("提交导出任务失败: {}", e.message),
                        ..e
                    },
                )
            }
        };
        let d = unwrap_result(&sub);
        if d.get("success").and_then(Value::as_bool) == Some(false) {
            let m = s_of(d, "message");
            return fail(
                P,
                tool,
                DtError::api(if m.is_empty() {
                    "提交导出任务失败".into()
                } else {
                    m
                }),
            );
        }
        let job = s_of(d, "jobId");
        if job.is_empty() {
            return fail(
                P,
                tool,
                DtError::api(format!("submit_export_job 未返回 jobId，响应: {sub}")),
            );
        }
        let mut url = None;
        for attempt in 1..=30 {
            tokio::time::sleep(poll_interval(attempt)).await;
            let Ok(q) = self
                .sheet_call("query_export_job", json!({ "jobId": job }))
                .await
            else {
                continue;
            };
            let q = unwrap_result(&q);
            let (status, dl, msg) = (
                s_of(q, "status"),
                s_of(q, "downloadUrl"),
                s_of(q, "message"),
            );
            match status.trim().to_uppercase().as_str() {
                "SUCCESS" => {
                    if dl.is_empty() {
                        return fail(
                            P,
                            "query_export_job",
                            DtError::api("任务成功但未返回 downloadUrl"),
                        );
                    }
                    url = Some(dl);
                    break;
                }
                "FAILED" | "FAIL" | "ERROR" => {
                    return fail(
                        P,
                        "query_export_job",
                        DtError::api(if msg.is_empty() {
                            "导出任务失败".into()
                        } else {
                            msg
                        }),
                    );
                }
                _ => {}
            }
        }
        let Some(url) = url else {
            return fail(
                P,
                "query_export_job",
                DtError::api("导出任务超时：已轮询 30 次（约 5 分钟）仍未完成，请稍后再试"),
            );
        };
        let Some(out) = output.filter(|s| !s.is_empty()) else {
            return done(
                P,
                tool,
                json!({ "success": true, "jobId": job, "downloadUrl": url }),
            );
        };
        let mut fname = export_filename(&url);
        if fname.is_empty() {
            fname = format!("sheet-export-{job}.xlsx");
        }
        let dest = match output_path(&self.options().cwd, out, &fname) {
            Ok(p) => p,
            Err(e) => return fail(P, tool, e),
        };
        let info = files::DownloadInfo {
            url: url.clone(),
            headers: vec![],
            preferred_name: fname,
        };
        if let Err(e) = files::download_atomically(&info, &dest, true).await {
            return fail(
                P,
                tool,
                DtError {
                    message: format!("下载 xlsx 失败: {}", e.message),
                    ..e
                },
            );
        }
        done(
            P,
            tool,
            json!({ "success": true, "jobId": job, "outputPath": files::rel_path(&self.options().cwd, &dest), "downloadUrl": url }),
        )
    }

    /// 导出工作表为 CSV（dws `sheet export-csv`）。
    ///
    /// `get_range_as_csv {nodeId, annotateRowNumbers:false, sheetId?, range?, valueRenderOption?}`；数据被截断（hasMore）
    /// 且未允许时报错不写文件。没有 `output` 时返回 `{csv, hasMore}`；有则原子写入并返回 `{outputPath, hasMore}`。
    /// dry_run 时不读取。
    pub async fn sheet_export_csv(&self, o: SheetExportCsvOptions) -> ApiResult {
        let tool = "get_range_as_csv";
        let pre = (|| {
            if o.node.is_empty() {
                return Err(verr("flag --node is required"));
            }
            let vro = o
                .value_render_option
                .clone()
                .unwrap_or_default()
                .trim()
                .to_lowercase();
            if !vro.is_empty()
                && !["formatted_value", "raw_value", "formula"].contains(&vro.as_str())
            {
                return Err(verr(format!("--value-render-option 必须为 formatted_value / raw_value / formula，当前值: {vro}")));
            }
            let mut a = Map::new();
            a.insert("nodeId".into(), json!(o.node));
            a.insert("annotateRowNumbers".into(), json!(false));
            if let Some(s) = opt(&o.sheet_id) {
                a.insert("sheetId".into(), json!(s));
            }
            if let Some(s) = opt(&o.range) {
                a.insert("range".into(), json!(s));
            }
            if !vro.is_empty() {
                a.insert("valueRenderOption".into(), json!(vro));
            }
            Ok(Value::Object(a))
        })();
        let args = match pre {
            Ok(a) => a,
            Err(e) => return fail(P, tool, e),
        };
        if self.options().dry_run {
            return ApiResult {
                ok: true,
                dry_run: true,
                tool: Some(format!("{P}/{tool}")),
                arguments: Some(args),
                ..Default::default()
            };
        }
        let data = match self.sheet_call(tool, args).await {
            Ok(v) => v,
            Err(e) => {
                return fail(
                    P,
                    tool,
                    DtError {
                        message: format!("读取 CSV 失败: {}", e.message),
                        ..e
                    },
                )
            }
        };
        let parsed = (|| {
            let d = match data.get("result") {
                Some(Value::Object(_)) => &data["result"],
                Some(_) => {
                    return Err(DtError::api(format!(
                        "解析 get_range_as_csv 响应失败: result 不是对象，响应: {data}"
                    )))
                }
                None => &data,
            };
            let csv =
                match d.get("csv") {
                    Some(Value::String(s)) => s.clone(),
                    Some(v) => return Err(DtError::api(format!(
                        "解析 get_range_as_csv 响应失败: csv 字段不是字符串（{}），响应: {data}",
                        b::go_type(v)
                    ))),
                    None => {
                        return Err(DtError::api(format!(
                            "解析 get_range_as_csv 响应失败: 缺少 csv 字段，响应: {data}"
                        )))
                    }
                };
            Ok((
                csv,
                d.get("hasMore").and_then(Value::as_bool).unwrap_or(false),
            ))
        })();
        let (csv, has_more) = match parsed {
            Ok(x) => x,
            Err(e) => return fail(P, tool, e),
        };
        let target = opt(&o.output).unwrap_or("stdout");
        if has_more && !o.allow_truncated {
            return fail(P, tool, verr(format!("表格数据超出单次读取上限，CSV 会被截断，已中止导出（未写入 {target}）；请用 --range 分块导出（如 --range A1:Z1000、A1001:Z2000 ...）、改用 dws sheet export 导出完整表格的 xlsx，或确认可接受不完整数据后加 --allow-truncated")));
        }
        let Some(out) = opt(&o.output) else {
            return done(P, tool, json!({ "csv": csv, "hasMore": has_more }));
        };
        let dest = match output_path(&self.options().cwd, out, "sheet-export.csv") {
            Ok(p) => p,
            Err(e) => return fail(P, tool, e),
        };
        let res = (|| {
            let dir = dest
                .parent()
                .ok_or_else(|| verr("写入 CSV 文件失败: 无效路径"))?;
            if !dir.is_dir() {
                return Err(verr(format!(
                    "写入 CSV 文件失败: 目录不存在 {}",
                    dir.display()
                )));
            }
            let tmp = dir.join(format!(
                ".{}.{}.tmp",
                dest.file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default(),
                std::process::id()
            ));
            std::fs::write(&tmp, csv.as_bytes())
                .map_err(|e| verr(format!("写入 CSV 文件失败: {e}")))?;
            std::fs::rename(&tmp, &dest).map_err(|e| {
                let _ = std::fs::remove_file(&tmp);
                verr(format!("写入 CSV 文件失败: {e}"))
            })
        })();
        match res {
            Ok(()) => done(
                P,
                tool,
                json!({ "outputPath": files::rel_path(&self.options().cwd, &dest), "hasMore": has_more }),
            ),
            Err(e) => fail(P, tool, e),
        }
    }

    /* ---------------- 导入 ---------------- */

    /// 导入本地 xlsx / xls 为新的在线电子表格（dws `sheet import` / `sheet import create`）。写操作。
    ///
    /// `doc/create_import_session {fileName, suffix, fileSize, targetFolderId?, workspaceId?}` → PUT 文件 →
    /// `doc/confirm_import {sessionId}` → 轮询 `doc/query_import_task {taskId}`（最多 30 次约 5 分钟）。
    /// 返回 `{success, taskId, documentUrl, documentName, documentType, targetFolderId?, workspaceId?, targetSource, nodeId}`；
    /// 轮询超时返回 `{success:false, timed_out:true, taskId, status:"processing", next_command}`。
    pub async fn sheet_import(&self, o: SheetImportOptions) -> ApiResult {
        let tool = "create_import_session";
        let folder = opt(&o.folder_token).unwrap_or_default().to_string();
        let workspace = opt(&o.workspace).unwrap_or_default().to_string();
        let prep = (|| {
            if o.file.is_empty() {
                return Err(verr(
                    "flag --file is required (or pass file path as argument)",
                ));
            }
            let path = files::safe_input_path(&self.options().cwd, &o.file)?;
            let md = std::fs::metadata(&path)
                .map_err(|e| verr(format!("cannot read file {}: {e}", o.file)))?;
            if md.is_dir() {
                return Err(verr(format!("{} is a directory, not a file", o.file)));
            }
            if md.len() > 20 * 1024 * 1024 {
                return Err(verr(format!(
                    "file size {} bytes exceeds 20MB limit",
                    md.len()
                )));
            }
            if md.len() == 0 {
                return Err(verr(format!("file is empty: {}", o.file)));
            }
            let ext = path
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if ext != "xlsx" && ext != "xls" {
                return Err(verr(format!(
                    "unsupported file format {ext:?}, supported: xlsx, xls"
                )));
            }
            if folder.is_empty() && workspace.is_empty() {
                return Err(verr(
                    "--folder-token 与 --workspace 至少需要提供一个（导入目标位置）",
                ));
            }
            let name = opt(&o.name).map(str::to_string).unwrap_or_else(|| {
                path.file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default()
            });
            Ok((path, md.len(), ext, name))
        })();
        let (path, size, ext, name) = match prep {
            Ok(x) => x,
            Err(e) => return fail("doc", tool, e),
        };
        let source = if !folder.is_empty() {
            "explicit_folder"
        } else {
            "explicit_workspace"
        };
        let target = |m: &mut Value| {
            if !folder.is_empty() {
                m["targetFolderId"] = json!(folder);
            }
            if !workspace.is_empty() {
                m["workspaceId"] = json!(workspace);
            }
            m["targetSource"] = json!(source);
        };
        let mut sess = json!({ "fileName": name, "suffix": ext, "fileSize": size });
        if !folder.is_empty() {
            sess["targetFolderId"] = json!(folder);
        }
        if !workspace.is_empty() {
            sess["workspaceId"] = json!(workspace);
        }
        if self.options().dry_run {
            let mut p = json!({ "dry_run": true, "executed": false, "preview_kind": "plan", "operation": "导入本地表格文件为在线电子表格",
                "file": o.file, "name": name, "format": ext, "size": size });
            target(&mut p);
            return ApiResult {
                ok: true,
                dry_run: true,
                data: Some(p),
                tool: Some(format!("doc/{tool}")),
                arguments: Some(sess),
                ..Default::default()
            };
        }
        let log = |ok: bool, err: Option<&str>| {
            self.log(json!({ "dir": if ok { "out" } else { "fail" }, "action": "sheet.import", "to": { "file": o.file }, "error": err }));
        };
        let s = match self.caller().call("doc", tool, sess.clone()).await {
            Ok(v) => v,
            Err(e) => {
                log(false, Some(&e.message));
                return fail(
                    "doc",
                    tool,
                    DtError {
                        message: format!("创建导入会话失败: {}", e.message),
                        ..e
                    },
                );
            }
        };
        let (sid, up) = (s_of(&s, "sessionId"), s_of(&s, "uploadUrl"));
        if sid.is_empty() || up.is_empty() {
            return fail(
                "doc",
                tool,
                DtError::api("创建导入会话成功但缺少 sessionId 或 uploadUrl"),
            );
        }
        if let Err(e) = put_file(&up, &path, size, None, false).await {
            log(false, Some(&e.message));
            return fail(
                "doc",
                tool,
                DtError {
                    message: format!("文件上传失败 (sessionId={sid}): {}", e.message),
                    ..e
                },
            );
        }
        let c = match self
            .caller()
            .call("doc", "confirm_import", json!({ "sessionId": sid }))
            .await
        {
            Ok(v) => v,
            Err(e) => {
                log(false, Some(&e.message));
                return fail(
                    "doc",
                    "confirm_import",
                    DtError {
                        message: format!("确认导入失败 (sessionId={sid}): {}", e.message),
                        ..e
                    },
                );
            }
        };
        let task = s_of(&c, "taskId");
        if task.is_empty() {
            return fail(
                "doc",
                "confirm_import",
                DtError::api("确认导入成功但未返回 taskId"),
            );
        }
        let next = format!("dws sheet import get --task-id {task}");
        let mut result = None;
        for attempt in 1..=30 {
            tokio::time::sleep(poll_interval(attempt)).await;
            let q = match self.caller().call("doc", "query_import_task", json!({ "taskId": task })).await {
                Ok(v) => v,
                Err(e) => {
                    return fail("doc", "query_import_task", DtError {
                        message: format!("查询导入任务失败 (taskId={task}): {}；任务已经提交，可使用 {next} 继续查询", e.message),
                        ..e
                    })
                }
            };
            match s_of(&q, "status").to_lowercase().as_str() {
                "completed" => {
                    result = Some(q);
                    break;
                }
                "failed" => {
                    let m = s_of(&q, "message");
                    let msg = if m.is_empty() {
                        format!("导入任务失败 (taskId={task})")
                    } else {
                        format!("导入任务失败 (taskId={task}): {m}")
                    };
                    return fail(
                        "doc",
                        "query_import_task",
                        DtError::api(format!("{msg}；任务已经提交，可使用 {next} 继续查询")),
                    );
                }
                _ => {}
            }
        }
        let Some(r) = result else {
            log(true, None);
            return done(
                "doc",
                "query_import_task",
                json!({ "success": false, "timed_out": true, "taskId": task, "status": "processing", "next_command": next }),
            );
        };
        let url = s_of(&r, "documentUrl");
        let mut out = json!({ "success": true, "taskId": task, "documentUrl": url,
            "documentName": s_of(&r, "documentName"), "documentType": s_of(&r, "documentType") });
        target(&mut out);
        out["nodeId"] = json!(node_from_doc_url(&url));
        log(true, None);
        done("doc", "query_import_task", out)
    }

    /// 查询表格导入任务结果（dws `sheet import get`）。`doc/query_import_task {taskId}`；
    /// completed 时补 `nodeId`；processing 原样返回；其他状态返回 ok=false（data 保留响应）。
    pub async fn sheet_import_get(&self, task_id: &str) -> ApiResult {
        let tool = "query_import_task";
        if task_id.is_empty() {
            return fail("doc", tool, verr("flag --task-id is required"));
        }
        let mut r = self.read("doc", tool, json!({ "taskId": task_id })).await;
        if !r.ok {
            return r;
        }
        let mut d = r.data.take().unwrap_or(Value::Null);
        let status = s_of(&d, "status");
        if status.eq_ignore_ascii_case("completed") {
            let n = node_from_doc_url(&s_of(&d, "documentUrl"));
            if d.is_object() {
                d["nodeId"] = json!(n);
            }
        } else if !status.eq_ignore_ascii_case("processing") {
            let m = s_of(&d, "message");
            r.ok = false;
            r.error = Some(if m.is_empty() {
                format!("导入任务失败 (status={status})")
            } else {
                format!("导入任务失败 (status={status}): {m}")
            });
        }
        r.data = Some(d);
        r
    }

    /* ---------------- 建表带数据 ---------------- */

    /// dws `resolveFirstSheetID`。
    async fn sheet_first_id(&self, node: &str) -> DtResult<String> {
        let v = self
            .sheet_call("get_all_sheets", json!({ "nodeId": node }))
            .await?;
        let d = unwrap_result(&v);
        let first = d
            .get("sheets")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .ok_or_else(|| DtError::api("表格中未找到任何工作表"))?;
        let id = s_of(first, "sheetId");
        if id.is_empty() {
            return Err(DtError::api(format!("工作表列表未返回 sheetId，响应: {v}")));
        }
        Ok(id)
    }

    async fn sheet_verify_not_empty(&self, node: &str, sheet: &str, range: &str) -> DtResult<()> {
        let v = self
            .sheet_call(
                "get_range_as_csv",
                json!({ "nodeId": node, "sheetId": sheet, "range": range }),
            )
            .await
            .map_err(|e| DtError::api(format!("回读校验失败: {}", e.message)))?;
        let csv = s_of(unwrap_result(&v), "csv");
        let re = crate::util::static_regex!(r"\[row=\d+\]\s*");
        let stripped: String = re
            .replace_all(&csv, "")
            .chars()
            .filter(|c| !matches!(c, ',' | '\n' | ' '))
            .collect();
        if stripped.trim().is_empty() {
            return Err(DtError::api("数据未落盘（回读为空）"));
        }
        Ok(())
    }

    /// 创建表格并写入初始数据（dws `sheet create-with-data`）。写操作。
    ///
    /// `create_workspace_sheet` → 等待文档就绪（`get_all_sheets`，最多 5 次）→
    /// `values` 模式：`set_range_from_csv {nodeId, sheetId, csv, startCell:"A1", allowOverwrite:true}`；
    /// `sheets` 模式：`update_sheet` 把默认工作表改名为第一个 spec 的 name，再 `table_put {nodeId, sheets}` →
    /// 用 `get_range_as_csv` 回读首个非空单元格校验 → 按 `styles` 依次 `set_cell_range` / `update_dimension` / `merge_cells`。
    /// 成功返回创建响应并补上 `nodeId`、`sheetId`；中途失败返回 ok=false，`error_code` 为 dws reason，`data` 为 details
    ///（表格已创建，不要重试创建）。
    pub async fn sheet_create_with_data(&self, o: SheetCreateWithDataOptions) -> ApiResult {
        let tool = "create_workspace_sheet";
        let values_s = o.values.clone().unwrap_or_default();
        let sheets_s = o.sheets.clone().unwrap_or_default();
        let styles_s = o.styles.clone().unwrap_or_default();
        let pre = (|| {
            if values_s.is_empty() && sheets_s.is_empty() {
                return Err(verr(
                    "--values 与 --sheets 必须给一个（只建空表格请用 dws sheet create）",
                ));
            }
            if !values_s.is_empty() && !sheets_s.is_empty() {
                return Err(verr("--values 与 --sheets 二选一，不能同时指定"));
            }
            req(&o.name, "name")?;
            let (values, specs) = if !values_s.is_empty() {
                (parse_values(&values_s)?, vec![])
            } else {
                (vec![], parse_specs(&sheets_s)?)
            };
            let mut styles = vec![];
            if !styles_s.is_empty() {
                let names: Vec<String> = specs
                    .iter()
                    .map(|s| {
                        s.get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string()
                    })
                    .collect();
                styles = parse_styles(&styles_s, &names)?;
                for (i, s) in styles.iter().enumerate() {
                    plan_style_ops("", "", s)
                        .map_err(|e| verr(format!("--styles[{i}]: {}", e.message)))?;
                }
            }
            Ok((values, specs, styles))
        })();
        let (values, specs, styles) = match pre {
            Ok(x) => x,
            Err(e) => return fail(P, tool, e),
        };
        let mut create = Map::new();
        create.insert("name".into(), json!(o.name));
        if let Some(f) = opt(&o.folder) {
            create.insert("folderId".into(), json!(f));
        }
        if let Some(w) = opt(&o.workspace) {
            create.insert("workspaceId".into(), json!(w));
        }
        let create = Value::Object(create);
        if self.options().dry_run {
            self.log(json!({ "dir": "out", "dryRun": true, "action": "sheet.create_with_data", "to": { "name": o.name } }));
            return ApiResult {
                ok: true,
                dry_run: true,
                tool: Some(format!("{P}/{tool}")),
                arguments: Some(create),
                ..Default::default()
            };
        }
        let log = |ok: bool, node: &str, err: Option<&str>| {
            self.log(json!({ "dir": if ok { "out" } else { "fail" }, "action": "sheet.create_with_data", "to": { "name": o.name, "nodeId": node }, "error": err }));
        };
        let created = match self.sheet_call(tool, create.clone()).await {
            Ok(v) => v,
            Err(e) => {
                log(false, "", Some(&e.message));
                return fail(
                    P,
                    tool,
                    DtError {
                        message: format!("创建表格失败: {}", e.message),
                        ..e
                    },
                );
            }
        };
        let node = s_of(unwrap_result(&created), "nodeId");
        if node.is_empty() {
            return fail(
                P,
                tool,
                DtError::api(format!("创建结果未返回 nodeId，响应: {created}")),
            );
        }
        let r = self.sheet_cwd_steps(&node, &values, &specs, &styles).await;
        let r = match r {
            Ok(sheet) => {
                let out = add_created_ids(&created, &node, &sheet);
                ApiResult {
                    ok: true,
                    data: Some(out),
                    tool: Some(format!("{P}/{tool}")),
                    arguments: Some(create),
                    ..Default::default()
                }
            }
            Err(r) => r,
        };
        log(r.ok, &node, r.error.as_deref());
        r
    }

    async fn sheet_cwd_steps(
        &self,
        node: &str,
        values: &[Vec<Value>],
        specs: &[Obj],
        styles: &[StyleOps],
    ) -> Result<String, ApiResult> {
        let mut last = None;
        let mut sheet = String::new();
        for d in [0u64, 500, 1000, 2000, 3000] {
            if d > 0 {
                tokio::time::sleep(Duration::from_millis(d)).await;
            }
            match self.sheet_first_id(node).await {
                Ok(id) => {
                    sheet = id;
                    last = None;
                    break;
                }
                Err(e) => last = Some(e),
            }
        }
        if let Some(e) = last {
            return Err(cwd_state_error(
                node,
                "",
                "wait_writable",
                "sheet_create_with_data_initialization_failed",
                "partial_success",
                format!("表格已创建 (nodeId={node})，但等待文档就绪失败"),
                Some(&e),
                json!({}),
            ));
        }
        let unknown = |stage: &str, reason: &str, msg: String, e: &DtError, extra: Value| {
            cwd_state_error(node, &sheet, stage, reason, "unknown", msg, Some(e), extra)
        };
        if !values.is_empty() {
            let args = json!({ "nodeId": node, "sheetId": sheet, "csv": values_to_csv(values), "startCell": "A1", "allowOverwrite": true });
            if let Err(e) = self.sheet_call("set_range_from_csv", args).await {
                return Err(unknown(
                    "write",
                    "sheet_create_with_data_write_commit_unknown",
                    format!("表格已创建 (nodeId={node})，但写入数据失败，服务端提交状态未知"),
                    &e,
                    json!({}),
                ));
            }
            let probe = first_nonempty_values_cell(values);
            if let Err(e) = self.sheet_verify_not_empty(node, &sheet, &probe).await {
                return Err(unknown(
                    "verify_write",
                    "sheet_create_with_data_write_verification_failed",
                    format!("表格已创建 (nodeId={node})，但初始数据写入未生效"),
                    &e,
                    json!({ "probeRange": probe, "writeRequestSucceeded": true }),
                ));
            }
        } else {
            let first = specs[0]
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if let Err(e) = self
                .sheet_call(
                    "update_sheet",
                    json!({ "nodeId": node, "sheetId": sheet, "title": first }),
                )
                .await
            {
                return Err(unknown(
                    "rename_default_sheet",
                    "sheet_create_with_data_rename_commit_unknown",
                    format!("表格已创建 (nodeId={node})，但重命名默认工作表失败"),
                    &e,
                    json!({ "targetSheetName": first }),
                ));
            }
            if let Err(e) = self
                .sheet_call("table_put", json!({ "nodeId": node, "sheets": specs }))
                .await
            {
                return Err(unknown(
                    "write",
                    "sheet_create_with_data_write_commit_unknown",
                    format!("表格已创建 (nodeId={node})，但写入初始数据失败，服务端提交状态未知"),
                    &e,
                    json!({ "sheetCount": specs.len() }),
                ));
            }
            let ids = match self.sheet_call("get_all_sheets", json!({ "nodeId": node })).await {
                Ok(v) => {
                    let mut m = std::collections::HashMap::new();
                    for s in unwrap_result(&v).get("sheets").and_then(Value::as_array).into_iter().flatten() {
                        let (n, id) = (s_of(s, "name"), s_of(s, "sheetId"));
                        if !n.is_empty() && !id.is_empty() {
                            m.insert(n, id);
                        }
                    }
                    m
                }
                Err(e) => {
                    return Err(unknown("verify_write", "sheet_create_with_data_write_verification_failed", format!("表格已创建 (nodeId={node})，数据已提交但无法回读校验（获取工作表列表失败）"), &e,
                        json!({ "writeRequestSucceeded": true })))
                }
            };
            for spec in specs {
                let name = spec.get("name").and_then(Value::as_str).unwrap_or_default();
                let Some(probe) = first_nonempty_spec_cell(spec) else {
                    continue;
                };
                let Some(sid) = ids.get(name) else {
                    let e = DtError::api(format!("工作表 {name:?} 不在写后列表中"));
                    return Err(unknown("verify_write", "sheet_create_with_data_sheet_missing_after_write", format!("表格已创建 (nodeId={node})，但写入后未找到工作表 {name:?}，其初始数据可能未落盘"), &e,
                        json!({ "sheetName": name, "writeRequestSucceeded": true })));
                };
                if let Err(e) = self.sheet_verify_not_empty(node, sid, &probe).await {
                    return Err(unknown(
                        "verify_write",
                        "sheet_create_with_data_write_verification_failed",
                        format!(
                            "表格已创建 (nodeId={node})，但工作表 {name:?} 的初始数据写入未生效"
                        ),
                        &e,
                        json!({ "sheetName": name, "targetSheetId": sid, "probeRange": probe, "writeRequestSucceeded": true }),
                    ));
                }
            }
        }
        for (i, ops) in styles.iter().enumerate() {
            let target = if values.is_empty() {
                ops.name.clone()
            } else {
                sheet.clone()
            };
            let res = async {
                for (tool, args) in plan_style_ops(node, &target, ops)? {
                    self.sheet_call(tool, args).await.map_err(|e| DtError {
                        message: format!("{tool} 应用失败: {}", e.message),
                        ..e
                    })?;
                }
                Ok::<_, DtError>(())
            }
            .await;
            if let Err(e) = res {
                return Err(cwd_state_error(
                    node,
                    &sheet,
                    "apply_styles",
                    "sheet_create_with_data_style_commit_unknown",
                    "partial_success",
                    format!("表格已创建且数据已写入 (nodeId={node})，但 --styles[{i}] 应用失败"),
                    Some(&e),
                    json!({ "dataWritten": true, "failedStyleIndex": i, "targetSheet": target }),
                ));
            }
        }
        Ok(sheet)
    }
}
