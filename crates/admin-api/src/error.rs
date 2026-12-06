//! API 錯誤：對外只回固定的錯誤代碼與訊息，內部細節只寫進記錄。

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

#[derive(Debug)]
pub enum ApiError {
    BadRequest(&'static str),
    BadRequestOwned(String),
    /// 未登入、Session 失效、帳密錯誤（不區分原因，避免洩漏帳號是否存在）
    Unauthorized(&'static str),
    Forbidden(&'static str),
    NotFound,
    Conflict(&'static str),
    TooMany,
    Internal(anyhow::Error),
}

pub type ApiResult<T> = Result<T, ApiError>;

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        if let ApiError::BadRequestOwned(m) = self {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": "bad_request", "message": m }))).into_response();
        }
        let (status, code, msg) = match self {
            ApiError::BadRequestOwned(_) => unreachable!(),
            ApiError::BadRequest(m) => (StatusCode::BAD_REQUEST, "bad_request", m),
            ApiError::Unauthorized(m) => (StatusCode::UNAUTHORIZED, "unauthorized", m),
            ApiError::Forbidden(m) => (StatusCode::FORBIDDEN, "forbidden", m),
            ApiError::NotFound => (StatusCode::NOT_FOUND, "not_found", "找不到"),
            ApiError::Conflict(m) => (StatusCode::CONFLICT, "conflict", m),
            ApiError::TooMany => (StatusCode::TOO_MANY_REQUESTS, "too_many_requests", "請稍後再試"),
            ApiError::Internal(e) => {
                tracing::error!(error = ?e, "內部錯誤");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal", "伺服器錯誤")
            }
        };
        (status, Json(json!({ "error": code, "message": msg }))).into_response()
    }
}

impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(e: E) -> Self {
        ApiError::Internal(e.into())
    }
}
