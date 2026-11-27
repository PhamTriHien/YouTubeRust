use thiserror::Error;

pub type Result<T> = std::result::Result<T, YtError>;

fn format_reqwest_error(err: &reqwest::Error) -> String {
    let mut cur: &dyn std::error::Error = err;
    let mut deepest = None;
    while let Some(src) = cur.source() {
        deepest = Some(src.to_string());
        cur = src;
    }
    match deepest {
        Some(cause) if !cause.is_empty() => format!("{err} ({cause})"),
        _ => err.to_string(),
    }
}

#[derive(Debug, Error)]
pub enum YtError {
    #[error("network request failed: {}", format_reqwest_error(.0))]
    Http(#[from] reqwest::Error),

    #[error("HTTP {status} from {url}: {body}")]
    HttpStatus {
        status: u16,
        url: String,
        body: String,
    },

    #[error("JSON parse error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("invalid proxy URL `{0}`: {1}")]
    InvalidProxy(String, String),

    #[error("playability error ({client}): {reason}")]
    Playability { client: &'static str, reason: String },

    #[error("no playable streams found for `{video_id}`: {details}")]
    StreamUnavailable { video_id: String, details: String },

    #[error("unexpected API response: {0}")]
    UnexpectedResponse(String),

    #[error("API error: {0}")]
    Api(String),

    #[error("operation cancelled or timed out")]
    Timeout,

    #[error("authentication required: {0}")]
    AuthRequired(String),

    #[error("authentication failed: {0}")]
    AuthFailed(String),
}
