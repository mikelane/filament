//! Every D1 call. The Rust bindings for D1 are still alpha, so they stay in this one file.

use filament_core::places::{self, FindPlaces, PlaceRow};
use worker::{D1Type, Env, Result};

pub async fn find_places(env: &Env, filter: FindPlaces) -> Result<serde_json::Value> {
    let name = filter.name.as_deref().map(str::trim).filter(|name| !name.is_empty());
    let rows: Vec<PlaceRow> = env
        .d1("DB")?
        .prepare(places::FIND_PLACES_SQL)
        .bind_refs(&[
            name.map_or(D1Type::Null, D1Type::Text),
            filter.kind.map_or(D1Type::Null, |kind| D1Type::Text(kind.as_str())),
            D1Type::Integer(filter.beads_due.unwrap_or(false).into()),
        ])?
        .all()
        .await?
        .results()?;
    Ok(places::describe(rows)?)
}
