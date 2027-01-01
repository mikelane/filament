//! The `find_spools` tool.

use serde::Deserialize;
use serde_json::{Value, json};

const MAX_RESULTS: usize = 100;

#[derive(Debug, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FindSpools {
    #[serde(default)]
    pub spool: Option<i64>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub material: Option<String>,
    #[serde(default)]
    pub place: Option<String>,
    #[serde(default)]
    pub min_g: Option<f64>,
    #[serde(default)]
    pub finished: Option<bool>,
}

/// The whole inventory. It is a few hundred rows at most, so filtering happens here in Rust.
pub const SPOOLS_SQL: &str = "\
SELECT s.id AS spool, f.brand, f.line, f.material, f.color, f.diameter_mm, f.sku, s.lot, s.notes, s.finished_at,
  k.place, k.slot, k.home, k.remaining_g, k.remaining_low_g, k.remaining_high_g, k.reserved_g, k.empty_source,
  k.scale_at, k.sealed, k.problem
FROM spools s JOIN filaments f ON f.id = s.filament_id LEFT JOIN spool_stock k ON k.spool_id = s.id
ORDER BY s.id";

#[derive(Debug, Clone, Deserialize)]
pub struct SpoolRow {
    pub spool: i64,
    pub brand: String,
    pub line: String,
    pub material: String,
    pub color: String,
    pub diameter_mm: f64,
    pub sku: Option<String>,
    pub lot: Option<String>,
    pub notes: Option<String>,
    pub finished_at: Option<String>,
    pub place: Option<String>,
    pub slot: Option<String>,
    pub home: Option<String>,
    pub remaining_g: Option<f64>,
    pub remaining_low_g: Option<f64>,
    pub remaining_high_g: Option<f64>,
    pub reserved_g: Option<f64>,
    pub empty_source: Option<String>,
    pub scale_at: Option<String>,
    pub sealed: Option<i64>,
    pub problem: Option<String>,
}

pub fn find(rows: Vec<SpoolRow>, filter: &FindSpools) -> Value {
    let words: Vec<String> = filter
        .text
        .iter()
        .flat_map(|text| text.split_whitespace())
        .map(str::to_lowercase)
        .collect();
    let is = |wanted: &Option<String>, actual: Option<&str>| {
        let wanted = wanted.as_deref().map(str::trim).filter(|wanted| !wanted.is_empty());
        wanted.is_none_or(|wanted| actual.is_some_and(|actual| actual.eq_ignore_ascii_case(wanted)))
    };
    let matches = |row: &SpoolRow| {
        let optional = |text: &Option<String>| text.clone().unwrap_or_default();
        let label = [
            &row.brand,
            &row.line,
            &row.material,
            &row.color,
            &optional(&row.sku),
            &optional(&row.lot),
        ]
        .map(|part| part.to_lowercase())
        .join(" ");
        // Asking for one spool by number finds it even when it's finished.
        let state = match (filter.spool, filter.finished) {
            (Some(_), None) => true,
            (_, finished) => row.finished_at.is_some() == finished.unwrap_or(false),
        };
        state
            && filter.spool.is_none_or(|spool| spool == row.spool)
            && words.iter().all(|word| label.contains(word.as_str()))
            && is(&filter.material, Some(&row.material))
            && is(&filter.place, row.place.as_deref())
            && filter.min_g.is_none_or(|min| row.remaining_g.is_some_and(|left| left >= min))
    };
    let found: Vec<SpoolRow> = rows.into_iter().filter(matches).collect();
    let count = found.len();
    let mut result = json!({ "count": count, "spools": found.into_iter().take(MAX_RESULTS).map(describe).collect::<Vec<_>>() });
    if count > MAX_RESULTS {
        result["note"] = json!(format!("Showing the first {MAX_RESULTS}. Narrow the search to see the rest."));
    }
    result
}

impl SpoolRow {
    pub fn is_sealed(&self) -> bool {
        self.sealed == Some(1)
    }
}

/// Leaves out empty fields, and the low and high when there's no doubt about the weight.
fn describe(row: SpoolRow) -> Value {
    let certain = row.remaining_low_g == row.remaining_high_g;
    let filament = [&row.brand, &row.line, &row.material, &row.color]
        .iter()
        .filter(|part| !part.is_empty())
        .map(|part| part.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let mut spool = json!({
        "spool": row.spool,
        "filament": filament,
        "material": row.material,
        "color": row.color,
        "diameter_mm": (row.diameter_mm != 1.75).then_some(row.diameter_mm),
        "sealed": row.is_sealed().then_some(true),
        "remaining_g": row.remaining_g,
        "remaining_low_g": row.remaining_low_g.filter(|_| !certain),
        "remaining_high_g": row.remaining_high_g.filter(|_| !certain),
        "reserved_g": row.reserved_g.filter(|grams| *grams > 0.0),
        "empty_weight_from": row.empty_source,
        "last_weighed": row.scale_at,
        "problem": row.problem,
        "place": row.place,
        "slot": row.slot,
        "home": row.home,
        "lot": row.lot,
        "notes": row.notes,
        "finished_at": row.finished_at,
    });
    if let Some(fields) = spool.as_object_mut() {
        fields.retain(|_, value| !value.is_null());
    }
    spool
}

pub fn definition() -> Value {
    json!({
        "name": "find_spools",
        "title": "Find filament spools",
        "description": "Look up Mike's filament spools: what he has, how many grams are left, and where each one is. \
            Use this for questions like \"do I have any pink?\" or \"where's my green PETG?\". With no input it lists every spool in use. \
            If a color finds nothing, list the material and look for a similar color name. \
            When remaining_low_g and remaining_high_g appear, the true amount is somewhere between them. \
            Sealed rolls haven't been opened, so their grams come from the label. An \"estimated\" empty weight was worked out from the label too. \
            If remaining_g is missing, the amount is unknown and problem says why.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "spool": { "type": "integer", "description": "The number on the spool's sticker" },
                "text": { "type": "string", "description": "Words to find in the brand, line, material, color, lot or product code. All must match" },
                "material": { "type": "string", "description": "Exact material, such as PLA. HTPLA is a different material" },
                "place": { "type": "string", "description": "Where it is now, such as \"Box 3\" or AMS" },
                "min_g": { "type": "number", "description": "Only spools with at least this many grams left" },
                "finished": { "type": "boolean", "description": "True for used-up spools instead" }
            },
            "additionalProperties": false
        },
        "annotations": { "readOnlyHint": true, "openWorldHint": false }
    })
}
