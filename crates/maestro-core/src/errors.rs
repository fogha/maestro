use serde::Serialize;

/// Stable error codes for all material failures in Maestro.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub enum ErrorCode {
    InvalidRequest,
    LimitExceeded,
    QueueFull,
    EngineUnavailable,
    EngineTimeout,
    EngineStreamParseError,
    EngineCancelUnsupported,
    FallbackExhausted,
    HeavyRequestRejected,
    TraceNotFound,
    Internal,
}

impl ErrorCode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::InvalidRequest => "INVALID_REQUEST",
            Self::LimitExceeded => "LIMIT_EXCEEDED",
            Self::QueueFull => "QUEUE_FULL",
            Self::EngineUnavailable => "ENGINE_UNAVAILABLE",
            Self::EngineTimeout => "ENGINE_TIMEOUT",
            Self::EngineStreamParseError => "ENGINE_STREAM_PARSE_ERROR",
            Self::EngineCancelUnsupported => "ENGINE_CANCEL_UNSUPPORTED",
            Self::FallbackExhausted => "FALLBACK_EXHAUSTED",
            Self::HeavyRequestRejected => "HEAVY_REQUEST_REJECTED",
            Self::TraceNotFound => "TRACE_NOT_FOUND",
            Self::Internal => "INTERNAL",
        }
    }

    pub fn http_status(&self) -> u16 {
        match self {
            Self::InvalidRequest | Self::LimitExceeded => 400,
            Self::TraceNotFound => 404,
            Self::QueueFull | Self::HeavyRequestRejected => 429,
            Self::Internal | Self::FallbackExhausted => 500,
            Self::EngineUnavailable
            | Self::EngineStreamParseError
            | Self::EngineCancelUnsupported => 503,
            Self::EngineTimeout => 504,
        }
    }

    pub fn default_hint(&self) -> &'static str {
        match self {
            Self::InvalidRequest => "Check request format and required fields.",
            Self::LimitExceeded => "Reduce prompt size or max_new_tokens.",
            Self::QueueFull => "Retry later or reduce concurrency.",
            Self::EngineUnavailable => "Check the engine daemon is running.",
            Self::EngineTimeout => "Try a shorter prompt or increase timeout.",
            Self::EngineStreamParseError => "This is an internal issue; please report it.",
            Self::EngineCancelUnsupported => "This engine does not support cancellation.",
            Self::FallbackExhausted => "All fallback attempts failed.",
            Self::HeavyRequestRejected => "System is under pressure; try a smaller request.",
            Self::TraceNotFound => "The trace ID was not found. Traces expire after a while.",
            Self::Internal => "An unexpected error occurred.",
        }
    }
}

impl std::fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Structured error body returned to clients.
#[derive(Debug, Clone, Serialize)]
pub struct MaestroError {
    pub code: String,
    pub message: String,
    pub hint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
}

impl MaestroError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code: code.as_str().to_string(),
            message: message.into(),
            hint: code.default_hint().to_string(),
            trace_id: None,
        }
    }

    pub fn with_trace_id(mut self, trace_id: impl Into<String>) -> Self {
        self.trace_id = Some(trace_id.into());
        self
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = hint.into();
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_code_roundtrip() {
        let code = ErrorCode::QueueFull;
        assert_eq!(code.as_str(), "QUEUE_FULL");
        assert_eq!(code.http_status(), 429);
    }

    #[test]
    fn maestro_error_serialization() {
        let err = MaestroError::new(ErrorCode::EngineUnavailable, "Ollama is not running")
            .with_trace_id("trc_123");
        let json = serde_json::to_value(&err).expect("serialization should succeed");
        assert_eq!(json["code"], "ENGINE_UNAVAILABLE");
        assert_eq!(json["trace_id"], "trc_123");
        assert!(!json["hint"].as_str().expect("hint is string").is_empty());
    }

    #[test]
    fn all_codes_have_hints() {
        let codes = [
            ErrorCode::InvalidRequest,
            ErrorCode::LimitExceeded,
            ErrorCode::QueueFull,
            ErrorCode::EngineUnavailable,
            ErrorCode::EngineTimeout,
            ErrorCode::EngineStreamParseError,
            ErrorCode::EngineCancelUnsupported,
            ErrorCode::FallbackExhausted,
            ErrorCode::HeavyRequestRejected,
            ErrorCode::TraceNotFound,
            ErrorCode::Internal,
        ];
        for code in codes {
            assert!(
                !code.default_hint().is_empty(),
                "{} has no default hint",
                code.as_str()
            );
        }
    }
}
