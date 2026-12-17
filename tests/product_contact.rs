//! `contact` 产品移植的离线测试：假 ToolCaller，断言实际发出的 product / tool / 参数与投影。
use std::sync::{Arc, Mutex};

use dingtalk_bot::dingtalk::{DtError, ToolFuture};
use dingtalk_bot::products::contact::*;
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
            ..Default::default()
        },
        Arc::new(Mock {
            calls: calls.clone(),
            respond: Box::new(f),
        }),
    );
    b.on(|_| {});
    (b, calls)
}

fn ok_bot() -> (DingTalkBot, Calls) {
    bot(false, |_, _| Ok(json!({ "success": true, "result": {} })))
}

fn last(c: &Calls) -> (String, String, Value) {
    c.lock().unwrap().last().cloned().expect("没有发出调用")
}

fn count(c: &Calls) -> usize {
    c.lock().unwrap().len()
}

/* ---------------- 快捷命令 ---------------- */

#[tokio::test]
async fn list_followings_strict_and_filter() {
    let (b, c) = bot(false, |_, _| {
        Ok(json!({ "success": true, "result": { "models": [
            { "openDingTalkId": "o1", "name": "A" }, { "openDingtalkId": "o2" } ] } }))
    });
    let r = b.contact().list_followings(None).await;
    assert!(r.ok, "{:?}", r.error);
    assert_eq!(
        last(&c),
        ("contact".into(), "list_my_followings".into(), json!({}))
    );
    assert_eq!(
        r.data.unwrap(),
        json!({ "count": 2, "followings": [{ "openDingTalkId": "o1" }, { "openDingTalkId": "o2" }] })
    );
    let r = b.contact().list_followings(Some("o2")).await;
    assert_eq!(r.data.unwrap()["count"], 1);
    let r = b.contact().list_followings(Some("  ")).await;
    assert!(!r.ok);
    assert_eq!(count(&c), 2);
}

#[tokio::test]
async fn list_followings_rejects_missing_models() {
    let (b, _) = bot(false, |_, _| Ok(json!({ "success": true, "result": {} })));
    let r = b.contact().list_followings(None).await;
    assert!(!r.ok);
    assert_eq!(r.error_code.as_deref(), Some("missing_collection"));
}

#[tokio::test]
async fn search_user_projects_users() {
    let (b, c) = bot(false, |_, _| {
        Ok(json!({ "success": true, "result": [
            { "name": " 张三 ", "userId": "u1", "title": "", "extra": 1 },
            { "openDingTalkId": "o2", "flowerName": "花" } ] }))
    });
    let r = b.contact().search_users("张三").await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "search_contact_by_key_word".into(),
            json!({ "keyword": "张三" })
        )
    );
    assert_eq!(
        r.data.unwrap(),
        json!({ "count": 2, "users": [{ "name": "张三", "userId": "u1" }, { "flowerName": "花", "openDingTalkId": "o2" }] })
    );
    assert!(!b.contact().search_users(" ").await.ok);
}

#[tokio::test]
async fn search_user_rejects_conflicting_and_duplicate() {
    let (b, _) = bot(false, |_, _| {
        Ok(json!({ "success": true, "errorMsg": "boom", "result": [] }))
    });
    let r = b.contact().search_users("x").await;
    assert_eq!(
        r.error_code.as_deref(),
        Some("conflicting_failure_evidence")
    );
    let (b, _) = bot(false, |_, _| {
        Ok(json!({ "success": true, "result": [{ "userId": "u" }, { "userId": "u" }] }))
    });
    let r = b.contact().search_users("x").await;
    assert_eq!(r.error_code.as_deref(), Some("duplicate_stable_identity"));
}

#[tokio::test]
async fn search_mobile_normalizes_and_handles_no_match() {
    let (b, c) = bot(false, |_, a| {
        if a["mobile"] == "8613800138000" {
            Ok(json!({ "success": true, "result": { "userId": "u1", "orgUserName": "张三" } }))
        } else {
            Ok(json!({ "success": true }))
        }
    });
    let r = b.contact().search_user_by_mobile("+86 138-0013-8000").await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "search_user_by_mobile".into(),
            json!({ "mobile": "8613800138000" })
        )
    );
    assert_eq!(
        r.data.unwrap(),
        json!({ "count": 1, "users": [{ "userId": "u1", "name": "张三" }] })
    );
    let r = b.contact().search_user_by_mobile("0013800138001").await;
    assert_eq!(last(&c).2, json!({ "mobile": "13800138001" }));
    assert_eq!(r.data.unwrap(), json!({ "count": 0, "users": [] }));
    let r = b.contact().search_user_by_mobile("12a45678").await;
    assert_eq!(r.error_code.as_deref(), Some("invalid_mobile"));
    assert!(!b.contact().search_user_by_mobile("12345").await.ok);
    assert_eq!(count(&c), 2);
}

#[tokio::test]
async fn list_roles_flattens_groups() {
    let (b, c) = bot(false, |_, _| {
        Ok(json!({ "success": true, "result": [
            { "groupName": "默认", "labels": [{ "labelId": 11, "name": "管理员" }, { "labelId": null, "name": null }] },
            { "groupName": "财务", "labels": [{ "labelId": "12", "name": " 出纳 " }] } ] }))
    });
    let r = b.contact().list_roles().await;
    assert_eq!(
        last(&c),
        ("contact".into(), "get_org_labels".into(), json!({}))
    );
    assert_eq!(
        r.data.unwrap(),
        json!({ "count": 3, "roles": [
            { "labelId": 11, "labelName": "管理员" }, { "labelId": null, "labelName": null },
            { "labelId": 12, "labelName": "出纳" } ] })
    );
}

#[tokio::test]
async fn list_role_members_and_dept_members() {
    let (b, c) = bot(false, |tool, _| {
        let key = if tool == "get_label_members_by_labelId" {
            "labelUserList"
        } else {
            "deptUserList"
        };
        Ok(json!({ "success": true, key: [
            { "userInfo": { "userId": "u1", "name": "A" } }, { "userInfo": { "userId": "u2" } } ] }))
    });
    let r = b.contact().list_role_members("123").await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "get_label_members_by_labelId".into(),
            json!({ "labelId": "123" })
        )
    );
    assert_eq!(
        r.data.unwrap(),
        json!({ "count": 2, "members": [{ "userId": "u1", "name": "A" }, { "userId": "u2" }] })
    );
    assert_eq!(
        b.contact().list_role_members("0").await.error_code.as_deref(),
        Some("invalid_parameter")
    );

    let r = b.contact().list_dept_members(["1, 2", "3"]).await;
    assert!(r.ok);
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "get_dept_members_by_deptId".into(),
            json!({ "deptIds": ["1", "2", "3"] })
        )
    );
    assert_eq!(
        b.contact().list_dept_members(["1", "1"])
            .await
            .error_code
            .as_deref(),
        Some("duplicate_parameter")
    );
    assert_eq!(
        b.contact().list_dept_members(["x"])
            .await
            .error_code
            .as_deref(),
        Some("invalid_parameter")
    );
    assert_eq!(count(&c), 2);
}

#[tokio::test]
async fn list_sub_depts() {
    let (b, c) = bot(false, |_, _| {
        Ok(
            json!({ "success": true, "result": [{ "deptId": 2, "deptName": "研发" }, { "deptId": 3.0 }] }),
        )
    });
    let r = b.contact().list_sub_depts(1).await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "get_sub_depts_by_dept_id".into(),
            json!({ "deptId": 1 })
        )
    );
    assert_eq!(
        r.data.unwrap(),
        json!({ "count": 2, "depts": [{ "deptId": 2, "deptName": "研发" }, { "deptId": 3 }] })
    );
    assert!(!b.contact().list_sub_depts(0).await.ok);
}

#[tokio::test]
async fn roster_fields_and_roster() {
    let (b, c) = ok_bot();
    assert!(b.contact().list_roster_fields().await.ok);
    assert_eq!(
        last(&c),
        (
            "hrmregister".into(),
            "list_authorized_roster_fields".into(),
            json!({})
        )
    );
    b.contact().get_roster(RosterOptions {
        staff_id: Some("s1".into()),
        fields: Some(vec!["a,b".into(), "c".into()]),
    })
    .await;
    assert_eq!(
        last(&c),
        (
            "hrmregister".into(),
            "get_authorized_emp_rosterInfo".into(),
            json!({ "staffId": "s1", "fieldCodeList": ["a", "b", "c"] })
        )
    );
    b.contact().get_roster(RosterOptions::default()).await;
    assert_eq!(last(&c).2, json!({}));
}

#[tokio::test]
async fn friend_list_pagination() {
    let (b, c) = bot(false, |_, _| {
        Ok(
            json!({ "success": true, "result": { "cursor": 40, "hasMore": true, "friendList": [
            { "openDingTalkId": "o1", "userProfileModel": { "nick": "N" }, "alias": "A", "remark": "", "status": 1, "gmtCreate": 1700 } ] } }),
        )
    });
    let r = b.contact().list_friends(FriendPageOptions::default()).await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "get_friend_list".into(),
            json!({ "cursor": 0, "size": 20 })
        )
    );
    let d = r.data.unwrap();
    assert_eq!(
        d["friends"],
        json!([{ "openDingTalkId": "o1", "nick": "N", "alias": "A", "status": 1, "gmtCreate": 1700 }])
    );
    assert_eq!(
        (
            d["count"].clone(),
            d["cursor"].clone(),
            d["hasMore"].clone()
        ),
        (json!(1), json!(40), json!(true))
    );
    assert_eq!(
        d["meta"]["pagination"],
        json!({ "endpoint_exhausted": false, "next_token": "40" })
    );
    let bad = b
        .contact().list_friends(FriendPageOptions {
            size: Some(101),
            ..Default::default()
        })
        .await;
    assert!(!bad.ok);
    assert_eq!(count(&c), 1);
}

#[tokio::test]
async fn friend_list_rejects_missing_has_more() {
    let (b, _) = bot(false, |_, _| {
        Ok(json!({ "success": true, "result": { "friendList": [] } }))
    });
    let r = b.contact().list_friends(FriendPageOptions::default()).await;
    assert_eq!(r.error_code.as_deref(), Some("malformed_pagination"));
}

#[tokio::test]
async fn friend_request_list() {
    let (b, c) = bot(false, |_, _| {
        Ok(
            json!({ "success": true, "result": { "hasMore": false, "pendingCount": 3, "friendList": [
            { "openDingTalkId": "o1", "status": 1, "remark": "hi", "modifyAt": 5, "isRead": false } ] } }),
        )
    });
    let r = b
        .contact().list_friend_requests(FriendPageOptions::default())
        .await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "get_friend_request_list".into(),
            json!({ "size": 20 })
        )
    );
    let d = r.data.unwrap();
    assert_eq!(d["pendingCount"], 3);
    assert_eq!(
        d["requests"],
        json!([{ "openDingTalkId": "o1", "status": 1, "remark": "hi", "modifyAt": 5, "isRead": false }])
    );
    assert_eq!(
        d["meta"]["pagination"],
        json!({ "endpoint_exhausted": true })
    );
    b.contact().list_friend_requests(FriendPageOptions {
        cursor: Some(7),
        size: Some(50),
    })
    .await;
    assert_eq!(last(&c).2, json!({ "cursor": 7, "size": 50 }));
}

#[tokio::test]
async fn friend_writes() {
    let (b, c) = ok_bot();
    assert!(
        b.contact().send_friend_request(" o1 ", Some("我是 Bob"))
            .await
            .ok
    );
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "send_friend_request".into(),
            json!({ "destOpenDingtalkId": "o1", "remark": "我是 Bob" })
        )
    );
    b.contact().accept_friend_request("o2", Some("Alice")).await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "accept_friend_request".into(),
            json!({ "targetOpenDingtalkId": "o2", "alias": "Alice" })
        )
    );
    b.contact().reject_friend_request("o3").await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "remove_friend_request".into(),
            json!({ "targetOpenDingtalkId": "o3" })
        )
    );
    b.contact().remove_friend("o4").await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "remove_friend".into(),
            json!({ "targetOpenDingtalkId": "o4" })
        )
    );
    assert!(!b.contact().remove_friend(" ").await.ok);
    assert_eq!(count(&c), 4);
}

#[tokio::test]
async fn writes_respect_dry_run() {
    let (b, c) = bot(true, |_, _| Ok(json!({ "success": true })));
    let r = b.contact().send_friend_request("o1", None).await;
    assert!(r.ok && r.dry_run);
    assert_eq!(r.arguments.unwrap(), json!({ "destOpenDingtalkId": "o1" }));
    let r = b.contact().list_org_invites(OrgListOptions::default()).await;
    assert!(r.dry_run);
    assert_eq!(r.data.unwrap()["tool"], "list_team_invite");
    let r = b.contact().get_open_dingtalk_id("13800138000").await;
    assert!(r.dry_run);
    assert_eq!(count(&c), 0);
}

/* ---------------- user ---------------- */

#[tokio::test]
async fn user_reads() {
    let (b, c) = ok_bot();
    b.contact().get_current_user().await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "get_current_user_profile".into(),
            json!({})
        )
    );
    b.contact().get_user_by_dingtalk_id(" zhangsan ").await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "get_user_id_by_dingtalk_id".into(),
            json!({ "dingtalk_id": "zhangsan" })
        )
    );
    b.contact().get_user_by_open_dingtalk_id("od1").await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "get_user_id_by_open_dingtalk_id".into(),
            json!({ "open_dingtalk_id": "od1" })
        )
    );
    b.contact().get_open_dingtalk_id("13800138000").await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "get_open_dingtalk_id".into(),
            json!({ "keyword": "13800138000" })
        )
    );
    b.contact().get_users(["u1, 'u2'", "u3"]).await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "get_user_info_by_user_ids".into(),
            json!({ "user_id_list": ["u1", "u2", "u3"] })
        )
    );
    assert!(!b.contact().get_users(["me"]).await.ok);
    assert!(!b.contact().get_user_by_dingtalk_id(" ").await.ok);
    assert_eq!(count(&c), 5);
}

#[tokio::test]
async fn user_writes() {
    let (b, c) = ok_bot();
    b.contact().invite_user("张三", "138", None).await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "add_employee".into(),
            json!({ "orgUserName": "张三", "orgUserMobile": "138", "depts": null })
        )
    );
    b.contact().invite_user("张三", "138", Some(vec![json!({ "deptId": 1 })]))
        .await;
    assert_eq!(last(&c).2["depts"], json!([{ "deptId": 1 }]));
    b.contact().update_user(UserUpdateOptions {
        user_id: "u1".into(),
        org_user_name: Some("张三三".into()),
        master_user_id: Some("  ".into()),
        ..Default::default()
    })
    .await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "employee_update".into(),
            json!({ "userId": "u1", "orgUserName": "张三三" })
        )
    );
    assert!(
        !b.contact().update_user(UserUpdateOptions {
            user_id: "u1".into(),
            ..Default::default()
        })
        .await
        .ok
    );
    b.contact().update_my_profile(Some("昵称"), None).await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "self_user_profile_update".into(),
            json!({ "nick": "昵称" })
        )
    );
    assert!(!b.contact().update_my_profile(None, Some(" ")).await.ok);
    b.contact().update_user_status("u1", "居家办公中").await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "user_ownness_update".into(),
            json!({ "userId": "u1", "ownnessText": "居家办公中" })
        )
    );
    assert_eq!(count(&c), 5);
}

#[tokio::test]
async fn dismission_search() {
    let (b, c) = ok_bot();
    b.contact().list_dismissed_users(DismissionSearchOptions {
        name: Some("张三".into()),
        start: Some("2026-01-01".into()),
        end: Some("2026-03-31".into()),
        depts: vec![1, 2],
        hide_retirement: Some(false),
        ..Default::default()
    })
    .await;
    let (p, t, a) = last(&c);
    assert_eq!(
        (p.as_str(), t.as_str()),
        ("hrmregister", "query_dismission_employee_list")
    );
    assert_eq!(
        a,
        json!({ "searchVO": { "empName": "张三", "startDate": 1767196800000i64, "endDate": 1774972799000i64,
            "depts": [1, 2], "hideRetirement": false }, "pageNum": 1, "pageSize": 20 })
    );
    let r = b
        .contact().list_dismissed_users(DismissionSearchOptions {
            start: Some("2026-01-01".into()),
            ..Default::default()
        })
        .await;
    assert!(!r.ok);
    assert_eq!(count(&c), 1);
}

/* ---------------- label ---------------- */

#[tokio::test]
async fn label_commands() {
    let (b, c) = ok_bot();
    b.contact().get_label(["管理员,财务"]).await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "search_label_by_name".into(),
            json!({ "labelNames": ["管理员", "财务"] })
        )
    );
    b.contact().create_label("管理员", "role", Some(12)).await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "add_label".into(),
            json!({ "parentId": 12, "labelModel": { "name": "管理员" } })
        )
    );
    b.contact().create_label("管理层", "group", None).await;
    assert_eq!(last(&c).2["parentId"], -1);
    let before = count(&c);
    assert!(!b.contact().create_label("x", "role", None).await.ok);
    assert!(!b.contact().create_label("x", "group", Some(1)).await.ok);
    assert!(!b.contact().create_label("x", "tag", None).await.ok);
    assert_eq!(count(&c), before);
    b.contact().update_label(5, "新名").await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "update_label".into(),
            json!({ "labelId": 5, "label": { "name": "新名" } })
        )
    );
    b.contact().delete_label(5).await;
    assert_eq!(
        last(&c),
        ("contact".into(), "delete_label".into(), json!({ "id": 5 }))
    );
    b.contact().add_label_members(&[1, 2], ["u1,u2"]).await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "add_label_members".into(),
            json!({ "labelIds": [1, 2], "staffIds": ["u1", "u2"] })
        )
    );
    b.contact().remove_label_members(&[1], ["u1"]).await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "remove_label_members".into(),
            json!({ "labelIds": [1], "staffIds": ["u1"] })
        )
    );
    b.contact().update_label_member_scope("u1", 9, &[1, 2]).await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "update_label_member_scope".into(),
            json!({ "staffId": "u1", "labelId": 9, "deptIds": [1, 2] })
        )
    );
}

/* ---------------- dept ---------------- */

#[tokio::test]
async fn dept_commands() {
    let (b, c) = ok_bot();
    b.contact().search_depts("技术部").await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "search_dept_by_keyword".into(),
            json!({ "query": "技术部" })
        )
    );
    b.contact().get_dept_info(12).await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "get_dept_info_by_dept_id".into(),
            json!({ "deptId": 12 })
        )
    );
    b.contact().create_dept(DeptCreateOptions {
        name: "新部门".into(),
        create_dept_group: Some(false),
        parent: Some(3),
    })
    .await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "department_create".into(),
            json!({ "deptName": "新部门", "createDeptGroup": false, "superDeptId": 3 })
        )
    );
    assert!(
        !b.contact().create_dept(DeptCreateOptions {
            name: "x".into(),
            ..Default::default()
        })
        .await
        .ok
    );
    b.contact().update_dept(12, "改名", None).await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "department_update".into(),
            json!({ "deptId": 12, "deptName": "改名" })
        )
    );
    b.contact().set_dept_invite_audit(12, true, Some(true)).await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "set_dept_apply_audit".into(),
            json!({ "deptId": 12, "auditType": 0, "empApplyJoinDept": true })
        )
    );
}

/* ---------------- org ---------------- */

#[tokio::test]
async fn org_commands() {
    let (b, c) = ok_bot();
    b.contact().create_org("我的企业", "张三").await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "org_create".into(),
            json!({ "orgName": "我的企业", "creatorUsername": "张三" })
        )
    );
    b.contact().set_org_invite_switch(OrgInviteSwitchOptions {
        open: true,
        link_invite: Some(false),
        ..Default::default()
    })
    .await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "set_org_invite_switch".into(),
            json!({ "open": true, "linkInviteSwitch": false })
        )
    );
    b.contact().set_org_invite_audit(false).await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "set_org_apply_audit".into(),
            json!({ "auditType": 1 })
        )
    );
    b.contact().get_org_invite_info().await;
    assert_eq!(
        last(&c),
        ("contact".into(), "get_org_invite_info".into(), json!({}))
    );
    b.contact().approve_org_application(7).await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "approve_org_apply".into(),
            json!({ "id": 7 })
        )
    );
    b.contact().reject_org_application(7, "不符合").await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "reject_org_apply".into(),
            json!({ "id": 7, "reason": "不符合" })
        )
    );
    b.contact().block_org_application(8, "骚扰").await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "block_org_apply".into(),
            json!({ "id": 8, "reason": "骚扰" })
        )
    );
    b.contact().remove_org_application(9).await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "remove_org_apply".into(),
            json!({ "id": 9 })
        )
    );
    assert!(!b.contact().reject_org_application(7, " ").await.ok);
}

#[tokio::test]
async fn org_lists_project_pagination() {
    let (b, c) = bot(false, |_, _| {
        Ok(
            json!({ "success": true, "result": { "list": [{ "id": 1 }], "hasMore": true, "nextCursor": 20 } }),
        )
    });
    let r = b
        .contact().list_org_applications(OrgListOptions {
            status: Some(0),
            size: Some(50),
            cursor: Some(10),
        })
        .await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "query_org_apply_list".into(),
            json!({ "status": 0, "size": 50, "cursor": 10 })
        )
    );
    let d = r.data.unwrap();
    assert_eq!(d["result"], json!({ "list": [{ "id": 1 }] }));
    assert_eq!(
        d["meta"]["pagination"],
        json!({ "endpoint_exhausted": false, "next_token": "20" })
    );
    b.contact().list_org_invites(OrgListOptions::default()).await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "list_team_invite".into(),
            json!({ "status": 1, "size": 20 })
        )
    );
    assert!(
        !b.contact().list_org_invites(OrgListOptions {
            status: Some(0),
            ..Default::default()
        })
        .await
        .ok
    );
    let (b, _) = bot(false, |_, _| {
        Ok(json!({ "success": true, "result": { "hasMore": true } }))
    });
    let r = b.contact().list_org_invites(OrgListOptions::default()).await;
    assert_eq!(r.error_code.as_deref(), Some("pagination_inconsistent"));
}

/* ---------------- account / exclusive-account / ext-field ---------------- */

#[tokio::test]
async fn account_commands() {
    let (b, c) = ok_bot();
    b.contact().create_account(AccountCreateOptions {
        org_user_name: "张三".into(),
        login_id: "zs001".into(),
        email: Some("a@b.c".into()),
        dept_ids: Some(vec![1, 2]),
        send_pwd_via_sms: Some(true),
        ..Default::default()
    })
    .await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "exclusive_account_create".into(),
            json!({ "orgUserName": "张三", "loginId": "zs001", "sendPwdViaSms": true, "email": "a@b.c", "deptIds": [1, 2] })
        )
    );
    b.contact().update_account(AccountUpdateOptions {
        user_id: "u1".into(),
        nick: Some("N".into()),
        depts: Some(vec![json!({ "deptId": 1 })]),
        ..Default::default()
    })
    .await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "exclusive_account_user_update".into(),
            json!({ "userId": "u1", "depts": [{ "deptId": 1 }], "nick": "N" })
        )
    );
    b.contact().disable_exclusive_account("u1").await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "exclusive_account_set_status".into(),
            json!({ "uesrId": "u1", "status": "disable" })
        )
    );
    b.contact().enable_exclusive_account("u1").await;
    assert_eq!(last(&c).2, json!({ "uesrId": "u1", "status": "enable" }));
}

#[tokio::test]
async fn ext_field_commands() {
    let (b, c) = ok_bot();
    b.contact().list_ext_fields().await;
    assert_eq!(
        last(&c),
        ("contact".into(), "get_org_ext_fields".into(), json!({}))
    );
    b.contact().create_ext_field("职级").await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "add_org_ext_attrs".into(),
            json!({ "orgEmpAttrModels": [{ "name": "职级", "orgSelfTag": 1, "newAdd": true }] })
        )
    );
    b.contact().update_ext_field("rank", Some(0), true, false)
        .await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "update_org_ext_attrs".into(),
            json!({ "orgEmpAttrModels": [{ "code": "rank", "orgSelfTag": 0, "clientDisplay": true, "isSearch": false }] })
        )
    );
    b.contact().delete_ext_field("rank", None).await;
    assert_eq!(
        last(&c),
        (
            "contact".into(),
            "remove_org_ext_attrs".into(),
            json!({ "orgEmpAttrModels": [{ "code": "rank", "orgSelfTag": 1, "toDelete": true }] })
        )
    );
}
