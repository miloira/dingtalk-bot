//! dws 其余产品（chat / event 之外）的原生移植。每个子模块对应 dws `internal/shortcut/<产品>`。
//!
//! 方法按产品分组，通过 [`DingTalkBot`] 上的同名入口访问，方法名是“动词_名词”：
//!
//! ```no_run
//! # async fn demo(bot: &dingtalk_bot::DingTalkBot) {
//! bot.contact().search_users("张三").await;
//! bot.sheet().get_filter("node-id", "sheet-id").await;
//! # }
//! ```
//!
//! 方法注释里标了对应的 dws 命令。

use crate::bot::DingTalkBot;

macro_rules! product_apis {
    ($($(#[$doc:meta])* $acc:ident => $ty:ident;)*) => {
        $(
            $(#[$doc])*
            ///
            /// 由 [`DingTalkBot`] 上的同名方法创建；可以直接使用 `DingTalkBot` 的全部方法（`Deref`）。
            #[derive(Clone, Copy)]
            pub struct $ty<'a>(pub(crate) &'a DingTalkBot);

            impl std::ops::Deref for $ty<'_> {
                type Target = DingTalkBot;
                fn deref(&self) -> &DingTalkBot {
                    self.0
                }
            }
        )*

        impl DingTalkBot {
            $(
                $(#[$doc])*
                pub fn $acc(&self) -> $ty<'_> {
                    $ty(self)
                }
            )*
        }
    };
}

product_apis! {
    /// 通讯录（dws `contact`）。
    contact => ContactApi;
    /// AI 搜索（dws `aisearch`）。
    aisearch => AisearchApi;
    /// 日历（dws `calendar`）。
    calendar => CalendarApi;
    /// 待办（dws `todo`）。
    todo => TodoApi;
    /// 审批（dws `oa`）。
    oa => OaApi;
    /// 日志（dws `report`）。
    report => ReportApi;
    /// DING（dws `ding`）。
    ding => DingApi;
    /// 邮箱（dws `mail`）。
    mail => MailApi;
    /// 文档（dws `doc`）。
    doc => DocApi;
    /// 钉盘（dws `drive`）。
    drive => DriveApi;
    /// 知识库（dws `wiki`）。
    wiki => WikiApi;
    /// AI 听记（dws `minutes`）。
    minutes => MinutesApi;
    /// 考勤（dws `attendance`）。
    attendance => AttendanceApi;
    /// 电子表格（dws `sheet`）。
    sheet => SheetApi;
    /// 开发文档（dws `devdoc`）。
    devdoc => DevdocApi;
    /// 直播（dws `live`）。
    live => LiveApi;
    /// 人才档案（dws `hrbrain`）。
    hrbrain => HrbrainApi;
    /// 授权（dws `pat`）。
    pat => PatApi;
    /// AI 表格（dws `aitable`）。
    aitable => AitableApi;
    /// 白板（dws `whiteboard`）。
    whiteboard => WhiteboardApi;
    /// 开发者应用（dws `devapp` / `dev`）。
    devapp => DevappApi;
    /// 目标（dws `agoal`）。
    agoal => AgoalApi;
}

pub(crate) mod common;
pub mod contact;
pub mod aisearch;
pub mod calendar;
pub mod todo;
pub mod oa;
pub mod report;
pub mod ding;
pub mod mail;
pub mod doc;
pub mod drive;
pub mod wiki;
pub mod minutes;
pub mod attendance;
pub mod sheet;
pub mod devdoc;
pub mod live;
pub mod hrbrain;
pub mod pat;
pub mod calendar_smart;
pub mod aitable_base;
pub mod aitable_record;
pub mod aitable_view;
pub mod aitable_dash;
pub mod whiteboard;
pub mod devapp;
pub mod agoal;
pub mod aitable_misc;
pub mod aitable_smart;
