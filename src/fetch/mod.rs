//! Resumable, multi-source file download workflows backed by [`gosh_dl`].
//!
//! - [`FetchFile`]: downloads a single file from one or more HTTP(S) mirror URLs (or copies a
//!   `file://` / local path) atomically into place, skipping if the destination already exists.
//! - [`FetchBatch`]: downloads multiple [`FetchSpec`] entries by composing [`FetchFile`] as child
//!   workflows.
//!
//! A source that needs an API key takes it from the environment through [`EnvHeader`], so the
//! value is never part of a [`FetchSpec`].

pub mod download;
mod headers;

pub use download::{
    EnvHeader, FetchBatch, FetchError, FetchFile, FetchFileTask, FetchSpec, Fetched, fetch_file,
    register,
};
