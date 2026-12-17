use super::*;

#[test]
fn quoted_resume_command_keeps_spaces_and_apostrophes() {
  assert_eq!(quote("someone's plan"), r#"'someone'"'"'s plan'"#);
  assert_eq!(quote("clarity-42"), "clarity-42");
}

#[test]
fn malformed_options_require_existing_session() {
  assert!(Args::try_parse_from(["plan", "--revise"]).is_err());
  assert!(Args::try_parse_from(["plan", "--resume", "sid", "--profile", "rust-cli"]).is_err());
  assert!(Args::try_parse_from(["plan", "--resume", "sid", "--revise"]).is_ok());
  assert!(Args::try_parse_from(["plan", "--resume", "sid", "--draft-only"]).is_err());
  assert!(Args::try_parse_from(["plan", "--draft-only", "--output", "draft"]).is_err());
  assert!(Args::try_parse_from([
    "plan",
    "--resume",
    "sid",
    "--draft-only",
    "--output",
    "draft"
  ])
  .is_ok());
}

#[test]
fn legacy_json_keeps_unicode_escapes() -> Result<(), Failure> {
  let object = serde_json::json!({"text":"é🚀"});
  assert_eq!(
    draft::encode(&object)?,
    "{\n  \"text\": \"\\u00e9\\ud83d\\ude80\"\n}\n"
  );
  Ok(())
}
