use thiserror::Error;

/// Validation error for user- or worker-supplied input payloads and parameters.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct ValidationError(pub String);

impl ValidationError {
    pub fn new(msg: impl Into<String>) -> Self {
        Self(msg.into())
    }
}

/// Authentication, authorization, and CSRF/origin verification failures.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AuthError {
    #[error("service is not configured")]
    ServiceNotConfigured,
    #[error("ingest is not configured")]
    IngestNotConfigured,
    #[error("{0}")]
    Unauthorized(&'static str),
    #[error("cross-origin mutation denied")]
    CrossOriginDenied,
    #[error("machine endpoint only")]
    MachineEndpointOnly,
    #[error("application/json required")]
    UnsupportedMediaType,
}

impl AuthError {
    pub fn status_code(&self) -> u16 {
        match self {
            Self::ServiceNotConfigured | Self::IngestNotConfigured => 503,
            Self::Unauthorized(_) => 401,
            Self::CrossOriginDenied | Self::MachineEndpointOnly => 403,
            Self::UnsupportedMediaType => 415,
        }
    }
}

/// Persistence layer errors returned by [`crate::store::EngineStore`] and [`crate::store::SocStore`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum StoreError {
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Unavailable(String),
    #[error("{0}")]
    Internal(String),
}

impl StoreError {
    pub fn status_code(&self) -> u16 {
        match self {
            Self::NotFound(_) => 404,
            Self::Conflict(_) => 409,
            Self::Unavailable(_) => 503,
            Self::Internal(_) => 500,
        }
    }
}

/// Errors produced by ingest validation and [`crate::engine::IngestCoordinator`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum IngestError {
    #[error("payload too large")]
    PayloadTooLarge,
    #[error("invalid ingest payload: {0}")]
    InvalidPayload(String),
    #[error("stale frame")]
    StaleFrame,
    #[error("camera ingest busy")]
    CameraBusy,
    #[error("camera not registered")]
    CameraNotRegistered,
    #[error("out of order frame")]
    OutOfOrderFrame,
    #[error("duplicate frame")]
    DuplicateFrame,
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl IngestError {
    pub fn status_code(&self) -> u16 {
        match self {
            Self::PayloadTooLarge => 413,
            Self::InvalidPayload(_) => 400,
            Self::StaleFrame
            | Self::CameraBusy
            | Self::OutOfOrderFrame
            | Self::DuplicateFrame => 409,
            Self::CameraNotRegistered => 404,
            Self::Store(err) => err.status_code(),
        }
    }

    /// Concise external error message matching the HTTP API contract.
    pub fn public_message(&self) -> &str {
        match self {
            Self::PayloadTooLarge => "payload too large",
            Self::InvalidPayload(_) => "invalid ingest payload",
            Self::StaleFrame => "stale frame",
            Self::CameraBusy => "camera ingest busy",
            Self::CameraNotRegistered => "camera not registered",
            Self::OutOfOrderFrame => "out of order frame",
            Self::DuplicateFrame => "duplicate frame",
            Self::Store(StoreError::NotFound(_)) => "resource not found",
            Self::Store(StoreError::Conflict(_)) => "resource conflict",
            Self::Store(StoreError::Unavailable(_)) => "service temporarily unavailable",
            Self::Store(StoreError::Internal(_)) => "internal server error",
        }
    }
}
