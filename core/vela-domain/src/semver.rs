//! Strict SemVer 2.0.0 parser and comparator (strips at most one leading `v`/`V`, rejects
//! missing patch `"0.3"` or leading zeros `"01.0.0"`, supports optional build-number tie-breaking).

use std::cmp::Ordering;
use std::fmt;

use crate::DomainError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreReleaseId {
    Numeric(u64),
    AlphaNumeric(String),
}

impl Ord for PreReleaseId {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Numeric(a), Self::Numeric(b)) => a.cmp(b),
            // SemVer 2.0 §11.4.3: numeric identifiers always have lower precedence than non-numeric.
            (Self::Numeric(_), Self::AlphaNumeric(_)) => Ordering::Less,
            (Self::AlphaNumeric(_), Self::Numeric(_)) => Ordering::Greater,
            (Self::AlphaNumeric(a), Self::AlphaNumeric(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreReleaseId {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre_release: Vec<PreReleaseId>,
    pub build_meta: Option<String>,
}

fn parse_strict_numeric(part: &str, raw: &str) -> Result<u64, DomainError> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return Err(DomainError::InvalidSemVer(raw.to_string()));
    }
    if part.len() > 1 && part.starts_with('0') {
        return Err(DomainError::InvalidSemVer(format!(
            "leading zero not allowed in SemVer 2.0: {raw}"
        )));
    }
    part.parse::<u64>()
        .map_err(|_| DomainError::InvalidSemVer(raw.to_string()))
}

fn is_valid_ident_chars(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

impl SemVer {
    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(DomainError::InvalidSemVer(raw.to_string()));
        }
        // Strip at most ONE leading `v` or `V` (reject `vv1.0.0`).
        let without_v = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);

        let (before_build, build_meta) = match without_v.split_once('+') {
            Some((left, build)) => {
                if build.is_empty() || !build.split('.').all(is_valid_ident_chars) {
                    return Err(DomainError::InvalidSemVer(raw.to_string()));
                }
                (left, Some(build.to_string()))
            }
            None => (without_v, None),
        };

        let (core_str, pre_str) = match before_build.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (before_build, None),
        };

        let mut core_parts = core_str.split('.');
        let major_s = core_parts
            .next()
            .ok_or_else(|| DomainError::InvalidSemVer(raw.to_string()))?;
        let minor_s = core_parts
            .next()
            .ok_or_else(|| DomainError::InvalidSemVer(raw.to_string()))?;
        let patch_s = core_parts
            .next()
            .ok_or_else(|| DomainError::InvalidSemVer(raw.to_string()))?;
        if core_parts.next().is_some() {
            return Err(DomainError::InvalidSemVer(raw.to_string()));
        }

        let major = parse_strict_numeric(major_s, raw)?;
        let minor = parse_strict_numeric(minor_s, raw)?;
        let patch = parse_strict_numeric(patch_s, raw)?;

        let mut pre_release = Vec::new();
        if let Some(pre) = pre_str {
            if pre.is_empty() {
                return Err(DomainError::InvalidSemVer(raw.to_string()));
            }
            for ident in pre.split('.') {
                if !is_valid_ident_chars(ident) {
                    return Err(DomainError::InvalidSemVer(raw.to_string()));
                }
                if ident.bytes().all(|b| b.is_ascii_digit()) {
                    pre_release.push(PreReleaseId::Numeric(parse_strict_numeric(ident, raw)?));
                } else {
                    pre_release.push(PreReleaseId::AlphaNumeric(ident.to_string()));
                }
            }
        }

        Ok(Self {
            major,
            minor,
            patch,
            pre_release,
            build_meta,
        })
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(
                || match (self.pre_release.is_empty(), other.pre_release.is_empty()) {
                    (true, true) => Ordering::Equal,
                    // SemVer 2.0 §11.3: a pre-release version has lower precedence than a normal version.
                    (true, false) => Ordering::Greater,
                    (false, true) => Ordering::Less,
                    (false, false) => self.pre_release.cmp(&other.pre_release),
                },
            )
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre_release.is_empty() {
            f.write_str("-")?;
            for (idx, id) in self.pre_release.iter().enumerate() {
                if idx > 0 {
                    f.write_str(".")?;
                }
                match id {
                    PreReleaseId::Numeric(n) => write!(f, "{n}")?,
                    PreReleaseId::AlphaNumeric(s) => f.write_str(s)?,
                }
            }
        }
        if let Some(meta) = &self.build_meta {
            write!(f, "+{meta}")?;
        }
        Ok(())
    }
}

/// Compares `(candidate_ver, candidate_build)` against `(current_ver, current_build)`.
/// Uses strict SemVer 2.0 precedence first, then build-number tie-breaking when SemVer is equal.
pub fn is_newer_release(
    current_ver: &str,
    current_build: Option<u64>,
    candidate_ver: &str,
    candidate_build: Option<u64>,
) -> Result<bool, DomainError> {
    let cur = SemVer::parse(current_ver)?;
    let cand = SemVer::parse(candidate_ver)?;
    match cand.cmp(&cur) {
        Ordering::Greater => Ok(true),
        Ordering::Less => Ok(false),
        Ordering::Equal => match (current_build, candidate_build) {
            (Some(c), Some(n)) => Ok(n > c),
            _ => Ok(false),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_strict_parsing_and_ordering() {
        assert_eq!(
            SemVer::parse("v0.5.0").unwrap(),
            SemVer::parse("0.5.0").unwrap()
        );
        assert!(SemVer::parse("0.5.0-rc.1").unwrap() < SemVer::parse("0.5.0").unwrap());
        assert!(
            SemVer::parse("0.5.0-alpha.1").unwrap() < SemVer::parse("0.5.0-alpha.beta").unwrap()
        );
        assert!(SemVer::parse("0.5.0-rc.2").unwrap() < SemVer::parse("0.5.0-rc.10").unwrap());
        assert_eq!(
            SemVer::parse("0.5.0+build.1")
                .unwrap()
                .cmp(&SemVer::parse("0.5.0+build.2").unwrap()),
            Ordering::Equal
        );

        // Reject malformed / non-strict SemVer strings
        for bad in [
            "",
            "0.3",
            "01.0.0",
            "0.01.0",
            "0.5.00",
            "vv0.5.0",
            "0.5.0.1",
            "0.5.0-",
            "0.5.0+",
            "0.5.0-01",
            "0.5.0-rc..1",
        ] {
            assert!(
                SemVer::parse(bad).is_err(),
                "must reject invalid SemVer '{bad}'"
            );
        }
    }

    #[test]
    fn release_comparison_supports_build_number_tiebreak() {
        assert!(is_newer_release("0.3.0", Some(30), "0.5.0", Some(50)).unwrap());
        assert!(is_newer_release("v0.5.0", Some(500), "0.5.0", Some(501)).unwrap());
        assert!(!is_newer_release("0.5.0", Some(501), "0.5.0", Some(501)).unwrap());
        assert!(!is_newer_release("0.5.0", Some(501), "0.5.0-rc.9", Some(999)).unwrap());
    }
}
