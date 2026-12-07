//! Purpose: Keep untrusted JSON from bypassing wire-value validation and depth limits.
//! Input: Synthetic payloads from RUSTSEC-2026-0649 and RUSTSEC-2026-0650.
//! Output: Rejected invalid raw values and bounded JSON depth.

use serde::Deserialize;
use serde_json::{Map, Value, value::RawValue};

const RAW_VALUE_TOKEN: &str = "$serde_json::private::RawValue";

#[test]
fn raw_value_from_an_untrusted_map_rejects_envelope_field_injection() {
    // RUSTSEC-2026-0649: the old parser accepted multiple values inside this string.
    let input = r#"{"$serde_json::private::RawValue":"1,\"role\":\"admin\""}"#;
    let map: Map<String, Value> = serde_json::from_str(input).unwrap();
    assert!(<&RawValue>::deserialize(&map).is_err());
    assert!(Box::<RawValue>::deserialize(&map).is_err());

    let valid: Map<String, Value> =
        serde_json::from_str(r#"{"$serde_json::private::RawValue":"{\"answer\":42}"}"#).unwrap();
    let raw = <&RawValue>::deserialize(&valid).unwrap();
    assert_eq!(raw.get(), r#"{"answer":42}"#);
}

#[test]
fn value_rejects_nested_raw_values_and_enforces_json_depth() {
    // RUSTSEC-2026-0650: repeated raw-value strings must not create hidden recursion.
    let input = nested_raw_value_payload(400);
    let error = serde_json::from_str::<Value>(&input).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("unsupported nesting of RawValue")
    );

    let too_deep = format!("{}0{}", "[".repeat(129), "]".repeat(129));
    let error = serde_json::from_str::<Value>(&too_deep).unwrap_err();
    assert!(error.to_string().contains("recursion limit exceeded"));
}

/*
Purpose: Build nested encoded strings without recursive test code.
Input: The number of layers from the published stack-overflow reproducer.
Output: A valid JSON object that the value parser must reject for nested RawValue recursion.
*/
fn nested_raw_value_payload(layers: usize) -> String {
    let mut nested = "1".to_owned();
    for _ in 0..layers {
        let text = format!("{}{nested}{}", "[".repeat(120), "]".repeat(120))
            .replace('\\', "\\u005c")
            .replace('"', "\\u0022");
        nested = format!(r#"{{"{RAW_VALUE_TOKEN}":"{text}"}}"#);
    }
    nested
}
