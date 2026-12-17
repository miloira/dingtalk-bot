//! dws `whiteboard +diff`（`internal/shortcut/whiteboard/diff.go`、`diff_compare.go`、`digest.go`）。
//!
//! 只读：读取同一目标的一个完整页面（内嵌 `read_whiteboard_content`；独立 `get_whiteboard_detail`
//! view=page），在本地计算 proposed OpenNodes 更新的执行影响（新增 / 删除 / 保留）、
//! 显式 identity map 支持的逻辑修改、媒体变化与风险（blocker / warning），不调用任何写工具。
//! 明细受 `detail_limit` 与 2 MiB 序列化上限约束，摘要始终基于完整集合。
use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{json, Value};

use super::core::{self, non_empty_str, non_neg_int, Call, Kind, Obj, ParsedUpdate, SERVER};
use crate::bot::ApiResult;
use crate::dingtalk::{DtError, DtResult};
use crate::products::oa::common::{done, fail, rerr, verr};

pub(crate) const DEFAULT_DETAIL_LIMIT: i64 = 100;
const MAX_DETAIL_LIMIT: i64 = 1000;
const MAX_OUTPUT_BYTES: usize = 2 * 1024 * 1024;

/// `whiteboard +diff`
#[derive(Debug, Clone, Default)]
pub struct WhiteboardDiffOptions {
    /// 承载文档或独立白板的节点 ID / URL（必填）
    pub node: String,
    /// 文档内白板 part ID；给出则选内嵌分支并禁止 page_id
    pub part_id: Option<String>,
    /// 独立白板页面 ID（未给 part_id 时必填）
    pub page_id: Option<String>,
    /// 可由 `+update` 接受的单一 OpenNodes V1 update 对象；`@相对文件` 读取 cwd 内文件
    pub source: String,
    /// 可选 version=1 逻辑 ID → 当前真实节点 ID 映射
    /// （`{"version":1,"target":{"nodeId":..,"partId"|"pageId":..,"revision"?:..},"nodes":{..}}`）；支持 `@相对文件`
    pub identity_map: Option<String>,
    /// 比较策略：`semantic`（默认，x/y 允许 0.5px 偏差）| `exact`
    pub comparison: Option<String>,
    /// 整个响应的变化明细预算，1..1000，默认 100
    pub detail_limit: Option<i64>,
}

/// 已校验的 identity map（dws `identityMapFile`）。
#[derive(Debug, Clone, Default)]
pub(crate) struct IdentityMap {
    node_id: String,
    part_id: String,
    page_id: String,
    revision: Option<i64>,
    /// 逻辑 ID → 真实 ID，按逻辑 ID 排序
    nodes: Vec<(String, String)>,
}

impl IdentityMap {
    fn has_logical(&self, logical: &str) -> bool {
        self.nodes.iter().any(|(l, _)| l == logical)
    }
}

fn idm_err(msg: impl Into<String>) -> DtError {
    verr(msg).with_code("invalid_identity_map")
}

fn opt_str(v: Option<&Value>, field: &str) -> DtResult<String> {
    match v {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) => Ok(s.clone()),
        Some(_) => Err(idm_err(format!(
            "--identity-map 不是合法的 version=1 JSON: {field} 必须是字符串"
        ))),
    }
}

/// dws `parseIdentityMap`（严格字段、version=1、非空 target.nodeId、显式 nodes、双射）。
pub(crate) fn parse_identity_map(raw: &str) -> DtResult<IdentityMap> {
    if raw.trim().is_empty() {
        return Err(idm_err("--identity-map 已显式提供但内容为空"));
    }
    let v: Value = serde_json::from_str(raw).map_err(|e| {
        if e.to_string().contains("trailing characters") {
            idm_err("--identity-map 必须是单一 JSON 对象")
        } else {
            idm_err(format!("--identity-map 不是合法的 version=1 JSON: {e}"))
        }
    })?;
    let top = match v {
        Value::Object(m) => m,
        Value::Null => Obj::new(),
        _ => {
            return Err(idm_err(
                "--identity-map 不是合法的 version=1 JSON: 顶层必须是对象",
            ))
        }
    };
    for k in top.keys() {
        if !["version", "target", "nodes"].contains(&k.as_str()) {
            return Err(idm_err(format!(
                "--identity-map 不是合法的 version=1 JSON: json: unknown field {k:?}"
            )));
        }
    }
    let version = match top.get("version") {
        None | Some(Value::Null) => 0,
        Some(n) => n.as_i64().ok_or_else(|| {
            idm_err("--identity-map 不是合法的 version=1 JSON: version 必须是整数")
        })?,
    };
    let mut out = IdentityMap::default();
    match top.get("target") {
        None | Some(Value::Null) => {}
        Some(Value::Object(t)) => {
            for k in t.keys() {
                if !["nodeId", "partId", "pageId", "revision"].contains(&k.as_str()) {
                    return Err(idm_err(format!(
                        "--identity-map 不是合法的 version=1 JSON: json: unknown field {k:?}"
                    )));
                }
            }
            out.node_id = opt_str(t.get("nodeId"), "target.nodeId")?;
            out.part_id = opt_str(t.get("partId"), "target.partId")?;
            out.page_id = opt_str(t.get("pageId"), "target.pageId")?;
            out.revision = match t.get("revision") {
                None | Some(Value::Null) => None,
                Some(n) => Some(n.as_i64().ok_or_else(|| {
                    idm_err("--identity-map 不是合法的 version=1 JSON: target.revision 必须是整数")
                })?),
            };
        }
        Some(_) => {
            return Err(idm_err(
                "--identity-map 不是合法的 version=1 JSON: target 必须是对象",
            ))
        }
    }
    let nodes = match top.get("nodes") {
        None | Some(Value::Null) => None,
        Some(Value::Object(m)) => Some(m),
        Some(_) => {
            return Err(idm_err(
                "--identity-map 不是合法的 version=1 JSON: nodes 必须是对象",
            ))
        }
    };
    let Some(nodes) = nodes.filter(|_| version == 1 && !out.node_id.trim().is_empty()) else {
        return Err(idm_err(
            "--identity-map 必须包含 version=1、非空 target.nodeId 和显式 nodes 对象",
        ));
    };
    let mut pairs = Vec::with_capacity(nodes.len());
    for (logical, real) in nodes {
        let real = opt_str(Some(real), "nodes 的值")?;
        if logical.trim().is_empty()
            || real.trim().is_empty()
            || logical.trim() != logical
            || real.trim() != real
        {
            return Err(idm_err(
                "--identity-map nodes 的逻辑 ID 和真实 ID 都必须非空",
            ));
        }
        pairs.push((logical.clone(), real));
    }
    pairs.sort();
    let mut seen: HashMap<&str, &str> = HashMap::new();
    for (logical, real) in &pairs {
        if let Some(prev) = seen.insert(real, logical) {
            return Err(verr(format!(
                "--identity-map 真实节点 {real:?} 同时映射到 {prev:?} 和 {logical:?}"
            ))
            .with_code("identity_map_not_bijective"));
        }
    }
    if out.revision.is_some_and(|r| r < 0) {
        return Err(idm_err("--identity-map target.revision 必须是非负整数"));
    }
    out.nodes = pairs;
    Ok(out)
}

/// dws `whiteboardDiffQueryCall`：内嵌走 `read_whiteboard_content`，独立固定 view=page。
pub(crate) fn diff_query_call(
    node: &str,
    part_id: Option<&str>,
    page_id: Option<&str>,
) -> DtResult<Call> {
    match core::resolve_kind(node, part_id)? {
        Kind::Embedded => core::build_query_call(node, part_id, None, page_id),
        Kind::Standalone => core::build_query_call(node, None, Some("page"), page_id),
    }
}

/// 按分支投影查询结果（dws `projectWhiteboardQuery` / `projectStandaloneWhiteboardQuery`）。
pub(crate) fn project_for(call: &Call, data: &Value, node: &str, part: &str) -> DtResult<Obj> {
    match call.kind {
        Kind::Embedded => core::project_embedded_query(data, node, part),
        Kind::Standalone => core::project_standalone_query(data, &call.args, false),
    }
}

pub(crate) fn validate_detail_limit(limit: i64) -> DtResult<()> {
    if !(1..=MAX_DETAIL_LIMIT).contains(&limit) {
        return Err(verr("--detail-limit 必须在 1..1000 范围内").with_code("invalid_detail_limit"));
    }
    Ok(())
}

/* ---------------- 累加器 ---------------- */

struct Cand {
    category: &'static str,
    priority: u8,
    sort_key: String,
    value: Obj,
}

#[derive(Default)]
struct Acc {
    cands: Vec<Cand>,
    summary: HashMap<&'static str, i64>,
    blockers: BTreeMap<String, i64>,
    warnings: BTreeMap<String, i64>,
    unchanged: i64,
    preserved: i64,
}

/// Go `fmt.Sprint`（只用于排序键）。
fn sprint(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "<nil>".into(),
        other => other.to_string(),
    }
}

fn sort_key(v: &Obj) -> String {
    let mut parts = Vec::new();
    for k in [
        "pageId",
        "type",
        "logicalId",
        "afterId",
        "beforeId",
        "id",
        "path",
        "reason",
    ] {
        if let Some(x) = v.get(k) {
            parts.push(sprint(x));
        }
    }
    parts.join("\u{0}")
}

impl Acc {
    fn add(&mut self, category: &'static str, priority: u8, value: Obj) {
        *self.summary.entry(category).or_default() += 1;
        self.cands.push(Cand {
            category,
            priority,
            sort_key: sort_key(&value),
            value,
        });
    }

    fn count(&self, category: &str) -> i64 {
        self.summary.get(category).copied().unwrap_or(0)
    }

    fn risk(&mut self, blocker: bool, reason: &str, hint: &str, node: Option<&Obj>) {
        let mut rec = Obj::new();
        rec.insert("reason".into(), json!(reason));
        rec.insert("hint".into(), json!(hint));
        if let Some(n) = node {
            for f in ["id", "type"] {
                if let Some(v) = n.get(f) {
                    rec.insert(f.into(), v.clone());
                }
            }
        }
        if blocker {
            *self.blockers.entry(reason.into()).or_default() += 1;
            self.add("blockers", 1, rec);
        } else {
            *self.warnings.entry(reason.into()).or_default() += 1;
            self.add("warnings", 7, rec);
        }
    }
}

/* ---------------- 节点工具 ---------------- */

fn id_of(n: &Obj) -> String {
    non_empty_str(n.get("id")).unwrap_or_default()
}

fn node_index(nodes: &[Obj]) -> HashMap<String, &Obj> {
    nodes.iter().map(|n| (id_of(n), n)).collect()
}

fn node_detail(n: &Obj) -> Obj {
    let mut m = Obj::new();
    for k in ["id", "type", "source", "writeSupport"] {
        if let Some(v) = n.get(k) {
            m.insert(k.into(), v.clone());
        }
    }
    m
}

fn is_writable(n: &Obj) -> bool {
    if let Some(s) = non_empty_str(n.get("writeSupport")) {
        return s != "readOnly";
    }
    let t = non_empty_str(n.get("type")).unwrap_or_default();
    [
        "shape",
        "text",
        "connector",
        "stickyNote",
        "frame",
        "group",
        "vector",
        "image",
        "icon",
        "path",
    ]
    .contains(&t.as_str())
}

fn is_master(n: &Obj) -> bool {
    non_empty_str(n.get("source")).as_deref() == Some("master")
}

fn is_media(n: &Obj) -> bool {
    let t = non_empty_str(n.get("type")).unwrap_or_default();
    ["vector", "icon", "image", "pdf", "media"].contains(&t.as_str())
}

fn media_identity(n: &Obj) -> String {
    if non_empty_str(n.get("type")).as_deref() == Some("icon") {
        return non_empty_str(n.get("catalogId")).unwrap_or_default();
    }
    non_empty_str(n.get("resource").and_then(|r| r.get("resourceId"))).unwrap_or_default()
}

fn media_url(n: &Obj) -> String {
    non_empty_str(n.get("resource").and_then(|r| r.get("url"))).unwrap_or_default()
}

fn media_record(n: &Obj) -> Obj {
    let mut r = node_detail(n);
    let id = media_identity(n);
    if !id.is_empty() {
        r.insert("resourceId".into(), json!(id));
    }
    r
}

/* ---------------- 执行 / 逻辑 / 媒体 diff ---------------- */

fn execution_diff(acc: &mut Acc, mode: &str, current: &[Obj], proposed: &[Obj]) {
    for n in proposed {
        acc.add("executionAdded", 6, node_detail(n));
    }
    if mode == "append" {
        acc.preserved = current.len() as i64;
        return;
    }
    for n in current {
        if is_master(n) {
            acc.preserved += 1;
            continue;
        }
        let pri = if is_writable(n) { 4 } else { 2 };
        acc.add("executionDeleted", pri, node_detail(n));
        if n.get("locked") == Some(&Value::Bool(true)) {
            acc.risk(
                true,
                "locked_node_would_be_deleted",
                "overwrite 将删除锁定的 page-owned 节点；请先解除锁定或改用 append",
                Some(n),
            );
        }
        if !is_writable(n) {
            acc.risk(
                true,
                "query_only_node_would_be_deleted",
                "overwrite 将删除 proposed OpenNodes V1 无法重建的 query-only 节点",
                Some(n),
            );
        }
    }
}

fn logical_diff(
    acc: &mut Acc,
    current: &[Obj],
    proposed: &[Obj],
    identity: Option<&IdentityMap>,
    comparison: &str,
) {
    let Some(idm) = identity else {
        for (side, list) in [("current", current), ("proposed", proposed)] {
            for n in list {
                let mut r = node_detail(n);
                r.insert("side".into(), json!(side));
                acc.add("logicalUnmatched", 5, r);
            }
        }
        return;
    };
    let cur = node_index(current);
    let prop = node_index(proposed);
    let mut mapped_real = HashSet::new();
    for (logical, real) in &idm.nodes {
        mapped_real.insert(real.as_str());
        let Some(before) = cur.get(real) else {
            continue;
        };
        let Some(after) = prop.get(logical) else {
            let mut r = node_detail(before);
            r.insert("logicalId".into(), json!(logical));
            r.insert("beforeId".into(), json!(real));
            acc.add("logicalDeleted", 5, r);
            continue;
        };
        if !is_writable(before) {
            let mut r = node_detail(before);
            r.insert("logicalId".into(), json!(logical));
            r.insert("side".into(), json!("current"));
            r.insert("reason".into(), json!("query_only_node_uncomparable"));
            acc.add("logicalUnmatched", 5, r);
            continue;
        }
        let ty = after.get("type").cloned().unwrap_or(Value::Null);
        match compare_mapped(before, after, idm, comparison) {
            Err(unresolved) => {
                let mut r = Obj::new();
                r.insert("logicalId".into(), json!(logical));
                r.insert("beforeId".into(), json!(real));
                r.insert("afterId".into(), json!(logical));
                r.insert("type".into(), ty);
                r.insert("side".into(), json!("pair"));
                r.insert("reason".into(), json!("unresolved_reference"));
                r.insert("references".into(), json!(unresolved));
                acc.add("logicalUnmatched", 5, r);
            }
            Ok(changed) if changed.is_empty() => acc.unchanged += 1,
            Ok(changed) => {
                let mut r = Obj::new();
                r.insert("logicalId".into(), json!(logical));
                r.insert("beforeId".into(), json!(real));
                r.insert("afterId".into(), json!(logical));
                r.insert("type".into(), ty);
                r.insert(
                    "match".into(),
                    json!({ "strategy": "explicit_id_map", "confidence": 1 }),
                );
                r.insert(
                    "changedFields".into(),
                    Value::Array(changed.into_iter().map(Value::Object).collect()),
                );
                acc.add("logicalModified", 5, r);
            }
        }
    }
    for n in proposed {
        let logical = id_of(n);
        if !idm.has_logical(&logical) {
            let mut r = node_detail(n);
            r.insert("logicalId".into(), json!(logical));
            acc.add("logicalAdded", 6, r);
        }
    }
    for n in current {
        if !mapped_real.contains(id_of(n).as_str()) {
            let mut r = node_detail(n);
            r.insert("side".into(), json!("current"));
            acc.add("logicalUnmatched", 5, r);
        }
    }
}

fn media_diff(
    acc: &mut Acc,
    mode: &str,
    current: &[Obj],
    proposed: &[Obj],
    identity: Option<&IdentityMap>,
) {
    let prop = node_index(proposed);
    let mut paired_real = HashSet::new();
    if let Some(idm) = identity {
        for (logical, real) in &idm.nodes {
            if prop.contains_key(logical) {
                paired_real.insert(real.clone());
            }
        }
    }
    if mode == "overwrite" {
        for n in current {
            if is_master(n) {
                continue;
            }
            if !is_writable(n) && is_media(n) {
                let mut r = media_record(n);
                r.insert(
                    "reason".into(),
                    json!("query_only_media_not_reconstructable"),
                );
                acc.add("mediaUnsupported", 3, r);
            }
            if !media_identity(n).is_empty() && !paired_real.contains(&id_of(n)) {
                acc.add("mediaRemoved", 3, media_record(n));
            }
        }
    }
    let Some(idm) = identity else {
        for n in proposed {
            if !media_identity(n).is_empty() {
                acc.add("mediaAdded", 6, media_record(n));
            }
        }
        return;
    };
    let cur = node_index(current);
    for (logical, real) in &idm.nodes {
        let (Some(before), Some(after)) = (cur.get(real), prop.get(logical)) else {
            continue;
        };
        let bi = media_identity(before);
        let ai = media_identity(after);
        let ty = after.get("type").cloned().unwrap_or(Value::Null);
        if bi.is_empty() && !ai.is_empty() {
            let mut r = media_record(after);
            r.insert("logicalId".into(), json!(logical));
            acc.add("mediaAdded", 6, r);
        } else if !bi.is_empty() && ai.is_empty() {
            let mut r = media_record(before);
            r.insert("logicalId".into(), json!(logical));
            acc.add("mediaRemoved", 3, r);
        } else if !bi.is_empty() && bi != ai {
            let mut r = Obj::new();
            r.insert("logicalId".into(), json!(logical));
            r.insert("type".into(), ty);
            r.insert("beforeResourceId".into(), json!(bi));
            r.insert("afterResourceId".into(), json!(ai));
            acc.add("mediaReplaced", 3, r);
        } else if !bi.is_empty() {
            let (bu, au) = (media_url(before), media_url(after));
            if bu != au {
                let mut r = Obj::new();
                r.insert("logicalId".into(), json!(logical));
                r.insert("type".into(), ty);
                r.insert("resourceId".into(), json!(bi));
                r.insert("beforeUrl".into(), json!(bu));
                r.insert("afterUrl".into(), json!(au));
                acc.add("mediaMetadataChanged", 3, r);
            }
        }
    }
    for n in proposed {
        if !idm.has_logical(&id_of(n)) && !media_identity(n).is_empty() {
            acc.add("mediaAdded", 6, media_record(n));
        }
    }
}

/* ---------------- 字段比较（diff_compare.go） ---------------- */

const IGNORED: [&str; 7] = [
    "absoluteBounds",
    "children",
    "resolvedPath",
    "source",
    "writeSupport",
    "unsupportedFeatures",
    "locked",
];

fn normalize(
    v: &Value,
    reverse: &HashMap<&str, &str>,
    current: bool,
    key: &str,
    unresolved: &mut Vec<String>,
) -> Value {
    match v {
        Value::Object(m) => {
            let mut out = Obj::new();
            for (ck, cv) in m {
                if IGNORED.contains(&ck.as_str()) {
                    continue;
                }
                if ck == "scope" && key == "nodeRef" {
                    out.insert(ck.clone(), json!("logical"));
                    continue;
                }
                if current && (ck == "parentId" || (ck == "id" && key == "nodeRef")) {
                    if let Some(real) = non_empty_str(Some(cv)) {
                        match reverse.get(real.as_str()) {
                            Some(l) => {
                                out.insert(ck.clone(), json!(l));
                            }
                            None => unresolved.push(real),
                        }
                        continue;
                    }
                }
                out.insert(ck.clone(), normalize(cv, reverse, current, ck, unresolved));
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(
            a.iter()
                .map(|c| normalize(c, reverse, current, key, unresolved))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn comparable(
    n: &Obj,
    reverse: &HashMap<&str, &str>,
    current: bool,
    unresolved: &mut Vec<String>,
) -> Obj {
    let Value::Object(mut m) =
        normalize(&Value::Object(n.clone()), reverse, current, "", unresolved)
    else {
        return Obj::new();
    };
    let frame = non_empty_str(m.get("type")).as_deref() == Some("frame");
    m.entry("angle").or_insert(json!(0));
    m.entry("hidden").or_insert(json!(false));
    m.entry("layer")
        .or_insert(json!(if frame { "background" } else { "normal" }));
    m.remove("id");
    m
}

/// dws `compareMappedNodes`：`Ok(changedFields)` 或 `Err(unresolvedRealIds)`。
fn compare_mapped(
    before: &Obj,
    after: &Obj,
    idm: &IdentityMap,
    comparison: &str,
) -> Result<Vec<Obj>, Vec<String>> {
    let reverse: HashMap<&str, &str> = idm
        .nodes
        .iter()
        .map(|(l, r)| (r.as_str(), l.as_str()))
        .collect();
    let mut unresolved = Vec::new();
    let left = comparable(before, &reverse, true, &mut unresolved);
    let right = comparable(after, &reverse, false, &mut unresolved);
    unresolved.sort();
    unresolved.dedup();
    if !unresolved.is_empty() {
        return Err(unresolved);
    }
    let mut changes = Vec::new();
    diff_value(
        "",
        &Value::Object(left),
        &Value::Object(right),
        comparison,
        &mut changes,
    );
    changes.sort_by(|a, b| {
        let pa = a.get("path").and_then(Value::as_str).unwrap_or("");
        let pb = b.get("path").and_then(Value::as_str).unwrap_or("");
        pa.cmp(pb)
    });
    Ok(changes)
}

fn esc_pointer(k: &str) -> String {
    k.replace('~', "~0").replace('/', "~1")
}

fn diff_value(path: &str, before: &Value, after: &Value, cmp: &str, out: &mut Vec<Obj>) {
    if values_equal(path, before, after, cmp) {
        return;
    }
    if let (Value::Object(b), Value::Object(a)) = (before, after) {
        let mut keys: Vec<&String> = b.keys().chain(a.keys()).collect();
        keys.sort();
        keys.dedup();
        for k in keys {
            diff_value(
                &format!("{path}/{}", esc_pointer(k)),
                b.get(k).unwrap_or(&Value::Null),
                a.get(k).unwrap_or(&Value::Null),
                cmp,
                out,
            );
        }
        return;
    }
    if let (Value::Array(b), Value::Array(a)) = (before, after) {
        if b.len() == a.len() {
            for (i, (x, y)) in b.iter().zip(a).enumerate() {
                diff_value(&format!("{path}/{i}"), x, y, cmp, out);
            }
            return;
        }
    }
    let p = if path.is_empty() { "/" } else { path };
    let mut m = Obj::new();
    m.insert("path".into(), json!(p));
    m.insert("before".into(), before.clone());
    m.insert("after".into(), after.clone());
    out.push(m);
}

fn is_coord_path(p: &str) -> bool {
    p.ends_with("/x") || p.ends_with("/y")
}

/// 十进制定点表示（mantissa × 10^exp），用于精确比较 JSON 数字（Go 用 big.Rat）。
fn decimal(n: &serde_json::Number) -> Option<(i128, i32)> {
    let s = n.to_string();
    let (mant, exp) = match s.find(['e', 'E']) {
        Some(i) => (&s[..i], s[i + 1..].parse::<i32>().ok()?),
        None => (s.as_str(), 0),
    };
    let neg = mant.starts_with('-');
    let mant = mant.trim_start_matches(['-', '+']);
    let (int, frac) = mant.split_once('.').unwrap_or((mant, ""));
    let digits = format!("{int}{frac}");
    let digits = digits.trim_start_matches('0');
    if digits.len() > 36 {
        return None;
    }
    let m: i128 = if digits.is_empty() {
        0
    } else {
        digits.parse().ok()?
    };
    Some((if neg { -m } else { m }, exp - frac.len() as i32))
}

fn pow10(e: u32) -> Option<i128> {
    10i128.checked_pow(e)
}

/// `|a-b| <= tol`，其中 tol 为 0 或 0.5。
fn num_within(a: &serde_json::Number, b: &serde_json::Number, half: bool) -> bool {
    let exact = (|| {
        let (ma, ea) = decimal(a)?;
        let (mb, eb) = decimal(b)?;
        let e = ea.min(eb).min(-1);
        let sa = ma.checked_mul(pow10((ea - e) as u32)?)?;
        let sb = mb.checked_mul(pow10((eb - e) as u32)?)?;
        let d = sa.checked_sub(sb)?.checked_abs()?;
        if !half {
            return Some(d == 0);
        }
        let tol = 5i128.checked_mul(pow10((-1 - e) as u32)?)?;
        Some(d <= tol)
    })();
    exact.unwrap_or_else(|| match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => {
            let d = (x - y).abs();
            if half {
                d <= 0.5
            } else {
                d == 0.0
            }
        }
        _ => false,
    })
}

fn values_equal(path: &str, before: &Value, after: &Value, cmp: &str) -> bool {
    if before.is_null() || after.is_null() {
        return before.is_null() && after.is_null();
    }
    match (before, after) {
        (Value::Number(a), Value::Number(b)) => {
            num_within(a, b, cmp == "semantic" && is_coord_path(path))
        }
        (Value::Number(_), _) => false,
        (Value::String(a), Value::String(b)) => a == b,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Object(l), Value::Object(r)) => {
            l.len() == r.len()
                && l.iter().all(|(k, v)| {
                    values_equal(
                        &format!("{path}/{}", esc_pointer(k)),
                        v,
                        r.get(k).unwrap_or(&Value::Null),
                        cmp,
                    )
                })
        }
        (Value::Array(l), Value::Array(r)) => {
            l.len() == r.len()
                && l.iter()
                    .zip(r)
                    .enumerate()
                    .all(|(i, (x, y))| values_equal(&format!("{path}/{i}"), x, y, cmp))
        }
        _ => false,
    }
}

/* ---------------- 结果组装 ---------------- */

fn single_page(source: &Obj) -> DtResult<(Obj, Vec<Obj>)> {
    let pages = source
        .get("pages")
        .and_then(Value::as_array)
        .filter(|p| p.len() == 1)
        .ok_or_else(|| {
            rerr(
                "diff_page_count_mismatch",
                "+diff 要求 Query 快照恰好包含一个页面",
            )
        })?;
    let page = pages[0]
        .as_object()
        .ok_or_else(|| rerr("malformed_snapshot_page", "+diff 页面快照格式无效"))?;
    let raw = page
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or_else(|| rerr("malformed_snapshot_page", "+diff 页面快照缺少 nodes"))?;
    let mut nodes = Vec::with_capacity(raw.len());
    for n in raw {
        nodes.push(
            n.as_object()
                .cloned()
                .ok_or_else(|| rerr("malformed_snapshot_node", "+diff 页面节点格式无效"))?,
        );
    }
    Ok((page.clone(), nodes))
}

fn diff_target(projected: &Obj, call: &Call, page: &Obj) -> DtResult<Obj> {
    let mut t = Obj::new();
    let kind = if call.kind == Kind::Embedded {
        "embedded"
    } else {
        "standalone"
    };
    t.insert("kind".into(), json!(kind));
    t.insert(
        "nodeId".into(),
        projected.get("nodeId").cloned().unwrap_or(Value::Null),
    );
    let page_id = non_empty_str(page.get("id")).unwrap_or_default();
    if call.kind == Kind::Embedded {
        t.insert(
            "partId".into(),
            projected.get("partId").cloned().unwrap_or(Value::Null),
        );
        t.insert("pageId".into(), json!(page_id));
        return Ok(t);
    }
    let wanted = call
        .args
        .get("pageId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if page_id.is_empty() || page_id != wanted {
        return Err(rerr(
            "query_page_mismatch",
            "独立白板 source 页面 ID 与请求 page-id 不一致",
        ));
    }
    t.insert("pageId".into(), json!(page_id));
    t.insert(
        "revision".into(),
        projected.get("revision").cloned().unwrap_or(Value::Null),
    );
    Ok(t)
}

fn validate_identity_for_snapshot(
    idm: &IdentityMap,
    target: &Obj,
    current: &[Obj],
) -> DtResult<()> {
    let mismatch = |m: String| verr(m).with_code("identity_map_target_mismatch");
    let embedded = target.get("kind").and_then(Value::as_str) == Some("embedded");
    let mut expected = vec![("nodeId", idm.node_id.as_str())];
    if embedded {
        expected.push(("partId", idm.part_id.as_str()));
        if !idm.page_id.trim().is_empty() || idm.revision.is_some() {
            return Err(mismatch(
                "内嵌白板 --identity-map target 不能包含 pageId 或 revision".into(),
            ));
        }
    } else {
        expected.push(("pageId", idm.page_id.as_str()));
        if !idm.part_id.trim().is_empty() {
            return Err(mismatch(
                "独立白板 --identity-map target 不能包含 partId".into(),
            ));
        }
    }
    for (k, want) in expected {
        let actual = non_empty_str(target.get(k)).unwrap_or_default();
        if want.trim() != actual {
            return Err(mismatch(format!(
                "--identity-map target.{k} 与本次白板目标不一致"
            )));
        }
    }
    let ids: HashSet<String> = current.iter().map(id_of).collect();
    for (logical, real) in &idm.nodes {
        if !ids.contains(real.trim()) {
            return Err(verr(format!(
                "--identity-map 逻辑节点 {logical:?} 指向当前快照中不存在的真实节点"
            ))
            .with_code("stale_identity_mapping"));
        }
    }
    Ok(())
}

const CATEGORY_PATHS: [(&str, &str, &str); 13] = [
    ("executionAdded", "executionDiff", "added"),
    ("executionDeleted", "executionDiff", "deleted"),
    ("logicalAdded", "logicalDiff", "added"),
    ("logicalModified", "logicalDiff", "modified"),
    ("logicalDeleted", "logicalDiff", "deleted"),
    ("logicalUnmatched", "logicalDiff", "unmatched"),
    ("mediaAdded", "media", "added"),
    ("mediaRemoved", "media", "removed"),
    ("mediaReplaced", "media", "replaced"),
    ("mediaMetadataChanged", "media", "metadataChanged"),
    ("mediaUnsupported", "media", "unsupported"),
    ("blockers", "", "blockers"),
    ("warnings", "", "warnings"),
];

fn reason_summary(m: &BTreeMap<String, i64>) -> Value {
    Value::Array(
        m.iter()
            .map(|(k, v)| json!({ "reason": k, "count": v }))
            .collect(),
    )
}

fn cand_order(a: &Cand, b: &Cand) -> std::cmp::Ordering {
    a.priority
        .cmp(&b.priority)
        .then_with(|| a.category.cmp(b.category))
        .then_with(|| a.sort_key.cmp(&b.sort_key))
}

/// dws `selectDiffCandidates`：按优先级排序；预算足够时每个类别至少保留一条。
fn select(all: &[Cand], limit: usize) -> Vec<usize> {
    let mut ordered: Vec<usize> = (0..all.len()).collect();
    ordered.sort_by(|&i, &j| cand_order(&all[i], &all[j]));
    if ordered.len() <= limit {
        return ordered;
    }
    let mut cats: Vec<&'static str> = Vec::new();
    let mut heads: HashMap<&'static str, usize> = HashMap::new();
    for &i in &ordered {
        let c = all[i].category;
        if !heads.contains_key(c) {
            heads.insert(c, i);
            cats.push(c);
        }
    }
    if limit < cats.len() {
        ordered.truncate(limit);
        return ordered;
    }
    cats.sort_by(|a, b| {
        all[heads[a]]
            .priority
            .cmp(&all[heads[b]].priority)
            .then_with(|| a.cmp(b))
    });
    let mut selected = Vec::with_capacity(limit);
    let mut keys: HashSet<String> = HashSet::new();
    for c in &cats {
        let i = heads[c];
        selected.push(i);
        keys.insert(format!("{}\u{0}{}", all[i].category, all[i].sort_key));
    }
    for &i in &ordered {
        if selected.len() >= limit {
            break;
        }
        let k = format!("{}\u{0}{}", all[i].category, all[i].sort_key);
        if keys.remove(&k) {
            continue;
        }
        selected.push(i);
    }
    selected.sort_by(|&i, &j| cand_order(&all[i], &all[j]));
    selected
}

fn apply(result: &mut Obj, selected: &[usize], all: &[Cand]) {
    let mut lists: HashMap<&str, Vec<Value>> = HashMap::new();
    for &i in selected {
        lists
            .entry(all[i].category)
            .or_default()
            .push(Value::Object(all[i].value.clone()));
    }
    for (cat, parent, key) in CATEGORY_PATHS {
        let list = Value::Array(lists.remove(cat).unwrap_or_default());
        if parent.is_empty() {
            result.insert(key.into(), list);
        } else if let Some(Value::Object(p)) = result.get_mut(parent) {
            p.insert(key.into(), list);
        }
    }
    let mut totals: BTreeMap<&str, (i64, i64)> = BTreeMap::new();
    for c in all {
        totals.entry(c.category).or_default().0 += 1;
    }
    for &i in selected {
        totals.entry(all[i].category).or_default().1 += 1;
    }
    let counts: Obj = totals
        .into_iter()
        .map(|(k, (t, r))| (k.to_string(), json!({ "total": t, "returned": r })))
        .collect();
    result.insert("detailCounts".into(), Value::Object(counts));
    result.insert("detailReturned".into(), json!(selected.len()));
    result.insert("detailsTruncated".into(), json!(selected.len() < all.len()));
}

/// dws `whiteboardSnapshotDigest`：完整 Query source 的 Go 规范 JSON sha256。
pub(crate) fn snapshot_digest(source: &Obj) -> String {
    core::sha256_digest(core::go_json(&Value::Object(source.clone())).as_bytes())
}

/// 读取结果中的单页快照、稳定目标与快照摘要（`+insert-image` 预检也用）。
pub(crate) fn snapshot_target(projected: &Obj, call: &Call) -> DtResult<(Obj, Vec<Obj>, String)> {
    let Some(source) = projected.get("source").and_then(Value::as_object) else {
        return Err(rerr(
            "incomplete_snapshot",
            "白板 Query 未返回可比较的完整 source",
        ));
    };
    let (page, nodes) = single_page(source)?;
    let target = diff_target(projected, call, &page)?;
    Ok((target, nodes, snapshot_digest(source)))
}

/// dws `buildWhiteboardDiff`。
pub(crate) fn build_diff(
    projected: &Obj,
    call: &Call,
    proposed: &ParsedUpdate,
    identity: Option<&IdentityMap>,
    comparison: &str,
    limit: i64,
) -> DtResult<Obj> {
    let (target, current, snap) = snapshot_target(projected, call)?;
    let comparison = if comparison.is_empty() {
        "semantic"
    } else {
        comparison
    };
    if comparison != "semantic" && comparison != "exact" {
        return Err(verr("--comparison 只能是 semantic 或 exact"));
    }
    if let Some(idm) = identity {
        validate_identity_for_snapshot(idm, &target, &current)?;
    }
    let mode = if proposed.overwrite {
        "overwrite"
    } else {
        "append"
    };
    let mut acc = Acc::default();
    execution_diff(&mut acc, mode, &current, &proposed.nodes);
    logical_diff(&mut acc, &current, &proposed.nodes, identity, comparison);
    media_diff(&mut acc, mode, &current, &proposed.nodes, identity);
    if call.kind == Kind::Embedded {
        acc.risk(
            false,
            "embedded_preview_not_atomic",
            "内嵌白板当前没有公开 revision 条件写；预览和更新之间的远端状态可能发生变化",
            None,
        );
    }
    if let Some(want) = identity.and_then(|i| i.revision) {
        if non_neg_int(target.get("revision")).is_some_and(|r| r != want) {
            acc.risk(
                false,
                "stale_mapping_revision",
                "identity map revision 与当前白板不同；已重新验证全部真实节点身份",
                None,
            );
        }
    }
    let c = |k| acc.count(k);
    let summary = json!({
        "executionAdded": c("executionAdded"), "executionDeleted": c("executionDeleted"),
        "executionPreserved": acc.preserved,
        "logicalAdded": c("logicalAdded"), "logicalModified": c("logicalModified"),
        "logicalDeleted": c("logicalDeleted"), "logicalUnchanged": acc.unchanged,
        "logicalUnmatched": c("logicalUnmatched"),
        "mediaAdded": c("mediaAdded"), "mediaRemoved": c("mediaRemoved"),
        "mediaReplaced": c("mediaReplaced"), "mediaMetadataChanged": c("mediaMetadataChanged"),
        "mediaUnsupported": c("mediaUnsupported"),
        "blockerCount": acc.blockers.values().sum::<i64>(),
        "warningCount": acc.warnings.values().sum::<i64>(),
    });
    let strategy = if identity.is_some() {
        "explicit_id_map"
    } else {
        "unmatched"
    };
    let Value::Object(mut result) = json!({
        "comparison": "current_vs_proposed", "mode": mode, "complete": true,
        "identityStrategy": strategy,
        "target": target,
        "comparisonPolicy": { "mode": comparison, "coordinateTolerancePx": 0.5 },
        "summary": summary,
        "executionDiff": { "added": [], "deleted": [], "preservedCount": acc.preserved },
        "logicalDiff": { "added": [], "modified": [], "deleted": [], "unchangedCount": acc.unchanged, "unmatched": [] },
        "media": { "added": [], "removed": [], "replaced": [], "metadataChanged": [], "unsupported": [] },
        "preflight": { "level": "local_only", "serverPreflightRequired": true },
        "blockers": [], "warnings": [],
        "blockerSummary": reason_summary(&acc.blockers),
        "warningSummary": reason_summary(&acc.warnings),
        "detailTotal": acc.cands.len(), "detailReturned": 0, "detailLimit": limit,
        "detailsTruncated": false, "summaryComplete": true, "truncationReasons": [],
        "detailCounts": {},
        "sourceDigest": core::source_digest(proposed),
        "snapshotDigest": snap,
    }) else {
        unreachable!()
    };
    let mut selected = select(&acc.cands, limit.max(0) as usize);
    apply(&mut result, &selected, &acc.cands);
    let mut reasons: Vec<&str> = Vec::new();
    if selected.len() < acc.cands.len() {
        reasons.push("detail_limit");
    }
    result.insert("truncationReasons".into(), json!(reasons));
    loop {
        let size = serde_json::to_vec(&result).map(|v| v.len()).unwrap_or(0);
        if size <= MAX_OUTPUT_BYTES {
            break;
        }
        if selected.is_empty() {
            return Err(DtError::api("白板 diff 的不可裁剪摘要超过 2 MiB")
                .with_code("diff_output_limit_exceeded"));
        }
        selected.pop();
        apply(&mut result, &selected, &acc.cands);
        if !reasons.contains(&"payload_bytes") {
            reasons.push("payload_bytes");
        }
        result.insert("truncationReasons".into(), json!(reasons));
    }
    Ok(result)
}

impl crate::products::WhiteboardApi<'_> {
    /// 读取当前白板并预览 proposed OpenNodes 更新的节点、媒体与风险变化（dws `whiteboard +diff`）。
    ///
    /// 只读，不受 dry_run 影响。返回 `{comparison, mode, complete, identityStrategy, target, comparisonPolicy,
    /// summary, executionDiff, logicalDiff, media, preflight, blockers, warnings, blockerSummary, warningSummary,
    /// detailTotal, detailReturned, detailLimit, detailsTruncated, summaryComplete, truncationReasons,
    /// detailCounts, sourceDigest, snapshotDigest}`；`sourceDigest` 可传给
    /// [`Self::update_nodes`] 的 `expected_source_digest`。
    /// 结果只有 `resultDownloadUrl`（快照过大）时失败关闭（`snapshot_download_required`）。
    pub async fn preview_diff(&self, o: WhiteboardDiffOptions) -> ApiResult {
        let prep = (|| {
            let text = self.wb_source_text(&o.source)?;
            let parsed = core::parse_source(&text)?;
            let call = diff_query_call(&o.node, o.part_id.as_deref(), o.page_id.as_deref())?;
            let identity = match &o.identity_map {
                Some(raw) => Some(parse_identity_map(&self.wb_source_text(raw)?)?),
                None => None,
            };
            let limit = o.detail_limit.unwrap_or(DEFAULT_DETAIL_LIMIT);
            validate_detail_limit(limit)?;
            let comparison = o
                .comparison
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("semantic")
                .to_string();
            if comparison != "semantic" && comparison != "exact" {
                return Err(verr("--comparison 只能是 semantic 或 exact"));
            }
            Ok::<_, DtError>((parsed, call, identity, limit, comparison))
        })();
        let (parsed, call, identity, limit, comparison) = match prep {
            Ok(x) => x,
            Err(e) => return fail(SERVER, core::STANDALONE_QUERY_TOOL, e),
        };
        let r = async {
            let data = self
                .caller()
                .call(SERVER, call.tool, Value::Object(call.args.clone()))
                .await?;
            let projected = project_for(
                &call,
                &data,
                &o.node,
                o.part_id.as_deref().unwrap_or(""),
            )?;
            if projected.contains_key("resultDownloadUrl") {
                return Err(rerr(
                    "snapshot_download_required",
                    "当前白板结果过大，+diff 首版不能取得完整快照；请缩小白板页面后重试（不会下载 resultDownloadUrl，也不会返回不完整 diff）",
                ));
            }
            build_diff(
                &projected,
                &call,
                &parsed,
                identity.as_ref(),
                &comparison,
                limit,
            )
        }
        .await;
        match r {
            Ok(d) => done(SERVER, call.tool, Value::Object(d)),
            Err(e) => fail(SERVER, call.tool, e),
        }
    }
}
