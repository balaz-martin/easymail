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

/// Parameters for enqueuing an outgoing message in the outbox (§7.1, §7.2).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnqueueOutboxParams {
    pub account_id: String,
    pub sender: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    pub body: String,
    pub in_reply_to: Option<String>,
    pub references: Option<String>,
    pub attachments: Option<Vec<crate::outbox::DraftAttachment>>,
    pub send_delay_seconds: Option<u32>,
    pub draft_id: Option<String>,
}

/// Parameters for saving or autosaving a draft (§12).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveDraftParams {
    pub draft_id: Option<String>,
    pub account_id: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    pub body: String,
    pub attachments: Vec<crate::outbox::DraftAttachment>,
    pub in_reply_to: Option<String>,
    pub references: Option<String>,
}

/// Parameters for preparing a reply or forward draft (§12, §14).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrepareReplyParams {
    pub account_id: String,
    pub my_address: Option<String>,
    pub original_sender: String,
    pub original_to: Option<Vec<String>>,
    pub original_cc: Option<Vec<String>>,
    pub original_subject: String,
    pub original_date: String,
    pub original_body: String,
    pub original_message_id: Option<String>,
    pub original_references: Option<String>,
    pub is_reply_all: bool,
}

/// Parameters for saving attachment to disk safely (§9.4).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveAttachmentParams {
    pub target_directory: String,
    pub filename: String,
    pub data_base64: String,
}
