use reqwest::StatusCode;
use serde::Deserialize;
use thiserror::Error;

/// Structured errors returned by the BoxFab CLI.
#[derive(Debug, Error)]
pub enum BoxFabError {
    #[error("configuration error: {0}")]
    Config(String),

    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    #[error("authentication required: {0}")]
    Auth(String),

    #[error("forbidden: {0}")]
    Forbidden(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("validation error: {0}")]
    Validation(String),

    #[error("rate limited: {0}")]
    RateLimited(String),

    #[error("service unavailable: {0}")]
    ServiceUnavailable(String),

    #[error("API error ({status}): {message}")]
    Api {
        status: u16,
        code: Option<String>,
        message: String,
    },

    #[error("network error: {0}")]
    Transport(String),

    #[error("response decode error: {0}")]
    Decode(String),

    #[error("template build `{build_id}` failed: {message}")]
    BuildFailed { build_id: String, message: String },

    #[error("terminal error: {0}")]
    Terminal(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Propagates a non-zero exit code from `sandbox exec` or `sandbox shell` without an extra error banner.
    #[error("process exited with status {0}")]
    ProcessExit(i32),
}

impl BoxFabError {
    /// Returns the process exit code associated with this error.
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::ProcessExit(code) => *code,
            Self::InvalidArgument(_) | Self::Validation(_) => 2,
            Self::Auth(_) => 3,
            Self::NotFound(_) => 4,
            _ => 1,
        }
    }

    /// Returns `true` when the error is strictly a propagated remote process exit code.
    pub fn is_process_exit(&self) -> bool {
        matches!(self, Self::ProcessExit(_))
    }

    /// Parses either the rack data-plane error envelope (`{"code":404,"error":"...","message":"..."}`)
    /// or the control-plane error envelope (`{"error":{"code":"...","message":"..."}}`).
    pub fn from_http(status: StatusCode, body: &str) -> Self {
        let (code, message) = parse_error_body(status, body);
        match status {
            StatusCode::UNAUTHORIZED => Self::Auth(message),
            StatusCode::FORBIDDEN => Self::Forbidden(message),
            StatusCode::NOT_FOUND => Self::NotFound(message),
            StatusCode::CONFLICT => Self::Conflict(message),
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => Self::Validation(message),
            StatusCode::TOO_MANY_REQUESTS => Self::RateLimited(message),
            StatusCode::SERVICE_UNAVAILABLE => Self::ServiceUnavailable(message),
            _ => Self::Api {
                status: status.as_u16(),
                code,
                message,
            },
        }
    }
}

#[derive(Debug, Deserialize)]
struct ControlErrorEnvelope {
    error: ControlErrorInner,
}

#[derive(Debug, Deserialize)]
struct ControlErrorInner {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RackErrorEnvelope {
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

fn parse_error_body(status: StatusCode, body: &str) -> (Option<String>, String) {
    let fallback = || {
        let trimmed = body.trim();
        if trimmed.is_empty() {
            status
                .canonical_reason()
                .unwrap_or("HTTP request failed")
                .to_owned()
        } else {
            truncate_chars(trimmed, 400)
        }
    };

    if let Ok(env) = serde_json::from_str::<ControlErrorEnvelope>(body) {
        let msg = env
            .error
            .message
            .filter(|m| !m.trim().is_empty())
            .or_else(|| env.error.code.clone())
            .unwrap_or_else(fallback);
        return (env.error.code, msg);
    }

    if let Ok(env) = serde_json::from_str::<RackErrorEnvelope>(body) {
        let msg = env
            .message
            .filter(|m| !m.trim().is_empty())
            .or_else(|| env.error.clone())
            .unwrap_or_else(fallback);
        return (env.error, msg);
    }

    (None, fallback())
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    let mut chars = input.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}...")
    } else {
        head
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_control_plane_error_envelope() {
        let err = BoxFabError::from_http(
            StatusCode::UNPROCESSABLE_ENTITY,
            r#"{"error":{"code":"validation_error","message":"month must be YYYY-MM"}}"#,
        );
        assert!(matches!(err, BoxFabError::Validation(ref m) if m == "month must be YYYY-MM"));
    }

    #[test]
    fn parses_rack_data_plane_error_envelope() {
        let err = BoxFabError::from_http(
            StatusCode::NOT_FOUND,
            r#"{"code":404,"error":"not_found","message":"sandbox sb-123 not found"}"#,
        );
        assert!(matches!(err, BoxFabError::NotFound(ref m) if m == "sandbox sb-123 not found"));
    }
}
