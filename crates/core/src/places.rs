//! The `find_places` tool.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PlaceKind {
    Box,
    Dryer,
    Ams,
    Printer,
    Shelf,
}

impl PlaceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Box => "box",
            Self::Dryer => "dryer",
            Self::Ams => "ams",
            Self::Printer => "printer",
            Self::Shelf => "shelf",
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FindPlaces {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub kind: Option<PlaceKind>,
    #[serde(default)]
    pub beads_due: Option<bool>,
}

/// `?1` name, `?2` kind, `?3` 1 for overdue beads only. An exact name wins, so "Box 1" isn't also Box 10.
pub const FIND_PLACES_SQL: &str = "\
SELECT p.name, p.kind, p.capacity, p.spools_here, p.spools_away, p.beads, p.beads_changed_at, p.beads_due,
  p.last_rh_pct, p.last_rh_at,
  (SELECT json_group_array(json_object('spool', s.spool_id,
      'filament', replace(f.brand || ' ' || f.line || ' ' || f.material || ' ' || f.color, '  ', ' '),
      'slot', s.slot, 'remaining_g', s.remaining_g, 'problem', s.problem))
    FROM spool_stock s JOIN filaments f ON f.id = s.filament_id WHERE s.place = p.name) AS spools
FROM place_status p
WHERE (?1 IS NULL OR p.name = ?1 COLLATE NOCASE
    OR (NOT EXISTS (SELECT 1 FROM places x WHERE x.name = ?1 COLLATE NOCASE) AND instr(lower(p.name), lower(?1)) > 0))
  AND (?2 IS NULL OR p.kind = ?2)
  AND (?3 = 0 OR p.beads_due <= date('now'))
ORDER BY p.place_id";

#[derive(Debug, Deserialize, Serialize)]
pub struct PlaceRow {
    pub name: String,
    pub kind: PlaceKind,
    pub capacity: Option<f64>,
    pub spools_here: f64,
    pub spools_away: f64,
    pub beads: Option<String>,
    pub beads_changed_at: Option<String>,
    pub beads_due: Option<String>,
    pub last_rh_pct: Option<f64>,
    pub last_rh_at: Option<String>,
    /// A JSON array, as text.
    pub spools: String,
}

/// Drops empty fields, so 24 empty boxes don't fill the reply with nulls.
pub fn describe(rows: Vec<PlaceRow>) -> Result<Value, serde_json::Error> {
    let places = rows
        .into_iter()
        .map(|row| {
            let spools: Value = serde_json::from_str(&row.spools)?;
            let mut place = json!({
                "name": row.name,
                "kind": row.kind,
                "capacity": row.capacity.map(|n| n as i64),
                "spools_here": row.spools_here as i64,
                "spools_away": row.spools_away as i64,
                "beads": row.beads,
                "beads_changed_at": row.beads_changed_at,
                "beads_due": row.beads_due,
                "last_rh_pct": row.last_rh_pct,
                "last_rh_at": row.last_rh_at,
                "spools": spools,
            });
            if let Some(fields) = place.as_object_mut() {
                fields.retain(|_, value| !value.is_null() && value.as_array().is_none_or(|list| !list.is_empty()));
            }
            Ok(place)
        })
        .collect::<Result<Vec<_>, serde_json::Error>>()?;
    Ok(json!({ "count": places.len(), "places": places }))
}

pub fn definition() -> Value {
    json!({
        "name": "find_places",
        "title": "Find filament boxes and places",
        "description": "Look up Mike's filament boxes and everywhere else his filament can be: storage boxes, dry boxes and dryers, \
            the AMS, printers and the shelf. Use this for questions like \"what filament boxes do I have?\" or \"what's in Box 3?\". \
            Shows the spools in each, when its beads were changed and are due, and its last humidity reading. \
            With no input it lists everything. A box's capacity is a guide in 1 kg spools.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "A place name such as \"Box 3\", or part of one" },
                "kind": { "type": "string", "enum": ["box", "dryer", "ams", "printer", "shelf"] },
                "beads_due": { "type": "boolean", "description": "True for only places whose beads are due for a change" }
            },
            "additionalProperties": false
        },
        "annotations": { "readOnlyHint": true, "openWorldHint": false }
    })
}
