//! Caldec: a token-efficient context compiler for agentic development.
//!
//! Current scope: project boundary, file tracking, symbol extraction, the
//! symbol graph (incremental), `caldec query`, and the agent instruction
//! files `caldec init` writes.
//! See `checklist.md`.

pub mod agents;
pub mod apply;
pub mod flow;
pub mod fold;
pub mod gather;
pub mod graph;
pub mod index;
pub mod lang;
pub mod project;
pub mod query;
pub mod state;
pub mod symbols;
pub mod taskmap;
pub mod types;
pub mod walk;
