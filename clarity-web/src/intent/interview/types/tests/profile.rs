#![allow(
  clippy::unwrap_used,
  clippy::expect_used,
  clippy::panic,
  clippy::float_cmp,
  clippy::needless_collect,
  clippy::unnecessary_debug_formatting,
  clippy::match_same_arms,
  clippy::option_if_let_else,
  clippy::suspicious_else_formatting,
  clippy::manual_let_else,
  clippy::match_wild_err_arm,
  clippy::match_like_matches_macro
)]
use crate::intent::interview::types::{
  InterviewSession, InterviewSessionError, InterviewStage, ProfileParseError, RustProfile,
};
use std::str::FromStr;

#[test]
fn profile_roundtrip() {
  let profiles = [
    RustProfile::RustWebService,
    RustProfile::RustCli,
    RustProfile::RustAsyncService,
    RustProfile::RustStorage,
    RustProfile::RustRefactor,
    RustProfile::RustUi,
  ];

  for profile in profiles {
    let parsed = profile.as_str().parse::<RustProfile>();
    assert_eq!(parsed, Ok(profile));
  }
}

#[test]
fn profile_parse_error_is_typed() {
  let parsed = RustProfile::from_str("unknown");
  assert!(matches!(
      parsed,
      Err(ProfileParseError::UnknownProfile { input }) if input == "unknown"
  ));
}

#[test]
fn required_fields_exist_for_all_profiles() {
  assert_eq!(RustProfile::RustWebService.required_fields().len(), 5);
  assert_eq!(RustProfile::RustCli.required_fields().len(), 4);
  assert_eq!(RustProfile::RustAsyncService.required_fields().len(), 3);
  assert_eq!(RustProfile::RustStorage.required_fields().len(), 3);
  assert_eq!(RustProfile::RustRefactor.required_fields().len(), 3);
  assert_eq!(RustProfile::RustUi.required_fields().len(), 3);
}

#[test]
fn interview_session_new_sets_defaults() {
  let session = InterviewSession::new(
    "test-session".to_string(),
    RustProfile::RustWebService,
    "2026-02-27T00:00:00Z".to_string(),
  );

  assert_eq!(session.id, "test-session");
  assert_eq!(session.profile, RustProfile::RustWebService);
  assert_eq!(session.stage.as_str(), "discovery");
  assert_eq!(session.get_current_round(), 1);
  assert!(session.answers.is_empty());
  assert!(session.gaps.is_empty());
  assert!(session.conflicts.is_empty());
}

#[test]
fn interview_session_serde_roundtrip() {
  let session = InterviewSession::new(
    "serde-test".to_string(),
    RustProfile::RustCli,
    "2026-02-27T00:00:00Z".to_string(),
  );

  let serialized = serde_json::to_string(&session);
  assert!(serialized.is_ok());

  let parsed = serialized
    .ok()
    .and_then(|json| serde_json::from_str::<InterviewSession>(&json).ok());
  assert_eq!(parsed, Some(session));
}

#[test]
fn interview_session_error_serde_roundtrip() {
  let error = InterviewSessionError::SessionNotModifiable {
    stage: InterviewStage::Complete,
  };

  let serialized = serde_json::to_string(&error);
  assert!(serialized.is_ok());

  let parsed = serialized
    .ok()
    .and_then(|json| serde_json::from_str::<InterviewSessionError>(&json).ok());
  assert_eq!(parsed, Some(error));
}
