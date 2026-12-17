//! 浮动图片 / 附件上传、图表、评论、条件格式、筛选与筛选视图、透视表、模板、table、版本、公式校验、
//! revision / changeset（dws `sheet_float_image*.go`、`sheet_media.go`、`sheet_chart.go`、`sheet_comment.go` +
//! `comment_base.go`、`sheet_cond_format.go`、`sheet_filter_view.go`、`sheet_pivot_table.go`、`sheet_template.go`、
//! `sheet_table.go`、`sheet_version.go`、`sheet_formula_verify.go`、`sheet_revision.go`）。
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde_json::{json, Map, Value};

use super::builders::{self as b, Obj};
use super::{infer_mime, opt, put_file, read_at_file, req, verr, P};
use crate::bot::ApiResult;
use crate::dingtalk::{files, DtError, DtResult};
use crate::products::oa::common::{done, fail};

const COMMENT: &str = "doc-comment";

/* ------------------------------------------------------------------ */
/* 选项                                                                */
/* ------------------------------------------------------------------ */

/// `create_float_image` 选项（`sheet create-float-image`）。`file` 与 `src` 二选一。
#[derive(Debug, Clone, Default)]
pub struct SheetCreateFloatImageOptions {
    /// 表格文档 ID 或 URL（必填）
    pub node: String,
    /// 工作表 ID 或名称（必填）
    pub sheet_id: String,
    /// 锚点单元格 A1（必填）
    pub range: String,
    /// 本地图片路径（相对 cwd）：先上传再创建
    pub file: Option<String>,
    /// media-upload 得到的 resourceUrl
    pub src: Option<String>,
    /// 宽度像素（必填，正整数）
    pub width: i64,
    /// 高度像素（必填，正整数）
    pub height: i64,
    /// 水平偏移像素（非负）
    pub offset_x: Option<i64>,
    /// 垂直偏移像素（非负）
    pub offset_y: Option<i64>,
}

/// `update_float_image` 选项（`sheet update-float-image`）。file / src / range / width / height / offset 至少一个。
#[derive(Debug, Clone, Default)]
pub struct SheetUpdateFloatImageOptions {
    /// 表格文档 ID 或 URL（必填）
    pub node: String,
    /// 工作表 ID 或名称（必填）
    pub sheet_id: String,
    /// 浮动图片 ID（必填）
    pub float_image_id: String,
    /// 用于替换的本地图片路径（相对 cwd），不能与 src 同时使用
    pub file: Option<String>,
    /// 新的 resourceUrl
    pub src: Option<String>,
    /// 新锚点单元格
    pub range: Option<String>,
    /// 新宽度（正整数）
    pub width: Option<i64>,
    /// 新高度（正整数）
    pub height: Option<i64>,
    /// 新水平偏移（非负）
    pub offset_x: Option<i64>,
    /// 新垂直偏移（非负）
    pub offset_y: Option<i64>,
}

/// `write_image` 选项（`sheet write-image`）。
#[derive(Debug, Clone, Default)]
pub struct SheetWriteImageOptions {
    /// 表格文档 ID 或 URL（必填）
    pub node: String,
    /// 工作表 ID 或名称（必填）
    pub sheet_id: String,
    /// 目标单元格区域（必填）
    pub range: String,
    /// 本地图片路径（相对 cwd）（必填）
    pub file: String,
    /// 显示名称（默认文件名；无扩展名时补上文件扩展名）
    pub name: Option<String>,
    /// MIME 类型（默认按扩展名推断）
    pub mime_type: Option<String>,
    /// 显示宽度
    pub width: Option<i64>,
    /// 显示高度
    pub height: Option<i64>,
}

/// `list_comments` 选项（`sheet comment list`）。
#[derive(Debug, Clone, Default)]
pub struct SheetCommentListOptions {
    /// 表格文档 ID 或 URL（必填）
    pub node: String,
    /// 每页数量（最大 50；dws 默认 50，`Some` 时才发送 pageSize）
    pub limit: Option<i64>,
    /// 分页游标
    pub cursor: Option<String>,
    /// resolved / unresolved
    pub resolve_status: Option<String>,
    /// 工作表 ID 或名称（与 range 一起按单元格过滤）
    pub sheet_id: Option<String>,
    /// 单元格 A1（与 sheet_id 一起按单元格过滤）
    pub range: Option<String>,
}

/// `list_comment_replies` 选项（`sheet comment list-replies`）。
#[derive(Debug, Clone, Default)]
pub struct SheetCommentListRepliesOptions {
    /// 表格文档 ID 或 URL（必填）
    pub node: String,
    /// comment list 返回的 topicId（必填）
    pub topic_id: String,
    /// 父评论 commentKey（必填）
    pub comment_key: String,
    /// 每页最多返回的直接子回复数 1-50（默认 20）
    pub page_size: Option<i64>,
    /// 上一页返回的 nextCursor
    pub page_token: Option<String>,
}

/// `create_cond_format` / `update_cond_format` 选项（`sheet cond-format create|update`）。
#[derive(Debug, Clone, Default)]
pub struct SheetCondFormatOptions {
    /// 表格文档 ID 或 URL（必填）
    pub node: String,
    /// 工作表 ID 或名称（必填）
    pub sheet_id: String,
    /// 规则 ID（update 必填）
    pub rule_id: Option<String>,
    /// 应用范围 JSON 字符串数组，如 `["A1:E10"]`（create 必填）
    pub ranges: Option<String>,
    /// 条件 JSON 对象（只能一种类型），如 `{"numberCondition":{"operator":"greater","value1":"80"}}`（create 必填）
    pub condition: Option<String>,
    /// 单元格样式 JSON 对象
    pub cell_style: Option<String>,
    /// 数据条样式 JSON 对象
    pub data_bar_style: Option<String>,
}

/// `create_filter_view` / `update_filter_view` 选项（`sheet filter-view create|update`）。
#[derive(Debug, Clone, Default)]
pub struct SheetFilterViewOptions {
    /// 表格文档 ID 或 URL（必填）
    pub node: String,
    /// 工作表 ID 或名称（必填）
    pub sheet_id: String,
    /// 筛选视图 ID（update 必填）
    pub filter_view_id: Option<String>,
    /// 名称（create 必填）
    pub name: Option<String>,
    /// 范围 A1（create 必填）
    pub range: Option<String>,
    /// 筛选条件 JSON 数组
    pub criteria: Option<String>,
}

/// `create_pivot_table` 选项（`sheet pivot-table create`）。
#[derive(Debug, Clone, Default)]
pub struct SheetPivotCreateOptions {
    /// 表格文档 ID 或 URL（必填）
    pub node: String,
    /// 数据源区域，带工作表前缀（必填）
    pub source: String,
    /// 透视表配置 JSON 或 `@文件路径`（必填，须有非空 values）
    pub properties: String,
    /// 目标工作表（不传则自动新建）
    pub target_sheet_id: Option<String>,
    /// 放置位置 A1
    pub target_position: Option<String>,
}

/// `list_templates` / `search_templates` 选项（`sheet template list|search`）。
#[derive(Debug, Clone, Default)]
pub struct SheetTemplateListOptions {
    /// 搜索关键词（search 必填）
    pub query: Option<String>,
    /// 模板来源：MY（默认）/ PUBLIC
    pub source: Option<String>,
    /// 返回数量上限（>0 才发送）
    pub limit: Option<i64>,
    /// 分页游标
    pub cursor: Option<String>,
}

/// `apply_template` 选项（`sheet template apply`）。
#[derive(Debug, Clone, Default)]
pub struct SheetTemplateApplyOptions {
    /// 模板 ID（必填）
    pub template_id: String,
    /// 新表格名称
    pub name: Option<String>,
    /// 目标文件夹 ID
    pub folder: Option<String>,
    /// 知识库 ID
    pub workspace: Option<String>,
}

/// `get_table` 选项（`sheet table-get`）。
#[derive(Debug, Clone, Default)]
pub struct SheetTableGetOptions {
    /// 表格文档 ID 或 URL（必填）
    pub node: String,
    /// 工作表 ID 或名称
    pub sheet_id: Option<String>,
    /// 读取范围 A1，可带工作表前缀
    pub range: Option<String>,
    /// 首行不作为表头（`Some` 时发送）
    pub no_header: Option<bool>,
}

/// `verify_formula` 选项（`sheet formula-verify`）。
#[derive(Debug, Clone, Default)]
pub struct SheetFormulaVerifyOptions {
    /// 表格文档 ID 或 URL（必填）
    pub node: String,
    /// 工作表 ID 或名称（与 range 组成单个目标）
    pub sheet_id: Option<String>,
    /// A1 范围（需配合 sheet_id）
    pub range: Option<String>,
    /// 目标 JSON 数组或 `@文件路径`，每项 `{"sheetId":"Sheet1","range":"A1:D100"}`；不能与 sheet_id / range 同时用
    pub targets: Option<String>,
    /// 每种错误最多返回的位置数（正整数）
    pub max_locations_per_error: Option<i64>,
    /// 最多扫描单元格数（正整数）
    pub max_cells: Option<i64>,
    /// 发现公式错误时返回 ok=false（数据仍在 data）
    pub exit_on_error: bool,
}

/* ------------------------------------------------------------------ */
/* 本地文件与上传                                                      */
/* ------------------------------------------------------------------ */

struct LocalFile {
    path: PathBuf,
    name: String,
    mime: String,
    size: u64,
}

fn open_local(
    cwd: &std::path::Path,
    raw: &str,
    flag: &str,
    require_nonempty: bool,
) -> DtResult<LocalFile> {
    let path = files::safe_input_path(cwd, raw)?;
    let md = std::fs::metadata(&path).map_err(|e| verr(format!("无法读取 {flag} {raw:?}: {e}")))?;
    if !md.is_file() {
        return Err(verr(format!("{flag} 必须是普通文件")));
    }
    if require_nonempty && md.len() == 0 {
        return Err(verr(format!("{flag} 不能为空文件")));
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    Ok(LocalFile {
        mime: infer_mime(&name).to_string(),
        path,
        name,
        size: md.len(),
    })
}

/// 显示名：未给则用文件名；给了但没有扩展名时补上文件扩展名。
fn display_name(given: Option<&str>, file_name: &str) -> String {
    match given.filter(|s| !s.is_empty()) {
        None => file_name.to_string(),
        Some(n) => {
            if std::path::Path::new(n).extension().is_none() {
                if let Some(ext) = std::path::Path::new(file_name).extension() {
                    return format!("{n}.{}", ext.to_string_lossy());
                }
            }
            n.to_string()
        }
    }
}

fn cred_body(v: &Value) -> &Value {
    match v.get("result") {
        Some(r) if r.is_object() => r,
        _ => v,
    }
}

/// dws `decodeAttachmentUploadInfo` + `parseAttachmentUploadInfo`：(uploadUrl, resourceId, resourceUrl)。
fn attachment_upload_info(v: &Value) -> DtResult<(String, String, String)> {
    let d = cred_body(v);
    let s = |k: &str| {
        d.get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let (u, mut id, url) = (s("uploadUrl"), s("resourceId"), s("resourceUrl"));
    if id.trim().is_empty() {
        id.clear();
    }
    if u.trim().is_empty() || id.is_empty() {
        return Err(DtError::api(format!(
            "incomplete attachment upload info: uploadUrl={u:?}, resourceId={id:?}"
        )));
    }
    Ok((u, id, url))
}

fn invalid_cred() -> DtError {
    DtError::api("获取浮动图片上传凭证失败：响应格式无效").with_code("MCP_TOOL_ERROR")
}

/// dws `parseFloatImageUploadInfo`：严格校验 uploadUrl（HTTPS）/ resourceId / resourceUrl（站内相对路径）。
fn float_image_upload_info(v: &Value) -> DtResult<(String, String, String)> {
    let d = match v.get("result") {
        None | Some(Value::Null) => v,
        Some(r @ Value::Object(_)) => r,
        Some(_) => return Err(invalid_cred()),
    };
    let s = |k: &str| -> DtResult<String> {
        match d.get(k) {
            None | Some(Value::Null) => Ok(String::new()),
            Some(Value::String(x)) => Ok(x.trim().to_string()),
            Some(_) => Err(invalid_cred()),
        }
    };
    let (u, id, url) = (s("uploadUrl")?, s("resourceId")?, s("resourceUrl")?);
    let no_ctrl = |x: &str| !x.chars().any(char::is_control);
    let id_ok = !id.is_empty() && id.len() <= 4096 && no_ctrl(&id);
    let url_ok = !url.is_empty()
        && url.len() <= 8192
        && no_ctrl(&url)
        && url.starts_with('/')
        && !url.starts_with("//")
        && !url.contains('?')
        && !url.contains('#');
    if u.is_empty() || !id_ok || !url_ok {
        return Err(invalid_cred());
    }
    let bad_url =
        || DtError::validation("浮动图片上传地址无效或不受信任").with_code("INVALID_PARAM");
    let parsed = url::Url::parse(&u).map_err(|_| bad_url())?;
    if parsed.host_str().is_none_or(str::is_empty)
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
    {
        return Err(bad_url());
    }
    if parsed.scheme().eq_ignore_ascii_case("https") {
        return Ok((u, id, url));
    }
    let host = parsed.host_str().unwrap_or_default();
    let loopback = matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]");
    if parsed.scheme().eq_ignore_ascii_case("http")
        && std::env::var("DWS_ALLOW_HTTP_ENDPOINTS").as_deref() == Ok("1")
        && loopback
    {
        return Ok((u, id, url));
    }
    Err(bad_url())
}

fn nonempty_str(o: &Obj, k: &str) -> Option<String> {
    o.get(k)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/* ------------------------------------------------------------------ */
/* 校验                                                                */
/* ------------------------------------------------------------------ */

const CHART_TYPES: &[&str] = &[
    "column",
    "bar",
    "columnstacked",
    "barstacked",
    "line",
    "linestacked",
    "area",
    "areastacked",
    "areapercentstacked",
    "pie",
    "doughnut",
    "scatter",
    "radar",
];

/// dws `validateChartProperties`。
fn validate_chart(p: &Obj) -> DtResult<()> {
    let need_obj = |k: &str| -> DtResult<&Obj> {
        match p.get(k) {
            None | Some(Value::Null) => Err(verr(format!("--properties 缺少必填字段 {k}"))),
            Some(Value::Object(m)) => Ok(m),
            Some(_) => Err(verr(format!("{k} 必须为对象"))),
        }
    };
    let pos = need_obj("position")?;
    for k in ["row", "col"] {
        if !pos.contains_key(k) {
            return Err(verr(format!("position.{k} 为必填字段")));
        }
    }
    let dim = need_obj("dimensions")?;
    for k in ["width", "height"] {
        match dim.get(k) {
            None => return Err(verr(format!("dimensions.{k} 为必填字段"))),
            Some(Value::Number(n)) if n.as_f64().unwrap_or(0.0) <= 0.0 => {
                return Err(verr(format!(
                    "dimensions.{k} 必须为正数，当前值: {}",
                    b::go_fmt(&dim[k])
                )))
            }
            _ => {}
        }
    }
    let chart = need_obj("chart")?;
    let t = match chart.get("type") {
        None | Some(Value::Null) => return Err(verr("chart.type 为必填字段")),
        Some(Value::String(s)) => s,
        Some(_) => return Err(verr("chart.type 必须为字符串")),
    };
    if !CHART_TYPES.contains(&t.trim().to_lowercase().as_str()) {
        return Err(verr(format!("未知的图表类型: {t:?}，可用类型: column/bar/columnStacked/barStacked/line/lineStacked/area/areaStacked/areaPercentStacked/pie/doughnut/scatter/radar")));
    }
    let series = match chart.get("series") {
        None | Some(Value::Null) => return Err(verr("chart.series 为必填字段")),
        Some(Value::Array(a)) => a,
        Some(_) => return Err(verr("chart.series 必须为数组")),
    };
    if series.is_empty() {
        return Err(verr("chart.series 必须至少包含一项"));
    }
    for (i, it) in series.iter().enumerate() {
        let o = it
            .as_object()
            .ok_or_else(|| verr(format!("chart.series[{i}] 必须为对象")))?;
        match o.get("value") {
            None | Some(Value::Null) => {
                return Err(verr(format!("chart.series[{i}].value 为必填字段")))
            }
            Some(Value::Array(a)) if a.is_empty() => {
                return Err(verr(format!("chart.series[{i}].value 不能为空")))
            }
            Some(Value::Array(_)) => {}
            Some(_) => return Err(verr(format!("chart.series[{i}].value 必须为数组"))),
        }
    }
    Ok(())
}

const PIVOT_SUMMARIZE: &[&str] = &[
    "sum",
    "count",
    "average",
    "max",
    "min",
    "product",
    "count_numbers",
    "std_dev",
    "std_dev_p",
    "var",
    "var_p",
    "distinct",
    "median",
];

fn pivot_field(it: &Value, path: &str) -> DtResult<()> {
    let o = it
        .as_object()
        .ok_or_else(|| verr(format!("{path} 必须为对象")))?;
    match o.get("field") {
        None | Some(Value::Null) => Err(verr(format!("{path}.field 为必填字段"))),
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(()),
        Some(_) => Err(verr(format!("{path}.field 必须为非空字符串"))),
    }
}

/// dws `validatePivotTableProperties`（会把 values[].summarize_by 规范成小写）。
fn validate_pivot(p: &mut Obj, require_values: bool) -> DtResult<()> {
    match p.get_mut("values") {
        None | Some(Value::Null) => {
            if require_values {
                return Err(verr("--properties 缺少必填字段 values"));
            }
        }
        Some(Value::Array(vals)) => {
            if require_values && vals.is_empty() {
                return Err(verr("values 必须至少包含一项"));
            }
            for (i, it) in vals.iter_mut().enumerate() {
                pivot_field(it, &format!("values[{i}]"))?;
                let o = it.as_object_mut().unwrap();
                match o.get("summarize_by") {
                    None | Some(Value::Null) => {}
                    Some(Value::String(s)) => {
                        let n = s.trim().to_lowercase();
                        if !PIVOT_SUMMARIZE.contains(&n.as_str()) {
                            return Err(verr(format!("values[{i}].summarize_by 不支持: {s:?}")));
                        }
                        o.insert("summarize_by".into(), json!(n));
                    }
                    Some(_) => return Err(verr(format!("values[{i}].summarize_by 必须为字符串"))),
                }
            }
        }
        Some(_) => return Err(verr("values 必须为数组")),
    }
    for name in ["rows", "columns", "filters"] {
        match p.get(name) {
            None | Some(Value::Null) => {}
            Some(Value::Array(a)) => {
                for (i, it) in a.iter().enumerate() {
                    pivot_field(it, &format!("{name}[{i}]"))?;
                }
            }
            Some(_) => return Err(verr(format!("{name} 必须为数组"))),
        }
    }
    match p.get("collapse") {
        None | Some(Value::Null) | Some(Value::Object(_)) | Some(Value::Array(_)) => Ok(()),
        Some(_) => Err(verr("collapse 必须为对象或数组")),
    }
}

/// dws `commentreaction.Validate`：钉钉表情名称白名单。
fn validate_reaction(v: &str) -> DtResult<()> {
    const OK: &[&str] = &[
        "微笑",
        "可爱",
        "憨笑",
        "色",
        "发呆",
        "老板",
        "傻笑",
        "流泪",
        "害羞",
        "闭嘴",
        "睡",
        "大哭",
        "尴尬",
        "感谢",
        "拒绝",
        "赞",
        "鼓掌",
        "打招呼",
        "666",
        "抱拳",
        "握手",
        "OK",
        "胜利",
        "向左",
        "向右",
        "向上",
        "向下",
        "来呀",
        "一点点",
        "捏住",
        "比心",
        "送花花",
        "加油干",
        "调皮",
        "大笑",
        "惊讶",
        "流汗",
        "奋斗",
        "口罩",
        "生病",
        "吐",
        "难过",
        "抓狂",
        "右哼哼",
        "太阳",
        "月亮",
        "强",
        "弱",
        "彩带",
        "蛋糕",
        "骷髅",
        "撇嘴",
        "鄙视",
        "嘘",
        "思考",
        "亲亲",
        "无奈",
        "感冒",
        "对不起",
        "再见",
        "投降",
        "哼",
        "欠扁",
        "拜托",
        "可怜",
        "舒服",
        "爱意",
        "财迷",
        "迷惑",
        "委屈",
        "灵感",
        "天使",
        "鬼脸",
        "凄凉",
        "郁闷",
        "坏笑",
        "算账",
        "PK",
        "忍者",
        "衰",
        "炸弹",
        "笑哭",
        "嘿嘿",
        "捂脸哭",
        "抠鼻",
        "流鼻血",
        "呲牙",
        "吃瓜",
        "彩虹",
        "耶",
        "发怒",
        "捂眼睛",
        "推眼镜",
        "暗中观察",
        "脑暴",
        "冷笑",
        "热",
        "开心",
        "惊喜",
        "回头",
        "白眼",
        "一团乱麻",
        "黑眼圈",
        "裂开",
        "恭喜",
        "费解",
        "收到",
        "快来",
        "敲打",
        "捧脸",
        "Get",
        "客服",
        "AR",
        "小蜜蜂",
        "虎虎生威",
        "兔飞猛进",
        "龙头老大",
        "蛇来运转",
        "马上来财",
        "专注",
        "忙疯了",
        "等一等",
        "一脸苦笑",
        "王之蔑视",
        "洪荒之力",
        "向左看",
        "向右看",
        "YYDS",
        "这边请",
        "弹射下班",
        "退退退",
        "在吗",
        "让人头大",
        "摊手",
        "抱抱",
        "举手",
        "开车",
        "抱大腿",
        "跪了",
        "鞠躬",
        "选我",
        "元气满满",
        "会议",
        "猫咪",
        "二哈",
        "狗子",
        "三多",
        "承让",
        "撒花",
        "礼物",
        "生日快乐",
        "爱心",
        "心碎",
        "嘴唇",
        "鲜花",
        "残花",
        "干杯",
        "咖啡",
        "奶茶",
        "茶",
        "OKR",
        "KPI",
        "100分",
        "对勾",
        "打叉",
        "气泡",
        "加一",
        "Done",
        "钉子",
        "出差",
        "高铁",
        "火箭",
        "邮件",
        "文档",
        "演示",
        "表格",
        "废纸篓",
        "手机",
        "时间",
        "静音",
        "公文包",
        "地球",
        "碳减排",
        "回收标志",
        "幼苗",
        "红包",
        "锦鲤",
        "福",
        "灯笼",
        "爆竹",
        "烟花",
        "恭喜发财",
        "月饼",
        "鸡腿",
        "休假",
        "火",
        "点赞",
        "平安健康",
        "定胜",
    ];
    if v != v.trim() || !OK.contains(&v) {
        return Err(verr("--reaction/--content 必须是受支持的钉钉表情名称（如 憨笑、鼓掌、比心、赞），不要传 Unicode Emoji 或任意文本")
            .with_code("unsupported_comment_reaction"));
    }
    Ok(())
}

fn mention_ids(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn parse_json<T: serde::de::DeserializeOwned>(raw: &str, flag: &str) -> DtResult<T> {
    serde_json::from_str(raw).map_err(|e| verr(format!("--{flag} JSON 解析失败: {e}")))
}

fn obj(pairs: Vec<(&str, Value)>) -> Obj {
    pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

fn with_node(mut a: Obj, node: &str) -> Value {
    a.insert("nodeId".into(), json!(node));
    Value::Object(a)
}

/* ---------------- revision / changeset ---------------- */

fn rev_err(tool: &str, msg: impl Into<String>, reason: &str) -> DtError {
    let _ = tool;
    DtError::api(msg).with_code(reason)
}

fn non_neg(v: Option<&Value>) -> Result<i64, String> {
    v.and_then(Value::as_u64)
        .filter(|n| *n <= i64::MAX as u64)
        .map(|n| n as i64)
        .ok_or_else(|| "必须是非负整数".to_string())
}

fn check_type(v: Option<&Value>, path: &str, kind: &str) -> Result<(), String> {
    let ok = match (v, kind) {
        (Some(Value::Bool(_)), "boolean") => true,
        (Some(Value::String(_)), "string") => true,
        (Some(Value::Number(_)), "number") => true,
        (Some(Value::Array(_)), "array") => true,
        (Some(Value::Object(_)), "object") => true,
        (None, _) => return Err(format!("{path} 缺少必填字段")),
        _ => false,
    };
    if ok {
        Ok(())
    } else {
        Err(format!("{path} 类型应为 {kind}"))
    }
}

fn check_enum(v: Option<&Value>, path: &str, allowed: &[&str]) -> Result<(), String> {
    check_type(v, path, "string")?;
    let s = v.and_then(Value::as_str).unwrap_or_default();
    if allowed.contains(&s) {
        Ok(())
    } else {
        Err(format!("{path} 取值 {s:?} 不在允许范围内"))
    }
}

/// 已发布 Result Schema 的主要约束（必填字段、类型、枚举）。
fn validate_revision_schema(tool: &str, o: &Obj) -> Result<(), String> {
    check_type(o.get("success"), "$.success", "boolean")?;
    check_type(o.get("logId"), "$.logId", "string")?;
    if o["logId"].as_str().unwrap_or_default().trim().is_empty() {
        return Err("$.logId 不能为空".into());
    }
    if tool == "get_sheet_revision" {
        check_type(o.get("revision"), "$.revision", "number")?;
        non_neg(o.get("revision")).map_err(|e| format!("$.revision {e}"))?;
        return Ok(());
    }
    if o.get("schemaVersion").and_then(Value::as_f64) != Some(2.0) {
        return Err("$.schemaVersion 必须为 2".into());
    }
    check_enum(
        o.get("changeSemantics"),
        "$.changeSemantics",
        &["FORWARD_ONLY"],
    )?;
    for k in ["latestRevision", "startRevision", "endRevision"] {
        check_type(o.get(k), &format!("$.{k}"), "number")?;
    }
    check_type(o.get("summary"), "$.summary", "object")?;
    let s = o["summary"].as_object().unwrap();
    for k in [
        "changeCount",
        "completeChangeCount",
        "partialChangeCount",
        "unsupportedChangeCount",
    ] {
        check_type(s.get(k), &format!("$.summary.{k}"), "number")?;
    }
    for k in ["containsStateReset", "containsIncompleteChanges"] {
        check_type(s.get(k), &format!("$.summary.{k}"), "boolean")?;
    }
    check_type(s.get("affectedSheets"), "$.summary.affectedSheets", "array")?;
    for (i, a) in s["affectedSheets"].as_array().unwrap().iter().enumerate() {
        let p = format!("$.summary.affectedSheets[{i}]");
        check_type(Some(a), &p, "object")?;
        check_type(a.get("sheetId"), &format!("{p}.sheetId"), "string")?;
        if a.get("sheetName").is_some() {
            check_type(a.get("sheetName"), &format!("{p}.sheetName"), "string")?;
        }
        check_type(a.get("ranges"), &format!("{p}.ranges"), "array")?;
        for (j, r) in a["ranges"].as_array().unwrap().iter().enumerate() {
            check_type(Some(r), &format!("{p}.ranges[{j}]"), "string")?;
        }
    }
    check_type(o.get("changesets"), "$.changesets", "array")?;
    let status = ["COMPLETE", "PARTIAL", "UNAVAILABLE"];
    for (i, cs) in o["changesets"].as_array().unwrap().iter().enumerate() {
        let p = format!("$.changesets[{i}]");
        check_type(Some(cs), &p, "object")?;
        check_type(cs.get("revision"), &format!("{p}.revision"), "number")?;
        check_type(cs.get("createTime"), &format!("{p}.createTime"), "string")?;
        check_type(cs.get("isSelfEdit"), &format!("{p}.isSelfEdit"), "boolean")?;
        check_enum(
            cs.get("eventType"),
            &format!("{p}.eventType"),
            &["EDIT", "UNDO", "STATE_RESET"],
        )?;
        check_enum(
            cs.get("detailsStatus"),
            &format!("{p}.detailsStatus"),
            &status,
        )?;
        check_type(cs.get("changes"), &format!("{p}.changes"), "array")?;
        for (j, ch) in cs["changes"].as_array().unwrap().iter().enumerate() {
            let q = format!("{p}.changes[{j}]");
            check_type(Some(ch), &q, "object")?;
            check_type(ch.get("type"), &format!("{q}.type"), "string")?;
            check_type(ch.get("targets"), &format!("{q}.targets"), "array")?;
            for (k, t) in ch["targets"].as_array().unwrap().iter().enumerate() {
                let r = format!("{q}.targets[{k}]");
                check_type(Some(t), &r, "object")?;
                check_enum(
                    t.get("scope"),
                    &format!("{r}.scope"),
                    &["WORKBOOK", "SHEET", "RANGE"],
                )?;
                if t.get("role").is_some() {
                    check_enum(
                        t.get("role"),
                        &format!("{r}.role"),
                        &["AFFECTED", "SOURCE", "DESTINATION"],
                    )?;
                }
            }
            check_type(ch.get("details"), &format!("{q}.details"), "object")?;
            check_enum(
                ch.get("detailsStatus"),
                &format!("{q}.detailsStatus"),
                &status,
            )?;
            check_type(ch.get("omissions"), &format!("{q}.omissions"), "array")?;
        }
    }
    let latest = non_neg(o.get("latestRevision")).map_err(|e| format!("$.latestRevision {e}"))?;
    let start = non_neg(o.get("startRevision")).map_err(|e| format!("$.startRevision {e}"))?;
    let end = non_neg(o.get("endRevision")).map_err(|e| format!("$.endRevision {e}"))?;
    if start > end {
        return Err("$.startRevision 不能大于 $.endRevision".into());
    }
    if end > latest {
        return Err("$.endRevision 不能大于 $.latestRevision".into());
    }
    Ok(())
}

type Summary = (
    i64,
    i64,
    i64,
    i64,
    bool,
    bool,
    Vec<(String, String, Vec<String>)>,
);

fn parse_summary(s: &Obj) -> Result<Summary, String> {
    let mut c = [0i64; 4];
    for (i, k) in [
        "changeCount",
        "completeChangeCount",
        "partialChangeCount",
        "unsupportedChangeCount",
    ]
    .iter()
    .enumerate()
    {
        c[i] = non_neg(s.get(*k)).map_err(|e| format!("$.summary.{k} {e}"))?;
    }
    let sheets = s["affectedSheets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            (
                a["sheetId"].as_str().unwrap_or_default().to_string(),
                a.get("sheetName")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                a["ranges"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| r.as_str().unwrap_or_default().to_string())
                    .collect(),
            )
        })
        .collect();
    Ok((
        c[0],
        c[1],
        c[2],
        c[3],
        s["containsStateReset"].as_bool().unwrap_or(false),
        s["containsIncompleteChanges"].as_bool().unwrap_or(false),
        sheets,
    ))
}

fn summarize(changesets: &[Value]) -> Summary {
    let (mut cc, mut comp, mut part, mut unsup) = (0, 0, 0, 0);
    let (mut reset, mut incomplete) = (false, false);
    let mut acc: BTreeMap<String, (String, BTreeSet<String>)> = BTreeMap::new();
    for cs in changesets {
        reset |= cs.get("eventType").and_then(Value::as_str) == Some("STATE_RESET");
        incomplete |= cs.get("detailsStatus").and_then(Value::as_str) != Some("COMPLETE");
        for ch in cs["changes"].as_array().into_iter().flatten() {
            cc += 1;
            match ch.get("detailsStatus").and_then(Value::as_str) {
                Some("COMPLETE") => comp += 1,
                Some("PARTIAL") => part += 1,
                _ => {}
            }
            if ch.get("type").and_then(Value::as_str) == Some("UNSUPPORTED_CHANGE") {
                unsup += 1;
            }
            for t in ch["targets"].as_array().into_iter().flatten() {
                if t.get("role").and_then(Value::as_str) == Some("SOURCE") {
                    continue;
                }
                let sid = t.get("sheetId").and_then(Value::as_str).unwrap_or_default();
                if sid.trim().is_empty() {
                    continue;
                }
                let e = acc.entry(sid.to_string()).or_default();
                if let Some(n) = t
                    .get("sheetName")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                {
                    e.0 = n.to_string();
                }
                if let Some(r) = t
                    .get("a1Range")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                {
                    e.1.insert(r.to_string());
                }
            }
        }
    }
    let sheets = acc
        .into_iter()
        .map(|(k, (n, r))| (k, n, r.into_iter().collect()))
        .collect();
    (cc, comp, part, unsup, reset, incomplete, sheets)
}

/// dws `validateSheetChangesetAudit`：区间与请求一致、revision 连续、summary 可由 changesets 复算。
fn audit_changeset(start_req: i64, end_req: Option<i64>, o: &Obj) -> Result<(), String> {
    let start = non_neg(o.get("startRevision")).unwrap_or(0);
    let end = non_neg(o.get("endRevision")).unwrap_or(0);
    let latest = non_neg(o.get("latestRevision")).unwrap_or(0);
    if start != start_req {
        return Err(format!(
            "$.startRevision={start}，与请求值 {start_req} 不一致"
        ));
    }
    match end_req {
        Some(e) if end != e => return Err(format!("$.endRevision={end}，与请求值 {e} 不一致")),
        None if end != latest => {
            return Err(format!(
                "省略 endRevision 时 $.endRevision={end}，必须等于 $.latestRevision={latest}"
            ))
        }
        _ => {}
    }
    if end - start > 20 {
        return Err("响应区间超过 20 个 revision".into());
    }
    let cs = o["changesets"].as_array().unwrap();
    if cs.len() as i64 != end - start {
        return Err(format!(
            "$.changesets 数量为 {}，无法完整覆盖 ({start},{end}]",
            cs.len()
        ));
    }
    for (i, c) in cs.iter().enumerate() {
        let r =
            non_neg(c.get("revision")).map_err(|e| format!("$.changesets[{i}].revision {e}"))?;
        let want = start + i as i64 + 1;
        if r != want {
            return Err(format!(
                "$.changesets[{i}].revision={r}，期望连续 revision {want}"
            ));
        }
    }
    let actual = parse_summary(o["summary"].as_object().unwrap())?;
    if actual != summarize(cs) {
        return Err("$.summary 与 $.changesets 复算结果不一致".into());
    }
    Ok(())
}

/// dws `decodeSheetRevisionResult`。
fn decode_revision(tool: &str, data: &Value, start: i64, end: Option<i64>) -> DtResult<Value> {
    let suffix = |o: &Obj| {
        o.get("logId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!(" (logId={s})"))
            .unwrap_or_default()
    };
    let mut o = match data {
        Value::Object(m) if !m.is_empty() => m.clone(),
        Value::Object(_) => {
            return Err(rev_err(
                tool,
                "MCP sheet read tool returned no non-empty text content",
                "empty_tool_response",
            ))
        }
        _ => {
            return Err(rev_err(
                tool,
                "MCP sheet read tool returned a non-object business result",
                "invalid_tool_response",
            ))
        }
    };
    if o.get("success").and_then(Value::as_bool) != Some(true) {
        return Err(rev_err(
            tool,
            "MCP sheet read tool returned a business result without success=true",
            "invalid_tool_response",
        ));
    }
    if tool == "get_sheet_changeset" {
        let r: Result<(), String> = (|| {
            if let Some(enc) = o.get("changesetsJson") {
                let s = enc.as_str().ok_or("changesetsJson 不是字符串")?;
                if s.trim().is_empty() {
                    return Err("changesetsJson 为空".into());
                }
                if s.len() > 2 * 1024 * 1024 {
                    return Err(format!("changesetsJson 超过 {} 字节", 2 * 1024 * 1024));
                }
                let v: Value = serde_json::from_str(s)
                    .map_err(|e| format!("changesetsJson 不是完整 JSON: {e}"))?;
                if !v.is_array() {
                    return Err("changesetsJson 根节点不是数组".into());
                }
                o.insert("changesets".into(), v);
                o.remove("changesetsJson");
                return Ok(());
            }
            match o.get("changesets") {
                Some(Value::Array(_)) => Ok(()),
                Some(_) => Err("changesets 不是数组".into()),
                None => Err("成功响应缺少 changesetsJson".into()),
            }
        })();
        if let Err(e) = r {
            return Err(rev_err(
                tool,
                format!(
                    "MCP sheet read tool returned invalid changeset data: {e}{}",
                    suffix(&o)
                ),
                "invalid_tool_response",
            ));
        }
    }
    if let Err(e) = validate_revision_schema(tool, &o) {
        return Err(rev_err(
            tool,
            format!(
                "MCP sheet read tool returned data that does not match its published result contract: {e}{}",
                suffix(&o)
            ),
            "invalid_tool_response",
        ));
    }
    if tool == "get_sheet_changeset" {
        if let Err(e) = audit_changeset(start, end, &o) {
            return Err(rev_err(tool, format!("MCP sheet read tool returned changeset data that does not match the requested interval or its summary: {e}{}", suffix(&o)), "invalid_tool_response"));
        }
    }
    Ok(Value::Object(o))
}

fn filter_views(data: &Value) -> Vec<Obj> {
    let root = match data.get("result") {
        Some(r) if r.is_object() => r,
        _ => data,
    };
    root.get("filterViews")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_object).cloned().collect())
        .unwrap_or_default()
}

fn find_view(views: Vec<Obj>, id: &str) -> DtResult<Obj> {
    views
        .into_iter()
        .find(|v| {
            v.get("id").and_then(Value::as_str) == Some(id)
                || v.get("filterViewId").and_then(Value::as_str) == Some(id)
        })
        .ok_or_else(|| verr(format!("未找到筛选视图 {id:?}，请检查 --filter-view-id 是否正确（可通过 filter-view list 查看可用 ID）")))
}

impl crate::products::SheetApi<'_> {
    /* ---------------- 上传 ---------------- */

    async fn sheet_upload_credential(
        &self,
        node: &str,
        name: &str,
        size: u64,
        mime: &str,
    ) -> DtResult<Value> {
        self.caller()
            .call(
                "doc",
                "get_doc_attachment_upload_info",
                json!({ "nodeId": node, "fileName": name, "fileSize": size as f64, "mimeType": mime }),
            )
            .await
    }

    /// dws `runFloatImageFileMode`：上传本地图片后把 resourceUrl 作为 src 提交浮动图片变更。
    async fn sheet_float_image_file(
        &self,
        tool: &str,
        label: &str,
        file: &str,
        mut args: Obj,
    ) -> ApiResult {
        let local = match open_local(&self.options().cwd, file, "--file", true) {
            Ok(l) => l,
            Err(e) => return fail(P, tool, e),
        };
        if self.options().dry_run {
            let mut a = args.clone();
            a.insert("src".into(), json!("<resourceUrl-after-upload>"));
            return ApiResult {
                ok: true,
                dry_run: true,
                tool: Some(format!("{P}/{tool}")),
                arguments: Some(Value::Object(a.clone())),
                data: Some(json!({
                    "dry_run": true, "executed": false, "tool": tool, "arguments": a,
                    "local_file": { "path": file, "name": local.name, "mime_type": local.mime, "size": local.size },
                    "stages": ["validate_local_file", "get_upload_credentials", "upload_file", tool],
                })),
                ..Default::default()
            };
        }
        let node = args
            .get("nodeId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let info = match self
            .sheet_upload_credential(&node, &local.name, local.size, &local.mime)
            .await
        {
            Ok(v) => float_image_upload_info(&v),
            Err(e) => Err(e),
        };
        let (upload, rid, rurl) = match info {
            Ok(x) => x,
            Err(e) => return fail("doc", "get_doc_attachment_upload_info", e),
        };
        if let Err(e) = put_file(&upload, &local.path, local.size, Some(&local.mime), true).await {
            let e = DtError {
                message: format!("浮动图片文件上传失败：{}", e.message),
                ..e
            };
            return fail(P, tool, e);
        }
        args.insert("src".into(), json!(rurl));
        let mut r = self.sheet_write(label, tool, Ok(Value::Object(args))).await;
        if !r.ok {
            r.error = Some(format!(
                "图片已上传（resourceId={rid}，resourceUrl={rurl}），但浮动图片操作失败；已有重试可能造成重复创建或更新，请先用 list/get/UI 核验后再重试: {}",
                r.error.clone().unwrap_or_default()
            ));
        }
        r
    }

    /* ---------------- 浮动图片 ---------------- */

    /// 创建浮动图片（dws `sheet create-float-image`）。写操作。
    ///
    /// `src` 模式：`create_float_image {sheetId, src, range, width, height, offsetX?, offsetY?, nodeId}`；
    /// `file` 模式：先 `doc/get_doc_attachment_upload_info` 取凭证并上传，再用返回的 resourceUrl 作为 src。
    pub async fn create_float_image(&self, o: SheetCreateFloatImageOptions) -> ApiResult {
        let tool = "create_float_image";
        let pre = (|| {
            req(&o.node, "node")?;
            req(&o.sheet_id, "sheet-id")?;
            req(&o.range, "range")?;
            if o.file.as_deref().is_some_and(|f| f.trim().is_empty()) {
                return Err(verr("--file 不能为空"));
            }
            let has_file = o.file.as_deref().is_some_and(|f| !f.trim().is_empty());
            let has_src = o.src.as_deref().is_some_and(|s| !s.trim().is_empty());
            if has_file == has_src {
                return Err(verr("--file 与 --src 必须且只能提供一个"));
            }
            if o.width <= 0 {
                return Err(verr(format!("--width 必须为正整数，当前值: {}", o.width)));
            }
            if o.height <= 0 {
                return Err(verr(format!("--height 必须为正整数，当前值: {}", o.height)));
            }
            for (v, k) in [(o.offset_x, "offset-x"), (o.offset_y, "offset-y")] {
                if let Some(n) = v {
                    if n < 0 {
                        return Err(verr(format!("--{k} 不能为负数，当前值: {n}")));
                    }
                }
            }
            Ok(has_file)
        })();
        let has_file = match pre {
            Ok(f) => f,
            Err(e) => return fail(P, tool, e),
        };
        if has_file {
            let mut a = obj(vec![
                ("nodeId", json!(o.node)),
                ("sheetId", json!(o.sheet_id)),
                ("range", json!(o.range)),
                ("width", json!(o.width)),
                ("height", json!(o.height)),
            ]);
            if let Some(n) = o.offset_x {
                a.insert("offsetX".into(), json!(n));
            }
            if let Some(n) = o.offset_y {
                a.insert("offsetY".into(), json!(n));
            }
            return self
                .sheet_float_image_file(
                    tool,
                    "sheet.create_float_image",
                    o.file.as_deref().unwrap_or_default(),
                    a,
                )
                .await;
        }
        let mut i = obj(vec![
            ("sheet-id", json!(o.sheet_id)),
            ("src", json!(o.src)),
            ("range", json!(o.range)),
            ("width", json!(o.width)),
            ("height", json!(o.height)),
        ]);
        if let Some(n) = o.offset_x {
            i.insert("offset-x".into(), json!(n));
        }
        if let Some(n) = o.offset_y {
            i.insert("offset-y".into(), json!(n));
        }
        let args = b::create_float_image(&i).map(|a| with_node(a, &o.node));
        self.sheet_write("sheet.create_float_image", tool, args)
            .await
    }

    /// 获取浮动图片（dws `sheet get-float-image`）。`get_float_image {nodeId, sheetId, floatImageId}`。
    pub async fn get_float_image(
        &self,
        node: &str,
        sheet_id: &str,
        float_image_id: &str,
    ) -> ApiResult {
        let a = (|| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            req(float_image_id, "float-image-id")?;
            Ok(json!({ "nodeId": node, "sheetId": sheet_id, "floatImageId": float_image_id }))
        })();
        self.sheet_read_raw("get_float_image", a).await
    }

    /// 列出浮动图片（dws `sheet list-float-images`）。`list_float_images {nodeId, sheetId}`。
    pub async fn list_float_images(&self, node: &str, sheet_id: &str) -> ApiResult {
        let a = (|| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            Ok(json!({ "nodeId": node, "sheetId": sheet_id }))
        })();
        self.sheet_read_raw("list_float_images", a).await
    }

    /// 更新浮动图片（dws `sheet update-float-image`）。写操作。
    /// `update_float_image {sheetId, floatImageId, src?, range?, width?, height?, offsetX?, offsetY?, nodeId}`；
    /// `file` 模式先上传再用 resourceUrl 作为 src。
    pub async fn update_float_image(&self, o: SheetUpdateFloatImageOptions) -> ApiResult {
        let tool = "update_float_image";
        let pre = (|| {
            if o.file.is_none()
                && o.src.is_none()
                && o.range.is_none()
                && o.width.is_none()
                && o.height.is_none()
                && o.offset_x.is_none()
                && o.offset_y.is_none()
            {
                return Err(verr("--file、--src、--range、--width、--height、--offset-x、--offset-y 至少必须提供一个"));
            }
            if o.file.is_some() && o.src.is_some() {
                return Err(verr("--file 与 --src 不能同时提供"));
            }
            if o.file.as_deref().is_some_and(|f| f.trim().is_empty()) {
                return Err(verr("--file 不能为空"));
            }
            req(&o.node, "node")?;
            req(&o.sheet_id, "sheet-id")?;
            req(&o.float_image_id, "float-image-id")?;
            for (v, k, min) in [
                (o.width, "width", 1),
                (o.height, "height", 1),
                (o.offset_x, "offset-x", 0),
                (o.offset_y, "offset-y", 0),
            ] {
                if let Some(n) = v {
                    if n < min {
                        return Err(verr(if min == 1 {
                            format!("--{k} 必须为正整数，当前值: {n}")
                        } else {
                            format!("--{k} 不能为负数，当前值: {n}")
                        }));
                    }
                }
            }
            Ok(())
        })();
        if let Err(e) = pre {
            return fail(P, tool, e);
        }
        if let Some(f) = &o.file {
            let mut a = obj(vec![
                ("nodeId", json!(o.node)),
                ("sheetId", json!(o.sheet_id)),
                ("floatImageId", json!(o.float_image_id)),
            ]);
            if let Some(r) = &o.range {
                a.insert("range".into(), json!(r));
            }
            for (v, k) in [
                (o.width, "width"),
                (o.height, "height"),
                (o.offset_x, "offsetX"),
                (o.offset_y, "offsetY"),
            ] {
                if let Some(n) = v {
                    a.insert(k.into(), json!(n));
                }
            }
            return self
                .sheet_float_image_file(tool, "sheet.update_float_image", f, a)
                .await;
        }
        let mut i = obj(vec![
            ("sheet-id", json!(o.sheet_id)),
            ("float-image-id", json!(o.float_image_id)),
        ]);
        if let Some(s) = &o.src {
            i.insert("src".into(), json!(s));
        }
        if let Some(r) = &o.range {
            i.insert("range".into(), json!(r));
        }
        for (v, k) in [
            (o.width, "width"),
            (o.height, "height"),
            (o.offset_x, "offset-x"),
            (o.offset_y, "offset-y"),
        ] {
            if let Some(n) = v {
                i.insert(k.into(), json!(n));
            }
        }
        let args = b::update_float_image(&i).map(|a| with_node(a, &o.node));
        self.sheet_write("sheet.update_float_image", tool, args)
            .await
    }

    /// 删除浮动图片（dws `sheet delete-float-image`）。高危写操作。`delete_float_image {nodeId, sheetId, floatImageId}`。
    pub async fn delete_float_image(
        &self,
        node: &str,
        sheet_id: &str,
        float_image_id: &str,
    ) -> ApiResult {
        let a = (|| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            req(float_image_id, "float-image-id")?;
            Ok(json!({ "nodeId": node, "sheetId": sheet_id, "floatImageId": float_image_id }))
        })();
        self.sheet_write("sheet.delete_float_image", "delete_float_image", a)
            .await
    }

    /* ---------------- 附件 / 图片 ---------------- */

    /// 上传附件到表格（dws `sheet media-upload`）。写操作（会上传文件）。
    ///
    /// `doc/get_doc_attachment_upload_info {nodeId, fileName, fileSize, mimeType}` 取凭证 → PUT 文件。
    /// 返回 `{success, resourceId, resourceUrl, fileName, fileSize}`（resourceId 可用于 richText 附件 / 图片）。
    pub async fn upload_media(
        &self,
        node: &str,
        file: &str,
        name: Option<&str>,
        mime_type: Option<&str>,
    ) -> ApiResult {
        let tool = "get_doc_attachment_upload_info";
        let local = (|| {
            req(node, "node")?;
            if file.is_empty() {
                return Err(verr("flag --file is required"));
            }
            open_local(&self.options().cwd, file, "--file", false)
        })();
        let local = match local {
            Ok(l) => l,
            Err(e) => return fail("doc", tool, e),
        };
        let fname = display_name(name, &local.name);
        let mime = mime_type
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| infer_mime(&fname).to_string());
        let preview =
            json!({ "nodeId": node, "fileName": fname, "fileSize": local.size, "mimeType": mime });
        if self.options().dry_run {
            self.log(json!({ "dir": "out", "dryRun": true, "action": "sheet.media_upload", "to": { "nodeId": node } }));
            return ApiResult {
                ok: true,
                dry_run: true,
                tool: Some(format!("doc/{tool}")),
                arguments: Some(preview),
                ..Default::default()
            };
        }
        let res = async {
            let cred = self.sheet_upload_credential(node, &fname, local.size, &mime).await?;
            let (u, rid, rurl) = attachment_upload_info(&cred)?;
            put_file(&u, &local.path, local.size, Some(&mime), false).await?;
            Ok::<_, DtError>(json!({ "success": true, "resourceId": rid, "resourceUrl": rurl, "fileName": fname, "fileSize": local.size }))
        }
        .await;
        match res {
            Ok(v) => {
                self.log(json!({ "dir": "out", "action": "sheet.media_upload", "to": { "nodeId": node } }));
                ApiResult {
                    ok: true,
                    data: Some(v),
                    tool: Some(format!("doc/{tool}")),
                    arguments: Some(preview),
                    ..Default::default()
                }
            }
            Err(e) => {
                self.log(json!({ "dir": "fail", "action": "sheet.media_upload", "to": { "nodeId": node }, "error": e.message }));
                ApiResult {
                    tool: Some(format!("doc/{tool}")),
                    arguments: Some(preview),
                    ..ApiResult::err(&e)
                }
            }
        }
    }

    /// 上传图片并写入单元格（dws `sheet write-image`）。写操作。
    ///
    /// 取凭证 → PUT 文件 → `write_image {nodeId, sheetId, rangeAddress, resourceId, resourceUrl, width?, height?}`。
    pub async fn write_image(&self, o: SheetWriteImageOptions) -> ApiResult {
        let tool = "write_image";
        let local = (|| {
            req(&o.node, "node")?;
            if o.sheet_id.is_empty() {
                return Err(verr("flag --sheet-id is required"));
            }
            if o.range.is_empty() {
                return Err(verr("flag --range is required"));
            }
            if o.file.is_empty() {
                return Err(verr("flag --file is required"));
            }
            open_local(&self.options().cwd, &o.file, "--file", false)
        })();
        let local = match local {
            Ok(l) => l,
            Err(e) => return fail(P, tool, e),
        };
        let fname = display_name(o.name.as_deref(), &local.name);
        let mime = opt(&o.mime_type)
            .map(str::to_string)
            .unwrap_or_else(|| infer_mime(&fname).to_string());
        let mut args = obj(vec![
            ("nodeId", json!(o.node)),
            ("sheetId", json!(o.sheet_id)),
            ("rangeAddress", json!(o.range)),
            ("resourceId", json!("<resourceId-after-upload>")),
            ("resourceUrl", json!("<resourceUrl-after-upload>")),
        ]);
        if let Some(w) = o.width {
            args.insert("width".into(), json!(w));
        }
        if let Some(h) = o.height {
            args.insert("height".into(), json!(h));
        }
        if self.options().dry_run {
            return self
                .sheet_write("sheet.write_image", tool, Ok(Value::Object(args)))
                .await;
        }
        let up = async {
            let cred = self
                .sheet_upload_credential(&o.node, &fname, local.size, &mime)
                .await?;
            let (u, rid, rurl) = attachment_upload_info(&cred)?;
            put_file(&u, &local.path, local.size, Some(&mime), false).await?;
            Ok::<_, DtError>((rid, rurl))
        }
        .await;
        let (rid, rurl) = match up {
            Ok(x) => x,
            Err(e) => return fail("doc", "get_doc_attachment_upload_info", e),
        };
        args.insert("resourceId".into(), json!(rid));
        args.insert("resourceUrl".into(), json!(rurl));
        self.sheet_write("sheet.write_image", tool, Ok(Value::Object(args)))
            .await
    }

    /* ---------------- 图表 ---------------- */

    /// 列出浮动图表（dws `sheet chart list`）。`list_float_charts {nodeId, sheetId, floatChartId?}`。
    pub async fn list_charts(
        &self,
        node: &str,
        sheet_id: &str,
        chart_id: Option<&str>,
    ) -> ApiResult {
        let a = (|| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            let mut a = obj(vec![("nodeId", json!(node)), ("sheetId", json!(sheet_id))]);
            if let Some(c) = chart_id.filter(|s| !s.is_empty()) {
                a.insert("floatChartId".into(), json!(c));
            }
            Ok(Value::Object(a))
        })();
        self.sheet_read_raw("list_float_charts", a).await
    }

    fn chart_props(&self, raw: &str) -> DtResult<Obj> {
        if raw.is_empty() {
            return Err(verr("--properties 为必填参数"));
        }
        let text = read_at_file(&self.options().cwd, raw, "properties", "文件")?;
        let p: Obj = parse_json(&text, "properties")?;
        validate_chart(&p)?;
        Ok(p)
    }

    /// 创建浮动图表（dws `sheet chart create`）。写操作。`properties` 为完整配置 JSON 或 `@文件路径`
    ///（须含 position / dimensions / chart）。`create_float_chart {nodeId, sheetId, properties}`。
    pub async fn create_chart(
        &self,
        node: &str,
        sheet_id: &str,
        properties: &str,
    ) -> ApiResult {
        let a = self.chart_props(properties).and_then(|p| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            Ok(json!({ "nodeId": node, "sheetId": sheet_id, "properties": p }))
        });
        self.sheet_write("sheet.chart_create", "create_float_chart", a)
            .await
    }

    /// 更新浮动图表（dws `sheet chart update`，PUT 语义整体覆盖）。写操作。
    /// `update_float_chart {nodeId, sheetId, floatChartId, properties}`。
    pub async fn update_chart(
        &self,
        node: &str,
        sheet_id: &str,
        chart_id: &str,
        properties: &str,
    ) -> ApiResult {
        let a = self.chart_props(properties).and_then(|p| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            req(chart_id, "chart-id")?;
            Ok(json!({ "nodeId": node, "sheetId": sheet_id, "floatChartId": chart_id, "properties": p }))
        });
        self.sheet_write("sheet.chart_update", "update_float_chart", a)
            .await
    }

    /// 删除浮动图表（dws `sheet chart delete`）。高危写操作。`delete_float_chart {sheetId, floatChartId, nodeId}`。
    pub async fn delete_chart(
        &self,
        node: &str,
        sheet_id: &str,
        chart_id: &str,
    ) -> ApiResult {
        let a = req(node, "node").and_then(|_| {
            b::object_delete(
                &obj(vec![
                    ("sheet-id", json!(sheet_id)),
                    ("chart-id", json!(chart_id)),
                ]),
                "chart-id",
                "floatChartId",
            )
            .map(|a| with_node(a, node))
        });
        self.sheet_write("sheet.chart_delete", "delete_float_chart", a)
            .await
    }

    /* ---------------- 评论（doc-comment） ---------------- */

    /// 列出表格评论（dws `sheet comment list`）。
    /// `doc-comment/list_sheet_comments {nodeId, pageSize?, nextToken?, resolveStatus?, sheetId?, range?}`。
    pub async fn list_comments(&self, o: SheetCommentListOptions) -> ApiResult {
        let a = req(&o.node, "node").map(|_| {
            let mut a = obj(vec![("nodeId", json!(o.node))]);
            if let Some(n) = o.limit {
                a.insert("pageSize".into(), json!(n));
            }
            for (k, v) in [
                ("nextToken", &o.cursor),
                ("resolveStatus", &o.resolve_status),
                ("sheetId", &o.sheet_id),
                ("range", &o.range),
            ] {
                if let Some(s) = opt(v) {
                    a.insert(k.into(), json!(s));
                }
            }
            Value::Object(a)
        });
        self.sheet_read_on(COMMENT, "list_sheet_comments", a).await
    }

    /// 在单元格上创建评论（dws `sheet comment create`）。写操作。
    /// `doc-comment/create_sheet_comment {nodeId, content, sheetId, range, mentionedUserIds?}`（mention 为逗号分隔 uid）。
    pub async fn create_comment(
        &self,
        node: &str,
        sheet_id: &str,
        range: &str,
        content: &str,
        mention: Option<&str>,
    ) -> ApiResult {
        let a = (|| {
            req(node, "node")?;
            req(content, "content")?;
            req(sheet_id, "sheet-id")?;
            req(range, "range")?;
            let mut a = obj(vec![
                ("nodeId", json!(node)),
                ("content", json!(content)),
                ("sheetId", json!(sheet_id)),
                ("range", json!(range)),
            ]);
            if let Some(m) = mention.filter(|s| !s.is_empty()) {
                a.insert("mentionedUserIds".into(), json!(mention_ids(m)));
            }
            Ok(Value::Object(a))
        })();
        self.sheet_write_on("sheet.comment_create", COMMENT, "create_sheet_comment", a)
            .await
    }

    /// 回复评论（dws `sheet comment reply`）。写操作。`emoji`=true 时 content 必须是钉钉表情名称。
    /// `doc-comment/reply_comment {nodeId, content, replyCommentKey, emoji?, mentionedUserIds?}`。
    pub async fn reply_comment(
        &self,
        node: &str,
        comment_key: &str,
        content: &str,
        emoji: bool,
        mention: Option<&str>,
    ) -> ApiResult {
        let a = (|| {
            req(node, "node")?;
            req(content, "content")?;
            req(comment_key, "comment-key")?;
            let mut a = obj(vec![
                ("nodeId", json!(node)),
                ("content", json!(content)),
                ("replyCommentKey", json!(comment_key)),
            ]);
            if emoji {
                validate_reaction(content)?;
                a.insert("emoji".into(), json!(true));
            }
            if let Some(m) = mention.filter(|s| !s.is_empty()) {
                a.insert("mentionedUserIds".into(), json!(mention_ids(m)));
            }
            Ok(Value::Object(a))
        })();
        self.sheet_write_on("sheet.comment_reply", COMMENT, "reply_comment", a)
            .await
    }

    /// 更新评论内容（dws `sheet comment update`）。写操作。`doc-comment/update_comment {nodeId, commentKey, content}`。
    pub async fn update_comment(
        &self,
        node: &str,
        comment_key: &str,
        content: &str,
    ) -> ApiResult {
        let a = (|| {
            req(node, "node")?;
            req(content, "content")?;
            req(comment_key, "comment-key")?;
            Ok(json!({ "nodeId": node, "commentKey": comment_key, "content": content }))
        })();
        self.sheet_write_on("sheet.comment_update", COMMENT, "update_comment", a)
            .await
    }

    /// 删除评论（dws `sheet comment delete`）。高危写操作。`doc-comment/delete_comment {nodeId, commentKey}`。
    pub async fn delete_comment(&self, node: &str, comment_key: &str) -> ApiResult {
        let a = (|| {
            req(node, "node")?;
            req(comment_key, "comment-key")?;
            Ok(json!({ "nodeId": node, "commentKey": comment_key }))
        })();
        self.sheet_write_on("sheet.comment_delete", COMMENT, "delete_comment", a)
            .await
    }

    /// 按 topicId:commentKey 批量查询评论详情（dws `sheet comment batch-query`），最多 100 条。
    /// `doc-comment/batch_query_comments {nodeId, comments:[{topicId, commentKey}]}`。
    pub async fn batch_get_comments(
        &self,
        node: &str,
        comment_refs: &[String],
    ) -> ApiResult {
        let a = (|| {
            req(node, "node")?;
            if comment_refs.is_empty() {
                return Err(verr("missing required flag(s): --comment-ref"));
            }
            if comment_refs.len() > 100 {
                return Err(verr(format!(
                    "--comment-ref 最多可传 100 条，当前为 {} 条",
                    comment_refs.len()
                )));
            }
            let mut refs = Vec::new();
            for (i, raw) in comment_refs.iter().enumerate() {
                let t = raw.trim();
                let mut parts = t.splitn(2, ':');
                let (tp, ck) = (
                    parts.next().unwrap_or_default().trim(),
                    parts.next().map(str::trim),
                );
                match ck {
                    Some(ck) if !tp.is_empty() && !ck.is_empty() => {
                        refs.push(json!({ "topicId": tp, "commentKey": ck }))
                    }
                    _ => {
                        return Err(verr(format!(
                            "invalid --comment-ref[{i}] {raw:?}: expected topicId:commentKey"
                        )))
                    }
                }
            }
            Ok(json!({ "nodeId": node, "comments": refs }))
        })();
        self.sheet_read_on(COMMENT, "batch_query_comments", a).await
    }

    async fn sheet_comment_status(&self, node: &str, comment_key: &str, tool: &str) -> ApiResult {
        let a = (|| {
            req(node, "node")?;
            req(comment_key, "comment-key")?;
            Ok(json!({ "nodeId": node, "commentKey": comment_key }))
        })();
        self.sheet_write_on(&format!("sheet.comment_{tool}"), COMMENT, tool, a)
            .await
    }

    /// 将评论标记为已解决（dws `sheet comment resolve`）。写操作。`doc-comment/resolve_comment {nodeId, commentKey}`。
    pub async fn resolve_comment(&self, node: &str, comment_key: &str) -> ApiResult {
        self.sheet_comment_status(node, comment_key, "resolve_comment")
            .await
    }

    /// 将已解决评论恢复为未解决（dws `sheet comment restore`）。写操作。`doc-comment/restore_comment {nodeId, commentKey}`。
    pub async fn restore_comment(&self, node: &str, comment_key: &str) -> ApiResult {
        self.sheet_comment_status(node, comment_key, "restore_comment")
            .await
    }

    /// 用钉钉表情回复评论（dws `sheet comment react-reply`）。写操作。
    /// `doc-comment/reply_comment {nodeId, replyCommentKey, content:<表情名>, emoji:true}`。
    pub async fn react_comment(
        &self,
        node: &str,
        comment_key: &str,
        reaction: &str,
    ) -> ApiResult {
        let a = (|| {
            req(node, "node")?;
            req(comment_key, "comment-key")?;
            req(reaction, "reaction")?;
            validate_reaction(reaction)?;
            Ok(
                json!({ "nodeId": node, "replyCommentKey": comment_key, "content": reaction, "emoji": true }),
            )
        })();
        self.sheet_write_on("sheet.comment_react_reply", COMMENT, "reply_comment", a)
            .await
    }

    /// 分页读取评论的直接子回复（dws `sheet comment list-replies`）。
    ///
    /// `doc-comment/list_replies {nodeId, topicId, commentKey, pageSize, pageToken?}`；严格校验 scope=DIRECT、
    /// complete / nextPageToken / scannedCount / stopReason。返回
    /// `{nodeId, scope, topicId, commentKey, replies, complete, scannedCount, stopReason, nextCursor}`。
    pub async fn list_comment_replies(&self, o: SheetCommentListRepliesOptions) -> ApiResult {
        let tool = "list_replies";
        let (node, topic, key) = (
            o.node.trim().to_string(),
            o.topic_id.trim().to_string(),
            o.comment_key.trim().to_string(),
        );
        let token = o
            .page_token
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .to_string();
        let a = (|| {
            req(&node, "node")?;
            req(&topic, "topic-id")?;
            req(&key, "comment-key")?;
            let size = o.page_size.unwrap_or(20);
            if !(1..=50).contains(&size) {
                return Err(verr("--page-size 必须在 1-50 之间").with_code("INVALID_PARAM"));
            }
            let mut a = obj(vec![
                ("nodeId", json!(node)),
                ("topicId", json!(topic)),
                ("commentKey", json!(key)),
                ("pageSize", json!(size)),
            ]);
            if !token.is_empty() {
                a.insert("pageToken".into(), json!(token));
            }
            Ok(Value::Object(a))
        })();
        let r = self.sheet_read_on(COMMENT, tool, a).await;
        if !r.ok {
            return r;
        }
        let bad = |m: String| {
            fail(
                COMMENT,
                tool,
                DtError::api(format!("{tool} 返回结构异常：{m}")).with_code("MCP_TOOL_ERROR"),
            )
        };
        let data = r.data.unwrap_or(Value::Null);
        let p = match data.get("result") {
            Some(Value::Object(m)) => m.clone(),
            _ => match data {
                Value::Object(m) => m,
                _ => return bad("返回不是有效 JSON".into()),
            },
        };
        if nonempty_str(&p, "scope").as_deref() != Some("DIRECT") {
            return bad("scope 必须为 DIRECT".into());
        }
        let Some(complete) = p.get("complete").and_then(Value::as_bool) else {
            return bad("缺少布尔字段 complete".into());
        };
        let items = match p.get("replyList") {
            None => return bad("缺少 replyList 数组".into()),
            Some(Value::Null) => vec![],
            Some(Value::Array(a)) => a.clone(),
            Some(_) => return bad("回复列表不是数组".into()),
        };
        let mut replies = Vec::with_capacity(items.len());
        for (i, it) in items.iter().enumerate() {
            let Some(m) = it.as_object() else {
                return bad(format!("replies[{i}] 不是对象"));
            };
            let Some(ck) = nonempty_str(m, "commentKey") else {
                return bad(format!("replies[{i}] 缺少 commentKey"));
            };
            let Some(rk) = nonempty_str(m, "replyToCommentKey") else {
                return bad(format!("replies[{i}] 缺少 replyToCommentKey"));
            };
            let Some(emoji) = m.get("isEmoji").and_then(Value::as_bool) else {
                return bad(format!("replies[{i}] 缺少布尔字段 isEmoji"));
            };
            let mut pr = obj(vec![
                ("commentKey", json!(ck)),
                ("replyToCommentKey", json!(rk)),
                ("isEmoji", json!(emoji)),
            ]);
            for k in ["content", "creatorId", "createTime", "updateTime"] {
                if let Some(v) = m.get(k) {
                    pr.insert(k.into(), v.clone());
                }
            }
            replies.push(Value::Object(pr));
        }
        let mut next = match p.get("nextPageToken") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.trim().to_string(),
            Some(_) => return bad("nextPageToken 不是字符串".into()),
        };
        let page_err = |m: &str| {
            fail(
                COMMENT,
                tool,
                DtError::api(m).with_code("CONTENT_TRUNCATED"),
            )
        };
        if complete {
            next.clear();
        } else if next.is_empty() {
            return page_err("服务端返回 complete=false 但没有 nextPageToken");
        }
        if !complete && token == next {
            return page_err("服务端分页游标未前进");
        }
        let Some(scanned) = p
            .get("scannedCount")
            .and_then(Value::as_f64)
            .filter(|f| *f >= 0.0 && f.fract() == 0.0)
        else {
            return bad("scannedCount 必须为非负整数".into());
        };
        let stop = nonempty_str(&p, "stopReason").unwrap_or_default();
        if !["END", "PAGE_SIZE", "SCAN_LIMIT", "TIME_LIMIT"].contains(&stop.as_str()) {
            return bad("stopReason 非法".into());
        }
        done(
            COMMENT,
            tool,
            json!({
                "nodeId": o.node.trim(), "scope": "DIRECT", "topicId": o.topic_id.trim(), "commentKey": o.comment_key.trim(),
                "replies": replies, "complete": complete, "scannedCount": scanned as i64, "stopReason": stop,
                "nextCursor": if complete { Value::Null } else { json!(next) },
            }),
        )
    }

    /* ---------------- 条件格式 ---------------- */

    /// 查询条件格式（dws `sheet cond-format list`）。`get_cond_format {nodeId, sheetId, ruleId?}`。
    pub async fn list_cond_formats(
        &self,
        node: &str,
        sheet_id: &str,
        rule_id: Option<&str>,
    ) -> ApiResult {
        let a = (|| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            let mut a = obj(vec![("nodeId", json!(node)), ("sheetId", json!(sheet_id))]);
            if let Some(r) = rule_id.filter(|s| !s.is_empty()) {
                a.insert("ruleId".into(), json!(r));
            }
            Ok(Value::Object(a))
        })();
        self.sheet_read_raw("get_cond_format", a).await
    }

    fn cond_input(o: &SheetCondFormatOptions, update: bool) -> DtResult<Obj> {
        let mut i = obj(vec![("sheet-id", json!(o.sheet_id))]);
        if update {
            i.insert(
                "rule-id".into(),
                json!(o.rule_id.clone().unwrap_or_default()),
            );
        }
        if !update || o.ranges.is_some() {
            let r: Vec<String> = parse_json(o.ranges.as_deref().unwrap_or_default(), "ranges")?;
            if !update && r.is_empty() {
                return Err(verr("--ranges 至少包含 1 个范围"));
            }
            i.insert("ranges".into(), json!(r));
        }
        if !update || o.condition.is_some() {
            let c: Value = parse_json(o.condition.as_deref().unwrap_or_default(), "condition")?;
            if !c.is_object() && !c.is_null() {
                return Err(verr("--condition JSON 解析失败: 必须是 JSON 对象"));
            }
            i.insert("condition".into(), c);
        }
        for (v, k) in [
            (&o.cell_style, "cell-style"),
            (&o.data_bar_style, "data-bar-style"),
        ] {
            let given = if update {
                v.is_some()
            } else {
                opt(v).is_some()
            };
            if given {
                let x: Value = parse_json(v.as_deref().unwrap_or_default(), k)?;
                if !x.is_object() && !x.is_null() {
                    return Err(verr(format!("--{k} JSON 解析失败: 必须是 JSON 对象")));
                }
                i.insert(k.into(), x);
            }
        }
        Ok(i)
    }

    /// 创建条件格式（dws `sheet cond-format create`）。写操作。
    /// `create_cond_format {sheetId, ranges, <条件类型>:{...}, cellStyle?, dataBarStyle?, nodeId}`。
    pub async fn create_cond_format(&self, o: SheetCondFormatOptions) -> ApiResult {
        let a = req(&o.node, "node")
            .and_then(|_| Self::cond_input(&o, false))
            .and_then(|i| b::cond_format(&i, false).map(|a| with_node(a, &o.node)));
        self.sheet_write("sheet.cond_format_create", "create_cond_format", a)
            .await
    }

    /// 更新条件格式（dws `sheet cond-format update`）。写操作；ranges / condition / cell_style / data_bar_style 至少一个。
    pub async fn update_cond_format(&self, o: SheetCondFormatOptions) -> ApiResult {
        let a = (|| {
            req(&o.node, "node")?;
            if o.ranges.is_none()
                && o.condition.is_none()
                && o.cell_style.is_none()
                && o.data_bar_style.is_none()
            {
                return Err(verr(
                    "--ranges、--condition、--cell-style、--data-bar-style 至少需要传入一个",
                ));
            }
            let i = Self::cond_input(&o, true)?;
            b::cond_format(&i, true).map(|a| with_node(a, &o.node))
        })();
        self.sheet_write("sheet.cond_format_update", "update_cond_format", a)
            .await
    }

    /// 删除条件格式（dws `sheet cond-format delete`）。高危写操作。`delete_cond_format {sheetId, ruleId, nodeId}`。
    pub async fn delete_cond_format(
        &self,
        node: &str,
        sheet_id: &str,
        rule_id: &str,
    ) -> ApiResult {
        let a = req(node, "node").and_then(|_| {
            b::object_delete(
                &obj(vec![
                    ("sheet-id", json!(sheet_id)),
                    ("rule-id", json!(rule_id)),
                ]),
                "rule-id",
                "ruleId",
            )
            .map(|a| with_node(a, node))
        });
        self.sheet_write("sheet.cond_format_delete", "delete_cond_format", a)
            .await
    }

    /* ---------------- 全局筛选 ---------------- */

    /// 获取全局筛选（dws `sheet filter get`）。`get_filter {nodeId, sheetId}`。
    pub async fn get_filter(&self, node: &str, sheet_id: &str) -> ApiResult {
        let a = (|| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            Ok(json!({ "nodeId": node, "sheetId": sheet_id }))
        })();
        self.sheet_read_raw("get_filter", a).await
    }

    /// 创建全局筛选（dws `sheet filter create`）。写操作。`criteria` 为 JSON 数组（可选）。
    /// `create_filter {sheetId, range, criteria?, nodeId}`。
    pub async fn create_filter(
        &self,
        node: &str,
        sheet_id: &str,
        range: &str,
        criteria: Option<&str>,
    ) -> ApiResult {
        let a = (|| {
            req(node, "node")?;
            let mut i = obj(vec![("sheet-id", json!(sheet_id)), ("range", json!(range))]);
            if let Some(c) = criteria.filter(|s| !s.is_empty()) {
                let v: Vec<Value> = parse_json(c, "criteria")?;
                i.insert("criteria".into(), Value::Array(v));
            }
            b::create_filter(&i).map(|a| with_node(a, node))
        })();
        self.sheet_write("sheet.filter_create", "create_filter", a)
            .await
    }

    /// 删除全局筛选（dws `sheet filter delete`）。高危写操作。`delete_filter {sheetId, nodeId}`。
    pub async fn delete_filter(&self, node: &str, sheet_id: &str) -> ApiResult {
        let a = req(node, "node").and_then(|_| {
            b::sheet_id_only(&obj(vec![("sheet-id", json!(sheet_id))])).map(|a| with_node(a, node))
        });
        self.sheet_write("sheet.filter_delete", "delete_filter", a)
            .await
    }

    /// 更新全局筛选条件（dws `sheet filter update`）。写操作。`criteria` 为 JSON 数组（必填，可为空数组）。
    /// `update_filter {sheetId, criteria, nodeId}`。
    pub async fn update_filter(
        &self,
        node: &str,
        sheet_id: &str,
        criteria: &str,
    ) -> ApiResult {
        let a = (|| {
            req(node, "node")?;
            let v: Vec<Value> = parse_json(criteria, "criteria")?;
            b::update_filter(
                &obj(vec![
                    ("sheet-id", json!(sheet_id)),
                    ("criteria", Value::Array(v)),
                ]),
                false,
            )
            .map(|a| with_node(a, node))
        })();
        self.sheet_write("sheet.filter_update", "update_filter", a)
            .await
    }

    /// 清除某列筛选条件（dws `sheet filter clear-criteria`）。写操作。`clear_filter_criteria {nodeId, sheetId, column}`。
    pub async fn clear_filter_criteria(
        &self,
        node: &str,
        sheet_id: &str,
        column: i64,
    ) -> ApiResult {
        let a = (|| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            Ok(json!({ "nodeId": node, "sheetId": sheet_id, "column": column }))
        })();
        self.sheet_write("sheet.filter_clear_criteria", "clear_filter_criteria", a)
            .await
    }

    /// 按列排序筛选区域（dws `sheet filter sort`）。写操作。`ascending` 默认 true。
    /// `sort_filter {nodeId, sheetId, field:{column, ascending}}`。
    pub async fn sort_by_filter(
        &self,
        node: &str,
        sheet_id: &str,
        column: i64,
        ascending: Option<bool>,
    ) -> ApiResult {
        let a = (|| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            Ok(
                json!({ "nodeId": node, "sheetId": sheet_id, "field": { "column": column, "ascending": ascending.unwrap_or(true) } }),
            )
        })();
        self.sheet_write("sheet.filter_sort", "sort_filter", a)
            .await
    }

    /* ---------------- 筛选视图 ---------------- */

    /// 列出筛选视图（dws `sheet filter-view list`）。`get_filter_views {nodeId, sheetId}`。
    pub async fn list_filter_views(&self, node: &str, sheet_id: &str) -> ApiResult {
        let a = (|| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            Ok(json!({ "nodeId": node, "sheetId": sheet_id }))
        })();
        self.sheet_read_raw("get_filter_views", a).await
    }

    fn fv_criteria(raw: &Option<String>, i: &mut Obj) -> DtResult<()> {
        if let Some(c) = raw {
            let v: Vec<Value> = parse_json(c, "criteria")?;
            i.insert("criteria".into(), Value::Array(v));
        }
        Ok(())
    }

    /// 创建筛选视图（dws `sheet filter-view create`）。写操作。`create_filter_view {sheetId, name, range, criteria?, nodeId}`。
    pub async fn create_filter_view(&self, o: SheetFilterViewOptions) -> ApiResult {
        let a = (|| {
            req(&o.node, "node")?;
            let mut i = obj(vec![
                ("sheet-id", json!(o.sheet_id)),
                ("name", json!(o.name.clone().unwrap_or_default())),
                ("range", json!(o.range.clone().unwrap_or_default())),
            ]);
            Self::fv_criteria(&o.criteria.clone().filter(|s| !s.is_empty()), &mut i)?;
            b::create_filter_view(&i).map(|a| with_node(a, &o.node))
        })();
        self.sheet_write("sheet.filter_view_create", "create_filter_view", a)
            .await
    }

    /// 更新筛选视图（dws `sheet filter-view update`）。写操作；name / range / criteria 至少一个。
    /// `update_filter_view {sheetId, filterViewId, name?, range?, criteria?, nodeId}`。
    pub async fn update_filter_view(&self, o: SheetFilterViewOptions) -> ApiResult {
        let a = (|| {
            req(&o.node, "node")?;
            if o.name.is_none() && o.range.is_none() && o.criteria.is_none() {
                return Err(verr("--name、--range、--criteria 至少需要传入一个"));
            }
            let mut i = obj(vec![
                ("sheet-id", json!(o.sheet_id)),
                (
                    "filter-view-id",
                    json!(o.filter_view_id.clone().unwrap_or_default()),
                ),
            ]);
            if let Some(n) = &o.name {
                i.insert("name".into(), json!(n));
            }
            if let Some(r) = &o.range {
                i.insert("range".into(), json!(r));
            }
            Self::fv_criteria(&o.criteria, &mut i)?;
            b::update_filter_view(&i).map(|a| with_node(a, &o.node))
        })();
        self.sheet_write("sheet.filter_view_update", "update_filter_view", a)
            .await
    }

    /// 删除筛选视图（dws `sheet filter-view delete`）。高危写操作。`delete_filter_view {sheetId, filterViewId, nodeId}`。
    pub async fn delete_filter_view(
        &self,
        node: &str,
        sheet_id: &str,
        filter_view_id: &str,
    ) -> ApiResult {
        let a = req(node, "node").and_then(|_| {
            b::object_delete(
                &obj(vec![
                    ("sheet-id", json!(sheet_id)),
                    ("filter-view-id", json!(filter_view_id)),
                ]),
                "filter-view-id",
                "filterViewId",
            )
            .map(|a| with_node(a, node))
        });
        self.sheet_write("sheet.filter_view_delete", "delete_filter_view", a)
            .await
    }

    /// 设置筛选视图某列条件（dws `sheet filter-view update-criteria`）。写操作。`filter_criteria` 为 JSON 对象。
    /// `set_filter_view_criteria {nodeId, sheetId, filterViewId, column, filterCriteria}`。
    pub async fn update_filter_view_criteria(
        &self,
        node: &str,
        sheet_id: &str,
        filter_view_id: &str,
        column: i64,
        filter_criteria: &str,
    ) -> ApiResult {
        let a = (|| {
            if column < 0 {
                return Err(verr(format!("--column 不能为负数，当前值: {column}")));
            }
            let fc: Value = parse_json(filter_criteria, "filter-criteria")?;
            if !fc.is_object() && !fc.is_null() {
                return Err(verr("--filter-criteria JSON 解析失败: 必须是 JSON 对象"));
            }
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            req(filter_view_id, "filter-view-id")?;
            Ok(
                json!({ "nodeId": node, "sheetId": sheet_id, "filterViewId": filter_view_id, "column": column, "filterCriteria": fc }),
            )
        })();
        self.sheet_write(
            "sheet.filter_view_update_criteria",
            "set_filter_view_criteria",
            a,
        )
        .await
    }

    /// 清除筛选视图某列条件（dws `sheet filter-view delete-criteria`）。高危写操作。
    /// `clear_filter_view_criteria {nodeId, sheetId, filterViewId, column}`。
    pub async fn delete_filter_view_criteria(
        &self,
        node: &str,
        sheet_id: &str,
        filter_view_id: &str,
        column: i64,
    ) -> ApiResult {
        let a = (|| {
            if column < 0 {
                return Err(verr(format!("--column 不能为负数，当前值: {column}")));
            }
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            req(filter_view_id, "filter-view-id")?;
            Ok(
                json!({ "nodeId": node, "sheetId": sheet_id, "filterViewId": filter_view_id, "column": column }),
            )
        })();
        self.sheet_write(
            "sheet.filter_view_delete_criteria",
            "clear_filter_view_criteria",
            a,
        )
        .await
    }

    async fn sheet_fetch_view(
        &self,
        node: &str,
        sheet_id: &str,
        id: &str,
    ) -> Result<Obj, ApiResult> {
        let tool = "get_filter_views";
        for (v, f) in [
            (node, "node"),
            (sheet_id, "sheet-id"),
            (id, "filter-view-id"),
        ] {
            if let Err(e) = req(v, f) {
                return Err(fail(P, tool, e));
            }
        }
        let r = self
            .read(P, tool, json!({ "nodeId": node, "sheetId": sheet_id }))
            .await;
        if !r.ok {
            return Err(r);
        }
        let data = r.data.unwrap_or(Value::Null);
        if data.as_object().is_some_and(|m| m.is_empty()) {
            return Err(fail(P, tool, DtError::api("get_filter_views 返回为空")));
        }
        find_view(filter_views(&data), id).map_err(|e| fail(P, tool, e))
    }

    /// 获取单个筛选视图详情（dws `sheet filter-view info`）：读取 `get_filter_views` 后按 id / filterViewId 查找。
    pub async fn get_filter_view(
        &self,
        node: &str,
        sheet_id: &str,
        filter_view_id: &str,
    ) -> ApiResult {
        match self.sheet_fetch_view(node, sheet_id, filter_view_id).await {
            Ok(v) => done(P, "get_filter_views", Value::Object(v)),
            Err(r) => r,
        }
    }

    /// 列出筛选视图所有列条件（dws `sheet filter-view list-criteria`）：返回 criteria 对象（无条件时为 `{}`）。
    pub async fn list_filter_view_criteria(
        &self,
        node: &str,
        sheet_id: &str,
        filter_view_id: &str,
    ) -> ApiResult {
        match self.sheet_fetch_view(node, sheet_id, filter_view_id).await {
            Ok(v) => {
                let c = v
                    .get("criteria")
                    .and_then(Value::as_object)
                    .filter(|m| !m.is_empty())
                    .cloned()
                    .unwrap_or_default();
                done(P, "get_filter_views", Value::Object(c))
            }
            Err(r) => r,
        }
    }

    /// 获取筛选视图单列条件（dws `sheet filter-view get-criteria`）：返回 `criteria["<column>"]`。
    pub async fn get_filter_view_criteria(
        &self,
        node: &str,
        sheet_id: &str,
        filter_view_id: &str,
        column: i64,
    ) -> ApiResult {
        let tool = "get_filter_views";
        if column < 0 {
            return fail(
                P,
                tool,
                verr(format!("--column 不能为负数，当前值: {column}")),
            );
        }
        let v = match self.sheet_fetch_view(node, sheet_id, filter_view_id).await {
            Ok(v) => v,
            Err(r) => return r,
        };
        let Some(c) = v
            .get("criteria")
            .and_then(Value::as_object)
            .filter(|m| !m.is_empty())
        else {
            return fail(
                P,
                tool,
                verr(format!("筛选视图 {filter_view_id:?} 没有设置任何筛选条件")),
            );
        };
        match c.get(&column.to_string()) {
            Some(x) => done(P, tool, x.clone()),
            None => fail(P, tool, verr(format!("筛选视图 {filter_view_id:?} 的第 {column} 列没有设置筛选条件（可通过 list-criteria 查看已设置条件的列）"))),
        }
    }

    /* ---------------- 透视表 ---------------- */

    /// 列出透视表（dws `sheet pivot-table list`）。`list_pivot_tables {nodeId, sheetId, pivotTableId?}`。
    pub async fn list_pivot_tables(
        &self,
        node: &str,
        sheet_id: &str,
        pivot_table_id: Option<&str>,
    ) -> ApiResult {
        let a = (|| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            let mut a = obj(vec![("nodeId", json!(node)), ("sheetId", json!(sheet_id))]);
            if let Some(p) = pivot_table_id.filter(|s| !s.is_empty()) {
                a.insert("pivotTableId".into(), json!(p));
            }
            Ok(Value::Object(a))
        })();
        self.sheet_read_raw("list_pivot_tables", a).await
    }

    fn pivot_props(&self, raw: &str, require_values: bool) -> DtResult<Obj> {
        let text = read_at_file(&self.options().cwd, raw, "properties", " properties 文件")?;
        let mut p: Obj = parse_json(&text, "properties")?;
        if p.is_empty() {
            return Err(verr("--properties 不能为空对象"));
        }
        validate_pivot(&mut p, require_values)?;
        Ok(p)
    }

    /// 创建透视表（dws `sheet pivot-table create`）。写操作。
    /// `create_pivot_table {nodeId, source, properties, targetSheetId?, targetPosition?}`。
    pub async fn create_pivot_table(&self, o: SheetPivotCreateOptions) -> ApiResult {
        let a = (|| {
            req(&o.node, "node")?;
            req(&o.source, "source")?;
            req(&o.properties, "properties")?;
            let p = self.pivot_props(&o.properties, true)?;
            let mut a = obj(vec![
                ("nodeId", json!(o.node)),
                ("source", json!(o.source)),
                ("properties", Value::Object(p)),
            ]);
            if let Some(t) = opt(&o.target_sheet_id) {
                a.insert("targetSheetId".into(), json!(t));
            }
            if let Some(t) = opt(&o.target_position) {
                a.insert("targetPosition".into(), json!(t));
            }
            Ok(Value::Object(a))
        })();
        self.sheet_write("sheet.pivot_table_create", "create_pivot_table", a)
            .await
    }

    /// 更新透视表（dws `sheet pivot-table update`）。写操作。`update_pivot_table {nodeId, sheetId, pivotTableId, properties}`。
    pub async fn update_pivot_table(
        &self,
        node: &str,
        sheet_id: &str,
        pivot_table_id: &str,
        properties: &str,
    ) -> ApiResult {
        let a = (|| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            req(pivot_table_id, "pivot-table-id")?;
            req(properties, "properties")?;
            let p = self.pivot_props(properties, false)?;
            Ok(
                json!({ "nodeId": node, "sheetId": sheet_id, "pivotTableId": pivot_table_id, "properties": p }),
            )
        })();
        self.sheet_write("sheet.pivot_table_update", "update_pivot_table", a)
            .await
    }

    /// 删除透视表（dws `sheet pivot-table delete`）。高危写操作。`delete_pivot_table {sheetId, pivotTableId, nodeId}`。
    pub async fn delete_pivot_table(
        &self,
        node: &str,
        sheet_id: &str,
        pivot_table_id: &str,
    ) -> ApiResult {
        let a = (|| {
            req(node, "node")?;
            req(sheet_id, "sheet-id")?;
            req(pivot_table_id, "pivot-table-id")?;
            b::object_delete(
                &obj(vec![
                    ("sheet-id", json!(sheet_id)),
                    ("pivot-table-id", json!(pivot_table_id)),
                ]),
                "pivot-table-id",
                "pivotTableId",
            )
            .map(|a| with_node(a, node))
        })();
        self.sheet_write("sheet.pivot_table_delete", "delete_pivot_table", a)
            .await
    }

    /* ---------------- 模板 ---------------- */

    fn template_args(o: &SheetTemplateListOptions, mut a: Obj) -> Value {
        if let Some(s) = opt(&o.source) {
            a.insert("templateSource".into(), json!(s));
        }
        if let Some(n) = o.limit.filter(|n| *n > 0) {
            a.insert("maxResults".into(), json!(n));
        }
        if let Some(c) = opt(&o.cursor) {
            a.insert("nextCursor".into(), json!(c));
        }
        Value::Object(a)
    }

    /// 列出表格模板（dws `sheet template list`）。`list_sheet_templates {templateSource?, maxResults?, nextCursor?}`。
    pub async fn list_templates(&self, o: SheetTemplateListOptions) -> ApiResult {
        self.read(
            P,
            "list_sheet_templates",
            Self::template_args(&o, Obj::new()),
        )
        .await
    }

    /// 搜索表格模板（dws `sheet template search`）。`search_sheet_templates {searchName, templateSource?, maxResults?, nextCursor?}`。
    pub async fn search_templates(&self, o: SheetTemplateListOptions) -> ApiResult {
        let a = match opt(&o.query) {
            Some(q) => Ok(Self::template_args(&o, obj(vec![("searchName", json!(q))]))),
            None => Err(verr("flag --query is required")),
        };
        self.sheet_read_raw("search_sheet_templates", a).await
    }

    /// 用模板新建表格（dws `sheet template apply`）。写操作。`apply_sheet_template {templateId, name?, folderId?, workspaceId?}`。
    pub async fn apply_template(&self, o: SheetTemplateApplyOptions) -> ApiResult {
        let a = if o.template_id.is_empty() {
            Err(verr("flag --template-id is required"))
        } else {
            let mut a = obj(vec![("templateId", json!(o.template_id))]);
            for (k, v) in [
                ("name", &o.name),
                ("folderId", &o.folder),
                ("workspaceId", &o.workspace),
            ] {
                if let Some(s) = opt(v) {
                    a.insert(k.into(), json!(s));
                }
            }
            Ok(Value::Object(a))
        };
        self.sheet_write("sheet.template_apply", "apply_sheet_template", a)
            .await
    }

    /* ---------------- table ---------------- */

    /// 按表格结构读取（dws `sheet table-get`）。`table_get {nodeId, sheetId?, range?, noHeader?}`。
    pub async fn get_table(&self, o: SheetTableGetOptions) -> ApiResult {
        let a = req(&o.node, "node").map(|_| {
            let mut a = obj(vec![("nodeId", json!(o.node))]);
            if let Some(s) = opt(&o.sheet_id) {
                a.insert("sheetId".into(), json!(s));
            }
            if let Some(s) = opt(&o.range) {
                a.insert("range".into(), json!(s));
            }
            if let Some(n) = o.no_header {
                a.insert("noHeader".into(), json!(n));
            }
            Value::Object(a)
        });
        self.sheet_read_raw("table_get", a).await
    }

    /// 按 typed table 写入（dws `sheet table-put`）。写操作。
    ///
    /// `sheets` 为 JSON（数组、`{"sheets":[...]}` 或单个 sheet spec 对象）或 `@文件路径`。`table_put {nodeId, sheets}`。
    pub async fn put_table(&self, node: &str, sheets: &str) -> ApiResult {
        let a = (|| {
            req(node, "node")?;
            req(sheets, "sheets")?;
            let text = read_at_file(&self.options().cwd, sheets, "sheets", " JSON 文件")?;
            let v: Value = parse_json(&text, "sheets")?;
            let list = match v {
                Value::Array(a) => {
                    if a.is_empty() {
                        return Err(verr("--sheets must contain at least one sheet spec"));
                    }
                    a
                }
                Value::Object(m) => match m.get("sheets") {
                    Some(Value::Array(a)) if a.is_empty() => return Err(verr("--sheets.sheets must contain at least one sheet spec")),
                    Some(Value::Array(a)) => a.clone(),
                    Some(_) => return Err(verr("--sheets.sheets must be a JSON array")),
                    None => vec![Value::Object(m)],
                },
                _ => return Err(verr("--sheets must be a JSON array, an object with sheets, or a single sheet spec object")),
            };
            Ok(json!({ "nodeId": node, "sheets": list }))
        })();
        self.sheet_write("sheet.table_put", "table_put", a).await
    }

    /* ---------------- 版本（doc） ---------------- */

    /// 保存表格版本（dws `sheet version save`）。写操作。`doc/save_doc_version {nodeId}`。
    pub async fn save_version(&self, node: &str) -> ApiResult {
        let a = req(node, "node").map(|n| json!({ "nodeId": n }));
        self.sheet_write_on("sheet.version_save", "doc", "save_doc_version", a)
            .await
    }

    /// 列出表格历史版本（dws `sheet version list`）。`doc/list_doc_versions {nodeId, maxResults?, nextCursor?}`。
    pub async fn list_versions(
        &self,
        node: &str,
        limit: Option<i64>,
        cursor: Option<&str>,
    ) -> ApiResult {
        let a = req(node, "node").map(|n| {
            let mut a = obj(vec![("nodeId", json!(n))]);
            if let Some(l) = limit.filter(|l| *l > 0) {
                a.insert("maxResults".into(), json!(l));
            }
            if let Some(c) = cursor.filter(|s| !s.is_empty()) {
                a.insert("nextCursor".into(), json!(c));
            }
            Value::Object(a)
        });
        self.sheet_read_on("doc", "list_doc_versions", a).await
    }

    /// 回滚到历史版本（dws `sheet version revert`）。高危写操作。`doc/revert_doc_version {nodeId, version}`。
    pub async fn revert_version(&self, node: &str, version: i64) -> ApiResult {
        let a = req(node, "node").map(|n| json!({ "nodeId": n, "version": version }));
        self.sheet_write_on("sheet.version_revert", "doc", "revert_doc_version", a)
            .await
    }

    /* ---------------- 公式校验 ---------------- */

    /// 扫描公式错误（dws `sheet formula-verify`）。`verify_formula {nodeId, targets?, maxLocationsPerError?, maxCells?}`。
    /// `exit_on_error`=true 且发现错误（status=errors_found 或 totalErrors>0）时返回 ok=false（data 仍保留）。
    pub async fn verify_formula(&self, o: SheetFormulaVerifyOptions) -> ApiResult {
        let tool = "verify_formula";
        let a = (|| {
            req(&o.node, "node")?;
            let mut a = obj(vec![("nodeId", json!(o.node))]);
            let sid = o.sheet_id.clone().unwrap_or_default();
            let rng = o.range.clone().unwrap_or_default();
            let targets: Vec<Value> = if let Some(t) = opt(&o.targets) {
                if !sid.trim().is_empty() || !rng.trim().is_empty() {
                    return Err(verr("--targets 不能与 --sheet-id 或 --range 同时使用"));
                }
                let text = read_at_file(&self.options().cwd, t, "targets", " --targets 文件")?;
                let v: Vec<Map<String, Value>> = parse_json(&text, "targets")?;
                v.into_iter().map(Value::Object).collect()
            } else if sid.is_empty() && !rng.is_empty() {
                return Err(verr("--range 必须与 --sheet-id 配合使用"));
            } else if !sid.is_empty() {
                let mut t = obj(vec![("sheetId", json!(sid))]);
                if !rng.is_empty() {
                    t.insert("range".into(), json!(rng));
                }
                vec![Value::Object(t)]
            } else {
                vec![]
            };
            if !targets.is_empty() {
                a.insert("targets".into(), Value::Array(targets));
            }
            for (v, k, f) in [
                (
                    o.max_locations_per_error,
                    "maxLocationsPerError",
                    "max-locations-per-error",
                ),
                (o.max_cells, "maxCells", "max-cells"),
            ] {
                if let Some(n) = v {
                    if n <= 0 {
                        return Err(verr(format!("--{f} 必须是正整数")));
                    }
                    a.insert(k.into(), json!(n));
                }
            }
            Ok(Value::Object(a))
        })();
        let mut r = self.sheet_read_raw(tool, a).await;
        if r.ok && o.exit_on_error {
            let d = r.data.clone().unwrap_or(Value::Null);
            let res = match d.get("result") {
                Some(x) if x.is_object() => x,
                _ => &d,
            };
            let status = res
                .get("status")
                .map(b::go_fmt)
                .unwrap_or_default()
                .trim()
                .to_lowercase();
            let total = res
                .get("totalErrors")
                .and_then(Value::as_f64)
                .filter(|f| *f >= 0.0 && f.fract() == 0.0)
                .unwrap_or(0.0);
            if status == "errors_found" || total > 0.0 {
                r.ok = false;
                r.error = Some("formula errors found".into());
            }
        }
        r
    }

    /* ---------------- revision / changeset ---------------- */

    /// 获取工作簿当前持久化 revision（dws `sheet revision-get`）。`get_sheet_revision {nodeId}`；
    /// 校验 success=true、logId 非空、revision 为非负整数。
    pub async fn get_revision(&self, node: &str) -> ApiResult {
        let tool = "get_sheet_revision";
        let node = node.trim();
        if node.is_empty() {
            return fail(P, tool, verr("--node 不能为空"));
        }
        let r = self.read(P, tool, json!({ "nodeId": node })).await;
        if !r.ok {
            return r;
        }
        match decode_revision(tool, r.data.as_ref().unwrap_or(&Value::Null), 0, None) {
            Ok(v) => done(P, tool, v),
            Err(e) => fail(P, tool, e),
        }
    }

    /// 获取 revision 区间 (start, end] 内的前向语义 changeset（dws `sheet changeset-get`），单次最多 20 个 revision。
    ///
    /// `get_sheet_changeset {nodeId, startRevision, endRevision?}`；`changesetsJson` 会解码成 `changesets`，并校验区间、
    /// revision 连续性、summary 可由 changesets 复算。
    pub async fn get_changeset(
        &self,
        node: &str,
        start_revision: &str,
        end_revision: Option<&str>,
    ) -> ApiResult {
        let tool = "get_sheet_changeset";
        let pre = (|| {
            let node = node.trim();
            if node.is_empty() {
                return Err(verr("--node 不能为空"));
            }
            let start: i64 = start_revision
                .trim()
                .parse()
                .map_err(|_| verr("--start-revision 必须是 64 位整数"))?;
            if start < 0 {
                return Err(verr("--start-revision 必须是非负整数"));
            }
            let mut a = obj(vec![
                ("nodeId", json!(node)),
                ("startRevision", json!(start)),
            ]);
            let mut end = None;
            if let Some(e) = end_revision.map(str::trim).filter(|s| !s.is_empty()) {
                let n: i64 = e
                    .parse()
                    .map_err(|_| verr("--end-revision 必须是 64 位整数"))?;
                if n < 0 {
                    return Err(verr("--end-revision 必须是非负整数"));
                }
                if n < start {
                    return Err(verr("--end-revision 必须大于或等于 --start-revision"));
                }
                if n - start > 20 {
                    return Err(verr(format!(
                        "单次最多查询 20 个 revision；请把 --end-revision 调整为不大于 {}",
                        start + 20
                    )));
                }
                a.insert("endRevision".into(), json!(n));
                end = Some(n);
            }
            Ok((Value::Object(a), start, end))
        })();
        let (args, start, end) = match pre {
            Ok(x) => x,
            Err(e) => return fail(P, tool, e),
        };
        let r = self.read(P, tool, args).await;
        if !r.ok {
            return r;
        }
        match decode_revision(tool, r.data.as_ref().unwrap_or(&Value::Null), start, end) {
            Ok(v) => done(P, tool, v),
            Err(e) => fail(P, tool, e),
        }
    }
}
