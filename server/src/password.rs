use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    routing::post,
};
use scrypt::{Params, scrypt};
use serde::Deserialize;
use std::sync::Arc;
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;

#[derive(Deserialize)]
struct Credential {
    password: String,
    stored: String,
}

pub(crate) fn matches(password: &str, stored: &str) -> bool {
    let password = password.as_bytes();
    let Some((salt, hash)) = hash_parts(stored) else {
        return bool::from(password.ct_eq(stored.as_bytes()));
    };
    // Node passes the hexadecimal salt as UTF-8 and uses crypto.scrypt defaults.
    let params = Params::new(14, 8, 1, 64).expect("fixed scrypt parameters");
    let mut key = [0u8; 64];
    scrypt(password, salt.as_bytes(), &params, &mut key).expect("fixed output size");
    let mut expected = [0u8; 64];
    for (i, byte) in expected.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hash[2 * i..2 * i + 2], 16).expect("validated hex");
    }
    bool::from(key.ct_eq(&expected))
}

async fn verify(State(slots): State<Arc<Semaphore>>, Json(input): Json<Credential>) -> StatusCode {
    let Ok(slot) = slots.try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE;
    };
    match tokio::task::spawn_blocking(move || {
        let _slot = slot;
        matches(&input.password, &input.stored)
    })
    .await
    {
        Ok(true) => StatusCode::NO_CONTENT,
        Ok(false) => StatusCode::UNAUTHORIZED,
        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

// Only mounted on the authenticated panel's private Unix listener. The calling
// Node mutation owns this account snapshot for the duration of the operation.
pub(super) fn router() -> Router {
    Router::new()
        .route("/panel/v1/password/check", post(verify))
        .layer(DefaultBodyLimit::max(32 * 1024))
        .with_state(Arc::new(Semaphore::new(1)))
}

fn hash_parts(stored: &str) -> Option<(&str, &str)> {
    let hash = stored
        .strip_prefix("scrypt$")
        .and_then(|s| s.split_once('$'));
    let lowercase_hex = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    hash.filter(|(s, h)| s.len() == 32 && h.len() == 128 && lowercase_hex(s) && lowercase_hex(h))
}

pub(crate) fn is_hash(stored: &str) -> bool {
    hash_parts(stored).is_some()
}
