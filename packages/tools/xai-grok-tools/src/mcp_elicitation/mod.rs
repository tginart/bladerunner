// Adapted from xai-org/grok-build 2bdd1d6 (Apache-2.0).
/*
Purpose: This module defines MCP input requests and form validation shared by clients.
Input: Wire requests, schemas, and user values.
Output: Typed requests and bounded, validated answers.
*/
mod schema;
mod types;
mod validate;

pub use schema::{
    ElicitFieldKind, ElicitFieldSpec, ElicitOption, ElicitTextFormat, MAX_ELICIT_DESC_CHARS,
    MAX_ELICIT_DRAFT_CHARS, MAX_ELICIT_ENUM_VALUE_CHARS, MAX_ELICIT_ENUM_VALUES, MAX_ELICIT_FIELDS,
    MAX_ELICIT_ID_CHARS, MAX_ELICIT_MESSAGE_CHARS, MAX_ELICIT_NAME_CHARS, MAX_ELICIT_SCHEMA_BYTES,
    MAX_ELICIT_TITLE_CHARS, MAX_ELICIT_URL_CHARS, chars_within, parse_form_schema, take_chars,
};
pub use types::{
    McpElicitCompletePayload, McpElicitExtRequest, McpElicitExtResponse, McpElicitMode,
    McpElicitModeFields,
};
pub use validate::{ElicitFieldValue, FormValidationError, validate_field, validate_form};
