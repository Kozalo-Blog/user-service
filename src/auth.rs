//! Authentication of services by their tokens (see #24).
//!
//! A service receives its token from `registerService` and sends it with every call
//! as `authorization: Bearer <token>`. Only the SHA-256 hash of the token is stored.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use derive_more::Display;
use sha2::{Digest, Sha256};
use thiserror::Error;
use crate::dto::ServiceIdentity;
use crate::dto::error::TypeConversionError;
use crate::env::get_value_or_default;
use crate::repo::error::RepoError;
use crate::repo::services::{Services, TokenHash};

pub const AUTHORIZATION_HEADER: &str = "authorization";
const BEARER_PREFIX: &str = "Bearer ";

#[derive(Debug, Copy, Clone)]
pub struct AuthConfig {
    /// When unset, calls without a token are still served (and counted as anonymous), but a wrong token is always rejected.
    // TODO(#24 cleanup): remove the flag once every consumer sends its token
    pub required: bool,
}

impl AuthConfig {
    pub fn from_env() -> Self {
        Self { required: get_value_or_default("AUTH_REQUIRED", false) }
    }
}

#[derive(Debug, Display, Error)]
pub enum AuthError {
    #[display("the service token is missing")]
    MissingToken,
    #[display("the authorization header must look like 'Bearer <token>'")]
    MalformedHeader,
    #[display("the service token is invalid")]
    InvalidToken,
    #[display("couldn't check the service token: {_0}")]
    Internal(RepoError<TypeConversionError>),
}

impl AuthError {
    /// A short label for metrics.
    pub fn reason(&self) -> &'static str {
        match self {
            AuthError::MissingToken => "missing",
            AuthError::MalformedHeader => "malformed",
            AuthError::InvalidToken => "invalid",
            AuthError::Internal(_) => "internal",
        }
    }
}

/// Identifies the calling service by the value of its `authorization` header.
/// Returns `None` only for a call without a token while [`AuthConfig::required`] is off.
pub async fn authenticate<S: Services>(services: &S, config: AuthConfig, header: Option<&str>) -> Result<Option<ServiceIdentity>, AuthError> {
    let Some(header) = header else {
        return if config.required {
            Err(AuthError::MissingToken)
        } else {
            tracing::warn!("Anonymous call without a service token");
            Ok(None)
        };
    };
    let token = header.strip_prefix(BEARER_PREFIX)
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .ok_or(AuthError::MalformedHeader)?;
    services.find_by_token_hash(&hash_token(token)).await
        .map_err(AuthError::Internal)?
        .inspect(|identity| tracing::debug!(service = %identity.name, "Service authenticated"))
        .map(Some)
        .ok_or(AuthError::InvalidToken)
}

/// A new random token and its hash to store.
pub fn generate_token() -> (String, TokenHash) {
    let bytes: [u8; 32] = rand::random();
    let token = URL_SAFE_NO_PAD.encode(bytes);
    let hash = hash_token(&token);
    (token, hash)
}

pub fn hash_token(token: &str) -> TokenHash {
    Sha256::digest(token.as_bytes()).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_unique_and_match_their_hashes() {
        let (token1, hash1) = generate_token();
        let (token2, _) = generate_token();
        assert_ne!(token1, token2);
        assert_eq!(hash_token(&token1), hash1);
        assert_eq!(token1.len(), 43);
    }
}
