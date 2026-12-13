use std::cmp::Ordering;

use serde::Deserialize;
use vela_domain::updater::{
    apply_github_mirror_prefix, validate_cdn_feed_url, validate_mirror_prefix,
    validate_mirror_request_url, validate_raw_feed_url, validate_redirect_url,
    validate_release_url,
};
use vela_domain::{PairingPayload, ReleaseUrlKind, SemVer, is_newer_release, sanitize_filename};

#[derive(Debug, Deserialize)]
struct GoldenDomainSuite {
    schema_version: String,
    semver_parse: Vec<SemVerParseCase>,
    semver_compare: Vec<SemVerCompareCase>,
    release_urls: Vec<ReleaseUrlCase>,
    cdn_feed_urls: Vec<UrlBoolCase>,
    raw_feed_urls: Vec<UrlBoolCase>,
    mirror_prefixes: Vec<MirrorPrefixCase>,
    apply_mirror_prefix: Vec<ApplyMirrorCase>,
    mirror_request_urls: Vec<MirrorRequestCase>,
    filename_sanitization: Vec<FilenameCase>,
    pairing_payloads: Vec<PairingCase>,
}

#[derive(Debug, Deserialize)]
struct SemVerParseCase {
    input: String,
    valid: bool,
    #[serde(default)]
    canonical: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SemVerCompareCase {
    current: String,
    #[serde(default)]
    current_build: Option<u64>,
    candidate: String,
    #[serde(default)]
    candidate_build: Option<u64>,
    expected_cmp: String,
    expected_newer: bool,
}

#[derive(Debug, Deserialize)]
struct ReleaseUrlCase {
    kind: String,
    url: String,
    valid: bool,
}

#[derive(Debug, Deserialize)]
struct UrlBoolCase {
    url: String,
    valid: bool,
}

#[derive(Debug, Deserialize)]
struct MirrorPrefixCase {
    input: String,
    valid: bool,
    #[serde(default)]
    normalized: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ApplyMirrorCase {
    mirror_prefix: String,
    target_url: String,
    valid: bool,
    #[serde(default)]
    expected: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MirrorRequestCase {
    url: String,
    mirror_host: String,
    allow_raw_feed: bool,
    valid: bool,
}

#[derive(Debug, Deserialize)]
struct FilenameCase {
    input: String,
    expected: String,
    #[serde(default)]
    max_utf8_bytes: Option<usize>,
    #[serde(default)]
    expected_suffix: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PairingCase {
    name: String,
    json: String,
    valid: bool,
    #[serde(default)]
    expected_host: Option<String>,
    #[serde(default)]
    expected_port: Option<u16>,
    #[serde(default)]
    expected_fp: Option<String>,
    #[serde(default)]
    expected_os: Option<String>,
    #[serde(default)]
    expected_ips: Option<Vec<String>>,
    #[serde(default)]
    expected_p2p: Option<String>,
    #[serde(default)]
    expected_pairing_token: Option<String>,
}

#[test]
fn golden_domain_vectors_match_canonical_rules() {
    let raw = include_str!("golden_domain_vectors.json");
    let suite: GoldenDomainSuite =
        serde_json::from_str(raw).expect("golden_domain_vectors.json must parse");
    assert_eq!(suite.schema_version, "0.6.0");

    // 1. SemVer 2.0 parsing
    assert!(!suite.semver_parse.is_empty());
    for case in &suite.semver_parse {
        let res = SemVer::parse(&case.input);
        assert_eq!(
            res.is_ok(),
            case.valid,
            "SemVer::parse({:?}) expected valid={}, got {:?}",
            case.input,
            case.valid,
            res
        );
        if let (Ok(parsed), Some(expected)) = (res, &case.canonical) {
            assert_eq!(
                parsed.to_string(),
                *expected,
                "SemVer canonical display mismatch for {:?}",
                case.input
            );
        }
    }

    // 2. SemVer 2.0 comparison + build tie-break
    assert!(!suite.semver_compare.is_empty());
    for case in &suite.semver_compare {
        let cur = SemVer::parse(&case.current).expect("valid current semver");
        let cand = SemVer::parse(&case.candidate).expect("valid candidate semver");
        let expected_ord = match case.expected_cmp.as_str() {
            "less" => Ordering::Less,
            "equal" => Ordering::Equal,
            "greater" => Ordering::Greater,
            other => panic!("unknown expected_cmp: {other}"),
        };
        assert_eq!(
            cand.cmp(&cur),
            expected_ord,
            "SemVer compare mismatch: candidate={:?} vs current={:?}",
            case.candidate,
            case.current
        );
        assert_eq!(
            is_newer_release(
                &case.current,
                case.current_build,
                &case.candidate,
                case.candidate_build
            )
            .expect("is_newer_release"),
            case.expected_newer,
            "is_newer_release mismatch for ({:?}, {:?}) -> ({:?}, {:?})",
            case.current,
            case.current_build,
            case.candidate,
            case.candidate_build
        );
    }

    // 3. Release API & Download URL pinning (plus redirect parity)
    assert!(!suite.release_urls.is_empty());
    for case in &suite.release_urls {
        let kind = match case.kind.as_str() {
            "api" => ReleaseUrlKind::Api,
            "download" => ReleaseUrlKind::Download,
            other => panic!("unknown release_url kind: {other}"),
        };
        assert_eq!(
            validate_release_url(&case.url, kind).is_ok(),
            case.valid,
            "validate_release_url({:?}, {:?}) expected valid={}",
            case.url,
            kind,
            case.valid
        );
        assert_eq!(
            validate_redirect_url(&case.url, kind).is_ok(),
            case.valid,
            "validate_redirect_url({:?}, {:?}) expected valid={}",
            case.url,
            kind,
            case.valid
        );
    }

    // 4. jsDelivr CDN feed URL pinning
    assert!(!suite.cdn_feed_urls.is_empty());
    for case in &suite.cdn_feed_urls {
        assert_eq!(
            validate_cdn_feed_url(&case.url).is_ok(),
            case.valid,
            "validate_cdn_feed_url({:?}) expected valid={}",
            case.url,
            case.valid
        );
    }

    // 5. GitHub raw update-feed URL pinning
    assert!(!suite.raw_feed_urls.is_empty());
    for case in &suite.raw_feed_urls {
        assert_eq!(
            validate_raw_feed_url(&case.url).is_ok(),
            case.valid,
            "validate_raw_feed_url({:?}) expected valid={}",
            case.url,
            case.valid
        );
    }

    // 6. Mirror prefix validation & normalization
    assert!(!suite.mirror_prefixes.is_empty());
    for case in &suite.mirror_prefixes {
        let res = validate_mirror_prefix(&case.input);
        assert_eq!(
            res.is_ok(),
            case.valid,
            "validate_mirror_prefix({:?}) expected valid={}, got {:?}",
            case.input,
            case.valid,
            res
        );
        if let (Ok(norm), Some(expected)) = (res, &case.normalized) {
            assert_eq!(
                norm, *expected,
                "validate_mirror_prefix normalization mismatch for {:?}",
                case.input
            );
        }
    }

    // 7. Mirror prefix application (official releases + raw update-feed)
    assert!(!suite.apply_mirror_prefix.is_empty());
    for case in &suite.apply_mirror_prefix {
        let res = apply_github_mirror_prefix(&case.mirror_prefix, &case.target_url);
        assert_eq!(
            res.is_ok(),
            case.valid,
            "apply_github_mirror_prefix({:?}, {:?}) expected valid={}, got {:?}",
            case.mirror_prefix,
            case.target_url,
            case.valid,
            res
        );
        if let (Ok(rewritten), Some(expected)) = (res, &case.expected) {
            assert_eq!(rewritten, *expected);
        }
    }

    // 8. Mirror request / redirect hop validation
    assert!(!suite.mirror_request_urls.is_empty());
    for case in &suite.mirror_request_urls {
        assert_eq!(
            validate_mirror_request_url(&case.url, &case.mirror_host, case.allow_raw_feed).is_ok(),
            case.valid,
            "validate_mirror_request_url({:?}, {:?}, {}) expected valid={}",
            case.url,
            case.mirror_host,
            case.allow_raw_feed,
            case.valid
        );
    }

    // 9. Cross-platform filename sanitization
    assert!(!suite.filename_sanitization.is_empty());
    for case in &suite.filename_sanitization {
        let actual = sanitize_filename(&case.input);
        assert_eq!(
            actual, case.expected,
            "sanitize_filename({:?}) mismatch",
            case.input
        );
        if let Some(max_bytes) = case.max_utf8_bytes {
            assert!(
                actual.len() <= max_bytes,
                "sanitize_filename({:?}) exceeded {max_bytes} UTF-8 bytes: {}",
                case.input,
                actual.len()
            );
        }
        if let Some(ref suffix) = case.expected_suffix {
            assert!(
                actual.ends_with(suffix),
                "sanitize_filename({:?}) lost expected suffix {suffix:?}: {actual:?}",
                case.input
            );
        }
    }

    // 10. PairingPayload parsing & validation
    assert!(!suite.pairing_payloads.is_empty());
    for case in &suite.pairing_payloads {
        let res = PairingPayload::from_json(&case.json);
        assert_eq!(
            res.is_ok(),
            case.valid,
            "PairingPayload case '{}' expected valid={}, got {:?}",
            case.name,
            case.valid,
            res
        );
        if let Ok(parsed) = res {
            if let Some(ref host) = case.expected_host {
                assert_eq!(parsed.host, *host, "case '{}' host", case.name);
            }
            if let Some(port) = case.expected_port {
                assert_eq!(parsed.port, port, "case '{}' port", case.name);
            }
            if let Some(ref fp) = case.expected_fp {
                assert_eq!(parsed.fp, *fp, "case '{}' fp", case.name);
            }
            if let Some(ref os) = case.expected_os {
                assert_eq!(
                    parsed.os.as_deref(),
                    Some(os.as_str()),
                    "case '{}' os",
                    case.name
                );
            }
            if let Some(ref ips) = case.expected_ips {
                assert_eq!(parsed.ips, *ips, "case '{}' ips", case.name);
            }
            if let Some(ref p2p) = case.expected_p2p {
                assert_eq!(
                    parsed.p2p.as_deref(),
                    Some(p2p.as_str()),
                    "case '{}' p2p",
                    case.name
                );
            }
            if let Some(ref tok) = case.expected_pairing_token {
                assert_eq!(
                    parsed.pairing_token.as_deref(),
                    Some(tok.as_str()),
                    "case '{}' pairing_token",
                    case.name
                );
            }
            // Canonical JSON re-serialization roundtrip must succeed and preserve equality
            let roundtrip_json = parsed.to_json().expect("validated PairingPayload to_json");
            let reparsed = PairingPayload::from_json(&roundtrip_json).expect("roundtrip parse");
            assert_eq!(reparsed, parsed, "case '{}' roundtrip mismatch", case.name);
        }
    }
}
