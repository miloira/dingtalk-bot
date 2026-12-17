//! dws `aitable` 中未归入 base / record / view / dash 四个分区的命令。
//!
//! 移植自 dws：
//! - `internal/helpers/aitable_entity_filter.go` + `internal/shortcut/aitabletarget/entity.go`：`aitable entity search`；
//! - `internal/helpers/aitable_ask.go`：`aitable ask`（自然语言问数，工具 `otable_ask`）；
//! - `internal/helpers/aitable_api_key.go` + `internal/aitableprotocol/sql_sheet_key.go`：
//!   `aitable supabase api-key create|list|revoke`（旧路径 `aitable api-key ...` 等价）；
//! - `internal/shortcut/aitable/parity_form.go`：`+form-submit`（提交后按 rowId 精确读回并比较单元格）；
//! - `internal/helpers/aitable.go`：`aitable form questions create|delete`（复用 field create / delete）、
//!   `aitable record get`（`record query --record-ids` 的窄别名）；
//! - `internal/shortcut/aitable/parity_resolve.go` + `aitabletarget.ResolveChildName`：`+resolve-field` / `+resolve-view`。
//!
//! 方法统一以 `aitable_` 开头，注释第一行标了对应的 dws 命令。读操作不受 dry_run 影响；
//! 写操作走 [`crate::Client::write`]（受 dry_run 控制、写日志）。
mod api_key;
mod ask;
mod cells;
mod common;
mod entity;
mod form;
mod resolve;
pub use ask::AitableAskOptions;
pub use form::{AitableFormQuestionsCreateOptions, AitableFormSubmitOptions};
pub use resolve::AitableRecordGetOptions;
