// Adapted from xai-org/grok-build 2bdd1d6 (Apache-2.0).
/*
Purpose: This module provides the interactive MCP form and URL card.
Input: Validated requests, UI input, and available screen dimensions.
Output: A rendered card and an explicit user answer.
*/

mod render;
mod state;
#[cfg(test)]
mod tests;

pub use render::{ElicitHit, elicitation_view_height, render_elicitation_view};
pub use state::{
    ElicitResponseTx, ElicitationActionFocus, ElicitationFocus, ElicitationStage,
    ElicitationViewState, FieldValueUi, FormFieldUi, FormStage, UrlConsentStage, UrlDisplay,
    UrlWaitingStage,
};
