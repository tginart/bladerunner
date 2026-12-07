//! Purpose: Bind scoped sandbox approvals to the command's actual session.
//! Input: An existing permission manager and an immutable owner identity and workspace.
//! Output: Owner-mediated decisions. Missing, cancelled, or unsupported answers refuse access.

use super::permission::{
    SandboxNetworkPreflight, SandboxPermissionDecision, SandboxPermissionPrompter,
    SandboxPermissionRequest,
};
use crate::permission::PermissionHandle;
use async_trait::async_trait;
use std::time::Duration;
use xai_grok_paths::AbsPathBuf;

const CONFIRMATION_TIMEOUT: Duration = Duration::from_secs(120);
const DENY_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// The owner identity comes from session creation and cannot change through model input.
pub struct AcpSandboxPermissionPrompter {
    permissions: PermissionHandle,
    owner_session_id: String,
    cwd: AbsPathBuf,
}

impl AcpSandboxPermissionPrompter {
    pub fn new(permissions: PermissionHandle, owner_session_id: String, cwd: AbsPathBuf) -> Self {
        Self {
            permissions,
            owner_session_id,
            cwd,
        }
    }
}

#[async_trait]
impl SandboxPermissionPrompter for AcpSandboxPermissionPrompter {
    async fn filesystem_permissions(
        &self,
    ) -> Result<Option<crate::permission::types::PermissionConfig>, String> {
        if self.owner_session_id.is_empty() {
            return Err("sandbox owner is unavailable".into());
        }
        self.permissions.sandbox_filesystem_permissions().await
    }

    async fn permits_network(&self, request: SandboxNetworkPreflight) -> bool {
        if self.owner_session_id.is_empty() || request.owner_session_id != self.owner_session_id {
            return false;
        }
        tokio::time::timeout(
            DENY_CHECK_TIMEOUT,
            self.permissions
                .sandbox_permits_network(&request.origin, &self.cwd),
        )
        .await
        .unwrap_or(false)
    }

    async fn request(&self, request: SandboxPermissionRequest) -> SandboxPermissionDecision {
        if self.owner_session_id.is_empty()
            || request.owner_session_id != self.owner_session_id
            || !request.violation.is_grantable()
        {
            return SandboxPermissionDecision::Reject;
        }
        tokio::time::timeout(
            CONFIRMATION_TIMEOUT,
            self.permissions.request_sandbox(request, self.cwd.clone()),
        )
        .await
        .unwrap_or(SandboxPermissionDecision::Reject)
    }
}
