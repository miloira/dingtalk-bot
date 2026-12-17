//! dws `attendance` 产品（考勤）：打卡结果 / 流水、审批单、排班、班次、补卡与加班规则、考勤组、
//! 统计摘要、个人与全局规则设置、报表、假期余额、签到记录与 BOSS 改签。
//!
//! 移植自 dws `internal/shortcut/attendance/{attendance,common}.go`（`attendance +xxx` 快捷命令）、
//! `internal/shortcut/smart/{my_attendance,this_month_attendance,attendance_strict}.go`
//! （`attendance +my-attendance` / `+this-month`）与 `internal/helpers/attendance.go`
//! （`attendance record get` 等原子命令）。快捷命令和原子命令都有的合并成一个方法，按快捷命令的
//! 参数、校验与响应校验实现；只有原子命令的按原子命令实现。方法注释第一行标了对应的 dws 命令。
//!
//! 大部分工具在 `attendance-wukong` 服务上；`get_user_attendance_record`、`batch_get_employee_shifts`、
//! `query_attendance_group_or_rules` 在 `attendance` 服务上。日期按东八区解析（dws 用本机时区）。
//!
//! 返回值：
//! - 集合类命令：`{count, <集合名>, complete, ...}`（dws `attendanceCollectionPayload`）；
//! - 详情类命令：`{value: {...}}`；
//! - dws 直接透传的命令：工具原始返回。
//!
//! 写操作走 [`crate::DingTalkBot::write`]（受 dry_run 控制、写日志）；读操作不受 dry_run 影响。

use std::collections::HashSet;

use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, TimeZone};
use serde_json::{json, Map, Value};

use crate::bot::{ApiResult, DingTalkBot, WriteMeta};
use crate::dingtalk::DtResult;
use crate::products::oa::common::{as_int, cst, fail, post_write, rerr, trim_list, verr};

type Obj = Map<String, Value>;

/// 大部分考勤工具所在的 MCP 服务。
const W: &str = "attendance-wukong";
/// `get_user_attendance_record` / `batch_get_employee_shifts` / `query_attendance_group_or_rules` 所在服务。
const D: &str = "attendance";

const SETTING_SCENES: &[&str] = &[
    "checkRemind",
    "fastCheck",
    "checkResultNotify",
    "lackRemind",
    "personalAttendStatNotify",
    "bossAttendStatNotify",
];

/* ------------------------------------------------------------------ */
/* 选项                                                                */
/* ------------------------------------------------------------------ */

/// `list_check_results` 选项（`attendance +check-result` / `attendance check result`）。
#[derive(Debug, Clone, Default)]
pub struct CheckResultOptions {
    /// 用户 userId 列表（必填，不能重复、不能带首尾空白，最多 100 个）
    pub users: Vec<String>,
    /// 开始日期 YYYY-MM-DD（必填）
    pub start: String,
    /// 结束日期 YYYY-MM-DD（必填，不能早于开始日期，跨度不超过 1 个月）
    pub end: String,
    /// 偏移量，默认 0，不能小于 0
    pub offset: Option<i64>,
    /// 每页条数，默认 100，范围 1..=1000
    pub limit: Option<i64>,
}

/// `list_check_records` 选项（`attendance +check-record` / `attendance check record`）。
#[derive(Debug, Clone, Default)]
pub struct CheckRecordOptions {
    /// 用户 userId 列表（必填，不能重复）
    pub users: Vec<String>,
    /// 开始日期 YYYY-MM-DD（必填）
    pub start: String,
    /// 结束日期 YYYY-MM-DD（必填，跨度不超过 1 个月）
    pub end: String,
}

/// `list_approvals` 选项（`attendance +list-approve` / `attendance approve list`）。
#[derive(Debug, Clone, Default)]
pub struct ListApproveOptions {
    /// 用户 userId 列表（必填，不能重复）
    pub users: Vec<String>,
    /// 审批类型（必填）：overtime/加班、trip/travel/出差/外出、leave/请假、patch/补卡；映射后不能重复
    pub types: Vec<String>,
    /// 开始日期 YYYY-MM-DD（必填）
    pub start: String,
    /// 结束日期 YYYY-MM-DD（必填，不能早于开始日期）
    pub end: String,
}

/// `calculate_approval_duration` 选项（`attendance +calculate-approve-duration`）。
#[derive(Debug, Clone, Default)]
pub struct CalculateApproveDurationOptions {
    /// 审批业务类型 1..=8（必填）：1 加班、2 普通审批、3 请假、4 补卡、5 外出、6 换班、7 考勤证明、8 单次外出
    pub biz_type: i64,
    /// 普通审批场景的原始审批子类型（可选）
    pub approve_biz_type: Option<String>,
    /// 时长模式 1..=5（必填）：1 天、2 半天、3 小时、4 半小时、5 分钟
    pub duration_mode: i64,
    /// 开始时间 YYYY-MM-DD 或 yyyy-MM-dd HH:mm:ss（必填）
    pub start: String,
    /// 结束时间（必填，不得早于开始时间）
    pub end: String,
    /// 半天模式开始时段 AM / PM（duration_mode=2 时必填）
    pub half_start: Option<String>,
    /// 半天模式结束时段 AM / PM（duration_mode=2 时必填）
    pub half_end: Option<String>,
    /// 审批业务标签（可选）
    pub push_tag: Option<String>,
    /// 业务请求唯一标识（可选）
    pub request_id: Option<String>,
    /// 是否使用新版加班规则（可选）
    pub new_overtime: Option<bool>,
    /// 出差、外出等场景的同行人 userId（可选，不能重复）
    pub principal_users: Vec<String>,
    /// 是否按自然日计算（可选）
    pub nature_day: Option<bool>,
    /// 提议总时长（小时，大于 0 的数字字符串），仅 duration_mode=3
    pub duration_in_hour: Option<String>,
    /// 提议总时长（天，大于 0 的数字字符串），仅 duration_mode=1/2
    pub duration_in_day: Option<String>,
    /// 多日逐日明细 JSON 数组，每项含 workDate 与 durationInHour 或 durationInDay
    pub detail_list: Option<Value>,
    /// 明细修改日 yyyy-MM-dd HH:mm:ss（可选）
    pub modified_date: Option<String>,
}

/// `get_check_companion_schedules` 选项（`attendance +check-companion-schedules`）。
#[derive(Debug, Clone, Default)]
pub struct CheckCompanionSchedulesOptions {
    /// 审批类型：1 出差 / 2 外出（必填）
    pub approve_type: i64,
    /// 时间段开始时间列表（必填），YYYY-MM-DD 或 yyyy-MM-dd HH:mm:ss，与 ends 一一对应
    pub starts: Vec<String>,
    /// 时间段结束时间列表（必填），数量与 starts 一致
    pub ends: Vec<String>,
    /// 同行人 userId 列表（可选）
    pub principal_users: Vec<String>,
    /// 审批时长单位：DAY / HOUR（必填）
    pub duration_unit: String,
}

/// `get_schedule` 选项（`attendance +get-schedule` / `attendance schedule get`）。
#[derive(Debug, Clone, Default)]
pub struct GetScheduleOptions {
    /// 用户 userId 列表（必填，不能重复）
    pub users: Vec<String>,
    /// 开始 YYYY-MM-DD 或 yyyy-MM-dd HH:mm:ss（必填）
    pub start: String,
    /// 结束 YYYY-MM-DD（按当天最后一毫秒）或 yyyy-MM-dd HH:mm:ss（必填）
    pub end: String,
}

/// `search_classes` 选项（`attendance +search-class` / `attendance class search`）。
#[derive(Debug, Clone, Default)]
pub struct SearchClassOptions {
    /// 班次名称关键字（可选）
    pub query: Option<String>,
    /// 班次类型：ALL / MINE_OWN（可选）
    pub filter_type: Option<String>,
    /// 页码，默认 1
    pub page: Option<i64>,
    /// 每页条数，默认 20，范围 1..=200
    pub limit: Option<i64>,
}

/// `create_class` 选项（`attendance +create-class` / `attendance class create`）。
#[derive(Debug, Clone, Default)]
pub struct CreateClassOptions {
    /// 班次名称（必填）
    pub name: String,
    /// 班次负责人 userId（可选）
    pub owner: Option<String>,
    /// 完整 TopAtClassVO 对象，必须含 sections；checkTime 可写 "HH:mm"，自动转毫秒
    pub class_vo: Value,
}

/// `update_class` 选项（`attendance +update-class` / `attendance class update`）。
#[derive(Debug, Clone, Default)]
pub struct UpdateClassOptions {
    /// 班次 ID（必填）
    pub class_id: i64,
    /// 班次名称（不传保持原值）
    pub name: Option<String>,
    /// 班次负责人 userId（不传保持原值）
    pub owner: Option<String>,
    /// 完整 TopAtClassVO 对象（可选）
    pub class_vo: Option<Value>,
}

/// 补卡 / 加班规则搜索选项（`attendance +search-adjustment-rule` / `+search-overtime-rule`）。
#[derive(Debug, Clone, Default)]
pub struct RuleSearchOptions {
    /// 规则名称关键字（可选）
    pub query: Option<String>,
    /// 页码，默认 1
    pub page: Option<i64>,
    /// 每页条数，默认 20，范围 1..=200
    pub limit: Option<i64>,
}

/// `search_groups` 选项（`attendance +search-group` / `attendance group search`）。
#[derive(Debug, Clone, Default)]
pub struct SearchGroupOptions {
    /// 考勤组名称关键字（可选）
    pub query: Option<String>,
    /// 考勤组类型：FIXED / TURN / NONE（可选）
    pub group_type: Option<String>,
    /// 是否查询地理定位和 Wifi 名称（可选）
    pub query_position: Option<bool>,
    /// 是否查询蓝牙设备列表（可选）
    pub query_ble: Option<bool>,
    /// 页码，默认 1
    pub page: Option<i64>,
    /// 每页条数，默认 20，范围 1..=200
    pub limit: Option<i64>,
}

/// `get_group_filtered` 选项（`attendance +get-group-filtered` / `attendance group filtered-get`）。
#[derive(Debug, Clone, Default)]
pub struct GetGroupFilteredOptions {
    /// 考勤组 ID（必填）
    pub group_id: i64,
    /// 是否查询成员
    pub member: bool,
    /// 是否查询打卡地址
    pub position: bool,
    /// 是否查询打卡 Wifi
    pub wifi: bool,
    /// 是否查询打卡蓝牙
    pub bles: bool,
}

/// `update_group_members` 选项（`attendance +update-group-members` / `attendance group update-members`）。
#[derive(Debug, Clone, Default)]
pub struct UpdateGroupMembersOptions {
    /// 考勤组 ID（必填）
    pub group_id: i64,
    /// 添加考勤人员 userId
    pub add_users: Vec<String>,
    /// 删除考勤人员 userId
    pub remove_users: Vec<String>,
    /// 添加无需考勤人员 userId
    pub add_extra_users: Vec<String>,
    /// 删除无需考勤人员 userId
    pub remove_extra_users: Vec<String>,
    /// 添加考勤部门 ID（全公司根部门为 -1）
    pub add_depts: Vec<String>,
    /// 删除考勤部门 ID
    pub remove_depts: Vec<String>,
}

/// `create_group` 选项（`attendance +create-group` / `attendance group create`）。
#[derive(Debug, Clone, Default)]
pub struct CreateGroupOptions {
    /// 考勤组名称（必填）
    pub name: String,
    /// 考勤组类型：FIXED / TURN / NONE（必填）
    pub group_type: String,
    /// 主负责人 userId（可选）
    pub owner: Option<String>,
    /// 完整 groupVO 对象（FIXED 时须含 workDayClassList 和 defaultClassId）
    pub group_vo: Option<Value>,
}

/// `update_group` 选项（`attendance +update-group` / `attendance group update`）。
#[derive(Debug, Clone, Default)]
pub struct UpdateGroupOptions {
    /// 考勤组 ID（必填）
    pub group_id: i64,
    /// 考勤组名称
    pub name: Option<String>,
    /// 考勤组类型：FIXED / TURN / NONE
    pub group_type: Option<String>,
    /// 主负责人 userId
    pub owner: Option<String>,
    /// 是否允许外勤打卡
    pub enable_outside_check: Option<bool>,
    /// 所选班次 ID 列表
    pub class_ids: Option<Vec<Value>>,
    /// 完整 groupVO 对象，用于修改复杂子对象
    pub group_vo: Option<Value>,
}

/// `query_report_data` 选项（`attendance +query-report-data` / `attendance report query-data`）。
#[derive(Debug, Clone, Default)]
pub struct QueryReportDataOptions {
    /// 目标用户 userId（必填，最多 20 人）
    pub users: Vec<String>,
    /// 字段 ID 列表（必填，数字，可用 `list_report_columns` 获取）
    pub columns: Vec<String>,
    /// 开始时间 yyyy-MM-dd HH:mm:ss（必填）
    pub start: String,
    /// 结束时间 yyyy-MM-dd HH:mm:ss（必填，跨度不超过 32 天）
    pub end: String,
}

/// `query_report_leave` 选项（`attendance +query-report-leave` / `attendance report query-leave`）。
#[derive(Debug, Clone, Default)]
pub struct QueryReportLeaveOptions {
    /// 目标用户 userId（必填，最多 20 人）
    pub users: Vec<String>,
    /// 假期类型名称（不填查询所有）
    pub leave_names: Vec<String>,
    /// 开始时间 yyyy-MM-dd HH:mm:ss（必填）
    pub start: String,
    /// 结束时间 yyyy-MM-dd HH:mm:ss（必填）
    pub end: String,
}

/// `list_leave_records` 选项（`attendance +get-leave-records` / `attendance vacation records`）。
#[derive(Debug, Clone, Default)]
pub struct GetLeaveRecordsOptions {
    /// 目标员工 userId（必填）
    pub user: String,
    /// 假期规则 code（不传查询所有）
    pub leave_code: Option<String>,
    /// 开始日期 YYYY-MM-DD（必填）
    pub start: String,
    /// 结束日期 YYYY-MM-DD（必填）
    pub end: String,
}

/// `update_leave_type` 选项（`attendance +update-leave-type` / `attendance vacation update-type`）。
/// 至少要指定一个更新字段。
#[derive(Debug, Clone, Default)]
pub struct UpdateLeaveTypeOptions {
    /// 假期编码（必填）
    pub leave_code: String,
    /// 假期名称
    pub name: Option<String>,
    /// 假期单位：day / halfDay / hour
    pub unit: Option<String>,
    /// 是否带薪
    pub paid: Option<bool>,
    /// 一天折算小时数（大于 0 才会发送）
    pub per_hours: Option<i64>,
    /// 新员工请假规则：entry / formal（空字符串表示“已指定但不发送”）
    pub when_can_leave: Option<String>,
    /// 适用范围规则数组，如 `[{"type":"dept","visible":["-1"]}]`；`Value::Null` 表示“已指定但不发送”
    pub visibility_rules: Option<Value>,
}

/// `save_leave_balance` 选项（`attendance +save-leave-balance` / `attendance vacation save-balance`）。
#[derive(Debug, Clone, Default)]
pub struct SaveLeaveBalanceOptions {
    /// 目标员工 userId（必填）
    pub target: String,
    /// 假期编码（必填）
    pub leave_code: String,
    /// 余额数量（8 天传 8，7.5 天传 7.5）；发送时 ×100 取整
    pub num: f64,
    /// 变更原因（必填，最长 100 字符）
    pub reason: String,
    /// 有效期开始日期 YYYY-MM-DD（可选）
    pub start: Option<String>,
    /// 有效期结束日期 YYYY-MM-DD（可选，按当天最后一毫秒）
    pub end: Option<String>,
}

/// `list_checkin_records` 选项（`attendance +get-checkin-record` / `attendance checkin records`）。
#[derive(Debug, Clone, Default)]
pub struct GetCheckinRecordOptions {
    /// 操作者企业 ID（必填）
    pub operator_corp_id: String,
    /// 操作者员工 ID（必填）
    pub operator_staff_id: String,
    /// 目标员工 ID 列表（必填，最多 100 人，不能重复）
    pub staff_ids: Vec<String>,
    /// 开始时间 yyyy-MM-dd HH:mm:ss（必填）
    pub start: String,
    /// 结束时间 yyyy-MM-dd HH:mm:ss（必填，跨度最多 7 天）
    pub end: String,
}

/// `correct_check_record` 选项（`attendance +boss-check` / `attendance boss-check`）。
#[derive(Debug, Clone, Default)]
pub struct BossCheckOptions {
    /// 排班 ID（与 result_id 至少一个）
    pub plan_id: Option<String>,
    /// 打卡结果 ID（优先使用）
    pub result_id: Option<String>,
    /// 新打卡时间 yyyy-MM-dd HH:mm
    pub time: Option<String>,
    /// 打卡结果：Normal / TimesResultA..F
    pub result: Option<String>,
    /// 缺勤时长（分钟）
    pub absent_min: Option<i64>,
    /// 备注（最长 500 字符）
    pub remark: Option<String>,
}

/// `calculate_leave_duration` 选项（`attendance approve leave-duration`）。
#[derive(Debug, Clone, Default)]
pub struct LeaveDurationOptions {
    /// 假期类型编码（必填）
    pub leave_code: String,
    /// 开始时间（必填，须以 yyyy-MM-dd 开头；格式随模板 unit）
    pub start: String,
    /// 结束时间（必填，格式同 start）
    pub end: String,
    /// 发起人 userId（缺省为当前登录用户）
    pub user: Option<String>,
}

/// `get_leave_check` 选项（`attendance approve leave-check`）。
#[derive(Debug, Clone, Default)]
pub struct LeaveCheckOptions {
    /// 假期类型编码（必填）
    pub leave_code: String,
    /// 审批模板 processCode（必填）
    pub process_code: String,
    /// 开始时间（必填，须以 yyyy-MM-dd 开头）
    pub start: String,
    /// 结束时间（必填）
    pub end: String,
    /// 时长（天），取自 `calculate_leave_duration` 的 durationInDay（必填）
    pub duration_day: Option<f64>,
    /// 时长（小时），取自 `calculate_leave_duration` 的 durationInHour（必填）
    pub duration_hour: Option<f64>,
    /// 发起人 userId（可选）
    pub user: Option<String>,
    /// 修改已有实例时的原实例 ID（可选）
    pub proc_inst_id: Option<String>,
}

/// `list_shifts` 选项（`attendance shift list`）。
#[derive(Debug, Clone, Default)]
pub struct ListShiftsOptions {
    /// 用户 ID 列表（必填，最多 50 个；去空白、去空项）
    pub users: Vec<String>,
    /// 开始日期 YYYY-MM-DD（必填）
    pub start: String,
    /// 结束日期 YYYY-MM-DD（必填，间隔不超过 7 天）
    pub end: String,
}

/// `save_self_setting` 选项（`attendance selfsetting save`）。
/// 只能更新当前登录用户本人；按 setting_scene 至少传一个该场景的字段，传了别的场景的字段会报错。
#[derive(Debug, Clone, Default)]
pub struct SaveSelfSettingOptions {
    /// 设置场景（必填）：checkRemind / fastCheck / checkResultNotify / lackRemind / personalAttendStatNotify / bossAttendStatNotify
    pub setting_scene: String,
    /// 当前登录用户本人的 userId（必填）
    pub user: String,
    /// checkRemind：打卡提醒 DING 渠道设置对象，如 `{"onDutyRemind":{"openRemind":true,"remindMinutes":10}}`
    pub check_remind_setting: Option<Value>,
    /// checkRemind：工作通知渠道上班打卡提醒开关
    pub check_remind_user_on_duty: Option<bool>,
    /// checkRemind：工作通知渠道下班打卡提醒开关
    pub check_remind_user_off_duty: Option<bool>,
    /// checkRemind：PC 端弹窗上班打卡提醒开关
    pub enable_onduty_check_remind_of_pc: Option<bool>,
    /// checkRemind：PC 端弹窗下班打卡提醒开关
    pub enable_offduty_check_remind_of_pc: Option<bool>,
    /// fastCheck：上班极速打卡方式（1 提醒打卡、2 不提醒且不自动打卡、3 自动打卡）
    pub onduty_check_type: Option<i64>,
    /// fastCheck：下班极速打卡方式
    pub offduty_check_type: Option<i64>,
    /// fastCheck：上班打卡提醒开始时间（分钟）
    pub onduty_remind_start_min: Option<i64>,
    /// fastCheck：上班打卡提醒结束时间（分钟）
    pub onduty_remind_end_min: Option<i64>,
    /// fastCheck：下班打卡提醒开始时间（分钟）
    pub offduty_remind_start_min: Option<i64>,
    /// fastCheck：下班打卡提醒结束时间（分钟）
    pub offduty_remind_end_min: Option<i64>,
    /// fastCheck：迟到时是否需要二次确认
    pub fast_check_late_need_confirm: Option<bool>,
    /// fastCheck：是否允许用户更新下班打卡设置
    pub can_update_off_duty: Option<bool>,
    /// fastCheck：提示音开关
    pub voice_remind_switch: Option<bool>,
    /// fastCheck：震动提醒开关
    pub vibration_remind_switch: Option<bool>,
    /// checkResultNotify：打卡结果通知开关（0 关闭、1 开启）
    pub check_result_msg: Option<i64>,
    /// lackRemind：缺卡提醒待办渠道（0 关闭、1 开启）
    pub lack_send_todo_msg: Option<i64>,
    /// lackRemind：缺卡提醒工作通知渠道（0 关闭、1 开启）
    pub lack_remind_user: Option<i64>,
    /// personalAttendStatNotify：个人日报推送开关（0 关闭、1 开启）
    pub person_daily_report_switch: Option<i64>,
    /// personalAttendStatNotify：个人周报渠道（0 全关、1 工作通知、2 钉邮、3 两者）
    pub person_week_report_type: Option<i64>,
    /// personalAttendStatNotify：个人月报渠道
    pub person_month_report_type: Option<i64>,
    /// bossAttendStatNotify：团队日报推送开始时间（分钟，-1 关闭）
    pub boss_push_start_min: Option<i64>,
    /// bossAttendStatNotify：团队周报渠道
    pub boss_week_report_type: Option<i64>,
    /// bossAttendStatNotify：团队月报渠道
    pub boss_month_report_type: Option<i64>,
}

/// `save_global_setting` 选项（`attendance globalsetting save`，仅管理员）。
#[derive(Debug, Clone, Default)]
pub struct SaveGlobalSettingOptions {
    /// 设置场景（必填），取值同 [`SaveSelfSettingOptions::setting_scene`]
    pub setting_scene: String,
    /// 全局范围确认（必填）：企业 / 全公司 / 所有人
    pub scope: String,
    /// checkRemind：打卡提醒企业总开关
    pub check_remind_corp: Option<bool>,
    /// checkRemind：打卡提醒 PC 端弹窗企业总开关
    pub check_remind_pc_corp: Option<bool>,
    /// fastCheck：极速打卡企业总开关
    pub fast_check_corp: Option<bool>,
    /// checkResultNotify：打卡结果通知企业总开关
    pub enable_check_cert_push: Option<bool>,
    /// lackRemind：缺卡提醒企业总开关
    pub lack_remind_corp: Option<bool>,
    /// personalAttendStatNotify：个人日报企业总开关
    pub enable_personal_daily_report: Option<bool>,
    /// personalAttendStatNotify：个人周报企业开关（钉邮渠道）
    pub enable_personal_weekly_report: Option<bool>,
    /// personalAttendStatNotify：个人周报企业开关（工作通知渠道）
    pub enable_personal_weekly_report_card: Option<bool>,
    /// personalAttendStatNotify：个人月报企业总开关
    pub enable_personal_monthly_report: Option<bool>,
    /// bossAttendStatNotify：团队日报渠道（0 全关、1 开启）
    pub boss_daily_report_type: Option<i64>,
    /// bossAttendStatNotify：团队周报渠道（0 全关、1 工作通知、2 钉邮、3 两者）
    pub boss_weekly_report_type: Option<i64>,
    /// bossAttendStatNotify：团队月报渠道
    pub boss_monthly_report_type: Option<i64>,
}

/* ------------------------------------------------------------------ */
/* 时间解析（dws dayMillis / dayDateTime / flexMillis / dateToMillis）   */
/* ------------------------------------------------------------------ */

/// 按模板检查字符形态：`d` 表示数字，其余字符原样匹配（对齐 Go 固定宽度布局）。
fn shape(s: &str, pat: &str) -> bool {
    s.len() == pat.len()
        && s.bytes().zip(pat.bytes()).all(|(c, p)| {
            if p == b'd' {
                c.is_ascii_digit()
            } else {
                c == p
            }
        })
}

fn parse_day(s: &str) -> Option<NaiveDate> {
    let s = s.trim();
    if !shape(s, "dddd-dd-dd") {
        return None;
    }
    NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()
}

fn parse_dt(s: &str) -> Option<NaiveDateTime> {
    let s = s.trim();
    if !shape(s, "dddd-dd-dd dd:dd:dd") {
        return None;
    }
    NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").ok()
}

fn ms(n: NaiveDateTime) -> i64 {
    cst()
        .from_local_datetime(&n)
        .single()
        .map(|t| t.timestamp_millis())
        .unwrap_or_default()
}

fn midnight(d: NaiveDate) -> NaiveDateTime {
    d.and_hms_opt(0, 0, 0).unwrap()
}

const DAY_ERR: &str = "日期格式错误，应为 YYYY-MM-DD（如 2026-04-01）";
const FLEX_ERR: &str = "日期格式错误，应为 YYYY-MM-DD 或 yyyy-MM-dd HH:mm:ss";

/// dws `dayMillis`。
fn day_millis(s: &str) -> DtResult<i64> {
    parse_day(s)
        .map(|d| ms(midnight(d)))
        .ok_or_else(|| verr(DAY_ERR))
}

/// dws `dayDateTime`：YYYY-MM-DD → "YYYY-MM-DD 00:00:00"。
fn day_datetime(s: &str) -> DtResult<String> {
    parse_day(s)
        .map(|d| midnight(d).format("%Y-%m-%d %H:%M:%S").to_string())
        .ok_or_else(|| verr(DAY_ERR))
}

fn flex(s: &str) -> Option<NaiveDateTime> {
    parse_dt(s).or_else(|| parse_day(s).map(midnight))
}

/// dws `flexMillis`。
fn flex_millis(s: &str) -> DtResult<i64> {
    flex(s).map(ms).ok_or_else(|| verr(FLEX_ERR))
}

/// dws `flexDateTime`。
fn flex_datetime(s: &str) -> DtResult<String> {
    flex(s)
        .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string())
        .ok_or_else(|| verr(FLEX_ERR))
}

/// dws `dateToMillis`：纯日期在 end_of_day 时取当天最后一毫秒。
fn date_to_millis(s: &str, end_of_day: bool) -> DtResult<i64> {
    if let Some(t) = parse_dt(s) {
        return Ok(ms(t));
    }
    if let Some(d) = parse_day(s) {
        let start = ms(midnight(d));
        return Ok(if end_of_day {
            start + 86_400_000 - 1
        } else {
            start
        });
    }
    Err(verr(FLEX_ERR))
}

/// Go `time.AddDate(0, n, 0)`：月份溢出的日子顺延到下个月（1 月 31 日 + 1 月 = 3 月 3 日）。
fn add_months(d: NaiveDate, n: i32) -> NaiveDate {
    let total = d.year() * 12 + d.month0() as i32 + n;
    let (y, m0) = (total.div_euclid(12), total.rem_euclid(12));
    let first = NaiveDate::from_ymd_opt(y, m0 as u32 + 1, 1).unwrap_or(d);
    first + Duration::days(d.day() as i64 - 1)
}

/// dws `attendanceValidateMonthRange`。
fn validate_month_range(start: &str, end: &str) -> DtResult<()> {
    let s = parse_day(start).ok_or_else(|| verr("--start 日期格式错误，应为 YYYY-MM-DD"))?;
    let e = parse_day(end).ok_or_else(|| verr("--end 日期格式错误，应为 YYYY-MM-DD"))?;
    if e < s {
        return Err(verr("--end 不能早于 --start"));
    }
    if e > add_months(s, 1) {
        return Err(verr("--start 到 --end 的跨度不能超过 1 个月"));
    }
    Ok(())
}

/// dws `convertClassCheckTime`：sections[*].times[*] 与 setting.topRestTimeList[*] 里的 "HH:mm"
/// checkTime 转成 1970-01-01 HH:mm（东八区）的毫秒数。
fn convert_class_check_time(vo: &mut Obj) {
    fn one(obj: &mut Obj) {
        let Some(Value::String(ct)) = obj.get("checkTime") else {
            return;
        };
        let ct = ct.trim().to_string();
        let parsed = (shape(&ct, "dd:dd") || shape(&ct, "d:dd"))
            .then(|| chrono::NaiveTime::parse_from_str(&ct, "%H:%M").ok())
            .flatten();
        if let Some(t) = parsed {
            let n = NaiveDate::from_ymd_opt(1970, 1, 1).unwrap().and_time(t);
            // Go 把 float64 整数编码成不带小数点的数字，这里直接发整数。
            obj.insert("checkTime".into(), json!(ms(n)));
        }
    }
    if let Some(Value::Array(sections)) = vo.get_mut("sections") {
        for sec in sections {
            if let Some(Value::Array(times)) = sec.get_mut("times") {
                for t in times {
                    if let Value::Object(m) = t {
                        one(m);
                    }
                }
            }
        }
    }
    if let Some(Value::Object(setting)) = vo.get_mut("setting") {
        if let Some(Value::Array(list)) = setting.get_mut("topRestTimeList") {
            for item in list {
                if let Value::Object(m) = item {
                    one(m);
                }
            }
        }
    }
}

/* ------------------------------------------------------------------ */
/* 参数校验                                                            */
/* ------------------------------------------------------------------ */

fn req_str(v: &str, flag: &str) -> DtResult<()> {
    if v.trim().is_empty() {
        Err(verr(format!("缺少必填参数 --{flag}")))
    } else {
        Ok(())
    }
}

fn req_list(v: &[String], flag: &str) -> DtResult<()> {
    if v.is_empty() {
        Err(verr(format!("缺少必填参数 --{flag}")))
    } else {
        Ok(())
    }
}

/// 枚举参数（dws Flag.Enum）：传了非空值时必须是可选值之一。
fn check_enum(v: Option<&str>, flag: &str, allowed: &[&str]) -> DtResult<()> {
    match v {
        Some(s) if !s.is_empty() && !allowed.contains(&s) => Err(verr(format!(
            "--{flag} 的值 {s:?} 无效，可选值: {}",
            allowed.join(", ")
        ))),
        _ => Ok(()),
    }
}

fn non_empty(v: &Option<String>) -> Option<&str> {
    v.as_deref().filter(|s| !s.is_empty())
}

/// dws `attendanceValidateUserIDs`。
fn validate_user_ids(values: &[String], maximum: usize) -> DtResult<()> {
    if values.is_empty() {
        return Err(verr("用户 ID 列表不能为空"));
    }
    if maximum > 0 && values.len() > maximum {
        return Err(verr(format!("用户 ID 数量不能超过 {maximum}")));
    }
    let mut seen = HashSet::new();
    for v in values {
        let t = v.trim();
        if t.is_empty() {
            return Err(verr("用户 ID 不能为空字符串"));
        }
        if v != t {
            return Err(verr("用户 ID 不能包含首尾空白"));
        }
        if !seen.insert(t) {
            return Err(verr("用户 ID 不能重复"));
        }
    }
    Ok(())
}

/// dws `attendancePageInput`。
fn page_input(page: Option<i64>, limit: Option<i64>) -> DtResult<(i64, i64)> {
    let (page, limit) = (page.unwrap_or(1), limit.unwrap_or(20));
    if page < 1 {
        return Err(verr("--page 必须大于等于 1"));
    }
    if !(1..=200).contains(&limit) {
        return Err(verr("--limit 必须在 1 到 200 之间"));
    }
    Ok((page, limit))
}

/// dws `approveTypeMapping`（query_user_approve 的 bizType）。
fn approve_biz_type(s: &str) -> Option<i64> {
    Some(match s {
        "overtime" | "加班" => 1,
        "trip" | "travel" | "business_trip" | "business-trip" | "出差" | "外出" => 2,
        "leave" | "请假" => 3,
        "patch" | "repair_check" | "repair-check" | "补卡" => 4,
        _ => return None,
    })
}

/// dws `approveTemplateTypeMapping`（query_at_approve_template 的 approveType）。
fn approve_template_type(s: &str) -> Option<&'static str> {
    Some(match s {
        "repair_check" | "repair-check" | "patch" | "补卡" => "REPAIR_CHECK",
        "leave" | "请假" => "LEAVE",
        "overtime" | "加班" => "OVERTIME",
        "travel" | "外出" => "TRAVEL",
        "out" | "trip" | "business_trip" | "business-trip" | "出差" => "OUT",
        _ => return None,
    })
}

fn positive_finite_str(s: &str) -> bool {
    s.parse::<f64>().is_ok_and(|v| v.is_finite() && v > 0.0)
}

/// dws `attendancePositiveFiniteNumber`。
fn positive_finite(v: &Value) -> Result<(), &'static str> {
    match v {
        Value::String(s) => {
            if positive_finite_str(s) {
                Ok(())
            } else {
                Err("必须为大于 0 的有限数字")
            }
        }
        Value::Number(n) => match n.as_f64() {
            Some(f) if f.is_finite() && f > 0.0 => Ok(()),
            _ => Err("必须为大于 0 的有限数字"),
        },
        _ => Err("必须为数字或数字字符串"),
    }
}

/* ------------------------------------------------------------------ */
/* 响应校验（dws responsecheck + attendance/common.go）                 */
/* ------------------------------------------------------------------ */

fn op(product: &str, tool: &str) -> String {
    format!("{product}/{tool}")
}

/// dws `responsecheck.RequireSuccess`。
fn require_success<'a>(data: &'a Value, _op: &str) -> DtResult<&'a Obj> {
    let m = data.as_object().filter(|m| !m.is_empty()).ok_or_else(|| {
        rerr(
            "empty_tool_response",
            "服务返回空响应，无法证明调用成功或结果确实为空",
        )
    })?;
    let env = match m.get("content") {
        Some(Value::Object(c)) => c,
        _ => m,
    };
    match env.get("success") {
        None => Err(rerr(
            "missing_success",
            "响应缺少 success 业务状态，无法证明调用成功",
        )),
        Some(Value::Bool(true)) => Ok(env),
        Some(Value::Bool(false)) => {
            let msg = ["errorMessage", "errorMsg", "message", "error"]
                .iter()
                .find_map(|k| {
                    env.get(*k)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or("服务明确返回 success=false");
            Err(rerr("remote_failure", msg))
        }
        Some(_) => Err(rerr("malformed_success", "响应 success 字段不是布尔值")),
    }
}

/// dws `responsecheck.RequireResult`。
fn require_result<'a>(data: &'a Value, op: &str) -> DtResult<&'a Value> {
    let env = require_success(data, op)?;
    match env.get("result") {
        None | Some(Value::Null) => Err(rerr("missing_result", "成功响应缺少非空 result 字段")),
        Some(v) => Ok(v),
    }
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// dws `responsecheck.RequireObjectResult`。
fn require_object_result<'a>(data: &'a Value, op: &str) -> DtResult<&'a Obj> {
    let r = require_result(data, op)?;
    r.as_object().ok_or_else(|| {
        rerr(
            "malformed_result",
            format!("响应 result 应为对象，实际为 {}", type_name(r)),
        )
    })
}

/// dws `responsecheck.RequireSingleObjectResult`：result 为对象或单元素对象数组，且非空。
fn require_single_object(data: &Value, op: &str) -> DtResult<Obj> {
    let r = require_result(data, op)?;
    let obj = match r {
        Value::Object(m) => m,
        Value::Array(a) => {
            if a.len() != 1 {
                return Err(rerr(
                    "unexpected_detail_count",
                    format!("详情响应应唯一，实际返回 {} 项", a.len()),
                ));
            }
            a[0].as_object().ok_or_else(|| {
                rerr(
                    "malformed_result",
                    format!("详情响应 result[0] 应为对象，实际为 {}", type_name(&a[0])),
                )
            })?
        }
        other => {
            return Err(rerr(
                "malformed_result",
                format!(
                    "详情响应 result 应为对象或单元素对象数组，实际为 {}",
                    type_name(other)
                ),
            ))
        }
    };
    if obj.is_empty() {
        return Err(rerr(
            "empty_result_object",
            "成功响应的详情对象为空，无法证明资源读取成功",
        ));
    }
    Ok(obj.clone())
}

fn lookup<'a>(m: &'a Obj, path: &str) -> Option<&'a Value> {
    let mut cur: Option<&Value> = None;
    for (i, seg) in path.split('.').enumerate() {
        let obj = if i == 0 { Some(m) } else { cur?.as_object() };
        cur = Some(obj?.get(seg)?);
    }
    cur
}

/// dws `responsecheck.RequireObjectCollection`：取第一个存在的路径，必须是非空对象数组。
fn require_collection(data: &Value, op: &str, paths: &[&str]) -> DtResult<Vec<Obj>> {
    let env = require_success(data, op)?;
    for path in paths {
        let Some(v) = lookup(env, path) else { continue };
        let arr = v.as_array().ok_or_else(|| {
            rerr(
                "malformed_collection",
                format!("响应 {path} 应为数组，实际为 {}", type_name(v)),
            )
        })?;
        return arr
            .iter()
            .enumerate()
            .map(|(i, item)| match item {
                Value::Object(o) if !o.is_empty() => Ok(o.clone()),
                _ => Err(rerr(
                    "malformed_item",
                    format!("响应 {path}[{i}] 不是非空对象"),
                )),
            })
            .collect();
    }
    Err(rerr(
        "missing_collection",
        "成功响应缺少已审核的结果数组；不能把未知响应结构当作空结果",
    ))
}

/// dws `attendancePositiveInteger`。
fn positive_int(v: Option<&Value>) -> Option<i64> {
    v.and_then(as_int).filter(|i| *i > 0)
}

fn nested<'a>(m: &'a Obj, path: &[&str]) -> Option<&'a Value> {
    let (first, rest) = path.split_first()?;
    let mut cur = m.get(*first)?;
    for k in rest {
        cur = cur.as_object()?.get(*k)?;
    }
    Some(cur)
}

/// dws `attendanceValidatePositiveIntegerIDs`。
fn validate_positive_ids(items: &[Obj], path: &[&str]) -> DtResult<()> {
    let mut seen = HashSet::new();
    for (i, item) in items.iter().enumerate() {
        let v = nested(item, path)
            .ok_or_else(|| rerr("missing_item_identity", format!("第 {i} 项缺少稳定 ID")))?;
        let id = positive_int(Some(v)).ok_or_else(|| {
            rerr(
                "invalid_item_identity",
                format!("第 {i} 项稳定 ID 必须是大于 0 的整数"),
            )
        })?;
        if !seen.insert(id) {
            return Err(rerr(
                "duplicate_item_identity",
                format!("第 {i} 项稳定 ID 重复"),
            ));
        }
    }
    Ok(())
}

/// dws `attendanceValidateExpectedStrings`。
fn validate_expected_strings(items: &[Obj], field: &str, expected: &str) -> DtResult<()> {
    let expected = expected.trim();
    let mut seen = HashSet::new();
    for (i, item) in items.iter().enumerate() {
        let v = item
            .get(field)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if v.is_empty() {
            return Err(rerr(
                "invalid_item_identity",
                format!("第 {i} 项 {field} 必须是非空字符串"),
            ));
        }
        if !expected.is_empty() && v != expected {
            return Err(rerr(
                "item_identity_mismatch",
                format!("第 {i} 项 {field} 与请求不一致"),
            ));
        }
        if !seen.insert(v.to_string()) {
            return Err(rerr(
                "duplicate_item_identity",
                format!("第 {i} 项 {field} 重复"),
            ));
        }
    }
    Ok(())
}

/// dws `attendanceValidateApproveTemplates`（会把 processCode 去空白）。
fn validate_approve_templates(items: &mut [Obj], expected: &str) -> DtResult<()> {
    let expected = expected.trim();
    let mut seen = HashSet::new();
    for (i, item) in items.iter_mut().enumerate() {
        let raw = item.get("processCode").ok_or_else(|| {
            rerr(
                "missing_item_identity",
                format!("第 {i} 项缺少稳定 processCode"),
            )
        })?;
        let code = raw.as_str().map(str::trim).unwrap_or_default().to_string();
        if code.is_empty() {
            return Err(rerr(
                "invalid_item_identity",
                format!("第 {i} 项 processCode 必须是非空字符串"),
            ));
        }
        item.insert("processCode".into(), json!(code));
        if !seen.insert(code) {
            return Err(rerr(
                "duplicate_item_identity",
                format!("第 {i} 项 processCode 重复"),
            ));
        }
        if item.get("approveType").and_then(Value::as_str) != Some(expected) {
            return Err(rerr(
                "request_identity_mismatch",
                format!("第 {i} 项 approveType 与请求不一致"),
            ));
        }
        let url = item
            .get("submitUrl")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if url.is_empty() {
            return Err(rerr(
                "malformed_item",
                format!("第 {i} 项缺少非空 submitUrl"),
            ));
        }
    }
    Ok(())
}

/// dws `attendanceValidateUserAndTimeBinding`。
fn validate_user_time_binding(
    items: &[Obj],
    users: &[String],
    user_field: &str,
    time_field: &str,
    start: i64,
    end: i64,
) -> DtResult<()> {
    let users: HashSet<&str> = users.iter().map(String::as_str).collect();
    for (i, item) in items.iter().enumerate() {
        let raw = item.get(user_field).ok_or_else(|| {
            rerr(
                "missing_request_binding",
                format!("第 {i} 项缺少用户身份回显"),
            )
        })?;
        let u = raw.as_str().map(str::trim).unwrap_or_default();
        if u.is_empty() {
            return Err(rerr(
                "malformed_request_binding",
                format!("第 {i} 项用户身份回显必须是非空字符串"),
            ));
        }
        if !users.contains(u) {
            return Err(rerr(
                "request_identity_mismatch",
                format!("第 {i} 项用户身份不在请求集合中"),
            ));
        }
        let raw = item
            .get(time_field)
            .ok_or_else(|| rerr("missing_request_binding", format!("第 {i} 项缺少时间回显")))?;
        let ts = positive_int(Some(raw)).ok_or_else(|| {
            rerr(
                "malformed_request_binding",
                format!("第 {i} 项时间回显必须是大于 0 的整数毫秒时间戳"),
            )
        })?;
        if ts < start || ts > end {
            return Err(rerr(
                "request_range_mismatch",
                format!("第 {i} 项时间不在请求范围内"),
            ));
        }
    }
    Ok(())
}

/// dws `attendanceValidateApprovalBinding`。
fn validate_approval_binding(
    items: &[Obj],
    users: &[String],
    types: &[i64],
    start: i64,
    end: i64,
) -> DtResult<()> {
    let users: HashSet<&str> = users.iter().map(String::as_str).collect();
    for (i, item) in items.iter().enumerate() {
        let u = item
            .get("userId")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if u.is_empty() {
            return Err(rerr(
                "missing_request_binding",
                format!("第 {i} 项缺少用户身份回显"),
            ));
        }
        if !users.contains(u) {
            return Err(rerr(
                "request_identity_mismatch",
                format!("第 {i} 项用户身份不在请求集合中"),
            ));
        }
        let biz = positive_int(item.get("bizType")).ok_or_else(|| {
            rerr(
                "missing_request_binding",
                format!("第 {i} 项缺少审批类型回显"),
            )
        })?;
        if !types.contains(&biz) {
            return Err(rerr(
                "request_type_mismatch",
                format!("第 {i} 项审批类型不在请求集合中"),
            ));
        }
        let b = positive_int(item.get("beginTime"));
        let e = positive_int(item.get("endTime"));
        match (b, e) {
            (Some(b), Some(e)) if e >= b && e >= start && b <= end => {}
            _ => {
                return Err(rerr(
                    "request_range_mismatch",
                    format!("第 {i} 项审批时间不与请求范围相交"),
                ))
            }
        }
    }
    Ok(())
}

/// dws `attendancePageEvidence`：返回 (complete, extra)。
fn page_evidence(data: &Value, op: &str, page: i64, limit: i64, n: i64) -> DtResult<(bool, Obj)> {
    if page < 1 || limit < 1 || n < 0 || n > limit {
        return Err(rerr(
            "invalid_pagination_request",
            "页码、页大小或当前项数无效",
        ));
    }
    let result = require_object_result(data, op)?;
    let mut extra = Obj::new();
    extra.insert("page".into(), json!(page));
    extra.insert("limit".into(), json!(limit));
    if let Some(raw) = result.get("currentPage") {
        let cp = as_int(raw).ok_or_else(|| {
            rerr(
                "invalid_pagination_evidence",
                "服务端 currentPage 必须是整数",
            )
        })?;
        if cp != page {
            return Err(rerr(
                "pagination_page_mismatch",
                "服务端 currentPage 与请求页码不一致",
            ));
        }
    }
    let mut evidence: Vec<bool> = Vec::new();
    let mut total_page: Option<i64> = None;
    let mut total_count: Option<i64> = None;
    if let Some(raw) = result.get("totalPage") {
        let tp = as_int(raw)
            .ok_or_else(|| rerr("invalid_pagination_evidence", "服务端 totalPage 必须是整数"))?;
        if tp < 0 {
            return Err(rerr(
                "invalid_pagination_evidence",
                "服务端 totalPage 不能为负数",
            ));
        }
        extra.insert("totalPage".into(), json!(tp));
        total_page = Some(tp);
        if tp == 0 {
            if page != 1 || n != 0 {
                return Err(rerr(
                    "pagination_count_mismatch",
                    "totalPage=0 只允许第一页为空",
                ));
            }
            evidence.push(true);
        } else {
            if page > tp {
                return Err(rerr(
                    "pagination_page_out_of_range",
                    "请求页码超过服务端 totalPage",
                ));
            }
            evidence.push(page == tp);
        }
    }
    if let Some(raw) = result.get("totalCount") {
        let tc = as_int(raw).ok_or_else(|| {
            rerr(
                "invalid_pagination_evidence",
                "服务端 totalCount 必须是整数",
            )
        })?;
        if tc < 0 {
            return Err(rerr(
                "invalid_pagination_evidence",
                "服务端 totalCount 不能为负数",
            ));
        }
        extra.insert("totalCount".into(), json!(tc));
        total_count = Some(tc);
        if tc > 0 && n == 0 {
            return Err(rerr(
                "empty_page_with_nonzero_total",
                "totalCount>0 但当前集合为空，不能证明前进或终止",
            ));
        }
        let page_start = (page - 1) * limit;
        if page_start > tc || page_start + n > tc {
            return Err(rerr(
                "pagination_count_mismatch",
                "当前页项数与 totalCount/page/limit 矛盾",
            ));
        }
        evidence.push(page * limit >= tc);
    }
    let Some(&complete) = evidence.first() else {
        return Err(rerr(
            "missing_pagination_evidence",
            "分页响应缺少 totalCount/totalPage，无法证明当前页是否完整",
        ));
    };
    if evidence.iter().any(|c| *c != complete) {
        return Err(rerr(
            "conflicting_pagination_evidence",
            "服务端 totalCount 与 totalPage 对当前页是否完成给出矛盾证据",
        ));
    }
    if let (Some(tp), Some(tc)) = (total_page, total_count) {
        let expected = if tc > 0 { (tc + limit - 1) / limit } else { 0 };
        if tp != expected {
            return Err(rerr(
                "pagination_total_mismatch",
                "totalPage 与 totalCount/limit 矛盾",
            ));
        }
    }
    if !complete && n == 0 {
        return Err(rerr(
            "pagination_no_progress",
            "未完成页没有返回任何稳定项，无法安全前进",
        ));
    }
    if !complete && n != limit {
        return Err(rerr(
            "pagination_short_page",
            "未完成页返回项数小于 limit，与继续分页证据矛盾",
        ));
    }
    if complete {
        if let Some(tc) = total_count {
            if (page - 1) * limit + n != tc {
                return Err(rerr(
                    "pagination_count_mismatch",
                    "终止页项数未精确覆盖 totalCount",
                ));
            }
        }
    }
    if !complete {
        extra.insert("nextPage".into(), json!(page + 1));
    }
    Ok((complete, extra))
}

/// dws `attendanceCollectionPayload`：`{count, <collection>, complete, ...extra}`。
fn collection_payload(collection: &str, items: Vec<Obj>, complete: bool, extra: Obj) -> Value {
    let mut m = Obj::new();
    m.insert("count".into(), json!(items.len()));
    m.insert(
        collection.into(),
        Value::Array(items.into_iter().map(Value::Object).collect()),
    );
    m.insert("complete".into(), json!(complete));
    for (k, v) in extra {
        m.insert(k, v);
    }
    Value::Object(m)
}

fn first_of<'a>(m: &'a Obj, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| m.get(*k))
}

fn unwrap_vo<'a>(m: &'a Obj, key: &str, msg: impl FnOnce() -> String) -> DtResult<&'a Obj> {
    match m.get(key) {
        None => Ok(m),
        Some(Value::Object(vo)) if !vo.is_empty() => Ok(vo),
        Some(_) => Err(rerr("malformed_item", msg())),
    }
}

/// dws `searchClassProject`：`result.items[*](.shiftVO)` → `{classId, name, ownerName}`。
fn project_classes(data: &Value, op: &str) -> DtResult<Vec<Obj>> {
    let raw = require_collection(data, op, &["result.items"])?;
    let mut out = Vec::with_capacity(raw.len());
    for (i, item) in raw.iter().enumerate() {
        let m = unwrap_vo(item, "shiftVO", || {
            format!("result.items[{i}].shiftVO 不是非空对象")
        })?;
        let id = positive_int(first_of(m, &["id", "classId", "class_id"])).ok_or_else(|| {
            rerr(
                "missing_item_identity",
                format!("result.items[{i}] 缺少班次 ID"),
            )
        })?;
        let mut row = Obj::new();
        row.insert("classId".into(), json!(id));
        if let Some(v) = first_of(m, &["name", "className", "class_name"]) {
            row.insert("name".into(), v.clone());
        }
        if let Some(v) = first_of(m, &["ownerName", "owner_name", "owner"]) {
            row.insert("ownerName".into(), v.clone());
        }
        out.push(row);
    }
    validate_positive_ids(&out, &["classId"])?;
    Ok(out)
}

/// dws `searchRuleProject`：`<path>[*](.entityVO)` → `{ruleId, name}`。
fn project_rules(data: &Value, op: &str, path: &str) -> DtResult<Vec<Obj>> {
    let raw = require_collection(data, op, &[path])?;
    let mut out = Vec::with_capacity(raw.len());
    for (i, item) in raw.iter().enumerate() {
        let m = unwrap_vo(item, "entityVO", || {
            format!("规则结果第 {i} 项 entityVO 不是非空对象")
        })?;
        let id = positive_int(first_of(
            m,
            &["id", "ruleId", "rule_id", "adjustmentId", "overtimeId"],
        ))
        .ok_or_else(|| {
            rerr(
                "missing_item_identity",
                format!("规则结果第 {i} 项缺少规则 ID"),
            )
        })?;
        let mut row = Obj::new();
        row.insert("ruleId".into(), json!(id));
        if let Some(v) = first_of(m, &["name", "ruleName", "rule_name"]) {
            row.insert("name".into(), v.clone());
        }
        out.push(row);
    }
    validate_positive_ids(&out, &["ruleId"])?;
    Ok(out)
}

/// dws `searchGroupProject`：`result.items[*]` → `{groupId, name, type}`。
fn project_groups(data: &Value, op: &str) -> DtResult<Vec<Obj>> {
    let raw = require_collection(data, op, &["result.items"])?;
    let mut out = Vec::with_capacity(raw.len());
    for (i, m) in raw.iter().enumerate() {
        let id = match first_of(m, &["id", "groupId", "group_id"]) {
            Some(v) if !v.is_null() => v.clone(),
            _ => {
                return Err(rerr(
                    "missing_item_identity",
                    format!("result.items[{i}] 缺少考勤组 ID"),
                ))
            }
        };
        let mut row = Obj::new();
        row.insert("groupId".into(), id);
        if let Some(v) = first_of(m, &["name", "groupName", "group_name"]) {
            row.insert("name".into(), v.clone());
        }
        if let Some(v) = first_of(m, &["type", "groupType", "group_type"]) {
            row.insert("type".into(), v.clone());
        }
        out.push(row);
    }
    Ok(out)
}

/// dws `attendanceValidateSelfSetting`。
fn validate_self_setting(value: &Obj, user: &str, scene: &str) -> DtResult<()> {
    let user = user.trim();
    if user.is_empty() {
        return Err(rerr("object_identity_mismatch", "请求 userId 不能为空"));
    }
    match value.get("userId").and_then(Value::as_str) {
        Some(u) if !u.is_empty() && u == user => {}
        _ => {
            return Err(rerr(
                "object_identity_mismatch",
                "响应 userId 与请求用户不一致",
            ))
        }
    }
    let int_ok = |v: &Value| as_int(v).is_some();
    let (field, valid): (&str, &dyn Fn(&Value) -> bool) = match scene {
        "checkRemind" => ("checkRemindSetting", &|v: &Value| v.is_object()),
        "fastCheck" => ("fastCheckLateNeedConfirm", &|v: &Value| v.is_boolean()),
        "checkResultNotify" => ("checkResultMsg", &int_ok),
        "lackRemind" => ("lackRemindUser", &int_ok),
        "personalAttendStatNotify" => ("personDailyReportSwitch", &int_ok),
        "bossAttendStatNotify" => ("bossMonthReportType", &int_ok),
        _ => return Err(verr(format!("无效的 --setting-scene: {scene}"))),
    };
    match value.get(field) {
        None | Some(Value::Null) => Err(rerr(
            "setting_scene_mismatch",
            "响应缺少请求场景对应的非空设置字段",
        )),
        Some(v) if !valid(v) => Err(rerr(
            "malformed_setting",
            "响应中请求场景的设置字段类型不正确",
        )),
        Some(_) => Ok(()),
    }
}

/// dws `strictAttendanceCurrentUserID`：从 `get_current_user_profile` 响应里取唯一 userId，
/// 任何歧义（多个身份、直接 / 嵌套不一致、类型不对）都返回空。
fn strict_current_user_id(data: &Value) -> String {
    let Some(m) = data.as_object() else {
        return String::new();
    };
    if m.get("success") != Some(&Value::Bool(true)) {
        return String::new();
    }
    let mut ids: HashSet<String> = HashSet::new();
    let mut collect = |item: &Obj| -> bool {
        let mut direct = String::new();
        let mut nested = String::new();
        if let Some(v) = item.get("userId") {
            match v.as_str().map(str::trim) {
                Some(s) if !s.is_empty() => direct = s.to_string(),
                _ => return false,
            }
        }
        if let Some(v) = item.get("orgEmployeeModel") {
            match v
                .as_object()
                .and_then(|o| o.get("userId"))
                .and_then(Value::as_str)
                .map(str::trim)
            {
                Some(s) if !s.is_empty() => nested = s.to_string(),
                _ => return false,
            }
        }
        if direct.is_empty() && nested.is_empty() {
            return false;
        }
        if !direct.is_empty() && !nested.is_empty() && direct != nested {
            return false;
        }
        ids.insert(if direct.is_empty() { nested } else { direct });
        true
    };
    match m.get("result") {
        Some(Value::Array(a)) => {
            if a.is_empty() {
                return String::new();
            }
            for item in a {
                match item.as_object() {
                    Some(o) if collect(o) => {}
                    _ => return String::new(),
                }
            }
        }
        Some(Value::Object(o)) => {
            if !collect(o) {
                return String::new();
            }
        }
        _ => return String::new(),
    }
    if ids.len() != 1 {
        return String::new();
    }
    ids.into_iter().next().unwrap_or_default()
}

/// dws `outputStrictAttendanceRecords`。
fn strict_records(data: &Value) -> DtResult<Value> {
    let records = require_collection(data, &op(W, "query_check_record"), &["result"])?;
    let mut seen = HashSet::new();
    for (i, r) in records.iter().enumerate() {
        let id = positive_int(r.get("id")).ok_or_else(|| {
            rerr(
                "invalid_item_identity",
                format!("第 {i} 项缺少大于 0 的稳定打卡 ID"),
            )
        })?;
        if !seen.insert(id) {
            return Err(rerr(
                "duplicate_item_identity",
                format!("第 {i} 项稳定打卡 ID 重复"),
            ));
        }
    }
    Ok(json!({
        "count": records.len(),
        "records": records,
        "complete": true,
    }))
}

/// 对象参数：`Value::Null` / 缺省视为空对象，其余必须是 JSON 对象（dws 把 JSON 字符串解析成 map）。
fn as_vo(v: Option<&Value>, flag: &str) -> DtResult<Obj> {
    match v {
        None | Some(Value::Null) => Ok(Obj::new()),
        Some(Value::Object(m)) => Ok(m.clone()),
        Some(_) => Err(verr(format!("--{flag} 必须是 JSON 对象"))),
    }
}

/// 去掉 dingtalk-bot MCP 层加的 `tool: ` 前缀，还原服务端原始失败原因。
fn strip_tool_prefix(tool: &str, msg: &str) -> String {
    msg.strip_prefix(&format!("{tool}: "))
        .unwrap_or(msg)
        .trim()
        .to_string()
}

/// dws `leaveCheckFailureIn`：success=false 时返回 errorMsg（支持顶层与 result 嵌套）。
fn leave_check_failure(v: &Value) -> Option<String> {
    let m = v.as_object()?;
    if m.get("success") == Some(&Value::Bool(false)) {
        return Some(
            m.get("errorMsg")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("请假校验未通过（服务端未返回具体原因）")
                .to_string(),
        );
    }
    match m.get("result") {
        Some(r @ Value::Object(_)) => leave_check_failure(r),
        _ => None,
    }
}

/// dws `supplyCheckFailureIn`：qualify=false 时返回 "title: desc"（支持顶层与 result 嵌套）。
fn supply_check_failure(v: &Value) -> Option<String> {
    let m = v.as_object()?;
    if m.get("qualify") == Some(&Value::Bool(false)) {
        let title = m.get("title").and_then(Value::as_str).unwrap_or_default();
        let desc = m.get("desc").and_then(Value::as_str).unwrap_or_default();
        return Some(match (title.is_empty(), desc.is_empty()) {
            (false, false) => format!("{title}: {desc}"),
            (true, false) => desc.to_string(),
            (false, true) => title.to_string(),
            (true, true) => "补卡资格校验未通过（服务端未返回具体原因）".to_string(),
        });
    }
    match m.get("result") {
        Some(r @ Value::Object(_)) => supply_check_failure(r),
        _ => None,
    }
}

/// Go `encoding/json` 的 float64 编码：整数值不带小数点（1.0 → 1）。
fn go_float(f: f64) -> Value {
    if f.is_finite() && f.fract() == 0.0 && f.abs() < 1e15 {
        json!(f as i64)
    } else {
        json!(f)
    }
}

/// dws `validateLeaveTimePrefix`：须以 yyyy-MM-dd 开头。
fn validate_leave_time_prefix(flag: &str, v: &str) -> DtResult<()> {
    let t = v.trim();
    if t.len() >= 10 && t.is_char_boundary(10) && shape(&t[..10], "dddd-dd-dd") {
        return Ok(());
    }
    Err(verr(format!(
        "--{flag} 时间格式不正确，须以 yyyy-MM-dd 开头（hour/halfHour/limitHour → yyyy-MM-dd HH:mm；day → yyyy-MM-dd；halfDay → yyyy-MM-dd 上午/下午）: {v:?}"
    )))
}

/* ------------------------------------------------------------------ */
/* 调用封装                                                            */
/* ------------------------------------------------------------------ */

/// 只读调用 + 响应校验 / 投影；参数错误不发请求。
async fn rd(
    bot: &DingTalkBot,
    product: &str,
    tool: &str,
    args: DtResult<Value>,
    f: impl FnOnce(&Value) -> DtResult<Value>,
) -> ApiResult {
    match args {
        Ok(a) => post_write(bot.read(product, tool, a).await, f),
        Err(e) => fail(product, tool, e),
    }
}

/// 只读调用，原样返回（dws `rt.CallMCP` / `callMCPTool`）。
async fn rd_raw(bot: &DingTalkBot, product: &str, tool: &str, args: DtResult<Value>) -> ApiResult {
    match args {
        Ok(a) => bot.read(product, tool, a).await,
        Err(e) => fail(product, tool, e),
    }
}

/// 写调用（受 dry_run 控制），原样返回。
async fn wr(
    bot: &DingTalkBot,
    label: &str,
    to: Value,
    tool: &str,
    args: DtResult<Value>,
) -> ApiResult {
    bot.write(WriteMeta::new(label).to(to), W, tool, args).await
}

/// `{value: <单个非空对象>}`（dws `attendanceCallObject`）。
fn value_object(
    product: &'static str,
    tool: &'static str,
) -> impl FnOnce(&Value) -> DtResult<Value> {
    move |d| Ok(json!({ "value": require_single_object(d, &op(product, tool))? }))
}

/// 读调用失败 / 成功后按业务语义判定是否“未通过”（dws leave-check / supply-check）。
fn qualification(r: ApiResult, tool: &str, failed: impl Fn(&Value) -> Option<String>) -> ApiResult {
    if r.ok {
        if let Some(msg) = r.data.as_ref().and_then(&failed) {
            return ApiResult {
                ok: false,
                error: Some(msg),
                ..r
            };
        }
        return r;
    }
    let mut r = r;
    if let Some(e) = &r.error {
        r.error = Some(strip_tool_prefix(tool, e));
    }
    r
}

/* ------------------------------------------------------------------ */
/* 方法                                                                */
/* ------------------------------------------------------------------ */

impl crate::products::AttendanceApi<'_> {
    /* ---------------- 打卡 ---------------- */

    /// 查询打卡结果（dws `attendance +check-result` / `attendance check result`）。
    ///
    /// 返回 `{count, records, complete, limit, nextOffset?}`；每条记录的 id、userId、workDate
    /// 必须与请求的用户集合和日期范围对得上。
    pub async fn list_check_results(&self, o: CheckResultOptions) -> ApiResult {
        const T: &str = "query_check_result";
        let limit = o.limit.unwrap_or(100);
        let offset = o.offset.unwrap_or(0);
        let args = (|| {
            validate_user_ids(&o.users, 100)?;
            validate_month_range(&o.start, &o.end)?;
            if !(1..=1000).contains(&limit) {
                return Err(verr("--limit 必须在 1 到 1000 之间"));
            }
            if offset < 0 {
                return Err(verr("--offset 不能小于 0"));
            }
            Ok(json!({ "QueryCheckResultRequest": {
                "userIds": o.users,
                "workDateFrom": day_datetime(&o.start)?,
                "workDateTo": day_datetime(&o.end)?,
                "offset": offset,
                "limit": limit,
            } }))
        })();
        rd(self, W, T, args, |d| {
            let operation = op(W, T);
            let records = require_collection(d, &operation, &["result"])?;
            validate_positive_ids(&records, &["id"])?;
            let s = day_millis(&o.start)?;
            let e = date_to_millis(&o.end, true)?;
            validate_user_time_binding(&records, &o.users, "userId", "workDate", s, e)?;
            let n = records.len() as i64;
            let complete = n < limit;
            let mut extra = Obj::new();
            extra.insert("limit".into(), json!(limit));
            if !complete {
                extra.insert("nextOffset".into(), json!(offset + n));
            }
            Ok(collection_payload("records", records, complete, extra))
        })
        .await
    }

    /// 查询打卡流水（dws `attendance +check-record` / `attendance check record`）。
    ///
    /// 返回 `{count, records, complete: true}`；校验 id 唯一、userId 在请求集合、userCheckTime 在范围内。
    pub async fn list_check_records(&self, o: CheckRecordOptions) -> ApiResult {
        const T: &str = "query_check_record";
        let args = (|| {
            validate_user_ids(&o.users, 0)?;
            validate_month_range(&o.start, &o.end)?;
            Ok(json!({ "QueryCheckRecordRequest": {
                "userIds": o.users,
                "checkDateFrom": day_datetime(&o.start)?,
                "checkDateTo": day_datetime(&o.end)?,
            } }))
        })();
        rd(self, W, T, args, |d| {
            let items = require_collection(d, &op(W, T), &["result"])?;
            validate_positive_ids(&items, &["id"])?;
            let s = day_millis(&o.start)?;
            let e = date_to_millis(&o.end, true)?;
            validate_user_time_binding(&items, &o.users, "userId", "userCheckTime", s, e)?;
            Ok(collection_payload("records", items, true, Obj::new()))
        })
        .await
    }

    /// 我今天的打卡流水（dws `attendance +my-attendance`）。
    ///
    /// 先查 `contact/get_current_user_profile` 取唯一 userId，再查东八区今天 00:00 到明天 00:00 的
    /// `query_check_record`。返回 `{count, records, complete: true}`。
    pub async fn get_my_attendance(&self) -> ApiResult {
        let today = chrono::Utc::now().with_timezone(&cst()).date_naive();
        self.attendance_my_window(midnight(today), midnight(today + Duration::days(1)))
            .await
    }

    /// 我本月的打卡流水（dws `attendance +this-month`）。
    ///
    /// 时间窗为东八区本月 1 日 00:00 到下月 1 日 00:00，其余同 [`Self::get_my_attendance`]。
    pub async fn get_my_attendance_this_month(&self) -> ApiResult {
        let today = chrono::Utc::now().with_timezone(&cst()).date_naive();
        let first = today.with_day(1).unwrap_or(today);
        self.attendance_my_window(midnight(first), midnight(add_months(first, 1)))
            .await
    }

    async fn attendance_my_window(&self, start: NaiveDateTime, end: NaiveDateTime) -> ApiResult {
        const T: &str = "query_check_record";
        let profile = self
            .read("contact", "get_current_user_profile", json!({}))
            .await;
        if !profile.ok {
            return profile;
        }
        let user = strict_current_user_id(profile.data.as_ref().unwrap_or(&Value::Null));
        if user.is_empty() {
            return fail(
                W,
                T,
                verr("没能解析出当前登录用户的 userId，无法查询你的打卡记录；请确认已登录后重试。"),
            );
        }
        let fmt = "%Y-%m-%d %H:%M:%S";
        let args = json!({ "QueryCheckRecordRequest": {
            "userIds": [user],
            "checkDateFrom": start.format(fmt).to_string(),
            "checkDateTo": end.format(fmt).to_string(),
        } });
        rd(self, W, T, Ok(args), strict_records).await
    }

    /// 查询个人某天考勤详情（dws `attendance record get`，`attendance` 服务）。原样返回。
    pub async fn get_record(&self, user: &str, date: &str) -> ApiResult {
        let args = (|| {
            req_str(user, "user")?;
            req_str(date, "date")?;
            let d = parse_day(date)
                .ok_or_else(|| verr("--date 日期格式错误，应为 YYYY-MM-DD（如 2026-03-08）"))?;
            Ok(json!({ "userId": user, "workDate": ms(midnight(d)) }))
        })();
        rd_raw(self, D, "get_user_attendance_record", args).await
    }

    /* ---------------- 审批 ---------------- */

    /// 查询用户考勤审批单（dws `attendance +list-approve` / `attendance approve list`）。
    ///
    /// 返回 `{count, approvals, complete: true}`；校验 userId / bizType / 起止时间与请求一致。
    pub async fn list_approvals(&self, o: ListApproveOptions) -> ApiResult {
        const T: &str = "query_user_approve";
        let mut biz_types: Vec<i64> = Vec::new();
        let args = (|| {
            validate_user_ids(&o.users, 0)?;
            let s = day_millis(&o.start)?;
            let e = day_millis(&o.end)?;
            if e < s {
                return Err(verr("--end 不能早于 --start"));
            }
            for v in &o.types {
                let mapped = approve_biz_type(&v.trim().to_lowercase())
                    .ok_or_else(|| verr(format!("无效的审批类型: {v}")))?;
                if biz_types.contains(&mapped) {
                    return Err(verr("审批类型不能重复"));
                }
                biz_types.push(mapped);
            }
            if biz_types.is_empty() {
                return Err(verr("--types 不能为空"));
            }
            Ok(json!({ "QueryUserApproveRequest": {
                "userIds": o.users,
                "bizTypes": biz_types,
                "fromDate": day_datetime(&o.start)?,
                "toDate": day_datetime(&o.end)?,
            } }))
        })();
        rd(self, W, T, args, |d| {
            let items = require_collection(d, &op(W, T), &["result"])?;
            validate_positive_ids(&items, &["id"])?;
            let s = day_millis(&o.start)?;
            let e = date_to_millis(&o.end, true)?;
            validate_approval_binding(&items, &o.users, &biz_types, s, e)?;
            Ok(collection_payload("approvals", items, true, Obj::new()))
        })
        .await
    }

    /// 查询考勤审批提交链接（dws `attendance +get-approve-template` / `attendance approve templates`）。
    ///
    /// `approve_type`：repair-check/补卡、leave/请假、overtime/加班、travel/外出、out/出差，
    /// 或 REPAIR_CHECK/LEAVE/OVERTIME/TRAVEL/OUT。返回 `{count, templates, complete: true}`。
    pub async fn get_approval_template(&self, approve_type: &str) -> ApiResult {
        const T: &str = "query_at_approve_template";
        let input = approve_type.trim();
        let t = approve_template_type(&input.to_lowercase())
            .map(str::to_string)
            .unwrap_or_else(|| input.to_uppercase());
        let args = match t.as_str() {
            "REPAIR_CHECK" | "LEAVE" | "OVERTIME" | "TRAVEL" | "OUT" => {
                Ok(json!({ "approveType": t }))
            }
            _ => Err(verr(format!(
                "无效的审批类型: {input}，支持: repair-check/补卡、leave/请假、overtime/加班、travel/外出、out/出差，或 REPAIR_CHECK/LEAVE/OVERTIME/TRAVEL/OUT"
            ))),
        };
        rd(self, W, T, args, |d| {
            let mut items = require_collection(d, &op(W, T), &["result"])?;
            validate_approve_templates(&mut items, &t)?;
            Ok(collection_payload("templates", items, true, Obj::new()))
        })
        .await
    }

    /// 按考勤规则计算审批时长（dws `attendance +calculate-approve-duration`）。返回 `{value}`。
    pub async fn calculate_approval_duration(
        &self,
        o: CalculateApproveDurationOptions,
    ) -> ApiResult {
        const T: &str = "calculate_approve_duration";
        let args = (|| {
            if !(1..=8).contains(&o.biz_type) {
                return Err(verr("--biz-type 必须在 1 到 8 之间"));
            }
            let mode = o.duration_mode;
            if !(1..=5).contains(&mode) {
                return Err(verr("--duration-mode 必须在 1 到 5 之间"));
            }
            check_enum(o.half_start.as_deref(), "half-start", &["AM", "PM"])?;
            check_enum(o.half_end.as_deref(), "half-end", &["AM", "PM"])?;
            let s = flex_millis(&o.start).map_err(|e| verr(format!("--start {}", e.message)))?;
            let e = flex_millis(&o.end).map_err(|e| verr(format!("--end {}", e.message)))?;
            if e < s {
                return Err(verr("--end 不能早于 --start"));
            }
            let (hs, he) = (non_empty(&o.half_start), non_empty(&o.half_end));
            if mode == 2 && (hs.is_none() || he.is_none()) {
                return Err(verr("半天模式必须同时提供 --half-start 和 --half-end"));
            }
            if mode != 2 && (hs.is_some() || he.is_some()) {
                return Err(verr(
                    "--half-start 和 --half-end 仅适用于 --duration-mode 2",
                ));
            }
            if !o.principal_users.is_empty() {
                validate_user_ids(&o.principal_users, 0)?;
            }
            let (dh, dd) = (
                non_empty(&o.duration_in_hour),
                non_empty(&o.duration_in_day),
            );
            if dh.is_some() && dd.is_some() {
                return Err(verr("--duration-in-hour 与 --duration-in-day 互斥"));
            }
            if let Some(v) = dh {
                if !positive_finite_str(v) {
                    return Err(verr("--duration-in-hour 必须为大于 0 的有限数字"));
                }
                if mode != 3 {
                    return Err(verr(
                        "--duration-in-hour 仅适用于 --duration-mode 3（小时）",
                    ));
                }
            }
            if let Some(v) = dd {
                if !positive_finite_str(v) {
                    return Err(verr("--duration-in-day 必须为大于 0 的有限数字"));
                }
                if mode != 1 && mode != 2 {
                    return Err(verr(
                        "--duration-in-day 仅适用于 --duration-mode 1/2（天/半天）",
                    ));
                }
            }
            if let Some(v) = non_empty(&o.modified_date) {
                if parse_dt(v).is_none() || v.trim() != v {
                    return Err(verr("--modified-date 格式必须为 yyyy-MM-dd HH:mm:ss"));
                }
            }
            let detail = match &o.detail_list {
                None | Some(Value::Null) => None,
                Some(v) => Some(check_detail_list(v, mode)?),
            };

            let mut p = Obj::new();
            p.insert("bizType".into(), json!(o.biz_type));
            p.insert("durationMode".into(), json!(mode));
            p.insert("fromDate".into(), json!(s));
            p.insert("toDate".into(), json!(e));
            for (k, v) in [
                ("approveBizType", &o.approve_biz_type),
                ("halfFromDate", &o.half_start),
                ("halfToDate", &o.half_end),
                ("pushTag", &o.push_tag),
                ("requestId", &o.request_id),
            ] {
                if let Some(v) = non_empty(v) {
                    p.insert(k.into(), json!(v));
                }
            }
            if !o.principal_users.is_empty() {
                p.insert("principalUserIds".into(), json!(o.principal_users));
            }
            if let Some(b) = o.new_overtime {
                p.insert("newOvertime".into(), json!(b));
            }
            if let Some(b) = o.nature_day {
                p.insert("natureDay".into(), json!(b));
            }
            // durationInHour / durationInDay / modifiedDate 按字符串透传（dws 实证服务端兼容）。
            if let Some(v) = dh {
                p.insert("durationInHour".into(), json!(v));
            }
            if let Some(v) = dd {
                p.insert("durationInDay".into(), json!(v));
            }
            if let Some(v) = non_empty(&o.modified_date) {
                p.insert("modifiedDate".into(), json!(v));
            }
            if let Some(dl) = detail {
                p.insert("detailList".into(), dl);
            }
            Ok(Value::Object(p))
        })();
        rd(self, W, T, args, value_object(W, T)).await
    }

    /// 校验出差 / 外出同行人班次（dws `attendance +check-companion-schedules`）。
    ///
    /// 返回 `{value}`，`value.valid` 必须是布尔值（false 是正常业务拒绝）。
    pub async fn get_check_companion_schedules(
        &self,
        o: CheckCompanionSchedulesOptions,
    ) -> ApiResult {
        const T: &str = "check_companion_schedules";
        let args = (|| {
            if o.approve_type != 1 && o.approve_type != 2 {
                return Err(verr("--approve-type 只能为 1（出差）或 2（外出）"));
            }
            req_str(&o.duration_unit, "duration-unit")?;
            check_enum(Some(&o.duration_unit), "duration-unit", &["DAY", "HOUR"])?;
            if o.starts.is_empty() || o.ends.is_empty() || o.starts.len() != o.ends.len() {
                return Err(verr("--starts 与 --ends 不能为空且数量必须一致"));
            }
            let mut list = Vec::with_capacity(o.starts.len());
            for (i, (s, e)) in o.starts.iter().zip(&o.ends).enumerate() {
                let s = flex_millis(s)
                    .map_err(|err| verr(format!("--starts 第 {} 项 {}", i + 1, err.message)))?;
                let e = flex_millis(e)
                    .map_err(|err| verr(format!("--ends 第 {} 项 {}", i + 1, err.message)))?;
                if e < s {
                    return Err(verr(format!(
                        "第 {} 个时间段的结束时间不能早于开始时间",
                        i + 1
                    )));
                }
                list.push(json!({ "startTimestampMs": s, "endTimestampMs": e }));
            }
            if !o.principal_users.is_empty() {
                validate_user_ids(&o.principal_users, 0)?;
            }
            let mut p = json!({
                "approveType": o.approve_type,
                "workDateList": list,
                "durationUnit": o.duration_unit,
            });
            if !o.principal_users.is_empty() {
                p["principalUserIds"] = json!(o.principal_users);
            }
            Ok(p)
        })();
        rd(self, W, T, args, |d| {
            let v = require_single_object(d, &op(W, T))?;
            if !v.get("valid").is_some_and(Value::is_boolean) {
                return Err(rerr(
                    "invalid_business_result",
                    "返回结果缺少 boolean 类型的 valid 字段",
                ));
            }
            Ok(json!({ "value": v }))
        })
        .await
    }

    /// 查询员工适用的复杂加班规则（dws `attendance +get-complex-overtime-setting`）。返回 `{value}`。
    ///
    /// `work_date`：YYYY-MM-DD 或 yyyy-MM-dd HH:mm:ss，不传用服务端当前时间。
    pub async fn get_complex_overtime_setting(
        &self,
        users: &[String],
        work_date: Option<&str>,
    ) -> ApiResult {
        const T: &str = "get_complex_overtime_setting";
        let args = (|| {
            validate_user_ids(users, 0)?;
            let mut p = json!({ "userIds": users });
            if let Some(w) = work_date.filter(|s| !s.is_empty()) {
                let ms = flex_millis(w).map_err(|e| verr(format!("--work-date {}", e.message)))?;
                p["workDate"] = json!(ms);
            }
            Ok(p)
        })();
        rd(self, W, T, args, value_object(W, T)).await
    }

    /// 查询可用假期类型及余额（dws `attendance approve leave-types`）。原样返回。
    ///
    /// `user` 不传查当前用户（查他人需权限）。
    pub async fn list_leave_types_with_balance(&self, user: Option<&str>) -> ApiResult {
        let mut req = json!({});
        if let Some(u) = user.filter(|s| !s.is_empty()) {
            req["staffId"] = json!(u);
        }
        rd_raw(self, W, "query_leave_types_with_balance", Ok(req)).await
    }

    /// 计算请假时长（dws `attendance approve leave-duration`）。原样返回服务端时长、detailList 与 compressedValue。
    pub async fn calculate_leave_duration(&self, o: LeaveDurationOptions) -> ApiResult {
        let args = (|| {
            req_str(&o.leave_code, "leave-code")?;
            req_str(&o.start, "start")?;
            req_str(&o.end, "end")?;
            validate_leave_time_prefix("start", &o.start)?;
            validate_leave_time_prefix("end", &o.end)?;
            let mut req = json!({
                "leaveCode": o.leave_code,
                "fromDate": o.start,
                "toDate": o.end,
            });
            if let Some(u) = non_empty(&o.user) {
                req["staffId"] = json!(u);
            }
            Ok(req)
        })();
        rd_raw(self, W, "get_leave_time", args).await
    }

    /// 提交前校验请假资格（dws `attendance approve leave-check`）。
    ///
    /// 服务端 success=false 时 `ok=false`，`error` 是服务端原始 errorMsg；此时应终止本次发起。
    pub async fn get_leave_check(&self, o: LeaveCheckOptions) -> ApiResult {
        const T: &str = "can_leave_check";
        let args = (|| {
            req_str(&o.leave_code, "leave-code")?;
            req_str(&o.process_code, "process-code")?;
            req_str(&o.start, "start")?;
            req_str(&o.end, "end")?;
            let missing: Vec<&str> = [
                ("--duration-day", o.duration_day.is_none()),
                ("--duration-hour", o.duration_hour.is_none()),
            ]
            .iter()
            .filter(|(_, m)| *m)
            .map(|(n, _)| *n)
            .collect();
            if !missing.is_empty() {
                return Err(verr(format!("缺少必填参数 {}", missing.join(", "))));
            }
            validate_leave_time_prefix("start", &o.start)?;
            validate_leave_time_prefix("end", &o.end)?;
            let mut req = json!({
                "leaveCode": o.leave_code,
                "processCode": o.process_code,
                "startTime": o.start,
                "endTime": o.end,
                "durationInDay": go_float(o.duration_day.unwrap_or_default()),
                "durationInHour": go_float(o.duration_hour.unwrap_or_default()),
            });
            if let Some(u) = non_empty(&o.user) {
                req["staffId"] = json!(u);
            }
            if let Some(p) = non_empty(&o.proc_inst_id) {
                req["procInstId"] = json!(p);
            }
            Ok(req)
        })();
        match args {
            Ok(a) => qualification(self.read(W, T, a).await, T, leave_check_failure),
            Err(e) => fail(W, T, e),
        }
    }

    /// 匹配补卡目标异常班次（dws `attendance approve supply-plans`）。原样返回。
    ///
    /// `time`：补卡时间点 yyyy-MM-dd HH:mm（东八区），换算成毫秒 supplyTimestampMs。
    pub async fn list_supply_plans(&self, time: &str, user: Option<&str>) -> ApiResult {
        let args = (|| {
            req_str(time, "time")?;
            let t = time.trim();
            if !shape(t, "dddd-dd-dd dd:dd") {
                return Err(verr(format!(
                    "--time 时间格式不正确，应为 yyyy-MM-dd HH:mm: {time:?}"
                )));
            }
            let n = NaiveDateTime::parse_from_str(t, "%Y-%m-%d %H:%M").map_err(|_| {
                verr(format!(
                    "--time 时间格式不正确，应为 yyyy-MM-dd HH:mm: {time:?}"
                ))
            })?;
            let mut req = json!({ "supplyTimestampMs": ms(n) });
            if let Some(u) = user.filter(|s| !s.is_empty()) {
                req["userId"] = json!(u);
            }
            Ok(req)
        })();
        rd_raw(self, W, "match_plans_for_supply", args).await
    }

    /// 提交前校验补卡资格（dws `attendance approve supply-check`）。
    ///
    /// `timestamp` 取自 `list_supply_plans` 输出的 supplyDate。qualify=false 时 `ok=false`，
    /// `error` 为服务端 "title: desc"。
    pub async fn get_supply_check(&self, timestamp: i64, user: Option<&str>) -> ApiResult {
        const T: &str = "check_supply_qualification";
        let mut req = json!({ "supplyTimestampMs": timestamp });
        if let Some(u) = user.filter(|s| !s.is_empty()) {
            req["userId"] = json!(u);
        }
        qualification(self.read(W, T, req).await, T, supply_check_failure)
    }

    /* ---------------- 班次 / 排班 ---------------- */

    /// 批量查询员工班次信息（dws `attendance shift list`，`attendance` 服务）。原样返回。
    pub async fn list_shifts(&self, o: ListShiftsOptions) -> ApiResult {
        let args = (|| {
            let users = trim_list(&o.users);
            req_list(&users, "users")?;
            req_str(&o.start, "start")?;
            req_str(&o.end, "end")?;
            let s =
                parse_day(&o.start).ok_or_else(|| verr("--start 日期格式错误，应为 YYYY-MM-DD"))?;
            let e = parse_day(&o.end).ok_or_else(|| verr("--end 日期格式错误，应为 YYYY-MM-DD"))?;
            Ok(json!({
                "userIds": users,
                "fromDateTime": ms(midnight(s)),
                "toDateTime": ms(midnight(e)),
            }))
        })();
        rd_raw(self, D, "batch_get_employee_shifts", args).await
    }

    /// 获取指定用户的排班记录（dws `attendance +get-schedule` / `attendance schedule get`）。
    ///
    /// 返回 `{count, schedules, complete: true}`；校验 id、userId、workDate 与请求一致。
    pub async fn get_schedule(&self, o: GetScheduleOptions) -> ApiResult {
        const T: &str = "getScheduleByRange";
        let range = (|| {
            validate_user_ids(&o.users, 0)?;
            let b = date_to_millis(&o.start, false)?;
            let e = date_to_millis(&o.end, true)?;
            if e < b {
                return Err(verr("--end 不能早于 --start"));
            }
            Ok((b, e))
        })();
        let (b, e) = range.as_ref().copied().unwrap_or_default();
        let args = range.map(|(b, e)| {
            json!({ "GetScheduleByRangeRequest": {
                "userIdList": o.users,
                "workDateBegin": b,
                "workDateEnd": e,
            } })
        });
        rd(self, W, T, args, |d| {
            let items = require_collection(d, &op(W, T), &["result"])?;
            validate_positive_ids(&items, &["id"])?;
            validate_user_time_binding(&items, &o.users, "userId", "workDate", b, e)?;
            Ok(collection_payload("schedules", items, true, Obj::new()))
        })
        .await
    }

    /// 导入排班记录到排班制考勤组（dws `attendance +import-schedule` / `attendance schedule import`）。写操作。
    ///
    /// `schedules`：JSON 数组，每条含 userId / workDate / classId / isRest(Y|N)；workDate 为字符串时
    /// 归一化为 yyyy-MM-dd HH:mm:ss。
    pub async fn import_schedule(&self, group_id: i64, schedules: &Value) -> ApiResult {
        let args = (|| {
            let arr = schedules
                .as_array()
                .ok_or_else(|| verr("--schedules 必须是 JSON 数组"))?;
            let mut vos: Vec<Value> = Vec::with_capacity(arr.len());
            for v in arr {
                let Value::Object(m) = v else {
                    return Err(verr("--schedules 的每条排班记录必须是 JSON 对象"));
                };
                vos.push(Value::Object(m.clone()));
            }
            if vos.is_empty() {
                return Err(verr("--schedules 至少需要一条排班记录"));
            }
            for (i, s) in vos.iter_mut().enumerate() {
                let m = s.as_object_mut().unwrap();
                for f in ["userId", "workDate", "classId", "isRest"] {
                    if !m.contains_key(f) {
                        return Err(verr(format!(
                            "schedule[{i}] 缺少必填字段: {f}（必填: userId, workDate, classId, isRest）"
                        )));
                    }
                }
                if let Some(Value::String(wd)) = m.get("workDate") {
                    let norm = flex_datetime(wd).map_err(|e| {
                        verr(format!("schedule[{i}] workDate 格式错误: {}", e.message))
                    })?;
                    m.insert("workDate".into(), json!(norm));
                }
            }
            Ok(json!({ "GenerateTurnScheduleRequest": {
                "groupId": group_id,
                "scheduleVOS": vos,
                "param": { "useHistoryGroupAndShift": false },
            } }))
        })();
        wr(
            self,
            "考勤：导入排班",
            json!({ "groupId": group_id }),
            "generateTurnSchedule",
            args,
        )
        .await
    }

    /* ---------------- 班次规则 ---------------- */

    /// 搜索可管理的班次（dws `attendance +search-class` / `attendance class search`）。
    ///
    /// 返回 `{count, classes:[{classId,name,ownerName}], complete, page, limit, totalPage?, totalCount?, nextPage?}`。
    pub async fn search_classes(&self, o: SearchClassOptions) -> ApiResult {
        const T: &str = "get_class_list";
        let pl = page_input(o.page, o.limit);
        let (page, limit) = pl.as_ref().copied().unwrap_or((1, 20));
        let args = pl.and_then(|(page, limit)| {
            check_enum(
                o.filter_type.as_deref(),
                "filter-type",
                &["ALL", "MINE_OWN"],
            )?;
            let mut shift = Obj::new();
            if let Some(q) = non_empty(&o.query) {
                shift.insert("searchName".into(), json!(q));
            }
            if let Some(f) = non_empty(&o.filter_type) {
                shift.insert("filterType".into(), json!(f));
            }
            let mut p = json!({ "PageQuery": { "pageIndex": page, "pageSize": limit } });
            if !shift.is_empty() {
                p["ShiftParamVO"] = Value::Object(shift);
            }
            Ok(p)
        });
        rd(self, W, T, args, |d| {
            let operation = op(W, T);
            let classes = project_classes(d, &operation)?;
            let (complete, extra) =
                page_evidence(d, &operation, page, limit, classes.len() as i64)?;
            Ok(collection_payload("classes", classes, complete, extra))
        })
        .await
    }

    /// 查询班次详情（dws `attendance +get-class` / `attendance class get`）。返回 `{value}`。
    ///
    /// 响应 `shiftVO.id` 必须等于请求的 class_id（dws 目前把这个命令标为不可用：下游不回显 id）。
    pub async fn get_class(&self, class_id: i64) -> ApiResult {
        const T: &str = "get_class_detail";
        let args = if class_id <= 0 {
            Err(verr("--class-id 必须大于 0"))
        } else {
            Ok(json!({ "classId": class_id }))
        };
        rd(self, W, T, args, |d| {
            let v = require_single_object(d, &op(W, T))?;
            if positive_int(nested(&v, &["shiftVO", "id"])) != Some(class_id) {
                return Err(rerr(
                    "object_identity_mismatch",
                    "响应 shiftVO.id 与请求 classId 不一致",
                ));
            }
            Ok(json!({ "value": v }))
        })
        .await
    }

    /// 创建班次（dws `attendance +create-class` / `attendance class create`）。写操作，原样返回。
    pub async fn create_class(&self, o: CreateClassOptions) -> ApiResult {
        let args = (|| {
            let mut vo = as_vo(Some(&o.class_vo), "class-vo")?;
            vo.insert("name".into(), json!(o.name));
            if let Some(owner) = &o.owner {
                vo.insert("owner".into(), json!(owner));
            }
            if o.name.is_empty() {
                return Err(verr("--name 是必填项，请指定班次名称"));
            }
            if vo.get("sections").is_none_or(Value::is_null) {
                return Err(verr(
                    "--class-vo 中必须包含 sections 字段（班次上下班时间段）",
                ));
            }
            convert_class_check_time(&mut vo);
            Ok(json!({ "TopAtClassVO": vo }))
        })();
        wr(
            self,
            "考勤：创建班次",
            json!({ "name": o.name }),
            "create_class_setting",
            args,
        )
        .await
    }

    /// 更新班次（dws `attendance +update-class` / `attendance class update`）。写操作，原样返回。
    pub async fn update_class(&self, o: UpdateClassOptions) -> ApiResult {
        let args = (|| {
            let mut vo = as_vo(o.class_vo.as_ref(), "class-vo")?;
            vo.insert("id".into(), json!(o.class_id));
            if let Some(n) = &o.name {
                vo.insert("name".into(), json!(n));
            }
            if let Some(owner) = &o.owner {
                vo.insert("owner".into(), json!(owner));
            }
            convert_class_check_time(&mut vo);
            Ok(json!({ "TopAtClassVO": vo }))
        })();
        wr(
            self,
            "考勤：更新班次",
            json!({ "classId": o.class_id }),
            "update_class_setting",
            args,
        )
        .await
    }

    /* ---------------- 补卡 / 加班规则 ---------------- */

    /// 查询补卡规则详情（dws `attendance +get-adjustment-rule` / `attendance adjustment get`）。返回 `{value}`。
    pub async fn get_adjustment_rule(&self, adjustment_id: i64) -> ApiResult {
        const T: &str = "get_adjustment_rule_detail";
        rd(
            self,
            W,
            T,
            Ok(json!({ "adjustmentId": adjustment_id })),
            value_object(W, T),
        )
        .await
    }

    /// 搜索补卡规则（dws `attendance +search-adjustment-rule` / `attendance adjustment search`）。
    ///
    /// 返回 `{count, rules:[{ruleId,name}], complete, page, limit, ...}`。
    pub async fn search_adjustment_rules(&self, o: RuleSearchOptions) -> ApiResult {
        self.attendance_search_rules("get_adjustment_rule", "result.adjustmentList", o)
            .await
    }

    /// 查询加班规则详情（dws `attendance +get-overtime-rule` / `attendance overtime get`）。返回 `{value}`。
    ///
    /// 响应 `id` 必须等于请求的 overtime_id。
    pub async fn get_overtime_rule(&self, overtime_id: i64) -> ApiResult {
        const T: &str = "get_overtime_rule_detail";
        let args = if overtime_id <= 0 {
            Err(verr("--overtime-id 必须大于 0"))
        } else {
            Ok(json!({ "overtimeId": overtime_id }))
        };
        rd(self, W, T, args, |d| {
            let v = require_single_object(d, &op(W, T))?;
            if positive_int(v.get("id")) != Some(overtime_id) {
                return Err(rerr(
                    "object_identity_mismatch",
                    "响应 id 与请求 overtimeId 不一致",
                ));
            }
            Ok(json!({ "value": v }))
        })
        .await
    }

    /// 搜索加班规则（dws `attendance +search-overtime-rule` / `attendance overtime search`）。
    ///
    /// 返回 `{count, rules:[{ruleId,name}], complete, page, limit, ...}`。
    pub async fn search_overtime_rules(&self, o: RuleSearchOptions) -> ApiResult {
        self.attendance_search_rules("get_overtime_rule", "result.atRuleList", o)
            .await
    }

    async fn attendance_search_rules(
        &self,
        tool: &'static str,
        path: &'static str,
        o: RuleSearchOptions,
    ) -> ApiResult {
        let pl = page_input(o.page, o.limit);
        let (page, limit) = pl.as_ref().copied().unwrap_or((1, 20));
        let args = pl.map(|(page, limit)| {
            let mut param = Obj::new();
            if let Some(q) = non_empty(&o.query) {
                param.insert("name".into(), json!(q));
            }
            param.insert("currentPage".into(), json!(page));
            param.insert("pageSize".into(), json!(limit));
            json!({ "ATRuleQueryParam": param })
        });
        rd(self, W, tool, args, |d| {
            let operation = op(W, tool);
            let rules = project_rules(d, &operation, path)?;
            let (complete, extra) = page_evidence(d, &operation, page, limit, rules.len() as i64)?;
            Ok(collection_payload("rules", rules, complete, extra))
        })
        .await
    }

    /* ---------------- 考勤组 ---------------- */

    /// 搜索可管理的考勤组（dws `attendance +search-group` / `attendance group search`）。
    ///
    /// 返回 `{count, groups:[{groupId,name,type}], complete, page, limit, ...}`。
    pub async fn search_groups(&self, o: SearchGroupOptions) -> ApiResult {
        const T: &str = "get_simple_groups";
        let pl = (|| {
            check_enum(o.group_type.as_deref(), "type", &["FIXED", "TURN", "NONE"])?;
            page_input(o.page, o.limit)
        })();
        let (page, limit) = pl.as_ref().copied().unwrap_or((1, 20));
        let args = pl.map(|(page, limit)| {
            let mut sp = Obj::new();
            if let Some(q) = non_empty(&o.query) {
                sp.insert("queryStr".into(), json!(q));
            }
            if let Some(t) = non_empty(&o.group_type) {
                sp.insert("type".into(), json!(t));
            }
            if let Some(b) = o.query_position {
                sp.insert("queryPositionAndWifiNames".into(), json!(b));
            }
            if let Some(b) = o.query_ble {
                sp.insert("queryBleDeviceList".into(), json!(b));
            }
            if sp.is_empty() {
                sp.insert("queryPositionAndWifiNames".into(), json!(false));
                sp.insert("queryBleDeviceList".into(), json!(false));
            }
            json!({ "param": sp, "pageQuery": { "pageIndex": page, "pageSize": limit } })
        });
        rd(self, W, T, args, |d| {
            let operation = op(W, T);
            let groups = project_groups(d, &operation)?;
            let (complete, extra) = page_evidence(d, &operation, page, limit, groups.len() as i64)?;
            Ok(collection_payload("groups", groups, complete, extra))
        })
        .await
    }

    /// 查询考勤组全量信息（dws `attendance +get-group` / `attendance group get`）。原样返回。
    pub async fn get_group(&self, group_id: i64) -> ApiResult {
        rd_raw(
            self,
            W,
            "get_group_detail",
            Ok(json!({ "groupId": group_id })),
        )
        .await
    }

    /// 按需查询考勤组成员 / 地址 / 蓝牙 / Wifi（dws `attendance +get-group-filtered` / `attendance group filtered-get`）。原样返回。
    pub async fn get_group_filtered(&self, o: GetGroupFilteredOptions) -> ApiResult {
        let args = json!({
            "groupId": o.group_id,
            "GroupResultFilter": {
                "includeMember": o.member,
                "includePosition": o.position,
                "includeWifi": o.wifi,
                "includeBles": o.bles,
            },
        });
        rd_raw(self, W, "get_group_filtered_detail", Ok(args)).await
    }

    /// 更新考勤组成员（dws `attendance +update-group-members` / `attendance group update-members`）。写操作，原样返回。
    ///
    /// 至少指定一个变更项。
    pub async fn update_group_members(&self, o: UpdateGroupMembersOptions) -> ApiResult {
        let mut up = Obj::new();
        for (k, v) in [
            ("addUsers", &o.add_users),
            ("removeUsers", &o.remove_users),
            ("addExtraUsers", &o.add_extra_users),
            ("removeExtraUsers", &o.remove_extra_users),
            ("addDepts", &o.add_depts),
            ("removeDepts", &o.remove_depts),
        ] {
            if !v.is_empty() {
                up.insert(k.into(), json!(v));
            }
        }
        let args = if up.is_empty() {
            Err(verr("至少需要指定一个变更项：--add-users / --remove-users / --add-extra-users / --remove-extra-users / --add-depts / --remove-depts"))
        } else {
            Ok(json!({ "groupId": o.group_id, "updateParam": up }))
        };
        wr(
            self,
            "考勤：更新考勤组成员",
            json!({ "groupId": o.group_id }),
            "update_group_member",
            args,
        )
        .await
    }

    /// 创建考勤组（dws `attendance +create-group` / `attendance group create`）。写操作，原样返回。
    ///
    /// FIXED 时 group_vo 必须含非空 workDayClassList 与 defaultClassId。
    pub async fn create_group(&self, o: CreateGroupOptions) -> ApiResult {
        let args = (|| {
            req_str(&o.name, "name")?;
            req_str(&o.group_type, "type")?;
            check_enum(Some(&o.group_type), "type", &["FIXED", "TURN", "NONE"])?;
            let mut vo = as_vo(o.group_vo.as_ref(), "group-vo")?;
            vo.insert("name".into(), json!(o.name));
            vo.insert("type".into(), json!(o.group_type));
            if let Some(owner) = &o.owner {
                vo.insert("owner".into(), json!(owner));
            }
            if o.group_type == "FIXED" {
                match vo.get("workDayClassList") {
                    None | Some(Value::Null) => return Err(verr(
                        "固定班制(FIXED)时 --group-vo 必须包含 workDayClassList（工作日班次列表，不能为空）",
                    )),
                    Some(Value::Array(a)) if a.is_empty() => {
                        return Err(verr("workDayClassList 不能为空数组，至少需包含一个班次 ID"))
                    }
                    _ => {}
                }
                if vo.get("defaultClassId").is_none_or(Value::is_null) {
                    return Err(verr(
                        "固定班制(FIXED)时 --group-vo 必须包含 defaultClassId（默认班次 ID）",
                    ));
                }
            }
            Ok(json!({ "groupVO": vo }))
        })();
        wr(
            self,
            "考勤：创建考勤组",
            json!({ "name": o.name, "type": o.group_type }),
            "create_group_setting",
            args,
        )
        .await
    }

    /// 更新考勤组配置（dws `attendance +update-group` / `attendance group update`）。写操作，原样返回。
    ///
    /// 至少指定一个修改项。
    pub async fn update_group(&self, o: UpdateGroupOptions) -> ApiResult {
        let args = (|| {
            check_enum(o.group_type.as_deref(), "type", &["FIXED", "TURN", "NONE"])?;
            let mut vo = as_vo(o.group_vo.as_ref(), "group-vo")?;
            if let Some(v) = &o.name {
                vo.insert("name".into(), json!(v));
            }
            if let Some(v) = &o.group_type {
                vo.insert("type".into(), json!(v));
            }
            if let Some(v) = &o.owner {
                vo.insert("owner".into(), json!(v));
            }
            if let Some(b) = o.enable_outside_check {
                vo.insert("enableOutsideCheck".into(), json!(b));
            }
            if let Some(ids) = &o.class_ids {
                vo.insert("classIds".into(), json!(ids));
            }
            if vo.is_empty() {
                return Err(verr("至少需要指定一个修改项：--name / --type / --owner / --enable-outside-check / --class-ids / --group-vo"));
            }
            vo.insert("id".into(), json!(o.group_id));
            Ok(json!({ "groupId": o.group_id, "groupVO": vo }))
        })();
        wr(
            self,
            "考勤：更新考勤组",
            json!({ "groupId": o.group_id }),
            "update_group_setting",
            args,
        )
        .await
    }

    /* ---------------- 统计 / 规则 ---------------- */

    /// 查询个人考勤统计摘要（dws `attendance +get-summary` / `attendance summary`）。返回 `{value}`。
    ///
    /// `date`：YYYY-MM-DD 或 yyyy-MM-dd HH:mm:ss；`stats_type`：week / month。
    pub async fn get_summary(
        &self,
        user: &str,
        date: &str,
        stats_type: &str,
    ) -> ApiResult {
        const T: &str = "get_user_attendance_summary";
        let args = (|| {
            req_str(user, "user")?;
            req_str(date, "date")?;
            req_str(stats_type, "stats-type")?;
            check_enum(Some(stats_type), "stats-type", &["week", "month"])?;
            Ok(json!({
                "userId": user,
                "queryDate": flex_millis(date)?,
                "statsType": stats_type,
            }))
        })();
        rd(self, W, T, args, value_object(W, T)).await
    }

    /// 查询考勤组与考勤规则（dws `attendance rules`，`attendance` 服务）。原样返回。
    ///
    /// `date`：YYYY-MM-DD 或 yyyy-MM-dd HH:mm:ss，统一发送 yyyy-MM-dd HH:mm:ss。
    pub async fn get_rules(&self, date: &str) -> ApiResult {
        let args = (|| {
            req_str(date, "date")?;
            let t = flex(date).ok_or_else(|| {
                verr("--date 日期格式错误，应为 YYYY-MM-DD 或 yyyy-MM-dd HH:mm:ss（如 2026-03-14 或 2026-03-14 09:00:00）")
            })?;
            Ok(json!({ "date": t.format("%Y-%m-%d %H:%M:%S").to_string() }))
        })();
        rd_raw(self, D, "query_attendance_group_or_rules", args).await
    }

    /* ---------------- 个人 / 全局规则设置 ---------------- */

    /// 查询个人规则设置（dws `attendance +get-self-setting` / `attendance selfsetting get`）。返回 `{value}`。
    ///
    /// 响应 userId 必须等于请求用户，且含请求场景对应类型正确的设置字段。
    pub async fn get_self_setting(&self, setting_scene: &str, user: &str) -> ApiResult {
        const T: &str = "query_self_setting";
        let args = (|| {
            req_str(setting_scene, "setting-scene")?;
            check_enum(Some(setting_scene), "setting-scene", SETTING_SCENES)?;
            if user.is_empty() {
                return Err(verr("--user 不能为空"));
            }
            Ok(json!({ "RuleMcpQuerySelfSettingRequest": {
                "settingScene": setting_scene,
                "userId": user,
            } }))
        })();
        rd(self, W, T, args, |d| {
            let v = require_single_object(d, &op(W, T))?;
            validate_self_setting(&v, user, setting_scene)?;
            Ok(json!({ "value": v }))
        })
        .await
    }

    /// 更新本人个人规则设置（dws `attendance selfsetting save`）。写操作，原样返回。
    ///
    /// `user` 必须是当前登录用户本人；按场景至少传一个该场景字段。
    pub async fn save_self_setting(&self, o: SaveSelfSettingOptions) -> ApiResult {
        let args = (|| {
            req_str(&o.setting_scene, "setting-scene")?;
            req_str(&o.user, "user")?;
            let scene = o.setting_scene.as_str();
            if !SETTING_SCENES.contains(&scene) {
                return Err(verr(format!(
                    "无效的 --setting-scene {scene:?}，支持: {}",
                    SETTING_SCENES.join(", ")
                )));
            }
            let mut req = Obj::new();
            req.insert("settingScene".into(), json!(scene));
            req.insert("userId".into(), json!(o.user));
            if let Some(v) = &o.check_remind_setting {
                if !v.is_object() {
                    return Err(verr("--check-remind-setting 必须是 JSON 对象"));
                }
            }
            collect_setting_fields(&mut req, scene, self_setting_fields(&o), "")?;
            Ok(json!({ "RuleMcpSaveSelfSettingRequest": req }))
        })();
        wr(
            self,
            "考勤：保存个人规则设置",
            json!({ "user": o.user, "settingScene": o.setting_scene }),
            "save_self_setting",
            args,
        )
        .await
    }

    /// 查询全局规则设置（dws `attendance +get-global-setting` / `attendance globalsetting get`，仅管理员）。原样返回。
    ///
    /// `scope` 是范围确认（企业 / 全公司 / 所有人），不发给服务端。
    pub async fn get_global_setting(
        &self,
        setting_scene: &str,
        scope: &str,
    ) -> ApiResult {
        let args = (|| {
            req_str(setting_scene, "setting-scene")?;
            check_enum(Some(setting_scene), "setting-scene", SETTING_SCENES)?;
            validate_scope(scope)?;
            Ok(json!({ "RuleMcpQueryGlobalSettingRequest": { "settingScene": setting_scene } }))
        })();
        rd_raw(self, W, "query_global_setting", args).await
    }

    /// 更新全局规则设置（dws `attendance globalsetting save`，仅管理员）。写操作，原样返回。
    pub async fn save_global_setting(&self, o: SaveGlobalSettingOptions) -> ApiResult {
        let args = (|| {
            req_str(&o.setting_scene, "setting-scene")?;
            validate_scope(&o.scope)?;
            let scene = o.setting_scene.as_str();
            if !SETTING_SCENES.contains(&scene) {
                return Err(verr(format!(
                    "无效的 --setting-scene {scene:?}，支持: {}",
                    SETTING_SCENES.join(", ")
                )));
            }
            let mut req = Obj::new();
            req.insert("settingScene".into(), json!(scene));
            collect_setting_fields(&mut req, scene, global_setting_fields(&o), "global ")?;
            Ok(json!({ "RuleMcpSaveGlobalSettingRequest": req }))
        })();
        wr(
            self,
            "考勤：保存全局规则设置",
            json!({ "scope": o.scope, "settingScene": o.setting_scene }),
            "save_global_setting",
            args,
        )
        .await
    }

    /* ---------------- 报表 ---------------- */

    /// 获取企业考勤报表字段列表（dws `attendance +list-report-columns` / `attendance report columns`）。原样返回。
    pub async fn list_report_columns(&self) -> ApiResult {
        self.read(W, "get_report_columns", json!({})).await
    }

    /// 按字段查询考勤报表数据（dws `attendance +query-report-data` / `attendance report query-data`）。
    ///
    /// 返回 `{value: <result>}`。
    pub async fn query_report_data(&self, o: QueryReportDataOptions) -> ApiResult {
        const T: &str = "get_report_columns_value";
        let args = (|| {
            req_list(&o.users, "users")?;
            req_list(&o.columns, "columns")?;
            check_report_range(&o.start, &o.end)?;
            let mut ids: Vec<i64> = Vec::new();
            for c in &o.columns {
                let c = c.trim();
                if c.is_empty() {
                    continue;
                }
                ids.push(
                    c.parse::<i64>()
                        .map_err(|_| verr(format!("无效的字段 ID {c:?}，必须为数字")))?,
                );
            }
            Ok(json!({ "McpQueryParam": {
                "targetUserIds": o.users,
                "columnIds": if ids.is_empty() { Value::Null } else { json!(ids) },
                "fromDate": o.start,
                "toDate": o.end,
            } }))
        })();
        rd(self, W, T, args, |d| {
            Ok(json!({ "value": require_result(d, &op(W, T))? }))
        })
        .await
    }

    /// 查询用户假期数据（dws `attendance +query-report-leave` / `attendance report query-leave`）。原样返回。
    pub async fn query_report_leave(&self, o: QueryReportLeaveOptions) -> ApiResult {
        let args = (|| {
            req_list(&o.users, "users")?;
            check_report_range(&o.start, &o.end)?;
            Ok(json!({ "McpLeaveQueryParam": {
                "targetUserIds": o.users,
                "leaveNames": o.leave_names,
                "fromDate": o.start,
                "toDate": o.end,
            } }))
        })();
        rd_raw(self, W, "get_leave_time_by_leave_names", args).await
    }

    /* ---------------- 假期 ---------------- */

    /// 查询当前用户假期规则列表（dws `attendance +list-leave-types` / `attendance vacation types`）。
    ///
    /// 返回 `{count, leaveTypes, complete: true}`；每项 leaveCode 必须是非空且不重复的字符串。
    pub async fn list_leave_types(&self) -> ApiResult {
        const T: &str = "get_leave_types";
        rd(self, W, T, Ok(json!({ "McpLeaveTypeRequest": {} })), |d| {
            let items = require_collection(d, &op(W, T), &["result"])?;
            validate_expected_strings(&items, "leaveCode", "")?;
            Ok(collection_payload("leaveTypes", items, true, Obj::new()))
        })
        .await
    }

    /// 查询员工假期余额（dws `attendance +get-leave-balance` / `attendance vacation balance`）。原样返回。
    pub async fn get_leave_balance(
        &self,
        users: &[String],
        leave_code: Option<&str>,
    ) -> ApiResult {
        let args = req_list(users, "users").map(|_| {
            let mut req = json!({ "targetUserIds": users });
            if let Some(c) = leave_code.filter(|s| !s.is_empty()) {
                req["leaveCode"] = json!(c);
            }
            json!({ "McpLeaveBalanceRequest": req })
        });
        rd_raw(self, W, "get_leave_balance_quota", args).await
    }

    /// 查询员工假期余额变更记录（dws `attendance +get-leave-records` / `attendance vacation records`）。
    ///
    /// 返回 `{count, records, complete: true}`。
    pub async fn list_leave_records(&self, o: GetLeaveRecordsOptions) -> ApiResult {
        const T: &str = "get_leave_balance_records_v2";
        let args = (|| {
            if o.user.is_empty() {
                return Err(verr("--user 不能为空"));
            }
            let s = day_millis(&o.start)?;
            let e = day_millis(&o.end)?;
            if e < s {
                return Err(verr("--end 不能早于 --start"));
            }
            let mut req = json!({
                "targetUserId": o.user,
                "startTimeStamp": s,
                "endTimeStamp": e,
            });
            if let Some(c) = non_empty(&o.leave_code) {
                req["leaveCode"] = json!(c);
            }
            Ok(json!({ "McpLeaveRecordRequest": req }))
        })();
        rd(self, W, T, args, |d| {
            let items = require_collection(d, &op(W, T), &["result"])?;
            Ok(collection_payload("records", items, true, Obj::new()))
        })
        .await
    }

    /// 更新假期规则（dws `attendance +update-leave-type` / `attendance vacation update-type`）。写操作，原样返回。
    pub async fn update_leave_type(&self, o: UpdateLeaveTypeOptions) -> ApiResult {
        let args = (|| {
            req_str(&o.leave_code, "leave-code")?;
            check_enum(o.unit.as_deref(), "unit", &["day", "halfDay", "hour"])?;
            check_enum(
                o.when_can_leave.as_deref(),
                "when-can-leave",
                &["entry", "formal"],
            )?;
            let mut req = Obj::new();
            req.insert("leaveCode".into(), json!(o.leave_code));
            let mut changed = 0;
            if let Some(v) = &o.name {
                req.insert("leaveName".into(), json!(v));
                changed += 1;
            }
            if let Some(v) = &o.unit {
                req.insert("leaveUnit".into(), json!(v));
                changed += 1;
            }
            if let Some(v) = o.paid {
                req.insert("paidLeave".into(), json!(v));
                changed += 1;
            }
            if let Some(v) = o.per_hours {
                if v > 0 {
                    req.insert("perHoursInDay".into(), json!(v));
                }
                changed += 1;
            }
            if let Some(v) = &o.when_can_leave {
                if !v.is_empty() {
                    req.insert("whenCanLeave".into(), json!(v));
                }
                changed += 1;
            }
            if let Some(v) = &o.visibility_rules {
                match v {
                    Value::Null => {}
                    Value::Array(a) if a.is_empty() => {
                        return Err(verr("--visibility-rules 不能是空数组，如需改为全公司可见请显式传 [{\"type\":\"dept\",\"visible\":[\"-1\"]}]"))
                    }
                    Value::Array(a) if a.iter().all(Value::is_object) => {
                        req.insert("visibilityRules".into(), v.clone());
                    }
                    _ => return Err(verr("--visibility-rules 必须是 JSON 对象数组")),
                }
                changed += 1;
            }
            if changed == 0 {
                return Err(verr("至少需要指定一个更新字段：--name / --unit / --paid / --per-hours / --when-can-leave / --visibility-rules"));
            }
            Ok(json!({ "McpSaveLeaveTypeRequest": req }))
        })();
        wr(
            self,
            "考勤：更新假期规则",
            json!({ "leaveCode": o.leave_code }),
            "save_leave_type",
            args,
        )
        .await
    }

    /// 设置员工假期余额（dws `attendance +save-leave-balance` / `attendance vacation save-balance`）。写操作，原样返回。
    ///
    /// quotaNum 按 dws 发送 `int(num*100)` 的字符串（7.5 → "750"）。
    pub async fn save_leave_balance(&self, o: SaveLeaveBalanceOptions) -> ApiResult {
        let args = (|| {
            req_str(&o.target, "target")?;
            req_str(&o.leave_code, "leave-code")?;
            req_str(&o.reason, "reason")?;
            if !o.num.is_finite() {
                return Err(verr("--num 格式错误（应为数字，如 8 或 7.5）"));
            }
            let mut req = json!({
                "targetUserId": o.target,
                "leaveCode": o.leave_code,
                "quotaNum": ((o.num * 100.0) as i64).to_string(),
                "reason": o.reason,
            });
            if let Some(s) = non_empty(&o.start) {
                req["startTime"] = json!(date_to_millis(s, false)?);
            }
            if let Some(e) = non_empty(&o.end) {
                req["endTime"] = json!(date_to_millis(e, true)?);
            }
            Ok(json!({ "McpUpdateLeaveBalanceRequest": req }))
        })();
        wr(
            self,
            "考勤：设置假期余额",
            json!({ "target": o.target, "leaveCode": o.leave_code }),
            "update_leave_balance",
            args,
        )
        .await
    }

    /* ---------------- 签到 / 改签 ---------------- */

    /// 查询员工签到记录（dws `attendance +get-checkin-record` / `attendance checkin records`）。
    ///
    /// 返回 `{count, records, complete: true}`（取 `result.list`）。
    pub async fn list_checkin_records(&self, o: GetCheckinRecordOptions) -> ApiResult {
        const T: &str = "get_checkin_record";
        let args = (|| {
            validate_user_ids(&o.staff_ids, 100)?;
            if o.operator_corp_id.is_empty() || o.operator_staff_id.is_empty() {
                return Err(verr("--operator-corp-id 与 --operator-staff-id 不能为空"));
            }
            let s = parse_dt(&o.start)
                .filter(|_| o.start.trim() == o.start)
                .ok_or_else(|| verr("--start 格式错误，应为 yyyy-MM-dd HH:mm:ss"))?;
            let e = parse_dt(&o.end)
                .filter(|_| o.end.trim() == o.end)
                .ok_or_else(|| verr("--end 格式错误，应为 yyyy-MM-dd HH:mm:ss"))?;
            if e < s {
                return Err(verr("--end 不能早于 --start"));
            }
            if e - s > Duration::days(7) {
                return Err(verr("--start 到 --end 的跨度不能超过 7 天"));
            }
            Ok(json!({ "QueryMcpUserRecordRequest": {
                "operatorCorpId": o.operator_corp_id,
                "operatorStaffId": o.operator_staff_id,
                "staffIds": o.staff_ids,
                "startTime": o.start,
                "endTime": o.end,
            } }))
        })();
        rd(self, W, T, args, |d| {
            let items = require_collection(d, &op(W, T), &["result.list"])?;
            Ok(collection_payload("records", items, true, Obj::new()))
        })
        .await
    }

    /// BOSS 改签打卡记录（dws `attendance +boss-check` / `attendance boss-check`）。写操作，原样返回。
    ///
    /// plan_id 与 result_id 至少一个，同时给时优先用 result_id。
    pub async fn correct_check_record(&self, o: BossCheckOptions) -> ApiResult {
        let args = (|| {
            check_enum(
                o.result.as_deref(),
                "result",
                &[
                    "Normal",
                    "TimesResultA",
                    "TimesResultB",
                    "TimesResultC",
                    "TimesResultD",
                    "TimesResultE",
                    "TimesResultF",
                ],
            )?;
            let mut req = Obj::new();
            if let Some(r) = non_empty(&o.result_id) {
                req.insert("resultId".into(), json!(r));
            } else if let Some(p) = non_empty(&o.plan_id) {
                req.insert("planId".into(), json!(p));
            } else {
                return Err(verr("--plan-id 与 --result-id 至少需要提供一个"));
            }
            if let Some(v) = &o.time {
                req.insert("bossCheckTime".into(), json!(v));
            }
            if let Some(v) = &o.result {
                req.insert("result".into(), json!(v));
            }
            if let Some(v) = o.absent_min {
                req.insert("absentMin".into(), json!(v));
            }
            if let Some(v) = &o.remark {
                req.insert("remark".into(), json!(v));
            }
            Ok(json!({ "BossCheckMcpRequest": req }))
        })();
        wr(
            self,
            "考勤：BOSS 改签",
            json!({ "resultId": o.result_id, "planId": o.plan_id }),
            "boss_check",
            args,
        )
        .await
    }
}

/* ------------------------------------------------------------------ */
/* 其余辅助                                                            */
/* ------------------------------------------------------------------ */

/// `+calculate-approve-duration` 的 detail_list 校验 + workDate 字符串转毫秒。
fn check_detail_list(v: &Value, mode: i64) -> DtResult<Value> {
    let bad = || {
        verr("--detail-list 必须为 JSON 数组，如 [{\"workDate\":\"2026-09-01 00:00:00\",\"durationInHour\":\"4\"}]")
    };
    let arr = v.as_array().ok_or_else(bad)?;
    if arr.is_empty() {
        return Err(verr("--detail-list 不能为空数组"));
    }
    let mut out = Vec::with_capacity(arr.len());
    for (i, item) in arr.iter().enumerate() {
        let n = i + 1;
        let m = item.as_object().ok_or_else(bad)?;
        match m.get("workDate") {
            Some(Value::String(wd)) => {
                if wd.is_empty() {
                    return Err(verr(format!("--detail-list 第 {n} 项缺少 workDate")));
                }
                if parse_dt(wd).is_none() || wd.trim() != wd {
                    return Err(verr(format!(
                        "--detail-list 第 {n} 项 workDate 格式必须为 yyyy-MM-dd HH:mm:ss"
                    )));
                }
            }
            Some(Value::Number(num)) => {
                let f = num.as_f64().unwrap_or(f64::NAN);
                if !f.is_finite() || f.trunc() != f || !(1e12..1e13).contains(&f) {
                    return Err(verr(format!(
                        "--detail-list 第 {n} 项 workDate 必须为 13 位毫秒时间戳整数"
                    )));
                }
            }
            _ => {
                return Err(verr(format!(
                    "--detail-list 第 {n} 项 workDate 必须为 yyyy-MM-dd HH:mm:ss 字符串或毫秒时间戳"
                )))
            }
        }
        let (hour, day) = (m.get("durationInHour"), m.get("durationInDay"));
        match (hour, day) {
            (None, None) => {
                return Err(verr(format!(
                    "--detail-list 第 {n} 项缺少 durationInHour 或 durationInDay"
                )))
            }
            (Some(_), Some(_)) => {
                return Err(verr(format!(
                    "--detail-list 第 {n} 项 durationInHour 与 durationInDay 互斥"
                )))
            }
            _ => {}
        }
        if let Some(h) = hour {
            if mode != 3 {
                return Err(verr(format!(
                    "--detail-list 第 {n} 项 durationInHour 仅适用于 --duration-mode 3（小时）"
                )));
            }
            positive_finite(h)
                .map_err(|e| verr(format!("--detail-list 第 {n} 项 durationInHour {e}")))?;
        }
        if let Some(d) = day {
            if mode != 1 && mode != 2 {
                return Err(verr(format!(
                    "--detail-list 第 {n} 项 durationInDay 仅适用于 --duration-mode 1/2（天/半天）"
                )));
            }
            positive_finite(d)
                .map_err(|e| verr(format!("--detail-list 第 {n} 项 durationInDay {e}")))?;
        }
        let mut m = m.clone();
        // 服务端只采信毫秒 number 形态的 workDate（dws 注释：字符串会被静默忽略）。
        if let Some(Value::String(s)) = m.get("workDate") {
            if let Some(t) = parse_dt(s) {
                m.insert("workDate".into(), json!(ms(t)));
            }
        }
        out.push(Value::Object(m));
    }
    Ok(Value::Array(out))
}

/// `+query-report-data` / `+query-report-leave`：开始 / 结束必须是 yyyy-MM-dd HH:mm:ss。
fn check_report_range(start: &str, end: &str) -> DtResult<()> {
    if parse_dt(start).is_none() || start.trim() != start {
        return Err(verr("--start 格式错误，应为 yyyy-MM-dd HH:mm:ss"));
    }
    if parse_dt(end).is_none() || end.trim() != end {
        return Err(verr("--end 格式错误，应为 yyyy-MM-dd HH:mm:ss"));
    }
    Ok(())
}

/// dws `validateGlobalSettingScope`。
fn validate_scope(scope: &str) -> DtResult<()> {
    req_str(scope, "scope")?;
    match scope.trim() {
        "企业" | "全公司" | "所有人" => Ok(()),
        s => Err(verr(format!(
            "无效的 --scope {s:?}，必须明确为：企业、全公司 或 所有人"
        ))),
    }
}

/// (flag 名, 请求字段, 适用场景, 值)。
type SettingField = (&'static str, &'static str, &'static str, Option<Value>);

fn b(v: Option<bool>) -> Option<Value> {
    v.map(Value::Bool)
}

fn i(v: Option<i64>) -> Option<Value> {
    v.map(|n| json!(n))
}

/// dws `selfSettingSaveFlagSpecs`（顺序一致）。
fn self_setting_fields(o: &SaveSelfSettingOptions) -> Vec<SettingField> {
    vec![
        (
            "check-remind-setting",
            "checkRemindSetting",
            "checkRemind",
            o.check_remind_setting.clone(),
        ),
        (
            "check-remind-user-on-duty",
            "checkRemindUserOnDuty",
            "checkRemind",
            b(o.check_remind_user_on_duty),
        ),
        (
            "check-remind-user-off-duty",
            "checkRemindUserOffDuty",
            "checkRemind",
            b(o.check_remind_user_off_duty),
        ),
        (
            "enable-onduty-check-remind-of-pc",
            "enableOndutyCheckRemindOfPc",
            "checkRemind",
            b(o.enable_onduty_check_remind_of_pc),
        ),
        (
            "enable-offduty-check-remind-of-pc",
            "enableOffdutyCheckRemindOfPc",
            "checkRemind",
            b(o.enable_offduty_check_remind_of_pc),
        ),
        (
            "onduty-check-type",
            "ondutyCheckType",
            "fastCheck",
            i(o.onduty_check_type),
        ),
        (
            "offduty-check-type",
            "offdutyCheckType",
            "fastCheck",
            i(o.offduty_check_type),
        ),
        (
            "onduty-remind-start-min",
            "ondutyRemindStartMin",
            "fastCheck",
            i(o.onduty_remind_start_min),
        ),
        (
            "onduty-remind-end-min",
            "ondutyRemindEndMin",
            "fastCheck",
            i(o.onduty_remind_end_min),
        ),
        (
            "offduty-remind-start-min",
            "offdutyRemindStartMin",
            "fastCheck",
            i(o.offduty_remind_start_min),
        ),
        (
            "offduty-remind-end-min",
            "offdutyRemindEndMin",
            "fastCheck",
            i(o.offduty_remind_end_min),
        ),
        (
            "fast-check-late-need-confirm",
            "fastCheckLateNeedConfirm",
            "fastCheck",
            b(o.fast_check_late_need_confirm),
        ),
        (
            "can-update-off-duty",
            "canUpdateOffDuty",
            "fastCheck",
            b(o.can_update_off_duty),
        ),
        (
            "voice-remind-switch",
            "voiceRemindSwitch",
            "fastCheck",
            b(o.voice_remind_switch),
        ),
        (
            "vibration-remind-switch",
            "vibrationRemindSwitch",
            "fastCheck",
            b(o.vibration_remind_switch),
        ),
        (
            "check-result-msg",
            "checkResultMsg",
            "checkResultNotify",
            i(o.check_result_msg),
        ),
        (
            "lack-send-todo-msg",
            "lackSendTodoMsg",
            "lackRemind",
            i(o.lack_send_todo_msg),
        ),
        (
            "lack-remind-user",
            "lackRemindUser",
            "lackRemind",
            i(o.lack_remind_user),
        ),
        (
            "person-daily-report-switch",
            "personDailyReportSwitch",
            "personalAttendStatNotify",
            i(o.person_daily_report_switch),
        ),
        (
            "person-week-report-type",
            "personWeekReportType",
            "personalAttendStatNotify",
            i(o.person_week_report_type),
        ),
        (
            "person-month-report-type",
            "personMonthReportType",
            "personalAttendStatNotify",
            i(o.person_month_report_type),
        ),
        (
            "boss-push-start-min",
            "bossPushStartMin",
            "bossAttendStatNotify",
            i(o.boss_push_start_min),
        ),
        (
            "boss-week-report-type",
            "bossWeekReportType",
            "bossAttendStatNotify",
            i(o.boss_week_report_type),
        ),
        (
            "boss-month-report-type",
            "bossMonthReportType",
            "bossAttendStatNotify",
            i(o.boss_month_report_type),
        ),
    ]
}

/// dws `globalSettingSaveFlagSpecs`（顺序一致）。
fn global_setting_fields(o: &SaveGlobalSettingOptions) -> Vec<SettingField> {
    vec![
        (
            "check-remind-corp",
            "checkRemindCorp",
            "checkRemind",
            b(o.check_remind_corp),
        ),
        (
            "check-remind-pc-corp",
            "checkRemindPcCorp",
            "checkRemind",
            b(o.check_remind_pc_corp),
        ),
        (
            "fast-check-corp",
            "fastCheckCorp",
            "fastCheck",
            b(o.fast_check_corp),
        ),
        (
            "enable-check-cert-push",
            "enableCheckCertPush",
            "checkResultNotify",
            b(o.enable_check_cert_push),
        ),
        (
            "lack-remind-corp",
            "lackRemindCorp",
            "lackRemind",
            b(o.lack_remind_corp),
        ),
        (
            "enable-personal-daily-report",
            "enablePersonalDailyReport",
            "personalAttendStatNotify",
            b(o.enable_personal_daily_report),
        ),
        (
            "enable-personal-weekly-report",
            "enablePersonalWeeklyReport",
            "personalAttendStatNotify",
            b(o.enable_personal_weekly_report),
        ),
        (
            "enable-personal-weekly-report-card",
            "enablePersonalWeeklyReportCard",
            "personalAttendStatNotify",
            b(o.enable_personal_weekly_report_card),
        ),
        (
            "enable-personal-monthly-report",
            "enablePersonalMonthlyReport",
            "personalAttendStatNotify",
            b(o.enable_personal_monthly_report),
        ),
        (
            "boss-daily-report-type",
            "bossDailyReportType",
            "bossAttendStatNotify",
            i(o.boss_daily_report_type),
        ),
        (
            "boss-weekly-report-type",
            "bossWeeklyReportType",
            "bossAttendStatNotify",
            i(o.boss_weekly_report_type),
        ),
        (
            "boss-monthly-report-type",
            "bossMonthlyReportType",
            "bossAttendStatNotify",
            i(o.boss_monthly_report_type),
        ),
    ]
}

/// dws `collectSelfSettingSaveRequest` / `collectGlobalSettingSaveRequest`。
fn collect_setting_fields(
    req: &mut Obj,
    scene: &str,
    fields: Vec<SettingField>,
    kind: &str,
) -> DtResult<()> {
    let mut invalid: Vec<String> = Vec::new();
    let mut count = 0;
    for (flag, field, field_scene, value) in fields {
        let Some(v) = value else { continue };
        if field_scene != scene {
            invalid.push(format!("--{flag}"));
            continue;
        }
        req.insert(field.into(), v);
        count += 1;
    }
    if !invalid.is_empty() {
        return Err(verr(format!(
            "{} 不能与 --setting-scene {scene} 一起使用",
            invalid.join(", ")
        )));
    }
    if count == 0 {
        return Err(verr(format!("至少需要一个 {scene} {kind}设置字段")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn month_range_and_add_months() {
        assert!(validate_month_range("2026-04-01", "2026-05-01").is_ok());
        assert!(validate_month_range("2026-04-01", "2026-05-02").is_err());
        assert!(validate_month_range("2026-04-02", "2026-04-01").is_err());
        assert!(validate_month_range("2026-4-1", "2026-04-02").is_err());
        assert_eq!(
            add_months(NaiveDate::from_ymd_opt(2026, 1, 31).unwrap(), 1),
            NaiveDate::from_ymd_opt(2026, 3, 3).unwrap()
        );
        assert_eq!(
            add_months(NaiveDate::from_ymd_opt(2026, 12, 15).unwrap(), 1),
            NaiveDate::from_ymd_opt(2027, 1, 15).unwrap()
        );
    }

    #[test]
    fn dates() {
        let d = day_millis("2026-04-01").unwrap();
        assert_eq!(d, 1774972800000);
        assert_eq!(date_to_millis("2026-04-01", true).unwrap(), d + 86_399_999);
        assert_eq!(
            flex_millis("2026-04-01 08:00:00").unwrap(),
            d + 8 * 3_600_000
        );
        assert_eq!(day_datetime("2026-04-01").unwrap(), "2026-04-01 00:00:00");
        assert!(flex_millis("2026/04/01").is_err());
    }

    #[test]
    fn class_check_time() {
        let mut vo = json!({ "sections": [{ "times": [{ "checkTime": "09:00" }, { "checkTime": 5 }] }],
            "setting": { "topRestTimeList": [{ "checkTime": "12:30" }] } });
        convert_class_check_time(vo.as_object_mut().unwrap());
        assert_eq!(vo["sections"][0]["times"][0]["checkTime"], json!(3_600_000));
        assert_eq!(vo["sections"][0]["times"][1]["checkTime"], json!(5));
        assert_eq!(
            vo["setting"]["topRestTimeList"][0]["checkTime"],
            json!(16_200_000)
        );
    }

    #[test]
    fn page_evidence_rules() {
        let d =
            json!({ "success": true, "result": { "totalCount": 3, "totalPage": 2, "items": [] } });
        let (c, extra) = page_evidence(&d, "x", 1, 2, 2).unwrap();
        assert!(!c);
        assert_eq!(extra["nextPage"], 2);
        let (c, _) = page_evidence(&d, "x", 2, 2, 1).unwrap();
        assert!(c);
        let e = page_evidence(&d, "x", 1, 2, 1).unwrap_err();
        assert_eq!(e.code.as_deref(), Some("pagination_short_page"));
        let none = json!({ "success": true, "result": {} });
        assert_eq!(
            page_evidence(&none, "x", 1, 2, 0)
                .unwrap_err()
                .code
                .as_deref(),
            Some("missing_pagination_evidence")
        );
    }

    #[test]
    fn current_user_strict() {
        let ok = json!({ "success": true, "result": [{ "userId": "u1", "orgEmployeeModel": { "userId": "u1" } }] });
        assert_eq!(strict_current_user_id(&ok), "u1");
        let conflict = json!({ "success": true, "result": [{ "userId": "u1", "orgEmployeeModel": { "userId": "u2" } }] });
        assert_eq!(strict_current_user_id(&conflict), "");
        let two = json!({ "success": true, "result": [{ "userId": "u1" }, { "userId": "u2" }] });
        assert_eq!(strict_current_user_id(&two), "");
    }
}
