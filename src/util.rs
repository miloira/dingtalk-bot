//! 进程、哈希、时间等小工具。

use std::future::Future;
use std::pin::Pin;

use serde_json::Value;

/// 锁中毒（持锁线程 panic）时仍取出数据，不让后续调用跟着 panic。
/// 这里锁保护的都是缓存、注册表一类的数据，panic 不会让它们处于半更新状态。
pub(crate) trait MutexExt<T> {
    fn lock_ok(&self) -> std::sync::MutexGuard<'_, T>;
}

impl<T> MutexExt<T> for std::sync::Mutex<T> {
    fn lock_ok(&self) -> std::sync::MutexGuard<'_, T> {
        self.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// 同 [`MutexExt`]，用于 `RwLock`。
pub(crate) trait RwLockExt<T> {
    fn read_ok(&self) -> std::sync::RwLockReadGuard<'_, T>;
    fn write_ok(&self) -> std::sync::RwLockWriteGuard<'_, T>;
}

impl<T> RwLockExt<T> for std::sync::RwLock<T> {
    fn read_ok(&self) -> std::sync::RwLockReadGuard<'_, T> {
        self.read().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    fn write_ok(&self) -> std::sync::RwLockWriteGuard<'_, T> {
        self.write().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// 处理链使用的装箱 Future。
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// 字面量正则：进程内只编译一次，返回 `&'static Regex`。
/// 用在函数体里代替每次调用都 `Regex::new(...)`。
macro_rules! static_regex {
    ($pat:expr) => {{
        static RE: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new($pat).expect("内置正则"));
        &*RE
    }};
}
pub(crate) use static_regex;

#[cfg(windows)]
pub(crate) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 进程是否仍存活（单实例锁用）。
pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        match out {
            Ok(o) => String::from_utf8_lossy(&o.stdout).contains(&format!("\"{pid}\"")),
            Err(_) => false,
        }
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
}

/// 退避抖动：返回 `d` 的 50%~100% 之间的随机时长。
/// 服务端整体重启时，多个实例不会在同一时刻一起重连。
pub fn jitter(d: std::time::Duration) -> std::time::Duration {
    let r = (uuid::Uuid::new_v4().as_u128() % 1000) as f64 / 1000.0;
    d.mul_f64(0.5 + r * 0.5)
}
/// 解析 JSON，失败返回 None。
pub fn try_json(s: &str) -> Option<Value> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    serde_json::from_str(t).ok()
}

/// `{prefix}-{sha1(value) 前 24 位}`，用作幂等键。
pub fn hash_key(prefix: &str, value: &str) -> String {
    let hex = sha1_smol::Sha1::from(value).digest().to_string();
    format!("{prefix}-{}", &hex[..24])
}

/// sha1 十六进制。
pub fn sha1_hex(value: &str) -> String {
    sha1_smol::Sha1::from(value).digest().to_string()
}

/// 按字符（非字节）截断。
pub fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// ISO-8601 UTC 时间，毫秒精度，例如 `2026-12-14T02:54:52.426Z`。
pub fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
