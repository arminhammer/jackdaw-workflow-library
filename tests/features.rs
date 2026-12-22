//! Cucumber BDD runner for `jackdaw-workflow-library`.
//!
//! - Unimplemented steps fail the run (`.fail_on_skipped()`).
//! - `@todo` scenarios are skipped until implemented.
//! - `@slow` and `@network` scenarios require `BDD_SLOW=1` and `BDD_NETWORK=1`.
//! - `@orca` requires `JWL_ORCA=1` (a real `OrcaSlicer`), `@solidcraft` requires `JWL_SOLIDCRAFT=1`
//!   (the real `solidcraft-cli`) and `@sliced_file` requires `JWL_SLICED_FILE` to name a real file.
//! - `@bundled` scenarios run only with the `duckdb-bundled` feature.
//! - `@serial` scenarios (process-wide telemetry state) run alone.

// Cargo builds a `harness = false` target without `cfg(test)`, so the test allowances in
// `clippy.toml` do not reach the step definitions.
#![expect(
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::unreachable,
    reason = "a failing step is reported by panicking, and fixtures do small sums on test data"
)]
#![expect(
    clippy::needless_pass_by_value,
    clippy::needless_pass_by_ref_mut,
    clippy::trivial_regex,
    clippy::future_not_send,
    clippy::wildcard_enum_match_arm,
    clippy::option_if_let_else,
    reason = "cucumber fixes the step signatures, its runner is not `Send`, and steps match on what they expect"
)]

mod steps;

use cucumber::World as _;

fn has_tag(tags: &[String], tag: &str) -> bool {
    tags.iter().any(|t| t.trim_start_matches('@') == tag)
}

fn enabled(var: &str) -> bool {
    std::env::var(var).is_ok_and(|v| v == "1")
}

fn skipped(tags: &[String]) -> bool {
    has_tag(tags, "todo")
        || (has_tag(tags, "slow") && !enabled("BDD_SLOW"))
        || (has_tag(tags, "network") && !enabled("BDD_NETWORK"))
        || (has_tag(tags, "bundled") && !cfg!(feature = "duckdb-bundled"))
        || (has_tag(tags, "orca") && !enabled("JWL_ORCA"))
        || (has_tag(tags, "solidcraft") && !enabled("JWL_SOLIDCRAFT"))
        || (has_tag(tags, "sliced_file") && std::env::var_os("JWL_SLICED_FILE").is_none())
}

fn main() {
    // Set before any other thread exists: the header scenarios read it as their API key.
    temp_env::with_var(steps::headers::KEY_VAR, Some(steps::headers::KEY), || {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime")
            .block_on(run());
    });
}

async fn run() {
    // `slicer` and `solidcraft` scenarios start this binary again as their fake servers.
    if steps::fake_slicer::run_if_requested().await
        || steps::fake_solidcraft::run_if_requested().await
    {
        return;
    }
    steps::telemetry::install();
    let concurrency = std::env::var("BDD_SCENARIO_CONCURRENCY")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(4);

    steps::LibraryWorld::cucumber()
        .max_concurrent_scenarios(concurrency)
        .fail_on_skipped()
        .filter_run_and_exit("tests/features", |feature, rule, scenario| {
            !(skipped(&feature.tags)
                || rule.is_some_and(|r| skipped(&r.tags))
                || skipped(&scenario.tags))
        })
        .await;
}
