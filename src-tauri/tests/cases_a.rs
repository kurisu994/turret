//! 说明性存根文件（不可删除时的去重占位）：
//!
//! M1.0 全套验收用例（`a01`–`a16`）、故障注入反向证明与 Q0/Q10 审计已正式注册至
//! 单一权威集成测试目标 `src-tauri/tests/acceptance.rs`（通过 `#[path = "cases/a.rs"] mod a;`），
//! 使 `cargo test --locked --test acceptance a15` 等标准命令直接命中真实用例。
//!
//! 本文件刻意不声明任何 `mod` 或 `#[test]`，避免重复编译 `cases/a.rs` 导致用例双份运行。
