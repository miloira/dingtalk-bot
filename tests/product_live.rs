//! `live` 产品（直播）移植的离线测试：假 ToolCaller，不访问钉钉。
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::*;
use serde_json::{json, Value};

type Calls = Arc<Mutex<Vec<(String, String, Value)>>>;
type Respond = Box<dyn Fn(&str, &Value) -> Result<Value, DtError> + Send + Sync>;

struct Mock {
    calls: Calls,
    respond: Respond,
}

impl ToolCaller for Mock {
    fn call(&self, product: &str, tool: &str, args: Value) -> ToolFuture {
        self.calls
            .lock()
            .unwrap()
            .push((product.into(), tool.into(), args.clone()));
        let r = (self.respond)(tool, &args);
        Box::pin(async move { r })
    }
}

fn bot(
    respond: impl Fn(&str, &Value) -> Result<Value, DtError> + Send + Sync + 'static,
) -> (DingTalkBot, Calls) {
    let calls: Calls = Default::default();
    let b = DingTalkBot::with_caller(
        BotOptions::default(),
        Arc::new(Mock {
            calls: calls.clone(),
            respond: Box::new(respond),
        }),
    );
    (b, calls)
}

#[tokio::test]
async fn list_my_lives_strict() {
    let (b, c) = bot(|_, _| {
        Ok(
            json!({ "success": true, "result": { "total": 1, "hasFinish": true,
            "liveDetailModelList": [{ "liveId": "L1", "title": "周会直播" }] } }),
        )
    });
    let r = b.live().list_my_lives().await;
    assert!(r.ok, "{r:?}");
    let v = c.lock().unwrap();
    assert_eq!(
        (v[0].0.as_str(), v[0].1.as_str(), &v[0].2),
        ("live", "get_my_lives", &json!({}))
    );
    let d = r.data.unwrap();
    assert_eq!(d["count"], 1);
    assert_eq!(d["lives"][0]["liveId"], "L1");
    assert_eq!(d["complete"], true);
}

#[tokio::test]
async fn list_my_lives_rejects_contradiction() {
    let (b, _) = bot(|_, _| {
        Ok(
            json!({ "success": true, "result": { "total": 2, "hasFinish": true, "liveDetailModelList": [] } }),
        )
    });
    let r = b.live().list_my_lives().await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("inconsistent_total"));
}
