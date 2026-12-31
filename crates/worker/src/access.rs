//! Fetches Cloudflare Access signing keys and checks each request's assertion.

use std::cell::RefCell;

use filament_core::auth::{self, AuthError, Jwks};
use worker::{Date, Env, Fetch, Headers};

thread_local! {
    /// Public keys, kept while this Worker instance lives. Fetched again when a token names a new one.
    static KEYS: RefCell<Option<Jwks>> = const { RefCell::new(None) };
}

pub async fn check(headers: &Headers, env: &Env) -> Result<(), String> {
    let setting = |name: &str| {
        env.var(name)
            .map(|value| value.to_string())
            .ok()
            .filter(|value| !value.is_empty())
            .ok_or(format!("{name} is not set"))
    };
    let issuer = setting("ACCESS_ISSUER")?;
    let audience = setting("ACCESS_AUD")?;
    let token = headers
        .get("Cf-Access-Jwt-Assertion")
        .ok()
        .flatten()
        .ok_or("no Access assertion")?;
    let now_s = Date::now().as_millis() / 1000;
    let verify = |keys: &Jwks| auth::verify(&token, keys, &issuer, &audience, now_s);

    let known = KEYS.with_borrow(|keys| keys.as_ref().map(&verify));
    let result = match known {
        Some(result) if result != Err(AuthError::UnknownKey) => result,
        _ => {
            let keys = fetch_keys(&issuer).await.map_err(|error| format!("signing keys: {error}"))?;
            let result = verify(&keys);
            KEYS.set(Some(keys));
            result
        }
    };
    result.map(|_email| ()).map_err(|error| format!("{error:?}"))
}

async fn fetch_keys(issuer: &str) -> worker::Result<Jwks> {
    let url = format!("{issuer}/cdn-cgi/access/certs").parse()?;
    let mut response = Fetch::Url(url).send().await?;
    if response.status_code() != 200 {
        return Err(format!("HTTP {}", response.status_code()).into());
    }
    response.json().await
}
