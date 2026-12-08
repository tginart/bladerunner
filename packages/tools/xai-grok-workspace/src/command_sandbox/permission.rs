//! Purpose: Define the owner-mediated sandbox permission contract.
//! Input: A runtime-authenticated command identity and its bounded violation.
//! Output: An explicit decision. No answer permits no access.

use async_trait::async_trait;
use xai_grok_sandbox::command::CallId;
use xai_grok_sandbox::command::grants::{Expiry, GrantScope};
use xai_grok_sandbox::command::violation::Violation;

/// Purpose: Carry a sandbox request to the command's actual owner.
/// Input: The runtime's bound identity, command, and policy-derived violation.
/// Output: The request for the existing permission and hook pipeline.
#[derive(Clone, Debug)]
pub struct SandboxPermissionRequest {
    pub call_id: CallId,
    pub owner_session_id: String,
    pub command: String,
    pub violation: Violation,
}

/// A deny-only check before a proxy request can use even a remembered sandbox grant.
#[derive(Clone, Debug)]
pub struct SandboxNetworkPreflight {
    pub call_id: CallId,
    pub owner_session_id: String,
    pub origin: xai_grok_sandbox::WebsiteOrigin,
}

/// Only the policy-derived proposed subject can be granted. An allow cannot alter the floor.
#[derive(Clone, Debug)]
pub enum SandboxPermissionDecision {
    Reject,
    Allow { scope: GrantScope, expires: Expiry },
    AlwaysReject { scope: GrantScope },
}

/// Purpose: Ask through the existing permission manager, its hooks, and its owner transport.
/// Input: A request with the exact owner and a runtime-derived proposal.
/// Output: A decision. Cancellation, absent transport, timeout, or hook deny must reject.
#[async_trait]
pub trait SandboxPermissionPrompter: Send + Sync {
    /// Snapshot actual manager rules, including CLI and inherited rules, before a new kernel policy.
    async fn filesystem_permissions(
        &self,
    ) -> Result<Option<crate::permission::types::PermissionConfig>, String> {
        Err("filesystem permission policy is unavailable".into())
    }

    /// Existing managed and remembered domain denies apply before any sandbox grant.
    async fn permits_network(&self, _request: SandboxNetworkPreflight) -> bool {
        false
    }

    async fn request(&self, request: SandboxPermissionRequest) -> SandboxPermissionDecision;
}
