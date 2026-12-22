//! The shape shared by every error type in this crate.

/// Declares a canonical error struct: private kind, backtrace and upstream cause.
macro_rules! canonical_error {
    ($(#[$doc:meta])* $name:ident, $kind:ident) => {
        $(#[$doc])*
        #[derive(Debug)]
        pub struct $name {
            kind: $kind,
            backtrace: std::backtrace::Backtrace,
            source: Option<Box<dyn std::error::Error + Send + Sync>>,
        }

        impl $name {
            pub(crate) fn new(kind: $kind) -> Self {
                Self {
                    kind,
                    backtrace: std::backtrace::Backtrace::capture(),
                    source: None,
                }
            }

            /// The backtrace captured where the error was created.
            #[must_use]
            pub const fn backtrace(&self) -> &std::backtrace::Backtrace {
                &self.backtrace
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                std::fmt::Display::fmt(&self.kind, f)?;
                match &self.source {
                    Some(source) => write!(f, ": {source}"),
                    None => Ok(()),
                }
            }
        }

        impl std::error::Error for $name {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                match &self.source {
                    Some(source) => Some(source.as_ref()),
                    None => None,
                }
            }
        }
    };
}

/// Adds the constructor that keeps an upstream cause, for errors that have one.
macro_rules! with_cause {
    ($name:ident, $kind:ident) => {
        impl $name {
            pub(crate) fn caused_by(
                kind: $kind,
                source: impl std::error::Error + Send + Sync + 'static,
            ) -> Self {
                Self {
                    source: Some(Box::new(source)),
                    ..Self::new(kind)
                }
            }
        }
    };
}

pub(crate) use canonical_error;
pub(crate) use with_cause;

/// Removes `path`, logging anything but its absence: cleanup never replaces the primary error.
pub(crate) fn discard(path: &std::path::Path) {
    if let Err(error) = std::fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(path = %path.display(), %error, "could not remove file");
    }
}
