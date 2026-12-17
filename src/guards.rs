//! 常用中间件。用法：`bot.middleware(guards::direct_only())`。
//!
//! 拦截时调用 `msg.skip(reason)` 并且不调用 `next`，处理链会写一条 `dir=skip` 日志。

use crate::util::MutexExt;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Timelike;

use crate::bot::Next;
use crate::message::Message;
use crate::util::BoxFuture;

/// 中间件闭包类型（guards 返回值）。
pub trait Guard: Fn(Arc<Message>, Next) -> BoxFuture<()> + Send + Sync + 'static {}
impl<T: Fn(Arc<Message>, Next) -> BoxFuture<()> + Send + Sync + 'static> Guard for T {}

fn guard<P>(reason: &'static str, block: P) -> impl Guard
where
    P: Fn(&Message) -> bool + Send + Sync + 'static,
{
    move |msg: Arc<Message>, next: Next| -> BoxFuture<()> {
        let blocked = block(&msg);
        Box::pin(async move {
            if blocked {
                msg.skip(reason);
            } else {
                next.run().await;
            }
        })
    }
}

/// 字符串列表参数：`&["a", "b"]`、`Vec<String>`、`&vec` 都可以。
pub trait StrList {
    fn into_vec(self) -> Vec<String>;
}

impl<I, S> StrList for I
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    fn into_vec(self) -> Vec<String> {
        self.into_iter().map(|s| s.as_ref().to_string()).collect()
    }
}

fn owned(ids: impl StrList) -> Vec<String> {
    ids.into_vec()
}

/// 只处理单聊。
pub fn direct_only() -> impl Guard {
    guard("group-message", |m| m.is_group == Some(true))
}

/// 群消息只处理白名单群（单聊不受影响）。空列表 = 群消息全部拦截。
pub fn allow_groups(ids: impl StrList) -> impl Guard {
    let ids = owned(ids);
    guard("group-not-allowed", move |m| {
        m.is_group == Some(true) && !m.conversation_id.as_ref().is_some_and(|c| ids.contains(c))
    })
}

/// 发送人白名单（openDingTalkId）。空列表 = 全部拦截。
pub fn allow_senders(ids: impl StrList) -> impl Guard {
    let ids = owned(ids);
    guard("sender-not-allowed", move |m| {
        !m.sender_id.as_ref().is_some_and(|s| ids.contains(s))
    })
}

/// 发送人黑名单（openDingTalkId）。
pub fn block_senders(ids: impl StrList) -> impl Guard {
    let ids = owned(ids);
    guard("sender-blocked", move |m| {
        m.sender_id.as_ref().is_some_and(|s| ids.contains(s))
    })
}

/// 昵称包含关键词就跳过（过滤通知号/机器人）。
pub fn block_name_keywords(words: impl StrList) -> impl Guard {
    let words = owned(words);
    guard("sender-name-blocked", move |m| {
        words
            .iter()
            .any(|w| !w.is_empty() && m.sender.contains(w.as_str()))
    })
}

/// 静默时段，如 `["23:30-08:00"]`，支持跨零点。按本地时间判断。
pub fn quiet_hours(ranges: impl StrList) -> impl Guard {
    let ranges = owned(ranges);
    guard("quiet-hours", move |_| {
        let now = chrono::Local::now();
        in_quiet_hours(&ranges, now.hour() * 60 + now.minute())
    })
}

/// `minute_of_day` 是否落在任一 `HH:MM-HH:MM` 区间内（左闭右开，支持跨零点）。
pub fn in_quiet_hours<S: AsRef<str>>(ranges: &[S], minute_of_day: u32) -> bool {
    ranges.iter().any(|r| {
        let Some((a, b)) = parse_range(r.as_ref()) else {
            return false;
        };
        if a == b {
            return false;
        }
        let m = minute_of_day;
        if a < b {
            m >= a && m < b
        } else {
            m >= a || m < b
        }
    })
}

fn parse_range(r: &str) -> Option<(u32, u32)> {
    let (a, b) = r.trim().split_once('-')?;
    Some((parse_hm(a)?, parse_hm(b)?))
}

fn parse_hm(s: &str) -> Option<u32> {
    let (h, m) = s.trim().split_once(':')?;
    if h.is_empty() || h.len() > 2 || m.len() != 2 {
        return None;
    }
    Some(h.parse::<u32>().ok()? * 60 + m.parse::<u32>().ok()?)
}

/// 限流参数。
#[derive(Debug, Clone, Copy)]
pub struct RateLimit {
    /// 同一会话两次回复的最小间隔。
    pub cooldown_seconds: u64,
    /// 同一会话每小时最多回复次数。
    pub max_per_hour: u32,
}

impl Default for RateLimit {
    fn default() -> Self {
        RateLimit {
            cooldown_seconds: 30,
            max_per_hour: 40,
        }
    }
}

struct Window {
    last: Option<Instant>,
    start: Instant,
    count: u32,
    /// 已放行、handler 还没结束的消息数
    pending: u32,
}

type RateState = Arc<Mutex<HashMap<String, Window>>>;

/// 放行名额：handler 结束（含 panic）时归还。
struct Slot {
    state: RateState,
    key: String,
}

impl Drop for Slot {
    fn drop(&mut self) {
        if let Ok(mut st) = self.state.lock() {
            if let Some(w) = st.get_mut(&self.key) {
                w.pending = w.pending.saturating_sub(1);
            }
        }
    }
}

const HOUR: Duration = Duration::from_secs(3600);

/// 每个会话的回复限流。只有 handler 真正回复成功（`msg.replied()`）才计数。
///
/// 同一会话的消息并发到达时，前一条还在处理（未回复完）期间，后续消息按 `cooldown` 拦截，
/// 避免几条消息同时通过检查、各回一次。`cooldown_seconds = 0` 时不做这项限制。
pub fn rate_limit(cfg: RateLimit) -> impl Guard {
    let state: RateState = Arc::new(Mutex::new(HashMap::new()));
    move |msg: Arc<Message>, next: Next| -> BoxFuture<()> {
        let state = state.clone();
        Box::pin(async move {
            // 自己发的消息发送人都是自己，按会话限流
            let key = if msg.is_group == Some(true) || msg.is_self {
                format!("g:{}", msg.conversation_id.clone().unwrap_or_default())
            } else {
                format!("u:{}", msg.sender_id.clone().unwrap_or_default())
            };
            let cooldown = Duration::from_secs(cfg.cooldown_seconds);
            let slot = {
                let mut st = state.lock_ok();
                let now = Instant::now();
                // 清理过期会话，避免长期运行时无限增长
                st.retain(|_, w| {
                    w.pending > 0
                        || now.duration_since(w.start) <= HOUR
                        || w.last.is_some_and(|t| now.duration_since(t) < cooldown)
                });
                let w = st.entry(key.clone()).or_insert(Window {
                    last: None,
                    start: now,
                    count: 0,
                    pending: 0,
                });
                let cooling = w.last.is_some_and(|t| now.duration_since(t) < cooldown);
                if cooling || (cfg.cooldown_seconds > 0 && w.pending > 0) {
                    return msg.skip("cooldown");
                }
                if now.duration_since(w.start) > HOUR {
                    w.start = now;
                    w.count = 0;
                }
                if w.count + w.pending >= cfg.max_per_hour {
                    return msg.skip("hourly-limit");
                }
                w.pending += 1;
                Slot {
                    state: state.clone(),
                    key: key.clone(),
                }
            };
            next.run().await;
            if msg.replied() {
                let mut st = state.lock_ok();
                if let Some(w) = st.get_mut(&key) {
                    w.last = Some(Instant::now());
                    w.count += 1;
                }
            }
            drop(slot);
        })
    }
}

#[cfg(test)]
mod tests {
    use super::in_quiet_hours;

    #[test]
    fn quiet_hours_ranges() {
        let r = ["23:30-08:00"];
        assert!(in_quiet_hours(&r, 23 * 60 + 30));
        assert!(in_quiet_hours(&r, 3 * 60));
        assert!(!in_quiet_hours(&r, 8 * 60));
        assert!(!in_quiet_hours(&r, 12 * 60));
        assert!(in_quiet_hours(&["12:00-13:00"], 12 * 60 + 59));
        assert!(!in_quiet_hours(&["bad"], 0));
        assert!(!in_quiet_hours(&["10:00-10:00"], 600));
    }
}
