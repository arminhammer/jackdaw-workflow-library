//! Shared Cucumber `World`, failure records and file steps.

pub(crate) mod data;
pub(crate) mod fake_slicer;
pub(crate) mod fake_solidcraft;
pub(crate) mod fetch;
pub(crate) mod headers;
pub(crate) mod ranged;
pub(crate) mod session;
pub(crate) mod slicer;
pub(crate) mod solidcraft;
pub(crate) mod telemetry;

use std::backtrace::{Backtrace, BacktraceStatus};
use std::error::Error;
use std::path::PathBuf;

use cucumber::{World, given, then};
use tempfile::TempDir;

/// What a scenario keeps about a failed operation.
#[derive(Debug, Clone)]
pub(crate) struct Failure {
    pub(crate) message: String,
    pub(crate) flags: Vec<&'static str>,
    pub(crate) has_cause: bool,
    pub(crate) has_backtrace: bool,
}

impl Failure {
    pub(crate) fn of(
        error: &(impl Error + 'static),
        backtrace: &Backtrace,
        flags: &[(bool, &'static str)],
    ) -> Self {
        Self {
            message: error.to_string(),
            flags: flags.iter().filter(|f| f.0).map(|f| f.1).collect(),
            has_cause: error.source().is_some(),
            has_backtrace: backtrace.status() != BacktraceStatus::Unsupported,
        }
    }

    /// What a scenario keeps about a failed fetch.
    pub(crate) fn of_fetch(error: &jackdaw_workflow_library::fetch::FetchError) -> Self {
        Self::of(
            error,
            error.backtrace(),
            &[
                (error.is_retryable(), "retryable"),
                (error.is_invalid_input(), "invalid"),
            ],
        )
    }

    pub(crate) fn assert_mentions(&self, text: &str) {
        assert!(
            self.message.contains(text),
            "{:?} does not mention {text:?}",
            self.message
        );
    }
}

/// Isolated per-scenario test state.
#[derive(Debug, Default, World)]
pub(crate) struct LibraryWorld {
    tmp: Option<TempDir>,
    pub(crate) failure: Option<Failure>,
    pub(crate) fetch: fetch::State,
    pub(crate) ranged: Option<ranged::Ranged>,
    pub(crate) headers: headers::HeadersState,
    pub(crate) slicer: slicer::SlicerState,
    pub(crate) solidcraft: solidcraft::SolidcraftState,
    pub(crate) data: data::State,
    pub(crate) session: session::State,
    pub(crate) telemetry: telemetry::State,
}

impl LibraryWorld {
    /// The scenario's temporary directory, created on first use.
    pub(crate) fn work_dir(&mut self) -> PathBuf {
        self.tmp
            .get_or_insert_with(|| tempfile::tempdir().expect("create tempdir"))
            .path()
            .to_path_buf()
    }

    pub(crate) fn path(&mut self, rel: &str) -> PathBuf {
        self.work_dir().join(rel)
    }

    pub(crate) const fn failed(&self) -> &Failure {
        self.failure.as_ref().expect("the operation failed")
    }
}

#[given(regex = r#"^the file "([^"]+)" holding "([^"]*)"$"#)]
fn given_file(world: &mut LibraryWorld, rel: String, content: String) {
    let path = world.path(&rel);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, content).expect("write");
}

#[then(regex = r#"^the file "([^"]+)" exists$"#)]
fn then_exists(world: &mut LibraryWorld, rel: String) {
    assert!(world.path(&rel).exists(), "{rel} is missing");
}

#[then(regex = r#"^there is no file "([^"]+)"$"#)]
fn then_absent(world: &mut LibraryWorld, rel: String) {
    assert!(!world.path(&rel).exists(), "{rel} exists");
}

#[then(regex = r#"^the file "([^"]+)" contains "([^"]*)"$"#)]
fn then_contains(world: &mut LibraryWorld, rel: String, expected: String) {
    assert_eq!(
        std::fs::read_to_string(world.path(&rel)).expect("read"),
        expected
    );
}

#[then(regex = r#"^the file "([^"]+)" mentions "([^"]*)"$"#)]
fn then_mentions(world: &mut LibraryWorld, rel: String, expected: String) {
    let got = std::fs::read_to_string(world.path(&rel)).expect("read");
    assert!(
        got.contains(&expected),
        "{got:?} does not mention {expected:?}"
    );
}

#[then(regex = r#"^the failure mentions "([^"]*)"$"#)]
fn then_failure_mentions(world: &mut LibraryWorld, text: String) {
    world.failed().assert_mentions(&text);
}

#[then(regex = r"^the failure carries a backtrace and (a|no) cause$")]
fn then_failure_context(world: &mut LibraryWorld, cause: String) {
    let failure = world.failed();
    assert!(failure.has_backtrace, "no backtrace");
    assert_eq!(failure.has_cause, cause == "a");
}
