//! Compact boxed HTTP error response wrapper for web handlers.
//!
//! Wrapping `axum::response::Response` in a `Box` keeps `Result<T, ApiError>`
//! pointer-sized on the stack, avoiding `clippy::result_large_err` without
//! suppressing the lint.

use axum::response::{IntoResponse, Response};

/// Pointer-sized wrapper around an `axum::response::Response` error value.
#[derive(Debug)]
pub(super) struct ApiError(Box<Response>);

impl ApiError {
    /// Returns the HTTP status code of the wrapped error response.
    #[must_use]
    pub(super) fn status(&self) -> axum::http::StatusCode {
        self.0.status()
    }

    /// Unboxes and returns the underlying HTTP response.
    #[must_use]
    pub(super) fn into_response(self) -> Response {
        *self.0
    }
}

impl From<Response> for ApiError {
    fn from(resp: Response) -> Self {
        Self(Box::new(resp))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        *self.0
    }
}
