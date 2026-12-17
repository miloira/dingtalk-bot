//! calendar 产品移植的离线测试：假 ToolCaller，不访问钉钉。
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::calendar::*;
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
    dry_run: bool,
    f: impl Fn(&str, &Value) -> Result<Value, DtError> + Send + Sync + 'static,
) -> (DingTalkBot, Calls) {
    let calls: Calls = Default::default();
    let b = DingTalkBot::with_caller(
        BotOptions {
            dry_run,
            cwd: std::env::temp_dir(),
            log_dir: Some(std::env::temp_dir().join("dingtalk-bot-cal-test-logs")),
            ..Default::default()
        },
        Arc::new(Mock {
            calls: calls.clone(),
            respond: Box::new(f),
        }),
    );
    (b, calls)
}

fn ok_bot() -> (DingTalkBot, Calls) {
    bot(false, |_, _| Ok(json!({ "success": true, "result": {} })))
}

fn calls(c: &Calls) -> Vec<(String, String, Value)> {
    c.lock().unwrap().clone()
}

fn last(c: &Calls) -> (String, String, Value) {
    c.lock().unwrap().last().cloned().expect("no call")
}

fn tools(c: &Calls) -> Vec<String> {
    c.lock().unwrap().iter().map(|x| x.1.clone()).collect()
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

/* ---------------- 原子命令 ---------------- */

#[tokio::test]
async fn event_list_args_sort_and_filter() {
    let (b, c) = bot(false, |_, _| {
        Ok(json!({ "result": { "events": [
            { "id": "b", "start": { "dateTime": "2026-03-10T15:00:00+08:00" } },
            { "summary": "no id" },
            { "id": "a", "start": { "dateTime": "2026-03-10T09:00:00+08:00" } }
        ], "nextCursor": "NC" } }))
    });
    let r = b
        .calendar().list_events(CalendarEventListOptions {
            start: Some("2026-03-10T00:00:00+08:00".into()),
            end: Some("2026-03-10 23:59:59".into()),
            calendar_id: Some("primary".into()),
            cursor: Some("C1".into()),
            limit: Some(50),
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    let (p, t, a) = last(&c);
    assert_eq!(
        (p.as_str(), t.as_str()),
        ("calendar", "list_calendar_events")
    );
    assert_eq!(a["startTime"], json!(1773072000000i64));
    assert_eq!(a["endTime"], json!(1773158399000i64));
    assert_eq!(a["calendarId"], "primary");
    assert_eq!(a["cursor"], "C1");
    assert_eq!(a["limit"], 50);
    let res = &r.data.unwrap()["result"];
    let ids: Vec<&str> = res["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["a", "b"]);
    assert!(res["paginationHint"].as_str().unwrap().contains("NC"));
    assert_eq!(res["searchRange"]["hint"], "本次查询范围由调用方显式指定。");
}

#[tokio::test]
async fn event_list_defaults_to_today_and_validates_range() {
    let (b, c) = ok_bot();
    let r = b.calendar().list_events(Default::default()).await;
    assert!(r.ok);
    let a = last(&c).2;
    assert_eq!(
        a["endTime"].as_i64().unwrap() - a["startTime"].as_i64().unwrap(),
        86_399_000
    );
    assert!(a.get("limit").is_none());
    let r = b
        .calendar().list_events(CalendarEventListOptions {
            start: Some("2026-03-10T10:00:00+08:00".into()),
            end: Some("2026-03-10T09:00:00+08:00".into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(calls(&c).len(), 1);
}

#[tokio::test]
async fn event_get_delete_share_info() {
    let (b, c) = ok_bot();
    assert!(b.calendar().get_event_atomic("E1", Some("cal")).await.ok);
    assert_eq!(last(&c).1, "get_calendar_detail");
    assert_eq!(last(&c).2, json!({ "eventId": "E1", "calendarId": "cal" }));
    assert!(!b.calendar().get_event_atomic(" ", None).await.ok);

    assert!(b.calendar().delete_event("E1", None).await.ok);
    assert_eq!(last(&c).1, "delete_calendar_event");
    assert_eq!(last(&c).2, json!({ "eventId": "E1" }));

    assert!(
        b.calendar().get_event_share_info("E1", None, Some("zh-CN"))
            .await
            .ok
    );
    assert_eq!(last(&c).1, "get_event_share_info");
    assert_eq!(last(&c).2, json!({ "eventId": "E1", "language": "zh-CN" }));
}

#[tokio::test]
async fn event_create_full_args() {
    let (b, c) = ok_bot();
    let r = b
        .calendar().create_event_atomic(CalendarEventCreateOptions {
            title: "周会".into(),
            start: "2030-01-01T09:00:00+08:00".into(),
            end: "2030-01-01T10:00:00+08:00".into(),
            attendees: s(&["u1", " ", "u2"]),
            rooms: s(&["r1"]),
            remind_minutes: Some(vec![5, 0, 15]),
            add_online_meeting: Some(false),
            is_all_day: Some(false),
            recurrence: Some(CalendarRecurrence {
                pattern_type: "weekly".into(),
                interval: 1,
                days_of_week: Some("monday,friday".into()),
                range_type: "numbered".into(),
                count: Some(10),
                ..Default::default()
            }),
            free_busy: Some("free".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    let (p, t, a) = last(&c);
    assert_eq!(
        (p.as_str(), t.as_str()),
        ("calendar", "create_calendar_event")
    );
    assert_eq!(a["summary"], "周会");
    assert_eq!(a["startDateTime"], "2030-01-01T09:00:00+08:00");
    assert_eq!(a["attendees"], json!(["u1", "u2"]));
    assert_eq!(a["roomIds"], json!(["r1"]));
    assert_eq!(a["reminders"], json!([{ "minutes": 5 }, { "minutes": 15 }]));
    assert_eq!(a["onlineMeeting"], json!({ "add": false }));
    assert_eq!(a["isAllDay"], json!(false));
    assert_eq!(a["freeBusy"], "free");
    assert_eq!(
        a["recurrence"],
        json!({ "pattern": { "type": "weekly", "interval": 1, "daysOfWeek": "monday,friday" },
                "range": { "type": "numbered", "numberOfOccurrences": 10 } })
    );
}

#[tokio::test]
async fn event_create_validation_does_not_call() {
    let (b, c) = ok_bot();
    // 不完整的循环规则
    let r = b
        .calendar().create_event_atomic(CalendarEventCreateOptions {
            title: "t".into(),
            start: "2030-01-01T09:00:00+08:00".into(),
            end: "2030-01-01T10:00:00+08:00".into(),
            recurrence: Some(CalendarRecurrence {
                pattern_type: "daily".into(),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert!(r.error.unwrap().contains("recurrence 结构不完整"));
    // 全天但给了带时间的串
    let r = b
        .calendar().create_event_atomic(CalendarEventCreateOptions {
            title: "t".into(),
            start: "2030-01-01T09:00:00+08:00".into(),
            end: "2030-01-02".into(),
            is_all_day: Some(true),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert!(calls(&c).is_empty());
    // 全天 OK
    let r = b
        .calendar().create_event_atomic(CalendarEventCreateOptions {
            title: "t".into(),
            start: "2030-01-01".into(),
            end: "2030-01-02".into(),
            is_all_day: Some(true),
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    assert_eq!(last(&c).2["isAllDay"], json!(true));
}

#[tokio::test]
async fn event_create_dry_run_not_called() {
    let (b, c) = bot(true, |_, _| Ok(json!({})));
    let r = b
        .calendar().create_event_atomic(CalendarEventCreateOptions {
            title: "t".into(),
            start: "2030-01-01T09:00:00+08:00".into(),
            end: "2030-01-01T10:00:00+08:00".into(),
            ..Default::default()
        })
        .await;
    assert!(r.ok && r.dry_run);
    assert_eq!(r.arguments.unwrap()["summary"], "t");
    assert!(calls(&c).is_empty());
}

#[tokio::test]
async fn event_update_args() {
    let (b, c) = ok_bot();
    let r = b
        .calendar().update_event_atomic(CalendarEventUpdateOptions {
            id: "E1".into(),
            title: Some("新标题".into()),
            timezone: Some("Asia/Tokyo".into()),
            add_online_meeting: Some(true),
            calendar_id: Some("cal".into()),
            recurrence: Some(CalendarRecurrence {
                pattern_type: "daily".into(),
                interval: 1,
                range_type: "endDate".into(),
                end_date: Some("2026-12-31T23:59:59+08:00".into()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    let (_, t, a) = last(&c);
    assert_eq!(t, "update_calendar_event");
    assert_eq!(a["eventId"], "E1");
    assert_eq!(a["summary"], "新标题");
    assert_eq!(a["timeZone"], "Asia/Tokyo");
    assert_eq!(a["calendarId"], "cal");
    assert_eq!(a["onlineMeeting"], json!({ "add": true }));
    assert_eq!(a["recurrence"]["range"]["endDate"], json!(1798732799000i64));
    // is_all_day 需要 start/end
    let r = b
        .calendar().update_event_atomic(CalendarEventUpdateOptions {
            id: "E1".into(),
            is_all_day: Some(true),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(calls(&c).len(), 1);
}

#[tokio::test]
async fn event_suggest_respond_instances() {
    let (b, c) = ok_bot();
    assert!(
        b.calendar().suggest_event_times(CalendarEventSuggestOptions {
            users: s(&["u1", "u2"]),
            duration: Some(60),
            timezone: Some("Asia/Tokyo".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    assert_eq!(last(&c).1, "list_suggested_event_times");
    assert_eq!(
        last(&c).2,
        json!({ "attendeeUserIds": ["u1", "u2"], "durationMinutes": "60", "timeZone": "Asia/Tokyo" })
    );

    assert!(b.calendar().respond_event_atomic("E1", "accepted", None).await.ok);
    assert_eq!(last(&c).1, "respond");
    assert_eq!(
        last(&c).2,
        json!({ "eventId": "E1", "responseStatus": "accepted" })
    );
    assert!(!b.calendar().respond_event_atomic("E1", "accept", None).await.ok);
    assert_eq!(tools(&c).iter().filter(|t| *t == "respond").count(), 1);

    assert!(
        b.calendar().list_event_instances(CalendarEventInstancesOptions {
            id: "S1".into(),
            start: Some("1773072000000".into()),
            end: Some("1773158399".into()),
            limit: Some(10),
            ..Default::default()
        })
        .await
        .ok
    );
    let (_, t, a) = last(&c);
    assert_eq!(t, "list_event_instances");
    assert_eq!(a["eventId"], "S1");
    assert_eq!(a["startTime"], json!(1773072000000i64));
    assert_eq!(a["endTime"], json!(1773158399000i64));
    assert_eq!(a["limit"], 10);
}

#[tokio::test]
async fn attendee_atomic() {
    let (b, c) = ok_bot();
    assert!(b.calendar().list_attendees("E1", None).await.ok);
    assert_eq!(last(&c).1, "get_calendar_participants");
    assert_eq!(last(&c).2, json!({ "eventId": "E1" }));

    assert!(
        b.calendar().add_attendee("E1", &s(&["u1", "u2"]), true, Some("cal"))
            .await
            .ok
    );
    assert_eq!(last(&c).1, "add_calendar_participant");
    assert_eq!(
        last(&c).2,
        json!({ "eventId": "E1", "attendeesToAdd": ["u1", "u2"], "optional": true, "calendarId": "cal" })
    );

    assert!(b.calendar().delete_attendee("E1", &s(&["u1"]), None).await.ok);
    assert_eq!(last(&c).1, "remove_calendar_participant");
    assert_eq!(
        last(&c).2,
        json!({ "eventId": "E1", "attendeesToRemove": ["u1"] })
    );

    assert!(!b.calendar().delete_attendee("E1", &[], None).await.ok);
    assert_eq!(calls(&c).len(), 3);
}

#[tokio::test]
async fn room_search_by_name_mode() {
    let (b, c) = bot(false, |_, _| Ok(json!({ "result": { "rooms": [] } })));
    let r = b
        .calendar().search_rooms(CalendarRoomSearchOptions {
            room_name: Some(" 永澄亭 ".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    assert_eq!(last(&c).1, "search_rooms");
    assert_eq!(last(&c).2, json!({ "roomName": "永澄亭" }));
    assert_eq!(r.data.unwrap()["result"]["hint"]["searchMode"], "name-only");
}

#[tokio::test]
async fn room_search_availability_mode() {
    let (b, c) = bot(false, |_, _| Ok(json!({ "result": { "rooms": [] } })));
    // 过去的 start 自动修正
    let r = b
        .calendar().search_rooms(CalendarRoomSearchOptions {
            start: Some("2020-01-01T10:00:00+08:00".into()),
            end: Some("2099-01-01T10:00:00+08:00".into()),
            available: true,
            group_id: Some("G1".into()),
            room_name: Some("永澄亭".into()),
            limit: Some(20),
            page: Some(0),
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    let (_, t, a) = last(&c);
    assert_eq!(t, "query_available_meeting_room");
    assert!(a["startTime"].as_i64().unwrap() > 1_700_000_000_000);
    assert_eq!(a["endTime"], json!(4070916000000i64));
    assert_eq!(a["needAvailable"], true);
    assert_eq!(a["groupId"], "G1");
    assert_eq!(a["roomName"], "永澄亭");
    assert_eq!(a["pageSize"], "20");
    assert_eq!(a["pageIndex"], "0");
    let hint = &r.data.unwrap()["result"]["hint"];
    assert_eq!(hint["searchMode"], "availability");
    assert!(hint["searchRange"]["hint"]
        .as_str()
        .unwrap()
        .contains("自动修正"));
    // 过去的 end 报错
    let r = b
        .calendar().search_rooms(CalendarRoomSearchOptions {
            end: Some("2020-01-01T10:00:00+08:00".into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(calls(&c).len(), 1);
}

#[tokio::test]
async fn room_add_delete_groups() {
    let (b, c) = ok_bot();
    assert!(b.calendar().add_room("E1", &s(&["r1", "r2"]), None).await.ok);
    assert_eq!(last(&c).1, "add_meeting_room");
    assert_eq!(
        last(&c).2,
        json!({ "eventId": "E1", "roomIds": ["r1", "r2"] })
    );
    assert!(
        b.calendar().delete_room("E1", &s(&["r1"]), Some("cal"))
            .await
            .ok
    );
    assert_eq!(last(&c).1, "delete_meeting_room");
    assert_eq!(
        last(&c).2,
        json!({ "eventId": "E1", "roomIds": ["r1"], "calendarId": "cal" })
    );
    assert!(b.calendar().list_room_groups(Some(20), None).await.ok);
    assert_eq!(last(&c).1, "list_meeting_room_groups");
    assert_eq!(last(&c).2, json!({ "pageSize": "20" }));
}

#[tokio::test]
async fn room_disabled_hint() {
    let (b, _) = bot(false, |_, _| {
        Err(DtError::business("所选组织不支持预定钉钉会议室"))
    });
    let r = b.calendar().list_room_groups(None, None).await;
    assert!(!r.ok);
    assert!(r.error.unwrap().contains("企业自建会议室系统"));
}

#[tokio::test]
async fn busy_search_filters_items() {
    let (b, c) = bot(false, |_, _| {
        Ok(json!({ "result": [ { "scheduleItems": [
            { "status": "BUSY", "start": "a" }, { "status": null }, { "status": "" }, { "x": 1 }
        ] } ] }))
    });
    let r = b
        .calendar().query_busy(CalendarBusySearchOptions {
            users: s(&["u1"]),
            rooms: vec![],
            start: "2026-03-10T14:00:00+08:00".into(),
            end: "2026-03-10T18:00:00+08:00".into(),
        })
        .await;
    assert!(r.ok);
    let (_, t, a) = last(&c);
    assert_eq!(t, "query_busy_status");
    assert_eq!(
        a,
        json!({ "startTime": 1773122400000i64, "endTime": 1773136800000i64, "userIds": ["u1"] })
    );
    assert_eq!(
        r.data.unwrap()["result"][0]["scheduleItems"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let r = b
        .calendar().query_busy(CalendarBusySearchOptions {
            start: "2026-03-10T14:00:00+08:00".into(),
            end: "2026-03-10T18:00:00+08:00".into(),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(calls(&c).len(), 1);
}

#[tokio::test]
async fn attachment_add() {
    let (b, c) = ok_bot();
    assert!(
        b.calendar().add_attachment("E1", &s(&["f1:report.pdf", "f2: slides.pptx"]), None)
            .await
            .ok
    );
    assert_eq!(last(&c).1, "add_attachments");
    assert_eq!(
        last(&c).2,
        json!({ "eventId": "E1", "attachments": [
            { "id": "f1", "name": "report.pdf" }, { "id": "f2", "name": "slides.pptx" } ] })
    );
    assert!(!b.calendar().add_attachment("E1", &s(&["bad"]), None).await.ok);
    assert!(!b.calendar().add_attachment("E1", &s(&[":x"]), None).await.ok);
    assert_eq!(calls(&c).len(), 1);
}

#[tokio::test]
async fn acl_commands() {
    let (b, c) = ok_bot();
    assert!(b.calendar().list_acls().await.ok);
    assert_eq!(last(&c).1, "list_acls");
    assert!(b.calendar().add_acl("u1", "writer", true).await.ok);
    assert_eq!(last(&c).1, "add_acl");
    assert_eq!(
        last(&c).2,
        json!({ "userId": "u1", "privilege": "writer", "sendNotification": false })
    );
    assert!(!b.calendar().add_acl("u1", "owner", false).await.ok);
    assert!(b.calendar().delete_acl("A1").await.ok);
    assert_eq!(last(&c).1, "delete_acl");
    assert_eq!(last(&c).2, json!({ "aclId": "A1" }));
    assert_eq!(calls(&c).len(), 3);
}

#[tokio::test]
async fn book_commands() {
    let (b, c) = ok_bot();
    assert!(b.calendar().list_books().await.ok);
    assert_eq!(last(&c).1, "list_calendars");
    assert!(b.calendar().get_book("primary").await.ok);
    assert_eq!(last(&c).1, "get_calendar");
    assert_eq!(last(&c).2, json!({ "calendarId": "primary" }));
    assert!(b.calendar().search_books("项目").await.ok);
    assert_eq!(last(&c).1, "search_calendar");
    assert_eq!(last(&c).2, json!({ "query": "项目" }));
    assert!(
        b.calendar().update_book("C1", Some("新名"), Some("描述"))
            .await
            .ok
    );
    assert_eq!(last(&c).1, "update_calendar");
    assert_eq!(
        last(&c).2,
        json!({ "calendarId": "C1", "summary": "新名", "description": "描述" })
    );
    assert!(calls(&c).iter().all(|x| x.0 == "calendar"));
}

/* ---------------- 快捷命令 ---------------- */

#[tokio::test]
async fn agenda_projects_and_paginates() {
    let (b, c) = bot(false, |_, _| {
        Ok(json!({ "result": { "events": [
            { "id": "E1", "summary": "周会", "start": { "dateTime": "x" }, "extra": 1 }
        ], "hasMore": true, "nextCursor": "N2" } }))
    });
    let r = b
        .calendar().get_agenda(CalendarAgendaOptions {
            start: Some("2026-03-10T00:00:00+08:00".into()),
            end: Some("2026-03-31T23:59:59+08:00".into()),
            limit: Some(50),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    let (_, t, a) = last(&c);
    assert_eq!(t, "list_calendar_events");
    assert_eq!(a["startTime"], json!(1773072000000i64));
    assert_eq!(a["limit"], 50);
    let d = r.data.unwrap();
    assert_eq!(d["count"], 1);
    assert_eq!(
        d["events"][0],
        json!({ "eventId": "E1", "summary": "周会", "start": { "dateTime": "x" } })
    );
    assert_eq!(d["complete"], false);
    assert_eq!(d["nextCursor"], "N2");
    // 非 RFC3339 拒绝；limit 越界拒绝
    assert!(
        !b.calendar().get_agenda(CalendarAgendaOptions {
            start: Some("2026-03-10".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(
        !b.calendar().get_agenda(CalendarAgendaOptions {
            limit: Some(0),
            ..Default::default()
        })
        .await
        .ok
    );
    assert_eq!(calls(&c).len(), 1);
}

#[tokio::test]
async fn agenda_missing_pagination_and_empty_sentinel() {
    let (b, _) = bot(false, |_, _| Ok(json!({ "result": { "events": [] } })));
    let r = b.calendar().get_agenda(Default::default()).await;
    assert!(!r.ok);
    assert_eq!(r.data.unwrap()["reason"], "missing_pagination");
    let (b, _) = bot(false, |_, _| {
        Ok(json!({ "result": { "events": [
            { "attendees": null, "categories": null, "meetingRooms": null, "reminders": null }
        ], "hasMore": false } }))
    });
    let r = b.calendar().get_agenda(Default::default()).await;
    assert!(r.ok, "{:?}", r.error);
    let d = r.data.unwrap();
    assert_eq!(d["count"], 0);
    assert_eq!(d["complete"], true);
}

#[tokio::test]
async fn get_strict() {
    let (b, c) = bot(false, |_, a| {
        Ok(json!({ "result": { "id": a["eventId"], "summary": "s" } }))
    });
    let r = b.calendar().get_event("E1", Some("cal")).await;
    assert!(r.ok);
    assert_eq!(last(&c).2, json!({ "eventId": "E1", "calendarId": "cal" }));
    assert_eq!(r.data.unwrap()["event"]["eventId"], "E1");
    let (b, _) = bot(false, |_, _| Ok(json!({ "result": { "id": "OTHER" } })));
    let r = b.calendar().get_event("E1", None).await;
    assert_eq!(r.data.unwrap()["reason"], "event_id_mismatch");
    let (b, _) = bot(false, |_, _| {
        Ok(json!({ "success": false, "errorMsg": "无权限" }))
    });
    let r = b.calendar().get_event("E1", None).await;
    assert_eq!(r.error.unwrap(), "无权限");
}

#[tokio::test]
async fn create_with_readback() {
    let (b, c) = bot(false, |t, a| match t {
        "create_calendar_event" => Ok(json!({ "success": true, "result": { "eventId": "NEW" } })),
        "get_calendar_detail" => Ok(json!({ "result": {
            "id": a["eventId"], "summary": "评审",
            "start": { "dateTime": "2026-03-10T06:00:00Z", "timeZone": "Asia/Shanghai" },
            "end": { "dateTime": "2026-03-10T15:00:00+08:00", "timeZone": "Asia/Shanghai" },
            "location": "3F" } })),
        _ => unreachable!(),
    });
    let r = b
        .calendar().create_event(CalendarCreateOptions {
            title: "评审".into(),
            start: "2026-03-10T14:00:00+08:00".into(),
            end: "2026-03-10T15:00:00+08:00".into(),
            attendees: s(&["u1", "u1", "u2"]),
            timezone: Some("Asia/Shanghai".into()),
            location: Some("3F".into()),
            calendar_id: Some("cal".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        tools(&c),
        vec!["create_calendar_event", "get_calendar_detail"]
    );
    let a = &calls(&c)[0].2;
    assert_eq!(a["summary"], "评审");
    assert_eq!(a["attendees"], json!(["u1", "u2"]));
    assert_eq!(a["calendarId"], "cal");
    assert_eq!(
        calls(&c)[1].2,
        json!({ "eventId": "NEW", "calendarId": "cal" })
    );
    let d = r.data.unwrap();
    assert_eq!(d["verified"], true);
    assert_eq!(d["eventId"], "NEW");
}

#[tokio::test]
async fn create_readback_mismatch_reports_receipt() {
    let (b, _) = bot(false, |t, _| match t {
        "create_calendar_event" => Ok(json!({ "success": true, "eventId": "NEW" })),
        _ => Ok(json!({ "result": { "id": "NEW", "summary": "别的标题",
            "start": "2026-03-10T14:00:00+08:00", "end": "2026-03-10T15:00:00+08:00" } })),
    });
    let r = b
        .calendar().create_event(CalendarCreateOptions {
            title: "评审".into(),
            start: "2026-03-10T14:00:00+08:00".into(),
            end: "2026-03-10T15:00:00+08:00".into(),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    let d = r.data.unwrap();
    assert_eq!(d["writeReceipt"]["eventId"], "NEW");
    assert_eq!(d["verificationReason"], "readback_field_mismatch");
    // 创建响应没有 success=true
    let (b, c) = bot(false, |_, _| Ok(json!({ "result": { "eventId": "NEW" } })));
    let r = b
        .calendar().create_event(CalendarCreateOptions {
            title: "t".into(),
            start: "2026-03-10T14:00:00+08:00".into(),
            end: "2026-03-10T15:00:00+08:00".into(),
            ..Default::default()
        })
        .await;
    assert_eq!(r.data.unwrap()["reason"], "missing_terminal_success");
    assert_eq!(tools(&c), vec!["create_calendar_event"]);
}

#[tokio::test]
async fn create_dry_run() {
    let (b, c) = bot(true, |_, _| Ok(json!({})));
    let r = b
        .calendar().create_event(CalendarCreateOptions {
            title: "t".into(),
            start: "2026-03-10T14:00:00+08:00".into(),
            end: "2026-03-10T15:00:00+08:00".into(),
            ..Default::default()
        })
        .await;
    assert!(r.ok && r.dry_run);
    assert_eq!(
        r.data.unwrap()["operation"],
        "calendar/create_calendar_event"
    );
    assert!(calls(&c).is_empty());
}

#[tokio::test]
async fn update_staged_with_verification() {
    let state = Arc::new(Mutex::new(json!({ "id": "E1", "summary": "旧" })));
    let st = state.clone();
    let (b, c) = bot(false, move |t, a| match t {
        "get_calendar_detail" => Ok(json!({ "result": st.lock().unwrap().clone() })),
        "update_calendar_event" => {
            st.lock().unwrap()["summary"] = a["summary"].clone();
            Ok(json!({ "success": true }))
        }
        "remove_calendar_participant" | "add_calendar_participant" => {
            Ok(json!({ "success": true }))
        }
        "get_calendar_participants" => {
            Ok(json!({ "result": { "attendees": [ { "userId": "u2" } ] } }))
        }
        _ => unreachable!(),
    });
    let r = b
        .calendar().update_event(CalendarUpdateOptions {
            event: "E1".into(),
            title: Some("新".into()),
            add_attendees: s(&["u2"]),
            remove_attendees: s(&["u1"]),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        tools(&c),
        vec![
            "get_calendar_detail",
            "update_calendar_event",
            "remove_calendar_participant",
            "add_calendar_participant",
            "get_calendar_detail",
            "get_calendar_participants"
        ]
    );
    let all = calls(&c);
    assert_eq!(all[1].2, json!({ "eventId": "E1", "summary": "新" }));
    assert_eq!(
        all[2].2,
        json!({ "eventId": "E1", "attendeesToRemove": ["u1"] })
    );
    assert_eq!(
        all[3].2,
        json!({ "eventId": "E1", "attendeesToAdd": ["u2"] })
    );
    assert_eq!(
        r.data.unwrap()["completedSteps"],
        json!(["update_event", "remove_attendees", "add_attendees"])
    );
}

#[tokio::test]
async fn update_stage_failure_lists_completed() {
    let (b, _) = bot(false, |t, _| match t {
        "get_calendar_detail" => Ok(json!({ "result": { "id": "E1" } })),
        "update_calendar_event" => Ok(json!({ "success": true })),
        _ => Err(DtError::business("加人失败")),
    });
    let r = b
        .calendar().update_event(CalendarUpdateOptions {
            event: "E1".into(),
            title: Some("新".into()),
            add_attendees: s(&["u2"]),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    let e = r.error.unwrap();
    assert!(
        e.contains("add_attendees") && e.contains("update_event") && e.contains("加人失败"),
        "{e}"
    );
    assert_eq!(r.data.unwrap()["reason"], "partial_or_unknown_effect");
}

#[tokio::test]
async fn update_validation_and_dry_run() {
    let (b, c) = bot(true, |_, _| Ok(json!({ "result": { "id": "E1" } })));
    assert!(
        !b.calendar().update_event(CalendarUpdateOptions {
            event: "E1".into(),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(
        !b.calendar().update_event(CalendarUpdateOptions {
            event: "E1".into(),
            start: Some("2026-03-10T14:00:00+08:00".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(
        !b.calendar().update_event(CalendarUpdateOptions {
            event: "E1".into(),
            add_attendees: s(&["u1"]),
            remove_attendees: s(&["u1"]),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(calls(&c).is_empty());
    let r = b
        .calendar().update_event(CalendarUpdateOptions {
            event: "E1".into(),
            location: Some("3F".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok && r.dry_run);
    assert_eq!(tools(&c), vec!["get_calendar_detail"]);
    assert_eq!(r.data.unwrap()["fields"], json!({ "location": "3F" }));
}

#[tokio::test]
async fn rsvp_maps_status_and_verifies() {
    let (b, c) = bot(false, |t, _| match t {
        "get_calendar_detail" => {
            Ok(json!({ "result": { "id": "E1", "responseStatus": "accepted" } }))
        }
        "respond" => Ok(json!({ "success": true })),
        _ => unreachable!(),
    });
    let r = b.calendar().respond_event("E1", "accept", None).await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        tools(&c),
        vec!["get_calendar_detail", "respond", "get_calendar_detail"]
    );
    assert_eq!(
        calls(&c)[1].2,
        json!({ "eventId": "E1", "responseStatus": "accepted" })
    );
    assert_eq!(r.data.unwrap()["verified"], true);
    // 读回状态不一致
    let r = b.calendar().respond_event("E1", "decline", None).await;
    assert_eq!(r.data.unwrap()["reason"], "readback_status_mismatch");
    assert!(!b.calendar().respond_event("E1", "maybe", None).await.ok);
}

#[tokio::test]
async fn search_event_filters_page() {
    let (b, c) = bot(false, |_, _| {
        Ok(json!({ "result": { "events": [
            { "id": "1", "summary": "项目评审" },
            { "id": "2", "summary": "周会", "location": "评审室" },
            { "id": "3", "summary": "午饭" }
        ], "hasMore": false } }))
    });
    let r = b
        .calendar().search_events(CalendarSearchEventOptions {
            query: "评审".into(),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    let a = last(&c).2;
    assert_eq!(last(&c).1, "list_calendar_events");
    assert_eq!(a["limit"], 100);
    let d = r.data.unwrap();
    assert_eq!(d["count"], 2);
    assert_eq!(d["complete"], true);
    assert_eq!(d["query"], "评审");
}

#[tokio::test]
async fn suggestion_strict() {
    let (b, c) = bot(false, |_, _| {
        Ok(json!({ "result": { "recommendEventTimes": [
            { "startTime": "2026-03-10T10:00:00+08:00", "endTime": "2026-03-10T10:30:00+08:00" } ] } }))
    });
    let r = b
        .calendar().suggest_common_free_times(CalendarSuggestionOptions {
            users: s(&["u1", "u1"]),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(last(&c).1, "list_suggested_event_times");
    assert_eq!(
        last(&c).2,
        json!({ "attendeeUserIds": ["u1"], "durationMinutes": "30" })
    );
    assert_eq!(r.data.unwrap()["count"], 1);
    assert!(
        !b.calendar().suggest_common_free_times(CalendarSuggestionOptions {
            users: s(&["u1"]),
            duration: Some(0),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(
        !b.calendar().suggest_common_free_times(CalendarSuggestionOptions {
            users: s(&["u1"]),
            start: Some("2026-03-10T10:00:00+08:00".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    assert_eq!(calls(&c).len(), 1);
}

#[tokio::test]
async fn attendee_list_projected() {
    let (b, c) = bot(false, |_, _| {
        Ok(
            json!({ "result": { "attendees": [ { "name": "张三", "id": "u1", "status": "accepted" } ] } }),
        )
    });
    let r = b.calendar().list_attendees_projected("E1", Some("cal")).await;
    assert!(r.ok);
    assert_eq!(last(&c).1, "get_calendar_participants");
    assert_eq!(last(&c).2, json!({ "eventId": "E1", "calendarId": "cal" }));
    assert_eq!(
        r.data.unwrap()["attendees"][0],
        json!({ "displayName": "张三", "userId": "u1", "responseStatus": "accepted" })
    );
}

#[tokio::test]
async fn room_search_by_name_projected() {
    let (b, c) = bot(false, |_, _| {
        Ok(json!({ "result": { "rooms": [ { "id": "r1", "name": "永澄亭", "seats": 8 } ] } }))
    });
    let r = b.calendar().search_rooms_by_name(" 永澄亭 ").await;
    assert!(r.ok);
    assert_eq!(last(&c).1, "search_rooms");
    assert_eq!(last(&c).2, json!({ "roomName": "永澄亭" }));
    assert_eq!(
        r.data.unwrap()["rooms"][0],
        json!({ "roomId": "r1", "roomName": "永澄亭", "capacity": 8 })
    );
    let (b, _) = bot(false, |_, _| Ok(json!({ "result": {} })));
    let r = b.calendar().search_rooms_by_name("x").await;
    assert_eq!(r.data.unwrap()["reason"], "missing_collection");
}

#[tokio::test]
async fn room_find_paging() {
    let (b, c) = bot(false, |_, _| {
        Ok(
            json!({ "result": { "meetingRoomList": [ { "roomId": "r1", "roomName": "A" } ], "hasMore": false, "totalCount": 1 } }),
        )
    });
    let r = b
        .calendar().find_available_rooms_strict(CalendarRoomFindOptions {
            start: Some("2099-03-10T14:00:00+08:00".into()),
            end: Some("2099-03-10T15:00:00+08:00".into()),
            room_name: Some(" A ".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    let (_, t, a) = last(&c);
    assert_eq!(t, "query_available_meeting_room");
    assert_eq!(a["pageSize"], "20");
    assert_eq!(a["pageIndex"], "0");
    assert_eq!(a["roomName"], "A");
    let d = r.data.unwrap();
    assert_eq!(d["complete"], true);
    assert_eq!(d["totalCount"], 1);
    assert!(
        !b.calendar().find_available_rooms_strict(CalendarRoomFindOptions {
            limit: Some(101),
            ..Default::default()
        })
        .await
        .ok
    );
    assert!(
        !b.calendar().find_available_rooms_strict(CalendarRoomFindOptions {
            page: Some(-1),
            ..Default::default()
        })
        .await
        .ok
    );
    assert_eq!(calls(&c).len(), 1);
}

#[tokio::test]
async fn room_groups_projected() {
    let (b, c) = bot(false, |_, _| {
        Ok(json!({ "result": { "groupList": [ { "groupId": 1, "groupName": "A 区" } ] } }))
    });
    let r = b.calendar().list_room_groups_projected(Some(10), Some(1)).await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(last(&c).1, "list_meeting_room_groups");
    assert_eq!(last(&c).2, json!({ "pageSize": "10", "pageIndex": "1" }));
    assert_eq!(
        r.data.unwrap()["groups"][0],
        json!({ "groupId": 1, "groupName": "A 区" })
    );
}

#[tokio::test]
async fn freebusy_projected() {
    let (b, c) = bot(false, |_, _| {
        Ok(json!({ "result": [ { "scheduleItems": [
            { "start": { "dateTime": "2026-03-10T14:00:00+08:00" }, "end": { "dateTime": "2026-03-10T15:00:00+08:00" } } ] } ] }))
    });
    let r = b
        .calendar().query_freebusy(CalendarFreebusyOptions {
            users: s(&["u1"]),
            rooms: s(&["r1"]),
            start: "2026-03-10T14:00:00+08:00".into(),
            end: "2026-03-10T18:00:00+08:00".into(),
        })
        .await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(last(&c).1, "query_busy_status");
    assert_eq!(
        last(&c).2,
        json!({ "startTime": 1773122400000i64, "endTime": 1773136800000i64, "userIds": ["u1"], "roomIds": ["r1"] })
    );
    let d = r.data.unwrap();
    assert_eq!(d["free"], false);
    assert_eq!(d["busy"][0]["start"], "2026-03-10T14:00:00+08:00");
    let (b, _) = bot(false, |_, _| {
        Ok(json!({ "result": [ { "userId": "u1" } ] }))
    });
    let r = b
        .calendar().query_freebusy(CalendarFreebusyOptions {
            users: s(&["u1"]),
            start: "2026-03-10T14:00:00+08:00".into(),
            end: "2026-03-10T18:00:00+08:00".into(),
            ..Default::default()
        })
        .await;
    assert_eq!(r.data.unwrap()["reason"], "missing_schedule_items");
}

#[tokio::test]
async fn book_projected() {
    let (b, c) = bot(false, |_, _| {
        Ok(
            json!({ "result": { "calendars": [ { "id": "primary", "summary": "我的日历", "privilege": "owner", "desc": "d" } ] } }),
        )
    });
    let r = b.calendar().list_books_projected().await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(last(&c).1, "list_calendars");
    assert_eq!(
        r.data.unwrap()["calendars"][0],
        json!({ "calendarId": "primary", "summary": "我的日历", "privilege": "owner", "description": "d" })
    );
    let r = b.calendar().search_books_projected("我的").await;
    assert!(r.ok);
    assert_eq!(last(&c).1, "search_calendar");
    assert_eq!(last(&c).2, json!({ "query": "我的" }));
    assert!(r.data.unwrap()["calendars"][0].get("description").is_none());
}
