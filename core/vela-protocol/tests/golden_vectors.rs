use std::collections::{BTreeSet, HashSet};

use serde::Deserialize;
use vela_protocol::{ControlMessage, InputEvent, decode_control, encode_control};

#[derive(Debug, Deserialize)]
struct GoldenVectorFile {
    schema_version: String,
    vectors: Vec<GoldenVector>,
}

#[derive(Debug, Deserialize)]
struct GoldenVector {
    name: String,
    #[serde(default)]
    legacy_json: Option<String>,
    #[serde(default)]
    legacy_postcard_hex: Option<String>,
    canonical_json: String,
    expected_discriminant: u8,
}

fn decode_hex(hex: &str) -> Vec<u8> {
    assert_eq!(hex.len() % 2, 0, "hex string must have even length: {hex}");
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("valid hex byte"))
        .collect()
}

fn input_event_variant_name(ev: &InputEvent) -> &'static str {
    match ev {
        InputEvent::PointerMove { .. } => "PointerMove",
        InputEvent::PointerDelta { .. } => "PointerDelta",
        InputEvent::PointerButton { .. } => "PointerButton",
        InputEvent::Scroll { .. } => "Scroll",
        InputEvent::Key { .. } => "Key",
        InputEvent::TextCommit { .. } => "TextCommit",
        InputEvent::SemanticTap { .. } => "SemanticTap",
        InputEvent::ConfirmFocusBorrow { .. } => "ConfirmFocusBorrow",
    }
}

#[test]
fn golden_control_vectors_roundtrip_json_and_postcard_fidelity() {
    let raw = include_str!("golden_control_vectors.json");
    let suite: GoldenVectorFile =
        serde_json::from_str(raw).expect("golden_control_vectors.json must parse");
    assert_eq!(suite.schema_version, "0.8.0");
    assert!(
        suite.vectors.len() >= 76,
        "expected comprehensive coverage across all 60 ControlMessage discriminants & 8 InputEvent variants, got {}",
        suite.vectors.len()
    );

    let mut seen_names = HashSet::new();
    let mut seen_discriminants = BTreeSet::new();
    let mut seen_input_variants = BTreeSet::new();
    let mut seen_legacy_postcard_discriminants = BTreeSet::new();

    for vec in &suite.vectors {
        assert!(
            seen_names.insert(vec.name.as_str()),
            "duplicate golden vector name: '{}'",
            vec.name
        );

        let parsed: ControlMessage =
            serde_json::from_str(&vec.canonical_json).unwrap_or_else(|e| {
                panic!("vector '{}' canonical_json failed to parse: {e}", vec.name)
            });

        // Canonical JSON roundtrip must be exact
        let reserialized = serde_json::to_string(&parsed)
            .unwrap_or_else(|e| panic!("vector '{}' failed to reserialize: {e}", vec.name));
        assert_eq!(
            reserialized, vec.canonical_json,
            "vector '{}' canonical JSON drifted",
            vec.name
        );

        // If a legacy JSON (omitting additive #[serde(default)] fields) is provided,
        // it must deserialize to the exact same ControlMessage value.
        if let Some(ref legacy) = vec.legacy_json {
            let from_legacy: ControlMessage = serde_json::from_str(legacy).unwrap_or_else(|e| {
                panic!("vector '{}' legacy_json failed to parse: {e}", vec.name)
            });
            assert_eq!(
                from_legacy, parsed,
                "vector '{}' legacy JSON did not match canonical defaults",
                vec.name
            );
        }

        // Postcard framed wire roundtrip + exact discriminant verification
        let wire = encode_control(&parsed)
            .unwrap_or_else(|e| panic!("vector '{}' postcard encode failed: {e}", vec.name));
        assert!(
            wire.len() >= 5,
            "vector '{}' wire frame too short",
            vec.name
        );
        let declared_len = u32::from_be_bytes(wire[0..4].try_into().unwrap()) as usize;
        assert_eq!(
            declared_len,
            wire.len() - 4,
            "vector '{}' length prefix mismatch",
            vec.name
        );
        assert_eq!(
            wire[4], vec.expected_discriminant,
            "vector '{}' postcard enum discriminant changed! (wire compatibility break)",
            vec.name
        );
        let decoded = decode_control(&wire[4..])
            .unwrap_or_else(|e| panic!("vector '{}' postcard decode failed: {e}", vec.name));
        assert_eq!(
            decoded, parsed,
            "vector '{}' postcard decode roundtrip mismatch",
            vec.name
        );

        // Frozen legacy postcard wire bytes (v0.1 Hello/DisplayChanged, v0.3 ClientCapabilities)
        // must decode cleanly into the exact canonical defaults, and trailing garbage MUST fail closed.
        if let Some(ref legacy_hex) = vec.legacy_postcard_hex {
            let legacy_bytes = decode_hex(legacy_hex);
            assert_eq!(
                legacy_bytes.first().copied(),
                Some(vec.expected_discriminant),
                "vector '{}' legacy_postcard_hex discriminant mismatch",
                vec.name
            );
            assert!(
                wire[4..].starts_with(&legacy_bytes),
                "vector '{}' legacy_postcard_hex must be an exact wire prefix of canonical v0.6 postcard bytes",
                vec.name
            );
            let decoded_legacy = decode_control(&legacy_bytes).unwrap_or_else(|e| {
                panic!(
                    "vector '{}' legacy_postcard_hex failed to decode: {e}",
                    vec.name
                )
            });
            assert_eq!(
                decoded_legacy, parsed,
                "vector '{}' legacy_postcard_hex decoded value mismatch",
                vec.name
            );
            seen_legacy_postcard_discriminants.insert(vec.expected_discriminant);

            // Trailing garbage and partial frames MUST fail closed.
            for trailing in [
                &[0x00u8][..],
                &[0x01][..],
                &[0xFF][..],
                &[0xDE, 0xAD][..],
                &[0x00, 0x00, 0x00, 0xFF][..],
            ] {
                let mut corrupted = legacy_bytes.clone();
                corrupted.extend_from_slice(trailing);
                assert!(
                    decode_control(&corrupted).is_err(),
                    "vector '{}' legacy_postcard_hex + trailing {trailing:02x?} MUST fail closed",
                    vec.name
                );
            }
            assert!(
                decode_control(&legacy_bytes[..legacy_bytes.len() - 1]).is_err(),
                "vector '{}' truncated legacy_postcard_hex MUST fail closed",
                vec.name
            );
        }

        seen_discriminants.insert(vec.expected_discriminant);
        if let ControlMessage::Input(ref ev) = parsed {
            seen_input_variants.insert(input_event_variant_name(ev));
        }
    }

    // Enforce 60/60 ControlMessage discriminant coverage (0..=59)
    let expected_discriminants: BTreeSet<u8> = (0u8..=59u8).collect();
    assert_eq!(
        seen_discriminants, expected_discriminants,
        "golden_control_vectors.json must cover ALL 60 ControlMessage discriminants (0..=59)"
    );

    // Enforce 8/8 InputEvent variant coverage
    let expected_inputs: BTreeSet<&'static str> = [
        "PointerMove",
        "PointerDelta",
        "PointerButton",
        "Scroll",
        "Key",
        "TextCommit",
        "SemanticTap",
        "ConfirmFocusBorrow",
    ]
    .into_iter()
    .collect();
    assert_eq!(
        seen_input_variants, expected_inputs,
        "golden_control_vectors.json must cover ALL 8 InputEvent variants"
    );

    // Enforce all 3 historically mutated variants carry frozen legacy_postcard_hex vectors
    let expected_legacy: BTreeSet<u8> = [0u8, 3u8, 33u8].into_iter().collect();
    assert_eq!(
        seen_legacy_postcard_discriminants, expected_legacy,
        "golden_control_vectors.json must freeze legacy_postcard_hex for Hello(0), DisplayChanged(3), and ClientCapabilities(33)"
    );
}
