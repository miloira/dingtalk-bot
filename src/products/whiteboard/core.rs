//! dws `internal/whiteboard`（routing / template 常量）与 `internal/whiteboard/opennodes` 的校验部分，
//! 以及 `internal/shortcut/whiteboard` 里 +query / +update / +diff / +insert-image 共用的响应校验。
use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::dingtalk::{DtError, DtResult};
use crate::products::devdoc::rc;
use crate::products::oa::common::{rerr, verr};

pub const SERVER: &str = "whiteboard";
pub const EMBEDDED_QUERY_TOOL: &str = "read_whiteboard_content";
pub const EMBEDDED_UPDATE_TOOL: &str = "update_whiteboard";
pub const STANDALONE_CREATE_TOOL: &str = "create_whiteboard";
pub const STANDALONE_QUERY_TOOL: &str = "get_whiteboard_detail";
pub const STANDALONE_UPDATE_TOOL: &str = "update_whiteboard_content";
pub const STANDALONE_EXPORT_TOOL: &str = "export_whiteboard";
pub const STANDALONE_EXPORT_QUERY_TOOL: &str = "query_export_job";

pub(crate) type Obj = Map<String, Value>;

/// 内嵌（文档里的白板卡片）或独立白板。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Embedded,
    Standalone,
}

/// 一次已选定的 MCP 调用。
#[derive(Debug, Clone)]
pub struct Call {
    pub kind: Kind,
    pub tool: &'static str,
    pub args: Obj,
}

/// dws `whiteboard.ResolveKind`：显式给出 `part_id` 选内嵌分支，否则独立白板。
pub fn resolve_kind(node: &str, part_id: Option<&str>) -> DtResult<Kind> {
    if node.trim().is_empty() {
        return Err(verr("--node 去除空白后不能为空"));
    }
    match part_id {
        None => Ok(Kind::Standalone),
        Some(p) if p.trim().is_empty() => Err(verr("--part-id 已显式提供但内容为空")),
        Some(_) => Ok(Kind::Embedded),
    }
}

/// dws `whiteboard.BuildQueryCall`。
pub fn build_query_call(
    node: &str,
    part_id: Option<&str>,
    view: Option<&str>,
    page_id: Option<&str>,
) -> DtResult<Call> {
    let kind = resolve_kind(node, part_id)?;
    if kind == Kind::Embedded {
        if view.is_some() || page_id.is_some() {
            return Err(verr(
                "内嵌白板查询不支持 --view 或 --page-id；请仅提供 --node 和 --part-id",
            ));
        }
        let mut a = Obj::new();
        a.insert("nodeId".into(), json!(node.trim()));
        a.insert("partId".into(), json!(part_id.unwrap_or("").trim()));
        return Ok(Call {
            kind,
            tool: EMBEDDED_QUERY_TOOL,
            args: a,
        });
    }
    let v = view.map(str::trim).unwrap_or("");
    if view.is_some() && v.is_empty() {
        return Err(verr("--view 已显式提供但内容为空"));
    }
    let v = if v.is_empty() { "summary" } else { v };
    match v {
        "summary" | "all" => {
            if page_id.is_some() {
                return Err(verr("独立白板仅在 --view page 时允许提供 --page-id"));
            }
        }
        "page" => {
            if page_id.is_none_or(|p| p.trim().is_empty()) {
                return Err(verr("独立白板 --view page 时必须提供非空 --page-id"));
            }
        }
        _ => return Err(verr("--view 只能是 summary、page 或 all")),
    }
    let mut a = Obj::new();
    a.insert("nodeId".into(), json!(node.trim()));
    a.insert("view".into(), json!(v));
    if v == "page" {
        a.insert("pageId".into(), json!(page_id.unwrap_or("").trim()));
    }
    Ok(Call {
        kind,
        tool: STANDALONE_QUERY_TOOL,
        args: a,
    })
}

/// `whiteboard +update / update` 的目标与幂等参数。
#[derive(Debug, Clone, Default)]
pub struct UpdateTarget {
    /// 文档或独立白板节点 ID / URL
    pub node: String,
    /// 文档内白板 part ID；`Some` 选内嵌分支
    pub part_id: Option<String>,
    /// 独立白板目标页（overwrite 必填）
    pub page_id: Option<String>,
    /// 独立白板最新 revision（独立白板必填，非负）
    pub expected_revision: Option<i64>,
    /// 独立白板 1-128 字符幂等请求 ID（独立白板必填）
    pub request_id: Option<String>,
}

pub(crate) fn request_id_re() -> &'static Regex {
    crate::util::static_regex!(r"^[A-Za-z0-9._:-]{1,128}$")
}

/// dws `whiteboard.BuildUpdateCall`。`nodes_json` 为已校验节点数组的 JSON 文本。
pub fn build_update_call(t: &UpdateTarget, mode: &str, nodes_json: &str) -> DtResult<Call> {
    let kind = resolve_kind(&t.node, t.part_id.as_deref())?;
    if mode != "append" && mode != "overwrite" {
        return Err(verr("白板更新 mode 只能是 append 或 overwrite"));
    }
    if nodes_json.trim().is_empty() {
        return Err(verr("白板更新 nodes 不能为空"));
    }
    let page = t.page_id.as_deref().map(str::trim);
    if page == Some("") {
        return Err(verr("--page-id 已显式提供但内容为空"));
    }
    let mut a = Obj::new();
    a.insert("nodeId".into(), json!(t.node.trim()));
    if kind == Kind::Embedded {
        if t.page_id.is_some() || t.expected_revision.is_some() || t.request_id.is_some() {
            return Err(verr(
                "内嵌白板更新不支持 --page-id、--expected-revision 或 --request-id",
            ));
        }
        a.insert(
            "partId".into(),
            json!(t.part_id.as_deref().unwrap_or("").trim()),
        );
        a.insert("mode".into(), json!(mode));
        a.insert("nodes".into(), json!(nodes_json));
        return Ok(Call {
            kind,
            tool: EMBEDDED_UPDATE_TOOL,
            args: a,
        });
    }
    let Some(rev) = t.expected_revision else {
        return Err(verr("独立白板更新必须提供 --expected-revision"));
    };
    if rev < 0 {
        return Err(verr("--expected-revision 必须是非负整数"));
    }
    let rid = t.request_id.as_deref().map(str::trim).unwrap_or("");
    if rid.is_empty() {
        return Err(verr("独立白板更新必须提供非空 --request-id"));
    }
    if !request_id_re().is_match(rid) {
        return Err(verr(
            "--request-id 必须为 1-128 个字符，且只能包含字母、数字、点、下划线、冒号和连字符",
        ));
    }
    if mode == "overwrite" && page.is_none() {
        return Err(verr("独立白板 overwrite 更新必须提供非空 --page-id"));
    }
    a.insert("mode".into(), json!(mode));
    a.insert("nodes".into(), json!(nodes_json));
    a.insert("expectedRevision".into(), json!(rev));
    a.insert("requestId".into(), json!(rid));
    if let Some(p) = page {
        a.insert("pageId".into(), json!(p));
    }
    Ok(Call {
        kind,
        tool: STANDALONE_UPDATE_TOOL,
        args: a,
    })
}

/// dws `whiteboard.ValidateCreateRequestID`。
pub fn validate_create_request_id(v: &str) -> DtResult<()> {
    let v = v.trim();
    if v.is_empty() {
        return Err(verr("--request-id 去除空白后不能为空"));
    }
    if !request_id_re().is_match(v) {
        return Err(verr(format!("--request-id {v:?} 必须为 1-128 个字符，且只能包含字母、数字、点、下划线、冒号和连字符")));
    }
    Ok(())
}

/* ---------------- OpenNodes source 解析与校验 ---------------- */

/// 已校验的更新载荷（dws `parsedUpdate`）。
#[derive(Debug, Clone)]
pub struct ParsedUpdate {
    pub overwrite: bool,
    pub nodes_json: String,
    pub nodes: Vec<Obj>,
}

pub(crate) fn non_empty_str(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

/// dws `nonNegativeInt`。
pub(crate) fn non_neg_int(v: Option<&Value>) -> Option<i64> {
    let Some(Value::Number(n)) = v else {
        return None;
    };
    if let Some(i) = n.as_i64() {
        return (i >= 0).then_some(i);
    }
    let f = n.as_f64()?;
    (f >= 0.0 && f.fract() == 0.0 && f < 9.2e18).then_some(f as i64)
}

fn finite(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|f| f.is_finite())
}

/// dws `decodeNodeArray`：显式非空对象数组，每项有唯一非空 id 与非空 type。
pub(crate) fn decode_node_array(v: Option<&Value>, field: &str) -> DtResult<Vec<Obj>> {
    let a = match v {
        None => return Err(verr(format!("{field} 必须是显式数组"))),
        Some(Value::Null) => return Err(verr(format!("{field} 不能为 null"))),
        Some(Value::Array(a)) => a,
        Some(_) => return Err(verr(format!("{field} 必须是数组"))),
    };
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(a.len());
    for (i, it) in a.iter().enumerate() {
        let Value::Object(m) = it else {
            return Err(verr(format!("{field}[{i}] 必须是非空对象")));
        };
        if m.is_empty() {
            return Err(verr(format!("{field}[{i}] 必须是非空对象")));
        }
        let Some(id) = non_empty_str(m.get("id")) else {
            return Err(verr(format!("{field}[{i}].id 必须是非空稳定身份")));
        };
        if !seen.insert(id.clone()) {
            return Err(verr(format!("{field} 含重复节点 id {id:?}")));
        }
        if non_empty_str(m.get("type")).is_none() {
            return Err(verr(format!("{field}[{i}].type 必须是非空字符串")));
        }
        out.push(m.clone());
    }
    Ok(out)
}

fn has(m: &Obj, k: &str) -> bool {
    m.contains_key(k)
}

fn point_ok(v: Option<&Value>, path: &str) -> DtResult<()> {
    let Some(Value::Object(p)) = v else {
        return Err(verr(format!("{path} 必须是包含有限 x/y 的点对象")));
    };
    if p.is_empty() {
        return Err(verr(format!("{path} 必须是包含有限 x/y 的点对象")));
    }
    for axis in ["x", "y"] {
        if finite(p.get(axis)).is_none() {
            return Err(verr(format!("{path}.{axis} 必须是有限数值")));
        }
    }
    Ok(())
}

fn connector_endpoint(
    v: Option<&Value>,
    path: &str,
    by_id: &std::collections::HashMap<String, &Obj>,
) -> DtResult<String> {
    let Some(Value::Object(e)) = v.filter(|v| v.as_object().is_some_and(|m| !m.is_empty())) else {
        return Err(verr(format!("{path} 必须是非空端点对象")));
    };
    let Some(t) = non_empty_str(e.get("type")) else {
        return Err(verr(format!("{path}.type 必须是 point 或 node")));
    };
    if let Some(m) = e.get("marker").filter(|m| !m.is_null()) {
        let ok = m
            .as_object()
            .filter(|o| !o.is_empty())
            .and_then(|o| non_empty_str(o.get("catalogId")))
            .is_some_and(|c| ["none", "arrow.open", "arrow.filled"].contains(&c.as_str()));
        if !ok {
            return Err(verr(format!(
                "{path}.marker.catalogId 必须是 none、arrow.open 或 arrow.filled"
            )));
        }
    }
    match t.as_str() {
        "point" => {
            if has(e, "nodeRef") {
                return Err(verr(format!("{path} 的 point 端点不能包含 nodeRef")));
            }
            if has(e, "anchor") {
                return Err(verr(format!("{path} 的 point 端点不能包含 anchor")));
            }
            point_ok(e.get("point"), &format!("{path}.point"))?;
            Ok(String::new())
        }
        "node" => {
            if has(e, "point") {
                return Err(verr(format!("{path} 的 node 端点不能包含 point")));
            }
            if has(e, "resolvedPoint") {
                return Err(verr(format!(
                    "{path}.resolvedPoint 是 query-only 字段，不能回写"
                )));
            }
            let Some(r) = e
                .get("nodeRef")
                .and_then(Value::as_object)
                .filter(|r| !r.is_empty())
            else {
                return Err(verr(format!("{path}.nodeRef 必须是非空对象")));
            };
            let scope = non_empty_str(r.get("scope"));
            let id = non_empty_str(r.get("id"));
            let (Some(scope), Some(id)) = (scope, id) else {
                return Err(verr(format!(
                    "{path}.nodeRef 必须使用 {{\"scope\":\"request\",\"id\":\"<同一请求节点ID>\"}}"
                )));
            };
            if scope != "request" {
                return Err(verr(format!(
                    "{path}.nodeRef 必须使用 {{\"scope\":\"request\",\"id\":\"<同一请求节点ID>\"}}"
                )));
            }
            let Some(target) = by_id.get(&id) else {
                return Err(verr(format!(
                    "{path}.nodeRef.id 必须引用同一 source.nodes 请求中的节点"
                )));
            };
            let tt = non_empty_str(target.get("type")).unwrap_or_default();
            if !["shape", "text", "stickyNote", "frame", "group", "path"].contains(&tt.as_str()) {
                return Err(verr(format!("{path}.nodeRef 只能引用同一请求中的 shape、text、stickyNote、frame、group 或 path")));
            }
            if target.get("hidden") == Some(&Value::Bool(true)) {
                return Err(verr(format!("{path}.nodeRef 不能引用 hidden 节点")));
            }
            if let Some(av) = e.get("anchor") {
                let Some(a) = av.as_object().filter(|a| !a.is_empty()) else {
                    return Err(verr(format!("{path}.anchor 必须是非空对象")));
                };
                if has(a, "position") {
                    return Err(verr(format!(
                        "{path}.anchor.position 是 query-only 字段，不能回写"
                    )));
                }
                match non_empty_str(a.get("mode")).as_deref() {
                    Some("auto") => {
                        if has(a, "side") {
                            return Err(verr(format!("{path}.anchor.side 在 auto 模式下禁止提供")));
                        }
                    }
                    Some("fixed") => {
                        let ok = non_empty_str(a.get("side")).is_some_and(|s| {
                            ["top", "right", "bottom", "left"].contains(&s.as_str())
                        });
                        if !ok {
                            return Err(verr(format!("{path}.anchor.side 在 fixed 模式下必须是 top、right、bottom 或 left")));
                        }
                    }
                    _ => return Err(verr(format!("{path}.anchor.mode 必须是 auto 或 fixed"))),
                }
            }
            Ok(id)
        }
        _ => Err(verr(format!("{path}.type 必须是 point 或 node"))),
    }
}

/// dws `validateWhiteboardConnectors`。
pub(crate) fn validate_connectors(nodes: &[Obj]) -> DtResult<()> {
    let by_id: std::collections::HashMap<String, &Obj> = nodes
        .iter()
        .map(|n| (non_empty_str(n.get("id")).unwrap_or_default(), n))
        .collect();
    for (i, n) in nodes.iter().enumerate() {
        if non_empty_str(n.get("type")).as_deref() != Some("connector") {
            continue;
        }
        let path = format!("--source source.nodes[{i}] connector");
        for f in [
            "x",
            "y",
            "width",
            "height",
            "angle",
            "parentId",
            "absoluteBounds",
            "resolvedPath",
        ] {
            if has(n, f) {
                return Err(verr(format!(
                    "{path} 不能包含 query-only 或服务端推导字段 {f:?}"
                )));
            }
        }
        let s = connector_endpoint(n.get("start"), &format!("{path}.start"), &by_id)?;
        let e = connector_endpoint(n.get("end"), &format!("{path}.end"), &by_id)?;
        if !s.is_empty() && s == e {
            return Err(verr(format!("{path} 的 start/end 不能引用同一个节点")));
        }
        let routing = non_empty_str(n.get("routing")).unwrap_or_default();
        if !["straight", "polyline", "curve", "orthogonal"].contains(&routing.as_str()) {
            return Err(verr(format!(
                "{path}.routing 必须是 straight、polyline、curve 或 orthogonal"
            )));
        }
        let wp = n.get("waypoints");
        if routing == "straight" && wp.is_some() {
            return Err(verr(format!(
                "{path}.waypoints 在 straight routing 下禁止提供，包括空数组"
            )));
        }
        if routing == "polyline" && wp.is_none() {
            return Err(verr(format!(
                "{path}.waypoints 在 polyline routing 下至少需要一个点"
            )));
        }
        if let Some(w) = wp {
            let Some(arr) = w
                .as_array()
                .filter(|a| routing != "polyline" || !a.is_empty())
            else {
                return Err(verr(format!(
                    "{path}.waypoints 必须是符合 routing 约束的显式点数组"
                )));
            };
            for (j, p) in arr.iter().enumerate() {
                point_ok(Some(p), &format!("{path}.waypoints[{j}]"))?;
            }
        }
    }
    Ok(())
}

fn node_issue(i: usize, field: &str, code: &str) -> DtError {
    verr(format!(
        "OpenNodes {code}: /source/nodes/{i}/{field}；请修正源文件后重新 render/+diff 并确认"
    ))
}

/// dws `opennodes.ValidateNodes`（含富文本校验 [`super::text::validate_text`]）。
pub(crate) fn validate_nodes(nodes: &[Obj]) -> DtResult<()> {
    for (i, n) in nodes.iter().enumerate() {
        if has(n, "presentationOrder") && n.get("type").and_then(Value::as_str) != Some("frame") {
            return Err(verr(format!(
                "OpenNodes presentationOrder 只允许出现在 frame 节点：/source/nodes/{i}/presentationOrder"
            )));
        }
    }
    super::text::validate_text(nodes)?;
    let mut index_by_id = std::collections::HashMap::new();
    for (i, n) in nodes.iter().enumerate() {
        for k in ["id", "parentId"] {
            if let Some(v) = n.get(k) {
                if v.as_str().is_none_or(|s| s.trim().is_empty()) {
                    return Err(node_issue(i, k, "invalidValue"));
                }
            }
        }
        let ty = n.get("type").and_then(Value::as_str).unwrap_or("");
        for k in [
            "x",
            "y",
            "width",
            "height",
            "angle",
            "zIndex",
            "presentationOrder",
        ] {
            let Some(v) = n.get(k) else { continue };
            let Some(f) = finite(Some(v)) else {
                return Err(node_issue(i, k, "invalidValue"));
            };
            let bad = ((k == "width" || k == "height") && f <= 0.0)
                || ((k == "zIndex" || k == "presentationOrder") && (f.fract() != 0.0 || f < 0.0))
                || (k == "angle" && ty == "frame" && f != 0.0);
            if bad {
                return Err(node_issue(i, k, "invalidValue"));
            }
        }
        if n.get("hidden").is_some_and(|v| !v.is_boolean()) {
            return Err(node_issue(i, "hidden", "invalidType"));
        }
        if let Some(l) = n.get("layer") {
            if !["background", "normal", "foreground"].contains(&l.as_str().unwrap_or("?")) {
                return Err(node_issue(i, "layer", "invalidValue"));
            }
        }
        if ty == "image" {
            let res = n.get("resource").and_then(Value::as_object);
            if res.is_none_or(|r| r.get("kind").and_then(Value::as_str) != Some("managed")) {
                return Err(node_issue(i, "resource", "invalidValue"));
            }
            let res = res.unwrap();
            for k in ["resourceId", "url"] {
                if res
                    .get(k)
                    .and_then(Value::as_str)
                    .is_none_or(|s| s.trim().is_empty())
                {
                    return Err(node_issue(i, &format!("resource/{k}"), "invalidValue"));
                }
            }
            for k in ["intrinsicWidth", "intrinsicHeight"] {
                let ok = finite(n.get(k))
                    .is_some_and(|f| f > 0.0 && f <= 9007199254740991.0 && f.fract() == 0.0);
                if !ok {
                    return Err(node_issue(i, k, "invalidValue"));
                }
            }
        }
        if let Some(id) = n
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            if index_by_id.insert(id.to_string(), i).is_some() {
                return Err(node_issue(i, "id", "duplicateTemporaryId"));
            }
        }
    }
    let mut parents = vec![usize::MAX; nodes.len()];
    for (i, n) in nodes.iter().enumerate() {
        let ty = n.get("type").and_then(Value::as_str).unwrap_or("");
        if let Some(pid) = n
            .get("parentId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            let Some(&pi) = index_by_id.get(pid) else {
                return Err(node_issue(i, "parentId", "referenceNotFound"));
            };
            let pt = nodes[pi].get("type").and_then(Value::as_str).unwrap_or("");
            if (pt != "group" && pt != "frame") || ty == "connector" || ty == "frame" {
                return Err(node_issue(i, "parentId", "invalidParent"));
            }
            parents[i] = pi;
        }
        if ty == "connector" {
            let mut first = String::new();
            for key in ["start", "end"] {
                let ep = n.get(key).and_then(Value::as_object);
                if ep.and_then(|e| e.get("type")).and_then(Value::as_str) != Some("node") {
                    continue;
                }
                let r = ep.and_then(|e| e.get("nodeRef")).and_then(Value::as_object);
                if r.and_then(|r| r.get("scope")).and_then(Value::as_str) != Some("request") {
                    return Err(node_issue(
                        i,
                        &format!("{key}/nodeRef/scope"),
                        "referenceScopeUnsupported",
                    ));
                }
                let id = r
                    .and_then(|r| r.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let Some(&ti) = index_by_id.get(id) else {
                    return Err(node_issue(
                        i,
                        &format!("{key}/nodeRef/id"),
                        "referenceNotFound",
                    ));
                };
                let tt = nodes[ti].get("type").and_then(Value::as_str).unwrap_or("");
                if !["shape", "text", "stickyNote", "frame", "group", "path"].contains(&tt)
                    || nodes[ti].get("hidden") == Some(&Value::Bool(true))
                {
                    return Err(node_issue(
                        i,
                        &format!("{key}/nodeRef/id"),
                        "connectorTargetUnsupported",
                    ));
                }
                if key == "start" {
                    first = id.to_string();
                } else if first == id {
                    return Err(node_issue(
                        i,
                        &format!("{key}/nodeRef/id"),
                        "connectorSelfLoop",
                    ));
                }
            }
        }
    }
    // 父链成环检测（dws 三色标记）
    let mut color = vec![0u8; nodes.len()];
    for i in 0..nodes.len() {
        let mut c = i;
        while c != usize::MAX && color[c] == 0 {
            color[c] = 1;
            c = parents[c];
        }
        if c != usize::MAX && color[c] == 1 {
            return Err(node_issue(c, "parentId", "parentCycle"));
        }
        let mut c = i;
        while c != usize::MAX && color[c] == 1 {
            color[c] = 2;
            c = parents[c];
        }
    }
    Ok(())
}

/// dws `parseWhiteboardSource`：`{"overwrite":bool,"source":{"schemaVersion":"1.0","catalogVersion":"dml-v1","nodes":[...]}}`，
/// 禁止未知字段。
pub fn parse_source(raw: &str) -> DtResult<ParsedUpdate> {
    if raw.trim().is_empty() {
        return Err(verr("--source 必须是非空 OpenNodes V1 JSON"));
    }
    let v: Value = serde_json::from_str(raw)
        .map_err(|e| verr(format!("--source 不是合法 OpenNodes V1 JSON: {e}")))?;
    let Value::Object(top) = v else {
        return Err(verr("--source 不是合法 OpenNodes V1 JSON: 顶层必须是对象"));
    };
    for k in top.keys() {
        if k != "overwrite" && k != "source" {
            return Err(verr(format!(
                "--source 不是合法 OpenNodes V1 JSON: json: unknown field {k:?}"
            )));
        }
    }
    let overwrite = match top.get("overwrite") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            return Err(verr(
                "--source 不是合法 OpenNodes V1 JSON: overwrite 必须是布尔值",
            ))
        }
    };
    let Some(Value::Object(src)) = top.get("source") else {
        return Err(verr("--source 缺少 source 对象"));
    };
    for k in src.keys() {
        if !["schemaVersion", "catalogVersion", "nodes"].contains(&k.as_str()) {
            return Err(verr(format!(
                "--source 不是合法 OpenNodes V1 JSON: json: unknown field {k:?}"
            )));
        }
    }
    if src.get("schemaVersion").and_then(Value::as_str) != Some("1.0") {
        return Err(verr("--source source.schemaVersion 必须为 \"1.0\""));
    }
    if src.get("catalogVersion").and_then(Value::as_str) != Some("dml-v1") {
        return Err(verr("--source source.catalogVersion 必须为 \"dml-v1\""));
    }
    let nodes = decode_node_array(src.get("nodes"), "--source source.nodes")?;
    validate_connectors(&nodes)?;
    validate_nodes(&nodes)?;
    if !overwrite && nodes.is_empty() {
        return Err(verr("append 模式至少需要一个 source.nodes 节点"));
    }
    let nodes_json = serde_json::to_string(&nodes).map_err(|e| DtError::api(e.to_string()))?;
    Ok(ParsedUpdate {
        overwrite,
        nodes_json,
        nodes,
    })
}

/// Go `json.Marshal` 风格的规范编码：对象键排序，`<`、`>`、`&` 转义为 `\u003c` 等。
pub(crate) fn go_json(v: &Value) -> String {
    fn esc(s: &str, out: &mut String) {
        let enc = serde_json::to_string(s).unwrap_or_default();
        for c in enc.chars() {
            match c {
                '<' => out.push_str("\\u003c"),
                '>' => out.push_str("\\u003e"),
                '&' => out.push_str("\\u0026"),
                '\u{2028}' => out.push_str("\\u2028"),
                '\u{2029}' => out.push_str("\\u2029"),
                c => out.push(c),
            }
        }
    }
    fn walk(v: &Value, out: &mut String) {
        match v {
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                out.push('{');
                for (i, k) in keys.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    esc(k, out);
                    out.push(':');
                    walk(&m[*k], out);
                }
                out.push('}');
            }
            Value::Array(a) => {
                out.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    walk(x, out);
                }
                out.push(']');
            }
            Value::String(s) => esc(s, out),
            other => out.push_str(&other.to_string()),
        }
    }
    let mut s = String::new();
    walk(v, &mut s);
    s
}

pub(crate) fn sha256_digest(data: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(data)))
}

/// dws `opennodes.DigestUpdate`：`{"overwrite":..,"source":{"schemaVersion","catalogVersion","nodes"}}` 的 sha256。
pub fn source_digest(p: &ParsedUpdate) -> String {
    // Go 结构体字段按声明顺序编码，map 按键排序
    let nodes = go_json(&Value::Array(
        p.nodes.iter().cloned().map(Value::Object).collect(),
    ));
    let s = format!(
        "{{\"overwrite\":{},\"source\":{{\"schemaVersion\":\"1.0\",\"catalogVersion\":\"dml-v1\",\"nodes\":{nodes}}}}}",
        p.overwrite
    );
    sha256_digest(s.as_bytes())
}

/// dws `opennodes.DigestSource`：`{"schemaVersion","catalogVersion","nodes"}`（Go 结构体字段顺序）的 sha256，
/// 由 `whiteboard render` 输出、`create-with-content --expected-source-digest` 校验。
pub fn canonical_source_digest(nodes: &[Obj]) -> String {
    let nodes = go_json(&Value::Array(
        nodes.iter().cloned().map(Value::Object).collect(),
    ));
    let s =
        format!("{{\"schemaVersion\":\"1.0\",\"catalogVersion\":\"dml-v1\",\"nodes\":{nodes}}}");
    sha256_digest(s.as_bytes())
}

/// dws `validateExpectedSourceDigest`。
pub fn check_expected_digest(expected: Option<&str>, p: &ParsedUpdate) -> DtResult<()> {
    let Some(e) = expected else { return Ok(()) };
    let e = e.trim();
    if !crate::util::static_regex!(r"^sha256:[0-9a-fA-F]{64}$").is_match(e) {
        return Err(
            verr("--expected-source-digest 必须是 sha256:<64位十六进制> 格式")
                .with_code("invalid_expected_source_digest"),
        );
    }
    if !e.eq_ignore_ascii_case(&source_digest(p)) {
        return Err(
            verr("--source 已不同于 +diff 预览时的内容，请重新执行 dws whiteboard +diff")
                .with_code("source_digest_mismatch"),
        );
    }
    Ok(())
}

/* ---------------- 响应校验 ---------------- */

/// dws `requireWhiteboardSuccess`：success=true 且没有冲突的错误文本。
pub(crate) fn require_success<'a>(data: &'a Value, tool: &str) -> DtResult<&'a Obj> {
    let op = format!("{SERVER}/{tool}");
    let env = rc::require_success(data, &op)?;
    for k in ["error", "errorMessage", "errorMsg"] {
        if env
            .get(k)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            return Err(rerr(
                "conflicting_error",
                format!("响应同时声明 success=true 与非空 {k}"),
            ));
        }
    }
    Ok(env)
}

/// dws `decodeResultJSONForTool`：对象或 JSON 字符串。
pub(crate) fn decode_result_json(v: &Value) -> DtResult<Obj> {
    match v {
        Value::Object(m) if m.is_empty() => Err(rerr("empty_result_json", "resultJson 对象为空")),
        Value::Object(m) => Ok(m.clone()),
        Value::String(s) if s.trim().is_empty() => {
            Err(rerr("empty_result_json", "resultJson 字符串为空"))
        }
        Value::String(s) => match serde_json::from_str::<Value>(s) {
            Ok(Value::Object(m)) if !m.is_empty() => Ok(m),
            Ok(_) => Err(rerr(
                "invalid_result_json",
                "resultJson 必须是单一非空 JSON 对象",
            )),
            Err(e) => Err(rerr(
                "invalid_result_json",
                format!("resultJson 不是合法 JSON 对象: {e}"),
            )),
        },
        other => Err(rerr(
            "malformed_result_json",
            format!(
                "resultJson 应为对象或 JSON 字符串，实际为 {}",
                rc::type_name(other)
            ),
        )),
    }
}

/// dws `validateWhiteboardPages`：返回（页、全部节点）。
pub(crate) fn validate_pages(v: Option<&Value>) -> DtResult<(Vec<Obj>, Vec<Obj>)> {
    let Some(Value::Array(raw)) = v else {
        return Err(rerr(
            "malformed_collection",
            format!(
                "resultJson.pages 必须是数组，实际为 {}",
                v.map(rc::type_name).unwrap_or("<nil>")
            ),
        ));
    };
    if raw.is_empty() {
        return Err(rerr("missing_page", "单页白板必须显式返回一个 page"));
    }
    let mut pages = Vec::new();
    let mut nodes = Vec::new();
    let mut page_ids = std::collections::HashSet::new();
    let mut node_ids = std::collections::HashSet::new();
    for (pi, it) in raw.iter().enumerate() {
        let Some(page) = it.as_object().filter(|p| !p.is_empty()) else {
            return Err(rerr(
                "malformed_item",
                format!("resultJson.pages[{pi}] 必须是非空对象"),
            ));
        };
        let Some(pid) = non_empty_str(page.get("id")) else {
            return Err(rerr(
                "missing_page_identity",
                format!("resultJson.pages[{pi}].id 必须是非空稳定身份"),
            ));
        };
        if !page_ids.insert(pid.clone()) {
            return Err(rerr(
                "duplicate_page_identity",
                "resultJson.pages 含重复 page id",
            ));
        }
        let field = format!("resultJson.pages[{pi}].nodes");
        let Some(nv) = page.get("nodes") else {
            return Err(rerr(
                "missing_nodes",
                format!("resultJson.pages[{pi}] 缺少显式 nodes 数组"),
            ));
        };
        let Value::Array(na) = nv else {
            return Err(rerr(
                "malformed_collection",
                format!("{field} 必须是数组，实际为 {}", rc::type_name(nv)),
            ));
        };
        let mut pn = Vec::new();
        for (ni, n) in na.iter().enumerate() {
            let Some(o) = n.as_object().filter(|o| !o.is_empty()) else {
                return Err(rerr(
                    "malformed_item",
                    format!("{field}[{ni}] 必须是非空对象"),
                ));
            };
            let Some(id) = non_empty_str(o.get("id")) else {
                return Err(rerr(
                    "missing_node_identity",
                    format!("{field}[{ni}].id 必须是非空稳定身份"),
                ));
            };
            if !node_ids.insert(id.clone()) {
                return Err(rerr(
                    "duplicate_node_identity",
                    "resultJson.pages 跨页含重复节点 id",
                ));
            }
            if non_empty_str(o.get("type")).is_none() {
                return Err(rerr(
                    "missing_node_type",
                    format!("{field}[{ni}].type 必须是非空字符串"),
                ));
            }
            let mut o = o.clone();
            o.insert("id".into(), json!(id));
            pn.push(o);
        }
        let mut page = page.clone();
        page.insert("id".into(), json!(pid));
        page.insert(
            "nodes".into(),
            Value::Array(pn.iter().cloned().map(Value::Object).collect()),
        );
        nodes.extend(pn);
        pages.push(page);
    }
    Ok((pages, nodes))
}

pub(crate) fn validate_summary_metadata(s: &Obj, node_count: i64) -> DtResult<()> {
    if non_neg_int(s.get("readOnlyNodeCount")).is_none_or(|v| v > node_count) {
        return Err(rerr(
            "malformed_read_only_count",
            "resultSummary.readOnlyNodeCount 必须是不超过 nodeCount 的非负整数",
        ));
    }
    if non_neg_int(s.get("unknownNodeCount")).is_none_or(|v| v > node_count) {
        return Err(rerr(
            "malformed_unknown_count",
            "resultSummary.unknownNodeCount 必须是不超过 nodeCount 的非负整数",
        ));
    }
    if non_neg_int(s.get("resultBytes")).is_none() {
        return Err(rerr(
            "malformed_result_bytes",
            "resultSummary.resultBytes 必须是非负整数",
        ));
    }
    if non_empty_str(s.get("resultSha256")).is_none() {
        return Err(rerr(
            "missing_result_digest",
            "resultSummary.resultSha256 必须是非空字符串",
        ));
    }
    Ok(())
}

pub(crate) fn validate_summary(s: &Obj, nodes: usize, pages: usize) -> DtResult<()> {
    for (k, want) in [("nodeCount", nodes), ("pageCount", pages)] {
        if non_neg_int(s.get(k)) != Some(want as i64) {
            return Err(rerr(
                "summary_count_mismatch",
                format!("resultSummary.{k} 必须等于显式数组长度 {want}"),
            ));
        }
    }
    validate_summary_metadata(s, nodes as i64)
}

fn validate_append_page_summary(s: &Obj, page_nodes: usize) -> DtResult<()> {
    let Some(pc) = non_neg_int(s.get("pageCount")).filter(|p| *p >= 1) else {
        return Err(rerr(
            "summary_count_mismatch",
            "resultSummary.pageCount 必须是正整数",
        ));
    };
    let nc = non_neg_int(s.get("nodeCount"));
    let pn = page_nodes as i64;
    let Some(nc) = nc.filter(|n| *n >= pn && (pc != 1 || *n == pn)) else {
        return Err(rerr(
            "summary_count_mismatch",
            "resultSummary.nodeCount 必须覆盖目标页节点数，单页白板必须相等",
        ));
    };
    validate_summary_metadata(s, nc)
}

fn take_message(env: &Obj, out: &mut Obj) -> DtResult<()> {
    if let Some(m) = env.get("message") {
        let Some(t) = m.as_str() else {
            return Err(rerr("malformed_message", "响应 message 必须是字符串"));
        };
        out.insert("message".into(), json!(t));
    }
    Ok(())
}

fn check_versions(r: &Obj) -> DtResult<()> {
    if non_empty_str(r.get("schemaVersion")).as_deref() != Some("1.0") {
        return Err(rerr(
            "invalid_schema_version",
            "resultJson.schemaVersion 必须为 \"1.0\"",
        ));
    }
    if non_empty_str(r.get("catalogVersion")).as_deref() != Some("dml-v1") {
        return Err(rerr(
            "invalid_catalog_version",
            "resultJson.catalogVersion 必须为 \"dml-v1\"",
        ));
    }
    Ok(())
}

/// dws `projectWhiteboardQuery`（内嵌白板）。
pub fn project_embedded_query(data: &Value, node: &str, part: &str) -> DtResult<Obj> {
    let env = require_success(data, EMBEDDED_QUERY_TOOL)?;
    let Some(v) = env.get("resultJson").filter(|v| !v.is_null()) else {
        return Err(rerr("missing_result_json", "成功响应缺少非空 resultJson"));
    };
    let mut result = decode_result_json(v)?;
    check_versions(&result)?;
    if !result.contains_key("pages") {
        return Err(rerr("missing_pages", "resultJson 缺少显式 pages 数组"));
    }
    let (pages, nodes) = validate_pages(result.get("pages"))?;
    let Some(sv) = env.get("resultSummary") else {
        return Err(rerr(
            "missing_result_summary",
            "成功响应缺少 resultSummary 完整性证据",
        ));
    };
    let Some(summary) = sv.as_object().filter(|s| !s.is_empty()) else {
        return Err(rerr(
            "malformed_result_summary",
            "resultSummary 必须是非空对象",
        ));
    };
    validate_summary(summary, nodes.len(), pages.len())?;
    result.insert(
        "pages".into(),
        Value::Array(pages.into_iter().map(Value::Object).collect()),
    );
    let mut out = Obj::new();
    out.insert("nodeId".into(), json!(node.trim()));
    out.insert("partId".into(), json!(part.trim()));
    out.insert("source".into(), Value::Object(result));
    out.insert("summary".into(), Value::Object(summary.clone()));
    take_message(env, &mut out)?;
    Ok(out)
}

/// dws `projectStandaloneWhiteboardQueryResult`。
pub fn project_standalone_query(data: &Value, req: &Obj, append_readback: bool) -> DtResult<Obj> {
    let env = require_success(data, STANDALONE_QUERY_TOOL)?;
    let want_node = req
        .get("nodeId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let node = non_empty_str(env.get("nodeId"));
    if node.as_deref() != Some(want_node) {
        return Err(rerr(
            "query_target_mismatch",
            "独立白板响应 nodeId 与请求目标不一致",
        ));
    }
    let Some(revision) = non_neg_int(env.get("revision")) else {
        return Err(rerr(
            "invalid_revision",
            "独立白板响应缺少非负整数 revision",
        ));
    };
    let view = req.get("view").and_then(Value::as_str).unwrap_or("").trim();
    if !["summary", "page", "all"].contains(&view) {
        return Err(rerr("query_view_mismatch", "独立白板请求 view 无效"));
    }
    let has_echo = env.contains_key("view");
    if has_echo && non_empty_str(env.get("view")).as_deref() != Some(view) {
        return Err(rerr(
            "query_view_mismatch",
            "独立白板响应 view 与请求不一致",
        ));
    }
    let Some(summary) = env
        .get("resultSummary")
        .and_then(Value::as_object)
        .filter(|s| !s.is_empty())
    else {
        return Err(rerr(
            "malformed_result_summary",
            "独立白板响应 resultSummary 必须是非空对象",
        ));
    };
    let mut out = Obj::new();
    out.insert("nodeId".into(), json!(want_node));
    out.insert("revision".into(), json!(revision));
    out.insert("view".into(), json!(view));
    out.insert("summary".into(), Value::Object(summary.clone()));
    if let Some(v) = env.get("resultJson").filter(|v| !v.is_null()) {
        let mut result = decode_result_json(v)?;
        check_versions(&result)?;
        if !result.contains_key("pages") {
            return Err(rerr("missing_pages", "resultJson 缺少显式 pages 数组"));
        }
        let (pages, nodes) = validate_pages(result.get("pages"))?;
        if append_readback && view == "page" {
            validate_append_page_summary(summary, nodes.len())?;
        } else {
            validate_summary(summary, nodes.len(), pages.len())?;
        }
        if view == "page" {
            let pid = non_empty_str(req.get("pageId")).unwrap_or_default();
            if pid.is_empty()
                || pages.len() != 1
                || pages[0].get("id").and_then(Value::as_str) != Some(pid.as_str())
            {
                return Err(rerr(
                    "query_page_mismatch",
                    "独立白板响应必须仅包含请求的页面",
                ));
            }
        }
        result.insert(
            "pages".into(),
            Value::Array(pages.into_iter().map(Value::Object).collect()),
        );
        out.insert("source".into(), Value::Object(result));
    }
    if let Some(u) = env.get("resultDownloadUrl") {
        let Some(u) = non_empty_str(Some(u)) else {
            return Err(rerr(
                "malformed_download_url",
                "resultDownloadUrl 必须是非空字符串",
            ));
        };
        if out.contains_key("source") {
            return Err(rerr(
                "conflicting_result_payload",
                "resultJson 与 resultDownloadUrl 必须互斥",
            ));
        }
        out.insert("resultDownloadUrl".into(), json!(u));
    }
    let has_src = out.contains_key("source");
    let has_url = out.contains_key("resultDownloadUrl");
    if view != "summary" && !has_src && !has_url {
        return Err(rerr(
            "missing_result_payload",
            "page/all 查询缺少 resultJson 或 resultDownloadUrl",
        ));
    }
    if !has_echo {
        if view == "summary" {
            let n = non_neg_int(summary.get("nodeCount"));
            let p = non_neg_int(summary.get("pageCount"));
            let (Some(n), Some(p)) = (n, p) else {
                return Err(rerr(
                    "unverifiable_query_view",
                    "响应缺少 view 且不是完整的 summary 响应",
                ));
            };
            if has_src || has_url {
                return Err(rerr(
                    "unverifiable_query_view",
                    "响应缺少 view 且不是完整的 summary 响应",
                ));
            }
            validate_summary(summary, n as usize, p as usize)?;
        } else if !has_src {
            return Err(rerr(
                "unverifiable_query_view",
                "响应缺少 view 且没有可校验的完整快照；请修复服务端 view 回显",
            ));
        }
    }
    take_message(env, &mut out)?;
    Ok(out)
}

/// 校验后的写回执（内嵌与独立白板通用字段）。
#[derive(Debug, Clone, Default)]
pub struct Receipt {
    pub message: String,
    pub created: Vec<String>,
    pub id_map: Vec<(String, String)>,
    pub deleted: i64,
    pub page_id: String,
    pub request_id: String,
    pub previous_revision: i64,
    pub committed_revision: i64,
    pub idempotent_replay: bool,
}

impl Receipt {
    pub fn map_get(&self, k: &str) -> Option<&str> {
        self.id_map
            .iter()
            .find(|(a, _)| a == k)
            .map(|(_, b)| b.as_str())
    }

    fn id_map_json(&self) -> Value {
        Value::Object(
            self.id_map
                .iter()
                .map(|(k, v)| (k.clone(), json!(v)))
                .collect(),
        )
    }

    /// dws `projectWhiteboardUpdateReceipt` / `projectStandaloneWhiteboardUpdateReceipt`。
    pub fn to_json(&self, standalone: bool) -> Value {
        let mut m = Obj::new();
        m.insert("message".into(), json!(self.message));
        m.insert("createdNodeIds".into(), json!(self.created));
        m.insert("idMap".into(), self.id_map_json());
        m.insert("deletedNodeCount".into(), json!(self.deleted));
        if standalone {
            m.insert("idempotentReplay".into(), json!(self.idempotent_replay));
            m.insert("previousRevision".into(), json!(self.previous_revision));
            m.insert("committedRevision".into(), json!(self.committed_revision));
            m.insert("pageId".into(), json!(self.page_id));
            m.insert("requestId".into(), json!(self.request_id));
        }
        Value::Object(m)
    }
}

fn string_array(v: Option<&Value>, field: &str) -> DtResult<Vec<String>> {
    let Some(Value::Array(a)) = v else {
        return Err(rerr(
            "malformed_collection",
            format!("{field} 必须是显式数组"),
        ));
    };
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for (i, it) in a.iter().enumerate() {
        let Some(s) = non_empty_str(Some(it)) else {
            return Err(rerr(
                "malformed_item",
                format!("{field}[{i}] 必须是非空身份"),
            ));
        };
        if !seen.insert(s.clone()) {
            return Err(rerr(
                "duplicate_node_identity",
                format!("{field} 含重复节点身份"),
            ));
        }
        out.push(s);
    }
    Ok(out)
}

fn id_map(
    v: Option<&Value>,
    created: &[String],
    expected: &ParsedUpdate,
    allow_missing: bool,
    field: &str,
) -> DtResult<Vec<(String, String)>> {
    let mut map: Vec<(String, String)> = Vec::new();
    match v {
        None | Some(Value::Null) if allow_missing => {
            for (i, n) in expected.nodes.iter().enumerate() {
                map.push((
                    non_empty_str(n.get("id")).unwrap_or_default(),
                    created[i].clone(),
                ));
            }
        }
        Some(Value::Object(m)) => {
            for (k, raw) in m {
                let rid = k.trim().to_string();
                let Some(real) = non_empty_str(Some(raw)).filter(|_| !rid.is_empty()) else {
                    return Err(rerr(
                        "malformed_id_map",
                        format!("{field} 含空请求或真实节点身份"),
                    ));
                };
                map.retain(|(a, _)| a != &rid);
                map.push((rid, real));
            }
        }
        _ => {
            return Err(rerr(
                "malformed_id_map",
                if allow_missing {
                    "idMap 必须是对象、null 或省略".to_string()
                } else {
                    format!("{field} 必须是显式对象")
                },
            ))
        }
    }
    if map.len() != expected.nodes.len() {
        return Err(rerr(
            "receipt_count_mismatch",
            "idMap 数量与请求节点数不一致",
        ));
    }
    for (i, n) in expected.nodes.iter().enumerate() {
        let rid = non_empty_str(n.get("id")).unwrap_or_default();
        if map.iter().find(|(a, _)| *a == rid).map(|(_, b)| b) != Some(&created[i]) {
            return Err(rerr(
                "receipt_identity_mismatch",
                "idMap 没有按请求顺序精确映射 createdNodeIds",
            ));
        }
    }
    Ok(map)
}

/// dws `requireWhiteboardUpdateReceipt`（内嵌白板写回执）。
pub fn require_embedded_receipt(
    data: &Value,
    target: &Obj,
    mode: &str,
    expected: &ParsedUpdate,
) -> DtResult<Receipt> {
    let r = require_success(data, EMBEDDED_UPDATE_TOOL)?;
    for f in ["nodeId", "partId"] {
        let want = target.get(f).and_then(Value::as_str).unwrap_or("").trim();
        if non_empty_str(r.get(f)).as_deref() != Some(want) {
            return Err(rerr(
                "receipt_target_mismatch",
                format!("写回执的 {f} 与请求稳定目标不一致"),
            ));
        }
    }
    let Some(v) = r.get("resultJson").filter(|v| !v.is_null()) else {
        return Err(rerr(
            "missing_terminal_receipt",
            "成功写响应缺少非空 resultJson 终态回执；远端效果未知",
        ));
    };
    let result = decode_result_json(v)?;
    if non_empty_str(result.get("mode")).as_deref() != Some(mode) {
        return Err(rerr("receipt_mode_mismatch", "写回执 mode 与请求不一致"));
    }
    let Some(message) = non_empty_str(result.get("message")) else {
        return Err(rerr(
            "missing_terminal_receipt",
            "成功写响应缺少非空 resultJson.message 终态回执；远端效果未知",
        ));
    };
    let created = string_array(result.get("createdNodeIds"), "resultJson.createdNodeIds")?;
    if created.len() != expected.nodes.len() {
        return Err(rerr(
            "receipt_count_mismatch",
            "createdNodeIds 数量与请求节点数不一致",
        ));
    }
    let map = id_map(
        result.get("idMap"),
        &created,
        expected,
        false,
        "resultJson.idMap",
    )?;
    let Some(deleted) =
        non_neg_int(result.get("deletedNodeCount")).filter(|d| expected.overwrite || *d == 0)
    else {
        return Err(rerr(
            "malformed_deleted_count",
            "deletedNodeCount 必须是非负整数，append 时必须为 0",
        ));
    };
    Ok(Receipt {
        message,
        created,
        id_map: map,
        deleted,
        ..Default::default()
    })
}

/// dws `requireStandaloneWhiteboardUpdateReceipt`。
pub fn require_standalone_receipt(
    data: &Value,
    req: &Obj,
    expected: &ParsedUpdate,
) -> DtResult<Receipt> {
    let r = require_success(data, STANDALONE_UPDATE_TOOL)?;
    let s = |k: &str| {
        req.get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    if non_empty_str(r.get("nodeId")) != Some(s("nodeId")) {
        return Err(rerr(
            "receipt_target_mismatch",
            "独立白板写回执 nodeId 与请求目标不一致",
        ));
    }
    if non_empty_str(r.get("mode")) != Some(s("mode")) {
        return Err(rerr(
            "receipt_mode_mismatch",
            "独立白板写回执 mode 与请求不一致",
        ));
    }
    let Some(page_id) = non_empty_str(r.get("pageId")) else {
        return Err(rerr("missing_page_id", "独立白板写回执缺少实际 pageId"));
    };
    if req.contains_key("pageId") && s("pageId") != page_id {
        return Err(rerr(
            "receipt_page_mismatch",
            "独立白板写回执 pageId 与请求不一致",
        ));
    }
    let want_rid = s("requestId");
    if want_rid.is_empty() {
        return Err(rerr(
            "invalid_request_id_state",
            "独立白板写请求缺少有效的 requestId",
        ));
    }
    if let Some(raw) = r.get("requestId") {
        let Some(echo) = non_empty_str(Some(raw)) else {
            return Err(rerr(
                "malformed_receipt_request_id",
                "独立白板写回执 requestId 必须是非空字符串",
            ));
        };
        if echo != want_rid {
            return Err(rerr(
                "receipt_request_mismatch",
                "独立白板写回执 requestId 与请求幂等键不一致",
            ));
        }
    }
    let prev = non_neg_int(r.get("previousRevision"));
    let want_rev = req.get("expectedRevision").and_then(Value::as_i64);
    let Some(prev) = prev.filter(|p| Some(*p) == want_rev) else {
        return Err(rerr(
            "receipt_revision_mismatch",
            "previousRevision 与 expectedRevision 不一致",
        ));
    };
    let Some(committed) = non_neg_int(r.get("committedRevision")).filter(|c| *c >= prev) else {
        return Err(rerr(
            "invalid_committed_revision",
            "committedRevision 必须是不小于 previousRevision 的整数",
        ));
    };
    let created = string_array(r.get("createdNodeIds"), "createdNodeIds")?;
    if created.len() != expected.nodes.len() {
        return Err(rerr(
            "receipt_count_mismatch",
            "createdNodeIds 数量与请求节点数不一致",
        ));
    }
    let map = id_map(r.get("idMap"), &created, expected, true, "idMap")?;
    let Some(deleted) =
        non_neg_int(r.get("deletedNodeCount")).filter(|d| expected.overwrite || *d == 0)
    else {
        return Err(rerr(
            "malformed_deleted_count",
            "deletedNodeCount 必须是非负整数，append 时必须为 0",
        ));
    };
    let Some(Value::Bool(replay)) = r.get("idempotentReplay") else {
        return Err(rerr(
            "malformed_idempotent_replay",
            "idempotentReplay 必须是布尔值",
        ));
    };
    let Some(message) = non_empty_str(r.get("message")) else {
        return Err(rerr(
            "missing_terminal_receipt",
            "独立白板成功写响应缺少非空 message 终态说明",
        ));
    };
    Ok(Receipt {
        message,
        created,
        id_map: map,
        deleted,
        page_id,
        request_id: want_rid,
        previous_revision: prev,
        committed_revision: committed,
        idempotent_replay: *replay,
    })
}

/* ---------------- 写后读回比对（dws verifyWhiteboardUpdate） ---------------- */

fn normalize_requested(v: &Value, r: &Receipt, field: &str) -> Value {
    match v {
        Value::Object(m) => {
            let mut out = Obj::new();
            for (k, c) in m {
                out.insert(k.clone(), normalize_requested(c, r, k));
            }
            if field == "blocks" && !m.contains_key("lineHeight") {
                out.insert("lineHeight".into(), json!(1.15));
            }
            if m.get("scope").and_then(Value::as_str) == Some("request") {
                if let Some(real) =
                    non_empty_str(m.get("id")).and_then(|id| r.map_get(&id).map(String::from))
                {
                    out.insert("scope".into(), json!("document"));
                    out.insert("id".into(), json!(real));
                }
            }
            Value::Object(out)
        }
        Value::Array(a) => {
            Value::Array(a.iter().map(|c| normalize_requested(c, r, field)).collect())
        }
        Value::String(s) if field == "parentId" => match r.map_get(s) {
            Some(real) => json!(real),
            None => v.clone(),
        },
        _ => v.clone(),
    }
}

fn is_coord(path: &str) -> bool {
    path.ends_with(".x") || path.ends_with(".y")
}

fn require_value(expected: &Value, actual: &Value, path: &str) -> DtResult<()> {
    match expected {
        Value::Object(w) => {
            let Some(g) = actual.as_object() else {
                return Err(rerr(
                    "readback_field_mismatch",
                    format!("{path} 读回类型不一致"),
                ));
            };
            for (k, v) in w {
                let Some(rb) = g.get(k) else {
                    return Err(rerr("readback_field_missing", format!("{path}.{k} 未读回")));
                };
                if k == "url" && path.ends_with(".resource") {
                    if let (Some(req_url), Some(act), Some(rid)) = (
                        v.as_str(),
                        rb.as_str(),
                        w.get("resourceId")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty()),
                    ) {
                        let sep = if req_url.contains('?') { "&" } else { "?" };
                        let esc: String =
                            url::form_urlencoded::byte_serialize(rid.as_bytes()).collect();
                        if act == format!("{req_url}{sep}resourceId={esc}") {
                            continue;
                        }
                    }
                }
                require_value(v, rb, &format!("{path}.{k}"))?;
            }
            Ok(())
        }
        Value::Array(w) => {
            let Some(g) = actual.as_array().filter(|g| g.len() == w.len()) else {
                return Err(rerr(
                    "readback_field_mismatch",
                    format!("{path} 数组读回不一致"),
                ));
            };
            for (i, (a, b)) in w.iter().zip(g).enumerate() {
                require_value(a, b, &format!("{path}[{i}]"))?;
            }
            Ok(())
        }
        Value::Number(e) => {
            let ok = match (e.as_f64(), actual.as_f64()) {
                (Some(a), Some(b)) => a == b || (is_coord(path) && (a - b).abs() <= 0.5),
                _ => false,
            };
            if ok {
                return Ok(());
            }
            if is_coord(path) {
                return Err(rerr(
                    "readback_field_mismatch",
                    format!("{path} 坐标读回超出 0.5 像素容差（坐标 mismatch 不代表未提交；停止重提并只读对账）"),
                ));
            }
            Err(rerr(
                "readback_field_mismatch",
                format!("{path} 数值读回不一致"),
            ))
        }
        _ => {
            if expected != actual {
                return Err(rerr(
                    "readback_field_mismatch",
                    format!("{path} 读回值不一致"),
                ));
            }
            Ok(())
        }
    }
}

/// dws `verifyWhiteboardUpdate`：按回执真实 ID 逐节点比对请求字段。
pub fn verify_update(expected: &ParsedUpdate, projected: &Obj, r: &Receipt) -> DtResult<()> {
    let Some(src) = projected.get("source").and_then(Value::as_object) else {
        return Err(rerr(
            "missing_readback_source",
            "更新后读回缺少 OpenNodes source",
        ));
    };
    let (_, readback) = validate_pages(src.get("pages"))?;
    if expected.overwrite {
        let owned = readback
            .iter()
            .filter(|n| non_empty_str(n.get("source")).as_deref() != Some("master"))
            .count();
        if owned != expected.nodes.len() {
            return Err(rerr(
                "overwrite_count_mismatch",
                "overwrite 后读回节点数量与请求不一致",
            ));
        }
    }
    for req in &expected.nodes {
        let rid = non_empty_str(req.get("id")).unwrap_or_default();
        let real = r.map_get(&rid).unwrap_or("");
        let Some(actual) = readback
            .iter()
            .find(|n| n.get("id").and_then(Value::as_str) == Some(real))
        else {
            return Err(rerr(
                "readback_identity_mismatch",
                format!("更新后未按回执真实身份读回请求节点 {rid:?}"),
            ));
        };
        if non_empty_str(req.get("type")) != non_empty_str(actual.get("type")) {
            return Err(rerr(
                "readback_type_mismatch",
                format!("节点 {rid:?} 的 type 读回不一致"),
            ));
        }
        let mut critical = Obj::new();
        for (k, v) in req {
            if k != "id" {
                critical.insert(k.clone(), normalize_requested(v, r, k));
            }
        }
        require_value(
            &Value::Object(critical),
            &Value::Object(actual.clone()),
            &format!("node {rid}"),
        )?;
    }
    Ok(())
}
