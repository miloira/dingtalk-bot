//! dws `whiteboard render`（`internal/helpers/whiteboard_render.go`、`internal/whiteboard/render`、
//! `internal/whiteboard/opennodes/source.go` 的 `Parse`）：把 OpenNodes V1 本地预渲染为确定性 SVG。
//!
//! 纯本地：不调用 MCP、不访问网络。图片、Vector、未知节点和无法安全解释的内容显示为占位框，
//! 并在 warnings 中返回。预览用于确认内容、结构和大致布局，不承诺与钉钉白板像素级一致。
use std::collections::{BTreeSet, HashMap};

use regex::Regex;
use serde_json::{json, Value};

use super::core::{self, Obj, SERVER};
use super::text::DEFAULT_LINE_HEIGHT;
use crate::bot::{ApiResult, DingTalkBot};
use crate::dingtalk::auth::atomic_write;
use crate::dingtalk::files::safe_input_path;
use crate::dingtalk::{DtError, DtResult};
use crate::products::oa::common::{done, fail, verr};

/// 本地 renderer 语义版本（dws `render.Version`）。
pub const RENDERER_VERSION: &str = "opennodes-svg-v2";
const DEFAULT_PADDING: f64 = 24.0;
const MAX_NODES: usize = 5000;
const MAX_SVG_BYTES: usize = 8 * 1024 * 1024;
const MAX_SOURCE_BYTES: usize = 16 * 1024 * 1024;
const TOOL: &str = "render";

/// `whiteboard render`
#[derive(Debug, Clone, Default)]
pub struct WhiteboardRenderOptions {
    /// OpenNodes V1 JSON（直接 source 或 `{"source":..}` 包装）、`@相对文件` 或裸相对文件路径（必填）
    pub source: String,
    /// 输出 SVG 文件（cwd 内相对路径，必须 `.svg`，必填）
    pub output: String,
    /// 允许原子替换已有输出文件
    pub force: bool,
}

/* ---------------- opennodes.Parse ---------------- */

fn src_err(msg: impl std::fmt::Display) -> DtError {
    verr(format!("--source 不是可预渲染的 OpenNodes V1: {msg}"))
}

/// dws `opennodes.Parse`：接受直接 source 对象或历史 `{"source": ...}` 包装；
/// 包装 / source 层禁止未知字段，节点字段保持开放；最后执行 `ValidateNodes`。
pub fn parse_open_source(raw: &str) -> DtResult<Vec<Obj>> {
    let v: Value = serde_json::from_str(raw)
        .map_err(|e| src_err(format!("OpenNodes source must be one JSON object: {e}")))?;
    let Value::Object(top) = v else {
        return Err(src_err("OpenNodes source must be a JSON object"));
    };
    let src = if top.contains_key("source") {
        for k in top.keys() {
            if k != "overwrite" && k != "source" {
                return Err(src_err(format!(
                    "invalid OpenNodes source envelope: json: unknown field {k:?}"
                )));
            }
        }
        if top
            .get("overwrite")
            .is_some_and(|o| !o.is_boolean() && !o.is_null())
        {
            return Err(src_err(
                "invalid OpenNodes source envelope: overwrite 必须是布尔值",
            ));
        }
        match top.get("source") {
            Some(Value::Object(s)) => s.clone(),
            Some(Value::Null) | None => return Err(src_err("source is required")),
            Some(_) => return Err(src_err("invalid OpenNodes source: 必须是对象")),
        }
    } else {
        top
    };
    for k in src.keys() {
        if !["schemaVersion", "catalogVersion", "nodes"].contains(&k.as_str()) {
            return Err(src_err(format!(
                "invalid OpenNodes source: json: unknown field {k:?}"
            )));
        }
    }
    if src.get("schemaVersion").and_then(Value::as_str) != Some("1.0") {
        return Err(src_err("source.schemaVersion must be \"1.0\""));
    }
    if src.get("catalogVersion").and_then(Value::as_str) != Some("dml-v1") {
        return Err(src_err("source.catalogVersion must be \"dml-v1\""));
    }
    let arr = match src.get("nodes") {
        Some(Value::Array(a)) => a,
        Some(Value::Null) => return Err(src_err("source.nodes cannot be null")),
        _ => return Err(src_err("source.nodes must be an array")),
    };
    let mut nodes = Vec::with_capacity(arr.len());
    for (i, n) in arr.iter().enumerate() {
        let Value::Object(m) = n else {
            return Err(src_err(format!("source.nodes[{i}] must be an object")));
        };
        nodes.push(m.clone());
    }
    core::validate_nodes(&nodes)?;
    Ok(nodes)
}

/* ---------------- renderer ---------------- */

/// 预渲染 warning（dws `render.Warning`）。
#[derive(Debug, Clone)]
pub struct RenderWarning {
    pub code: String,
    pub node_id: String,
    pub node_type: String,
    pub message: String,
    pub fidelity: String,
}

impl RenderWarning {
    fn to_json(&self) -> Value {
        let mut m = Obj::new();
        m.insert("code".into(), json!(self.code));
        if !self.node_id.is_empty() {
            m.insert("nodeId".into(), json!(self.node_id));
        }
        if !self.node_type.is_empty() {
            m.insert("nodeType".into(), json!(self.node_type));
        }
        m.insert("message".into(), json!(self.message));
        m.insert("fidelity".into(), json!(self.fidelity));
        Value::Object(m)
    }
}

/// SVG viewBox（含默认留白）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// 渲染结果（dws `render.Result`）。
#[derive(Debug, Clone)]
pub struct RenderResult {
    pub svg: String,
    pub bounds: Bounds,
    pub fidelity: &'static str,
    pub node_count: usize,
    pub rendered_count: i64,
    pub exact_count: i64,
    pub approximate_count: i64,
    pub placeholder_count: i64,
    pub warnings: Vec<RenderWarning>,
}

struct Item<'a> {
    node: &'a Obj,
    id: String,
    ty: String,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    wx: f64,
    wy: f64,
    ready: bool,
    busy: bool,
    hidden: bool,
    placeholder: bool,
}

#[derive(Clone, Copy)]
struct Pt {
    x: f64,
    y: f64,
}

struct Renderer<'a> {
    items: Vec<Item<'a>>,
    by_id: HashMap<String, usize>,
    warnings: Vec<RenderWarning>,
    exact: i64,
    approx: i64,
    placehold: i64,
    layout_error: Option<String>,
    color_re: Regex,
    path_re: Regex,
}

fn str_val(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

fn finite(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|f| f.is_finite())
}

fn positive(v: Option<&Value>) -> Option<f64> {
    finite(v).filter(|f| *f > 0.0)
}

/// Go `strconv.FormatFloat(v, 'f', -1, 64)`，0 输出 `0`。
fn num(v: f64) -> String {
    if v == 0.0 {
        return "0".into();
    }
    format!("{v}")
}

/// Go `html.EscapeString`。
fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '&' => o.push_str("&amp;"),
            '\'' => o.push_str("&#39;"),
            '"' => o.push_str("&#34;"),
            c => o.push(c),
        }
    }
    o
}

fn truncate(s: &str, limit: usize) -> String {
    let r: Vec<char> = s.chars().collect();
    if r.len() <= limit {
        return s.to_string();
    }
    let mut t: String = r[..limit - 1].iter().collect();
    t.push('…');
    t
}

fn printable(t: &str) -> &str {
    if t.is_empty() {
        "unknown"
    } else {
        t
    }
}

fn split_lines(s: &str) -> Vec<String> {
    s.replace("\r\n", "\n")
        .split('\n')
        .map(String::from)
        .collect()
}

fn text_lines(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::String(s)) => split_lines(s),
        Some(Value::Object(m)) => {
            if m.contains_key("text") {
                return text_lines(m.get("text"));
            }
            let mut lines = Vec::new();
            if let Some(blocks) = m.get("blocks").and_then(Value::as_array) {
                for b in blocks {
                    let mut line = String::new();
                    if let Some(runs) = b.get("runs").and_then(Value::as_array) {
                        for r in runs {
                            if let Some(t) = str_val(r.get("text")) {
                                line.push_str(&t);
                            }
                        }
                    }
                    lines.push(line);
                }
            }
            lines
        }
        _ => Vec::new(),
    }
}

struct Run {
    text: String,
    font_size: f64,
}

struct Line {
    runs: Vec<Run>,
    font_size: f64,
    line_height: f64,
    height: f64,
}

/// dws `layoutText`。
fn layout_text(v: Option<&Value>, fallback: f64) -> Result<(Vec<Line>, f64), String> {
    let mut lines = Vec::new();
    match v {
        Some(Value::String(s)) => {
            for l in split_lines(s) {
                lines.push(Line {
                    runs: vec![Run {
                        text: l,
                        font_size: fallback,
                    }],
                    font_size: fallback,
                    line_height: DEFAULT_LINE_HEIGHT,
                    height: 0.0,
                });
            }
        }
        Some(Value::Object(m)) => {
            if m.contains_key("text") {
                return layout_text(m.get("text"), fallback);
            }
            let blocks = m.get("blocks").and_then(Value::as_array);
            for raw in blocks.into_iter().flatten() {
                let Some(block) = raw.as_object() else {
                    return Err("invalid text block in SVG layout".into());
                };
                let mut line = Line {
                    runs: Vec::new(),
                    font_size: 0.0,
                    line_height: DEFAULT_LINE_HEIGHT,
                    height: 0.0,
                };
                if let Some(lh) = block.get("lineHeight") {
                    match finite(Some(lh)) {
                        Some(h) if h >= 1.0 => line.line_height = h,
                        _ => return Err("invalid lineHeight in SVG layout".into()),
                    }
                }
                let runs = block.get("runs").and_then(Value::as_array);
                for raw_run in runs.into_iter().flatten() {
                    let Some(run) = raw_run.as_object() else {
                        return Err("invalid text run in SVG layout".into());
                    };
                    let content = run
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let mut size = fallback;
                    if let Some(marks) = run.get("marks").and_then(Value::as_object) {
                        if let Some(fs) = marks.get("fontSize") {
                            size = positive(Some(fs))
                                .ok_or_else(|| "invalid fontSize in SVG layout".to_string())?;
                        }
                    }
                    line.runs.push(Run {
                        text: content,
                        font_size: size,
                    });
                    line.font_size = line.font_size.max(size);
                }
                if line.runs.is_empty() {
                    line.runs.push(Run {
                        text: String::new(),
                        font_size: fallback,
                    });
                    line.font_size = fallback;
                }
                lines.push(line);
            }
        }
        _ => {}
    }
    let mut total = 0.0;
    for l in &mut lines {
        l.height = l.font_size * l.line_height;
        total += l.height;
        if !f64::is_finite(total) {
            return Err("text line height overflows SVG layout".into());
        }
    }
    Ok((lines, total))
}

fn fallback_font(n: &Obj) -> f64 {
    n.get("style")
        .and_then(Value::as_object)
        .and_then(|s| positive(s.get("fontSize")))
        .filter(|s| *s <= 256.0)
        .unwrap_or(14.0)
}

fn rotation(it: &Item) -> String {
    match finite(it.node.get("angle")) {
        Some(a) if a != 0.0 => {
            let (cx, cy) = (it.wx + it.width / 2.0, it.wy + it.height / 2.0);
            format!(" transform=\"rotate({} {} {})\"", num(a), num(cx), num(cy))
        }
        _ => String::new(),
    }
}

fn rect(it: &Item, radius: f64, fill: &str, stroke: &str, sw: f64, extra: &str) -> String {
    format!(
        "  <rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"{}\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"{}\"{extra}{}/>\n",
        num(it.wx),
        num(it.wy),
        num(it.width),
        num(it.height),
        num(radius),
        num(sw),
        rotation(it)
    )
}

fn point_value(v: Option<&Value>) -> Option<Pt> {
    let o = v?.as_object()?;
    Some(Pt {
        x: finite(o.get("x"))?,
        y: finite(o.get("y"))?,
    })
}

fn marker_attr(v: Option<&Value>, name: &str) -> (String, bool) {
    let id = v
        .and_then(|e| e.get("marker"))
        .and_then(|m| str_val(m.get("catalogId")))
        .unwrap_or_default();
    match id.as_str() {
        "arrow.filled" => (format!(" {name}=\"url(#arrow-filled)\""), false),
        "arrow.open" => (format!(" {name}=\"url(#arrow-open)\""), false),
        "" | "none" => (String::new(), false),
        _ => (String::new(), true),
    }
}

impl<'a> Renderer<'a> {
    fn new(nodes: &'a [Obj]) -> Self {
        let mut r = Renderer {
            items: Vec::with_capacity(nodes.len()),
            by_id: HashMap::new(),
            warnings: Vec::new(),
            exact: 0,
            approx: 0,
            placehold: 0,
            layout_error: None,
            color_re: crate::util::static_regex!(r"^#[0-9a-fA-F]{3}([0-9a-fA-F]{3})?([0-9a-fA-F]{2})?$").clone(),
            path_re: crate::util::static_regex!(r"^[MmLlHhVvCcSsQqTtAaZz0-9+eE., \t\r\n-]+$").clone(),
        };
        for n in nodes {
            let ty = str_val(n.get("type")).unwrap_or_default().to_lowercase();
            let mut it = Item {
                node: n,
                id: str_val(n.get("id")).unwrap_or_default(),
                ty,
                x: finite(n.get("x")).unwrap_or(0.0),
                y: finite(n.get("y")).unwrap_or(0.0),
                width: positive(n.get("width")).unwrap_or(0.0),
                height: positive(n.get("height")).unwrap_or(0.0),
                wx: 0.0,
                wy: 0.0,
                ready: false,
                busy: false,
                hidden: n.get("hidden") == Some(&Value::Bool(true)),
                placeholder: false,
            };
            default_size(&mut it);
            let idx = r.items.len();
            if it.id.is_empty() {
                r.warn_parts(
                    &it.id,
                    &it.ty,
                    "missing_node_id",
                    "节点缺少稳定 id；预览使用输入顺序定位",
                    "placeholder",
                );
                it.placeholder = true;
            } else if r.by_id.contains_key(&it.id) {
                r.warn_parts(
                    &it.id,
                    &it.ty,
                    "duplicate_node_id",
                    "节点 id 重复；parent/connector 引用可能不准确",
                    "placeholder",
                );
                it.placeholder = true;
            } else {
                r.by_id.insert(it.id.clone(), idx);
            }
            r.items.push(it);
        }
        r
    }

    fn warn_parts(&mut self, id: &str, ty: &str, code: &str, msg: &str, fidelity: &str) {
        self.warnings.push(RenderWarning {
            code: code.into(),
            node_id: id.into(),
            node_type: ty.into(),
            message: msg.into(),
            fidelity: fidelity.into(),
        });
    }

    fn warn(&mut self, i: usize, code: &str, msg: &str, fidelity: &str) {
        let (id, ty) = (self.items[i].id.clone(), self.items[i].ty.clone());
        self.warn_parts(&id, &ty, code, msg, fidelity);
    }

    fn world(&mut self, i: usize) -> (f64, f64) {
        if self.items[i].ready {
            return (self.items[i].wx, self.items[i].wy);
        }
        if self.items[i].busy {
            self.warn(
                i,
                "parent_cycle",
                "parentId 形成循环；使用节点自身坐标",
                "placeholder",
            );
            return (self.items[i].x, self.items[i].y);
        }
        self.items[i].busy = true;
        let (mut wx, mut wy) = (self.items[i].x, self.items[i].y);
        if let Some(pid) = str_val(self.items[i].node.get("parentId")) {
            match self.by_id.get(&pid).copied() {
                Some(p) if self.items[p].ty == "frame" || self.items[p].ty == "group" => {
                    let (px, py) = self.world(p);
                    wx += px;
                    wy += py;
                }
                Some(_) => self.warn(
                    i,
                    "invalid_parent_type",
                    "parentId 仅支持引用 frame/group；使用节点自身坐标",
                    "approximate",
                ),
                None => self.warn(
                    i,
                    "missing_parent",
                    "parentId 未指向本次 source 中的节点；使用节点自身坐标",
                    "approximate",
                ),
            }
        }
        let it = &mut self.items[i];
        it.wx = wx;
        it.wy = wy;
        it.busy = false;
        it.ready = true;
        (wx, wy)
    }

    fn endpoint(&self, v: Option<&Value>) -> Option<Pt> {
        let e = v?.as_object()?;
        match str_val(e.get("type")).as_deref() {
            Some("point") => point_value(e.get("point")),
            Some("node") => {
                let id = str_val(e.get("nodeRef").and_then(|r| r.get("id"))).unwrap_or_default();
                let t = &self.items[*self.by_id.get(&id)?];
                let (mut x, mut y) = (t.wx + t.width / 2.0, t.wy + t.height / 2.0);
                let side = str_val(e.get("anchor").and_then(|a| a.get("side"))).unwrap_or_default();
                match side.as_str() {
                    "top" => y = t.wy,
                    "bottom" => y = t.wy + t.height,
                    "left" => x = t.wx,
                    "right" => x = t.wx + t.width,
                    _ => {}
                }
                Some(Pt { x, y })
            }
            _ => None,
        }
    }

    fn connector_points(&self, i: usize) -> Option<Vec<Pt>> {
        let n = self.items[i].node;
        let start = self.endpoint(n.get("start"))?;
        let end = self.endpoint(n.get("end"))?;
        let mut pts = vec![start];
        if let Some(wps) = n.get("waypoints").and_then(Value::as_array) {
            for w in wps {
                pts.push(point_value(Some(w))?);
            }
        }
        pts.push(end);
        Some(pts)
    }

    fn scene_bounds(&mut self) -> Bounds {
        let (mut min_x, mut min_y) = (f64::INFINITY, f64::INFINITY);
        let (mut max_x, mut max_y) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
        let mut add = |x: f64, y: f64| {
            if !x.is_finite() || !y.is_finite() {
                return;
            }
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        };
        for i in 0..self.items.len() {
            let it = &self.items[i];
            if it.hidden {
                continue;
            }
            if it.ty == "connector" {
                for p in self.connector_points(i).unwrap_or_default() {
                    add(p.x, p.y);
                }
                continue;
            }
            add(it.wx, it.wy);
            add(it.wx + it.width, it.wy + it.height);
            if ["text", "shape", "sticky", "stickynote", "frame"].contains(&it.ty.as_str()) {
                let (value, cy) = if it.ty == "frame" {
                    (it.node.get("title"), it.wy + 22.0)
                } else {
                    (it.node.get("text"), it.wy + it.height / 2.0)
                };
                match layout_text(value, fallback_font(it.node)) {
                    Ok((_, h)) => {
                        add(it.wx, cy - h / 2.0);
                        add(it.wx + it.width, cy + h / 2.0);
                    }
                    Err(e) => self.layout_error = Some(e),
                }
            }
        }
        if min_x.is_infinite() && min_x > 0.0 {
            return Bounds {
                x: 0.0,
                y: 0.0,
                width: 640.0,
                height: 360.0,
            };
        }
        Bounds {
            x: min_x - DEFAULT_PADDING,
            y: min_y - DEFAULT_PADDING,
            width: (max_x - min_x + 2.0 * DEFAULT_PADDING).max(1.0),
            height: (max_y - min_y + 2.0 * DEFAULT_PADDING).max(1.0),
        }
    }

    fn style(&self, n: &Obj, fill: &str, stroke: &str, width: f64) -> (String, String, f64, bool) {
        let (mut fill, mut stroke, mut width) = (fill.to_string(), stroke.to_string(), width);
        let mut approx = false;
        let style = n.get("style").and_then(Value::as_object);
        let safe = |v: Option<&Value>| str_val(v).filter(|c| self.color_re.is_match(c));
        if let Some(f) = style.and_then(|s| s.get("fill")).and_then(Value::as_object) {
            let ft = str_val(f.get("type")).unwrap_or_default();
            if ft == "none" {
                fill = "none".into();
            } else if ft == "solid" || ft.is_empty() {
                if let Some(c) = safe(f.get("color")) {
                    fill = c;
                } else if f.contains_key("color") {
                    approx = true;
                }
            } else {
                approx = true;
            }
        }
        if let Some(s) = style
            .and_then(|s| s.get("stroke"))
            .and_then(Value::as_object)
        {
            if let Some(p) = s.get("paint").and_then(Value::as_object) {
                let pt = str_val(p.get("type")).unwrap_or_default();
                if pt == "solid" || pt.is_empty() {
                    if let Some(c) = safe(p.get("color")) {
                        stroke = c;
                    } else if p.contains_key("color") {
                        approx = true;
                    }
                } else {
                    approx = true;
                }
            }
            match positive(s.get("width")) {
                Some(w) if w <= 128.0 => width = w,
                _ if s.contains_key("width") => approx = true,
                _ => {}
            }
        }
        if style.is_some_and(|s| s.contains_key("effects")) {
            approx = true;
        }
        (fill, stroke, width, approx)
    }

    fn render_item(&mut self, i: usize) -> String {
        if self.items[i].placeholder {
            return self.placeholder(i, "节点身份无效，无法安全解析引用");
        }
        let ty = self.items[i].ty.clone();
        match ty.as_str() {
            "shape" | "sticky" | "stickynote" => self.render_shape(i),
            "text" => {
                self.approx += 1;
                self.warn(
                    i,
                    "font_metrics_approximate",
                    "SVG 字体度量和换行可能与钉钉白板不同",
                    "approximate",
                );
                let n = self.items[i].node;
                self.node_text(i, n.get("text"))
            }
            "frame" => self.render_frame(i),
            "group" => {
                self.approx += 1;
                self.warn(
                    i,
                    "group_bounds_approximate",
                    "group 边界按本地节点尺寸显示，最终白板可能重新规范化",
                    "approximate",
                );
                rect(
                    &self.items[i],
                    0.0,
                    "none",
                    "#cbd5e1",
                    1.0,
                    " stroke-dasharray=\"4 4\"",
                )
            }
            "connector" => self.render_connector(i),
            "path" => self.render_path(i),
            "icon" => self.render_icon(i),
            "image" | "vector" => self.placeholder(i, &format!("{ty} 资源在本地预览中不访问网络")),
            _ => self.placeholder(i, &format!("不支持的节点类型 {}", printable(&ty))),
        }
    }

    fn render_shape(&mut self, i: usize) -> String {
        let n = self.items[i].node;
        let geometry = str_val(n.get("geometry")).unwrap_or_default();
        let (mut fill, stroke, sw, style_approx) = self.style(n, "#f8fafc", "#64748b", 1.5);
        let ty = self.items[i].ty.clone();
        if (ty == "sticky" || ty == "stickynote") && fill == "#f8fafc" {
            fill = "#fef3c7".into();
        }
        let it = &self.items[i];
        let element = match geometry.as_str() {
            "" | "dml:rect" => {
                self.exact += 1;
                rect(it, 0.0, &fill, &stroke, sw, "")
            }
            "dml:roundRect" => {
                let e = rect(
                    it,
                    (it.width.min(it.height) / 5.0).min(16.0),
                    &fill,
                    &stroke,
                    sw,
                    "",
                );
                self.approx += 1;
                self.warn(
                    i,
                    "approximate_geometry",
                    "roundRect 圆角使用本地近似值",
                    "approximate",
                );
                e
            }
            "dml:diamond" => {
                let (cx, cy) = (it.wx + it.width / 2.0, it.wy + it.height / 2.0);
                let pts = format!(
                    "{},{} {},{} {},{} {},{}",
                    num(cx),
                    num(it.wy),
                    num(it.wx + it.width),
                    num(cy),
                    num(cx),
                    num(it.wy + it.height),
                    num(it.wx),
                    num(cy)
                );
                let e = format!(
                    "  <polygon points=\"{pts}\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"{}\"{}/>\n",
                    num(sw),
                    rotation(it)
                );
                self.approx += 1;
                e
            }
            _ => return self.placeholder(i, &format!("暂不支持 geometry {geometry}")),
        };
        let special = geometry == "dml:roundRect" || geometry == "dml:diamond";
        if style_approx {
            if self.exact > 0 && !special {
                self.exact -= 1;
                self.approx += 1;
            }
            self.warn(
                i,
                "style_approximate",
                "渐变、效果或不安全样式未原样进入 SVG，已使用安全近似值",
                "approximate",
            );
        }
        if !text_lines(n.get("text")).is_empty() {
            if !special {
                self.exact -= 1;
                self.approx += 1;
            }
            self.warn(
                i,
                "font_metrics_approximate",
                "SVG 字体度量和换行可能与钉钉白板不同",
                "approximate",
            );
        }
        element + &self.node_text(i, n.get("text"))
    }

    fn render_frame(&mut self, i: usize) -> String {
        self.exact += 1;
        let it = &self.items[i];
        let result = rect(
            it,
            0.0,
            "#ffffff",
            "#94a3b8",
            1.5,
            " stroke-dasharray=\"8 5\"",
        );
        let n = it.node;
        let (x, y) = (it.wx + 12.0, it.wy + 22.0);
        let mut title = n.get("title");
        if let Some(Value::Object(o)) = title {
            title = o.get("text");
        }
        if !text_lines(title).is_empty() {
            self.exact -= 1;
            self.approx += 1;
            self.warn(
                i,
                "font_metrics_approximate",
                "Frame 标题字体度量可能与钉钉白板不同",
                "approximate",
            );
        }
        result + &self.node_text_at(i, title, x, y, "start")
    }

    fn render_connector(&mut self, i: usize) -> String {
        let Some(mut pts) = self.connector_points(i).filter(|p| p.len() >= 2) else {
            return self.placeholder(i, "connector 端点无法在本地解析");
        };
        let n = self.items[i].node;
        let (_, stroke, sw, style_approx) = self.style(n, "none", "#475569", 2.0);
        let (ms, ms_approx) = marker_attr(n.get("start"), "marker-start");
        let (me, me_approx) = marker_attr(n.get("end"), "marker-end");
        let routing = str_val(n.get("routing")).unwrap_or_default();
        let element;
        if routing == "curve" && pts.len() == 2 {
            let mid = (pts[0].x + pts[1].x) / 2.0;
            let d = format!(
                "M {} {} C {} {}, {} {}, {} {}",
                num(pts[0].x),
                num(pts[0].y),
                num(mid),
                num(pts[0].y),
                num(mid),
                num(pts[1].y),
                num(pts[1].x),
                num(pts[1].y)
            );
            element = format!(
                "  <path d=\"{d}\" fill=\"none\" stroke=\"{stroke}\" stroke-width=\"{}\"{ms}{me}/>\n",
                num(sw)
            );
            self.approx += 1;
            self.warn(
                i,
                "connector_routing_approximate",
                "curve connector 使用本地贝塞尔近似路径",
                "approximate",
            );
        } else {
            if routing == "orthogonal" && pts.len() == 2 {
                let mid = (pts[0].x + pts[1].x) / 2.0;
                pts = vec![
                    pts[0],
                    Pt {
                        x: mid,
                        y: pts[0].y,
                    },
                    Pt {
                        x: mid,
                        y: pts[1].y,
                    },
                    pts[1],
                ];
                self.approx += 1;
                self.warn(
                    i,
                    "connector_routing_approximate",
                    "orthogonal connector 未执行钉钉避障算法",
                    "approximate",
                );
            } else {
                self.exact += 1;
            }
            let parts: Vec<String> = pts
                .iter()
                .map(|p| format!("{},{}", num(p.x), num(p.y)))
                .collect();
            element = format!(
                "  <polyline points=\"{}\" fill=\"none\" stroke=\"{stroke}\" stroke-width=\"{}\"{ms}{me}/>\n",
                parts.join(" "),
                num(sw)
            );
        }
        if style_approx || ms_approx || me_approx {
            if self.exact > 0 && routing != "curve" && routing != "orthogonal" {
                self.exact -= 1;
                self.approx += 1;
            }
            self.warn(
                i,
                "connector_style_approximate",
                "connector 的样式或 marker 使用了安全近似值",
                "approximate",
            );
        }
        element
    }

    fn render_path(&mut self, i: usize) -> String {
        let n = self.items[i].node;
        let po = n.get("path").and_then(Value::as_object);
        let data = str_val(po.and_then(|p| p.get("data"))).unwrap_or_default();
        if data.is_empty() || !self.path_re.is_match(&data) {
            return self.placeholder(i, "path.data 缺失或包含不安全字符");
        }
        let iw = positive(po.and_then(|p| p.get("intrinsicWidth")));
        let ih = positive(po.and_then(|p| p.get("intrinsicHeight")));
        let (Some(iw), Some(ih)) = (iw, ih) else {
            return self.placeholder(i, "path 缺少正数 intrinsicWidth/intrinsicHeight");
        };
        let (fill, stroke, sw, _) = self.style(n, "none", "#475569", 2.0);
        let it = &self.items[i];
        let transform = format!(
            "translate({} {}) scale({} {})",
            num(it.wx),
            num(it.wy),
            num(it.width / iw),
            num(it.height / ih)
        );
        self.approx += 1;
        self.warn(
            i,
            "path_approximate",
            "path 使用本地 SVG 缩放，笔触和最终渲染可能不同",
            "approximate",
        );
        format!(
            "  <path d=\"{data}\" transform=\"{transform}\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"{}\"/>\n",
            num(sw)
        )
    }

    fn render_icon(&mut self, i: usize) -> String {
        let catalog = str_val(self.items[i].node.get("catalogId")).unwrap_or_default();
        self.approx += 1;
        let it = &self.items[i];
        match catalog.as_str() {
            "task/task-done" => {
                let (cx, cy) = (it.wx + it.width / 2.0, it.wy + it.height / 2.0);
                let radius = it.width.min(it.height) / 2.0;
                format!(
                    "  <circle cx=\"{}\" cy=\"{}\" r=\"{}\" fill=\"#dcfce7\" stroke=\"#16a34a\"/><path d=\"M {} {} L {} {} L {} {}\" fill=\"none\" stroke=\"#16a34a\" stroke-width=\"3\"/>\n",
                    num(cx),
                    num(cy),
                    num(radius),
                    num(it.wx + it.width * 0.24),
                    num(it.wy + it.height * 0.52),
                    num(it.wx + it.width * 0.43),
                    num(it.wy + it.height * 0.7),
                    num(it.wx + it.width * 0.78),
                    num(it.wy + it.height * 0.3)
                )
            }
            "task/task" => rect(it, 4.0, "#ffffff", "#64748b", 2.0, ""),
            _ => {
                self.approx -= 1;
                self.placeholder(i, &format!("暂不支持 icon catalogId {catalog}"))
            }
        }
    }

    fn placeholder(&mut self, i: usize, msg: &str) -> String {
        self.placehold += 1;
        self.warn(i, "placeholder_rendered", msg, "placeholder");
        let it = &self.items[i];
        let mut label = printable(&it.ty).to_string();
        if !it.id.is_empty() {
            label.push_str(" · ");
            label.push_str(&it.id);
        }
        rect(it, 0.0, "#f8fafc", "#ef4444", 1.5, " stroke-dasharray=\"6 4\"")
            + &format!(
                "  <text x=\"{}\" y=\"{}\" fill=\"#991b1b\" font-family=\"system-ui,-apple-system,sans-serif\" font-size=\"12\"><tspan>{}</tspan><tspan x=\"{}\" dy=\"18\">{}</tspan></text>\n",
                num(it.wx + 8.0),
                num(it.wy + 20.0),
                escape(&label),
                num(it.wx + 8.0),
                escape(&truncate(msg, 80))
            )
    }

    fn node_text(&mut self, i: usize, v: Option<&Value>) -> String {
        let it = &self.items[i];
        let (x, y) = (it.wx + it.width / 2.0, it.wy + it.height / 2.0);
        self.node_text_at(i, v, x, y, "middle")
    }

    fn node_text_at(
        &mut self,
        i: usize,
        v: Option<&Value>,
        x: f64,
        y: f64,
        anchor: &str,
    ) -> String {
        let it = &self.items[i];
        let fs = fallback_font(it.node);
        let (lines, total) = match layout_text(v, fs) {
            Ok(x) => x,
            Err(e) => {
                self.layout_error = Some(e);
                return String::new();
            }
        };
        if lines.is_empty() {
            return String::new();
        }
        let mut top = y - total / 2.0;
        let mut out = format!(
            "  <text xml:space=\"preserve\" x=\"{}\" text-anchor=\"{anchor}\" dominant-baseline=\"middle\" fill=\"#0f172a\" font-family=\"system-ui,-apple-system,BlinkMacSystemFont,'Segoe UI',sans-serif\" font-size=\"{}\"{}>\n",
            num(x),
            num(fs),
            rotation(it)
        );
        for line in &lines {
            let baseline = top + line.height / 2.0;
            if !baseline.is_finite() {
                self.layout_error = Some("text position overflows SVG layout".into());
                return String::new();
            }
            out.push_str(&format!(
                "    <tspan x=\"{}\" y=\"{}\" font-size=\"{}\" data-line-height=\"{}\">",
                num(x),
                num(baseline),
                num(line.font_size),
                num(line.line_height)
            ));
            for run in &line.runs {
                out.push_str(&format!(
                    "<tspan font-size=\"{}\">{}</tspan>",
                    num(run.font_size),
                    escape(&run.text)
                ));
            }
            out.push_str("</tspan>\n");
            top += line.height;
        }
        out.push_str("  </text>\n");
        out
    }
}

fn default_size(it: &mut Item) {
    if it.width > 0.0 && it.height > 0.0 {
        return;
    }
    let (dw, dh) = match it.ty.as_str() {
        "text" => (240.0, 48.0),
        "icon" => (48.0, 48.0),
        _ => (160.0, 80.0),
    };
    if it.width <= 0.0 {
        it.width = dw;
    }
    if it.height <= 0.0 {
        it.height = dh;
    }
}

/// dws `render.SVG`：确定性、无网络的语义 SVG 预览。
pub fn render_svg(nodes: &[Obj]) -> DtResult<RenderResult> {
    if nodes.len() > MAX_NODES {
        return Err(verr(format!(
            "source.nodes contains {} nodes; maximum is {MAX_NODES}",
            nodes.len()
        )));
    }
    let render_err = |m: String| verr(format!("OpenNodes SVG 预渲染失败: {m}"));
    let mut r = Renderer::new(nodes);
    for i in 0..r.items.len() {
        r.world(i);
    }
    let b = r.scene_bounds();
    if let Some(e) = r.layout_error.take() {
        return Err(render_err(e));
    }
    if !(b.x.is_finite() && b.y.is_finite() && b.width.is_finite() && b.height.is_finite()) {
        return Err(render_err("scene bounds overflow SVG layout".into()));
    }
    let mut body = String::new();
    body.push_str("<svg xmlns=\"http://www.w3.org/2000/svg\" role=\"img\" aria-label=\"DWS OpenNodes semantic preview\" viewBox=\"");
    body.push_str(&format!(
        "{} {} {} {}",
        num(b.x),
        num(b.y),
        num(b.width),
        num(b.height)
    ));
    body.push_str(&format!(
        "\" width=\"{}\" height=\"{}\">\n",
        num(b.width),
        num(b.height)
    ));
    body.push_str("  <title>DWS OpenNodes semantic preview</title>\n");
    body.push_str("  <desc>Approximate local preview. Final DingTalk whiteboard rendering may differ.</desc>\n");
    body.push_str("  <defs>\n");
    body.push_str("    <marker id=\"arrow-filled\" markerWidth=\"10\" markerHeight=\"10\" refX=\"9\" refY=\"3\" orient=\"auto\" markerUnits=\"strokeWidth\"><path d=\"M0,0 L0,6 L9,3 z\" fill=\"context-stroke\"/></marker>\n");
    body.push_str("    <marker id=\"arrow-open\" markerWidth=\"10\" markerHeight=\"10\" refX=\"9\" refY=\"3\" orient=\"auto\" markerUnits=\"strokeWidth\"><path d=\"M0,0 L9,3 L0,6\" fill=\"none\" stroke=\"context-stroke\"/></marker>\n");
    body.push_str("  </defs>\n");
    body.push_str(&format!(
        "  <rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"#ffffff\"/>\n",
        num(b.x),
        num(b.y),
        num(b.width),
        num(b.height)
    ));
    for i in 0..r.items.len() {
        if r.items[i].hidden {
            continue;
        }
        let s = r.render_item(i);
        body.push_str(&s);
        if let Some(e) = r.layout_error.take() {
            return Err(render_err(e));
        }
        if body.len() > MAX_SVG_BYTES {
            return Err(render_err(format!(
                "rendered SVG exceeds {MAX_SVG_BYTES} bytes"
            )));
        }
    }
    body.push_str("</svg>\n");
    let fidelity = if r.placehold > 0 {
        "placeholder"
    } else if r.approx > 0 {
        "approximate"
    } else {
        "exact"
    };
    Ok(RenderResult {
        svg: body,
        bounds: b,
        fidelity,
        node_count: nodes.len(),
        rendered_count: r.exact + r.approx + r.placehold,
        exact_count: r.exact,
        approximate_count: r.approx,
        placeholder_count: r.placehold,
        warnings: r.warnings,
    })
}

/// 整数值输出为 JSON 整数（Go 对 float64 `1` 编码为 `1`）。
fn jnum(v: f64) -> Value {
    if v.fract() == 0.0 && v.abs() < 9.0e15 {
        json!(v as i64)
    } else {
        json!(v)
    }
}

impl DingTalkBot {
    fn wb_render_source(&self, raw: &str) -> DtResult<String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err(src_err("source is required"));
        }
        if raw.starts_with('{') {
            if raw.len() > MAX_SOURCE_BYTES {
                return Err(src_err(format!("source exceeds {MAX_SOURCE_BYTES} bytes")));
            }
            return Ok(raw.to_string());
        }
        if raw == "-" {
            return Err(verr("whiteboard render 不支持从 stdin 读取 --source"));
        }
        let rel = raw.strip_prefix('@').unwrap_or(raw);
        let path = safe_input_path(&self.options().cwd, rel)?;
        let data = std::fs::read(&path)
            .map_err(|e| verr(format!("无法读取 OpenNodes 预渲染源文件 {rel:?}: {e}")))?;
        if data.len() > MAX_SOURCE_BYTES {
            return Err(src_err(format!(
                "source file exceeds {MAX_SOURCE_BYTES} bytes"
            )));
        }
        String::from_utf8(data).map_err(src_err)
    }

    /// 把 OpenNodes V1 本地预渲染为确定性 SVG（dws `whiteboard render`）。
    ///
    /// 纯本地，不访问网络；输出写在 cwd 内（`.svg`，已存在时需 `force`），原子写入。
    /// 与 dws 一致，不支持 dry_run（dry_run 时拒绝且不写文件）。返回
    /// `{artifactPath, mimeType, sourceDigest, rendererVersion, fidelity, nodeCount, renderedCount, exactCount,
    /// approximateCount, placeholderCount, svgBytes, bounds, warnings, warningCodes, remoteReads:false,
    /// nextAction:"await_user_confirmation", confirmationInstruction, disclaimer}`。
    /// `sourceDigest` 可传给 [`Self::whiteboard_create_with_content`] 的 `expected_source_digest`；
    /// 向用户展示 SVG 并获明确确认之前不要创建白板。
    pub async fn whiteboard_render(&self, o: WhiteboardRenderOptions) -> ApiResult {
        let r = (|| {
            if self.options().dry_run {
                return Err(verr("whiteboard render 不支持 dry_run；未写入文件"));
            }
            let text = self.wb_render_source(&o.source)?;
            let nodes = parse_open_source(&text)?;
            let rendered = render_svg(&nodes)?;
            let digest = core::canonical_source_digest(&nodes);
            let out = o.output.trim();
            if out.is_empty() {
                return Err(verr("--output 不能为空"));
            }
            let is_svg = std::path::Path::new(out)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("svg"));
            if !is_svg {
                return Err(verr("--output 必须使用 .svg 扩展名，例如 preview.svg"));
            }
            let path = safe_input_path(&self.options().cwd, out)?;
            match std::fs::symlink_metadata(&path) {
                Ok(_) if !o.force => {
                    return Err(verr(format!(
                        "输出文件已存在：{}；更换 output，或明确设置 force 原子替换现有文件",
                        path.display()
                    )))
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(verr(format!("无法检查输出文件: {e}"))),
            }
            atomic_write(&path, rendered.svg.as_bytes()).map_err(|e| DtError {
                message: format!("无法原子写入 SVG 预览文件: {}", e.message),
                ..e
            })?;
            let codes: BTreeSet<&str> = rendered.warnings.iter().map(|w| w.code.as_str()).collect();
            let b = rendered.bounds;
            Ok::<_, DtError>(json!({
                "artifactPath": path.display().to_string(),
                "mimeType": "image/svg+xml",
                "sourceDigest": digest,
                "rendererVersion": RENDERER_VERSION,
                "fidelity": rendered.fidelity,
                "nodeCount": rendered.node_count,
                "renderedCount": rendered.rendered_count,
                "exactCount": rendered.exact_count,
                "approximateCount": rendered.approximate_count,
                "placeholderCount": rendered.placeholder_count,
                "svgBytes": rendered.svg.len(),
                "bounds": { "x": jnum(b.x), "y": jnum(b.y), "width": jnum(b.width), "height": jnum(b.height) },
                "warnings": rendered.warnings.iter().map(RenderWarning::to_json).collect::<Vec<_>>(),
                "warningCodes": codes,
                "remoteReads": false,
                "nextAction": "await_user_confirmation",
                "confirmationInstruction": "向用户展示此 SVG、fidelity 和全部 warnings，然后停止执行并等待用户明确确认当前版本；用户要求修改时重新渲染并再次确认。最初的创建请求、Agent 自检通过和 sourceDigest 匹配均不代表用户确认。确认后才能使用同一 source 和 sourceDigest 创建，不能自行添加 --yes。",
                "disclaimer": "预览用于确认内容、结构和大致布局；实际白板的字体、换行、图形细节及连接线路径可能略有差异。",
            }))
        })();
        match r {
            Ok(d) => done(SERVER, TOOL, d),
            Err(e) => fail(SERVER, TOOL, e),
        }
    }
}
