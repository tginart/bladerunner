//! Purpose: Preserve command enforcement for workspace sessions without a manual confirmation transport.
//! Input: The host-registered workspace and its current resolved deny policy.
//! Output: A kernel policy snapshot. Extra grants and network access require a supported owner transport.

use super::permission::{
    SandboxPermissionDecision, SandboxPermissionPrompter, SandboxPermissionRequest,
};
use async_trait::async_trait;
use std::path::PathBuf;

pub(crate) struct WorkspaceSandboxPermissions(pub(crate) PathBuf);

#[async_trait]
impl SandboxPermissionPrompter for WorkspaceSandboxPermissions {
    async fn filesystem_permissions(
        &self,
    ) -> Result<Option<crate::permission::types::PermissionConfig>, String> {
        Ok(
            crate::permission::resolution::resolve_permission_config_with_fallback(&self.0, true)
                .await,
        )
    }
    async fn request(&self, _: SandboxPermissionRequest) -> SandboxPermissionDecision {
        SandboxPermissionDecision::Reject
    }
}
