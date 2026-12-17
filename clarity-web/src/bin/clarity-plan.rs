//! Guided local planning runner. Each accepted answer is committed by the sibling CLI.
#![forbid(unsafe_code)]

#[path = "plan/command.rs"]
mod command;
#[path = "plan/draft.rs"]
mod draft;
mod private_output;
#[cfg(test)]
#[path = "plan/tests.rs"]
mod tests;

use clap::Parser;
use clarity_web::input::InputError;
use command::Runner;
use serde::Deserialize;
use std::{
  env,
  io::{self, Write},
  path::{Path, PathBuf},
  process::ExitCode,
};

#[derive(Parser)]
#[command(
  about = "Guide a private local interview with a checkpoint after each answer.",
  after_help = "Compiling a new draft requires CUE on PATH, even when printing to the terminal."
)]
struct Args {
  #[arg(long, conflicts_with = "resume")]
  profile: Option<String>,
  #[arg(long, value_name = "SESSION_ID")]
  resume: Option<String>,
  #[arg(
    long,
    value_name = "NEW_DIRECTORY",
    help = "Save the CUE-validated draft to a new directory instead of printing it"
  )]
  output: Option<PathBuf>,
  /// Save a draft from the current answers without asking outstanding repair questions.
  #[arg(long, requires_all = ["resume", "output"], conflicts_with = "revise")]
  draft_only: bool,
  /// Replace answer N in a new session. Omit N for a menu.
  #[arg(long, requires="resume", num_args=0..=1, default_missing_value="0",value_name="N")]
  revise: Option<usize>,
}

#[derive(Debug, thiserror::Error)]
enum Failure {
  #[error("{0}")]
  Message(&'static str),
  #[error("{0}")]
  Io(#[from] io::Error),
  #[error("Choose a new output directory to preserve existing files.")]
  DraftOutputExists,
  #[error("DraftOutcomeUnknown: the draft may already exist at {path:?}, but its durability could not be confirmed: {source}. Inspect the destination before retrying.")]
  DraftOutcomeUnknown { path: PathBuf, source: io::Error },
  #[error("Invalid Clarity JSON response: {0}")]
  Json(#[from] serde_json::Error),
  #[error("Child exited with code {0}")]
  Child(u8),
  #[error("Answer rejected")]
  Retry,
  #[error("Paused")]
  Pause,
  #[error("Interrupted. Check your session before retrying.")]
  Interrupted,
  #[error(transparent)]
  Input(#[from] InputError),
}

#[derive(Deserialize)]
struct State {
  session_id: String,
  #[serde(rename = "state")]
  phase: String,
  last_seq: u64,
  data: Interview,
}

#[derive(Deserialize)]
struct Interview {
  answered_questions: Vec<Question>,
  question: Option<String>,
  question_counts: Counts,
  repair_question_counts: Option<Counts>,
}

#[derive(Deserialize)]
struct Question {
  title: String,
  prompt: String,
}

#[derive(Deserialize)]
struct Counts {
  answered: usize,
  total: usize,
}

fn quote(text: &str) -> String {
  if !text.is_empty()
    && text
      .bytes()
      .all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b))
  {
    text.to_owned()
  } else {
    format!("'{}'", text.replace('\'', "'\"'\"'"))
  }
}

fn resume_hint(id: &str, output: Option<&Path>) -> Result<String, Failure> {
  let launcher = match env::var("CLARITY_PLAN_LAUNCHER") {
    Ok(name) if !name.is_empty() => format!("{} plan", quote(&name)),
    _ => quote(&env::current_exe()?.to_string_lossy()),
  };
  let mut hint = format!("{launcher} --resume {}", quote(id));
  if let Some(path) = output {
    hint.push_str(" --output ");
    hint.push_str(&quote(&path.to_string_lossy()));
  }
  Ok(hint)
}

fn prompt(cli: &Runner, state: &State, label: &str) -> Result<String, Failure> {
  print!("{label}");
  io::stdout().flush()?;
  match cli.read_answer() {
    Ok(answer) if answer.trim() == "/pause" => Err(Failure::Pause),
    Err(Failure::Interrupted) => {
      eprintln!(
        "Resume session {} ({}, last_seq {}).",
        state.session_id, state.phase, state.last_seq
      );
      Err(Failure::Interrupted)
    }
    Err(Failure::Input(error)) => {
      eprintln!(
        "{}: {error}. Resume session {} ({}, last_seq {}).",
        error.code(),
        state.session_id,
        state.phase,
        state.last_seq
      );
      Err(Failure::Child(error.exit_code()))
    }
    result => result,
  }
}

fn submit(cli: &Runner, state: &State, args: &[&str]) -> Result<State, Failure> {
  for _ in 0..128 {
    let answer = prompt(cli, state, "> ")?;
    match cli.json(args, Some(&answer)) {
      Err(Failure::Retry) => {}
      response => return response,
    }
  }
  Err(Failure::Message(
    "Too many invalid answers. Resume to retry.",
  ))
}

fn revise(cli: &Runner, state: &State, number: usize) -> Result<State, Failure> {
  let questions = &state.data.answered_questions;
  if questions.is_empty() {
    return Err(Failure::Message("This session has no saved answers yet."));
  }
  let selected = if number == 0 {
    for (i, q) in (1..).zip(questions) {
      println!("{i:2}. {}", q.title);
    }
    prompt(cli, state, "Question number to revise > ")?
      .trim()
      .parse()
      .map_err(|_| Failure::Message("Enter a question number."))?
  } else {
    number
  };
  let q = selected
    .checked_sub(1)
    .and_then(|n| questions.get(n))
    .ok_or(Failure::Message("Choose a saved question."))?;
  println!("Question {selected}: {}\n{}", q.title, q.prompt);
  println!("Enter a replacement to create a separate session. Type /pause to cancel.");
  let changed = submit(
    cli,
    state,
    &[
      "interview",
      "revise",
      &state.session_id,
      "--expected-seq",
      &state.last_seq.to_string(),
      "--question",
      &selected.to_string(),
    ],
  )?;
  println!("Original session preserved: {}", state.session_id);
  Ok(changed)
}

fn run(cli: &Runner, args: &Args) -> Result<(), Failure> {
  let output = args.output.as_ref().map(std::path::absolute).transpose()?;
  if output
    .as_deref()
    .and_then(Path::parent)
    .is_some_and(|parent| !parent.is_dir())
  {
    eprintln!("Choose an output path with an existing parent directory.");
    return Err(Failure::Child(2));
  }
  if output
    .as_ref()
    .is_some_and(|p| p.symlink_metadata().is_ok())
  {
    return Err(Failure::DraftOutputExists);
  }
  if output.is_some() {
    draft::check_cue(cli)?;
  }
  let mut state: State = match args.resume.as_deref() {
    Some(id) => cli.json(&["interview", "resume", id], None)?,
    None => cli.json(
      &[
        "interview",
        "start",
        "--profile",
        args.profile.as_deref().map_or("rust-cli", |s| s),
      ],
      None,
    )?,
  };
  if let Some(number) = args.revise {
    state = revise(cli, &state, number)?;
  }
  println!(
    "Resume with {}",
    resume_hint(&state.session_id, output.as_deref())?
  );
  if !args.draft_only {
    println!("Answers are stored locally in plaintext. Omit secrets. Type /pause to stop.");
    io::stdout().flush()?;
    state = ask_pending_questions(cli, state)?;
  }
  let id = &state.session_id;
  cli.show(&["gates", "run", id, "--draft"])?;
  output.as_deref().map_or_else(
    || cli.show(&["spec", "compile", id]),
    |path| draft::save(cli, id, path),
  )
}

fn ask_pending_questions(cli: &Runner, mut state: State) -> Result<State, Failure> {
  while let Some(question) = &state.data.question {
    let counts = if state.phase == "RepairQuestioning" {
      state
        .data
        .repair_question_counts
        .as_ref()
        .ok_or(Failure::Message("Missing repair question count"))?
    } else {
      &state.data.question_counts
    };
    let current = counts
      .answered
      .checked_add(1)
      .ok_or(Failure::Message("Invalid question count"))?;
    println!("\n{current}/{}  {question}", counts.total);
    state = submit(
      cli,
      &state,
      &[
        "interview",
        "answer",
        &state.session_id,
        "--expected-seq",
        &state.last_seq.to_string(),
      ],
    )?;
  }
  Ok(state)
}

fn main() -> ExitCode {
  let args = Args::parse();
  let _previous = rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o077));
  match Runner::new().and_then(|cli| run(&cli, &args).and_then(|()| cli.checkpoint())) {
    Ok(()) | Err(Failure::Pause) => ExitCode::SUCCESS,
    Err(Failure::Child(code)) => ExitCode::from(code),
    Err(error) => {
      let code = match error {
        Failure::DraftOutputExists => 2,
        Failure::DraftOutcomeUnknown { .. } => 7,
        Failure::Interrupted => 130,
        _ => 1,
      };
      eprintln!("{error}");
      ExitCode::from(code)
    }
  }
}
