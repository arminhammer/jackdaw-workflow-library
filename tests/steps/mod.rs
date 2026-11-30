//! Shared Cucumber `World` and step definitions for `jackdaw-workflow-library`.

pub mod data;
pub mod fake_slicer;
pub mod fake_solidcraft;
pub mod fetch;
pub mod headers;
pub mod ranged;
pub mod slicer;
pub mod solidcraft;

use std::path::PathBuf;

use cucumber::World;
use jackdaw_workflow_library::data::SqlOutcome;
use jackdaw_workflow_library::fetch::Fetched;
use tempfile::TempDir;

/// Isolated per-scenario test state.
#[derive(Default, World)]
pub struct LibraryWorld {
    /// Per-scenario temporary directory, cleaned up on drop.
    pub tmp: Option<TempDir>,
    /// Optional in-process HTTP server for offline `fetch` scenarios.
    pub http_server: Option<fetch::TestHttpServer>,
    /// Range-capable server of the resume scenarios.
    pub ranged: Option<ranged::Ranged>,
    /// State of the request header scenarios.
    pub headers: headers::HeadersState,
    /// URLs prepared by `Given` steps.
    pub last_urls: Vec<String>,
    /// Outcome of the last `FetchFile` workflow run.
    pub last_fetch: Option<Result<Fetched, String>>,
    /// Outcome of the last `FetchBatch` workflow run.
    pub last_batch: Option<Result<Vec<Fetched>, String>>,
    /// SQL template string for rendering scenarios.
    pub sql_template: Option<String>,
    /// Last rendered SQL string.
    pub rendered_sql: Option<String>,
    /// Outcome of the last `RunSqlStep` workflow run.
    pub last_sql_step: Option<Result<SqlOutcome, String>>,
    /// Outcome of the last `RunSqlPipeline` workflow run.
    pub last_sql_pipeline: Option<Result<Vec<SqlOutcome>, String>>,
    /// Outcome of the last `QueryJson` workflow run.
    pub last_json_rows: Option<Result<Vec<serde_json::Map<String, serde_json::Value>>, String>>,
    /// State of `slicer` scenarios.
    pub slicer: slicer::SlicerState,
    /// State of `solidcraft` scenarios.
    pub solidcraft: solidcraft::SolidcraftState,
}

impl std::fmt::Debug for LibraryWorld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LibraryWorld")
            .field("tmp", &self.tmp)
            .field("last_urls", &self.last_urls)
            .field("last_fetch", &self.last_fetch)
            .field("last_batch", &self.last_batch)
            .field("last_sql_step", &self.last_sql_step)
            .field("last_sql_pipeline", &self.last_sql_pipeline)
            .field("last_json_rows", &self.last_json_rows)
            .field("slicer", &self.slicer)
            .field("solidcraft", &self.solidcraft)
            .finish_non_exhaustive()
    }
}

impl LibraryWorld {
    /// Returns the scenario's temporary directory, creating it on first use.
    pub fn work_dir(&mut self) -> PathBuf {
        self.tmp
            .get_or_insert_with(|| tempfile::tempdir().expect("create tempdir"))
            .path()
            .to_path_buf()
    }
}
