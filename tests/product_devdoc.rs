//! `devdoc` 产品（开放平台文档搜索）移植的离线测试：假 ToolCaller，不访问钉钉。
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::devdoc::*;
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
async fn search_projects_documents_and_pagination() {
    let (b, c) = bot(|_, _| {
        Ok(json!({ "success": true, "result": {
            "currentPage": 1, "pageSize": 2, "totalCount": 3, "hasMore": true,
            "items": [
                { "title": " OAuth2 ", "url": "https://open.dingtalk.com/a", "desc": "接入", "x": 1 },
                { "title": "错误码", "url": "https://open.dingtalk.com/b" }
            ]
        } }))
    });
    let r = b
        .devdoc().search_docs(DevdocSearchOptions {
            query: " OAuth2 ".into(),
            page: None,
            size: Some(2),
        })
        .await;
    assert!(r.ok, "{r:?}");
    let v = c.lock().unwrap();
    assert_eq!(
        (v[0].0.as_str(), v[0].1.as_str()),
        ("devdoc", "search_open_platform_docs")
    );
    assert_eq!(v[0].2, json!({ "keyword": "OAuth2", "page": 1, "size": 2 }));
    let d = r.data.unwrap();
    assert_eq!(d["count"], 2);
    assert_eq!(
        d["documents"][0],
        json!({ "title": "OAuth2", "url": "https://open.dingtalk.com/a", "description": "接入" })
    );
    assert_eq!(d["complete"], false);
    assert_eq!(d["nextCursor"], "2");
    assert_eq!(d["matchSemantics"], "semantic");
    assert_eq!(d["zeroMatchProven"], false);
}

#[tokio::test]
async fn search_validates_input_and_fails_closed() {
    let (b, c) = bot(|_, _| {
        Ok(json!({ "success": true, "result": {
            "currentPage": 1, "pageSize": 10, "totalCount": 30, "hasMore": false, "items": []
        } }))
    });
    for (q, p, s) in [
        ("  ", None, None),
        ("x", Some(0), None),
        ("x", None, Some(51)),
    ] {
        let r = b
            .devdoc().search_docs(DevdocSearchOptions {
                query: q.into(),
                page: p,
                size: s,
            })
            .await;
        assert!(!r.ok);
    }
    assert!(c.lock().unwrap().is_empty());
    let r = b
        .devdoc().search_docs(DevdocSearchOptions {
            query: "x".into(),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("conflicting_pagination"));
}
