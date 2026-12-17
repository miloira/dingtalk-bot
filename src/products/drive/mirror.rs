//! dws `drive status` / `pull` / `push` / `sync`（`internal/helpers/drive_status.go`、`drive_pull.go`、
//! `drive_push.go`、`drive_sync.go`）：本地文件夹与钉盘文件夹比较、拉取、推送、双向同步。
//!
//! 与 dws 的差异：本地文件夹必须位于 `options().cwd` 内（相对路径，dws 要求绝对路径）；路径等价判断只做
//! 小写折叠（无 Unicode NFC 归一化）；`on_conflict=ask` 的交互式选择不移植；不做 dws 的目录句柄固定（os.Root）。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use md5::{Digest, Md5};
use serde_json::{json, Map, Value};

use super::common::*;
use super::transfer::{self, DriveUpload};
use crate::bot::{ApiResult, WriteMeta};
use crate::dingtalk::files;
use crate::dingtalk::{DtError, DtResult};

/// 镜像同步时同时传输的文件数。
const MIRROR_CONCURRENCY: usize = 4;
/// 单个远端目录最多翻这么多页（每页 50 项）。
const REMOTE_TREE_MAX_PAGES: usize = 2000;

/// `drive status`
#[derive(Debug, Clone, Default)]
pub struct DriveStatusOptions {
    /// 工作目录内的本地文件夹（相对路径，必填）
    pub local_folder: String,
    /// 钉盘文件夹 ID（dentryUuid，必填）
    pub remote_folder: String,
    /// 钉盘空间 ID，不传则「我的文件」
    pub space_id: Option<String>,
    /// 只比较 modified_time，不算 MD5
    pub quick: bool,
}

/// `drive pull` / `drive push`
#[derive(Debug, Clone, Default)]
pub struct DriveMirrorOptions {
    /// 工作目录内的本地文件夹（相对路径，必填；pull 时不存在会创建）
    pub local_folder: String,
    /// 钉盘文件夹 ID（dentryUuid，必填）
    pub remote_folder: String,
    pub space_id: Option<String>,
    /// 目标已存在时：skip（默认）| smart（按修改时间增量）| overwrite
    pub if_exists: Option<String>,
}

/// `drive sync`
#[derive(Debug, Clone, Default)]
pub struct DriveSyncOptions {
    /// 工作目录内的本地文件夹（相对路径，必填）
    pub local_folder: String,
    /// 钉盘文件夹 ID（dentryUuid，必填）
    pub remote_folder: String,
    pub space_id: Option<String>,
    /// 两侧都变更时：skip（默认）| remote-wins | local-wins | keep-both（`ask` 交互式不支持）
    pub on_conflict: Option<String>,
    /// 只比较 modified_time，不算 MD5
    pub quick: bool,
}

#[derive(Debug, Clone)]
struct RemoteFile {
    id: String,
    hash: String,
    mtime: Option<i64>,
}

#[derive(Debug, Clone)]
struct LocalEntry {
    rel: String,
    abs: PathBuf,
    size: u64,
    mtime: i64,
}

fn mtime_ms(md: &std::fs::Metadata) -> i64 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn io(what: &str, e: impl std::fmt::Display) -> DtError {
    DtError::validation(format!("{what}: {e}"))
}

/// dws `isSafeRemoteSegment`（Windows 下另拒绝保留名、尾随点 / 空格与 `<>:"|?*`）。
fn safe_segment(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." {
        return false;
    }
    if name.bytes().any(|b| b <= 0x1f || b == 0x7f) || name.contains(['/', '\\']) {
        return false;
    }
    !cfg!(windows) || files::safe_filename(name) == name
}

fn split_rel(rel: &str) -> (&str, &str) {
    match rel.rfind('/') {
        Some(i) => (&rel[..i], &rel[i + 1..]),
        None => ("", rel),
    }
}

fn md5_b64(p: &Path) -> DtResult<String> {
    let mut f = std::fs::File::open(p).map_err(|e| io("打开文件失败", e))?;
    let mut h = Md5::new();
    std::io::copy(&mut f, &mut h).map_err(|e| io("读取文件失败", e))?;
    Ok(base64::engine::general_purpose::STANDARD.encode(h.finalize()))
}

/// 本地根：工作目录内、真实目录（不能是符号链接）。返回绝对路径。
fn local_root(cwd: &Path, raw: &str, create: bool) -> DtResult<PathBuf> {
    if raw.trim().is_empty() {
        return Err(verr("flag --local-folder is required"));
    }
    let abs = files::safe_input_path(cwd, raw)?;
    match std::fs::symlink_metadata(&abs) {
        Ok(m) if m.file_type().is_symlink() => Err(verr(format!(
            "本地根目录 {raw:?} 是符号链接，请传入真实目录路径"
        ))),
        Ok(m) if !m.is_dir() => Err(verr(format!("本地根目录 {raw:?} 不是目录"))),
        Ok(_) => Ok(abs),
        Err(_) if create => Ok(abs),
        Err(e) => Err(io("读取本地根目录身份失败", e)),
    }
}

/// 本地遍历：不跟随符号链接，只收常规文件；返回 (目录, 文件)，按相对路径排序。
fn walk_local(root: &Path) -> DtResult<(Vec<String>, Vec<LocalEntry>)> {
    fn rec(
        root: &Path,
        dir: &Path,
        dirs: &mut Vec<String>,
        files: &mut Vec<LocalEntry>,
    ) -> DtResult<()> {
        let rd = std::fs::read_dir(dir).map_err(|e| io("扫描本地目录失败", e))?;
        for ent in rd {
            let ent = ent.map_err(|e| io("扫描本地目录失败", e))?;
            let p = ent.path();
            let md = std::fs::symlink_metadata(&p).map_err(|e| io("扫描本地目录失败", e))?;
            let rel = p
                .strip_prefix(root)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            if md.file_type().is_symlink() {
                continue;
            }
            if md.is_dir() {
                dirs.push(rel);
                rec(root, &p, dirs, files)?;
            } else if md.is_file() {
                files.push(LocalEntry {
                    rel,
                    abs: p,
                    size: md.len(),
                    mtime: mtime_ms(&md),
                });
            }
        }
        Ok(())
    }
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    if root.is_dir() {
        rec(root, root, &mut dirs, &mut files)?;
    }
    dirs.sort();
    files.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok((dirs, files))
}

/// dws `parseDriveList`：严格要求 `result` 为 `{items:[...]}` 或数组，每项有 type。
fn parse_list(v: &Value) -> DtResult<(Vec<Value>, String)> {
    let bad = |m: &str| DtError::api(format!("解析 list_files 返回失败: {m}"));
    let Some(result) = v.get("result") else {
        return Err(bad("缺少 result"));
    };
    let (items, next) = match result {
        Value::Null => return Err(bad("result 为 null")),
        Value::Object(o) => {
            let items = match o.get("items") {
                None | Some(Value::Null) => return Err(bad("result 缺少 items")),
                Some(Value::Array(a)) => a.clone(),
                Some(_) => return Err(bad("result.items 不是数组")),
            };
            let next = o
                .get("nextToken")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if o.get("hasMore").and_then(Value::as_bool) == Some(true) && next.is_empty() {
                return Err(bad("hasMore=true 但 nextToken 为空，远端清单可能被截断"));
            }
            (items, next)
        }
        Value::Array(a) => (a.clone(), String::new()),
        _ => return Err(bad("result 既不是 {items:[]} 也不是数组")),
    };
    for (i, it) in items.iter().enumerate() {
        if it
            .get("type")
            .and_then(Value::as_str)
            .is_none_or(|s| s.trim().is_empty())
        {
            return Err(bad(&format!("result.items[{i}] 缺少有效 type")));
        }
    }
    Ok((items, next))
}

fn s_of(v: &Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|k| v.get(*k).and_then(Value::as_str).filter(|s| !s.is_empty()))
        .unwrap_or_default()
        .to_string()
}

/// 远端树：(文件, 目录 rel→id，`""` 为根)。
struct Remote {
    files: BTreeMap<String, RemoteFile>,
    folders: BTreeMap<String, String>,
}

/// dws `mirrorPathKey`（只做小写折叠）。
fn path_key(rel: &str) -> String {
    rel.split('/')
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join("/")
}

/// dws `buildMirrorPreflight`：本地非法名称 + 大小写等价 / 类型歧义路径。
fn mirror_preflight(
    local_dirs: &[String],
    local_files: &[LocalEntry],
    remote: &Remote,
) -> BTreeMap<String, String> {
    type Claims = HashMap<String, BTreeSet<(String, &'static str)>>;
    let mut local: Claims = HashMap::new();
    let mut rem: Claims = HashMap::new();
    let mut failures = BTreeMap::new();
    fn add(index: &mut Claims, rel: &str, kind: &'static str) {
        let parts: Vec<&str> = rel.split('/').collect();
        for i in 0..parts.len() {
            let k = if i == parts.len() - 1 { kind } else { "目录" };
            let claim = parts[..=i].join("/");
            index
                .entry(path_key(&claim))
                .or_default()
                .insert((claim, k));
        }
    }
    let mut add_local = |rel: &str, kind: &'static str, failures: &mut BTreeMap<String, String>| {
        if let Some(seg) = rel.split('/').find(|s| !safe_segment(s)) {
            failures.insert(
                rel.to_string(),
                format!("本地路径 {rel:?} 含无法安全映射到远端的名称段 {seg:?}，已中止镜像"),
            );
        }
        add(&mut local, rel, kind);
    };
    for d in local_dirs {
        add_local(d, "目录", &mut failures);
    }
    for f in local_files {
        add_local(&f.rel, "文件", &mut failures);
    }
    for rel in remote.folders.keys().filter(|r| !r.is_empty()) {
        add(&mut rem, rel, "目录");
    }
    for rel in remote.files.keys() {
        add(&mut rem, rel, "文件");
    }
    let keys: BTreeSet<String> = local.keys().chain(rem.keys()).cloned().collect();
    for k in keys {
        let mut claims: BTreeSet<(String, &str)> = BTreeSet::new();
        claims.extend(local.get(&k).into_iter().flatten().cloned());
        claims.extend(rem.get(&k).into_iter().flatten().cloned());
        if claims.len() <= 1 {
            continue;
        }
        for (rel, kind) in claims {
            failures.insert(
                rel.clone(),
                format!("{kind}路径 {rel:?} 在镜像规则下存在大小写/Unicode NFC 等价路径拼写或类型歧义，已中止镜像"),
            );
        }
    }
    failures
}

fn failure_for(rel: &str, pre: &BTreeMap<String, String>) -> Option<String> {
    let mut r = rel;
    while !r.is_empty() {
        if let Some(m) = pre.get(r) {
            return Some(m.clone());
        }
        r = split_rel(r).0;
    }
    None
}

/// dws `addPinnedLocalTargetPreflightFailures`：本地祖先必须是目录、目标必须是常规文件。
fn local_target_failures(root: &Path, remote: &Remote, failures: &mut BTreeMap<String, String>) {
    for rel in remote.files.keys() {
        if failure_for(rel, failures).is_some() {
            continue;
        }
        let parts: Vec<&str> = rel.split('/').collect();
        let mut p = root.to_path_buf();
        for (i, seg) in parts.iter().enumerate() {
            p.push(seg);
            let Ok(md) = std::fs::symlink_metadata(&p) else {
                break;
            };
            if i < parts.len() - 1 {
                if !md.is_dir() || md.file_type().is_symlink() {
                    failures.insert(
                        rel.clone(),
                        format!(
                            "本地目标 {rel:?} 的祖先 {:?} 已存在且不是目录，已拒绝镜像",
                            parts[..=i].join("/")
                        ),
                    );
                    break;
                }
            } else if !md.is_file() || md.file_type().is_symlink() {
                failures.insert(
                    rel.clone(),
                    format!("本地目标 {rel:?} 已存在且不是常规文件，已拒绝覆盖"),
                );
            }
        }
    }
}

/// [`judge`] 的异步版本：需要算 MD5 时放到阻塞线程池，不占 tokio 工作线程。
async fn judge_async(local: &LocalEntry, rf: &RemoteFile, quick: bool) -> DtResult<&'static str> {
    if quick || rf.hash.is_empty() {
        return judge(local, rf, quick);
    }
    let (l, r) = (local.clone(), rf.clone());
    tokio::task::spawn_blocking(move || judge(&l, &r, quick))
        .await
        .map_err(|e| DtError::api(format!("计算 MD5 时出错: {e}")))?
}

fn judge(local: &LocalEntry, rf: &RemoteFile, quick: bool) -> DtResult<&'static str> {
    if quick {
        return Ok(if rf.mtime == Some(local.mtime) {
            "unchanged"
        } else {
            "modified"
        });
    }
    if rf.hash.is_empty() {
        return Ok("unknown");
    }
    let h = md5_b64(&local.abs).map_err(|e| DtError {
        message: format!("计算 {} 的 MD5 失败: {}", local.rel, e.message),
        ..e
    })?;
    Ok(if h == rf.hash {
        "unchanged"
    } else {
        "modified"
    })
}

fn entries(v: &[String]) -> Value {
    json!(v
        .iter()
        .map(|r| json!({ "rel_path": r }))
        .collect::<Vec<_>>())
}

fn validate_mode(v: &Option<String>, allowed: &[&str], flag: &str, def: &str) -> DtResult<String> {
    let m = some(v).unwrap_or_else(|| def.to_string());
    if !allowed.contains(&m.as_str()) {
        return Err(verr(format!(
            "--{flag} 取值非法: {m}（可选 {}）",
            allowed.join("|")
        )));
    }
    Ok(m)
}

fn set_mtime(p: &Path, ms: i64) {
    if ms <= 0 {
        return;
    }
    if let Ok(f) = std::fs::File::options().write(true).open(p) {
        let _ = f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_millis(ms as u64));
    }
}

/// 结果 + 失败数 → ApiResult（失败时 ok=false，data 仍为完整结果）。
fn mirror_result(op: &str, data: Value, failed: i64, what: &str) -> ApiResult {
    if failed > 0 {
        return finish(
            op,
            Err(Fail::with(
                DtError::api(format!(
                    "{what}: {failed} {}(s) failed",
                    if what == "drive sync" { "item" } else { "file" }
                ))
                .with_code("partial_failure"),
                data,
            )),
        );
    }
    finish(op, Ok(data))
}

impl crate::products::DriveApi<'_> {
    /// dws `walkRemoteForPush` / `walkRemoteDir`：递归 `drive/list_files`（每页 50，最多 64 层）。
    async fn remote_tree(&self, space: &str, root: &str) -> DtResult<Remote> {
        let mut r = Remote {
            files: BTreeMap::new(),
            folders: BTreeMap::from([(String::new(), root.to_string())]),
        };
        let mut occupied: HashMap<String, &'static str> = HashMap::new();
        let mut stack = vec![(root.to_string(), String::new(), 0usize)];
        let mut visited: BTreeSet<String> = stack.iter().map(|(id, _, _)| id.clone()).collect();
        while let Some((parent, base, depth)) = stack.pop() {
            if depth > 64 {
                return Err(DtError::api(
                    "drive 目录层级超过 64 层，疑似循环引用，已中止",
                ));
            }
            let mut token = String::new();
            let mut seen = BTreeSet::new();
            let mut pages = 0usize;
            let mut empty_pages = 0usize;
            loop {
                pages += 1;
                if pages > REMOTE_TREE_MAX_PAGES {
                    return Err(DtError::api(format!(
                        "远端目录 {base:?} 分页超过 {REMOTE_TREE_MAX_PAGES} 页，已中止"
                    )));
                }
                let mut a = json!({ "maxResults": 50 });
                if !space.is_empty() {
                    a["spaceId"] = json!(space);
                }
                if !parent.is_empty() {
                    a["parentId"] = json!(parent);
                }
                if !token.is_empty() {
                    a["nextToken"] = json!(token);
                }
                let d = self.caller().call("drive", "list_files", a).await?;
                let (items, next) = parse_list(&d)?;
                // 服务端一直给新 token 却不给内容时停止，避免无限翻页
                empty_pages = if items.is_empty() { empty_pages + 1 } else { 0 };
                if empty_pages > 3 {
                    return Err(DtError::api(format!(
                        "远端目录 {base:?} 连续多页为空但仍返回分页 token，疑似分页循环，已中止"
                    )));
                }
                for it in items {
                    let ty = it["type"].as_str().unwrap_or_default().to_uppercase();
                    let kind = match ty.as_str() {
                        "FOLDER" => "目录",
                        "FILE" => "文件",
                        _ => continue,
                    };
                    let name = it.get("name").and_then(Value::as_str).unwrap_or_default();
                    if !safe_segment(name) {
                        return Err(DtError::api(format!("远端{kind}名称 {name:?} 无法安全映射到本地路径（父路径 {base:?}），已中止")));
                    }
                    let rel = if base.is_empty() {
                        name.to_string()
                    } else {
                        format!("{base}/{name}")
                    };
                    if let Some(prev) = occupied.insert(rel.clone(), kind) {
                        return Err(DtError::api(format!("检测到重复远端路径 {rel:?}（已有{prev}，重复{kind}），无法构建确定性镜像")));
                    }
                    let id = s_of(&it, &["fileId", "dentryUuid", "dentryId", "id", "nodeId"]);
                    if kind == "目录" {
                        if id.is_empty() {
                            return Err(DtError::api(format!(
                                "远端目录 {rel:?} 缺少目录 ID，已中止递归"
                            )));
                        }
                        // 同一目录 ID 出现两次即循环引用，立即中止（不必等递归到 64 层，每层都翻完整页）
                        if !visited.insert(id.clone()) {
                            return Err(DtError::api(format!(
                                "远端目录 {rel:?} 的 ID 已出现过，疑似循环引用，已中止"
                            )));
                        }
                        r.folders.insert(rel.clone(), id.clone());
                        stack.push((id, rel, depth + 1));
                    } else {
                        if id.is_empty() {
                            return Err(DtError::api(format!(
                                "远端文件 {rel:?} 缺少文件 ID，已中止遍历"
                            )));
                        }
                        r.files.insert(
                            rel,
                            RemoteFile {
                                id,
                                hash: s_of(&it, &["md5"]),
                                mtime: super::leaf::modified_millis(&it),
                            },
                        );
                    }
                }
                if next.is_empty() {
                    break;
                }
                if !seen.insert(next.clone()) {
                    return Err(DtError::api(format!(
                        "远端目录 {base:?} 的分页 token 重复，疑似分页循环，已中止"
                    )));
                }
                token = next;
            }
        }
        Ok(r)
    }

    /// 比较本地文件夹与钉盘文件夹（dws `drive status`）。只读。
    /// 返回 `{detection: exact|quick, new_local, new_remote, modified, unchanged, unknown}`（每项 `{rel_path}`）；
    /// exact 模式比较 MD5，远端没有 md5 归入 unknown。
    pub async fn compare_folder(&self, o: DriveStatusOptions) -> ApiResult {
        const OP: &str = "drive/list_files";
        let r = async {
            let remote_id = required(&o.remote_folder, "remote-folder")?;
            let root = local_root(&self.options().cwd, &o.local_folder, false)?;
            let (_, local) = walk_local(&root)?;
            let remote = self
                .remote_tree(&some(&o.space_id).unwrap_or_default(), &remote_id)
                .await?;
            let (mut nl, mut nr, mut m, mut u, mut k) = (vec![], vec![], vec![], vec![], vec![]);
            let local_set: BTreeSet<&str> = local.iter().map(|l| l.rel.as_str()).collect();
            for l in &local {
                match remote.files.get(&l.rel) {
                    None => nl.push(l.rel.clone()),
                    Some(rf) => match judge_async(l, rf, o.quick).await? {
                        "unchanged" => u.push(l.rel.clone()),
                        "unknown" => k.push(l.rel.clone()),
                        _ => m.push(l.rel.clone()),
                    },
                }
            }
            for rel in remote.files.keys() {
                if !local_set.contains(rel.as_str()) {
                    nr.push(rel.clone());
                }
            }
            Ok::<Value, Fail>(
                json!({ "detection": if o.quick { "quick" } else { "exact" },
                "new_local": entries(&nl), "new_remote": entries(&nr), "modified": entries(&m),
                "unchanged": entries(&u), "unknown": entries(&k) }),
            )
        }
        .await;
        finish(OP, r)
    }

    /// 下载一个远端文件到本地根下的 `rel`（已存在时由 `overwrite` 决定）。返回 Ok(true)=已下载。
    async fn pull_file(
        &self,
        space: &str,
        rf: &RemoteFile,
        root: &Path,
        rel: &str,
        if_exists: &str,
    ) -> DtResult<bool> {
        let dest = root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        let existing = match std::fs::symlink_metadata(&dest) {
            Ok(m) if !m.is_file() || m.file_type().is_symlink() => {
                return Err(verr(format!(
                    "本地目标 {rel:?} 已存在且不是常规文件，已拒绝覆盖"
                )))
            }
            Ok(m) => Some(m),
            Err(_) => None,
        };
        if let Some(m) = &existing {
            match if_exists {
                "skip" => return Ok(false),
                "smart" if rf.mtime.is_some_and(|t| mtime_ms(m) >= t) => return Ok(false),
                _ => {}
            }
        }
        // 父目录逐级创建，拒绝符号链接与非目录
        let mut cur = root.to_path_buf();
        let parts: Vec<&str> = rel.split('/').collect();
        for seg in &parts[..parts.len() - 1] {
            cur.push(seg);
            match std::fs::symlink_metadata(&cur) {
                Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
                    return Err(verr(format!(
                        "本地目标目录 {:?} 已存在且不是可固定的真实目录，已拒绝镜像",
                        cur.display()
                    )))
                }
                Ok(_) => {}
                Err(_) => match std::fs::create_dir(&cur) {
                    Ok(()) => {}
                    // 并发拉取时另一个任务可能刚建好同一目录：确认它是真实目录即可
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        match std::fs::symlink_metadata(&cur) {
                            Ok(m) if m.is_dir() && !m.file_type().is_symlink() => {}
                            _ => return Err(io("创建本地目录失败", e)),
                        }
                    }
                    Err(e) => return Err(io("创建本地目录失败", e)),
                },
            }
        }
        let mut a = json!({ "fileId": rf.id });
        if !space.is_empty() {
            a["spaceId"] = json!(space);
        }
        let d = self.caller().call("drive", "download_file", a).await?;
        let (info, _) = transfer::parse_download(&d, "drive/download_file")?;
        let overwrite = existing.is_some();
        match files::download_atomically(&info, &dest, overwrite).await {
            Ok(_) => {}
            Err(e)
                if !overwrite
                    && e.kind == crate::dingtalk::ErrorKind::Validation
                    && dest.exists() =>
            {
                return Ok(false)
            }
            Err(e) => return Err(e),
        }
        if let Some(t) = rf.mtime {
            set_mtime(&dest, t);
        }
        Ok(true)
    }

    /// 把钉盘文件夹拉取到本地（dws `drive pull`）。`if_exists`：skip（默认）| smart | overwrite。
    /// 返回 `{summary: {downloaded, skipped, failed}, items: [{rel_path, action, error?}]}`；有失败时 `ok=false`。
    /// dry_run 时只读远端并返回 `{dry_run, executed:false, preview_kind:plan, operation, if_exists, plan}`。
    pub async fn pull_folder(&self, o: DriveMirrorOptions) -> ApiResult {
        const OP: &str = "drive/download_file";
        let pre = async {
            let mode = validate_mode(
                &o.if_exists,
                &["overwrite", "smart", "skip"],
                "if-exists",
                "skip",
            )?;
            let remote_id = required(&o.remote_folder, "remote-folder")?;
            let root = local_root(&self.options().cwd, &o.local_folder, true)?;
            let remote = self
                .remote_tree(&some(&o.space_id).unwrap_or_default(), &remote_id)
                .await?;
            Ok::<_, DtError>((mode, root, remote))
        }
        .await;
        let (mode, root, remote) = match pre {
            Ok(x) => x,
            Err(e) => return finish(OP, Err(e.into())),
        };
        let space = some(&o.space_id).unwrap_or_default();
        let mut preflight = mirror_preflight(&[], &[], &remote);
        local_target_failures(&root, &remote, &mut preflight);
        let rels: Vec<&String> = remote.files.keys().collect();
        let fail_all = |preflight: &BTreeMap<String, String>| {
            let items: Vec<Value> = rels
                .iter()
                .map(|r| json!({ "rel_path": r, "action": "failed",
                    "error": failure_for(r, preflight).unwrap_or_else(|| "另一镜像条目未通过预检，整批拉取已中止".into()) }))
                .collect();
            json!({ "summary": { "downloaded": 0, "skipped": 0, "failed": items.len() }, "items": items })
        };
        if self.options().dry_run {
            let plan = if !preflight.is_empty() {
                fail_all(&preflight)
            } else {
                let (mut dl, mut sk) = (0, 0);
                let items: Vec<Value> = rels
                    .iter()
                    .map(|r| {
                        let p = root.join(r.as_str());
                        let local = std::fs::metadata(&p).ok().filter(|m| m.is_file());
                        let skip = match (&local, mode.as_str()) {
                            (Some(_), "skip") => true,
                            (Some(m), "smart") => remote.files[*r].mtime.is_some_and(|t| mtime_ms(m) >= t),
                            _ => false,
                        };
                        if skip { sk += 1 } else { dl += 1 }
                        json!({ "rel_path": r, "action": if skip { "skipped" } else { "downloaded" } })
                    })
                    .collect();
                json!({ "summary": { "downloaded": dl, "skipped": sk, "failed": 0 }, "items": items })
            };
            return ApiResult {
                ok: true,
                dry_run: true,
                tool: Some(OP.into()),
                data: Some(
                    json!({ "dry_run": true, "executed": false, "preview_kind": "plan",
                    "operation": "drive pull", "if_exists": mode, "plan": plan }),
                ),
                ..Default::default()
            };
        }
        if !preflight.is_empty() {
            let d = fail_all(&preflight);
            let n = d["summary"]["failed"].as_i64().unwrap_or(0);
            return mirror_result(OP, d, n, "drive pull");
        }
        if let Err(e) = std::fs::create_dir_all(&root) {
            return finish(OP, Err(io("创建本地目录失败", e).into()));
        }
        let (mut dl, mut sk, mut fl) = (0, 0, 0);
        let mut items = Vec::new();
        // 各文件互不依赖、失败只计数：有界并发下载，按原顺序汇总
        let results: Vec<DtResult<bool>> = futures_util::StreamExt::collect(futures_util::StreamExt::buffered(
            futures_util::stream::iter(
                rels.iter()
                    .map(|rel| self.pull_file(&space, &remote.files[*rel], &root, rel, &mode)),
            ),
            MIRROR_CONCURRENCY,
        ))
        .await;
        for (rel, res) in rels.iter().zip(results) {
            match res {
                Ok(true) => {
                    dl += 1;
                    items.push(json!({ "rel_path": rel, "action": "downloaded" }));
                }
                Ok(false) => {
                    sk += 1;
                    items.push(json!({ "rel_path": rel, "action": "skipped" }));
                }
                Err(e) => {
                    fl += 1;
                    items.push(json!({ "rel_path": rel, "action": "failed", "error": e.message }));
                }
            }
        }
        mirror_result(
            OP,
            json!({ "summary": { "downloaded": dl, "skipped": sk, "failed": fl }, "items": items }),
            fl,
            "drive pull",
        )
    }

    async fn push_create_folder(&self, space: &str, parent: &str, name: &str) -> DtResult<String> {
        let mut a = json!({ "name": name });
        if !space.is_empty() {
            a["spaceId"] = json!(space);
        }
        if !parent.is_empty() {
            a["parentId"] = json!(parent);
        }
        let r = self
            .write(
                WriteMeta::new("driveMirrorMkdir").to(a.clone()),
                "drive",
                "create_folder",
                Ok(a),
            )
            .await;
        if !r.ok {
            return Err(DtError::api(r.error.unwrap_or_default()));
        }
        let d = unwrap_result(r.data.as_ref().unwrap_or(&Value::Null));
        Ok(first_string(
            &d,
            &["fileId", "dentryUuid", "dentryId", "id", "nodeId"],
        ))
    }

    async fn push_upload(
        &self,
        space: &str,
        parent: &str,
        overwrite: &str,
        name: &str,
        l: &LocalEntry,
    ) -> DtResult<()> {
        let f = files::local_file_meta(&l.abs)?;
        let md = std::fs::metadata(&l.abs).map_err(|e| io("读取本地上传文件身份失败", e))?;
        if f.size != l.size || mtime_ms(&md) != l.mtime {
            return Err(verr(format!(
                "本地上传目标 {:?} 在扫描后发生变化，已中止上传",
                l.rel
            )));
        }
        let commit = transfer::drive_upload_put(
            self.caller(),
            &DriveUpload {
                file: &f,
                name,
                space_id: space,
                parent_id: parent,
                overwrite_file: overwrite,
                mime_type: "",
            },
        )
        .await?;
        let r = self
            .write(
                WriteMeta::new("driveMirrorUpload").to(json!({ "file": l.rel })),
                "drive",
                "commit_upload",
                Ok(Value::Object(commit)),
            )
            .await;
        if !r.ok {
            return Err(DtError::api(r.error.unwrap_or_default()));
        }
        transfer::commit_data("commit_upload", r.data.as_ref().unwrap_or(&Value::Null))?;
        Ok(())
    }

    /// 把本地文件夹推送到钉盘文件夹（dws `drive push`）。`if_exists`：skip（默认）| smart | overwrite。
    /// 先创建缺失的远端目录，再逐个上传。返回 `{summary: {uploaded, skipped, failed, aborted}, items}`；
    /// items 的 action：uploaded / overwritten / skipped / folder_created / failed。dry_run 返回 planned_* 计划。
    pub async fn push_folder(&self, o: DriveMirrorOptions) -> ApiResult {
        const OP: &str = "drive/commit_upload";
        let pre = async {
            let mode = validate_mode(
                &o.if_exists,
                &["skip", "smart", "overwrite"],
                "if-exists",
                "skip",
            )?;
            let remote_id = required(&o.remote_folder, "remote-folder")?;
            let root = local_root(&self.options().cwd, &o.local_folder, false)?;
            let (dirs, files) = walk_local(&root)?;
            let remote = self
                .remote_tree(&some(&o.space_id).unwrap_or_default(), &remote_id)
                .await?;
            Ok::<_, DtError>((mode, dirs, files, remote))
        }
        .await;
        let (mode, dirs, lfiles, mut remote) = match pre {
            Ok(x) => x,
            Err(e) => return finish(OP, Err(e.into())),
        };
        let space = some(&o.space_id).unwrap_or_default();
        let preflight = mirror_preflight(&dirs, &lfiles, &remote);
        let failures = |pre: &BTreeMap<String, String>| -> Vec<Value> {
            pre.iter()
                .map(|(r, m)| json!({ "rel_path": r, "action": "failed", "error": m }))
                .collect()
        };
        let decide = |rf: Option<&RemoteFile>, l: &LocalEntry| -> &'static str {
            match rf {
                None => "upload",
                Some(_) if mode == "skip" => "skip",
                Some(r) if mode == "smart" && r.mtime.is_some_and(|t| t >= l.mtime) => "skip",
                Some(_) => "overwrite",
            }
        };
        if self.options().dry_run {
            let mut sum = Map::new();
            let mut items = Vec::new();
            let (mut failed, mut pu, mut ps, mut pf) = (0, 0, 0, 0);
            let aborted = !preflight.is_empty();
            if aborted {
                items = failures(&preflight);
                failed = items.len();
            } else {
                let mut planned: BTreeSet<String> = remote.folders.keys().cloned().collect();
                for d in &dirs {
                    if planned.contains(d) {
                        continue;
                    }
                    if !planned.contains(split_rel(d).0) {
                        failed += 1;
                        items.push(
                            json!({ "rel_path": d, "action": "failed", "error": "父目录未能创建" }),
                        );
                        continue;
                    }
                    planned.insert(d.clone());
                    pf += 1;
                    items.push(json!({ "rel_path": d, "action": "planned_folder_create" }));
                }
                for l in &lfiles {
                    if !planned.contains(split_rel(&l.rel).0) {
                        failed += 1;
                        items.push(json!({ "rel_path": l.rel, "action": "failed", "size_bytes": l.size, "error": "父目录未能创建" }));
                        continue;
                    }
                    let a = match decide(remote.files.get(&l.rel), l) {
                        "skip" => {
                            ps += 1;
                            "planned_skip"
                        }
                        "overwrite" => {
                            pu += 1;
                            "planned_overwrite"
                        }
                        _ => {
                            pu += 1;
                            "planned_upload"
                        }
                    };
                    items.push(json!({ "rel_path": l.rel, "action": a, "size_bytes": l.size }));
                }
            }
            sum.insert("uploaded".into(), json!(0));
            sum.insert("skipped".into(), json!(0));
            sum.insert("failed".into(), json!(failed));
            sum.insert("aborted".into(), json!(aborted));
            for (k, v) in [
                ("planned_uploads", pu),
                ("planned_skips", ps),
                ("planned_folders", pf),
            ] {
                if v > 0 {
                    sum.insert(k.into(), json!(v));
                }
            }
            return ApiResult {
                ok: true,
                dry_run: true,
                tool: Some(OP.into()),
                data: Some(
                    json!({ "dry_run": true, "executed": false, "preview_kind": "plan",
                    "operation": "drive push", "if_exists": mode, "plan": { "summary": sum, "items": items } }),
                ),
                ..Default::default()
            };
        }
        if !preflight.is_empty() {
            let items = failures(&preflight);
            let n = items.len() as i64;
            return mirror_result(
                OP,
                json!({ "summary": { "uploaded": 0, "skipped": 0, "failed": n, "aborted": true }, "items": items }),
                n,
                "drive push",
            );
        }
        let (mut up, mut sk, mut fl) = (0i64, 0i64, 0i64);
        let mut items = Vec::new();
        for d in &dirs {
            if remote.folders.contains_key(d) {
                continue;
            }
            let (parent_rel, name) = split_rel(d);
            let Some(pid) = remote
                .folders
                .get(parent_rel)
                .filter(|s| !s.is_empty())
                .cloned()
            else {
                fl += 1;
                items.push(json!({ "rel_path": d, "action": "failed", "error": "父目录未能创建" }));
                continue;
            };
            match self.push_create_folder(&space, &pid, name).await {
                Ok(id) if !id.is_empty() => {
                    remote.folders.insert(d.clone(), id);
                    items.push(json!({ "rel_path": d, "action": "folder_created" }));
                }
                Ok(_) => {
                    fl += 1;
                    items.push(json!({ "rel_path": d, "action": "failed", "error": "create_folder 未返回 fileId" }));
                }
                Err(e) => {
                    fl += 1;
                    items.push(json!({ "rel_path": d, "action": "failed", "error": e.message }));
                }
            }
        }
        // 先按顺序决定每个文件的动作，再对需要上传的有界并发上传，最后按原顺序汇总
        enum Step<'a> {
            NoParent,
            Skip,
            Upload { pid: String, ow: String, name: &'a str, action: &'static str },
        }
        let steps: Vec<Step> = lfiles
            .iter()
            .map(|l| {
                let (parent_rel, name) = split_rel(&l.rel);
                let Some(pid) = remote
                    .folders
                    .get(parent_rel)
                    .filter(|s| !s.is_empty())
                    .cloned()
                else {
                    return Step::NoParent;
                };
                let rf = remote.files.get(&l.rel);
                match decide(rf, l) {
                    "skip" => Step::Skip,
                    "overwrite" => Step::Upload {
                        pid,
                        ow: rf.map(|r| r.id.clone()).unwrap_or_default(),
                        name,
                        action: "overwritten",
                    },
                    _ => Step::Upload { pid, ow: String::new(), name, action: "uploaded" },
                }
            })
            .collect();
        let results: Vec<Option<DtResult<()>>> = futures_util::StreamExt::collect(futures_util::StreamExt::buffered(
            futures_util::stream::iter(lfiles.iter().zip(&steps).map(|(l, st)| {
                let space = &space;
                async move {
                    match st {
                        Step::Upload { pid, ow, name, .. } => {
                            Some(self.push_upload(space, pid, ow, name, l).await)
                        }
                        _ => None,
                    }
                }
            })),
            MIRROR_CONCURRENCY,
        ))
        .await;
        for ((l, st), res) in lfiles.iter().zip(&steps).zip(results) {
            match (st, res) {
                (Step::NoParent, _) => {
                    fl += 1;
                    items.push(json!({ "rel_path": l.rel, "action": "failed", "size_bytes": l.size, "error": "父目录未能创建" }));
                }
                (Step::Skip, _) => {
                    sk += 1;
                    items.push(
                        json!({ "rel_path": l.rel, "action": "skipped", "size_bytes": l.size }),
                    );
                }
                (Step::Upload { action, .. }, Some(Ok(()))) => {
                    up += 1;
                    items
                        .push(json!({ "rel_path": l.rel, "action": action, "size_bytes": l.size }));
                }
                (Step::Upload { .. }, r) => {
                    fl += 1;
                    let msg = r.and_then(Result::err).map(|e| e.message).unwrap_or_default();
                    items.push(json!({ "rel_path": l.rel, "action": "failed", "size_bytes": l.size, "error": msg }));
                }
            }
        }
        mirror_result(
            OP,
            json!({ "summary": { "uploaded": up, "skipped": sk, "failed": fl, "aborted": false }, "items": items }),
            fl,
            "drive push",
        )
    }

    /// 本地与钉盘文件夹双向同步（dws `drive sync`）。新远端文件拉取、新本地文件推送；
    /// 两侧都改了的按 `on_conflict`：skip（默认，两边都保留）| remote-wins | local-wins |
    /// keep-both（本地改名 `name.conflict-<id后8位>.ext` 后拉取远端）。
    /// 返回 `{detection, diff, summary: {pulled, pushed, skipped, failed}, items: [{rel_path, action, direction, error?}]}`。
    pub async fn sync_folder(&self, o: DriveSyncOptions) -> ApiResult {
        const OP: &str = "drive/list_files";
        let pre = async {
            let mode = validate_mode(
                &o.on_conflict,
                &["skip", "local-wins", "remote-wins", "keep-both"],
                "on-conflict",
                "skip",
            )
            .map_err(|e| {
                if o.on_conflict.as_deref() == Some("ask") {
                    verr("--on-conflict ask 为交互式选择，库调用不支持；请改用 skip|local-wins|remote-wins|keep-both")
                } else {
                    e
                }
            })?;
            let remote_id = required(&o.remote_folder, "remote-folder")?;
            let root = local_root(&self.options().cwd, &o.local_folder, false)?;
            let (dirs, files) = walk_local(&root)?;
            let remote = self
                .remote_tree(&some(&o.space_id).unwrap_or_default(), &remote_id)
                .await?;
            Ok::<_, DtError>((mode, root, dirs, files, remote))
        }
        .await;
        let (mode, root, dirs, lfiles, mut remote) = match pre {
            Ok(x) => x,
            Err(e) => return finish(OP, Err(e.into())),
        };
        let space = some(&o.space_id).unwrap_or_default();
        let mut preflight = mirror_preflight(&dirs, &lfiles, &remote);
        local_target_failures(&root, &remote, &mut preflight);
        let mut conflicts = preflight.clone();
        for d in &dirs {
            if remote.files.contains_key(d) {
                conflicts.insert(d.clone(), "远端同路径已存在文件，无法创建目录".into());
            }
        }
        for l in &lfiles {
            if remote.folders.contains_key(&l.rel) {
                conflicts.insert(l.rel.clone(), "远端同路径已存在目录，无法上传文件".into());
            }
        }
        let by_rel: BTreeMap<&str, &LocalEntry> =
            lfiles.iter().map(|l| (l.rel.as_str(), l)).collect();
        let (mut new_local, mut new_remote, mut modified, mut unchanged, mut unknown) =
            (vec![], vec![], vec![], vec![], vec![]);
        for (rel, l) in &by_rel {
            if failure_for(rel, &conflicts).is_some() {
                continue;
            }
            match remote.files.get(*rel) {
                None => new_local.push(rel.to_string()),
                Some(rf) => match judge_async(l, rf, o.quick).await {
                    Ok("unchanged") => unchanged.push(rel.to_string()),
                    Ok("unknown") => unknown.push(rel.to_string()),
                    Ok(_) => modified.push(rel.to_string()),
                    Err(e) => return finish(OP, Err(e.into())),
                },
            }
        }
        for rel in remote.files.keys() {
            if failure_for(rel, &conflicts).is_none() && !by_rel.contains_key(rel.as_str()) {
                new_remote.push(rel.clone());
            }
        }
        let diff = json!({ "new_local": entries(&new_local), "new_remote": entries(&new_remote),
            "modified": entries(&modified), "unchanged": entries(&unchanged), "unknown": entries(&unknown) });
        let mut items: Vec<Value> = conflicts
            .iter()
            .map(|(r, m)| json!({ "rel_path": r, "action": "failed", "direction": "conflict", "error": m }))
            .collect();
        let mut sum: BTreeMap<&str, i64> = BTreeMap::new();
        let bump = |k: &'static str, sum: &mut BTreeMap<&str, i64>| *sum.entry(k).or_insert(0) += 1;
        sum.insert("failed", items.len() as i64);
        let mut occupied: BTreeSet<String> = by_rel.keys().map(|s| s.to_string()).collect();
        occupied.extend(dirs.iter().cloned());
        occupied.extend(remote.files.keys().cloned());
        occupied.extend(remote.folders.keys().filter(|r| !r.is_empty()).cloned());
        let detection = if o.quick { "quick" } else { "exact" };
        let summary = |sum: &BTreeMap<&str, i64>| {
            let mut m = Map::new();
            for k in ["pulled", "pushed", "skipped", "failed"] {
                m.insert(k.into(), json!(sum.get(k).copied().unwrap_or(0)));
            }
            for k in [
                "planned_pulls",
                "planned_pushes",
                "planned_skips",
                "planned_folders",
            ] {
                if let Some(v) = sum.get(k).filter(|v| **v > 0) {
                    m.insert(k.into(), json!(v));
                }
            }
            Value::Object(m)
        };
        if self.options().dry_run {
            if preflight.is_empty() && items.is_empty() {
                for rel in &unknown {
                    bump("planned_skips", &mut sum);
                    items.push(json!({ "rel_path": rel, "action": "planned_skip", "direction": "conflict",
                        "error": "远端无可靠 md5，内容无法核对，执行时会跳过（可改用 --quick 按 modified_time 比对）" }));
                }
                let mut planned: BTreeSet<String> = remote.folders.keys().cloned().collect();
                for d in &dirs {
                    if planned.contains(d) {
                        continue;
                    }
                    if !planned.contains(split_rel(d).0) {
                        bump("failed", &mut sum);
                        items.push(json!({ "rel_path": d, "action": "failed", "direction": "push", "error": "父目录未能创建" }));
                        continue;
                    }
                    planned.insert(d.clone());
                    bump("planned_folders", &mut sum);
                    items.push(json!({ "rel_path": d, "action": "planned_folder_create", "direction": "push" }));
                }
                for rel in &new_remote {
                    bump("planned_pulls", &mut sum);
                    items.push(json!({ "rel_path": rel, "action": "planned_download", "direction": "pull" }));
                }
                for rel in &new_local {
                    if !planned.contains(split_rel(rel).0) {
                        bump("failed", &mut sum);
                        items.push(json!({ "rel_path": rel, "action": "failed", "direction": "push", "error": "父目录未能创建" }));
                        continue;
                    }
                    bump("planned_pushes", &mut sum);
                    items.push(
                        json!({ "rel_path": rel, "action": "planned_upload", "direction": "push" }),
                    );
                }
                for rel in &modified {
                    match mode.as_str() {
                        "remote-wins" => {
                            bump("planned_pulls", &mut sum);
                            items.push(json!({ "rel_path": rel, "action": "planned_download", "direction": "pull" }));
                        }
                        "local-wins" => {
                            bump("planned_pushes", &mut sum);
                            items.push(json!({ "rel_path": rel, "action": "planned_overwrite", "direction": "conflict" }));
                        }
                        "keep-both" => {
                            let cand = suffixed(rel, &remote.files[rel].id, &occupied);
                            occupied.insert(cand.clone());
                            bump("planned_pulls", &mut sum);
                            items.push(json!({ "rel_path": cand, "action": "planned_rename_local", "direction": "conflict" }));
                            items.push(json!({ "rel_path": rel, "action": "planned_download", "direction": "pull" }));
                        }
                        _ => {
                            bump("planned_skips", &mut sum);
                            items.push(json!({ "rel_path": rel, "action": "planned_skip", "direction": "conflict" }));
                        }
                    }
                }
            }
            let plan = json!({ "detection": detection, "diff": diff, "summary": summary(&sum), "items": items });
            return ApiResult {
                ok: true,
                dry_run: true,
                tool: Some(OP.into()),
                data: Some(
                    json!({ "dry_run": true, "executed": false, "preview_kind": "plan", "operation": "drive sync", "plan": plan }),
                ),
                ..Default::default()
            };
        }
        let result = |sum: &BTreeMap<&str, i64>, items: Vec<Value>| json!({ "detection": detection, "diff": diff, "summary": summary(sum), "items": items });
        if !preflight.is_empty() {
            let n = sum["failed"];
            return mirror_result(OP, result(&sum, items), n, "drive sync");
        }
        for rel in &unknown {
            bump("skipped", &mut sum);
            items.push(json!({ "rel_path": rel, "action": "skipped", "direction": "conflict",
                "error": "远端无可靠 md5，内容无法核对，已跳过（可改用 --quick 按 modified_time 比对）" }));
        }
        for d in &dirs {
            if remote.folders.contains_key(d) || failure_for(d, &conflicts).is_some() {
                continue;
            }
            let (parent_rel, name) = split_rel(d);
            let Some(pid) = remote
                .folders
                .get(parent_rel)
                .filter(|s| !s.is_empty())
                .cloned()
            else {
                bump("failed", &mut sum);
                items.push(json!({ "rel_path": d, "action": "failed", "direction": "push", "error": "父目录未能创建" }));
                continue;
            };
            match self.push_create_folder(&space, &pid, name).await {
                Ok(id) if !id.is_empty() => {
                    remote.folders.insert(d.clone(), id);
                    bump("pushed", &mut sum);
                    items.push(
                        json!({ "rel_path": d, "action": "folder_created", "direction": "push" }),
                    );
                }
                r => {
                    bump("failed", &mut sum);
                    let msg = r
                        .err()
                        .map(|e| e.message)
                        .unwrap_or_else(|| "create_folder 未返回 fileId".into());
                    items.push(json!({ "rel_path": d, "action": "failed", "direction": "push", "error": msg }));
                }
            }
        }
        let pull = |rel: &str,
                    dir: &'static str,
                    res: DtResult<bool>,
                    sum: &mut BTreeMap<&str, i64>,
                    items: &mut Vec<Value>| match res {
            Ok(true) => {
                *sum.entry("pulled").or_insert(0) += 1;
                items.push(json!({ "rel_path": rel, "action": "downloaded", "direction": dir }));
            }
            Ok(false) => {
                *sum.entry("failed").or_insert(0) += 1;
                items.push(json!({ "rel_path": rel, "action": "failed", "direction": dir }));
            }
            Err(e) => {
                *sum.entry("failed").or_insert(0) += 1;
                items.push(json!({ "rel_path": rel, "action": "failed", "direction": dir, "error": e.message }));
            }
        };
        // 远端新增：各文件互不依赖，有界并发下载，按原顺序汇总
        let pulled: Vec<DtResult<bool>> = futures_util::StreamExt::collect(futures_util::StreamExt::buffered(
            futures_util::stream::iter(
                new_remote
                    .iter()
                    .map(|rel| self.pull_file(&space, &remote.files[rel], &root, rel, "overwrite")),
            ),
            MIRROR_CONCURRENCY,
        ))
        .await;
        for (rel, res) in new_remote.iter().zip(pulled) {
            pull(rel, "pull", res, &mut sum, &mut items);
        }
        // 本地新增 / 本地优先的修改：先确定每个文件的上传参数，再有界并发上传，按原顺序汇总
        let push_plan: Vec<_> = new_local
            .iter()
            .map(String::as_str)
            .chain(
                modified
                    .iter()
                    .map(String::as_str)
                    .filter(|_| mode == "local-wins"),
            )
            .map(|rel| {
                let ow = remote
                    .files
                    .get(rel)
                    .map(|r| r.id.clone())
                    .unwrap_or_default();
                let (parent_rel, name) = split_rel(rel);
                let pid = remote
                    .folders
                    .get(parent_rel)
                    .filter(|s| !s.is_empty())
                    .cloned();
                (rel, pid.map(|pid| (pid, ow, name)))
            })
            .collect();
        let uploads: Vec<Option<DtResult<()>>> = futures_util::StreamExt::collect(futures_util::StreamExt::buffered(
            futures_util::stream::iter(push_plan.iter().map(|(rel, plan)| {
                let space = &space;
                let by_rel = &by_rel;
                async move {
                    match plan {
                        Some((pid, ow, name)) => {
                            Some(self.push_upload(space, pid, ow, name, by_rel[*rel]).await)
                        }
                        None => None,
                    }
                }
            })),
            MIRROR_CONCURRENCY,
        ))
        .await;
        for ((rel, plan), res) in push_plan.iter().zip(uploads) {
            let rel = *rel;
            let (Some((_, ow, _)), Some(res)) = (plan, res) else {
                bump("failed", &mut sum);
                items.push(json!({ "rel_path": rel, "action": "failed", "direction": "push", "error": "父目录未能创建" }));
                continue;
            };
            match res {                Ok(()) => {
                    bump("pushed", &mut sum);
                    let (a, d) = if ow.is_empty() {
                        ("uploaded", "push")
                    } else {
                        ("overwritten", "conflict")
                    };
                    items.push(json!({ "rel_path": rel, "action": a, "direction": d }));
                }
                Err(e) => {
                    bump("failed", &mut sum);
                    items.push(json!({ "rel_path": rel, "action": "failed", "direction": "push", "error": e.message }));
                }
            }
        }
        for rel in &modified {
            let rf = &remote.files[rel];
            match mode.as_str() {
                "remote-wins" => {
                    let res = self.pull_file(&space, rf, &root, rel, "overwrite").await;
                    pull(rel, "pull", res, &mut sum, &mut items);
                }
                "local-wins" => {}
                "keep-both" => {
                    let src = root.join(rel.as_str());
                    let mut n = 0;
                    let cand = loop {
                        let c = candidate(rel, &rf.id, n);
                        n += 1;
                        if occupied.contains(&c) {
                            continue;
                        }
                        match std::fs::hard_link(&src, root.join(c.as_str())) {
                            Ok(()) => break Ok(c),
                            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                                occupied.insert(c);
                            }
                            Err(e) => break Err(io("保留本地版本失败", e)),
                        }
                    };
                    match cand {
                        Ok(c) => {
                            occupied.insert(c.clone());
                            match self.pull_file(&space, rf, &root, rel, "overwrite").await {
                                Ok(true) => {
                                    bump("pulled", &mut sum);
                                    items.push(json!({ "rel_path": c, "action": "renamed_local", "direction": "conflict" }));
                                    items.push(json!({ "rel_path": rel, "action": "downloaded", "direction": "pull" }));
                                }
                                r => {
                                    bump("failed", &mut sum);
                                    let msg = r.err().map(|e| e.message).unwrap_or_else(|| {
                                        "远端版本未能拉取，本地保留版本已保留".into()
                                    });
                                    items.push(json!({ "rel_path": rel, "action": "failed", "direction": "conflict", "error": msg }));
                                }
                            }
                        }
                        Err(e) => {
                            bump("failed", &mut sum);
                            items.push(json!({ "rel_path": rel, "action": "failed", "direction": "conflict", "error": e.message }));
                        }
                    }
                }
                _ => {
                    bump("skipped", &mut sum);
                    items.push(
                        json!({ "rel_path": rel, "action": "skipped", "direction": "conflict" }),
                    );
                }
            }
        }
        let n = sum.get("failed").copied().unwrap_or(0);
        mirror_result(OP, result(&sum, items), n, "drive sync")
    }
}

/// dws `syncKeepBothCandidate`。
fn candidate(rel: &str, file_id: &str, n: usize) -> String {
    let suffix = if file_id.is_empty() {
        "conflict".to_string()
    } else {
        let chars: Vec<char> = file_id.chars().collect();
        let tail: String = chars[chars.len().saturating_sub(8)..].iter().collect();
        format!("conflict-{tail}")
    };
    let (dir, base) = split_rel(rel);
    let (stem, ext) = match base.rfind('.') {
        Some(i) if i > 0 => (&base[..i], &base[i..]),
        _ => (base, ""),
    };
    let name = if n > 0 {
        format!("{stem}.{suffix}.{n}{ext}")
    } else {
        format!("{stem}.{suffix}{ext}")
    };
    if dir.is_empty() {
        name
    } else {
        format!("{dir}/{name}")
    }
}

/// dws `driveSyncSuffixedRel`。
fn suffixed(rel: &str, file_id: &str, occupied: &BTreeSet<String>) -> String {
    (0..)
        .map(|n| candidate(rel, file_id, n))
        .find(|c| !occupied.contains(c))
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keep_both_names_and_preflight() {
        assert_eq!(
            candidate("a/b.txt", "abcdefghijk", 0),
            "a/b.conflict-defghijk.txt"
        );
        assert_eq!(candidate("b", "", 2), "b.conflict.2");
        let remote = Remote {
            files: BTreeMap::from([
                (
                    "A.txt".to_string(),
                    RemoteFile {
                        id: "1".into(),
                        hash: String::new(),
                        mtime: None,
                    },
                ),
                (
                    "a.txt".to_string(),
                    RemoteFile {
                        id: "2".into(),
                        hash: String::new(),
                        mtime: None,
                    },
                ),
            ]),
            folders: BTreeMap::from([(String::new(), "root".into())]),
        };
        let p = mirror_preflight(&[], &[], &remote);
        assert_eq!(p.len(), 2);
        assert!(parse_list(&json!({ "result": { "items": [{ "name": "x" }] } })).is_err());
        assert!(parse_list(&json!({ "result": { "items": [], "hasMore": true } })).is_err());
        assert!(safe_segment("ok.txt"));
        assert!(!safe_segment(".."));
    }
}
