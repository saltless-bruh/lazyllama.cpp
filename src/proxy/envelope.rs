//! Error-envelope extractors and helpers: rejections carry the request id and the error model
//! instead of axum's plain-text bodies (extracted from `control_api` in T2.3).
use axum::{
    Json,
    extract::{
        FromRequest, FromRequestParts, Query, Request,
        rejection::{JsonRejection, QueryRejection},
    },
    http::StatusCode,
};

use super::streaming::RequestId;
use crate::error::{ApiError, ErrorCode};
use crate::model::oracle::OomInfo;

/// 507 `ORACLE_REJECTED` with the numbers that caused it in `details` (REQ-ERR-001).
pub(super) fn oracle_rejected(msg: String, i: &OomInfo) -> ApiError {
    ApiError::new(ErrorCode::OracleRejected, msg).details(serde_json::json!({
        "need_vram_gb": i.need_vram_gb,
        "total_vram_gb": i.total_vram_gb,
        "need_ram_gb": i.need_ram_gb,
        "total_ram_gb": i.total_ram_gb,
    }))
}

/// `Json<T>` whose rejections are error envelopes carrying the request id, instead of axum's
/// plain-text 400/413/415/422 (REQ-ERR-001/AC1, REQ-PRX-009/AC2).
pub(super) struct EnvelopeJson<T>(pub(super) T);
impl<S: Send + Sync, T: serde::de::DeserializeOwned> FromRequest<S> for EnvelopeJson<T> {
    type Rejection = ApiError;
    async fn from_request(req: Request, state: &S) -> Result<Self, ApiError> {
        let rid = req.extensions().get::<RequestId>().map(|r| r.0.clone());
        Json::<T>::from_request(req, state)
            .await
            .map(|Json(v)| Self(v))
            .map_err(|rej| with_request_id(json_rejection(&rej), rid))
    }
}
fn json_rejection(rej: &JsonRejection) -> ApiError {
    let code = if rej.status() == StatusCode::PAYLOAD_TOO_LARGE {
        ErrorCode::PayloadTooLarge
    } else {
        ErrorCode::RequestInvalid
    };
    ApiError::new(code, rej.body_text())
}

/// `Query<T>` with the same envelope rejection.
pub(super) struct EnvelopeQuery<T>(pub(super) T);
impl<S: Send + Sync, T: serde::de::DeserializeOwned> FromRequestParts<S> for EnvelopeQuery<T> {
    type Rejection = ApiError;
    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &S,
    ) -> Result<Self, ApiError> {
        let rid = parts.extensions.get::<RequestId>().map(|r| r.0.clone());
        Query::<T>::from_request_parts(parts, state)
            .await
            .map(|Query(v)| Self(v))
            .map_err(|rej: QueryRejection| {
                with_request_id(
                    ApiError::new(ErrorCode::RequestInvalid, rej.body_text()),
                    rid,
                )
            })
    }
}
fn with_request_id(e: ApiError, rid: Option<String>) -> ApiError {
    match rid {
        Some(id) => e.request_id(id),
        None => e,
    }
}
