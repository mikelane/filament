//! What the write tools share: a picture of the database to plan against, and the statements a plan runs.

use serde::Deserialize;
use serde_json::Value;

use crate::places::PlaceKind;

#[derive(Debug, Clone, PartialEq)]
pub enum Param {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
}

impl From<i64> for Param {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}
impl From<f64> for Param {
    fn from(value: f64) -> Self {
        Self::Real(value)
    }
}
impl From<&str> for Param {
    fn from(value: &str) -> Self {
        Self::Text(value.to_owned())
    }
}
impl From<String> for Param {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}
impl<T: Into<Param>> From<Option<T>> for Param {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::Null, Into::into)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Statement {
    pub sql: &'static str,
    pub params: Vec<Param>,
}

/// Everything one write call will do. It is saved in a single batch, or not at all.
#[derive(Debug)]
pub struct Plan {
    pub statements: Vec<Statement>,
    pub result: Value,
}

/// Saved in the same batch as a call's changes. Its primary key stops a repeat from running twice.
pub const SAVE_OPERATION_SQL: &str = "INSERT INTO operations (key, tool, request, result, at) VALUES (?1, ?2, ?3, ?4, ?5)";
pub const FIND_OPERATION_SQL: &str = "SELECT tool, request, result FROM operations WHERE key = ?1";

#[derive(Debug, Deserialize)]
pub struct Operation {
    pub tool: String,
    pub request: String,
    pub result: String,
}

impl Operation {
    /// The first call's result, if this really is the same call.
    pub fn replay(&self, tool: &str, request: &str) -> Result<Value, String> {
        if self.tool != tool || self.request != request {
            return Err("That key was already used for a different request. Nothing was saved. Use a new key.".into());
        }
        let mut result: Value = serde_json::from_str(&self.result).map_err(|error| error.to_string())?;
        result["repeat"] = true.into();
        Ok(result)
    }
}

pub const SNAPSHOT_SQL: [&str; 4] = [
    "SELECT id, brand, line, material, color, diameter_mm FROM filaments ORDER BY id",
    "SELECT id, name, empty_g, empty_low_g, empty_high_g FROM spool_types ORDER BY id",
    "SELECT p.id, p.name, p.kind, p.capacity, p.retired_at IS NOT NULL AS retired,
       COALESCE((SELECT s.beads_due <= date('now') FROM place_status s WHERE s.place_id = p.id), 0) AS beads_overdue
     FROM places p ORDER BY p.id",
    "SELECT id, filament_id, place_id, slot, home_id, lot, finished_at IS NOT NULL AS finished FROM spools ORDER BY id",
];

#[derive(Debug, Clone, Deserialize)]
pub struct Filament {
    pub id: i64,
    pub brand: String,
    pub line: String,
    pub material: String,
    pub color: String,
    pub diameter_mm: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SpoolType {
    pub id: i64,
    pub name: String,
    pub empty_g: Option<f64>,
    pub empty_low_g: Option<f64>,
    pub empty_high_g: Option<f64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Place {
    pub id: i64,
    pub name: String,
    pub kind: PlaceKind,
    pub capacity: Option<i64>,
    pub retired: i64,
    pub beads_overdue: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Spool {
    pub id: i64,
    pub filament_id: i64,
    pub place_id: Option<i64>,
    pub slot: Option<String>,
    pub home_id: Option<i64>,
    pub lot: Option<String>,
    pub finished: i64,
}

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub filaments: Vec<Filament>,
    pub types: Vec<SpoolType>,
    pub places: Vec<Place>,
    pub spools: Vec<Spool>,
}

impl Snapshot {
    pub fn active(&self) -> impl Iterator<Item = &Spool> {
        self.spools.iter().filter(|spool| spool.finished == 0)
    }

    /// Finds a place in use by its exact name. Unknown names list what exists, which catches typos.
    pub fn place(&self, name: &str) -> Result<&Place, String> {
        let name = name.trim();
        match self.places.iter().find(|place| place.name.eq_ignore_ascii_case(name)) {
            Some(place) if place.retired == 0 => Ok(place),
            Some(place) => Err(format!("{} is retired", place.name)),
            None => {
                let known: Vec<_> = self
                    .places
                    .iter()
                    .filter(|place| place.retired == 0)
                    .map(|place| place.name.as_str())
                    .collect();
                Err(format!(
                    "There is no place called \"{name}\". Known places: {}",
                    known.join(", ")
                ))
            }
        }
    }
}

pub fn next_id(ids: impl Iterator<Item = i64>) -> i64 {
    ids.max().unwrap_or(0) + 1
}

/// Turns a failed batch into something Claude can act on. `None` means it's a fault, not a refusal.
pub fn refusal(error: &str) -> Option<String> {
    const RULES: [(&str, &str); 7] = [
        ("place is full", "That place is full"),
        ("place is retired", "That place is retired"),
        ("more spools here than that", "That place already holds more spools than that"),
        (
            "spools are still here",
            "Spools are still there, so it can't be retired. Move them first",
        ),
        (
            "lighter than the empty spool",
            "The scale weight is lighter than the empty spool",
        ),
        (
            "UNIQUE constraint failed",
            "The inventory changed while this was being saved. Try again with the same key",
        ),
        ("CHECK constraint failed", "The database refused one of the values"),
    ];
    RULES
        .iter()
        .find(|(rule, _)| error.contains(rule))
        .map(|(_, message)| format!("{message}. Nothing was saved."))
}

/// Trims text and treats blank as missing.
pub fn text(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|value| !value.is_empty())
}

pub fn required<'a>(value: &'a str, field: &str) -> Result<&'a str, String> {
    let value = value.trim();
    if value.is_empty() {
        Err(format!("{field} can't be blank"))
    } else {
        Ok(value)
    }
}

pub fn positive(value: Option<f64>, field: &str) -> Result<(), String> {
    match value {
        Some(value) if !(value.is_finite() && value > 0.0) => Err(format!("{field} must be more than 0")),
        _ => Ok(()),
    }
}

pub fn round(grams: f64) -> f64 {
    (grams * 10.0).round() / 10.0
}
