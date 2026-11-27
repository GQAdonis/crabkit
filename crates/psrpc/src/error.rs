//! psrpc errors: a string code (psrpc's `ErrorCode`) and a message.

/// psrpc error code, as carried in `Response.code`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    Canceled,
    MalformedRequest,
    MalformedResponse,
    DeadlineExceeded,
    Unavailable,
    Unknown,
    InvalidArgument,
    NotFound,
    NotAcceptable,
    AlreadyExists,
    PermissionDenied,
    ResourceExhausted,
    FailedPrecondition,
    Aborted,
    OutOfRange,
    Unimplemented,
    Internal,
    DataLoss,
    Unauthenticated,
    UnprocessableEntity,
    UpstreamServerError,
    UpstreamClientError,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Code::Canceled => "canceled",
            Code::MalformedRequest => "malformed_request",
            Code::MalformedResponse => "malformed_result",
            Code::DeadlineExceeded => "deadline_exceeded",
            Code::Unavailable => "unavailable",
            Code::Unknown => "unknown",
            Code::InvalidArgument => "invalid_argument",
            Code::NotFound => "not_found",
            Code::NotAcceptable => "not_acceptable",
            Code::AlreadyExists => "already_exists",
            Code::PermissionDenied => "permission_denied",
            Code::ResourceExhausted => "resource_exhausted",
            Code::FailedPrecondition => "failed_precondition",
            Code::Aborted => "aborted",
            Code::OutOfRange => "out_of_range",
            Code::Unimplemented => "unimplemented",
            Code::Internal => "internal",
            Code::DataLoss => "data_loss",
            Code::Unauthenticated => "unauthenticated",
            Code::UnprocessableEntity => "unprocessable_entity",
            Code::UpstreamServerError => "upstream_server_error",
            Code::UpstreamClientError => "upstream_client_error",
        }
    }

    /// Parse a wire code (empty or unrecognised = `Unknown`, as in psrpc).
    pub fn parse(s: &str) -> Code {
        const ALL: [Code; 22] = [
            Code::Canceled,
            Code::MalformedRequest,
            Code::MalformedResponse,
            Code::DeadlineExceeded,
            Code::Unavailable,
            Code::Unknown,
            Code::InvalidArgument,
            Code::NotFound,
            Code::NotAcceptable,
            Code::AlreadyExists,
            Code::PermissionDenied,
            Code::ResourceExhausted,
            Code::FailedPrecondition,
            Code::Aborted,
            Code::OutOfRange,
            Code::Unimplemented,
            Code::Internal,
            Code::DataLoss,
            Code::Unauthenticated,
            Code::UnprocessableEntity,
            Code::UpstreamServerError,
            Code::UpstreamClientError,
        ];
        ALL.into_iter().find(|c| c.as_str() == s).unwrap_or(Code::Unknown)
    }

    /// Twirp code (psrpc `ErrorCode.ToTwirp`).
    pub fn twirp(self) -> &'static str {
        match self {
            Code::Canceled => "canceled",
            Code::Unknown => "unknown",
            Code::InvalidArgument | Code::UpstreamClientError => "invalid_argument",
            Code::MalformedRequest | Code::MalformedResponse => "malformed",
            Code::DeadlineExceeded => "deadline_exceeded",
            Code::NotFound => "not_found",
            Code::AlreadyExists => "already_exists",
            Code::PermissionDenied => "permission_denied",
            Code::ResourceExhausted => "resource_exhausted",
            Code::FailedPrecondition => "failed_precondition",
            Code::Aborted => "aborted",
            Code::OutOfRange => "out_of_range",
            Code::Unimplemented => "unimplemented",
            Code::Internal | Code::UpstreamServerError => "internal",
            Code::Unavailable => "unavailable",
            Code::DataLoss => "dataloss",
            Code::Unauthenticated => "unauthenticated",
            Code::NotAcceptable | Code::UnprocessableEntity => "unknown",
        }
    }
}

/// A psrpc error (what a handler returns, or what a call failed with).
#[derive(Debug, Clone, thiserror::Error)]
#[error("{msg}")]
pub struct Error {
    pub code: Code,
    pub msg: String,
    /// `google.protobuf.Any` details (e.g. a SIP status)
    pub details: Vec<prost_types::Any>,
}

impl Error {
    pub fn new(code: Code, msg: impl Into<String>) -> Self {
        Self { code, msg: msg.into(), details: Vec::new() }
    }

    pub fn with_detail(mut self, d: prost_types::Any) -> Self {
        self.details.push(d);
        self
    }

    pub fn timed_out() -> Self {
        Self::new(Code::DeadlineExceeded, "request timed out")
    }

    pub fn no_response() -> Self {
        Self::new(Code::Unavailable, "no response from servers")
    }

    pub fn is_timeout_like(&self) -> bool {
        matches!(self.code, Code::DeadlineExceeded | Code::Unavailable)
    }
}

impl From<crabkit_redis::Error> for Error {
    fn from(e: crabkit_redis::Error) -> Self {
        Error::new(Code::Internal, e.to_string())
    }
}
