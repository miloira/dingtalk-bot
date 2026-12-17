//! dws 其余产品（chat / event 之外）的原生移植。每个子模块对应 dws `internal/shortcut/<产品>`，
//! 以 `impl DingTalkBot` 方法的形式提供；方法注释里标了对应的 dws 命令。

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
