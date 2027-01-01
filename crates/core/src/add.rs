//! The `add_spools` tool: numbers new spools, works out what's left and picks a home box.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::places::PlaceKind;
use crate::store::{
    Filament, Param, Place, Plan, Snapshot, Spool, SpoolType, Statement, next_id, positive, required, round, text,
};
use crate::time;

const MAX_SPOOLS: usize = 25;

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AddSpools {
    #[serde(default, skip_serializing)]
    pub key: Option<String>,
    #[serde(default, skip_serializing)]
    pub dry_run: bool,
    pub spools: Vec<NewSpool>,
    #[serde(default)]
    pub new_spool_types: Vec<NewSpoolType>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NewSpool {
    pub brand: String,
    #[serde(default)]
    pub line: Option<String>,
    pub material: String,
    pub color: String,
    #[serde(default)]
    pub diameter_mm: Option<f64>,
    #[serde(default)]
    pub gross_g: Option<f64>,
    /// Left out of saved requests when empty, so older calls still match when repeated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed_g: Option<f64>,
    #[serde(default)]
    pub weighed_at: Option<String>,
    #[serde(default)]
    pub spool_type: Option<String>,
    #[serde(default)]
    pub place: Option<String>,
    #[serde(default)]
    pub slot: Option<String>,
    #[serde(default)]
    pub home: Option<String>,
    #[serde(default)]
    pub lot: Option<String>,
    #[serde(default)]
    pub sku: Option<String>,
    #[serde(default)]
    pub density_g_cm3: Option<f64>,
    #[serde(default)]
    pub nozzle_min_c: Option<i64>,
    #[serde(default)]
    pub nozzle_max_c: Option<i64>,
    #[serde(default)]
    pub bed_min_c: Option<i64>,
    #[serde(default)]
    pub bed_max_c: Option<i64>,
    #[serde(default)]
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EmptySource {
    Measured,
    Label,
    Published,
    Reported,
}

impl EmptySource {
    fn as_str(self) -> &'static str {
        match self {
            Self::Measured => "measured",
            Self::Label => "label",
            Self::Published => "published",
            Self::Reported => "reported",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NewSpoolType {
    pub name: String,
    pub empty_g: f64,
    #[serde(default)]
    pub empty_low_g: Option<f64>,
    #[serde(default)]
    pub empty_high_g: Option<f64>,
    pub empty_source: EmptySource,
    #[serde(default)]
    pub notes: Option<String>,
}

const TYPE_SQL: &str = "INSERT INTO spool_types (id, name, empty_g, empty_low_g, empty_high_g, empty_source, notes) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)";
const FILAMENT_SQL: &str = "INSERT INTO filaments (id, brand, line, material, color, diameter_mm, density_g_cm3, sku, nozzle_min_c, nozzle_max_c, bed_min_c, bed_max_c) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)";
const SPOOL_SQL: &str = "INSERT INTO spools (id, filament_id, spool_type_id, place_id, slot, home_id, lot, notes, created_at, sealed_g) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)";
const READING_SQL: &str = "INSERT INTO readings (spool_id, kind, gross_g, at, entered_at) VALUES (?1, 'scale', ?2, ?3, ?4)";

/// Plans the whole call against a snapshot, adding each new spool to it so later ones see earlier ones.
pub fn plan(request: &AddSpools, mut stock: Snapshot, now: DateTime<Utc>) -> Result<Plan, String> {
    if request.spools.is_empty() || request.spools.len() > MAX_SPOOLS {
        return Err(format!("Send 1 to {MAX_SPOOLS} spools at a time"));
    }
    let mut statements = Vec::new();
    for new in &request.new_spool_types {
        add_type(new, &mut stock, &mut statements)?;
    }
    let mut added = Vec::new();
    for (index, new) in request.spools.iter().enumerate() {
        let result = add_spool(new, &mut stock, &mut statements, now);
        added.push(result.map_err(|problem| {
            format!(
                "Spool {} of {} ({}): {problem}",
                index + 1,
                request.spools.len(),
                new.color.trim()
            )
        })?);
    }
    Ok(Plan {
        statements,
        result: json!({ "added": added }),
    })
}

fn add_type(new: &NewSpoolType, stock: &mut Snapshot, statements: &mut Vec<Statement>) -> Result<(), String> {
    let name = required(&new.name, "The spool type's name")?;
    if stock.types.iter().any(|known| known.name.eq_ignore_ascii_case(name)) {
        return Err(format!("The spool type \"{name}\" already exists, so just use its name"));
    }
    positive(Some(new.empty_g), "empty_g")?;
    match (new.empty_low_g, new.empty_high_g) {
        (None, None) => {}
        (Some(low), Some(high)) if 0.0 < low && low <= new.empty_g && new.empty_g <= high && high.is_finite() => {}
        _ => {
            return Err(format!(
                "{name}: give both empty_low_g and empty_high_g, with empty_g between them"
            ));
        }
    }
    let id = next_id(stock.types.iter().map(|known| known.id));
    statements.push(Statement {
        sql: TYPE_SQL,
        params: vec![
            id.into(),
            name.into(),
            new.empty_g.into(),
            new.empty_low_g.into(),
            new.empty_high_g.into(),
            new.empty_source.as_str().into(),
            text(&new.notes).into(),
        ],
    });
    stock.types.push(SpoolType {
        id,
        name: name.into(),
        empty_g: Some(new.empty_g),
        empty_low_g: new.empty_low_g,
        empty_high_g: new.empty_high_g,
    });
    Ok(())
}

fn add_spool(new: &NewSpool, stock: &mut Snapshot, statements: &mut Vec<Statement>, now: DateTime<Utc>) -> Result<Value, String> {
    positive(new.gross_g, "gross_g")?;
    positive(new.sealed_g, "sealed_g")?;
    if new.sealed_g.is_some() && new.gross_g.is_some() {
        return Err(
            "Give sealed_g for an unopened roll or gross_g for an opened one, not both. The bag would throw off the scale".into(),
        );
    }
    positive(new.diameter_mm, "diameter_mm")?;
    positive(new.density_g_cm3, "density_g_cm3")?;
    let mut warnings = Vec::new();

    let filament = filament(new, stock, statements)?;
    let id = next_id(stock.spools.iter().map(|spool| spool.id));
    let lot = text(&new.lot);

    let kind = match text(&new.spool_type) {
        Some(name) => Some(
            stock
                .types
                .iter()
                .find(|known| known.name.eq_ignore_ascii_case(name))
                .cloned()
                .ok_or_else(|| {
                    let known: Vec<_> = stock.types.iter().map(|known| known.name.as_str()).collect();
                    format!(
                        "There is no spool type \"{name}\". Known types: {}. Add one with new_spool_types, or leave it out.",
                        known.join("; ")
                    )
                })?,
        ),
        None => None,
    };
    let left = match new.sealed_g.map(round) {
        Some(full) => Some((full, full, full)),
        None => remaining(new.gross_g, kind.as_ref(), &mut warnings)?,
    };

    let same: Vec<&Spool> = stock.active().filter(|spool| spool.filament_id == filament.id).collect();
    if let Some(twin) = lot.and_then(|lot| {
        same.iter()
            .find(|spool| spool.lot.as_deref().is_some_and(|known| known.eq_ignore_ascii_case(lot)))
    }) {
        warnings.push(format!(
            "Spool {} is the same filament and lot. Check this isn't the same spool twice.",
            twin.id
        ));
    }
    let same: Vec<i64> = same.iter().map(|spool| spool.id).collect();

    let (home, home_reason) = match text(&new.home) {
        Some(name) => {
            let home = stock.place(name)?.clone();
            if matches!(home.kind, PlaceKind::Printer | PlaceKind::Ams) {
                return Err(format!("{} can't be a home. Use a box, dryer or shelf.", home.name));
            }
            (Some(home), "you chose it".to_owned())
        }
        None => match choose_home(stock, &filament) {
            Some((home, reason)) => (Some(home), reason),
            None => (None, "every box is full".to_owned()),
        },
    };
    let place = match text(&new.place) {
        Some(name) => Some(stock.place(name)?.clone()),
        None => home.clone(),
    };
    let slot = text(&new.slot);
    match &place {
        Some(place) => check_place(place, slot, stock, &mut warnings)?,
        None if slot.is_some() => return Err("slot needs a place".into()),
        None => warnings.push("No box has room and no place was given, so its place is unknown. Ask him where he put it.".into()),
    }
    if home.as_ref().is_some_and(|home| home.beads_overdue != 0) {
        warnings.push("The beads in its home box are due for a change.".into());
    }

    let created = time::stamp(now);
    let id_of = |place: &Option<Place>| Param::from(place.as_ref().map(|place| place.id));
    statements.push(Statement {
        sql: SPOOL_SQL,
        params: vec![
            id.into(),
            filament.id.into(),
            kind.as_ref().map(|kind| kind.id).into(),
            id_of(&place),
            slot.into(),
            id_of(&home),
            lot.into(),
            text(&new.notes).into(),
            created.as_str().into(),
            new.sealed_g.into(),
        ],
    });
    let weighed_at = time::parse(text(&new.weighed_at), now, "weighed_at")?;
    if let Some(gross) = new.gross_g {
        statements.push(Statement {
            sql: READING_SQL,
            params: vec![id.into(), gross.into(), weighed_at.into(), created.into()],
        });
    }

    let mut result = json!({
        "spool": id,
        "filament": name(&filament),
        "place": place.as_ref().map(|place| place.name.as_str()),
        "slot": slot,
        "home": home.as_ref().map(|home| home.name.as_str()),
        "home_reason": home_reason,
        "same_filament": same,
        "warnings": warnings,
    });
    if new.sealed_g.is_some() {
        result["sealed"] = true.into();
    }
    match left {
        Some((best, low, high)) => {
            result["remaining_g"] = json!(best);
            if low != high {
                result["remaining_low_g"] = json!(low);
                result["remaining_high_g"] = json!(high);
            }
        }
        None => result["remaining_g"] = Value::Null,
    }
    stock.spools.push(Spool {
        id,
        filament_id: filament.id,
        spool_type_id: kind.as_ref().map(|kind| kind.id),
        empty_g: None,
        sealed_g: new.sealed_g,
        place_id: place.map(|place| place.id),
        slot: slot.map(Into::into),
        home_id: home.map(|home| home.id),
        lot: lot.map(Into::into),
        finished: 0,
    });
    Ok(result)
}

pub(crate) fn filament(new: &NewSpool, stock: &mut Snapshot, statements: &mut Vec<Statement>) -> Result<Filament, String> {
    let wanted = Filament {
        id: next_id(stock.filaments.iter().map(|known| known.id)),
        brand: required(&new.brand, "brand")?.into(),
        line: text(&new.line).unwrap_or_default().into(),
        material: required(&new.material, "material")?.into(),
        color: required(&new.color, "color")?.into(),
        diameter_mm: new.diameter_mm.unwrap_or(1.75),
    };
    let known = stock.filaments.iter().find(|known| {
        known.brand.eq_ignore_ascii_case(&wanted.brand)
            && known.line.eq_ignore_ascii_case(&wanted.line)
            && known.material.eq_ignore_ascii_case(&wanted.material)
            && known.color.eq_ignore_ascii_case(&wanted.color)
            && known.diameter_mm == wanted.diameter_mm
    });
    if let Some(known) = known {
        return Ok(known.clone());
    }
    statements.push(Statement {
        sql: FILAMENT_SQL,
        params: vec![
            wanted.id.into(),
            wanted.brand.as_str().into(),
            wanted.line.as_str().into(),
            wanted.material.as_str().into(),
            wanted.color.as_str().into(),
            wanted.diameter_mm.into(),
            new.density_g_cm3.into(),
            text(&new.sku).into(),
            new.nozzle_min_c.into(),
            new.nozzle_max_c.into(),
            new.bed_min_c.into(),
            new.bed_max_c.into(),
        ],
    });
    stock.filaments.push(wanted.clone());
    Ok(wanted)
}

/// Best, low and high grams left. Unknown is never zero or a guess.
fn remaining(
    gross: Option<f64>,
    kind: Option<&SpoolType>,
    warnings: &mut Vec<String>,
) -> Result<Option<(f64, f64, f64)>, String> {
    let Some(gross) = gross else {
        warnings.push("It hasn't been weighed, so the filament left is unknown.".into());
        return Ok(None);
    };
    let Some((kind, empty)) = kind.and_then(|kind| Some((kind, kind.empty_g?))) else {
        warnings.push("Its empty spool weight is unknown, so the filament left is unknown.".into());
        return Ok(None);
    };
    let (lightest, heaviest) = (kind.empty_low_g.unwrap_or(empty), kind.empty_high_g.unwrap_or(empty));
    if gross < lightest {
        return Err(format!(
            "{gross} g is lighter than an empty {} spool ({lightest} g)",
            kind.name
        ));
    }
    Ok(Some((round(gross - empty), round(gross - heaviest), round(gross - lightest))))
}

/// Same filament first, then same material, then the emptiest box. Boxes with overdue beads come last.
fn choose_home(stock: &Snapshot, filament: &Filament) -> Option<(Place, String)> {
    let material_of = |id: i64| {
        stock
            .filaments
            .iter()
            .find(|known| known.id == id)
            .map(|known| known.material.as_str())
    };
    let residents = |place: &Place| {
        stock
            .active()
            .filter(|spool| spool.home_id == Some(place.id) || spool.place_id == Some(place.id))
            .collect::<Vec<_>>()
    };
    let boxes: Vec<_> = stock
        .places
        .iter()
        .filter(|place| place.kind == PlaceKind::Box && place.retired == 0)
        .map(|place| (place, residents(place)))
        .map(|(place, residents)| {
            (
                place,
                place.capacity.unwrap_or(i64::MAX).saturating_sub(residents.len() as i64),
                residents,
            )
        })
        .filter(|(_, free, _)| *free > 0)
        .collect();

    for overdue in [false, true] {
        let usable = || {
            boxes
                .iter()
                .filter(move |(place, _, _)| (place.beads_overdue != 0) == overdue)
        };
        let same = usable().find(|(_, _, residents)| residents.iter().any(|spool| spool.filament_id == filament.id));
        if let Some((place, ..)) = same {
            return Some(((*place).clone(), "already holds this filament".into()));
        }
        let material = usable().find(|(_, _, residents)| {
            residents
                .iter()
                .any(|spool| material_of(spool.filament_id).is_some_and(|known| known.eq_ignore_ascii_case(&filament.material)))
        });
        if let Some((place, ..)) = material {
            return Some(((*place).clone(), format!("already holds {}", filament.material)));
        }
        // `max_by_key` keeps the last of equals, so go backwards to prefer Box 1 over Box 2.
        if let Some((place, ..)) = boxes
            .iter()
            .rev()
            .filter(|(place, _, _)| (place.beads_overdue != 0) == overdue)
            .max_by_key(|(_, free, _)| *free)
        {
            return Some(((*place).clone(), "has the most room".into()));
        }
    }
    None
}

pub(crate) fn check_place(place: &Place, slot: Option<&str>, stock: &Snapshot, warnings: &mut Vec<String>) -> Result<(), String> {
    let here: Vec<_> = stock.active().filter(|spool| spool.place_id == Some(place.id)).collect();
    if place.capacity.is_some_and(|capacity| here.len() as i64 >= capacity) {
        // A box's capacity is only a guide, because small spools fit differently.
        if place.kind != PlaceKind::Box {
            return Err(format!("{} is full", place.name));
        }
        warnings.push(format!(
            "{} now holds {} spools, more than its usual number.",
            place.name,
            here.len() + 1
        ));
    }
    let taken = slot.and_then(|slot| {
        here.iter()
            .find(|spool| spool.slot.as_deref().is_some_and(|known| known.eq_ignore_ascii_case(slot)))
    });
    match taken {
        Some(spool) => Err(format!(
            "Spool {} is already in slot {} of {}",
            spool.id,
            slot.unwrap_or_default(),
            place.name
        )),
        None => Ok(()),
    }
}

/// "Protopasta HTPLA Fluorescent Pink", skipping an empty product line.
pub fn name(filament: &Filament) -> String {
    [&filament.brand, &filament.line, &filament.material, &filament.color]
        .iter()
        .filter(|part| !part.is_empty())
        .map(|part| part.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn definition() -> Value {
    let text = |about: &str| json!({ "type": "string", "description": about });
    let whole = |about: &str| json!({ "type": "integer", "description": about });
    json!({
        "name": "add_spools",
        "title": "Add new spools",
        "description": "Add new filament spools to Mike's inventory, usually read from photos of the label and scale. \
            A roll still in its vacuum seal isn't weighed: give sealed_g from its label. \
            Gives each one the number to write on its sticker, the grams left and the box it belongs in. \
            Read numbers off the photo and never guess one. Tell Mike each spool's number, its box and any warnings. \
            For several spools, use dry_run first and show him the result.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "key": text("Unique text for this call. Reuse it only to retry the same call. A dry run returns one to use."),
                "dry_run": { "type": "boolean", "description": "True to see what would happen without saving" },
                "spools": {
                    "type": "array", "minItems": 1, "maxItems": MAX_SPOOLS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "brand": text("Such as MatterHackers"),
                            "line": text("Product line, such as Build or Pro"),
                            "material": text("Such as PLA, PETG or HTPLA"),
                            "color": text("The color name on the label"),
                            "diameter_mm": { "type": "number", "description": "1.75 if left out" },
                            "gross_g": { "type": "number", "description": "Scale weight in grams, spool included. Not for a sealed roll" },
                            "sealed_g": { "type": "number", "exclusiveMinimum": 0, "description": "Only for a roll still in its vacuum seal: the net grams on the label, such as 1000. Don't weigh it" },
                            "weighed_at": text("When it was weighed, with a UTC offset. Now if left out"),
                            "spool_type": text("Name of a known empty spool design, which gives its empty weight. Leave out if unsure"),
                            "place": text("Where it is going now, such as AMS or PolyDryer 2. Its home box if left out"),
                            "slot": text("Slot in the AMS or printer"),
                            "home": text("The box it belongs in. Picked for you if left out"),
                            "lot": text("Lot or batch number"),
                            "sku": text("Product code"),
                            "density_g_cm3": { "type": "number" },
                            "nozzle_min_c": whole("Lowest nozzle temperature on the label"),
                            "nozzle_max_c": whole("Highest nozzle temperature on the label"),
                            "bed_min_c": whole("Lowest bed temperature on the label"),
                            "bed_max_c": whole("Highest bed temperature on the label"),
                            "notes": text("Anything else worth keeping")
                        },
                        "required": ["brand", "material", "color"],
                        "additionalProperties": false
                    }
                },
                "new_spool_types": {
                    "type": "array", "maxItems": MAX_SPOOLS,
                    "description": "Empty spool designs that aren't known yet",
                    "items": {
                        "type": "object",
                        "properties": {
                            "name": text("Such as \"Prusament cardboard, 1 kg\""),
                            "empty_g": { "type": "number", "description": "Best figure for the empty weight" },
                            "empty_low_g": { "type": "number", "description": "Lowest reported, if reports vary" },
                            "empty_high_g": { "type": "number", "description": "Highest reported, if reports vary" },
                            "empty_source": { "type": "string", "enum": ["measured", "label", "published", "reported"] },
                            "notes": text("Where the figure came from")
                        },
                        "required": ["name", "empty_g", "empty_source"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["spools"],
            "additionalProperties": false
        },
        "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
    })
}
