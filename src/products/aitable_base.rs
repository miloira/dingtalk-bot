//! dws `aitable`（AI 表格）产品的 Base / 数据表 / 字段 / 分区 / 权限角色 / 引导部分。
//!
//! 移植自 dws：
//! - `internal/shortcut/aitable/*.go` 的快捷命令：`+base-list` `+base-search` `+base-get`
//!   `+base-get-primary-doc-id` `+base-update` `+base-delete` `+base-copy` `+base-schema-snapshot`
//!   `+base-bootstrap` `+table-get` `+table-update` `+table-delete` `+table-bootstrap` `+table-copy`
//!   `+field-get` `+field-update` `+field-delete` `+field-create` `+field-wait-ai` `+field-run-ai`
//!   `+template-search` `+section-*` `+advperm-*` `+role-*` `+url-resolve` `+task-report`；
//! - `internal/helpers/aitable*.go` 里同领域的原子命令（`aitable base|table|field|field-group|template|
//!   advperm|section ...`）；
//! - 依赖的 `internal/shortcut/aitabletarget`（URL 解析）、`internal/aitablenavigation`（链接保留）、
//!   `internal/aitableprotocol`（字段名校验）。
//!
//! 快捷命令与原子命令调用同一工具、参数一致时合并成一个方法（取两边更严格的校验），语义不同的
//! （如 `field create` 原子命令与 `+field-create` 组合命令）分成两个方法；方法注释里标了对应的 dws 命令。
//!
//! 约定：
//! - 写操作走 [`crate::Client::write`]（受 dry_run 控制、写日志）；读操作不受 dry_run 影响。组合命令
//!   （`+base-copy` / `+base-bootstrap` / `+table-bootstrap` / `+table-copy` / `+field-create`）在 dry_run 时
//!   返回 `status=planned` 的计划，不执行写入；失败时 `ok=false`，`error_code=aitable_composite_<status>`，
//!   `data` 为完整的 `aitable.composite.v1` 回执（含已知副作用与 checkpoint），不要盲目重试。
//! - JSON 参数（`fields` / `tables` / `members` / `config` 等）用 [`serde_json::Value`] 传，也接受 JSON 字符串。
//! - 原属 `aitable-helper` 路由的工具（高级权限开关、角色增删改查、分区）先调 `aitable-helper`，
//!   报“工具不存在”时改调统一服务 `aitable`（dws 由能力发现选路）。
//! - dws 的 `--yes` 交互确认、`--format`、只读重试（指数退避）没有移植。

mod ai_wait;
mod build_plan;
mod base;
mod field;
mod perm;
mod table;
mod task;
mod url;
mod util;

pub use self::ai_wait::AitableFieldWaitAiOptions;
pub use self::build_plan::AitableBuildPlanOptions;
pub use self::base::{
    AitableBaseBootstrapOptions, AitableBaseCopyOptions, AitableBaseCreateOptions,
    AitableBaseListOptions, AitableTemplateSearchOptions,
};
pub use self::field::{
    AitableFieldCreateAtomicOptions, AitableFieldCreateOptions, AitableFieldGroupCreateOptions,
    AitableFieldGroupMoveOptions, AitableFieldGroupUpdateOptions, AitableFieldRunAiOptions,
    AitableFieldSearchOptionsOptions, AitableFieldUpdateOptions,
};
pub use self::perm::{
    AitableRoleMembersUpdateOptions, AitableRoleOptions, AitableSectionCreateOptions,
    AitableSectionListNodesOptions, AitableSectionMoveNodeOptions,
};
pub use self::table::{
    AitableTableCopyOptions, AitableTableCreateOptions, AitableTableUpdateOptions,
};
pub use self::task::AitableTaskReportOptions;
