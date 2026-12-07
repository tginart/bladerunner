//! Purpose: Reject a serialized request that exceeds the effective model byte cap.
//! Input: The wire-body size and the positive model byte cap.
//! Output: Success or an HTTP 413 error that permits one image-strip recovery.

use std::num::NonZeroU64;
use xai_grok_sampling_types::{ApiErrorCode, Result, SamplingError};

pub(crate) fn enforce_request_byte_budget(size_bytes: usize, cap: NonZeroU64) -> Result<()> {
    if size_bytes as u64 <= cap.get() {
        return Ok(());
    }
    Err(SamplingError::Api {
        status: reqwest::StatusCode::PAYLOAD_TOO_LARGE,
        message: format!(
            "Request body is {size_bytes} bytes; the model limit is {} bytes. Use /compact or reduce attachments.",
            cap.get()
        ),
        model_metadata: None,
        retry_after_secs: None,
        should_retry: Some(false),
        error_code: Some(ApiErrorCode::Other("request_body_too_large".to_string())),
    })
}
