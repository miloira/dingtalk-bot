//! 登录态：读取 / 刷新 / 写回 dws 的 token。
//!
//! 移植自 dws `internal/auth`（token.go、token_read.go、profiles.go、filelock.go、oauth_helpers.go、
//! oauth_provider.go）。存储格式与 dws 完全一致：
//! - 密文 token：见 [`keychain`]，槽位 `auth-token`、`auth-token:<corpId>`、`auth-token:id:<hash>`
//! - `<configDir>/profiles.json`：profile 注册表
//! - `<configDir>/token.json`：发布标记 `{updated_at, manual_token?, revision}`
//! - `<configDir>/.data.lock`：跨进程锁（与 dws 互斥）
//!
//! 刷新会轮换 refresh_token，所以刷新结果必须写回同一处，否则 dws 那边的登录态会失效。

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::config;
use super::error::{DtError, DtResult};
use super::keychain;

/// access token 提前 5 分钟视为过期（dws `token.go:249`）。
pub const ACCESS_SKEW: Duration = Duration::from_secs(5 * 60);
/// refresh token 的本地估计有效期：签发后 30 天（dws `constants.go:124`）。
pub const REFRESH_TTL_DAYS: i64 = 30;
/// 授权 / 刷新接口的 HTTP 超时。
pub const AUTH_HTTP_TIMEOUT: Duration = Duration::from_secs(15);
/// 跨进程锁等待上限。
const LOCK_WAIT: Duration = Duration::from_secs(10);
const PROFILES_VERSION: u64 = 2;
const PROFILES_MAX_VERSION: u64 = 3;

/* ------------------------------------------------------------------ */
/* TokenData                                                           */
/* ------------------------------------------------------------------ */

fn is_false(b: &bool) -> bool {
    !*b
}

/// DPAPI 密文里的明文 JSON（dws `token.go:89`）。字段顺序与 dws 一致，未知字段原样保留。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TokenData {
    #[serde(default)]
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: String,
    #[serde(default)]
    pub persistent_code: String,
    #[serde(default = "zero_time")]
    pub expires_at: String,
    #[serde(default = "zero_time")]
    pub refresh_expires_at: String,
    #[serde(default)]
    pub corp_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub corp_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub client_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub oidc_provider: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mcp_base_url: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub mcp_client_secret_required: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub updated_at: String,
    /// `"mcp"` = 通过 MCP 代理刷新（开源版默认登录方式）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
    /// `"international"` = 国际版（.io 域名）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub login_region: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn zero_time() -> String {
    "0001-01-01T00:00:00Z".into()
}

/// Go `time.Time` 的 JSON 形式（RFC3339Nano，本地时区偏移）。
pub fn go_time(t: DateTime<Utc>) -> String {
    t.with_timezone(&Local)
        .to_rfc3339_opts(SecondsFormat::AutoSi, false)
}

fn parse_time(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s.trim())
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

impl TokenData {
    pub fn expires_at(&self) -> Option<DateTime<Utc>> {
        parse_time(&self.expires_at)
    }

    pub fn refresh_expires_at(&self) -> Option<DateTime<Utc>> {
        parse_time(&self.refresh_expires_at)
    }

    /// access token 有效（距过期 > 5 分钟）。
    pub fn access_valid(&self) -> bool {
        if self.access_token.is_empty() {
            return false;
        }
        match self.expires_at() {
            Some(t) => Utc::now() + chrono::Duration::from_std(ACCESS_SKEW).unwrap() < t,
            None => false,
        }
    }

    /// refresh token 有效（本地估计）。
    pub fn refresh_valid(&self) -> bool {
        if self.refresh_token.is_empty() {
            return false;
        }
        match self.refresh_expires_at() {
            Some(t) => Utc::now() < t,
            None => false,
        }
    }

    pub fn is_intl(&self) -> bool {
        self.login_region == config::REGION_INTL
    }

    /// profile 选择器 `<corpId>:<userId>`（无 userId 时为 `<corpId>`）。
    pub fn selector(&self) -> String {
        if self.user_id.trim().is_empty() {
            self.corp_id.trim().to_string()
        } else {
            format!("{}:{}", self.corp_id.trim(), self.user_id.trim())
        }
    }
}

/* ------------------------------------------------------------------ */
/* profiles.json                                                       */
/* ------------------------------------------------------------------ */

/// profiles.json 里的一个 profile（只取用到的字段）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Profile {
    pub name: String,
    pub corp_id: String,
    pub corp_name: String,
    pub user_id: String,
    pub user_name: String,
    pub client_id: String,
    pub status: String,
}

impl Profile {
    fn from_value(v: &Value) -> Option<Profile> {
        let s = |k: &str| {
            v.get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        let p = Profile {
            name: s("name"),
            corp_id: s("corpId"),
            corp_name: s("corpName"),
            user_id: s("userId"),
            user_name: s("userName"),
            client_id: s("clientId"),
            status: s("status"),
        };
        (!p.corp_id.is_empty()).then_some(p)
    }

    pub fn selector(&self) -> String {
        if self.user_id.is_empty() {
            self.corp_id.clone()
        } else {
            format!("{}:{}", self.corp_id, self.user_id)
        }
    }
}

/// profiles.json 原文（保留全部字段，写回时只改动需要的键）。
#[derive(Debug, Clone)]
pub struct ProfilesFile {
    pub raw: Map<String, Value>,
}

impl ProfilesFile {
    pub fn load(cfg: &Path) -> ProfilesFile {
        let raw = std::fs::read_to_string(cfg.join("profiles.json"))
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(s.trim_start_matches('\u{feff}')).ok())
            .and_then(|v| match v {
                Value::Object(m) => Some(m),
                _ => None,
            })
            .unwrap_or_else(|| {
                let mut m = Map::new();
                m.insert("version".into(), json!(1));
                m
            });
        ProfilesFile { raw }
    }

    pub fn version(&self) -> u64 {
        self.raw.get("version").and_then(Value::as_u64).unwrap_or(1)
    }

    pub fn profiles(&self) -> Vec<Profile> {
        let mut out: Vec<Profile> = Vec::new();
        if let Some(Value::Array(a)) = self.raw.get("profiles") {
            for v in a {
                if let Some(p) = Profile::from_value(v) {
                    if !out
                        .iter()
                        .any(|q| q.corp_id == p.corp_id && q.user_id == p.user_id)
                    {
                        out.push(p);
                    }
                }
            }
        }
        out
    }

    fn str_key(&self, k: &str) -> Option<String> {
        self.raw
            .get(k)
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    pub fn current_selector(&self) -> Option<String> {
        self.str_key("currentProfile")
    }

    fn org_current(&self, corp: &str) -> Option<String> {
        self.raw
            .get("orgCurrentProfiles")
            .and_then(|m| m.get(corp))
            .and_then(Value::as_str)
            .map(str::to_string)
    }

    /// 解析 profile 选择器（dws `profilemetadata.ResolveSelection` 的子集）：
    /// `corp:user` → corpId → 唯一 corpName → 唯一 name。
    pub fn resolve(&self, selector: &str) -> Option<Profile> {
        self.resolve_depth(selector.trim(), 0)
    }

    fn resolve_depth(&self, sel: &str, depth: u8) -> Option<Profile> {
        if sel.is_empty() || depth > 2 || sel.starts_with("@legacy/") {
            return None;
        }
        let all = self.profiles();
        if let Some((org, acct)) = sel.split_once(':') {
            let (org, acct) = (org.trim(), acct.trim());
            if !org.is_empty() && !acct.is_empty() {
                let corp = self.org_to_corp(&all, org)?;
                let in_org: Vec<&Profile> = all.iter().filter(|p| p.corp_id == corp).collect();
                if let Some(p) = in_org.iter().find(|p| p.user_id == acct) {
                    return Some((*p).clone());
                }
                let by_name: Vec<&&Profile> =
                    in_org.iter().filter(|p| p.user_name == acct).collect();
                return (by_name.len() == 1).then(|| (**by_name[0]).clone());
            }
        }
        if let Some(corp) = self.org_to_corp(&all, sel) {
            if let Some(oc) = self.org_current(&corp) {
                if oc != sel {
                    if let Some(p) = self.resolve_depth(&oc, depth + 1) {
                        return Some(p);
                    }
                }
            }
            let in_org: Vec<&Profile> = all.iter().filter(|p| p.corp_id == corp).collect();
            if let Some(p) = in_org.iter().find(|p| p.user_id.is_empty()) {
                return Some((*p).clone());
            }
            return (in_org.len() == 1).then(|| in_org[0].clone());
        }
        let named: Vec<&Profile> = all.iter().filter(|p| p.name == sel).collect();
        (named.len() == 1).then(|| named[0].clone())
    }

    fn org_to_corp(&self, all: &[Profile], org: &str) -> Option<String> {
        if all.iter().any(|p| p.corp_id == org) {
            return Some(org.to_string());
        }
        let mut corps: Vec<&str> = all
            .iter()
            .filter(|p| !p.corp_name.is_empty() && p.corp_name == org)
            .map(|p| p.corp_id.as_str())
            .collect();
        corps.dedup();
        (corps.len() == 1).then(|| corps[0].to_string())
    }

    /// 写回（2 空格缩进 + 结尾换行，原子替换）。
    pub fn save(&self, cfg: &Path) -> DtResult<()> {
        let mut s = serde_json::to_string_pretty(&Value::Object(self.raw.clone()))
            .map_err(|e| DtError::api(e.to_string()))?;
        s.push('\n');
        atomic_write(&cfg.join("profiles.json"), s.as_bytes())
    }

    /// 登录成功后登记 profile 并设为当前（dws `profiles.go:459`）。
    fn upsert_current(&mut self, t: &TokenData) -> DtResult<()> {
        let v = self.version();
        if v > PROFILES_MAX_VERSION {
            return Err(DtError::validation(format!(
                "profiles.json 版本 {v} 高于本程序支持的 {PROFILES_MAX_VERSION}，请升级"
            )));
        }
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
        let sel = t.selector();
        let list = self
            .raw
            .entry("profiles")
            .or_insert_with(|| Value::Array(vec![]));
        if !list.is_array() {
            *list = Value::Array(vec![]);
        }
        let arr = list.as_array_mut().unwrap();
        let idx = arr.iter().position(|p| {
            p.get("corpId").and_then(Value::as_str).map(str::trim) == Some(t.corp_id.trim())
                && p.get("userId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    == t.user_id.trim()
        });
        let entry = match idx {
            Some(i) => &mut arr[i],
            None => {
                let name = if t.corp_name.is_empty() {
                    t.corp_id.clone()
                } else {
                    t.corp_name.clone()
                };
                arr.push(json!({ "name": name, "corpId": t.corp_id }));
                arr.last_mut().unwrap()
            }
        };
        let m = entry.as_object_mut().unwrap();
        let mut put = |k: &str, v: &str| {
            if !v.is_empty() {
                m.insert(k.into(), Value::String(v.to_string()));
            }
        };
        put("corpName", &t.corp_name);
        put("userId", &t.user_id);
        put("userName", &t.user_name);
        put("clientId", &t.client_id);
        put("status", "active");
        put("lastLoginAt", &now);
        put("lastUsedAt", &now);
        put("updatedAt", &now);

        if let Some(old) = self.current_selector() {
            if old != sel {
                self.raw
                    .insert("previousProfile".into(), Value::String(old));
            }
        }
        self.raw
            .insert("currentProfile".into(), Value::String(sel.clone()));
        let oc = self
            .raw
            .entry("orgCurrentProfiles")
            .or_insert_with(|| Value::Object(Map::new()));
        if !oc.is_object() {
            *oc = Value::Object(Map::new());
        }
        oc.as_object_mut()
            .unwrap()
            .insert(t.corp_id.trim().to_string(), Value::String(sel));
        if v < PROFILES_VERSION {
            self.raw.insert("version".into(), json!(PROFILES_VERSION));
        }
        Ok(())
    }

    /// 刷新成功后把 profile 状态改回 active。返回是否有改动。
    fn mark_active(&mut self, corp: &str, user: &str) -> bool {
        let Some(Value::Array(arr)) = self.raw.get_mut("profiles") else {
            return false;
        };
        for p in arr.iter_mut() {
            let c = p.get("corpId").and_then(Value::as_str).unwrap_or_default();
            let u = p.get("userId").and_then(Value::as_str).unwrap_or_default();
            if c.trim() == corp && u.trim() == user {
                if p.get("status").and_then(Value::as_str) == Some("active") {
                    return false;
                }
                if let Some(m) = p.as_object_mut() {
                    m.insert("status".into(), json!("active"));
                    m.insert(
                        "updatedAt".into(),
                        json!(Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)),
                    );
                    return true;
                }
            }
        }
        false
    }
}

/* ------------------------------------------------------------------ */
/* 文件工具                                                            */
/* ------------------------------------------------------------------ */

/// tmp + rename 原子写；Windows 上遇到共享冲突重试 10 次。
pub fn atomic_write(path: &Path, data: &[u8]) -> DtResult<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| DtError::api(format!("创建目录失败: {e}")))?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let tmp = dir.join(format!("{name}.{}.tmp", uuid::Uuid::new_v4()));
    std::fs::write(&tmp, data).map_err(|e| DtError::api(format!("写入 {name} 失败: {e}")))?;
    let mut last = None;
    for _ in 0..10 {
        match std::fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = Some(e);
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
    let _ = std::fs::remove_file(&tmp);
    Err(DtError::api(format!(
        "替换 {name} 失败: {}",
        last.map(|e| e.to_string()).unwrap_or_default()
    )))
}

/// `<configDir>/.data.lock` 跨进程排他锁（与 dws 的 LockFileEx 互斥）。drop 时释放。
pub struct DataLock {
    _file: std::fs::File,
}

impl DataLock {
    /// 每 50ms 重试，最多等 10 秒。阻塞调用，异步代码里请放进 `spawn_blocking`。
    pub fn acquire(cfg: &Path) -> DtResult<DataLock> {
        std::fs::create_dir_all(cfg).map_err(|e| DtError::api(format!("创建配置目录失败: {e}")))?;
        let f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(cfg.join(".data.lock"))
            .map_err(|e| DtError::api(format!("打开 .data.lock 失败: {e}")))?;
        let start = Instant::now();
        loop {
            match f.try_lock() {
                Ok(()) => return Ok(DataLock { _file: f }),
                Err(std::fs::TryLockError::WouldBlock) if start.elapsed() < LOCK_WAIT => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => {
                    return Err(DtError::api(format!(
                        "等待 dws 登录态锁超时（另一个 dws 进程正在刷新？）: {e:?}"
                    )))
                }
            }
        }
    }

    pub async fn acquire_async(cfg: PathBuf) -> DtResult<DataLock> {
        tokio::task::spawn_blocking(move || DataLock::acquire(&cfg))
            .await
            .map_err(|e| DtError::api(e.to_string()))?
    }
}

/* ------------------------------------------------------------------ */
/* 读写槽位                                                            */
/* ------------------------------------------------------------------ */

fn kc_err(e: anyhow::Error) -> DtError {
    DtError::auth(format!("{e:#}"))
}

/// 读一个槽位的 TokenData。
pub fn read_slot(cfg: &Path, account: &str) -> DtResult<Option<TokenData>> {
    let Some(s) = keychain::get(cfg, account).map_err(kc_err)? else {
        return Ok(None);
    };
    serde_json::from_str(&s)
        .map(Some)
        .map_err(|e| DtError::auth(format!("登录态 {account} 解析失败: {e}")))
}

fn write_slot(cfg: &Path, account: &str, t: &TokenData) -> DtResult<()> {
    let s = serde_json::to_string_pretty(t).map_err(|e| DtError::api(e.to_string()))?;
    keychain::set(cfg, account, &s).map_err(kc_err)
}

fn read_marker(cfg: &Path) -> Map<String, Value> {
    std::fs::read_to_string(cfg.join("token.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn write_marker(cfg: &Path, manual: bool) -> DtResult<()> {
    let mut m = Map::new();
    m.insert(
        "updated_at".into(),
        json!(Local::now().to_rfc3339_opts(SecondsFormat::Secs, false)),
    );
    if manual {
        m.insert("manual_token".into(), json!(true));
    }
    m.insert("revision".into(), json!(uuid::Uuid::new_v4().to_string()));
    let s = serde_json::to_string_pretty(&Value::Object(m)).unwrap();
    atomic_write(&cfg.join("token.json"), s.as_bytes())
}

/// 一次读取的结果：token + 来源 profile。
#[derive(Debug, Clone)]
pub struct LoadedToken {
    pub token: TokenData,
    pub profile: Option<Profile>,
    /// 是否来自 `--token` 手工写入的全局槽位。
    pub manual: bool,
}

/// 按 dws 的规则读取当前（或指定 selector 的）登录态（dws `token.go:620`）。
pub fn load_token(cfg: &Path, selector: Option<&str>) -> DtResult<LoadedToken> {
    let selector = selector.map(str::trim).filter(|s| !s.is_empty());
    if selector.is_none()
        && read_marker(cfg)
            .get("manual_token")
            .and_then(Value::as_bool)
            == Some(true)
    {
        if let Some(t) = read_slot(cfg, keychain::ACCOUNT_GLOBAL)? {
            if t.corp_id.trim().is_empty() {
                return Ok(LoadedToken {
                    token: t,
                    profile: None,
                    manual: true,
                });
            }
        }
    }
    let pf = ProfilesFile::load(cfg);
    let profile = match selector {
        Some(s) => Some(pf.resolve(s).ok_or_else(|| {
            DtError::not_logged_in(format!("找不到 profile {s:?}，先登录该组织"))
        })?),
        None => pf.current_selector().and_then(|s| pf.resolve(&s)),
    };
    let Some(profile) = profile else {
        if pf.version() >= PROFILES_VERSION {
            return Err(DtError::not_logged_in(
                "未登录：先执行 dingtalk-bot login（或 dws auth login）",
            ));
        }
        return match read_slot(cfg, keychain::ACCOUNT_GLOBAL)? {
            Some(t) => Ok(LoadedToken {
                token: t,
                profile: None,
                manual: false,
            }),
            None => Err(DtError::not_logged_in(
                "未登录：先执行 dingtalk-bot login（或 dws auth login）",
            )),
        };
    };

    let matches =
        |t: &TokenData| t.corp_id.trim() == profile.corp_id && t.user_id.trim() == profile.user_id;
    let mut found = if !profile.user_id.is_empty() {
        let id_acct = keychain::account_identity(&profile.corp_id, &profile.user_id);
        match read_slot(cfg, &id_acct)?.filter(|t| matches(t)) {
            Some(t) => Some(t),
            None => {
                read_slot(cfg, &keychain::account_corp(&profile.corp_id))?.filter(|t| matches(t))
            }
        }
    } else {
        read_slot(cfg, &keychain::account_corp(&profile.corp_id))?
            .filter(|t| t.user_id.trim().is_empty())
    };
    if found.is_none() && selector.is_none() {
        found = read_slot(cfg, keychain::ACCOUNT_GLOBAL)?.filter(|t| matches(t));
    }
    match found {
        Some(token) => Ok(LoadedToken {
            token,
            profile: Some(profile),
            manual: false,
        }),
        None => Err(DtError::not_logged_in(format!(
            "profile {} 的登录态不存在，先执行 dingtalk-bot login（或 dws auth login）",
            profile.selector()
        ))),
    }
}

/// 刷新后写回（调用方必须持有 [`DataLock`]）。只覆盖原本就属于这个身份的槽位。
pub fn publish_refreshed(cfg: &Path, loaded: &LoadedToken, t: &TokenData) -> DtResult<()> {
    let manual = loaded.manual;
    let Some(profile) = &loaded.profile else {
        write_slot(cfg, keychain::ACCOUNT_GLOBAL, t)?;
        return write_marker(cfg, manual);
    };
    let same =
        |x: &TokenData| x.corp_id.trim() == profile.corp_id && x.user_id.trim() == profile.user_id;
    if !profile.user_id.is_empty() {
        write_slot(
            cfg,
            &keychain::account_identity(&profile.corp_id, &profile.user_id),
            t,
        )?;
    }
    let mut pf = ProfilesFile::load(cfg);
    let corp_acct = keychain::account_corp(&profile.corp_id);
    let org_is_me =
        pf.org_current(&profile.corp_id).as_deref() == Some(profile.selector().as_str());
    let corp_slot = read_slot(cfg, &corp_acct).ok().flatten();
    if org_is_me || corp_slot.as_ref().is_none_or(same) {
        write_slot(cfg, &corp_acct, t)?;
    }
    let current_is_me = pf
        .current_selector()
        .and_then(|s| pf.resolve(&s))
        .is_some_and(|p| p.corp_id == profile.corp_id && p.user_id == profile.user_id);
    if current_is_me {
        write_slot(cfg, keychain::ACCOUNT_GLOBAL, t)?;
    }
    if pf.mark_active(&profile.corp_id, &profile.user_id) {
        pf.save(cfg)?;
    }
    write_marker(cfg, false)
}

/// 新登录写入并设为当前 profile（调用方必须持有 [`DataLock`]）。
pub fn publish_login(cfg: &Path, t: &TokenData) -> DtResult<()> {
    if t.corp_id.trim().is_empty() {
        write_slot(cfg, keychain::ACCOUNT_GLOBAL, t)?;
        return write_marker(cfg, true);
    }
    if !t.user_id.trim().is_empty() {
        write_slot(cfg, &keychain::account_identity(&t.corp_id, &t.user_id), t)?;
    }
    let mut pf = ProfilesFile::load(cfg);
    pf.upsert_current(t)?;
    pf.save(cfg)?;
    write_slot(cfg, &keychain::account_corp(&t.corp_id), t)?;
    write_slot(cfg, keychain::ACCOUNT_GLOBAL, t)?;
    write_marker(cfg, false)
}

/// 登出：删除当前 profile 的槽位并清空 currentProfile（不调用服务端吊销）。
pub fn logout(cfg: &Path, selector: Option<&str>) -> DtResult<Option<String>> {
    let _lock = DataLock::acquire(cfg)?;
    let loaded = match load_token(cfg, selector) {
        Ok(l) => l,
        Err(e) if e.kind == super::error::ErrorKind::NotLoggedIn => return Ok(None),
        Err(e) => return Err(e),
    };
    let t = &loaded.token;
    if !t.user_id.is_empty() {
        let _ = keychain::delete(cfg, &keychain::account_identity(&t.corp_id, &t.user_id));
    }
    if let Some(c) = read_slot(cfg, &keychain::account_corp(&t.corp_id))? {
        if c.user_id == t.user_id {
            let _ = keychain::delete(cfg, &keychain::account_corp(&t.corp_id));
        }
    }
    if let Some(g) = read_slot(cfg, keychain::ACCOUNT_GLOBAL)? {
        if g.corp_id == t.corp_id && g.user_id == t.user_id {
            let _ = keychain::delete(cfg, keychain::ACCOUNT_GLOBAL);
        }
    }
    let mut pf = ProfilesFile::load(cfg);
    let sel = t.selector();
    if pf.current_selector().as_deref() == Some(sel.as_str()) {
        pf.raw.remove("currentProfile");
    }
    if let Some(Value::Object(oc)) = pf.raw.get_mut("orgCurrentProfiles") {
        if oc.get(t.corp_id.trim()).and_then(Value::as_str) == Some(sel.as_str()) {
            oc.remove(t.corp_id.trim());
        }
    }
    if let Some(Value::Array(arr)) = pf.raw.get_mut("profiles") {
        arr.retain(|p| {
            !(p.get("corpId").and_then(Value::as_str).map(str::trim) == Some(t.corp_id.trim())
                && p.get("userId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    == t.user_id.trim())
        });
    }
    pf.save(cfg)?;
    write_marker(cfg, false)?;
    Ok(Some(sel))
}

/* ------------------------------------------------------------------ */
/* 授权 / 刷新接口                                                     */
/* ------------------------------------------------------------------ */

/// `/oauth2/getToken`、`/oauth2/refreshToken` 的响应（顶层字段）。
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokenResponse {
    #[serde(default)]
    access_token: String,
    #[serde(default)]
    refresh_token: String,
    #[serde(default)]
    persistent_code: String,
    #[serde(default)]
    expires_in: Value,
    #[serde(default)]
    corp_id: String,
    #[serde(default)]
    corp_name: String,
    #[serde(default, rename = "corp_name")]
    corp_name_snake: String,
    #[serde(default)]
    org_name: String,
    #[serde(default)]
    user_id: Value,
    #[serde(default)]
    user_name: String,
    #[serde(default)]
    error_code: Value,
    #[serde(default)]
    error_msg: String,
}

fn value_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

/// 把 token 接口响应合并进 TokenData（新签发时 `base` 为默认值）。
fn apply_token_response(base: &TokenData, body: &str) -> DtResult<TokenData> {
    let r: TokenResponse = serde_json::from_str(body)
        .map_err(|e| DtError::api(format!("token 接口响应不是 JSON: {e}")))?;
    let code = value_str(&r.error_code);
    if r.access_token.is_empty() {
        let msg = if r.error_msg.is_empty() {
            "token 接口没有返回 accessToken".to_string()
        } else {
            r.error_msg
        };
        let err = if code == "invalidParameter.authCode.notFound" {
            DtError::auth(format!("刷新令牌已失效，需要重新登录（{msg}）"))
        } else {
            DtError::auth(msg)
        };
        return Err(err.with_code(code));
    }
    let now = Utc::now();
    let mut expires_in = match &r.expires_in {
        Value::Number(n) => n.as_i64().unwrap_or(0),
        Value::String(s) => s.trim().parse().unwrap_or(0),
        _ => 0,
    };
    if expires_in <= 0 {
        expires_in = 7200;
    }
    let mut t = base.clone();
    t.access_token = r.access_token;
    t.refresh_token = r.refresh_token;
    if !r.persistent_code.is_empty() {
        t.persistent_code = r.persistent_code;
    }
    t.expires_at = go_time(now + chrono::Duration::seconds(expires_in));
    t.refresh_expires_at = go_time(now + chrono::Duration::days(REFRESH_TTL_DAYS));
    t.updated_at = go_time(now);
    if t.corp_id.is_empty() {
        t.corp_id = r.corp_id;
    }
    let corp_name = [r.corp_name, r.corp_name_snake, r.org_name]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or_default();
    if t.corp_name.is_empty() {
        t.corp_name = corp_name;
    }
    let uid = value_str(&r.user_id);
    if t.user_id.is_empty() {
        t.user_id = uid;
    }
    if t.user_name.is_empty() {
        t.user_name = r.user_name;
    }
    Ok(t)
}

pub(crate) fn auth_http() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(AUTH_HTTP_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("reqwest client")
}

async fn post_json(http: &reqwest::Client, url: &str, body: &Value) -> DtResult<String> {
    let resp = http
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .json(body)
        .send()
        .await?;
    let status = resp.status();
    let text = resp.text().await?;
    if !status.is_success() {
        let snippet: String = text.chars().take(300).collect();
        let err = DtError::api(format!("{url} 返回 HTTP {}: {snippet}", status.as_u16()))
            .with_status(status.as_u16());
        return Err(if status.as_u16() == 401 || status.as_u16() == 403 {
            DtError {
                kind: super::error::ErrorKind::Auth,
                ..err
            }
        } else {
            err
        });
    }
    Ok(text)
}

/// 用授权码换 token（MCP 托管模式，无 client secret）。
pub async fn exchange_auth_code(
    http: &reqwest::Client,
    mcp_base: &str,
    client_id: &str,
    auth_code: &str,
) -> DtResult<TokenData> {
    let body = post_json(
        http,
        &format!("{mcp_base}/oauth2/getToken"),
        &json!({ "clientId": client_id, "authCode": auth_code, "grantType": "authorization_code" }),
    )
    .await?;
    let base = TokenData {
        client_id: client_id.to_string(),
        source: "mcp".into(),
        ..Default::default()
    };
    apply_token_response(&base, &body)
}

/// 刷新（MCP 托管模式）。保留原 token 的 client_id / source / 身份字段。
pub async fn refresh_token_mcp(
    http: &reqwest::Client,
    cfg: &Path,
    t: &TokenData,
) -> DtResult<TokenData> {
    if !t.source.is_empty() && t.source != "mcp" {
        return Err(DtError::auth(format!(
            "这个登录态使用自建应用（source={}），dingtalk-bot 不保存 AppSecret，无法刷新；请用 dws 刷新或 dingtalk-bot login 重新登录",
            t.source
        )));
    }
    if t.client_id.is_empty() {
        return Err(DtError::auth("登录态缺少 client_id，无法刷新，请重新登录"));
    }
    let base = config::mcp_base(cfg, t.is_intl());
    let body = post_json(
        http,
        &format!("{base}/oauth2/refreshToken"),
        &json!({ "clientId": t.client_id, "refreshToken": t.refresh_token, "grantType": "refresh_token" }),
    )
    .await?;
    let mut nt = apply_token_response(t, &body)?;
    // 身份字段以原 token 为准
    nt.corp_id = t.corp_id.clone();
    nt.user_id = t.user_id.clone();
    if !t.user_name.is_empty() {
        nt.user_name = t.user_name.clone();
    }
    nt.client_id = t.client_id.clone();
    nt.source = t.source.clone();
    nt.login_region = t.login_region.clone();
    Ok(nt)
}

/* ------------------------------------------------------------------ */
/* Session：带缓存、自动刷新的 token 提供者                             */
/* ------------------------------------------------------------------ */

/// 当前登录用户的 access token 提供者。
///
/// - 内存缓存有效 token；临近过期时持 `.data.lock` 重新读一次（dws 可能已经刷新过），仍过期才刷新。
/// - 刷新结果按 dws 的格式写回，dws 和 dingtalk-bot 可以同时使用同一个登录态。
pub struct Session {
    cfg: PathBuf,
    selector: Option<String>,
    http: reqwest::Client,
    cached: tokio::sync::Mutex<Option<LoadedToken>>,
}

impl Session {
    pub fn new(cfg: PathBuf, selector: Option<String>) -> Session {
        Session {
            cfg,
            selector: selector.filter(|s| !s.trim().is_empty()),
            http: auth_http(),
            cached: tokio::sync::Mutex::new(None),
        }
    }

    pub fn config_dir(&self) -> &Path {
        &self.cfg
    }

    pub fn selector(&self) -> Option<&str> {
        self.selector.as_deref()
    }

    /// 返回有效的登录态（必要时刷新）。
    pub async fn token(&self) -> DtResult<TokenData> {
        let mut guard = self.cached.lock().await;
        if let Some(l) = guard.as_ref() {
            if l.token.access_valid() {
                return Ok(l.token.clone());
            }
        }
        let loaded = self.load().await?;
        if loaded.token.access_valid() {
            let t = loaded.token.clone();
            *guard = Some(loaded);
            return Ok(t);
        }
        let l = self.refresh_locked(None).await?;
        let t = l.token.clone();
        *guard = Some(l);
        Ok(t)
    }

    /// 服务端拒绝了 `rejected_access` 时调用：强制刷新一次。
    pub async fn force_refresh(&self, rejected_access: &str) -> DtResult<TokenData> {
        let mut guard = self.cached.lock().await;
        if let Some(l) = guard.as_ref() {
            if l.token.access_token != rejected_access && l.token.access_valid() {
                return Ok(l.token.clone());
            }
        }
        let l = self.refresh_locked(Some(rejected_access)).await?;
        let t = l.token.clone();
        *guard = Some(l);
        Ok(t)
    }

    /// 读一次存储（不刷新、不缓存）。
    pub async fn load(&self) -> DtResult<LoadedToken> {
        let cfg = self.cfg.clone();
        let sel = self.selector.clone();
        tokio::task::spawn_blocking(move || load_token(&cfg, sel.as_deref()))
            .await
            .map_err(|e| DtError::api(e.to_string()))?
    }

    /// 刷新放在独立任务里跑：服务端一旦轮换 refresh token，旧的就作废了，
    /// 调用方 future 被取消（如外层 `timeout`）也必须把新 token 写回存储。
    async fn refresh_locked(&self, rejected: Option<&str>) -> DtResult<LoadedToken> {
        let job = RefreshJob {
            cfg: self.cfg.clone(),
            selector: self.selector.clone(),
            http: self.http.clone(),
            rejected: rejected.map(str::to_string),
        };
        tokio::spawn(job.run())
            .await
            .map_err(|e| DtError::api(format!("刷新任务异常退出: {e}")))?
    }
}

struct RefreshJob {
    cfg: PathBuf,
    selector: Option<String>,
    http: reqwest::Client,
    rejected: Option<String>,
}

impl RefreshJob {
    async fn run(self) -> DtResult<LoadedToken> {
        let _lock = DataLock::acquire_async(self.cfg.clone()).await?;
        // 拿到锁后重读：另一个进程（dws）可能刚刷新过
        let cfg = self.cfg.clone();
        let sel = self.selector.clone();
        let loaded = tokio::task::spawn_blocking(move || load_token(&cfg, sel.as_deref()))
            .await
            .map_err(|e| DtError::api(e.to_string()))??;
        let rejected = self.rejected.as_deref();
        let usable =
            loaded.token.access_valid() && rejected.is_none_or(|r| r != loaded.token.access_token);
        if usable {
            return Ok(loaded);
        }
        if !loaded.token.refresh_valid() {
            return Err(DtError::auth(
                "登录已过期（refresh token 失效），请重新执行 dingtalk-bot login",
            ));
        }
        let mut result = refresh_token_mcp(&self.http, &self.cfg, &loaded.token).await;
        if let Err(e) = &result {
            // dws 的兜底：组织镜像槽位里的 refresh token 不同则再试一次
            if e.code.as_deref() == Some("invalidParameter.authCode.notFound") {
                if let Ok(Some(mirror)) =
                    read_slot(&self.cfg, &keychain::account_corp(&loaded.token.corp_id))
                {
                    if mirror.user_id == loaded.token.user_id
                        && mirror.refresh_token != loaded.token.refresh_token
                        && mirror.refresh_valid()
                    {
                        let mut alt = loaded.token.clone();
                        alt.refresh_token = mirror.refresh_token;
                        result = refresh_token_mcp(&self.http, &self.cfg, &alt).await;
                    }
                }
            }
        }
        let nt = result?;
        // 旧 refresh token 已作废：写回失败时重试，仍失败也返回新 token，
        // 至少保证本进程在 access token 有效期内可用。
        let mut last_err = None;
        for attempt in 0..3u64 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(200 * attempt)).await;
            }
            let cfg = self.cfg.clone();
            let l2 = loaded.clone();
            let nt2 = nt.clone();
            match tokio::task::spawn_blocking(move || publish_refreshed(&cfg, &l2, &nt2)).await {
                Ok(Ok(())) => {
                    last_err = None;
                    break;
                }
                Ok(Err(e)) => last_err = Some(e.to_string()),
                Err(e) => last_err = Some(e.to_string()),
            }
        }
        if let Some(e) = last_err {
            eprintln!("[auth:warn] 新 token 写回存储失败，仅保存在内存中（重启后需重新登录）: {e}");
        }
        Ok(LoadedToken {
            token: nt,
            ..loaded
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_json_roundtrip_keeps_unknown_fields_and_go_shape() {
        let src = r#"{
  "access_token": "a",
  "refresh_token": "r",
  "persistent_code": "",
  "expires_at": "2099-01-01T00:00:00+08:00",
  "refresh_expires_at": "2099-02-01T00:00:00+08:00",
  "corp_id": "ding1",
  "user_id": "u1",
  "client_id": "cid",
  "source": "mcp",
  "future_field": 7
}"#;
        let t: TokenData = serde_json::from_str(src).unwrap();
        assert!(t.access_valid());
        assert!(t.refresh_valid());
        assert_eq!(t.selector(), "ding1:u1");
        let out = serde_json::to_value(&t).unwrap();
        assert_eq!(out["future_field"], 7);
        assert!(out.get("user_name").is_none());
        assert_eq!(out["persistent_code"], "");
        assert!(out.get("mcp_client_secret_required").is_none());
    }

    #[test]
    fn expired_access() {
        let t = TokenData {
            access_token: "a".into(),
            expires_at: go_time(Utc::now() + chrono::Duration::minutes(3)),
            ..Default::default()
        };
        assert!(!t.access_valid());
        assert!(!TokenData::default().refresh_valid());
    }

    #[test]
    fn token_response_merge() {
        let base = TokenData {
            client_id: "c".into(),
            source: "mcp".into(),
            ..Default::default()
        };
        let t = apply_token_response(
            &base,
            r#"{"accessToken":"A","refreshToken":"R","expiresIn":7200,"corpId":"ding","orgName":"Org","userId":"007","userName":"张三"}"#,
        )
        .unwrap();
        assert_eq!(t.access_token, "A");
        assert_eq!(t.corp_name, "Org");
        assert_eq!(t.user_id, "007");
        assert!(t.access_valid());
        let e = apply_token_response(
            &base,
            r#"{"errorCode":"invalidParameter.authCode.notFound","errorMsg":"x"}"#,
        )
        .unwrap_err();
        assert_eq!(
            e.code.as_deref(),
            Some("invalidParameter.authCode.notFound")
        );
    }

    #[test]
    fn profile_resolution() {
        let pf = ProfilesFile {
            raw: serde_json::from_str::<Value>(
                r#"{"version":2,"currentProfile":"c1:u1",
                "orgCurrentProfiles":{"c1":"c1:u2"},
                "profiles":[
                  {"name":"A","corpId":"c1","corpName":"甲公司","userId":"u1","userName":"张三"},
                  {"name":"B","corpId":"c1","corpName":"甲公司","userId":"u2","userName":"李四"},
                  {"name":"C","corpId":"c2","userId":"u9"}
                ]}"#,
            )
            .unwrap()
            .as_object()
            .unwrap()
            .clone(),
        };
        assert_eq!(pf.resolve("c1:u1").unwrap().user_id, "u1");
        assert_eq!(pf.resolve("甲公司:李四").unwrap().user_id, "u2");
        assert_eq!(pf.resolve("c1").unwrap().user_id, "u2");
        assert_eq!(pf.resolve("c2").unwrap().user_id, "u9");
        assert_eq!(pf.resolve("C").unwrap().corp_id, "c2");
        assert!(pf.resolve("nope").is_none());
    }

    #[test]
    fn upsert_sets_current() {
        let mut pf = ProfilesFile { raw: Map::new() };
        let t = TokenData {
            corp_id: "c1".into(),
            user_id: "u1".into(),
            corp_name: "Org".into(),
            ..Default::default()
        };
        pf.upsert_current(&t).unwrap();
        assert_eq!(pf.current_selector().as_deref(), Some("c1:u1"));
        assert_eq!(pf.version(), 2);
        assert_eq!(pf.profiles()[0].name, "Org");
        assert_eq!(pf.resolve("c1").unwrap().user_id, "u1");
    }
}
