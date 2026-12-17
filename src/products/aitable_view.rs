//! dws `aitable`（AI 表格）的“视图 / 表单 / 自动化流程”部分。
//!
//! 移植自 dws `internal/shortcut/aitable/{aitable,parity_view,view_preset,parity_form,
//! parity_workflow_list,workflow_deploy}.go` 里的 `+view-*` / `+form-*` / `+workflow-*` 快捷命令，
//! 以及 `internal/helpers/aitable*.go` 里 `aitable view|form|workflow ...` 原子命令。
//! 方法统一以 `aitable_` 开头，注释第一行标了对应的 dws 命令。
//!
//! MCP 产品：`aitable`（主服务）与 `aitable-helper`（辅助服务），与 dws 的 `serverMain` / `serverHelper` 对应。
//! 写操作走 [`crate::bot::Client::write`]（受 dry_run 控制、写日志）；读操作不受 dry_run 影响。

mod common;
mod form;
mod form_field;
mod form_share;
mod view;
mod view_filter;
pub(crate) mod view_preset;
mod workflow;
mod workflow_deploy;

pub use form::*;
pub use form_field::*;
pub use form_share::*;
pub use view::*;
pub use view_preset::*;
pub use workflow::*;
pub use workflow_deploy::*;
