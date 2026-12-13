//! Purpose: Define the exact sandbox permission card and withdrawal contract.
//! Input: Runtime-bound access, owner identity, and a unique request identity.
//! Output: Pure wire data for a permission client. This module grants no access.

use serde::{Deserialize, Serialize};

pub const SANDBOX_PERMISSION_META_KEY: &str = "sandboxPermission";
pub const SANDBOX_PERMISSION_WITHDRAW_METHOD: &str = "x.ai/sandbox/permission_withdrawn";

/// The paths and host patterns in this value are the exact proposed grant resources.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum SandboxPermissionResource {
    Read { root: String },
    Write { root: String },
    Network { host: String, port: Option<u16> },
    BuildCaches,
}

/// This value names the operation that the sandbox actually blocked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum SandboxPermissionBlocked {
    Read {
        path: String,
    },
    Write {
        path: String,
    },
    Network {
        host: Option<String>,
        port: Option<u16>,
    },
    Other {
        description: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxPermissionReplay {
    Rerun,
    ResumeConnection,
}

/*
Purpose: This value gives a permission card its exact resource and owner context.
Input: The authenticated runtime proposal and actual owner workspace.
Output: Metadata that a client can display without inference from a command string.
*/
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxPermissionPrompt {
    pub request_id: String,
    pub call_id: String,
    pub owner_session_id: String,
    pub workspace: String,
    pub command: String,
    pub proposed: SandboxPermissionResource,
    pub blocked: SandboxPermissionBlocked,
    pub replay: SandboxPermissionReplay,
    pub partial_output: Option<bool>,
}

/*
Purpose: This value retracts exactly one sandbox permission card.
Input: The routing session, actual owner, tool-call identity, and unique request identity.
Output: A withdrawal that cannot dismiss a successor or another owner's card.
*/
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxPermissionWithdrawn {
    pub session_id: String,
    pub owner_session_id: String,
    pub tool_call_id: String,
    pub request_id: String,
}
