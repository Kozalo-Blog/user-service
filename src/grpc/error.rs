use tonic::Status;
use crate::auth::AuthError;

/// Extension trait for converting Results into gRPC Status with automatic tracing
pub trait IntoStatusExt<T> {
    /// Convert error into Status::internal with error-level logging
    fn into_status(self) -> Result<T, Status>;

    /// Convert error into Status::invalid_argument with warn-level logging
    fn into_invalid_argument(self) -> Result<T, Status>;
}

/// Status::internal with error-level logging
pub fn internal_status(e: impl std::fmt::Display) -> Status {
    tracing::error!(error = %e, "internal error");
    Status::internal(e.to_string())
}

impl From<AuthError> for Status {
    fn from(e: AuthError) -> Self {
        match e {
            AuthError::Internal(_) => internal_status(e),
            _ => {
                tracing::warn!(error = %e, "unauthenticated call");
                Status::unauthenticated(e.to_string())
            }
        }
    }
}

impl<T, E: std::fmt::Display> IntoStatusExt<T> for Result<T, E> {
    fn into_status(self) -> Result<T, Status> {
        self.map_err(internal_status)
    }

    fn into_invalid_argument(self) -> Result<T, Status> {
        self.map_err(|e| {
            tracing::warn!(error = %e, "invalid argument");
            Status::invalid_argument(e.to_string())
        })
    }
}

/// Extension trait for Option to convert into gRPC Status with logging
pub trait IntoStatusOptionExt<T> {
    /// Convert None into Status::not_found with warn-level logging
    fn ok_or_not_found(self, message: &str) -> Result<T, Status>;

    /// Convert None into Status::invalid_argument with warn-level logging
    fn ok_or_invalid_argument(self, message: &str) -> Result<T, Status>;
}

impl<T> IntoStatusOptionExt<T> for Option<T> {
    fn ok_or_not_found(self, message: &str) -> Result<T, Status> {
        self.ok_or_else(|| {
            tracing::warn!(message = %message, "resource not found");
            Status::not_found(message)
        })
    }

    fn ok_or_invalid_argument(self, message: &str) -> Result<T, Status> {
        self.ok_or_else(|| {
            tracing::warn!(message = %message, "invalid argument");
            Status::invalid_argument(message)
        })
    }
}
