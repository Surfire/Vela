use serde::Deserialize;
use vela_protocol::{ControlMessage, decode_control, encode_control};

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
    canonical_json: String,
    expected_discriminant: u8,
}

#[test]
fn golden_control_vectors_roundtrip_json_and_postcard_fidelity() {
    let raw = include_str!("golden_control_vectors.json");
    let suite: GoldenVectorFile =
        serde_json::from_str(raw).expect("golden_control_vectors.json must parse");
    assert_eq!(suite.schema_version, "0.5.0");
    assert!(
        suite.vectors.len() >= 30,
        "expected comprehensive coverage across v0.1..v0.5 control variants"
    );

    for vec in &suite.vectors {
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
    }
}
