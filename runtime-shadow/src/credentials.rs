#[path = "throttle.rs"]
pub(crate) mod throttle;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    routing::post,
};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use ring::hmac;
use serde::{Deserialize, Serialize};
use serde_json::Number;
use std::{env, error::Error, sync::Arc};
use subtle::ConstantTimeEq;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SessionClaims {
    data: String,
    iat: i64,
    exp: Number,
}

async fn issue(
    State(key): State<Arc<EncodingKey>>,
    Json(claims): Json<SessionClaims>,
) -> Result<String, StatusCode> {
    if !(50..=100).contains(&claims.data.len())
        || !claims
            .data
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    encode(&Header::new(Algorithm::HS384), &claims, &key)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

#[derive(Deserialize)]
struct Otp {
    code: String,
    key: Vec<u8>,
    counter: u64,
}

pub(crate) fn valid_code(code: &str, key: &[u8], counter: u64) -> bool {
    if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }

    // The otplib preset uses the current 30-second slot and a six-digit SHA-1 HOTP.
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, key);
    let tag = hmac::sign(&key, &counter.to_be_bytes());
    let digest = tag.as_ref();
    let offset = (digest[digest.len() - 1] & 15) as usize;
    let truncated =
        u32::from_be_bytes(digest[offset..offset + 4].try_into().unwrap()) & 0x7fff_ffff;
    let expected = format!("{:06}", truncated % 1_000_000);
    bool::from(expected.as_bytes().ct_eq(code.as_bytes()))
}

async fn verify(Json(input): Json<Otp>) -> StatusCode {
    if valid_code(&input.code, &input.key, input.counter) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::UNAUTHORIZED
    }
}

#[derive(Deserialize)]
struct Revocation {
    target: String,
    legacy: Option<String>,
    sessions: Vec<Option<String>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Selection {
    clear_legacy: bool,
    remove: Vec<usize>,
}

// The caller holds the account writer queue and applies the selected positions to its
// original snapshot, preserving all session metadata and fields from newer versions.
async fn revoke(Json(input): Json<Revocation>) -> Json<Selection> {
    let target = Some(input.target.as_str());
    let remove = input
        .sessions
        .iter()
        .enumerate()
        .filter_map(|(i, token)| (token.as_deref() == target).then_some(i))
        .collect();
    Json(Selection {
        clear_legacy: input.legacy.as_deref() == target,
        remove,
    })
}

// Merged only into the private Unix socket. The HTTP listener has no signing route.
pub(super) fn router() -> Result<Router, Box<dyn Error>> {
    let secret = env::var("JWT_SECRET")?;
    let key = Arc::new(EncodingKey::from_secret(secret.as_bytes()));
    Ok(Router::new()
        .route("/panel/v1/session/issue", post(issue))
        .route("/panel/v1/session/revoke", post(revoke))
        .route("/panel/v1/totp/check", post(verify))
        .with_state(key)
        .merge(throttle::router())
        .layer(DefaultBodyLimit::max(32 * 1024)))
}
