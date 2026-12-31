use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use filament_core::auth::{AuthError, Jwk, Jwks, verify};
use rsa::{Pkcs1v15Sign, RsaPrivateKey, sha2::Digest, sha2::Sha256, traits::PublicKeyParts};
use serde_json::{Value, json};
use std::sync::LazyLock;

const ISS: &str = "https://team.example.com";
const AUD: &str = "this-app";
const NOW: u64 = 1_800_000_000;

static KEY: LazyLock<RsaPrivateKey> = LazyLock::new(|| RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap());
static OTHER_KEY: LazyLock<RsaPrivateKey> = LazyLock::new(|| RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap());

fn jwks() -> Jwks {
    let part = |n: &rsa::BigUint| B64.encode(n.to_bytes_be());
    Jwks {
        keys: vec![Jwk {
            kid: "k1".into(),
            kty: "RSA".into(),
            n: part(KEY.n()),
            e: part(KEY.e()),
        }],
    }
}

fn token(key: &RsaPrivateKey, header: Value, claims: Value) -> String {
    let signed = format!("{}.{}", B64.encode(header.to_string()), B64.encode(claims.to_string()));
    let signature = key
        .sign(Pkcs1v15Sign::new::<Sha256>(), &Sha256::digest(signed.as_bytes()))
        .unwrap();
    format!("{signed}.{}", B64.encode(signature))
}

fn header() -> Value {
    json!({ "alg": "RS256", "kid": "k1", "typ": "JWT" })
}

fn claims() -> Value {
    json!({ "iss": ISS, "aud": [AUD], "exp": NOW + 60, "nbf": NOW - 60, "email": "me@example.com" })
}

fn with(mut value: Value, field: &str, new: Value) -> Value {
    value[field] = new;
    value
}

fn check(token: &str) -> Result<String, AuthError> {
    verify(token, &jwks(), ISS, AUD, NOW)
}

#[test]
fn accepts_a_valid_token() {
    assert_eq!(check(&token(&KEY, header(), claims())), Ok("me@example.com".into()));
    assert!(check(&token(&KEY, header(), with(claims(), "aud", json!(AUD)))).is_ok());
}

#[test]
fn refuses_bad_claims() {
    for (field, value, expected) in [
        ("iss", json!("https://evil.example.com"), AuthError::WrongIssuer),
        ("aud", json!(["another-app"]), AuthError::WrongAudience),
        ("exp", json!(NOW - 31), AuthError::Expired),
        ("nbf", json!(NOW + 31), AuthError::NotYetValid),
        ("email", json!(""), AuthError::NoUser),
    ] {
        assert_eq!(
            check(&token(&KEY, header(), with(claims(), field, value))),
            Err(expected),
            "{field}"
        );
    }
}

#[test]
fn refuses_forged_tokens() {
    assert_eq!(check(&token(&OTHER_KEY, header(), claims())), Err(AuthError::BadSignature));
    assert_eq!(
        check(&token(&KEY, with(header(), "alg", json!("none")), claims())),
        Err(AuthError::WrongAlgorithm)
    );
    assert_eq!(
        check(&token(&KEY, with(header(), "alg", json!("HS256")), claims())),
        Err(AuthError::WrongAlgorithm)
    );
    assert_eq!(
        check(&token(&KEY, with(header(), "kid", json!("k2")), claims())),
        Err(AuthError::UnknownKey)
    );

    let good = token(&KEY, header(), claims());
    let parts: Vec<_> = good.split('.').collect();
    let swapped = B64.encode(with(claims(), "email", json!("evil@example.com")).to_string());
    assert_eq!(
        check(&format!("{}.{swapped}.{}", parts[0], parts[2])),
        Err(AuthError::BadSignature)
    );
    assert_eq!(check(&format!("{}.{}.", parts[0], parts[1])), Err(AuthError::BadSignature));
}

#[test]
fn refuses_nonsense() {
    for text in ["", "a", "a.b", "a.b.c", "a.b.c.d", "..", "💥.💥.💥"] {
        assert_eq!(check(text), Err(AuthError::Malformed), "{text:?}");
    }
}
