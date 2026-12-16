//! genome-vr 的可复用工作流组件。
//!
//! 当前二进制与集成测试复用该架构；库中的工作存储可以独立测试和使用。

pub mod agent;
pub mod artifact;
pub mod background;
pub mod config;
pub mod context;
pub mod discussion;
pub mod efficiency;
pub mod execution;
pub mod input;
pub mod lane;
pub mod lifecycle;
pub mod logging;
pub mod model;
pub mod model_routing;
pub mod orchestrator;
pub mod plan;
pub mod project;
pub mod role;
pub mod runbook;
pub mod session;
pub mod skill;
pub mod slice;
pub mod terminal;
pub mod tool;
pub mod tui;
pub mod work;
