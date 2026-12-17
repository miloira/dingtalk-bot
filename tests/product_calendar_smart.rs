//! `calendar_smart`（dws smart 里 Service=calendar 的快捷命令）移植的离线测试：假 ToolCaller，不访问钉钉。
use std::sync::{Arc, Mutex};

use chrono::{FixedOffset, Utc};
use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::calendar_smart::*;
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

fn bot_dry(
    dry_run: bool,
    respond: impl Fn(&str, &Value) -> Result<Value, DtError> + Send + Sync + 'static,
) -> (DingTalkBot, Calls) {
    let calls: Calls = Default::default();
    let b = DingTalkBot::with_caller(
        BotOptions {
            dry_run,
            ..Default::default()
        },
        Arc::new(Mock {
            calls: calls.clone(),
            respond: Box::new(respond),
        }),
    );
    (b, calls)
}

fn bot(
    respond: impl Fn(&str, &Value) -> Result<Value, DtError> + Send + Sync + 'static,
) -> (DingTalkBot, Calls) {
    bot_dry(false, respond)
}

fn tools(c: &Calls) -> Vec<String> {
    c.lock()
        .unwrap()
        .iter()
        .map(|x| format!("{}/{}", x.0, x.1))
        .collect()
}

fn call_of(c: &Calls, tool: &str) -> Value {
    c.lock()
        .unwrap()
        .iter()
        .find(|x| x.1 == tool)
        .map(|x| x.2.clone())
        .unwrap_or(Value::Null)
}

fn today() -> String {
    Utc::now()
        .with_timezone(&FixedOffset::east_opt(8 * 3600).unwrap())
        .format("%Y-%m-%d")
        .to_string()
}

fn ev(id: &str, title: &str, s: &str, e: &str) -> Value {
    let d = today();
    json!({ "id": id, "summary": title, "start": { "dateTime": format!("{d}T{s}:00+08:00") },
        "end": { "dateTime": format!("{d}T{e}:00+08:00") }, "location": "A 会议室" })
}

fn events_page(events: Vec<Value>) -> Value {
    json!({ "success": true, "result": { "events": events, "hasMore": false } })
}

fn contact(args: &Value) -> Value {
    let kw = args["keyword"].as_str().unwrap_or_default();
    json!({ "result": [{ "userId": format!("u-{kw}"), "name": kw }] })
}

#[tokio::test]
async fn today_tomorrow_week_list_and_project() {
    let (b, c) = bot(|_, _| Ok(events_page(vec![ev("e1", "周会", "09:00", "10:00")])));
    let r = b.calendar().list_today_events().await;
    assert!(r.ok, "{r:?}");
    let a = call_of(&c, "list_calendar_events");
    assert_eq!(a["calendarId"], "primary");
    assert_eq!(a["limit"], 100);
    assert_eq!(
        a["endTime"].as_i64().unwrap() - a["startTime"].as_i64().unwrap(),
        86_400_000
    );
    let d = r.data.unwrap();
    assert_eq!(d["count"], 1);
    assert_eq!(
        d["events"][0],
        json!({ "title": "周会", "eventId": "e1", "start": format!("{} 09:00", today()),
        "end": format!("{} 10:00", today()), "location": "A 会议室" })
    );
    assert!(b.calendar().list_tomorrow_events().await.ok);
    let r = b.calendar().list_week_events().await;
    assert!(r.ok);
    let a = c.lock().unwrap().last().unwrap().2.clone();
    assert_eq!(
        a["endTime"].as_i64().unwrap() - a["startTime"].as_i64().unwrap(),
        7 * 86_400_000
    );
}

#[tokio::test]
async fn list_paginates_and_fails_closed() {
    let n = Arc::new(Mutex::new(0));
    let n2 = n.clone();
    let (b, c) = bot(move |_, args| {
        let mut k = n2.lock().unwrap();
        *k += 1;
        Ok(if args.get("cursor").is_none() {
            json!({ "success": true, "result": { "events": [ev("e1", "a", "09:00", "10:00")], "hasMore": true, "nextCursor": "c2" } })
        } else {
            json!({ "success": true, "result": { "events": [ev("e2", "b", "11:00", "12:00")], "hasMore": false } })
        })
    });
    let r = b.calendar().list_today_events().await;
    assert_eq!(r.data.unwrap()["count"], 2);
    assert_eq!(c.lock().unwrap()[1].2["cursor"], "c2");

    let (b, _) = bot(|_, _| {
        Ok(json!({ "success": true, "result": { "events": [{ "id": "x" }], "hasMore": false } }))
    });
    assert_eq!(
        b.calendar().list_today_events().await.error_code.as_deref(),
        Some("malformed_event_start")
    );
    let (b, _) =
        bot(|_, _| Ok(json!({ "success": true, "result": { "events": [], "hasMore": true } })));
    assert_eq!(
        b.calendar().list_today_events().await.error_code.as_deref(),
        Some("missing_next_cursor")
    );
    // 终页唯一一个全 null 占位日程视为空列表
    let (b, _) = bot(|_, _| {
        Ok(
            json!({ "success": true, "result": { "events": [{ "attendees": null, "categories": null, "meetingRooms": null, "reminders": null }], "hasMore": false } }),
        )
    });
    assert_eq!(b.calendar().list_today_events().await.data.unwrap()["count"], 0);
}

#[tokio::test]
async fn conflicts_free_slots_next_event() {
    let (b, _) = bot(|_, _| {
        Ok(events_page(vec![
            ev("e1", "周会", "10:00", "11:00"),
            ev("e2", "评审", "10:30", "12:00"),
        ]))
    });
    let d = b.calendar().find_conflicts(None).await.data.unwrap();
    assert_eq!(d["conflictCount"], 1);
    assert_eq!(
        d["conflicts"][0],
        json!({ "a": "周会（10:00-11:00）", "b": "评审（10:30-12:00）", "overlapStart": "10:30", "overlapEnd": "11:00" })
    );
    assert_eq!(d["date"], today());

    let d = b
        .calendar().find_my_free_slots(CalendarSmartFreeSlotsOptions::default())
        .await
        .data
        .unwrap();
    assert_eq!(d["window"], "09:00-18:00");
    assert_eq!(
        d["freeSlots"],
        json!([
            { "start": "09:00", "end": "10:00", "durationMin": 60 },
            { "start": "12:00", "end": "18:00", "durationMin": 360 }
        ])
    );
    assert!(
        !b.calendar().find_my_free_slots(CalendarSmartFreeSlotsOptions {
            from: Some(18),
            to: Some(9),
            ..Default::default()
        })
        .await
        .ok
    );

    let (b, c) = bot(|_, _| Ok(events_page(vec![])));
    let d = b.calendar().get_next_event().await.data.unwrap();
    assert_eq!(d["message"], "近 7 天无日程");
    let a = call_of(&c, "list_calendar_events");
    assert_eq!(
        a["endTime"].as_i64().unwrap() - a["startTime"].as_i64().unwrap(),
        7 * 86_400_000
    );
}

#[tokio::test]
async fn free_my_free_suggest_find_room() {
    let (b, c) = bot(|tool, args| {
        Ok(match tool {
            "search_contact_by_key_word" => contact(args),
            "get_current_user_profile" => {
                json!({ "result": [{ "orgEmployeeModel": { "userId": "me" } }] })
            }
            "query_busy_status" => {
                json!({ "success": true, "result": [{ "scheduleItems": [{ "start": { "dateTime": "2026-03-10T14:00:00+08:00" }, "end": { "dateTime": "2026-03-10T15:00:00+08:00" } }] }] })
            }
            "list_suggested_event_times" => {
                json!({ "success": true, "result": { "recommendEventTimes": [{ "startTime": 1, "endTime": 2, "timeConflictAttendees": [null, "u-李四"] }] } })
            }
            "query_available_meeting_room" => {
                json!({ "result": { "rooms": [{ "roomId": "R1", "roomName": "大会议室", "capacity": 12.0 }] } })
            }
            _ => json!({}),
        })
    });
    let r = b
        .calendar().query_busy_by_name(
            "张三",
            "2026-03-10T14:00:00+08:00",
            "2026-03-10T18:00:00+08:00",
        )
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        call_of(&c, "query_busy_status"),
        json!({ "startTime": 1773122400000i64, "endTime": 1773136800000i64, "userIds": ["u-张三"] })
    );
    let d = r.data.unwrap();
    assert_eq!(d["who"], "张三");
    assert_eq!(
        d["busy"],
        json!([{ "start": "2026-03-10T14:00:00+08:00", "end": "2026-03-10T15:00:00+08:00" }])
    );
    assert_eq!(d["free"], false);

    let r = b.calendar().query_my_busy(None, None).await;
    assert_eq!(r.data.unwrap()["userId"], "me");
    assert!(
        !b.calendar().query_my_busy(Some("2026-03-10"), None).await.ok,
        "必须是 RFC3339"
    );

    let r = b
        .calendar().suggest_common_times_by_name(CalendarSmartSuggestTimeOptions {
            with: vec!["张三,李四".into()],
            start: "2026-03-10T09:00:00+08:00".into(),
            end: "2026-03-10T18:00:00+08:00".into(),
            duration: Some("30".into()),
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        call_of(&c, "list_suggested_event_times"),
        json!({ "start": "2026-03-10T09:00:00+08:00", "end": "2026-03-10T18:00:00+08:00",
        "attendeeUserIds": ["u-张三", "u-李四"], "durationMinutes": "30" })
    );
    assert_eq!(
        r.data.unwrap()["suggestions"][0],
        json!({ "start": 1, "end": 2, "conflicts": ["u-李四"] })
    );

    let r = b
        .calendar().find_available_rooms("2026-03-10T14:00:00+08:00", "2026-03-10T15:00:00+08:00")
        .await;
    assert_eq!(
        r.data.unwrap()["rooms"][0],
        json!({ "roomId": "R1", "name": "大会议室", "capacity": 12 })
    );
    assert!(
        !b.calendar().find_available_rooms("2026-03-10T15:00:00+08:00", "2026-03-10T14:00:00+08:00")
            .await
            .ok
    );
}

fn detail(id: &str, title: &str, s: &str, e: &str) -> Value {
    json!({ "success": true, "result": { "id": id, "summary": title, "start": { "dateTime": s }, "end": { "dateTime": e } } })
}

#[tokio::test]
async fn book_creates_invites_and_verifies() {
    let (b, c) = bot(|tool, args| {
        Ok(match tool {
            "search_contact_by_key_word" => contact(args),
            "create_calendar_event" => json!({ "success": true, "result": { "id": "ev1" } }),
            "add_calendar_participant" => json!({ "success": true }),
            "get_calendar_detail" => detail(
                "ev1",
                "周会",
                "2026-03-10T14:00:00+08:00",
                "2026-03-10T15:00:00+08:00",
            ),
            _ => json!({}),
        })
    });
    let o = CalendarSmartBookOptions {
        title: "周会".into(),
        start: "2026-03-10T14:00:00+08:00".into(),
        end: "2026-03-10T15:00:00+08:00".into(),
        with: Some("张三, 李四".into()),
    };
    let r = b.calendar().book_event(o.clone()).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        call_of(&c, "create_calendar_event"),
        json!({ "summary": "周会", "startDateTime": "2026-03-10T14:00:00+08:00", "endDateTime": "2026-03-10T15:00:00+08:00" })
    );
    assert_eq!(
        call_of(&c, "add_calendar_participant"),
        json!({ "eventId": "ev1", "attendeesToAdd": ["u-张三", "u-李四"] })
    );
    let d = r.data.unwrap();
    assert_eq!(
        (
            d["eventId"].clone(),
            d["verified"].clone(),
            d["attendeesAcknowledged"].clone()
        ),
        (json!("ev1"), json!(false), json!(true))
    );

    // 加人失败 → 删除回滚并读回确认不存在
    let (b, c) = bot(|tool, args| match tool {
        "search_contact_by_key_word" => Ok(contact(args)),
        "create_calendar_event" => Ok(json!({ "success": true, "result": { "id": "ev2" } })),
        "add_calendar_participant" => Err(DtError::api("no permission")),
        "delete_calendar_event" => Ok(json!({ "success": true })),
        "get_calendar_detail" => Err(DtError::api("event not found")),
        _ => Ok(json!({})),
    });
    let r = b.calendar().book_event(o.clone()).await;
    assert!(!r.ok);
    assert!(r.error.unwrap().contains("已回滚"));
    assert_eq!(
        call_of(&c, "delete_calendar_event"),
        json!({ "eventId": "ev2" })
    );

    let (b, c) = bot_dry(true, |tool, args| {
        Ok(if tool == "search_contact_by_key_word" {
            contact(args)
        } else {
            json!({})
        })
    });
    let r = b.calendar().book_event(o).await;
    assert!(r.dry_run);
    assert_eq!(r.data.unwrap()["inviteeCount"], 2);
    assert_eq!(
        tools(&c),
        [
            "contact/search_contact_by_key_word",
            "contact/search_contact_by_key_word"
        ]
    );
}

#[tokio::test]
async fn cancel_reschedule_invite_respond() {
    let (b, c) = bot(|tool, _| match tool {
        "get_calendar_detail" => Ok(detail(
            "ev1",
            "周会",
            "2026-03-10T15:00:00+08:00",
            "2026-03-10T16:00:00+08:00",
        )),
        "search_contact_by_key_word" => {
            Ok(json!({ "result": [{ "userId": "u1", "name": "王五" }] }))
        }
        _ => Ok(json!({ "success": true })),
    });
    let r = b
        .calendar().reschedule_event(
            "ev1",
            "2026-03-10T15:00:00+08:00",
            "2026-03-10T16:00:00+08:00",
        )
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        call_of(&c, "update_calendar_event"),
        json!({ "eventId": "ev1", "startDateTime": "2026-03-10T15:00:00+08:00", "endDateTime": "2026-03-10T16:00:00+08:00" })
    );
    let r = b
        .calendar().reschedule_event(
            "ev1",
            "2026-03-10T17:00:00+08:00",
            "2026-03-10T18:00:00+08:00",
        )
        .await;
    assert_eq!(r.error_code.as_deref(), Some("readback_time_mismatch"));

    let r = b.calendar().invite_attendees("ev1", "王五").await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        call_of(&c, "add_calendar_participant"),
        json!({ "eventId": "ev1", "attendeesToAdd": ["u1"] })
    );
    assert_eq!(r.data.unwrap()["invitedCount"], 1);

    // 删除后读回仍存在 → 失败
    let r = b.calendar().cancel_event("ev1").await;
    assert_eq!(r.error_code.as_deref(), Some("delete_readback_present"));
    assert_eq!(
        call_of(&c, "delete_calendar_event"),
        json!({ "eventId": "ev1" })
    );

    let r = b.calendar().reply_event_invitation("ev1", "Decline").await;
    assert!(r.ok);
    assert_eq!(
        call_of(&c, "respond"),
        json!({ "eventId": "ev1", "responseStatus": "declined" })
    );
    assert!(!b.calendar().reply_event_invitation("ev1", "maybe").await.ok);

    let (b, c) = bot_dry(true, |_, _| {
        Ok(detail(
            "ev1",
            "x",
            "2026-03-10T15:00:00+08:00",
            "2026-03-10T16:00:00+08:00",
        ))
    });
    let r = b.calendar().cancel_event("ev1").await;
    assert!(r.ok && r.dry_run);
    assert_eq!(tools(&c), ["calendar/get_calendar_detail"]);
}
