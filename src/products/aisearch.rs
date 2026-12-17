//! dws `aisearch` 产品（AI 搜问：企业找人、企业知识内容搜索、行为记录搜索）的原生移植。
//!
//! 移植自 dws `internal/helpers/aisearch.go` + `aisearch_evidence.go`（`aisearch person|enterprise|behavior`：
//! 保留 MCP 原始载荷并附加 `searchEvidence` / `_searchEvidence` 证据元数据，必要时在同一命令内补读原始对象）
//! 和 `internal/shortcut/aisearch/aisearch.go`（`aisearch +search-person|+search-enterprise|+search-behavior`，
//! 严格校验与投影）。每个方法注释第一行标了对应的 dws 命令。
//!
//! 全部是只读操作（[`crate::DingTalkBot::read`] 语义，不受 dry_run 影响）。时间按东八区计算。
use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, Datelike, Duration, FixedOffset, Months, NaiveDateTime, TimeZone};
use serde_json::{json, Map, Value};

use crate::bot::ApiResult;
use crate::dingtalk::{DtError, DtResult};
use crate::guards::StrList;

type Obj = Map<String, Value>;
type Dt = DateTime<FixedOffset>;

const P: &str = "aisearch";

/// 内容 / 行为搜索参数（`aisearch enterprise` / `aisearch +search-enterprise`）。
#[derive(Debug, Clone, Default)]
pub struct EnterpriseSearchOptions {
    /// 内容关键词列表；汇总类场景可留空
    pub queries: Vec<String>,
    /// 内容类型：all/document/im/calendar/todo/minute/report/image/link/notable/baike/mail。
    /// 省略时 `aisearch enterprise` 为 `all`，`+search-enterprise` 为 `im`
    pub types: Vec<String>,
    /// 时间范围，仅当用户显式给出时间词时填写，如 今天 / 本周 / 最近3天
    pub time_range: Option<String>,
}

/// 行为记录搜索参数（`aisearch behavior` / `aisearch +search-behavior`）。
#[derive(Debug, Clone, Default)]
pub struct BehaviorSearchOptions {
    /// 内容关键词列表；汇总类场景可留空
    pub queries: Vec<String>,
    /// 内容类型，省略为 `all`
    pub types: Vec<String>,
    /// 会话 / 群范围，仅 IM 类型且明确指定群名时填写
    pub chat_scope: Option<String>,
    /// 行为类型：all（默认）/ send / create / share / edit / receive
    pub behavior_type: Option<String>,
    /// 时间范围，如 今天 / 本周
    pub time_range: Option<String>,
    /// 交互方向，如 `我->汐峰`、`汐峰->我`、`我<->汐峰`
    pub direction: Option<String>,
}

const PERSON_DIMENSIONS: &[&str] = &[
    "all",
    "name",
    "department",
    "position",
    "duty",
    "supervisor",
    "subordinate",
    "phone",
    "jobNumber",
];
const SEARCH_TYPES: &[&str] = &[
    "all", "document", "im", "calendar", "todo", "minute", "report", "image", "link", "notable",
    "baike", "mail",
];
const BEHAVIORS: &[&str] = &["all", "send", "create", "share", "edit", "receive"];
const ZERO_GAP: &str = "Live exact-leaf probes with a random zero-match marker still returned non-empty business objects, so the Shortcut cannot prove query relevance or a legitimate zero result.";

/* ------------------------------------------------------------------ */
/* 通用小工具                                                          */
/* ------------------------------------------------------------------ */

fn tz() -> FixedOffset {
    FixedOffset::east_opt(8 * 3600).unwrap()
}

fn now_cn() -> Dt {
    chrono::Utc::now().with_timezone(&tz())
}

fn bad(op: &str, reason: &str, msg: &str) -> ApiResult {
    ApiResult {
        ok: false,
        error: Some(msg.to_string()),
        error_code: Some(reason.to_string()),
        tool: Some(op.to_string()),
        ..Default::default()
    }
}

/// dws `parseCSVValues`（逐项按逗号拆分、去空白与引号、去掉空项）。
fn csv(v: Vec<String>) -> Vec<String> {
    v.iter()
        .flat_map(|s| s.split(',').map(str::to_string).collect::<Vec<_>>())
        .map(|s| s.trim().trim_matches(|c| c == '"' || c == '\'').to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// cobra StringSlice 语义：按逗号拆分，不去空白。
fn slice(v: Vec<String>) -> Vec<String> {
    v.iter()
        .flat_map(|s| s.split(',').map(str::to_string).collect::<Vec<_>>())
        .collect()
}

/// dws `aisearchStringValue`：字符串原样，数字转十进制，其余为空。
fn sv(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                let f = n.as_f64().unwrap_or(0.0);
                if f.fract() == 0.0 && f.abs() < 1e15 {
                    format!("{}", f as i64)
                } else {
                    format!("{f}")
                }
            }
        }
        _ => String::new(),
    }
}

fn nested<'a>(root: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    let mut cur = root;
    for k in keys {
        cur = cur.as_object()?.get(*k)?;
    }
    Some(cur)
}

/// dws `firstAisearchValue`：按点分路径依次取第一个非空字符串值。
fn first_val(root: &Value, paths: &[&str]) -> String {
    for p in paths {
        let keys: Vec<&str> = p.split('.').collect();
        let s = sv(nested(root, &keys));
        if !s.is_empty() {
            return s;
        }
    }
    String::new()
}

/// dws `stringSlice`：数组取非空字符串；null / 缺失为 None（JSON 输出 null）。
fn string_slice(v: Option<&Value>) -> Option<Vec<String>> {
    match v? {
        Value::Array(a) => Some(
            a.iter()
                .map(|x| sv(Some(x)))
                .filter(|s| !s.is_empty())
                .collect(),
        ),
        Value::String(s) if !s.trim().is_empty() => Some(vec![s.clone()]),
        _ => None,
    }
}

fn contains_ci(values: &[String], want: &str) -> bool {
    values.iter().any(|v| v.trim().eq_ignore_ascii_case(want))
}

fn unique(values: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for v in values {
        let v = v.trim().to_string();
        if !v.is_empty() && seen.insert(v.clone()) {
            out.push(v);
        }
    }
    out
}

fn day_start(t: Dt) -> Dt {
    tz().from_local_datetime(&t.date_naive().and_hms_opt(0, 0, 0).unwrap())
        .single()
        .unwrap()
}

fn rfc3339(t: Dt) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn parse_cn(s: &str) -> Option<Dt> {
    let n = NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").ok()?;
    tz().from_local_datetime(&n).single()
}

fn cn_number(raw: &str) -> Option<i64> {
    if let Ok(n) = raw.parse::<i64>() {
        return Some(n);
    }
    let n = match raw {
        "一" => 1,
        "二" => 2,
        "三" => 3,
        "四" => 4,
        "五" => 5,
        "六" => 6,
        "七" => 7,
        "八" => 8,
        "九" => 9,
        "十" => 10,
        _ => return None,
    };
    Some(n)
}

/// dws `aisearchNaturalRange`：把少量可机器校验的时间词换成 [start, end]。
fn natural_range(raw: &str, now: Dt) -> Option<(Dt, Dt)> {
    let raw = raw.trim();
    let ns = Duration::nanoseconds(1);
    match raw {
        "今天" | "今日" => return Some((day_start(now), now)),
        "昨天" | "昨日" => {
            let s = day_start(now) - Duration::days(1);
            return Some((s, s + Duration::hours(24) - ns));
        }
        "本周" => {
            let wd = now.weekday().num_days_from_monday() as i64;
            return Some((day_start(now) - Duration::days(wd), now));
        }
        "本月" | "这个月" | "当月" => {
            let s = tz()
                .with_ymd_and_hms(now.year(), now.month(), 1, 0, 0, 0)
                .single()?;
            return Some((s, now));
        }
        "最近一周" | "近一周" | "最近七天" | "近七天" => {
            return Some((day_start(now) - Duration::days(6), now))
        }
        "未来七天" | "未来7天" => {
            return Some((
                now,
                day_start(now) + Duration::days(7) + Duration::hours(24) - ns,
            ))
        }
        _ => {}
    }
    let re = crate::util::static_regex!(r"^(?:最近|近)([一二三四五六七八九十0-9]+)天$");
    let c = re.captures(raw)?;
    let days = cn_number(&c[1]).filter(|d| *d > 0)?;
    Some((day_start(now) - Duration::days(days - 1), now))
}

fn split_terms(query: &str) -> Vec<String> {
    let parts: Vec<String> = query
        .trim()
        .split([' ', '\t', ',', '，', '/', '、'])
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if parts.len() > 1 {
        return parts;
    }
    for suffix in [
        "风险",
        "负责人",
        "策略",
        "资料",
        "文件",
        "项目",
        "培训",
        "报价",
        "续约",
    ] {
        if query.ends_with(suffix) && query.chars().count() > suffix.chars().count() {
            let prefix = query.strip_suffix(suffix).unwrap();
            let mut terms = vec![prefix.to_string(), suffix.to_string()];
            let pr: Vec<char> = prefix.chars().collect();
            if pr.len() >= 2 {
                terms.push(format!(
                    "{}{suffix}",
                    pr[pr.len() - 2..].iter().collect::<String>()
                ));
            }
            return unique(terms);
        }
    }
    parts
}

/// Go `url.QueryUnescape`：`+` → 空格，`%XX` 解码；非法转义返回 None。
fn query_unescape(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' => {
                let h = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
                out.push(u8::from_str_radix(h, 16).ok()?);
                i += 2;
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8(out).ok()
}

fn task_id_from_url(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let decoded = query_unescape(raw).unwrap_or_else(|| raw.to_string());
    if let Ok(u) = url::Url::parse(&decoded) {
        if let Some((_, v)) = u.query_pairs().find(|(k, _)| k == "taskId") {
            if !v.is_empty() {
                return v.into_owned();
            }
        }
    }
    let re = crate::util::static_regex!(r"[?&]taskId=([^&#]+)");
    re.captures(&decoded)
        .map(|c| c[1].to_string())
        .unwrap_or_default()
}

fn source_type(item: &Value) -> String {
    for v in [item.get("sourceType"), nested(item, &["meta", "dataType"])] {
        let s = sv(v).trim().to_lowercase();
        if !s.is_empty() {
            return if s == "doc" { "document".into() } else { s };
        }
    }
    "unknown".into()
}

fn field_or_meta(item: &Value, key: &str) -> String {
    let v = sv(item.get(key));
    if v.is_empty() {
        sv(nested(item, &["meta", key]))
    } else {
        v
    }
}

fn stable_refs(item: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (key, domain) in [
        ("nodeId", "document.nodeId"),
        ("taskUuid", "minutes.taskUuid"),
        ("taskId", "todo.taskId"),
        ("openConversationId", "chat.openConversationId"),
        ("fileId", "drive.fileId"),
    ] {
        let mut v = field_or_meta(item, key);
        if v.is_empty() && key == "taskId" {
            v = task_id_from_url(&sv(item.get("url")));
        }
        if v.is_empty() || !seen.insert(format!("{domain}\0{v}")) {
            continue;
        }
        out.push(json!({ "domain": domain, "value": v }));
    }
    out
}

fn identity_refs(item: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    for (key, domain) in [
        ("actor", "aisearch.actor"),
        ("author", "aisearch.author"),
        ("creator", "aisearch.creator"),
        ("creatorId", "aisearch.creatorId"),
        ("userId", "contact.userId"),
    ] {
        let v = field_or_meta(item, key);
        if !v.is_empty() {
            out.push(json!({ "domain": domain, "value": v }));
        }
    }
    out
}

fn normalize_title(v: &str) -> String {
    v.trim_matches(|c| matches!(c, '《' | '》' | '"' | '\''))
        .trim()
        .to_lowercase()
}

fn exact_title(title: &str, queries: &[String]) -> bool {
    let t = normalize_title(title);
    !t.is_empty() && queries.iter().any(|q| normalize_title(q) == t)
}

/* ------------------------------------------------------------------ */
/* 证据元数据（aisearch_evidence.go）                                   */
/* ------------------------------------------------------------------ */

fn time_range_status(raw_date: &str, raw_range: &str, now: Dt) -> (Value, &'static str) {
    if raw_range.trim().is_empty() {
        return (Value::Null, "not_requested");
    }
    let Some(v) = parse_cn(raw_date) else {
        return (Value::Null, "unparseable_result_time");
    };
    let Some((s, e)) = natural_range(raw_range, now) else {
        return (Value::Null, "range_not_machine_verifiable");
    };
    (json!(v >= s && v <= e), "verified_against_returned_at")
}

fn candidate_evidence(item: &Value, args: &Value, now: Dt) -> Value {
    let title = sv(item.get("title"));
    let snippet = sv(item.get("snippet"));
    let queries = string_slice(args.get("queries")).unwrap_or_default();
    let mut matched = "not_requested";
    let mut terms: Vec<String> = Vec::new();
    if !queries.is_empty() {
        matched = "no_text_evidence";
        let hay = format!("{title}\n{snippet}").to_lowercase();
        for q in &queries {
            let n = q.trim().to_lowercase();
            if !n.is_empty() && hay.contains(&n) {
                matched = "text_evidence_present";
                terms.push(q.clone());
                break;
            }
            for t in split_terms(q) {
                if hay.contains(&t.to_lowercase()) {
                    terms.push(t);
                }
            }
        }
        terms = unique(terms);
        if matched == "no_text_evidence" && !terms.is_empty() {
            matched = "partial_text_evidence";
        }
    }
    let status = first_val(item, &["resolvedDetail.status"]);
    let read = status == "resolved" || status == "resolved_from_search_payload";
    let st = source_type(item);
    let mut ev = Map::new();
    ev.insert("sourceType".into(), json!(st));
    ev.insert(
        "contentKind".into(),
        json!(if read {
            "resolved_original_object"
        } else {
            "search_snippet"
        }),
    );
    ev.insert("originalContentRead".into(), json!(read));
    ev.insert("queryMatch".into(), json!(matched));
    ev.insert("matchedTerms".into(), json!(terms));
    ev.insert("queryMatchNote".into(), json!("partial_text_evidence and no_text_evidence are unverified semantic candidates, not confirmed full-topic matches"));
    ev.insert("stableRefs".into(), json!(stable_refs(item)));
    ev.insert("identityRefs".into(), json!(identity_refs(item)));
    let raw_date = sv(item.get("date"));
    if !raw_date.is_empty() {
        let (within, status) = time_range_status(&raw_date, &sv(args.get("timeRange")), now);
        ev.insert("timeEvidence".into(), json!({ "returnedAt": raw_date, "withinRequestedRange": within, "status": status,
            "note": "returnedAt is the search result date; its business meaning still depends on the source object" }));
    }
    if st == "im" {
        ev.insert("messageEvidence".into(), json!({ "perMessageVerified": false, "deliveryRelationVerified": false,
            "note": "a conversation snippet may contain multiple senders; conversation visibility does not prove every message was sent by or directly to the requested person" }));
    }
    Value::Object(ev)
}

fn build_evidence(items: &[Value], args: &Value) -> Obj {
    let mut requested = string_slice(args.get("searchTypes"));
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for it in items.iter().filter(|i| i.is_object()) {
        *counts.entry(source_type(it)).or_default() += 1;
    }
    if requested
        .as_ref()
        .is_some_and(|r| r.len() == 1 && r[0] == "all")
    {
        requested = Some(counts.keys().cloned().collect());
    }
    let sources: Vec<Value> = requested
        .iter()
        .flatten()
        .map(|s| {
            let c = counts.get(s).copied().unwrap_or(0);
            json!({ "sourceType": s, "requested": true,
                "status": if c > 0 { "items_returned" } else { "no_returned_items" }, "itemCount": c })
        })
        .collect();
    let mut cons = Map::new();
    cons.insert("queries".into(), json!(string_slice(args.get("queries"))));
    cons.insert("searchTypes".into(), json!(requested));
    for k in ["timeRange", "behaviorType", "direction", "chatScope"] {
        if let Some(v) = args.get(k) {
            cons.insert(k.into(), v.clone());
        }
    }
    let mut m = Map::new();
    m.insert("requestConstraints".into(), Value::Object(cons));
    m.insert("returnedItemCount".into(), json!(items.len()));
    m.insert("sources".into(), Value::Array(sources));
    m.insert(
        "coverage".into(),
        json!({ "complete": false, "status": "unknown",
        "reason": "backend response has no verified pagination or completeness evidence" }),
    );
    m.insert("interpretation".into(), json!("no_returned_items means this request returned no candidates; it does not prove the source has no matching object"));
    m
}

fn compact_snippet(item: &mut Obj, limit: usize) {
    let Some(Value::String(s)) = item.get("snippet") else {
        return;
    };
    let chars: Vec<char> = s.chars().collect();
    if limit < 1 || chars.len() <= limit {
        return;
    }
    let cut: String = chars[..limit].iter().collect::<String>() + "…";
    item.insert("snippet".into(), json!(cut));
    if let Some(Value::Object(ev)) = item.get_mut("_searchEvidence") {
        ev.insert("snippetTruncated".into(), json!(true));
        ev.insert("originalSnippetCharacters".into(), json!(chars.len()));
    }
}

fn has_resolved_detail(item: &Value) -> bool {
    item.get("resolvedDetail").is_some_and(|v| !v.is_null())
}

/// dws `compactAisearchItems`：保留有文本证据的候选；某来源完全无证据时最多保留 3 个示例；丢弃超出时间范围的。
fn compact_items(items: Vec<Value>) -> (Vec<Value>, usize, usize) {
    let mut evidenced = HashSet::new();
    for it in items.iter().filter(|i| i.is_object()) {
        let m = first_val(it, &["_searchEvidence.queryMatch"]);
        if m == "text_evidence_present" || m == "partial_text_evidence" || has_resolved_detail(it) {
            evidenced.insert(source_type(it));
        }
    }
    let mut kept: BTreeMap<String, usize> = BTreeMap::new();
    let (mut out, mut unverified, mut out_of_range) = (Vec::new(), 0, 0);
    for it in items {
        if !it.is_object() {
            out.push(it);
            continue;
        }
        if nested(
            &it,
            &["_searchEvidence", "timeEvidence", "withinRequestedRange"],
        ) == Some(&Value::Bool(false))
        {
            out_of_range += 1;
            continue;
        }
        if first_val(&it, &["_searchEvidence.queryMatch"]) != "no_text_evidence"
            || has_resolved_detail(&it)
        {
            out.push(it);
            continue;
        }
        let src = source_type(&it);
        let limit = if evidenced.contains(&src) { 0 } else { 3 };
        let k = kept.entry(src).or_default();
        if *k < limit {
            *k += 1;
            out.push(it);
        } else {
            unverified += 1;
        }
    }
    (out, unverified, out_of_range)
}

/// dws `enrichAisearchResponse`。
fn enrich(data: Value, args: &Value, now: Dt) -> Value {
    let Value::Object(mut root) = data else {
        return json!({ "result": data, "searchEvidence": build_evidence(&[], args) });
    };
    let mut items = match root.get("result") {
        Some(Value::Array(a)) => a.clone(),
        _ => Vec::new(),
    };
    for it in items.iter_mut() {
        let ev = candidate_evidence(it, args, now);
        if let Value::Object(m) = it {
            m.insert("_searchEvidence".into(), ev);
            compact_snippet(m, 1600);
        }
    }
    let mut evidence = build_evidence(&items, args);
    let resolved = root
        .get("resolvedMessageEvidence")
        .and_then(|v| v.get("status"))
        .map(|v| sv(Some(v)) == "resolved")
        .unwrap_or(false);
    if resolved {
        root.insert("result".into(), json!([]));
        evidence.insert("delivery".into(), json!({ "action": "answer_from_resolved_messages", "returnedToAgentCount": 0,
            "omittedSearchCandidateCount": items.len(), "doNotRetryOrExpand": true,
            "note": "resolvedMessageEvidence contains the verified per-message evidence; verbose semantic conversation candidates were omitted" }));
        root.insert("searchEvidence".into(), Value::Object(evidence));
        return Value::Object(root);
    }
    let (compact, unverified, out_of_range) = compact_items(items);
    let n = compact.len();
    root.insert("result".into(), Value::Array(compact));
    evidence.insert("delivery".into(), json!({ "action": "answer_from_this_response", "returnedToAgentCount": n,
        "omittedUnverifiedCandidateCount": unverified, "omittedOutOfRangeCount": out_of_range, "doNotRetryOrExpand": true,
        "note": "list retained candidates only; omitted candidates had no textual evidence or were outside the requested time range" }));
    root.insert("searchEvidence".into(), Value::Object(evidence));
    Value::Object(root)
}

fn person_aliases(item: &Value) -> Vec<String> {
    unique([
        sv(nested(item, &["meta", "name"])),
        sv(nested(item, &["meta", "nick"])),
        sv(item.get("title")),
        sv(item.get("author")),
    ])
}

/// dws `enrichAisearchPersonResponse`。
fn enrich_person(data: Value, args: &Value) -> Value {
    let Value::Object(mut root) = data else {
        return json!({ "result": data });
    };
    let query = sv(args.get("keyword")).trim().to_lowercase();
    let mut count = 0;
    let mut n = 0;
    if let Some(Value::Array(items)) = root.get_mut("result") {
        n = items.len();
        for it in items.iter_mut() {
            let aliases = person_aliases(it);
            let exact =
                !query.is_empty() && aliases.iter().any(|a| a.to_lowercase().contains(&query));
            if exact {
                count += 1;
            }
            let refs = identity_refs(it);
            if let Value::Object(m) = it {
                m.insert("_searchEvidence".into(), json!({ "candidateKind": "person_search_candidate", "aliases": aliases,
                    "identityRefs": refs, "exactAliasContainsQuery": exact,
                    "note": "aliases are returned identity labels; a candidate is not proof of unique responsibility" }));
            }
        }
    }
    root.insert("searchEvidence".into(), json!({
        "requestConstraints": { "query": args.get("keyword").cloned().unwrap_or(Value::Null),
            "dimension": args.get("dimension").cloned().unwrap_or(Value::Null) },
        "returnedCandidateCount": n, "exactAliasContainsCount": count,
        "interpretation": "an empty result means this exact person search returned no candidate; a non-empty result is a candidate set, not proof of uniqueness" }));
    Value::Object(root)
}

fn unique_person_aliases(data: &Value) -> Option<Vec<String>> {
    let items = data.get("result")?.as_array()?;
    if items.len() != 1 {
        return None;
    }
    let item = &items[0];
    let a = unique([
        first_val(item, &["meta.name"]),
        first_val(item, &["meta.nick"]),
        first_val(item, &["title"]),
        first_val(item, &["author"]),
    ]);
    (!a.is_empty()).then_some(a)
}

fn direction_sender(direction: &str) -> String {
    for arrow in ["->", "→"] {
        let parts: Vec<&str> = direction.split(arrow).collect();
        if parts.len() == 2 && parts[1].trim() == "我" && parts[0].trim() != "我" {
            return parts[0].trim().to_string();
        }
    }
    String::new()
}

fn generic_sender(s: &str) -> bool {
    matches!(s.trim(), "某人" | "别人" | "其他人" | "谁")
}

fn word_file_query(queries: &[String]) -> bool {
    let j = queries.join(" ").to_lowercase();
    j.contains("word") || j.contains("docx") || j.contains("文档文件")
}

fn message_keyword(q: &str) -> String {
    let mut q = q.trim().to_string();
    for s in ["相关文件", "文件", "相关消息", "消息"] {
        q = q.strip_suffix(s).unwrap_or(&q).trim().to_string();
    }
    q
}

fn alias_match(sender: &str, aliases: &[String]) -> bool {
    if aliases.is_empty() {
        return !sender.trim().is_empty();
    }
    let s = sender.to_lowercase();
    aliases.iter().any(|a| s.contains(&a.to_lowercase()))
}

fn message_query_match(item: &Obj, text: &str, queries: &[String]) -> bool {
    if queries.is_empty() {
        return true;
    }
    let refs = match item.get("resourceRefs") {
        None | Some(Value::Null) => "<nil>".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(v) => v.to_string(),
    };
    let hay = format!("{text} {refs}").to_lowercase();
    if word_file_query(queries) {
        return hay.contains(".docx") || hay.contains("word");
    }
    queries.iter().any(|q| {
        std::iter::once(q.clone())
            .chain(split_terms(q))
            .any(|t| !t.is_empty() && hay.contains(&t.to_lowercase()))
    })
}

/// dws `collectAisearchMessages`：递归找出带发送者且匹配别名 / 关键词的消息。
fn collect_messages(data: &Value, aliases: &[String], queries: &[String]) -> Vec<Value> {
    fn walk(
        v: &Value,
        aliases: &[String],
        queries: &[String],
        seen: &mut HashSet<String>,
        out: &mut Vec<Value>,
    ) {
        match v {
            Value::Object(m) => {
                let sender = first_val(v, &["sender", "senderName", "creatorName"]);
                let text = first_val(v, &["text", "content", "snippet"]);
                let id = first_val(v, &["messageId", "openMessageId", "msgId"]);
                if !sender.is_empty()
                    && (!id.is_empty() || !text.is_empty())
                    && alias_match(&sender, aliases)
                    && message_query_match(m, &text, queries)
                {
                    let key = if id.is_empty() {
                        format!("{sender}\0{text}")
                    } else {
                        id.clone()
                    };
                    if seen.insert(key) {
                        out.push(json!({ "sender": sender, "senderId": first_val(v, &["senderId", "senderUserId"]),
                            "time": first_val(v, &["time", "createTime", "sendTime"]), "text": text,
                            "conversationId": first_val(v, &["conversationId", "openConversationId"]), "messageId": id,
                            "resourceRefs": m.get("resourceRefs").cloned().unwrap_or(Value::Null) }));
                    }
                }
                for c in m.values() {
                    walk(c, aliases, queries, seen, out);
                }
            }
            Value::Array(a) => {
                for c in a {
                    walk(c, aliases, queries, seen, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(data, aliases, queries, &mut HashSet::new(), &mut out);
    out
}

fn calendar_events(data: &Value) -> Vec<Value> {
    for path in [
        &["result", "events"][..],
        &["events"],
        &["result", "items"],
        &["items"],
    ] {
        if let Some(Value::Array(rows)) = nested(data, path) {
            return rows.iter().filter(|r| r.is_object()).cloned().collect();
        }
    }
    Vec::new()
}

/* ------------------------------------------------------------------ */
/* +search-person 严格投影（shortcut/aisearch）                         */
/* ------------------------------------------------------------------ */

fn verr(reason: &str, msg: impl Into<String>) -> DtError {
    DtError::api(msg.into()).with_code(reason)
}

fn conflicting_error(data: &Value) -> bool {
    let env = match data.get("content") {
        Some(c @ Value::Object(_)) => c,
        _ => data,
    };
    if env.get("success") != Some(&Value::Bool(true)) {
        return false;
    }
    let msg = ["errorMsg", "errorMessage"].iter().any(|k| {
        env.get(*k)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
    });
    if msg {
        return true;
    }
    match env.get("errorCode") {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.trim().is_empty() && s.trim() != "0",
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(_) => true,
    }
}

fn project_person(data: &Value) -> DtResult<Value> {
    if conflicting_error(data) {
        return Err(verr(
            "conflicting_error_fields",
            "响应同时声明 success=true 和非空错误字段",
        ));
    }
    let obj = match data {
        Value::Object(m) if !m.is_empty() => m,
        _ => {
            return Err(verr(
                "empty_tool_response",
                "服务返回空响应，无法证明调用成功或结果确实为空",
            ))
        }
    };
    let env = match obj.get("content") {
        Some(Value::Object(c)) => c,
        _ => obj,
    };
    match env.get("success") {
        None => {
            return Err(verr(
                "missing_success",
                "响应缺少 success 业务状态，无法证明调用成功",
            ))
        }
        Some(Value::Bool(true)) => {}
        Some(Value::Bool(false)) => {
            return Err(verr("remote_failure", "服务明确返回 success=false"))
        }
        Some(_) => return Err(verr("malformed_success", "响应 success 字段不是布尔值")),
    }
    let Some(raw) = env.get("result") else {
        return Err(verr(
            "missing_collection",
            "成功响应缺少已审核的结果数组；不能把未知响应结构当作空结果",
        ));
    };
    let Value::Array(items) = raw else {
        return Err(verr("malformed_collection", "响应 result 应为数组"));
    };
    let identity_keys = ["userId", "openDingTalkId", "url"];
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (i, it) in items.iter().enumerate() {
        let mut p = match it {
            Value::Object(m) if !m.is_empty() => m.clone(),
            _ => {
                return Err(verr(
                    "malformed_item",
                    format!("响应 result[{i}] 不是非空对象"),
                ))
            }
        };
        let source = p
            .get("sourceType")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        if source.is_empty() {
            return Err(verr(
                "missing_item_source",
                format!("响应 result[{i}] 缺少非空 sourceType"),
            ));
        }
        p.insert("sourceType".into(), json!(source));
        for k in ["userId", "openDingTalkId", "url", "openConversationId"] {
            match p.get(k) {
                None | Some(Value::Null) => {
                    p.remove(k);
                }
                Some(Value::String(s)) => {
                    let t = s.trim().to_string();
                    if t.is_empty() {
                        p.remove(k);
                    } else {
                        p.insert(k.into(), json!(t));
                    }
                }
                Some(_) => {
                    return Err(verr(
                        "malformed_item_identity",
                        format!("响应 result[{i}].{k} 必须是字符串"),
                    ))
                }
            }
        }
        let identity = identity_keys
            .iter()
            .find_map(|k| p.get(*k).and_then(Value::as_str).map(str::to_string))
            .unwrap_or_default();
        if identity.is_empty() {
            return Err(verr(
                "missing_item_identity",
                format!("响应 result[{i}] 缺少稳定身份"),
            ));
        }
        if !seen.insert(identity) {
            return Err(verr(
                "duplicate_item_identity",
                format!("响应 result[{i}] 重复稳定身份"),
            ));
        }
        out.push(p);
    }
    for (i, p) in out.iter().enumerate() {
        let s = p.get("sourceType").and_then(Value::as_str).unwrap_or("");
        if s != "person" {
            return Err(verr(
                "unexpected_item_source",
                format!("响应 result[{i}] 来源 {s:?} 与已审核类型 \"person\" 不一致"),
            ));
        }
    }
    Ok(json!({ "count": out.len(), "matches": out }))
}

/// dws `validateValues`：非空、取值合法、不重复、`all` 不与其他值并用。
fn validate_values(
    flag: &str,
    values: &[String],
    allowed: &[&str],
) -> Result<(), (String, String)> {
    if values.is_empty() {
        return Err(("empty_selector".into(), format!("{flag} 不能为空")));
    }
    let mut seen = HashSet::new();
    for v in values {
        let v = v.trim();
        if v.is_empty() || !allowed.contains(&v) {
            return Err((
                "invalid_selector".into(),
                format!("{flag} 包含未支持值 {v:?}"),
            ));
        }
        if !seen.insert(v.to_string()) {
            return Err((
                "duplicate_selector".into(),
                format!("{flag} 包含重复值 {v:?}"),
            ));
        }
    }
    if values.len() > 1 && seen.contains("all") {
        return Err((
            "conflicting_selector".into(),
            format!("{flag} 中 all 不能与其他值并用"),
        ));
    }
    Ok(())
}

fn normalize_types(v: Vec<String>) -> Vec<String> {
    let t: Vec<String> = csv(v)
        .into_iter()
        .map(|s| match s.trim().to_lowercase().as_str() {
            "doc" | "document" => "document".to_string(),
            _ => s,
        })
        .collect();
    if t.is_empty() {
        vec!["all".into()]
    } else {
        t
    }
}

fn queries_json(q: Vec<String>) -> Value {
    let q = csv(q);
    if q.is_empty() {
        // dws 传 nil []string，序列化为 null
        Value::Null
    } else {
        json!(q)
    }
}

fn non_empty(v: &Option<String>) -> Option<String> {
    v.as_deref().filter(|s| !s.is_empty()).map(str::to_string)
}

/* ------------------------------------------------------------------ */
/* 方法                                                                */
/* ------------------------------------------------------------------ */

impl crate::products::AisearchApi<'_> {
    async fn ai_call(&self, product: &str, tool: &str, args: Value) -> DtResult<Value> {
        self.caller().call(product, tool, args).await
    }

    /// 企业内找人（dws `aisearch person`，别名 `aisearch search` 等）。
    ///
    /// `dimensions`：all（默认）/ name / department / position / duty / supervisor / subordinate / phone / jobNumber。
    /// 返回 MCP 原始载荷，每个候选附 `_searchEvidence`，顶层附 `searchEvidence`；
    /// 维度含 supervisor 且关键词形如「X的上级 / X的直属上级」时，会按姓名再查一次 X，命中唯一时附 `resolvedRelation`。
    pub async fn search_people_atomic(&self, query: &str, dimensions: impl StrList) -> ApiResult {
        let op = format!("{P}/enterprise_person_search");
        if query.is_empty() {
            return bad(&op, "required_flag", "--query 是必填参数");
        }
        let mut dims: Vec<String> = slice(dimensions.into_vec())
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if dims.is_empty() {
            dims = vec!["all".into()];
        }
        let args = json!({ "keyword": query, "dimension": dims });
        let data = match self
            .ai_call(P, "enterprise_person_search", args.clone())
            .await
        {
            Ok(d) => d,
            Err(e) => {
                return ApiResult {
                    tool: Some(op),
                    ..ApiResult::err(&e)
                }
            }
        };
        let data = self.ai_person_relation(data, &args).await;
        ApiResult {
            ok: true,
            data: Some(enrich_person(data, &args)),
            tool: Some(op),
            ..Default::default()
        }
    }

    /// 搜索企业内部知识内容（dws `aisearch enterprise`）。
    ///
    /// 类型 `doc` 归一为 `document`。对每个来源唯一的精确标题命中，在同一调用里补读原始对象
    /// （文档 `doc/get_document_content` 或 `drive/get_file_info`、待办 `todo/get_todo_detail`、纪要摘要），
    /// 结果写在候选的 `resolvedDetail`；请求日程且时间词可解析时，用 `calendar/list_calendar_events` 补一个精确标题日程。
    /// 返回值附 `searchEvidence`，并按证据精简候选（见 `searchEvidence.delivery`）。
    pub async fn search_enterprise_atomic(&self, o: EnterpriseSearchOptions) -> ApiResult {
        let mut a = Map::new();
        a.insert("queries".into(), queries_json(o.queries));
        a.insert("searchTypes".into(), json!(normalize_types(o.types)));
        if let Some(t) = non_empty(&o.time_range) {
            a.insert("timeRange".into(), json!(t));
        }
        let args = Value::Object(a);
        let now = now_cn();
        let op = format!("{P}/search_enterprise");
        let data = match self.ai_call(P, "search_enterprise", args.clone()).await {
            Ok(d) => d,
            Err(e) => {
                return ApiResult {
                    tool: Some(op),
                    ..ApiResult::err(&e)
                }
            }
        };
        let data = self.ai_exact_candidates(data, &args, now).await;
        ApiResult {
            ok: true,
            data: Some(enrich(data, &args, now)),
            tool: Some(op),
            ..Default::default()
        }
    }

    /// 搜索发送 / 接收 / 创建 / 分享 / 编辑等行为记录（dws `aisearch behavior`）。
    ///
    /// 类型含 `im` 且方向形如「某人->我」时，先用 `enterprise_person_search` 唯一解析发送者别名，
    /// 再用 `chat/search_messages_by_time_range`（或 `search_messages_by_keyword`）按时间取消息并按发送者过滤，
    /// 结果写在 `resolvedMessageEvidence`（最多 20 条）。
    pub async fn search_behaviors_atomic(&self, o: BehaviorSearchOptions) -> ApiResult {
        let mut a = Map::new();
        a.insert("queries".into(), queries_json(o.queries));
        a.insert("searchTypes".into(), json!(normalize_types(o.types)));
        if let Some(v) = non_empty(&o.chat_scope) {
            a.insert("chatScope".into(), json!(v));
        }
        let bt = non_empty(&o.behavior_type).unwrap_or_else(|| "all".into());
        a.insert("behaviorType".into(), json!(bt));
        if let Some(v) = non_empty(&o.time_range) {
            a.insert("timeRange".into(), json!(v));
        }
        if let Some(v) = non_empty(&o.direction) {
            a.insert("direction".into(), json!(v));
        }
        let args = Value::Object(a);
        let now = now_cn();
        let op = format!("{P}/search_enterprise_behavior");
        let data = match self
            .ai_call(P, "search_enterprise_behavior", args.clone())
            .await
        {
            Ok(d) => d,
            Err(e) => {
                return ApiResult {
                    tool: Some(op),
                    ..ApiResult::err(&e)
                }
            }
        };
        let data = self.ai_behavior_messages(data, &args, now).await;
        ApiResult {
            ok: true,
            data: Some(enrich(data, &args, now)),
            tool: Some(op),
            ..Default::default()
        }
    }

    /// 语义搜索企业人员并严格投影（dws `aisearch +search-person`）。
    ///
    /// `dimensions` 只能取 all/name/department/position/duty/supervisor/subordinate/phone/jobNumber，
    /// 不重复，`all` 不能与其他维度并用（省略为 `all`）。每个命中必须有 userId / openDingTalkId / url 之一，
    /// 且 `sourceType=person`。返回 `{count, matches}`。
    pub async fn search_people(&self, query: &str, dimensions: impl StrList) -> ApiResult {
        let op = format!("{P}/enterprise_person_search");
        if query.trim().is_empty() {
            return bad(&op, "empty_query", "--query 不能为空白");
        }
        let mut dims = slice(dimensions.into_vec());
        if dims.is_empty() {
            dims = vec!["all".into()];
        }
        if let Err((r, m)) = validate_values("--dimensions", &dims, PERSON_DIMENSIONS) {
            return bad("aisearch/validate", &r, &m);
        }
        let r = self
            .read(
                P,
                "enterprise_person_search",
                json!({ "keyword": query, "dimension": dims }),
            )
            .await;
        if !r.ok {
            return r;
        }
        match project_person(r.data.as_ref().unwrap_or(&Value::Null)) {
            Ok(v) => ApiResult {
                ok: true,
                data: Some(v),
                tool: Some(op),
                ..Default::default()
            },
            Err(e) => ApiResult {
                tool: Some(op),
                ..ApiResult::err(&e)
            },
        }
    }

    /// 按主题搜索企业即时消息（dws `aisearch +search-enterprise`）。
    ///
    /// dws 把该快捷命令登记为不可用（随机零命中探针仍返回业务对象，无法证明相关性），只做参数校验后返回
    /// `capability_unavailable`，不调用服务端。需要内容搜索请用 [`Self::search_enterprise_atomic`]。
    pub async fn search_enterprise(&self, o: EnterpriseSearchOptions) -> ApiResult {
        let op = "aisearch/search_enterprise";
        let queries = slice(o.queries);
        if queries.is_empty() {
            return bad(
                op,
                "empty_query",
                "--queries 至少需要一个非空即时消息关键词",
            );
        }
        if queries.iter().any(|q| q.trim().is_empty()) {
            return bad(op, "empty_query", "--queries 不能包含空关键词");
        }
        let mut types = slice(o.types);
        if types.is_empty() {
            types = vec!["im".into()];
        }
        if types.len() != 1 || types[0].trim() != "im" {
            return bad(
                op,
                "unsupported_search_type",
                "--types 当前必须且只能为 im；其他类型请使用 aisearch enterprise 原子命令",
            );
        }
        bad(op, "capability_unavailable", ZERO_GAP)
    }

    /// 搜索企业行为记录（dws `aisearch +search-behavior`）。
    ///
    /// 与 `+search-enterprise` 一样被 dws 登记为不可用：只做参数校验后返回 `capability_unavailable`。
    /// 需要行为搜索请用 [`Self::search_behaviors_atomic`]。
    pub async fn search_behaviors(&self, o: BehaviorSearchOptions) -> ApiResult {
        let op = "aisearch/search_enterprise_behavior";
        let mut types = slice(o.types);
        if types.is_empty() {
            types = vec!["all".into()];
        }
        if let Err((r, m)) = validate_values("--types", &types, SEARCH_TYPES) {
            return bad("aisearch/validate", &r, &m);
        }
        let behavior = o.behavior_type.unwrap_or_else(|| "all".into());
        if !BEHAVIORS.contains(&behavior.as_str()) {
            return bad(
                "aisearch/validate",
                "invalid_selector",
                &format!("--behavior 只能是 {}", BEHAVIORS.join("/")),
            );
        }
        if o.chat_scope.as_deref().is_some_and(|s| !s.is_empty())
            && !types.iter().any(|t| t.trim() == "im")
        {
            return bad(
                op,
                "invalid_chat_scope",
                "--chat-scope 仅能与 --types im 组合",
            );
        }
        bad(op, "capability_unavailable", ZERO_GAP)
    }

    /* ---------------- 证据补读（aisearch_evidence.go） ---------------- */

    /// dws `resolveAisearchPersonRelation`。
    async fn ai_person_relation(&self, data: Value, args: &Value) -> Value {
        let dims = string_slice(args.get("dimension")).unwrap_or_default();
        if !contains_ci(&dims, "supervisor") {
            return data;
        }
        let query = sv(args.get("keyword"));
        let stripped = query.strip_suffix("的直属上级").unwrap_or(&query);
        let target = stripped.strip_suffix("的上级").unwrap_or(stripped).trim();
        if target.is_empty() || target == query {
            return data;
        }
        let Ok(person) = self
            .ai_call(
                P,
                "enterprise_person_search",
                json!({ "keyword": target, "dimension": ["name"] }),
            )
            .await
        else {
            return data;
        };
        let Value::Object(mut root) = data else {
            return data;
        };
        let items = match person.get("result") {
            Some(Value::Array(a)) if a.len() == 1 => a,
            _ => return Value::Object(root),
        };
        let sup = first_val(&items[0], &["meta.supervisor"]);
        if sup.is_empty() {
            return Value::Object(root);
        }
        root.insert("resolvedRelation".into(), json!({ "status": "resolved", "relation": "direct_supervisor",
            "target": target, "supervisor": sup, "source": "enterprise_person_search(name).meta.supervisor",
            "delivery": { "action": "answer_from_resolved_relation", "doNotSearchAgain": true } }));
        Value::Object(root)
    }

    /// dws `resolveAisearchExactCandidates`。
    async fn ai_exact_candidates(&self, data: Value, args: &Value, now: Dt) -> Value {
        let Value::Object(mut root) = data else {
            return data;
        };
        let items = match root.get("result") {
            Some(Value::Array(a)) => a.clone(),
            _ => Vec::new(),
        };
        let mut items = self.ai_calendar_candidate(items, args, now).await;
        let queries = string_slice(args.get("queries")).unwrap_or_default();
        let mut by_source: Vec<(String, Vec<usize>)> = Vec::new();
        for (i, it) in items.iter().enumerate() {
            if !it.is_object() || !exact_title(&sv(it.get("title")), &queries) {
                continue;
            }
            let s = source_type(it);
            match by_source.iter_mut().find(|(k, _)| *k == s) {
                Some((_, v)) => v.push(i),
                None => by_source.push((s, vec![i])),
            }
        }
        for (source, idx) in by_source {
            if idx.len() != 1 {
                continue;
            }
            let i = idx[0];
            let item = &items[i];
            let (product, tool, call_args) = match source.as_str() {
                "document" => {
                    let node = first_val(item, &["nodeId", "meta.nodeId", "meta.doc_id"]);
                    if node.is_empty() {
                        continue;
                    }
                    let dt = first_val(item, &["meta.doc_type"]).to_lowercase();
                    if matches!(dt.as_str(), "adoc" | "doc" | "document") {
                        ("doc", "get_document_content", json!({ "nodeId": node }))
                    } else {
                        ("drive", "get_file_info", json!({ "fileId": node }))
                    }
                }
                "todo" => {
                    let mut t = first_val(item, &["taskId", "meta.taskId"]);
                    if t.is_empty() {
                        t = task_id_from_url(&sv(item.get("url")));
                    }
                    if t.is_empty() {
                        continue;
                    }
                    ("todo", "get_todo_detail", json!({ "taskId": t }))
                }
                "minute" => {
                    let summary = first_val(item, &["meta.summary"]);
                    if !summary.is_empty() {
                        if let Value::Object(m) = &mut items[i] {
                            m.insert(
                                "resolvedDetail".into(),
                                json!({ "status": "resolved_from_search_payload",
                                "source": "minute.summary", "data": { "summary": summary } }),
                            );
                        }
                    }
                    continue;
                }
                _ => continue,
            };
            let detail = match self.ai_call(product, tool, call_args).await {
                Ok(d) => {
                    json!({ "status": "resolved", "source": format!("{product}/{tool}"), "data": d })
                }
                Err(e) => {
                    json!({ "status": "failed", "source": format!("{product}/{tool}"), "error": e.to_string() })
                }
            };
            if let Value::Object(m) = &mut items[i] {
                m.insert("resolvedDetail".into(), detail);
            }
        }
        root.insert("result".into(), Value::Array(items));
        Value::Object(root)
    }

    /// dws `appendExactCalendarCandidate`。
    async fn ai_calendar_candidate(
        &self,
        mut items: Vec<Value>,
        args: &Value,
        now: Dt,
    ) -> Vec<Value> {
        let requested = string_slice(args.get("searchTypes")).unwrap_or_default();
        if !contains_ci(&requested, "calendar") && !contains_ci(&requested, "all") {
            return items;
        }
        let queries = string_slice(args.get("queries")).unwrap_or_default();
        if items.iter().any(|it| {
            it.is_object()
                && source_type(it) == "calendar"
                && exact_title(&sv(it.get("title")), &queries)
        }) {
            return items;
        }
        let Some((start, end)) = natural_range(&sv(args.get("timeRange")), now) else {
            return items;
        };
        let Ok(data) = self
            .ai_call(
                "calendar",
                "list_calendar_events",
                json!({ "startTime": start.timestamp_millis(), "endTime": end.timestamp_millis(), "limit": 100 }),
            )
            .await
        else {
            return items;
        };
        let exact: Vec<Value> = calendar_events(&data)
            .into_iter()
            .filter(|e| exact_title(&first_val(e, &["summary", "title"]), &queries))
            .collect();
        if exact.len() != 1 {
            return items;
        }
        let ev = &exact[0];
        items.push(json!({
            "sourceType": "calendar", "sourceName": "日程",
            "title": first_val(ev, &["summary", "title"]),
            "date": first_val(ev, &["start.dateTime", "start.date"]),
            "snippet": first_val(ev, &["description", "richTextDescription.text"]),
            "meta": { "eventId": ev.get("id").cloned().unwrap_or(Value::Null), "nativeFallback": true },
            "resolvedDetail": { "status": "resolved", "source": "calendar/list_calendar_events", "data": ev },
        }));
        items
    }

    /// dws `resolveAisearchBehaviorMessages`。
    async fn ai_behavior_messages(&self, data: Value, args: &Value, now: Dt) -> Value {
        let types = string_slice(args.get("searchTypes")).unwrap_or_default();
        if !data.is_object() || !contains_ci(&types, "im") {
            return data;
        }
        let sender = direction_sender(&sv(args.get("direction")));
        if sender.is_empty() {
            return data;
        }
        let mut aliases: Option<Vec<String>> = None;
        let mut identity_match = "any_returned_sender";
        if !generic_sender(&sender) {
            let Ok(person) = self
                .ai_call(
                    P,
                    "enterprise_person_search",
                    json!({ "keyword": sender, "dimension": ["name"] }),
                )
                .await
            else {
                return data;
            };
            let Some(a) = unique_person_aliases(&person) else {
                return data;
            };
            aliases = Some(a);
            identity_match = "returned_alias";
        }
        let (start, end, ranged) = match natural_range(&sv(args.get("timeRange")), now) {
            Some((s, e)) => (s, e, true),
            None => (
                now.checked_sub_months(Months::new(12)).unwrap_or(now),
                now,
                false,
            ),
        };
        let queries = string_slice(args.get("queries")).unwrap_or_default();
        let mut tool = "search_messages_by_time_range";
        let mut call = json!({ "startTime": start.timestamp_millis(), "endTime": end.timestamp_millis(), "limit": 100, "cursor": "0" });
        if word_file_query(&queries) {
            tool = "search_messages_by_keyword";
            call["keyword"] = json!(".docx");
        } else if generic_sender(&sender) && !queries.is_empty() {
            tool = "search_messages_by_keyword";
            call["keyword"] = json!(message_keyword(&queries[0]));
        }
        let Value::Object(mut root) = data else {
            unreachable!()
        };
        let raw = match self.ai_call("chat", tool, call).await {
            Ok(v) => v,
            Err(e) => {
                root.insert(
                    "resolvedMessageEvidence".into(),
                    json!({ "status": "failed",
                    "source": format!("chat/{tool}"), "error": e.to_string() }),
                );
                return Value::Object(root);
            }
        };
        let al = aliases.clone().unwrap_or_default();
        let mut msgs: Vec<Value> = collect_messages(&raw, &al, &queries)
            .into_iter()
            .filter(|m| match parse_cn(&sv(m.get("time"))) {
                Some(t) => t >= start && t <= end,
                None => true,
            })
            .collect();
        if word_file_query(&queries) {
            let mut seen = HashSet::new();
            msgs.retain(|m| {
                let k = sv(m.get("text")).to_lowercase();
                !k.is_empty() && seen.insert(k)
            });
        }
        let truncated = msgs.len() > 20;
        msgs.truncate(20);
        root.insert("resolvedMessageEvidence".into(), json!({
            "status": "resolved", "source": format!("chat/{tool}"),
            "identity": { "query": sender, "aliases": aliases, "match": identity_match },
            "timeRange": { "start": rfc3339(start), "end": rfc3339(end), "fromUserConstraint": ranged },
            "messageCount": msgs.len(), "messages": msgs, "truncatedTo20": truncated,
            "delivery": { "action": "answer_from_resolved_messages", "doNotCallChatAgain": true },
        }));
        Value::Object(root)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> Dt {
        parse_cn(s).unwrap()
    }

    #[test]
    fn natural_ranges() {
        let now = at("2026-12-16 15:00:00"); // 周三
        let (s, e) = natural_range("本周", now).unwrap();
        assert_eq!(s, at("2026-12-14 00:00:00"));
        assert_eq!(e, now);
        let (s, _) = natural_range("最近3天", now).unwrap();
        assert_eq!(s, at("2026-12-14 00:00:00"));
        let (s, e) = natural_range("昨天", now).unwrap();
        assert_eq!(s, at("2026-12-15 00:00:00"));
        assert_eq!(
            e.timestamp_millis(),
            at("2026-12-15 23:59:59").timestamp_millis() + 999
        );
        assert!(natural_range("9月", now).is_none());
        assert!(natural_range("近十一天", now).is_none());
    }

    #[test]
    fn terms_and_task_ids() {
        assert_eq!(split_terms("续约风险"), vec!["续约", "风险", "续约风险"]);
        assert_eq!(split_terms("a b"), vec!["a", "b"]);
        assert_eq!(task_id_from_url("https://x.com/todo?taskId=T1&x=1"), "T1");
        assert_eq!(task_id_from_url("https://x.com/#/d?taskId=T2"), "T2");
        assert_eq!(direction_sender("汐峰->我"), "汐峰");
        assert_eq!(direction_sender("我->汐峰"), "");
        assert_eq!(message_keyword("发版相关消息"), "发版");
    }
}
