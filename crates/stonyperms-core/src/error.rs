//! Error types shared by the core library and platform adapters.

use thiserror::Error;

/// Result type used throughout StonyPerms core.
pub type Result<T> = std::result::Result<T, Error>;

/// All recoverable failures raised by the core library.
#[derive(Debug, Error)]
pub enum Error {
    /// The platform HTTP transport failed before a response was received.
    #[error("http transport failed: {0}")]
    Transport(String),

    /// The API returned a non-success status with a structured error body.
    #[error("api error {status} ({code}): {message}")]
    Api {
        /// HTTP status code.
        status: u16,
        /// Stable machine-readable error code, when supplied.
        code: String,
        /// Human-readable detail, when supplied.
        message: String,
    },

    /// The response body was not valid JSON or was missing required fields.
    #[error("invalid response: {0}")]
    Decode(String),

    /// The API schema version does not match the supported schema.
    #[error("unsupported StonyPerms schema version {0}, expected 1")]
    Schema(u32),

    /// A write operation was attempted while the write tier is disabled.
    #[error("StonyPerms write API is disabled")]
    WriteDisabled,

    /// The requested object was not found.
    #[error("not found: {0}")]
    NotFound(String),

    /// Configuration is malformed or incomplete.
    #[error("invalid configuration: {0}")]
    Config(String),

    /// Local filesystem or storage failure.
    #[error("storage failure: {0}")]
    Storage(String),

    /// A standalone operation is not implemented yet.
    #[error("unsupported operation: {0}")]
    Unsupported(String),
}

impl Error {
    /// Creates an [`Error::Api`] from a status code and response body.
    #[must_use]
    pub fn api(status: u16, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Api {
            status,
            code: code.into(),
            message: message.into(),
        }
    }

    /// Returns true when this error represents a missing object.
    #[must_use]
    pub const fn is_not_found(&self) -> bool {
        matches!(self, Self::NotFound(_))
            || matches!(self, Self::Api { status: 404, .. })
    }
}
