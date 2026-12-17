//! `aitable entity search`：按人员 / 部门 / 群组显示名称搜索实体候选，完整读取所有页。
//!
//! 移植自 dws `internal/helpers/aitable_entity_filter.go`（`newAitableEntityCommand`、
//! `nativeAitableEntityReader`）与 `internal/shortcut/aitabletarget/entity.go`（`ParseEntityType`、
//! `SearchEntities`、`parseEntityCandidate`、`dedupeEntityCandidates`）。

use std::collections::HashMap;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{json, Value};

use super::common::*;
use crate::bot::{ApiResult, DingTalkBot};
use crate::dingtalk::{DtError, DtResult};
use crate::products::oa::common::{rerr, verr};

/// dws `aitabletarget.EntitySearchPageSize`。
const PAGE_SIZE: u64 = 50;
/// dws `aitabletarget.maxResolutionPages`。
const MAX_PAGES: usize = 50;
const TOOL: &str = "search_entities";

/// dws `aitabletarget.EntityReference`（只填该实体类型的字段）。
#[derive(Debug, Clone, Default)]
struct Reference {
    user_id: String,
    corp_id: String,
    user_ref: String,
    department_id: String,
    department_key: String,
    cid: String,
}

impl Reference {
    /// JSON（Go `omitempty`）。
    fn to_value(&self) -> Value {
        let mut m = Obj::new();
        for (k, v) in [
            ("userId", &self.user_id),
            ("corpId", &self.corp_id),
            ("userRef", &self.user_ref),
            ("departmentId", &self.department_id),
            ("departmentKey", &self.department_key),
            ("cid", &self.cid),
        ] {
            if !v.is_empty() {
                m.insert(k.into(), json!(v));
            }
        }
        Value::Object(m)
    }

    /// dws `entityReferenceKey`。
    fn key(&self) -> String {
        if !self.user_id.is_empty() && !self.corp_id.is_empty() {
            format!("person:user:{}:{}", self.corp_id, self.user_id)
        } else if !self.user_ref.is_empty() {
            format!("person:ref:{}", self.user_ref)
        } else if !self.department_id.is_empty() {
            format!("department:id:{}", self.department_id)
        } else if !self.department_key.is_empty() {
            format!("department:key:{}", self.department_key)
        } else if !self.cid.is_empty() {
            format!("group:cid:{}", self.cid)
        } else {
            String::new()
        }
    }
}

/// dws `aitabletarget.EntityCandidate`。
#[derive(Debug, Clone)]
struct Candidate {
    name: String,
    description: String,
    reference: Reference,
}

impl Candidate {
    fn to_value(&self) -> Value {
        let mut m = Obj::new();
        m.insert("name".into(), json!(self.name));
        if !self.description.is_empty() {
            m.insert("description".into(), json!(self.description));
        }
        m.insert("reference".into(), self.reference.to_value());
        Value::Object(m)
    }
}

fn highlight_tag() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)</?(?:em|b|strong|mark)(?:\s[^>]*)?>").unwrap())
}

/// dws `normalizeEntityDisplayName`：去掉简单高亮标签与首尾空白。
fn normalize_name(v: &str) -> String {
    highlight_tag().replace_all(v, "").trim().to_string()
}

/// dws `aitabletarget.ParseEntityType`：PERSON / DEPARTMENT / GROUP（大小写不敏感）。
fn parse_entity_type(raw: &str) -> DtResult<&'static str> {
    match raw.trim().to_uppercase().as_str() {
        "PERSON" => Ok("PERSON"),
        "DEPARTMENT" => Ok("DEPARTMENT"),
        "GROUP" => Ok("GROUP"),
        _ => Err(verr("entity-type 必须是 PERSON、DEPARTMENT 或 GROUP")
            .with_code("invalid_entity_reference")),
    }
}

/// dws `parseEntityCandidate`。
fn parse_candidate(et: &str, item: &Obj) -> Result<Candidate, String> {
    let name = normalize_name(&first_string(item, &["name"]));
    if name.is_empty() {
        return Err("name is required".into());
    }
    let mut c = Candidate {
        name,
        description: first_string(item, &["description"]),
        reference: Reference::default(),
    };
    let nested = |k: &str| {
        item.get(k)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    };
    match et {
        "PERSON" => {
            let p = nested("person");
            c.reference.user_id = first_string(&p, &["userId"]);
            c.reference.corp_id = first_string(&p, &["corpId"]);
            c.reference.user_ref = first_string(&p, &["userRef"]);
            if c.reference.user_id.is_empty() != c.reference.corp_id.is_empty() {
                return Err("person must provide userId and corpId together".into());
            }
            if c.reference.user_id.is_empty() && c.reference.user_ref.is_empty() {
                return Err("person stable identity is required".into());
            }
        }
        "DEPARTMENT" => {
            let d = nested("department");
            c.reference.department_id = first_string(&d, &["departmentId"]);
            c.reference.department_key = first_string(&d, &["departmentKey"]);
            if c.reference.department_id.is_empty() && c.reference.department_key.is_empty() {
                return Err("departmentId or departmentKey is required".into());
            }
        }
        _ => {
            let g = nested("group");
            c.reference.cid = first_string(&g, &["cid"]);
            if c.reference.cid.is_empty() {
                return Err("group cid is required".into());
            }
        }
    }
    Ok(c)
}

/// dws `dedupeEntityCandidates`：按稳定身份去重，重复时优先保留与关键词精确同名的候选。
fn dedupe(cands: &[Candidate], preferred: &str) -> Vec<Candidate> {
    let preferred = normalize_name(preferred).to_lowercase();
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<Candidate> = Vec::new();
    for c in cands {
        let key = c.reference.key();
        if key.is_empty() {
            continue;
        }
        if let Some(&i) = seen.get(&key) {
            let cur_exact = normalize_name(&out[i].name).to_lowercase() == preferred;
            let new_exact = normalize_name(&c.name).to_lowercase() == preferred;
            if !preferred.is_empty() && new_exact && !cur_exact {
                out[i] = c.clone();
            }
            continue;
        }
        seen.insert(key, out.len());
        out.push(c.clone());
    }
    out
}

fn candidates_text(cands: &[Candidate]) -> String {
    if cands.is_empty() {
        return "无".into();
    }
    cands
        .iter()
        .map(|c| {
            let r = c.reference.to_value().to_string();
            if c.description.is_empty() {
                format!("{} {r}", c.name)
            } else {
                format!("{}（{}）{r}", c.name, c.description)
            }
        })
        .collect::<Vec<_>>()
        .join("、")
}

/// dws `entityResolutionIncomplete`（details.candidates 拼进错误信息）。
fn incomplete(et: &str, query: &str, cands: &[Candidate], cause: &str) -> DtError {
    rerr(
        "resolution_incomplete",
        format!(
            "实体候选集不完整，不能安全选择（{cause}）；entityType={et} query={query:?} 候选：{}",
            candidates_text(&dedupe(cands, query))
        ),
    )
}

/// dws `entityInvalidResponse`。
fn invalid_response(et: &str, query: &str, cause: &str) -> DtError {
    rerr(
        "resolution_incomplete",
        format!("实体搜索返回未知结构，不能安全选择（{cause}）；entityType={et} query={query:?}"),
    )
}

/// dws `aitabletarget.SearchEntities`：读完所有页；续页信息不可信时失败而不是返回部分候选。
async fn search(bot: &DingTalkBot, et: &str, query: &str) -> DtResult<Vec<Candidate>> {
    let mut all: Vec<Candidate> = Vec::new();
    let mut cursor = String::new();
    let mut seen: Vec<String> = Vec::new();
    for _ in 0..MAX_PAGES {
        let mut params = json!({ "entityType": et, "keyword": query, "limit": PAGE_SIZE });
        if !cursor.is_empty() {
            params["cursor"] = json!(cursor);
        }
        let data = match call(bot, MAIN, TOOL, params).await {
            Ok(d) => d,
            Err(e) if tool_missing(&e) => {
                return Err(rerr(
                    "capability_unavailable",
                    format!(
                        "当前 AITable MCP 未提供 search_entities 能力（{}）；entityType={et} query={query:?}",
                        e.message
                    ),
                ))
            }
            Err(e) => return Err(e),
        };
        // dws nativeAitableEntityReader：空响应 / 非 JSON 对象。
        let data = match data {
            Value::Object(m) if m.is_empty() => {
                return Err(rerr("resolution_incomplete", "search_entities 返回空响应"))
            }
            Value::Object(m) => m,
            other => {
                return Err(rerr(
                    "resolution_incomplete",
                    format!(
                        "search_entities 返回的不是合法 JSON 对象（got {}）",
                        type_name(&other)
                    ),
                ))
            }
        };
        let items = match find_object_list(&data, &["candidates"]) {
            Err(e) => return Err(invalid_response(et, query, &e)),
            Ok(None) => {
                return Err(invalid_response(
                    et,
                    query,
                    "search_entities 响应缺少 candidates 列表",
                ))
            }
            Ok(Some(items)) => items,
        };
        for (i, item) in items.iter().enumerate() {
            match parse_candidate(et, item) {
                Ok(c) => all.push(c),
                Err(e) => return Err(invalid_response(et, query, &format!("candidate[{i}]: {e}"))),
            }
        }
        let (next, more, known) = pagination(&Value::Object(data));
        if !known {
            return Err(incomplete(
                et,
                query,
                &all,
                "search_entities 响应缺少 hasMore",
            ));
        }
        if !more {
            if !next.is_empty() {
                return Err(incomplete(
                    et,
                    query,
                    &all,
                    "search_entities 返回 hasMore=false 但仍带有 nextCursor",
                ));
            }
            return Ok(dedupe(&all, query));
        }
        if next.is_empty() {
            return Err(incomplete(
                et,
                query,
                &all,
                "search_entities 声明有后续页但没有 nextCursor",
            ));
        }
        if seen.contains(&next) || next == cursor {
            return Err(incomplete(
                et,
                query,
                &all,
                "search_entities cursor 停滞或成环",
            ));
        }
        seen.push(next.clone());
        cursor = next;
    }
    Err(incomplete(
        et,
        query,
        &all,
        &format!("达到 {MAX_PAGES} 页安全上限"),
    ))
}

impl crate::products::AitableApi<'_> {
    /// 搜索 AI 表格人员 / 部门 / 群组实体候选（dws `aitable entity search`）。
    ///
    /// `entity_type` 为 PERSON / DEPARTMENT / GROUP；`keyword` 去空白后 1～100 个 UTF-16 字符。
    /// 完整读取 `aitable/search_entities` 所有页（每页 50，最多 50 页），按稳定身份去重，不自动选择重名或模糊结果。
    /// 返回 `{entityType, keyword, candidates:[{name, description?, reference:{userId+corpId | userRef |
    /// departmentId | departmentKey | cid}}], profile?}`；只读，不更新任何 View。
    pub async fn search_entities(&self, entity_type: &str, keyword: &str) -> ApiResult {
        let prepared = (|| {
            let et = parse_entity_type(entity_type)?;
            let kw = keyword.trim();
            if kw.is_empty() || kw.encode_utf16().count() > 100 {
                return Err(verr("实体搜索关键词不能为空且不能超过 100 个字符")
                    .with_code("invalid_entity_reference"));
            }
            Ok((et, kw.to_string()))
        })();
        let (et, kw) = match prepared {
            Ok(p) => p,
            Err(e) => return fail_at(MAIN, TOOL, &e),
        };
        match search(self, et, &kw).await {
            Ok(cands) => {
                let mut out = json!({
                    "entityType": et,
                    "keyword": kw,
                    "candidates": cands.iter().map(Candidate::to_value).collect::<Vec<_>>(),
                });
                if let Some(p) = self
                    .options()
                    .profile
                    .as_deref()
                    .filter(|p| !p.trim().is_empty())
                {
                    out["profile"] = json!(p);
                }
                ok_at(MAIN, TOOL, out)
            }
            Err(e) => fail_at(MAIN, TOOL, &e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates() {
        let item = json!({"name":"<em>张三</em>","person":{"userId":"u","corpId":"c"}});
        let c = parse_candidate("PERSON", item.as_object().unwrap()).unwrap();
        assert_eq!(c.name, "张三");
        assert_eq!(c.reference.to_value(), json!({"userId":"u","corpId":"c"}));
        let bad = json!({"name":"x","person":{"userId":"u"}});
        assert!(parse_candidate("PERSON", bad.as_object().unwrap()).is_err());
        assert!(parse_entity_type(" group ").is_ok());
        assert!(parse_entity_type("user").is_err());
        let a = Candidate {
            name: "张三丰".into(),
            description: String::new(),
            reference: Reference {
                cid: "g".into(),
                ..Default::default()
            },
        };
        let b = Candidate {
            name: "张三".into(),
            ..a.clone()
        };
        let d = dedupe(&[a, b], "张三");
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].name, "张三");
    }
}
