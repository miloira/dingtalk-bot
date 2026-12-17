//! `attendance` 产品（考勤）移植的离线测试：假 ToolCaller，断言实际发出的 product / tool / 参数，不访问钉钉。
use std::sync::{Arc, Mutex};

use chrono::{Datelike, Duration};
use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::attendance::*;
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

/// 总是返回同一个响应。
fn fixed(v: Value) -> (DingTalkBot, Calls) {
    bot(move |_, _| Ok(v.clone()))
}

fn only(c: &Calls) -> (String, String, Value) {
    let v = c.lock().unwrap();
    assert_eq!(v.len(), 1, "calls: {v:?}");
    v[0].clone()
}

fn none(c: &Calls) {
    assert!(
        c.lock().unwrap().is_empty(),
        "不应发请求: {:?}",
        c.lock().unwrap()
    );
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

const W: &str = "attendance-wukong";
/// 2026-04-01 00:00:00 +08:00。
const APR1: i64 = 1774972800000;
const DAY: i64 = 86_400_000;

fn assert_call(c: &Calls, product: &str, tool: &str, args: Value) {
    let (p, t, a) = only(c);
    assert_eq!((p.as_str(), t.as_str()), (product, tool));
    assert_eq!(a, args);
}

/* ---------------- 打卡 ---------------- */

#[tokio::test]
async fn check_result_binds_and_paginates() {
    let (b, c) = fixed(json!({ "success": true, "result": [
        { "id": 1, "userId": "u1", "workDate": APR1 + DAY, "timeResult": "Late" },
        { "id": 2, "userId": "u2", "workDate": APR1 }
    ] }));
    let r = b
        .attendance().list_check_results(CheckResultOptions {
            users: s(&["u1", "u2"]),
            start: "2026-04-01".into(),
            end: "2026-04-30".into(),
            offset: Some(10),
            limit: Some(2),
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_call(
        &c,
        W,
        "query_check_result",
        json!({ "QueryCheckResultRequest": {
            "userIds": ["u1", "u2"], "workDateFrom": "2026-04-01 00:00:00",
            "workDateTo": "2026-04-30 00:00:00", "offset": 10, "limit": 2 } }),
    );
    let d = r.data.unwrap();
    assert_eq!(d["count"], 2);
    assert_eq!(d["complete"], false);
    assert_eq!(d["nextOffset"], 12);
    assert_eq!(d["records"][0]["timeResult"], "Late");
}

#[tokio::test]
async fn check_result_rejects_unbound_records_and_bad_input() {
    let (b, c) = fixed(json!({ "success": true, "result": [
        { "id": 1, "userId": "zz", "workDate": APR1 } ] }));
    let o = CheckResultOptions {
        users: s(&["u1"]),
        start: "2026-04-01".into(),
        end: "2026-04-02".into(),
        ..Default::default()
    };
    let r = b.attendance().list_check_results(o.clone()).await;
    assert_eq!(r.error_code.as_deref(), Some("request_identity_mismatch"));
    assert_eq!(only(&c).2["QueryCheckResultRequest"]["limit"], 100);
    c.lock().unwrap().clear();
    for bad in [
        CheckResultOptions {
            users: s(&["u1", "u1"]),
            ..o.clone()
        },
        CheckResultOptions {
            users: s(&[" u1"]),
            ..o.clone()
        },
        CheckResultOptions {
            end: "2026-05-02".into(),
            ..o.clone()
        },
        CheckResultOptions {
            limit: Some(1001),
            ..o.clone()
        },
        CheckResultOptions {
            offset: Some(-1),
            ..o.clone()
        },
    ] {
        assert!(!b.attendance().list_check_results(bad).await.ok);
    }
    none(&c);
}

#[tokio::test]
async fn check_record_validates_time_range() {
    let (b, c) = fixed(json!({ "success": true, "result": [
        { "id": 5, "userId": "u1", "userCheckTime": APR1 + 2 * DAY } ] }));
    let r = b
        .attendance().list_check_records(CheckRecordOptions {
            users: s(&["u1"]),
            start: "2026-04-01".into(),
            end: "2026-04-02".into(),
        })
        .await;
    assert_eq!(r.error_code.as_deref(), Some("request_range_mismatch"));
    assert_call(
        &c,
        W,
        "query_check_record",
        json!({ "QueryCheckRecordRequest": { "userIds": ["u1"],
            "checkDateFrom": "2026-04-01 00:00:00", "checkDateTo": "2026-04-02 00:00:00" } }),
    );
    let (b, _) = fixed(json!({ "success": true, "result": [
        { "id": 5, "userId": "u1", "userCheckTime": APR1 + DAY + 5 } ] }));
    let r = b
        .attendance().list_check_records(CheckRecordOptions {
            users: s(&["u1"]),
            start: "2026-04-01".into(),
            end: "2026-04-02".into(),
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.data.unwrap()["complete"], true);
}

fn profile_or_records(tool: &str) -> Result<Value, DtError> {
    if tool == "get_current_user_profile" {
        Ok(json!({ "success": true, "result": [{ "orgEmployeeModel": { "userId": "me" } }] }))
    } else {
        Ok(json!({ "success": true, "result": [{ "id": 9, "checkType": "OnDuty" }] }))
    }
}

#[tokio::test]
async fn my_attendance_and_this_month() {
    let now = chrono::Utc::now().with_timezone(&chrono::FixedOffset::east_opt(8 * 3600).unwrap());
    let today = now.date_naive();
    let (b, c) = bot(|t, _| profile_or_records(t));
    let r = b.attendance().get_my_attendance().await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        r.data.unwrap(),
        json!({ "count": 1, "records": [{ "id": 9, "checkType": "OnDuty" }], "complete": true })
    );
    {
        let v = c.lock().unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!(
            (v[0].0.as_str(), v[0].1.as_str()),
            ("contact", "get_current_user_profile")
        );
        assert_eq!(
            (v[1].0.as_str(), v[1].1.as_str()),
            (W, "query_check_record")
        );
        assert_eq!(
            v[1].2,
            json!({ "QueryCheckRecordRequest": { "userIds": ["me"],
                "checkDateFrom": format!("{} 00:00:00", today.format("%Y-%m-%d")),
                "checkDateTo": format!("{} 00:00:00", (today + Duration::days(1)).format("%Y-%m-%d")) } })
        );
    }
    c.lock().unwrap().clear();
    let r = b.attendance().get_my_attendance_this_month().await;
    assert!(r.ok, "{r:?}");
    let first = today.with_day(1).unwrap();
    let next = if first.month() == 12 {
        chrono::NaiveDate::from_ymd_opt(first.year() + 1, 1, 1).unwrap()
    } else {
        chrono::NaiveDate::from_ymd_opt(first.year(), first.month() + 1, 1).unwrap()
    };
    let v = c.lock().unwrap();
    assert_eq!(
        v[1].2["QueryCheckRecordRequest"]["checkDateFrom"],
        format!("{} 00:00:00", first.format("%Y-%m-%d"))
    );
    assert_eq!(
        v[1].2["QueryCheckRecordRequest"]["checkDateTo"],
        format!("{} 00:00:00", next.format("%Y-%m-%d"))
    );
}

#[tokio::test]
async fn my_attendance_requires_unique_identity() {
    let (b, c) = bot(|t, _| {
        if t == "get_current_user_profile" {
            Ok(json!({ "success": true, "result": [{ "userId": "a" }, { "userId": "b" }] }))
        } else {
            unreachable!()
        }
    });
    let r = b.attendance().get_my_attendance().await;
    assert!(!r.ok);
    assert!(r.error.unwrap().contains("userId"));
    assert_eq!(c.lock().unwrap().len(), 1);
    // 打卡 ID 重复时拒绝
    let (b, _) = bot(|t, _| {
        if t == "get_current_user_profile" {
            Ok(json!({ "success": true, "result": { "userId": "me" } }))
        } else {
            Ok(json!({ "success": true, "result": [{ "id": 1 }, { "id": 1 }] }))
        }
    });
    let r = b.attendance().get_my_attendance_this_month().await;
    assert_eq!(r.error_code.as_deref(), Some("duplicate_item_identity"));
}

#[tokio::test]
async fn get_record_uses_attendance_server() {
    let (b, c) = fixed(json!({ "success": true, "result": { "x": 1 } }));
    let r = b.attendance().get_record("u1", "2026-04-01").await;
    assert!(r.ok);
    assert_call(
        &c,
        "attendance",
        "get_user_attendance_record",
        json!({ "userId": "u1", "workDate": APR1 }),
    );
    assert!(!b.attendance().get_record("u1", "2026/04/01").await.ok);
    assert_eq!(c.lock().unwrap().len(), 1);
}

/* ---------------- 审批 ---------------- */

#[tokio::test]
async fn list_approve_maps_types_and_binds() {
    let (b, c) = fixed(json!({ "success": true, "result": [
        { "id": 3, "userId": "u1", "bizType": 3, "beginTime": APR1 - DAY, "endTime": APR1 + 3600 } ] }));
    let o = ListApproveOptions {
        users: s(&["u1"]),
        types: s(&["请假", " Overtime "]),
        start: "2026-04-01".into(),
        end: "2026-04-03".into(),
    };
    let r = b.attendance().list_approvals(o.clone()).await;
    assert!(r.ok, "{r:?}");
    assert_call(
        &c,
        W,
        "query_user_approve",
        json!({ "QueryUserApproveRequest": { "userIds": ["u1"], "bizTypes": [3, 1],
            "fromDate": "2026-04-01 00:00:00", "toDate": "2026-04-03 00:00:00" } }),
    );
    assert_eq!(r.data.unwrap()["approvals"][0]["id"], 3);
    c.lock().unwrap().clear();
    let dup = b
        .attendance().list_approvals(ListApproveOptions {
            types: s(&["trip", "出差"]),
            ..o.clone()
        })
        .await;
    assert_eq!(dup.error.as_deref(), Some("审批类型不能重复"));
    assert!(
        !b.attendance().list_approvals(ListApproveOptions {
            types: s(&["xx"]),
            ..o
        })
        .await
        .ok
    );
    none(&c);
}

#[tokio::test]
async fn list_approve_rejects_type_mismatch() {
    let (b, _) = fixed(json!({ "success": true, "result": [
        { "id": 3, "userId": "u1", "bizType": 4, "beginTime": APR1, "endTime": APR1 } ] }));
    let r = b
        .attendance().list_approvals(ListApproveOptions {
            users: s(&["u1"]),
            types: s(&["leave"]),
            start: "2026-04-01".into(),
            end: "2026-04-01".into(),
        })
        .await;
    assert_eq!(r.error_code.as_deref(), Some("request_type_mismatch"));
}

#[tokio::test]
async fn approve_template_maps_and_validates() {
    let (b, c) = fixed(json!({ "success": true, "result": [
        { "processCode": " PROC-1 ", "approveType": "REPAIR_CHECK", "submitUrl": "https://x", "formName": "补卡" } ] }));
    let r = b.attendance().get_approval_template("补卡").await;
    assert!(r.ok, "{r:?}");
    assert_call(
        &c,
        W,
        "query_at_approve_template",
        json!({ "approveType": "REPAIR_CHECK" }),
    );
    let d = r.data.unwrap();
    assert_eq!(d["templates"][0]["processCode"], "PROC-1");
    assert_eq!(d["count"], 1);

    let r = b.attendance().get_approval_template("leave").await;
    assert_eq!(r.error_code.as_deref(), Some("request_identity_mismatch"));
    assert_eq!(c.lock().unwrap()[1].2, json!({ "approveType": "LEAVE" }));
    assert!(!b.attendance().get_approval_template("whatever").await.ok);
    assert_eq!(c.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn calculate_duration_builds_params() {
    let (b, c) = fixed(json!({ "success": true, "result": { "durationInDay": 1.5 } }));
    let r = b
        .attendance().calculate_approval_duration(CalculateApproveDurationOptions {
            biz_type: 3,
            duration_mode: 2,
            start: "2026-04-01".into(),
            end: "2026-04-02 12:00:00".into(),
            half_start: Some("AM".into()),
            half_end: Some("PM".into()),
            principal_users: s(&["u2"]),
            nature_day: Some(false),
            duration_in_day: Some("1.5".into()),
            detail_list: Some(
                json!([{ "workDate": "2026-04-01 00:00:00", "durationInDay": "1" },
                                      { "workDate": APR1 + DAY, "durationInDay": 0.5 }]),
            ),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        r.data.unwrap(),
        json!({ "value": { "durationInDay": 1.5 } })
    );
    assert_call(
        &c,
        W,
        "calculate_approve_duration",
        json!({ "bizType": 3, "durationMode": 2, "fromDate": APR1, "toDate": APR1 + DAY + 12 * 3_600_000,
            "halfFromDate": "AM", "halfToDate": "PM", "principalUserIds": ["u2"], "natureDay": false,
            "durationInDay": "1.5",
            "detailList": [{ "workDate": APR1, "durationInDay": "1" }, { "workDate": APR1 + DAY, "durationInDay": 0.5 }] }),
    );
}

#[tokio::test]
async fn calculate_duration_validation() {
    let (b, c) = fixed(json!({ "success": true, "result": {} }));
    let base = CalculateApproveDurationOptions {
        biz_type: 1,
        duration_mode: 3,
        start: "2026-04-01 09:00:00".into(),
        end: "2026-04-01 18:00:00".into(),
        ..Default::default()
    };
    let cases = [
        CalculateApproveDurationOptions {
            biz_type: 9,
            ..base.clone()
        },
        CalculateApproveDurationOptions {
            half_start: Some("AM".into()),
            ..base.clone()
        },
        CalculateApproveDurationOptions {
            duration_in_day: Some("1".into()),
            ..base.clone()
        },
        CalculateApproveDurationOptions {
            duration_in_hour: Some("-1".into()),
            ..base.clone()
        },
        CalculateApproveDurationOptions {
            detail_list: Some(json!([])),
            ..base.clone()
        },
        CalculateApproveDurationOptions {
            detail_list: Some(json!([{ "workDate": 1774972800, "durationInHour": 1 }])),
            ..base.clone()
        },
        CalculateApproveDurationOptions {
            detail_list: Some(
                json!([{ "workDate": "2026-04-01 00:00:00", "durationInHour": 1, "durationInDay": 1 }]),
            ),
            ..base.clone()
        },
        CalculateApproveDurationOptions {
            modified_date: Some("2026-04-01".into()),
            ..base.clone()
        },
        CalculateApproveDurationOptions {
            end: "2026-03-31".into(),
            ..base.clone()
        },
    ];
    for o in cases {
        let r = b.attendance().calculate_approval_duration(o.clone()).await;
        assert!(!r.ok, "{o:?}");
    }
    none(&c);
    // 空对象结果不能证明计算成功
    let r = b.attendance().calculate_approval_duration(base).await;
    assert_eq!(r.error_code.as_deref(), Some("empty_result_object"));
}

#[tokio::test]
async fn companion_schedules_requires_valid_flag() {
    let (b, c) = fixed(json!({ "success": true, "result": { "valid": false, "userIds": ["u2"] } }));
    let o = CheckCompanionSchedulesOptions {
        approve_type: 1,
        starts: s(&["2026-04-01"]),
        ends: s(&["2026-04-02 18:00:00"]),
        principal_users: s(&["u2"]),
        duration_unit: "DAY".into(),
    };
    let r = b.attendance().get_check_companion_schedules(o.clone()).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.data.unwrap()["value"]["valid"], false);
    assert_call(
        &c,
        W,
        "check_companion_schedules",
        json!({ "approveType": 1, "durationUnit": "DAY", "principalUserIds": ["u2"],
            "workDateList": [{ "startTimestampMs": APR1, "endTimestampMs": APR1 + DAY + 18 * 3_600_000 }] }),
    );
    let (b, c) = fixed(json!({ "success": true, "result": { "userIds": [] } }));
    let r = b.attendance().get_check_companion_schedules(o.clone()).await;
    assert_eq!(r.error_code.as_deref(), Some("invalid_business_result"));
    c.lock().unwrap().clear();
    for bad in [
        CheckCompanionSchedulesOptions {
            approve_type: 3,
            ..o.clone()
        },
        CheckCompanionSchedulesOptions {
            ends: vec![],
            ..o.clone()
        },
        CheckCompanionSchedulesOptions {
            duration_unit: "WEEK".into(),
            ..o.clone()
        },
    ] {
        assert!(!b.attendance().get_check_companion_schedules(bad).await.ok);
    }
    none(&c);
}

#[tokio::test]
async fn complex_overtime_setting() {
    let (b, c) = fixed(json!({ "success": true, "result": [{ "interactMode": 3 }] }));
    let r = b
        .attendance().get_complex_overtime_setting(&s(&["u1"]), Some("2026-04-01"))
        .await;
    assert_eq!(r.data.unwrap(), json!({ "value": { "interactMode": 3 } }));
    assert_call(
        &c,
        W,
        "get_complex_overtime_setting",
        json!({ "userIds": ["u1"], "workDate": APR1 }),
    );
}

#[tokio::test]
async fn leave_types_and_duration() {
    let (b, c) = fixed(json!({ "success": true, "result": [] }));
    assert!(b.attendance().list_leave_types_with_balance(Some("u1")).await.ok);
    assert_call(
        &c,
        W,
        "query_leave_types_with_balance",
        json!({ "staffId": "u1" }),
    );
    c.lock().unwrap().clear();
    let r = b
        .attendance().calculate_leave_duration(LeaveDurationOptions {
            leave_code: "L1".into(),
            start: "2026-04-01 09:00".into(),
            end: "2026-04-01 上午".into(),
            user: None,
        })
        .await;
    assert!(r.ok);
    assert_call(
        &c,
        W,
        "get_leave_time",
        json!({ "leaveCode": "L1", "fromDate": "2026-04-01 09:00", "toDate": "2026-04-01 上午" }),
    );
    c.lock().unwrap().clear();
    let r = b
        .attendance().calculate_leave_duration(LeaveDurationOptions {
            leave_code: "L1".into(),
            start: "04-01".into(),
            end: "2026-04-01".into(),
            user: None,
        })
        .await;
    assert!(!r.ok);
    none(&c);
}

#[tokio::test]
async fn leave_check_surfaces_rejection() {
    let (b, c) =
        fixed(json!({ "success": true, "result": { "success": false, "errorMsg": "时间冲突" } }));
    let o = LeaveCheckOptions {
        leave_code: "L1".into(),
        process_code: "P1".into(),
        start: "2026-04-01 09:00".into(),
        end: "2026-04-01 18:00".into(),
        duration_day: Some(1.0),
        duration_hour: Some(8.0),
        user: Some("u1".into()),
        proc_inst_id: None,
    };
    let r = b.attendance().get_leave_check(o.clone()).await;
    assert!(!r.ok);
    assert_eq!(r.error.as_deref(), Some("时间冲突"));
    assert_call(
        &c,
        W,
        "can_leave_check",
        json!({ "leaveCode": "L1", "processCode": "P1", "startTime": "2026-04-01 09:00",
            "endTime": "2026-04-01 18:00", "durationInDay": 1, "durationInHour": 8, "staffId": "u1" }),
    );
    // MCP 层已把 success=false 变成错误时，去掉工具名前缀
    let (b, _) = bot(|_, _| Err(DtError::business("can_leave_check: 额度不足")));
    assert_eq!(
        b.attendance().get_leave_check(o.clone()).await.error.as_deref(),
        Some("额度不足")
    );
    let (b, c) = fixed(json!({ "success": true, "result": true }));
    assert!(b.attendance().get_leave_check(o.clone()).await.ok);
    c.lock().unwrap().clear();
    let r = b
        .attendance().get_leave_check(LeaveCheckOptions {
            duration_hour: None,
            ..o
        })
        .await;
    assert!(r.error.unwrap().contains("--duration-hour"));
    none(&c);
}

#[tokio::test]
async fn supply_plans_and_check() {
    let (b, c) = fixed(json!({ "success": true, "result": { "plans": [] } }));
    assert!(
        b.attendance().list_supply_plans("2026-04-01 04:00", Some("u1"))
            .await
            .ok
    );
    assert_call(
        &c,
        W,
        "match_plans_for_supply",
        json!({ "supplyTimestampMs": APR1 + 4 * 3_600_000, "userId": "u1" }),
    );
    c.lock().unwrap().clear();
    assert!(
        !b.attendance().list_supply_plans("2026-04-01 04:00:00", None)
            .await
            .ok
    );
    none(&c);

    let (b, c) = fixed(
        json!({ "success": true, "result": { "qualify": false, "title": "不可补卡", "desc": "超过期限" } }),
    );
    let r = b.attendance().get_supply_check(APR1, None).await;
    assert_eq!(r.error.as_deref(), Some("不可补卡: 超过期限"));
    assert_call(
        &c,
        W,
        "check_supply_qualification",
        json!({ "supplyTimestampMs": APR1 }),
    );
    let (b, _) = fixed(json!({ "success": true, "result": { "qualify": true } }));
    assert!(b.attendance().get_supply_check(APR1, Some("u1")).await.ok);
}

/* ---------------- 班次 / 排班 ---------------- */

#[tokio::test]
async fn list_shifts_trims_users() {
    let (b, c) = fixed(json!({ "success": true, "result": [] }));
    let r = b
        .attendance().list_shifts(ListShiftsOptions {
            users: s(&[" u1 ", "", "u2"]),
            start: "2026-04-01".into(),
            end: "2026-04-02".into(),
        })
        .await;
    assert!(r.ok);
    assert_call(
        &c,
        "attendance",
        "batch_get_employee_shifts",
        json!({ "userIds": ["u1", "u2"], "fromDateTime": APR1, "toDateTime": APR1 + DAY }),
    );
}

#[tokio::test]
async fn get_schedule_binds_range() {
    let (b, c) = fixed(json!({ "success": true, "result": [
        { "id": 7, "userId": "u1", "workDate": APR1 + DAY + 1 } ] }));
    let r = b
        .attendance().get_schedule(GetScheduleOptions {
            users: s(&["u1"]),
            start: "2026-04-01".into(),
            end: "2026-04-02".into(),
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.data.unwrap()["schedules"][0]["id"], 7);
    assert_call(
        &c,
        W,
        "getScheduleByRange",
        json!({ "GetScheduleByRangeRequest": { "userIdList": ["u1"],
            "workDateBegin": APR1, "workDateEnd": APR1 + 2 * DAY - 1 } }),
    );
    let r = b
        .attendance().get_schedule(GetScheduleOptions {
            users: s(&["u1"]),
            start: "2026-04-01".into(),
            end: "2026-04-01 12:00:00".into(),
        })
        .await;
    assert_eq!(r.error_code.as_deref(), Some("request_range_mismatch"));
}

#[tokio::test]
async fn import_schedule_normalizes_and_respects_dry_run() {
    let (b, c) = bot_dry(true, |_, _| unreachable!());
    let r = b
        .attendance().import_schedule(
            12,
            &json!([{ "userId": "u1", "workDate": "2026-04-22", "classId": 3, "isRest": "N" }]),
        )
        .await;
    assert!(r.ok && r.dry_run, "{r:?}");
    assert_eq!(
        r.tool.as_deref(),
        Some("attendance-wukong/generateTurnSchedule")
    );
    assert_eq!(
        r.arguments.unwrap(),
        json!({ "GenerateTurnScheduleRequest": { "groupId": 12,
            "scheduleVOS": [{ "userId": "u1", "workDate": "2026-04-22 00:00:00", "classId": 3, "isRest": "N" }],
            "param": { "useHistoryGroupAndShift": false } } })
    );
    none(&c);
    let (b, c) = fixed(json!({ "success": true, "result": true }));
    assert!(
        b.attendance().import_schedule(1, &json!([{ "userId": "u1", "workDate": "2026-04-22 09:00:00", "classId": 3, "isRest": "Y" }]))
            .await
            .ok
    );
    assert_eq!(only(&c).1, "generateTurnSchedule");
    c.lock().unwrap().clear();
    let r = b
        .attendance().import_schedule(1, &json!([{ "userId": "u1", "workDate": "x" }]))
        .await;
    assert!(r.error.unwrap().contains("classId"));
    assert!(!b.attendance().import_schedule(1, &json!([])).await.ok);
    none(&c);
}

/* ---------------- 班次规则 ---------------- */

#[tokio::test]
async fn search_class_projects_and_paginates() {
    let (b, c) = fixed(
        json!({ "success": true, "result": { "totalCount": 3, "totalPage": 2, "currentPage": 1, "items": [
        { "shiftVO": { "id": 11, "name": "早班", "ownerName": "张三", "extra": 1 } },
        { "classId": 12, "className": "晚班" } ] } }),
    );
    let r = b
        .attendance().search_classes(SearchClassOptions {
            query: Some("班".into()),
            filter_type: Some("MINE_OWN".into()),
            page: Some(1),
            limit: Some(2),
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_call(
        &c,
        W,
        "get_class_list",
        json!({ "PageQuery": { "pageIndex": 1, "pageSize": 2 },
            "ShiftParamVO": { "searchName": "班", "filterType": "MINE_OWN" } }),
    );
    let d = r.data.unwrap();
    assert_eq!(
        d["classes"],
        json!([{ "classId": 11, "name": "早班", "ownerName": "张三" }, { "classId": 12, "name": "晚班" }])
    );
    assert_eq!(d["complete"], false);
    assert_eq!(d["nextPage"], 2);
    assert_eq!(d["totalCount"], 3);
    c.lock().unwrap().clear();
    assert!(
        !b.attendance().search_classes(SearchClassOptions {
            limit: Some(201),
            ..Default::default()
        })
        .await
        .ok
    );
    none(&c);
}

#[tokio::test]
async fn search_class_defaults_and_missing_items() {
    let (b, c) = fixed(json!({ "success": true, "result": { "totalCount": 0 } }));
    let r = b
        .attendance().search_classes(SearchClassOptions::default())
        .await;
    assert_eq!(r.error_code.as_deref(), Some("missing_collection"));
    assert_eq!(
        only(&c).2,
        json!({ "PageQuery": { "pageIndex": 1, "pageSize": 20 } })
    );
}

#[tokio::test]
async fn get_class_binds_identity() {
    let (b, c) =
        fixed(json!({ "success": true, "result": { "shiftVO": { "id": 11, "name": "早班" } } }));
    let r = b.attendance().get_class(11).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(r.data.unwrap()["value"]["shiftVO"]["name"], "早班");
    assert_call(&c, W, "get_class_detail", json!({ "classId": 11 }));
    assert_eq!(
        b.attendance().get_class(12).await.error_code.as_deref(),
        Some("object_identity_mismatch")
    );
    assert!(!b.attendance().get_class(0).await.ok);
    assert_eq!(c.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn create_and_update_class() {
    let (b, c) = fixed(json!({ "success": true, "result": { "id": 99 } }));
    let r = b
        .attendance().create_class(CreateClassOptions {
            name: "早班".into(),
            owner: Some("u1".into()),
            class_vo: json!({ "sections": [{ "times": [
                { "checkType": "OnDuty", "checkTime": "09:00", "across": 0 },
                { "checkType": "OffDuty", "checkTime": "18:00", "across": 0 } ] }] }),
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_call(
        &c,
        W,
        "create_class_setting",
        json!({ "TopAtClassVO": { "sections": [{ "times": [
            { "checkType": "OnDuty", "checkTime": 3_600_000, "across": 0 },
            { "checkType": "OffDuty", "checkTime": 36_000_000, "across": 0 } ] }],
            "name": "早班", "owner": "u1" } }),
    );
    c.lock().unwrap().clear();
    let r = b
        .attendance().create_class(CreateClassOptions {
            name: "x".into(),
            owner: None,
            class_vo: json!({}),
        })
        .await;
    assert!(r.error.unwrap().contains("sections"));
    none(&c);

    let r = b
        .attendance().update_class(UpdateClassOptions {
            class_id: 99,
            name: Some("新名".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    assert_call(
        &c,
        W,
        "update_class_setting",
        json!({ "TopAtClassVO": { "id": 99, "name": "新名" } }),
    );
}

/* ---------------- 补卡 / 加班规则 ---------------- */

#[tokio::test]
async fn adjustment_rules() {
    let (b, c) = fixed(json!({ "success": true, "result": { "id": 5, "name": "补卡规则" } }));
    let r = b.attendance().get_adjustment_rule(5).await;
    assert_eq!(r.data.unwrap()["value"]["name"], "补卡规则");
    assert_call(
        &c,
        W,
        "get_adjustment_rule_detail",
        json!({ "adjustmentId": 5 }),
    );

    let (b, c) = fixed(
        json!({ "success": true, "result": { "totalCount": 1, "adjustmentList": [
        { "entityVO": { "id": 5, "name": "补卡规则" } } ] } }),
    );
    let r = b
        .attendance().search_adjustment_rules(RuleSearchOptions {
            query: Some("补".into()),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    let d = r.data.unwrap();
    assert_eq!(d["rules"], json!([{ "ruleId": 5, "name": "补卡规则" }]));
    assert_eq!(d["complete"], true);
    assert_call(
        &c,
        W,
        "get_adjustment_rule",
        json!({ "ATRuleQueryParam": { "name": "补", "currentPage": 1, "pageSize": 20 } }),
    );
}

#[tokio::test]
async fn overtime_rules() {
    let (b, c) = fixed(json!({ "success": true, "result": { "id": 8, "name": "加班" } }));
    assert!(b.attendance().get_overtime_rule(8).await.ok);
    assert_call(
        &c,
        W,
        "get_overtime_rule_detail",
        json!({ "overtimeId": 8 }),
    );
    assert_eq!(
        b.attendance().get_overtime_rule(9)
            .await
            .error_code
            .as_deref(),
        Some("object_identity_mismatch")
    );

    let (b, c) = fixed(
        json!({ "success": true, "result": { "totalPage": 1, "atRuleList": [
        { "entityVO": { "overtimeId": 8, "ruleName": "加班" } }, { "id": 8 } ] } }),
    );
    let r = b
        .attendance().search_overtime_rules(RuleSearchOptions {
            page: Some(1),
            limit: Some(5),
            ..Default::default()
        })
        .await;
    assert_eq!(r.error_code.as_deref(), Some("duplicate_item_identity"));
    assert_call(
        &c,
        W,
        "get_overtime_rule",
        json!({ "ATRuleQueryParam": { "currentPage": 1, "pageSize": 5 } }),
    );
}

/* ---------------- 考勤组 ---------------- */

#[tokio::test]
async fn search_group_defaults() {
    let (b, c) = fixed(
        json!({ "success": true, "result": { "totalCount": 1, "items": [
        { "groupId": 100, "groupName": "研发", "type": "FIXED" } ] } }),
    );
    let r = b
        .attendance().search_groups(SearchGroupOptions::default())
        .await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        r.data.unwrap()["groups"],
        json!([{ "groupId": 100, "name": "研发", "type": "FIXED" }])
    );
    assert_call(
        &c,
        W,
        "get_simple_groups",
        json!({ "param": { "queryPositionAndWifiNames": false, "queryBleDeviceList": false },
            "pageQuery": { "pageIndex": 1, "pageSize": 20 } }),
    );
    c.lock().unwrap().clear();
    let _ = b
        .attendance().search_groups(SearchGroupOptions {
            query: Some("研".into()),
            group_type: Some("TURN".into()),
            query_ble: Some(true),
            ..Default::default()
        })
        .await;
    assert_eq!(
        only(&c).2["param"],
        json!({ "queryStr": "研", "type": "TURN", "queryBleDeviceList": true })
    );
}

#[tokio::test]
async fn get_group_and_filtered() {
    let (b, c) = fixed(json!({ "success": true, "result": { "id": 1 } }));
    let r = b.attendance().get_group(1).await;
    assert_eq!(r.data.unwrap()["result"]["id"], 1);
    assert_call(&c, W, "get_group_detail", json!({ "groupId": 1 }));
    c.lock().unwrap().clear();
    b.attendance().get_group_filtered(GetGroupFilteredOptions {
        group_id: 1,
        member: true,
        wifi: true,
        ..Default::default()
    })
    .await;
    assert_call(
        &c,
        W,
        "get_group_filtered_detail",
        json!({ "groupId": 1, "GroupResultFilter": { "includeMember": true, "includePosition": false,
            "includeWifi": true, "includeBles": false } }),
    );
}

#[tokio::test]
async fn update_group_members() {
    let (b, c) = fixed(json!({ "success": true, "result": true }));
    let r = b
        .attendance().update_group_members(UpdateGroupMembersOptions {
            group_id: 1,
            add_users: s(&["u1"]),
            remove_depts: s(&["-1"]),
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    assert_call(
        &c,
        W,
        "update_group_member",
        json!({ "groupId": 1, "updateParam": { "addUsers": ["u1"], "removeDepts": ["-1"] } }),
    );
    c.lock().unwrap().clear();
    let r = b
        .attendance().update_group_members(UpdateGroupMembersOptions {
            group_id: 1,
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    none(&c);
}

#[tokio::test]
async fn create_and_update_group() {
    let (b, c) = fixed(json!({ "success": true, "result": { "groupId": 5 } }));
    let r = b
        .attendance().create_group(CreateGroupOptions {
            name: "研发".into(),
            group_type: "FIXED".into(),
            owner: None,
            group_vo: Some(
                json!({ "workDayClassList": [0, 11, 0, 0, 0, 0, 0], "defaultClassId": 11 }),
            ),
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_call(
        &c,
        W,
        "create_group_setting",
        json!({ "groupVO": { "workDayClassList": [0, 11, 0, 0, 0, 0, 0], "defaultClassId": 11,
            "name": "研发", "type": "FIXED" } }),
    );
    c.lock().unwrap().clear();
    for vo in [
        json!({}),
        json!({ "workDayClassList": [], "defaultClassId": 1 }),
        json!({ "workDayClassList": [1] }),
    ] {
        let r = b
            .attendance().create_group(CreateGroupOptions {
                name: "x".into(),
                group_type: "FIXED".into(),
                owner: None,
                group_vo: Some(vo),
            })
            .await;
        assert!(!r.ok);
    }
    assert!(
        !b.attendance().create_group(CreateGroupOptions {
            name: "x".into(),
            group_type: "OTHER".into(),
            ..Default::default()
        })
        .await
        .ok
    );
    none(&c);

    let r = b
        .attendance().update_group(UpdateGroupOptions {
            group_id: 5,
            enable_outside_check: Some(true),
            class_ids: Some(vec![json!(11), json!(12)]),
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    assert_call(
        &c,
        W,
        "update_group_setting",
        json!({ "groupId": 5, "groupVO": { "enableOutsideCheck": true, "classIds": [11, 12], "id": 5 } }),
    );
    c.lock().unwrap().clear();
    assert!(
        !b.attendance().update_group(UpdateGroupOptions {
            group_id: 5,
            ..Default::default()
        })
        .await
        .ok
    );
    none(&c);
}

/* ---------------- 统计 / 规则 / 设置 ---------------- */

#[tokio::test]
async fn summary_and_rules() {
    let (b, c) = fixed(json!({ "success": true, "result": { "workDays": 20 } }));
    let r = b.attendance().get_summary("u1", "2026-04-01", "month").await;
    assert_eq!(r.data.unwrap(), json!({ "value": { "workDays": 20 } }));
    assert_call(
        &c,
        W,
        "get_user_attendance_summary",
        json!({ "userId": "u1", "queryDate": APR1, "statsType": "month" }),
    );
    c.lock().unwrap().clear();
    assert!(
        !b.attendance().get_summary("u1", "2026-04-01", "year")
            .await
            .ok
    );
    none(&c);

    let r = b.attendance().get_rules("2026-03-14").await;
    assert!(r.ok);
    assert_call(
        &c,
        "attendance",
        "query_attendance_group_or_rules",
        json!({ "date": "2026-03-14 00:00:00" }),
    );
}

#[tokio::test]
async fn self_setting_get_validates_scene() {
    let (b, c) = fixed(
        json!({ "success": true, "result": { "userId": "u1", "fastCheckLateNeedConfirm": true } }),
    );
    let r = b.attendance().get_self_setting("fastCheck", "u1").await;
    assert!(r.ok, "{r:?}");
    assert_call(
        &c,
        W,
        "query_self_setting",
        json!({ "RuleMcpQuerySelfSettingRequest": { "settingScene": "fastCheck", "userId": "u1" } }),
    );
    assert_eq!(
        b.attendance().get_self_setting("lackRemind", "u1")
            .await
            .error_code
            .as_deref(),
        Some("setting_scene_mismatch")
    );
    assert_eq!(
        b.attendance().get_self_setting("fastCheck", "u2")
            .await
            .error_code
            .as_deref(),
        Some("object_identity_mismatch")
    );
    let (b, _) =
        fixed(json!({ "success": true, "result": { "userId": "u1", "checkResultMsg": 1.5 } }));
    assert_eq!(
        b.attendance().get_self_setting("checkResultNotify", "u1")
            .await
            .error_code
            .as_deref(),
        Some("malformed_setting")
    );
}

#[tokio::test]
async fn self_setting_save() {
    let (b, c) = fixed(json!({ "success": true, "result": true }));
    let r = b
        .attendance().save_self_setting(SaveSelfSettingOptions {
            setting_scene: "fastCheck".into(),
            user: "u1".into(),
            onduty_check_type: Some(3),
            voice_remind_switch: Some(true),
            ..Default::default()
        })
        .await;
    assert!(r.ok, "{r:?}");
    assert_call(
        &c,
        W,
        "save_self_setting",
        json!({ "RuleMcpSaveSelfSettingRequest": { "settingScene": "fastCheck", "userId": "u1",
            "ondutyCheckType": 3, "voiceRemindSwitch": true } }),
    );
    c.lock().unwrap().clear();
    let r = b
        .attendance().save_self_setting(SaveSelfSettingOptions {
            setting_scene: "fastCheck".into(),
            user: "u1".into(),
            check_result_msg: Some(1),
            ..Default::default()
        })
        .await;
    assert!(r.error.unwrap().contains("--check-result-msg"));
    let r = b
        .attendance().save_self_setting(SaveSelfSettingOptions {
            setting_scene: "lackRemind".into(),
            user: "u1".into(),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    none(&c);
}

#[tokio::test]
async fn global_setting_get_and_save() {
    let (b, c) = fixed(json!({ "success": true, "result": { "fastCheckCorp": true } }));
    assert!(
        b.attendance().get_global_setting("fastCheck", "全公司")
            .await
            .ok
    );
    assert_call(
        &c,
        W,
        "query_global_setting",
        json!({ "RuleMcpQueryGlobalSettingRequest": { "settingScene": "fastCheck" } }),
    );
    c.lock().unwrap().clear();
    assert!(
        !b.attendance().get_global_setting("fastCheck", "部门")
            .await
            .ok
    );
    none(&c);

    let r = b
        .attendance().save_global_setting(SaveGlobalSettingOptions {
            setting_scene: "bossAttendStatNotify".into(),
            scope: "所有人".into(),
            boss_daily_report_type: Some(1),
            boss_weekly_report_type: Some(3),
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    assert_call(
        &c,
        W,
        "save_global_setting",
        json!({ "RuleMcpSaveGlobalSettingRequest": { "settingScene": "bossAttendStatNotify",
            "bossDailyReportType": 1, "bossWeeklyReportType": 3 } }),
    );
    c.lock().unwrap().clear();
    let r = b
        .attendance().save_global_setting(SaveGlobalSettingOptions {
            setting_scene: "fastCheck".into(),
            scope: "所有人".into(),
            lack_remind_corp: Some(true),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    none(&c);
}

/* ---------------- 报表 ---------------- */

#[tokio::test]
async fn report_queries() {
    let (b, c) = fixed(json!({ "success": true, "result": { "columns": [] } }));
    assert!(b.attendance().list_report_columns().await.ok);
    assert_call(&c, W, "get_report_columns", json!({}));
    c.lock().unwrap().clear();

    let r = b
        .attendance().query_report_data(QueryReportDataOptions {
            users: s(&["u1"]),
            columns: s(&["1", " 2 "]),
            start: "2026-04-01 00:00:00".into(),
            end: "2026-04-30 23:59:59".into(),
        })
        .await;
    assert_eq!(r.data.unwrap(), json!({ "value": { "columns": [] } }));
    assert_call(
        &c,
        W,
        "get_report_columns_value",
        json!({ "McpQueryParam": { "targetUserIds": ["u1"], "columnIds": [1, 2],
            "fromDate": "2026-04-01 00:00:00", "toDate": "2026-04-30 23:59:59" } }),
    );
    c.lock().unwrap().clear();
    assert!(
        !b.attendance().query_report_data(QueryReportDataOptions {
            users: s(&["u1"]),
            columns: s(&["abc"]),
            start: "2026-04-01 00:00:00".into(),
            end: "2026-04-30 23:59:59".into(),
        })
        .await
        .ok
    );
    none(&c);

    let r = b
        .attendance().query_report_leave(QueryReportLeaveOptions {
            users: s(&["u1"]),
            leave_names: vec![],
            start: "2026-04-01 00:00:00".into(),
            end: "2026-04-30 23:59:59".into(),
        })
        .await;
    assert!(r.ok);
    assert_call(
        &c,
        W,
        "get_leave_time_by_leave_names",
        json!({ "McpLeaveQueryParam": { "targetUserIds": ["u1"], "leaveNames": [],
            "fromDate": "2026-04-01 00:00:00", "toDate": "2026-04-30 23:59:59" } }),
    );
}

/* ---------------- 假期 ---------------- */

#[tokio::test]
async fn leave_types_list_requires_codes() {
    let (b, c) =
        fixed(json!({ "success": true, "result": [{ "leaveCode": "a", "leaveName": "年假" }] }));
    let r = b.attendance().list_leave_types().await;
    assert_eq!(r.data.unwrap()["leaveTypes"][0]["leaveName"], "年假");
    assert_call(
        &c,
        W,
        "get_leave_types",
        json!({ "McpLeaveTypeRequest": {} }),
    );
    let (b, _) =
        fixed(json!({ "success": true, "result": [{ "leaveCode": "a" }, { "leaveCode": "a" }] }));
    assert_eq!(
        b.attendance().list_leave_types().await.error_code.as_deref(),
        Some("duplicate_item_identity")
    );
}

#[tokio::test]
async fn leave_balance_and_records() {
    let (b, c) = fixed(json!({ "success": true, "result": [{ "x": 1 }] }));
    assert!(
        b.attendance().get_leave_balance(&s(&["u1"]), Some("L1"))
            .await
            .ok
    );
    assert_call(
        &c,
        W,
        "get_leave_balance_quota",
        json!({ "McpLeaveBalanceRequest": { "targetUserIds": ["u1"], "leaveCode": "L1" } }),
    );
    c.lock().unwrap().clear();
    let r = b
        .attendance().list_leave_records(GetLeaveRecordsOptions {
            user: "u1".into(),
            leave_code: None,
            start: "2026-04-01".into(),
            end: "2026-04-02".into(),
        })
        .await;
    assert_eq!(r.data.unwrap()["records"], json!([{ "x": 1 }]));
    assert_call(
        &c,
        W,
        "get_leave_balance_records_v2",
        json!({ "McpLeaveRecordRequest": { "targetUserId": "u1", "startTimeStamp": APR1, "endTimeStamp": APR1 + DAY } }),
    );
}

#[tokio::test]
async fn update_leave_type_and_balance() {
    let (b, c) = fixed(json!({ "success": true, "result": true }));
    let r = b
        .attendance().update_leave_type(UpdateLeaveTypeOptions {
            leave_code: "L1".into(),
            unit: Some("hour".into()),
            per_hours: Some(0),
            visibility_rules: Some(json!([{ "type": "dept", "visible": ["-1"] }])),
            ..Default::default()
        })
        .await;
    assert!(r.ok);
    assert_call(
        &c,
        W,
        "save_leave_type",
        json!({ "McpSaveLeaveTypeRequest": { "leaveCode": "L1", "leaveUnit": "hour",
            "visibilityRules": [{ "type": "dept", "visible": ["-1"] }] } }),
    );
    c.lock().unwrap().clear();
    for o in [
        UpdateLeaveTypeOptions {
            leave_code: "L1".into(),
            ..Default::default()
        },
        UpdateLeaveTypeOptions {
            leave_code: "L1".into(),
            visibility_rules: Some(json!([])),
            ..Default::default()
        },
        UpdateLeaveTypeOptions {
            leave_code: "L1".into(),
            unit: Some("week".into()),
            ..Default::default()
        },
    ] {
        assert!(!b.attendance().update_leave_type(o).await.ok);
    }
    none(&c);

    let r = b
        .attendance().save_leave_balance(SaveLeaveBalanceOptions {
            target: "u1".into(),
            leave_code: "L1".into(),
            num: 7.5,
            reason: "调整".into(),
            start: Some("2026-04-01".into()),
            end: Some("2026-04-01".into()),
        })
        .await;
    assert!(r.ok);
    assert_call(
        &c,
        W,
        "update_leave_balance",
        json!({ "McpUpdateLeaveBalanceRequest": { "targetUserId": "u1", "leaveCode": "L1",
            "quotaNum": "750", "reason": "调整", "startTime": APR1, "endTime": APR1 + DAY - 1 } }),
    );
}

/* ---------------- 签到 / 改签 ---------------- */

#[tokio::test]
async fn checkin_record() {
    let (b, c) = fixed(json!({ "success": true, "result": { "list": [{ "checkinTime": 1 }] } }));
    let o = GetCheckinRecordOptions {
        operator_corp_id: "corp".into(),
        operator_staff_id: "op".into(),
        staff_ids: s(&["u1"]),
        start: "2026-04-01 00:00:00".into(),
        end: "2026-04-08 00:00:00".into(),
    };
    let r = b.attendance().list_checkin_records(o.clone()).await;
    assert_eq!(r.data.unwrap()["count"], 1);
    assert_call(
        &c,
        W,
        "get_checkin_record",
        json!({ "QueryMcpUserRecordRequest": { "operatorCorpId": "corp", "operatorStaffId": "op",
            "staffIds": ["u1"], "startTime": "2026-04-01 00:00:00", "endTime": "2026-04-08 00:00:00" } }),
    );
    c.lock().unwrap().clear();
    let r = b
        .attendance().list_checkin_records(GetCheckinRecordOptions {
            end: "2026-04-08 00:00:01".into(),
            ..o
        })
        .await;
    assert!(r.error.unwrap().contains("7 天"));
    none(&c);
}

#[tokio::test]
async fn boss_check_prefers_result_id() {
    let (b, c) = fixed(json!({ "success": true, "result": true }));
    let r = b
        .attendance().correct_check_record(BossCheckOptions {
            plan_id: Some("p1".into()),
            result_id: Some("r1".into()),
            time: Some("2026-04-21 08:30".into()),
            result: Some("Normal".into()),
            absent_min: Some(0),
            remark: None,
        })
        .await;
    assert!(r.ok);
    assert_call(
        &c,
        W,
        "boss_check",
        json!({ "BossCheckMcpRequest": { "resultId": "r1", "bossCheckTime": "2026-04-21 08:30",
            "result": "Normal", "absentMin": 0 } }),
    );
    c.lock().unwrap().clear();
    assert!(
        !b.attendance().correct_check_record(BossCheckOptions::default())
            .await
            .ok
    );
    assert!(
        !b.attendance().correct_check_record(BossCheckOptions {
            plan_id: Some("p1".into()),
            result: Some("Bad".into()),
            ..Default::default()
        })
        .await
        .ok
    );
    none(&c);
}
