use thiserror::Error;

/// Errors produced by feature stores and query compilation.
#[derive(Debug, Error)]
pub enum StoreError {
    /// The requested feature type does not exist.
    #[error("unknown feature type '{0}'")]
    UnknownType(String),
    /// A property referenced in a filter, sort or projection is unknown.
    #[error("unknown property '{0}'")]
    UnknownProperty(String),
    /// A literal could not be converted to the property's type.
    #[error("invalid value '{value}' for property '{property}': {reason}")]
    InvalidLiteral {
        property: String,
        value: String,
        reason: String,
    },
    /// The query is valid but cannot be executed by this store.
    #[error("unsupported query: {0}")]
    Unsupported(String),
    /// Backend (I/O, protocol) failure.
    #[error("backend error: {0}")]
    Backend(String),
    /// Stored data could not be decoded.
    #[error("decode error: {0}")]
    Decode(String),
}

impl StoreError {
    /// Returns true when the error is caused by the client request rather than the server.
    pub fn is_client_error(&self) -> bool {
        matches!(
            self,
            StoreError::UnknownType(_)
                | StoreError::UnknownProperty(_)
                | StoreError::InvalidLiteral { .. }
                | StoreError::Unsupported(_)
        )
    }
}
