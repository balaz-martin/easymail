//! Data transfer objects for the FFI boundary.
//!
//! These are the only types that cross the PyO3 boundary.
//! Internal Rust objects, database handles and wx references MUST NOT
//! cross this boundary.

use serde::{Deserialize, Serialize};

/// Command DTO — submitted via `execute()`.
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

    /// Create a command with given JSON params.
    pub fn with_params(command_type: impl Into<String>, params: serde_json::Value) -> Self {
        Self {
            command_type: command_type.into(),
            params,
        }
    }
}

/// Query DTO — submitted via `query()`.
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

    /// Create a query with given JSON params.
    pub fn with_params(query_type: impl Into<String>, params: serde_json::Value) -> Self {
        Self {
            query_type: query_type.into(),
            params,
        }
    }
}

/// Parameters for on-demand message body fetch (§6.1 step 5).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchBodyParams {
    pub message_id: String,
    pub account_id: String,
    pub uid: u32,
    pub folder: String,
}

/// Parameters for updating message flags (§4.1, §6.2).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateFlagsParams {
    pub message_id: String,
    pub is_read: bool,
}
