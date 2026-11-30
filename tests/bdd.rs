//! Cucumber BDD test runner for `jackdaw-workflow-library`.
//!
//! Run with:
//! `cargo test --features full --test bdd`
//!
//! Tag gates:
//! - `@todo`: skipped until implemented
//! - `@slow`: skipped unless `JWL_SLOW=1`
//! - `@network`: skipped unless `JWL_NETWORK=1`
//! - `@bundled`: skipped unless `duckdb-bundled` feature is active
//! - `@orca`: skipped unless `JWL_ORCA=1` (runs a real `OrcaSlicer`)
//! - `@solidcraft`: skipped unless `JWL_SOLIDCRAFT=1` (runs the real `solidcraft-cli`)
//! - `@sliced_file`: skipped unless `JWL_SLICED_FILE` names a real sliced file
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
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
        || (has_tag(tags, "bundled") && !cfg!(feature = "duckdb-bundled"))
        || (has_tag(tags, "slow") && !enabled("JWL_SLOW"))
        || (has_tag(tags, "network") && !enabled("JWL_NETWORK"))
        || (has_tag(tags, "orca") && !enabled("JWL_ORCA"))
        || (has_tag(tags, "solidcraft") && !enabled("JWL_SOLIDCRAFT"))
        || (has_tag(tags, "sliced_file") && std::env::var_os("JWL_SLICED_FILE").is_none())
}

fn main() {
    // Set while this is the only thread: the header scenarios read it as their API key.
    unsafe { std::env::set_var(steps::headers::KEY_VAR, steps::headers::KEY) };
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime")
        .block_on(run());
}

async fn run() {
    // `slicer` and `solidcraft` scenarios start this binary again as their fake servers.
    if steps::fake_slicer::run_if_requested().await
        || steps::fake_solidcraft::run_if_requested().await
    {
        return;
    }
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
