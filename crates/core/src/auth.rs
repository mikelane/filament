//! Checks the signed assertion Cloudflare Access adds to every request it lets through.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rsa::{BigUint, Pkcs1v15Sign, RsaPublicKey, sha2::Digest, sha2::Sha256};
use serde::Deserialize;

/// Allowed clock difference between Access and this Worker.
const LEEWAY_S: u64 = 30;

#[derive(Debug, Clone, Deserialize)]
pub struct Jwks {
    pub keys: Vec<Jwk>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Jwk {
    pub kid: String,
    #[serde(default)]
    pub kty: String,
    #[serde(default)]
    pub n: String,
    #[serde(default)]
    pub e: String,
}

#[derive(Deserialize)]
struct Header {
    alg: String,
    kid: String,
}

#[derive(Deserialize)]
struct Claims {
    iss: String,
    aud: Audience,
    exp: u64,
    #[serde(default)]
    nbf: u64,
    #[serde(default)]
    email: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    Many(Vec<String>),
}

impl Audience {
    fn contains(&self, wanted: &str) -> bool {
        match self {
            Self::One(aud) => aud == wanted,
            Self::Many(auds) => auds.iter().any(|aud| aud == wanted),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum AuthError {
    Malformed,
    WrongAlgorithm,
    /// The signing key isn't in the set. Access rotates keys, so fetch the set again once.
    UnknownKey,
    BadSignature,
    WrongIssuer,
    WrongAudience,
    Expired,
    NotYetValid,
    NoUser,
}

/// Returns the signed-in email, or why the token is refused.
pub fn verify(token: &str, jwks: &Jwks, issuer: &str, audience: &str, now_s: u64) -> Result<String, AuthError> {
    let mut parts = token.split('.');
    let (Some(header), Some(claims), Some(signature), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err(AuthError::Malformed);
    };

    let head: Header = decode(header)?;
    if head.alg != "RS256" {
        return Err(AuthError::WrongAlgorithm);
    }
    let jwk = jwks
        .keys
        .iter()
        .find(|key| key.kid == head.kid && key.kty == "RSA")
        .ok_or(AuthError::UnknownKey)?;

    let key = RsaPublicKey::new(
        BigUint::from_bytes_be(&bytes(&jwk.n)?),
        BigUint::from_bytes_be(&bytes(&jwk.e)?),
    )
    .map_err(|_| AuthError::Malformed)?;
    let digest = Sha256::digest(&token.as_bytes()[..header.len() + 1 + claims.len()]);
    key.verify(Pkcs1v15Sign::new::<Sha256>(), &digest, &bytes(signature)?)
        .map_err(|_| AuthError::BadSignature)?;

    // Nothing in the claims is read before the signature has been checked.
    let claims: Claims = decode(claims)?;
    if claims.iss != issuer {
        return Err(AuthError::WrongIssuer);
    }
    if !claims.aud.contains(audience) {
        return Err(AuthError::WrongAudience);
    }
    if now_s >= claims.exp.saturating_add(LEEWAY_S) {
        return Err(AuthError::Expired);
    }
    if claims.nbf > now_s.saturating_add(LEEWAY_S) {
        return Err(AuthError::NotYetValid);
    }
    claims.email.filter(|email| !email.is_empty()).ok_or(AuthError::NoUser)
}

fn bytes(part: &str) -> Result<Vec<u8>, AuthError> {
    URL_SAFE_NO_PAD.decode(part).map_err(|_| AuthError::Malformed)
}

fn decode<T: for<'de> Deserialize<'de>>(part: &str) -> Result<T, AuthError> {
    serde_json::from_slice(&bytes(part)?).map_err(|_| AuthError::Malformed)
}
