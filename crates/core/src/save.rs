//! The `save_places` tool: adds or changes places, and records bead changes and humidity.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::places::PlaceKind;
use crate::store::{Place, Plan, Snapshot, Statement, next_id, required, text};
use crate::time;

const MAX_ITEMS: usize = 50;

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SavePlaces {
    #[serde(default, skip_serializing)]
    pub key: Option<String>,
    #[serde(default, skip_serializing)]
    pub dry_run: bool,
    #[serde(default)]
    pub places: Vec<SavePlace>,
    #[serde(default)]
    pub events: Vec<PlaceEvent>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SavePlace {
    pub name: String,
    #[serde(default)]
    pub new_name: Option<String>,
    #[serde(default)]
    pub kind: Option<PlaceKind>,
    #[serde(default)]
    pub capacity: Option<i64>,
    #[serde(default)]
    pub beads: Option<String>,
    #[serde(default)]
    pub beads_g: Option<i64>,
    #[serde(default)]
    pub beads_days: Option<i64>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub retired: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    BeadsChanged,
    Humidity,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PlaceEvent {
    pub place: String,
    pub kind: EventKind,
    #[serde(default)]
    pub rh_pct: Option<f64>,
    #[serde(default)]
    pub at: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

const INSERT_SQL: &str =
    "INSERT INTO places (id, name, kind, capacity, beads, beads_g, beads_days, notes) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)";
/// A field left out keeps its value.
const UPDATE_SQL: &str = "UPDATE places SET name = COALESCE(?2, name), capacity = COALESCE(?3, capacity), beads = COALESCE(?4, beads), beads_g = COALESCE(?5, beads_g), beads_days = COALESCE(?6, beads_days), notes = COALESCE(?7, notes) WHERE id = ?1";
const RETIRE_SQL: &str = "UPDATE places SET retired_at = ?2 WHERE id = ?1";
const EVENT_SQL: &str = "INSERT INTO place_events (place_id, kind, rh_pct, note, at) VALUES (?1, ?2, ?3, ?4, ?5)";

pub fn plan(request: &SavePlaces, mut stock: Snapshot, now: DateTime<Utc>) -> Result<Plan, String> {
    let count = request.places.len() + request.events.len();
    if count == 0 || count > MAX_ITEMS {
        return Err(format!("Send 1 to {MAX_ITEMS} places and events at a time"));
    }
    let mut statements = Vec::new();
    let mut added = Vec::new();
    let mut changed = Vec::new();
    let mut recorded = Vec::new();

    for place in &request.places {
        let name = required(&place.name, "A place's name")?;
        for (field, value) in [
            ("capacity", place.capacity),
            ("beads_g", place.beads_g),
            ("beads_days", place.beads_days),
        ] {
            if value.is_some_and(|value| value < 1) {
                return Err(format!("{name}: {field} must be at least 1"));
            }
        }
        match (
            stock.places.iter().position(|known| known.name.eq_ignore_ascii_case(name)),
            place.kind,
        ) {
            (Some(index), kind) => changed.push(change(place, index, kind, &mut stock, &mut statements, now)?),
            (None, Some(kind)) => added.push(insert(place, name, kind, &mut stock, &mut statements)?),
            (None, None) => {
                let problem = stock.place(name).err().unwrap_or_default();
                return Err(format!("{problem}. To add a new place, include its kind."));
            }
        }
    }
    for event in &request.events {
        let place = stock.place(&event.place)?;
        let at = time::parse(text(&event.at), now, "at")?;
        let kind = match (event.kind, event.rh_pct) {
            (EventKind::BeadsChanged, None) => "beads_changed",
            (EventKind::Humidity, Some(rh)) if (0.0..=100.0).contains(&rh) => "humidity",
            (EventKind::BeadsChanged, Some(_)) => return Err(format!("{}: rh_pct goes with a humidity event", place.name)),
            (EventKind::Humidity, _) => return Err(format!("{}: humidity needs rh_pct from 0 to 100", place.name)),
        };
        recorded.push(json!({ "place": place.name, "kind": kind, "at": at }));
        statements.push(Statement {
            sql: EVENT_SQL,
            params: vec![
                place.id.into(),
                kind.into(),
                event.rh_pct.into(),
                text(&event.note).into(),
                at.into(),
            ],
        });
    }
    Ok(Plan {
        statements,
        result: json!({ "added": added, "changed": changed, "recorded": recorded }),
    })
}

fn insert(
    new: &SavePlace,
    name: &str,
    kind: PlaceKind,
    stock: &mut Snapshot,
    statements: &mut Vec<Statement>,
) -> Result<String, String> {
    if new.new_name.is_some() || new.retired.is_some() {
        return Err(format!("{name} is a new place, so it can't be renamed or retired yet"));
    }
    let id = next_id(stock.places.iter().map(|known| known.id));
    statements.push(Statement {
        sql: INSERT_SQL,
        params: vec![
            id.into(),
            name.into(),
            kind.as_str().into(),
            new.capacity.into(),
            text(&new.beads).into(),
            new.beads_g.into(),
            new.beads_days.into(),
            text(&new.notes).into(),
        ],
    });
    stock.places.push(Place {
        id,
        name: name.into(),
        kind,
        capacity: new.capacity,
        retired: 0,
        beads_overdue: 0,
    });
    Ok(name.into())
}

fn change(
    new: &SavePlace,
    index: usize,
    kind: Option<PlaceKind>,
    stock: &mut Snapshot,
    statements: &mut Vec<Statement>,
    now: DateTime<Utc>,
) -> Result<String, String> {
    let known = stock.places[index].clone();
    if kind.is_some_and(|kind| kind != known.kind) {
        return Err(format!(
            "{} already exists as a {}. Its kind can't change.",
            known.name,
            known.kind.as_str()
        ));
    }
    let rename = text(&new.new_name);
    if let Some(name) = rename
        && stock
            .places
            .iter()
            .any(|other| other.id != known.id && other.name.eq_ignore_ascii_case(name))
    {
        return Err(format!("There is already a place called {name}"));
    }
    if new.retired == Some(true) && stock.active().any(|spool| spool.place_id == Some(known.id)) {
        return Err(format!("{} still has spools in it. Move them first.", known.name));
    }
    let updates = [
        rename.is_some(),
        new.capacity.is_some(),
        text(&new.beads).is_some(),
        new.beads_g.is_some(),
        new.beads_days.is_some(),
        text(&new.notes).is_some(),
    ];
    if updates.contains(&true) {
        statements.push(Statement {
            sql: UPDATE_SQL,
            params: vec![
                known.id.into(),
                rename.into(),
                new.capacity.into(),
                text(&new.beads).into(),
                new.beads_g.into(),
                new.beads_days.into(),
                text(&new.notes).into(),
            ],
        });
    } else if new.retired.is_none() {
        return Err(format!("{}: nothing to change", known.name));
    }
    if let Some(retired) = new.retired {
        statements.push(Statement {
            sql: RETIRE_SQL,
            params: vec![known.id.into(), retired.then(|| time::stamp(now)).into()],
        });
        stock.places[index].retired = retired.into();
    }
    if let Some(name) = rename {
        stock.places[index].name = name.into();
    }
    Ok(stock.places[index].name.clone())
}

pub fn definition() -> Value {
    let text = |about: &str| json!({ "type": "string", "description": about });
    let whole = |about: &str| json!({ "type": "integer", "minimum": 1, "description": about });
    json!({
        "name": "save_places",
        "title": "Save boxes and bead changes",
        "description": "Add or change Mike's filament boxes, dry boxes and other places, and record when beads were changed or a humidity reading. \
            Use this when he says he swapped or recharged beads, reads a hygrometer, or gets a new box. Fields left out keep their value.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "key": text("Unique text for this call. Reuse it only to retry the same call. A dry run returns one to use."),
                "dry_run": { "type": "boolean", "description": "True to see what would happen without saving" },
                "places": {
                    "type": "array", "maxItems": MAX_ITEMS,
                    "description": "Places to add or change. An existing name changes that place. A new name needs a kind",
                    "items": {
                        "type": "object",
                        "properties": {
                            "name": text("Such as \"Box 3\""),
                            "new_name": text("To rename it"),
                            "kind": { "type": "string", "enum": ["box", "dryer", "ams", "printer", "shelf"] },
                            "capacity": whole("Spools it holds. Only a guide for boxes"),
                            "beads": text("Kind of beads, such as orange silica"),
                            "beads_g": whole("Grams of beads"),
                            "beads_days": whole("Days between bead changes, for reminders"),
                            "notes": text("Anything else worth keeping"),
                            "retired": { "type": "boolean", "description": "True when it's no longer used, false to bring it back" }
                        },
                        "required": ["name"],
                        "additionalProperties": false
                    }
                },
                "events": {
                    "type": "array", "maxItems": MAX_ITEMS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "place": text("Such as \"Box 3\""),
                            "kind": { "type": "string", "enum": ["beads_changed", "humidity"] },
                            "rh_pct": { "type": "number", "minimum": 0, "maximum": 100, "description": "Relative humidity, for a humidity event" },
                            "at": text("When, with a UTC offset. Now if left out"),
                            "note": text("Anything else worth keeping")
                        },
                        "required": ["place", "kind"],
                        "additionalProperties": false
                    }
                }
            },
            "additionalProperties": false
        },
        "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
    })
}
