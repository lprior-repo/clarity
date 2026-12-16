//! §22A.3 deterministic secret redaction policy.
//!
//! Covers the nine mandated secret families and replaces each detected value with
//! a deterministic placeholder `[REDACTED_SECRET_<class>_HASH_<prefix8>]`, where
//! the prefix is the first 8 hex characters of `sha256(value)`. Repeated
//! occurrences of the same secret correlate through the shared hash without
//! leaking the value (§22A.3).
//!
//! §22A.2 uses [`scan`] to refuse provider requests carrying unredactable
//! secrets; §22A.3/§22A.4 use [`redact`] for sanitized exports and `bd` emission.

use regex::Regex;
use serde_json::{json, Value};
use sha2::Digest;
use std::sync::LazyLock;

/// Redaction policy version recorded on projection/bd events (§22A.2 item 6,
/// §22A.4 item 2, §17A schema).
pub const REDACTION_POLICY_VERSION: &str = "1.0.0";

/// The nine §22A.3 secret families, in spec order. The index is the stable
/// `<class>` token used in the deterministic placeholder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretClass {
  /// API keys and tokens with common prefixes (`sk-`, `rk-`, `xoxb-`, `AIza`, …).
  ApiKeyPrefixed,
  /// AWS access key IDs (`AKIA…`) and 40-char secret access keys.
  AwsKeyPair,
  /// GitHub tokens (`ghp_`, `gho_`, `github_pat_`, `ghs_`, `ghr_`, `ghu_`).
  GitHubToken,
  /// `Bearer <token>` authorization values.
  BearerToken,
  /// PEM private key blocks (`-----BEGIN … PRIVATE KEY-----`).
  PrivateKeyBlock,
  /// Connection strings with embedded `user:password@host` credentials.
  ConnectionStringCreds,
  /// Environment assignments whose name looks secret-like (`*_KEY=…`, `*_TOKEN=…`).
  EnvSecretAssignment,
  /// `OpenSSH` private key files.
  SshPrivateKey,
  /// npm / cargo / docker / cloud / database registry tokens.
  RegistryToken,
}

impl SecretClass {
  #[must_use]
  pub const fn index(self) -> u8 {
    match self {
      Self::ApiKeyPrefixed => 1,
      Self::AwsKeyPair => 2,
      Self::GitHubToken => 3,
      Self::BearerToken => 4,
      Self::PrivateKeyBlock => 5,
      Self::ConnectionStringCreds => 6,
      Self::EnvSecretAssignment => 7,
      Self::SshPrivateKey => 8,
      Self::RegistryToken => 9,
    }
  }
}

/// One detected secret and where it was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
  pub class: SecretClass,
  /// The raw secret value that produced the placeholder hash.
  pub value: String,
  /// Stable correlation token embedded in the placeholder.
  pub token: String,
}

/// Result of running the redaction policy over a text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redacted {
  pub text: String,
  pub findings: Vec<Finding>,
  /// Per-class counts, e.g. `{"3": 2}` meaning two GitHub tokens.
  pub by_class: std::collections::BTreeMap<u8, usize>,
}

impl Redacted {
  #[must_use]
  pub const fn total(&self) -> usize {
    self.findings.len()
  }

  /// §6A.3-compatible summary for export/bd events.
  #[must_use]
  pub fn summary(&self) -> Value {
    let by_class: serde_json::Map<String, Value> = self
      .by_class
      .iter()
      .map(|(k, v)| (k.to_string(), json!(v)))
      .collect();
    json!({
      "policy_version": REDACTION_POLICY_VERSION,
      "secrets_redacted": self.total(),
      "by_class": by_class,
    })
  }
}

struct Detector {
  class: SecretClass,
  regex: Regex,
  /// Capture group holding the secret value; `None` replaces the whole match.
  value_group: Option<u32>,
}

static DETECTORS: LazyLock<Vec<Detector>> = LazyLock::new(|| {
  let mut v: Vec<Detector> = Vec::new();
  let mut add = |class, pattern, group| {
    // Patterns are static literals covered by the unit tests; an invalid one is
    // dropped rather than panicking (unwrap/expect are denied workspace-wide).
    if let Ok(regex) = Regex::new(pattern) {
      v.push(Detector {
        class,
        regex,
        value_group: group,
      });
    }
  };
  // 1. Prefixed API keys/tokens.
  add(
    SecretClass::ApiKeyPrefixed,
    r"\b(?:sk|rk|pk|tk|xox[baprs]-|ya29\.|AIza)[A-Za-z0-9_\-]{16,}\b",
    None,
  );
  // 2. AWS access key ID + secret access key (contextual assignment).
  add(SecretClass::AwsKeyPair, r"\bAKIA[0-9A-Z]{16}\b", None);
  add(
    SecretClass::AwsKeyPair,
    r#"(?i)\baws[_\-]?secret[_\-]?access[_\-]?key\b\s*[:=]\s*['"]?([0-9a-zA-Z/+=]{40})['"]?"#,
    Some(1),
  );
  // 3. GitHub tokens.
  add(
    SecretClass::GitHubToken,
    r"\bgh[pousr]_[A-Za-z0-9]{36,}\b",
    None,
  );
  add(
    SecretClass::GitHubToken,
    r"\bgithub_pat_[A-Za-z0-9_]{22,}\b",
    None,
  );
  // 4. Bearer tokens.
  add(
    SecretClass::BearerToken,
    r"(?i)\bbearer\s+([A-Za-z0-9\-._~+/]{16,}=*)",
    Some(1),
  );
  // 8. OpenSSH private key (checked before the generic PEM block so SSH keys
  // classify under their own spec family).
  add(
    SecretClass::SshPrivateKey,
    r"(?s)-----BEGIN OPENSSH PRIVATE KEY-----.*?-----END OPENSSH PRIVATE KEY-----",
    None,
  );
  // 5. PEM private key blocks.
  add(
    SecretClass::PrivateKeyBlock,
    r"(?s)-----BEGIN(?:\s+[A-Z0-9 ]+)?\s*PRIVATE KEY(?:\s+BLOCK)?-----.*?-----END(?:\s+[A-Z0-9 ]+)?\s*PRIVATE KEY(?:\s+BLOCK)?-----",
    None,
  );
  // 6. Connection strings with embedded credentials.
  add(
    SecretClass::ConnectionStringCreds,
    r"\b[a-z][a-z0-9+.\-]*://[^/\s:@]+:([^/\s:@]+)@[^\s/]+",
    Some(1),
  );
  // 7. Secret-like environment assignments.
  add(
    SecretClass::EnvSecretAssignment,
    r#"(?i)\b[A-Za-z0-9_]*(?:SECRET|TOKEN|PASSWD|PASSWORD|CREDENTIAL|APIKEY|API_KEY|ACCESS_KEY)[A-Za-z0-9_]*\s*[:=]\s*['"]?([A-Za-z0-9_\-./+=]{12,})['"]?"#,
    Some(1),
  );
  // 9. Registry tokens (npm/cargo/docker/cloud/db).
  add(
    SecretClass::RegistryToken,
    r"\b(?:npm|dckr_pat|cargo|gcp|db|redis|postgres|mysql)_[A-Za-z0-9_\-]{20,}\b",
    None,
  );
  add(
    SecretClass::RegistryToken,
    r#"(?i)\b(?:docker|database|connection)[_-]?(?:password|passwd|secret)\b\s*[:=]\s*['"]?([^\s'"]{8,})['"]?"#,
    Some(1),
  );
  v
});

fn detectors() -> &'static [Detector] {
  &DETECTORS
}

fn placeholder(class: SecretClass, value: &str) -> String {
  let hash = format!("{:x}", sha2::Sha256::digest(value.as_bytes()));
  format!("[REDACTED_SECRET_{}_HASH_{}]", class.index(), &hash[..8])
}

/// Run the full §22A.3 policy over `text`, replacing every detected secret with
/// its deterministic placeholder.
#[must_use]
pub fn redact(text: &str) -> Redacted {
  let mut out = text.to_string();
  let mut findings = Vec::new();
  let mut by_class = std::collections::BTreeMap::default();
  for det in detectors() {
    let mut replacement: Vec<(usize, usize, String)> = Vec::new();
    for cap in det.regex.captures_iter(out.as_str()) {
      let Some(full) = cap.get(0) else { continue };
      // Prefer the capture group holding the secret value; fall back to the whole match.
      let chosen = det
        .value_group
        .and_then(|g| cap.get(g as usize))
        .unwrap_or(full);
      let value = chosen.as_str().to_string();
      if value.trim().is_empty() {
        continue;
      }
      let span = (chosen.start(), chosen.end());
      let token = placeholder(det.class, &value);
      replacement.push((span.0, span.1, token.clone()));
      findings.push(Finding {
        class: det.class,
        value,
        token,
      });
      *by_class.entry(det.class.index()).or_default() += 1;
    }
    // Apply replacements right-to-left so earlier spans stay valid.
    replacement.sort_by_key(|(s, _, _)| *s);
    for (start, end, token) in replacement.into_iter().rev() {
      out.replace_range(start..end, &token);
    }
  }
  Redacted {
    text: out,
    findings,
    by_class,
  }
}

/// §22A.2 provider pre-request secret scan. Returns the detected findings; the
/// caller redacts non-essential fields and refuses when an essential field still
/// carries an unredactable secret.
#[must_use]
pub fn scan(text: &str) -> Vec<Finding> {
  redact(text).findings
}

/// §22A.2 item 5: an essential field that still contains a secret after redaction
/// must fail the provider request with `SecretDetectedInProviderRequest`.
#[must_use]
pub fn contains_unredactable(text: &str) -> bool {
  scan(text).iter().any(|f| !f.value.trim().is_empty())
}

/// §22A.2 item 5: an essential provider field still carries a secret after the
/// deterministic redaction pass, so the provider request is refused before it
/// leaves the process.
#[derive(Debug, thiserror::Error)]
#[error("secret detected in provider request (§22A.2)")]
pub struct SecretDetectedInProviderRequest;

/// Canonical content hash for pre-request audit metadata (§17A.9).
///
/// `sha256:<64 lowercase hex>`. Deterministic — the same bytes always hash the
/// same — so an `AiCallRequested` event committed before a provider request
/// carries the hash of the exact prompt that is sent.
#[must_use]
pub fn content_hash(bytes: &[u8]) -> String {
  format!("sha256:{:x}", sha2::Sha256::digest(bytes))
}

/// Deterministic short nonce derived from the content hash.
///
/// The first `len` hex characters. Used for the delimiter markers that wrap
/// untrusted user data in provider prompts (§22A.2): the marker cannot be
/// forged without the exact hashed content, and identical content always
/// yields the same nonce.
#[must_use]
pub fn content_hash_nonce(bytes: &[u8], len: usize) -> String {
  let hex = format!("{:x}", sha2::Sha256::digest(bytes));
  hex.chars().take(len).collect()
}

/// Recursively redact every string leaf of a JSON value in place (§22A.4 item 5:
/// full enhanced bead content is emitted only after redaction). Returns the
/// combined findings across all leaves.
pub fn redact_value(value: &mut Value) -> Vec<Finding> {
  let mut findings = Vec::new();
  match value {
    Value::String(s) => {
      let redacted = redact(s);
      findings.extend(redacted.findings);
      *s = redacted.text;
    }
    Value::Array(items) => {
      for item in &mut *items {
        findings.extend(redact_value(item));
      }
    }
    Value::Object(map) => {
      for (_, v) in &mut *map {
        findings.extend(redact_value(v));
      }
    }
    _ => {}
  }
  findings
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn github_token_is_redacted_with_deterministic_hash() {
    let secret = "ghp_0123456789abcdef0123456789abcdefABCD";
    let out = redact(&format!("token={secret} end"));
    assert_eq!(out.findings.len(), 1);
    assert_eq!(out.findings[0].class, SecretClass::GitHubToken);
    assert!(!out.text.contains(secret));
    assert!(out.text.contains("[REDACTED_SECRET_3_HASH_"));
    // Deterministic: same secret twice → same placeholder.
    let out2 = redact(secret);
    assert_eq!(out.findings[0].token, out2.findings[0].token);
  }

  #[test]
  fn repeated_secret_correlates_through_shared_hash() {
    let secret = "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789";
    let out = redact(&format!("{secret} and again {secret}"));
    assert_eq!(out.findings.len(), 2);
    assert_eq!(out.findings[0].token, out.findings[1].token);
    assert_eq!(out.by_class.get(&1), Some(&2));
  }

  #[test]
  fn aws_key_pair_detected() {
    let out = redact(
      "AKIAIOSFODNN7EXAMPLE plus aws_secret_access_key=wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
    );
    assert!(out
      .findings
      .iter()
      .any(|f| f.class == SecretClass::AwsKeyPair));
    assert!(!out.text.contains("AKIAIOSFODNN7EXAMPLE"));
  }

  #[test]
  fn bearer_token_value_is_replaced_not_keyword() {
    let out = redact("Authorization: Bearer eyJhbGciOiJIUzI1NiJ9abcdef123456");
    assert!(out
      .findings
      .iter()
      .any(|f| f.class == SecretClass::BearerToken));
    assert!(out.text.contains("Bearer"));
    assert!(!out.text.contains("eyJhbGciOiJIUzI1NiJ9abcdef123456"));
  }

  #[test]
  fn private_key_block_wholesale_redacted() {
    let block = "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA\nabcdef0123456789\n-----END RSA PRIVATE KEY-----";
    let out = redact(&format!("key:\n{block}\n"));
    assert!(out
      .findings
      .iter()
      .any(|f| f.class == SecretClass::PrivateKeyBlock));
    assert!(!out.text.contains("MIIEowIBAAKCAQEA"));
    assert!(out.text.contains("[REDACTED_SECRET_5_HASH_"));
  }

  #[test]
  fn connection_string_password_redacted_user_kept() {
    let out = redact("postgres://admin:s3cr3tP@ss@db.internal:5432/app");
    assert!(out
      .findings
      .iter()
      .any(|f| f.class == SecretClass::ConnectionStringCreds));
    assert!(!out.text.contains("s3cr3tP@ss"));
  }

  #[test]
  fn env_secret_assignment_value_redacted() {
    let out = redact("export DATABASE_PASSWORD=Sup3rSecretValue123");
    assert!(out
      .findings
      .iter()
      .any(|f| f.class == SecretClass::EnvSecretAssignment));
    assert!(!out.text.contains("Sup3rSecretValue123"));
  }

  #[test]
  fn ssh_private_key_detected() {
    let block = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\n-----END OPENSSH PRIVATE KEY-----";
    let out = redact(block);
    assert!(out
      .findings
      .iter()
      .any(|f| f.class == SecretClass::SshPrivateKey));
    assert!(!out.text.contains("b3BlbnNzaC1rZXktdjEAAAAA"));
  }

  #[test]
  fn npm_registry_token_detected() {
    let out = redact("npm_abcdefghijklmnopqrstuvwxyz0123456789");
    assert!(out
      .findings
      .iter()
      .any(|f| f.class == SecretClass::RegistryToken));
    assert!(!out
      .text
      .contains("npm_abcdefghijklmnopqrstuvwxyz0123456789"));
  }

  #[test]
  fn plain_prose_has_no_findings() {
    let out =
      redact("The CLI shall save the plan. technical: one | invalid: two | adoption: three");
    assert_eq!(out.findings.len(), 0);
    assert_eq!(
      out.text,
      "The CLI shall save the plan. technical: one | invalid: two | adoption: three"
    );
    assert_eq!(out.total(), 0);
  }

  #[test]
  fn summary_reports_policy_version_and_counts() {
    let out =
      redact("ghp_0123456789abcdef0123456789abcdefABCD ghp_0123456789abcdef0123456789abcdefABCD");
    let s = out.summary();
    assert_eq!(s["policy_version"], REDACTION_POLICY_VERSION);
    assert_eq!(s["secrets_redacted"], 2);
    assert_eq!(s["by_class"]["3"], 2);
  }

  #[test]
  fn scan_returns_findings_for_provider_gate() {
    let f = scan("use sk-live-abcdefghijklmnopqrst0123456 now");
    assert_eq!(f.len(), 1);
    assert!(contains_unredactable("sk-live-abcdefghijklmnopqrst0123456"));
    assert!(!contains_unredactable("no secrets here at all"));
  }

  #[test]
  fn content_hash_is_canonical_sha256() {
    let hash = content_hash(b"clarity");
    assert_eq!(
      hash,
      "sha256:261b152862d1d614014496a635018719d34bb3965c5bd7a9f7bbebc7cd8b8696"
    );
    // Deterministic: identical bytes always hash identically.
    assert_eq!(hash, content_hash(b"clarity"));
    assert_ne!(hash, content_hash(b"clarity "));
  }

  #[test]
  fn content_hash_nonce_is_deterministic_hex_prefix() {
    let nonce = content_hash_nonce(b"clarity", 8);
    assert_eq!(nonce, "261b1528");
    assert_eq!(nonce.len(), 8);
    assert!(nonce.chars().all(|c| c.is_ascii_hexdigit()));
    // The nonce is derived from the content hash: different content, different
    // nonce; identical content, identical nonce.
    assert_eq!(nonce, content_hash_nonce(b"clarity", 8));
    assert_ne!(nonce, content_hash_nonce(b"clarity ", 8));
    assert_eq!(content_hash_nonce(b"", 3).len(), 3);
  }

  #[test]
  fn secret_detected_error_carries_section22a2_message() {
    let err = SecretDetectedInProviderRequest;
    assert_eq!(
      err.to_string(),
      "secret detected in provider request (§22A.2)"
    );
  }
}
