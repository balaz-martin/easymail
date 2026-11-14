//! Data transfer objects for the FFI boundary.
//!
//! These are the only types that cross the PyO3 boundary.
//! Internal Rust objects, database handles and wx references MUST NOT
//! cross this boundary.

use serde::{Deserialize, Serialize};

/// Command DTO — submitted via `execute()`.
///
/// Stage 0: minimal. Will be expanded with concrete commands in later stages.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandDto {
    pub command_type: String,
    pub params: serde_json::Value,
}

impl CommandDto {
    /// Create a new command with empty params.
    pub fn new(command_type: impl Into<String>) -> Self {
        Self {
            command_type: command_type.into(),
            params: serde_json::json!({}),
        }
    }
}

/// Query DTO — submitted via `query()`.
///
/// Stage 0: minimal.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryDto {
    pub query_type: String,
    pub params: serde_json::Value,
}

impl QueryDto {
    /// Create a new query with empty params.
    pub fn new(query_type: impl Into<String>) -> Self {
        Self {
            query_type: query_type.into(),
            params: serde_json::json!({}),
        }
    }
}
