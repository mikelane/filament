//! The `plan_print` tool: is there enough filament, which spool should it come from, and where is that spool?

use serde::Deserialize;
use serde_json::{Value, json};

use crate::spools::SpoolRow;
use crate::store::{positive, round};

const MAX_ITEMS: usize = 16;
const DEFAULT_RESERVE_PCT: f64 = 10.0;
/// Real prints need a few hundred steps. This only stops a strange request from running long.
const MAX_STEPS: usize = 200_000;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanPrint {
    pub items: Vec<Item>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub reserve_pct: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub grams: f64,
    #[serde(default)]
    pub spool: Option<i64>,
    #[serde(default)]
    pub material: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub diameter_mm: Option<f64>,
}

pub const HELD_SQL: &str = "SELECT project, spool_id, open_g FROM open_reservations WHERE open_g > 0";

#[derive(Debug, Clone, Deserialize)]
pub struct Held {
    pub project: String,
    pub spool_id: i64,
    pub open_g: f64,
}

/// Grams free for this print: the best figure, and how far off it could be.
#[derive(Debug, Clone, Copy)]
struct Free {
    best: f64,
    low: f64,
    high: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Answer {
    Enough,
    Uncertain,
    NotEnough,
}

#[derive(Clone, Copy)]
struct Need {
    grams: f64,
    with_reserve: f64,
}

impl Free {
    fn less(self, grams: f64) -> Self {
        Self {
            best: self.best - grams,
            low: self.low - grams,
            high: self.high - grams,
        }
    }

    fn covers(self, need: Need) -> Answer {
        if self.low >= need.with_reserve {
            Answer::Enough
        } else if self.high >= need.grams {
            Answer::Uncertain
        } else {
            Answer::NotEnough
        }
    }
}

pub fn plan(request: &PlanPrint, rows: &[SpoolRow], held: &[Held]) -> Result<Value, String> {
    if request.items.is_empty() || request.items.len() > MAX_ITEMS {
        return Err(format!("Send 1 to {MAX_ITEMS} items, one for each filament in the print"));
    }
    let reserve = request.reserve_pct.unwrap_or(DEFAULT_RESERVE_PCT);
    if !(0.0..=100.0).contains(&reserve) {
        return Err("reserve_pct must be from 0 to 100".into());
    }
    let project = request.project.as_deref().map(str::trim).filter(|name| !name.is_empty());
    let rows: Vec<&SpoolRow> = rows.iter().filter(|row| row.finished_at.is_none()).collect();
    let mut free: Vec<Option<Free>> = rows.iter().map(|row| free(row, held, project)).collect();

    let mut needs = Vec::new();
    let mut matches = Vec::new();
    for (index, item) in request.items.iter().enumerate() {
        positive(Some(item.grams), "grams").map_err(|problem| format!("Item {}: {problem}", index + 1))?;
        if [&item.material, &item.color, &item.text]
            .into_iter()
            .all(|text| words(text).is_empty())
            && item.spool.is_none()
        {
            return Err(format!(
                "Item {}: say which filament, by spool number, material, color or text",
                index + 1
            ));
        }
        if let Some(number) = item.spool
            && !rows.iter().any(|row| row.spool == number)
        {
            return Err(format!("Item {}: there is no spool {number} in use", index + 1));
        }
        needs.push(Need {
            grams: item.grams,
            with_reserve: round(item.grams * (1.0 + reserve / 100.0)),
        });
        matches.push((0..rows.len()).filter(|&row| fits(rows[row], item)).collect::<Vec<_>>());
    }

    let chosen = Search::run(&needs, &matches, &free, rows.iter().map(|row| row.is_sealed()).collect());
    for (item, spool) in chosen.iter().enumerate() {
        if let Some(spool) = *spool {
            free[spool] = free[spool].map(|left| left.less(needs[item].with_reserve));
        }
    }

    let mut plans = Vec::new();
    let mut send = Vec::new();
    for (index, item) in request.items.iter().enumerate() {
        let need = needs[index];
        let known: Vec<usize> = matches[index].iter().copied().filter(|&row| free[row].is_some()).collect();
        let mut plan = json!({ "item": index + 1, "needed_g": round(need.grams), "with_reserve_g": round(need.with_reserve) });

        let (main, before) = match chosen[index] {
            // Show what the spool has free before this item takes its share.
            Some(row) => (Some(row), free[row].map(|left| left.less(-need.with_reserve))),
            None => {
                let best = known.iter().copied().max_by(|&a, &b| {
                    amount(&free, a)
                        .total_cmp(&amount(&free, b))
                        .then(rows[b].spool.cmp(&rows[a].spool))
                });
                (best, best.and_then(|row| free[row]))
            }
        };
        let answer = before.map_or(Answer::NotEnough, |left| left.covers(need));

        // Backups are the same filament first, then the open ones, then the fullest.
        let same = |row: usize| main.is_some_and(|main| label(rows[main]) == label(rows[row]));
        let mut backups: Vec<usize> = known
            .iter()
            .copied()
            .filter(|&row| Some(row) != main && amount(&free, row) > 0.0)
            .collect();
        backups.sort_by(|&a, &b| {
            same(b)
                .cmp(&same(a))
                .then(rows[a].is_sealed().cmp(&rows[b].is_sealed()))
                .then(amount(&free, b).total_cmp(&amount(&free, a)))
        });

        let mut text = match answer {
            Answer::Enough => "enough",
            Answer::Uncertain => "uncertain, bring a backup",
            Answer::NotEnough => "not enough",
        };
        let mut used = vec![];
        if answer == Answer::NotEnough
            && let (Some(main), Some(first)) = (main, before)
        {
            // Spools of the same filament can be swapped partway through.
            let mut total = first.low.max(0.0);
            used.push(main);
            for &row in backups.iter().filter(|&&row| same(row)) {
                if total >= need.with_reserve {
                    break;
                }
                total += free[row].map_or(0.0, |left| left.low.max(0.0));
                used.push(row);
            }
            if total >= need.with_reserve {
                text = "enough, with a spool change";
                plan["use_in_order"] = used.iter().map(|&row| rows[row].spool).collect();
            } else {
                plan["together_g"] = json!(round(known.iter().map(|&row| amount(&free, row).max(0.0)).sum()));
                used.clear();
            }
        }
        plan["answer"] = json!(text);
        if let (Some(row), Some(left)) = (main, before) {
            plan["main"] = describe(rows[row], left);
        }
        let shown = if answer == Answer::Enough { 1 } else { 4 };
        let list: Vec<_> = backups
            .iter()
            .take(shown)
            .filter_map(|&row| Some(describe(rows[row], free[row]?)))
            .collect();
        if !list.is_empty() {
            plan["backups"] = list.into();
        }
        let unknown: Vec<_> =
            matches[index].iter().filter(|&&row| free[row].is_none()).map(|&row| json!({ "spool": rows[row].spool, "filament": label(rows[row]), "place": rows[row].place, "problem": rows[row].problem })).collect();
        if !unknown.is_empty() {
            plan["amount_unknown"] = unknown.into();
        }
        if matches[index].is_empty() {
            plan["other_colors"] = others(&rows, item);
        }
        plans.push(plan);

        // Whatever a short item will draw on isn't there for the next one.
        for &row in &used {
            free[row] = Some(Free {
                best: 0.0,
                low: 0.0,
                high: 0.0,
            });
        }
        if chosen[index].is_some()
            && let Some(row) = main
        {
            let mut event = json!({ "spool": rows[row].spool, "kind": "use", "used_g": round(need.grams) });
            if let Some(project) = project {
                event["project"] = json!(project);
            }
            send.push(event);
        }
    }

    let ready = plans.iter().all(|plan| plan["answer"] == "enough");
    let mut result = json!({ "ready": ready, "plans": plans });
    if send.len() == request.items.len() {
        result["log_when_sent"] = send.into();
    }
    Ok(result)
}

/// What's left on a spool, less what other projects have reserved.
fn free(row: &SpoolRow, held: &[Held], project: Option<&str>) -> Option<Free> {
    let best = row.remaining_g?;
    let others: f64 = held
        .iter()
        .filter(|held| held.spool_id == row.spool && !project.is_some_and(|project| held.project.eq_ignore_ascii_case(project)))
        .map(|held| held.open_g)
        .sum();
    Some(
        Free {
            best,
            low: row.remaining_low_g.unwrap_or(best),
            high: row.remaining_high_g.unwrap_or(best),
        }
        .less(others),
    )
}

fn amount(free: &[Option<Free>], row: usize) -> f64 {
    free[row].map_or(0.0, |left| left.best)
}

fn words(text: &Option<String>) -> Vec<String> {
    text.iter()
        .flat_map(|text| text.split_whitespace())
        .map(str::to_lowercase)
        .collect()
}

fn fits(row: &SpoolRow, item: &Item) -> bool {
    let has = |wanted: &Option<String>, actual: &str| {
        let actual = actual.to_lowercase();
        words(wanted).iter().all(|word| actual.contains(word.as_str()))
    };
    let material = item
        .material
        .as_deref()
        .map(str::trim)
        .filter(|material| !material.is_empty());
    item.spool.is_none_or(|spool| spool == row.spool)
        && material.is_none_or(|material| row.material.eq_ignore_ascii_case(material))
        && has(&item.color, &row.color)
        && has(&item.text, &label(row))
        // A spool named by number is what he wants, whatever its diameter.
        && (item.spool.is_some() || row.diameter_mm == item.diameter_mm.unwrap_or(1.75))
}

fn label(row: &SpoolRow) -> String {
    [&row.brand, &row.line, &row.material, &row.color]
        .iter()
        .filter(|part| !part.is_empty())
        .map(|part| part.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

fn describe(row: &SpoolRow, left: Free) -> Value {
    let mut spool = json!({
        "spool": row.spool,
        "filament": label(row),
        "free_g": round(left.best),
        "sealed": row.is_sealed().then_some(true),
        "place": row.place,
        "slot": row.slot,
        "home": row.home,
        "last_weighed": row.scale_at,
        "empty_weight_from": row.empty_source,
    });
    if left.low != left.high {
        spool["free_low_g"] = json!(round(left.low));
        spool["free_high_g"] = json!(round(left.high));
    }
    if let Some(fields) = spool.as_object_mut() {
        fields.retain(|_, value| !value.is_null());
    }
    spool
}

/// Nothing matched, so show what there is. Picking a similar color is his decision.
fn others(rows: &[&SpoolRow], item: &Item) -> Value {
    let material = item
        .material
        .as_deref()
        .map(str::trim)
        .filter(|material| !material.is_empty());
    rows.iter()
        .filter(|row| material.is_none_or(|material| row.material.eq_ignore_ascii_case(material)))
        .take(20)
        .map(|row| json!({ "spool": row.spool, "filament": label(row), "remaining_g": row.remaining_g }))
        .collect()
}

/// Fewest items short, then fewest uncertain, then fewest sealed rolls opened, then the smallest spools.
#[derive(Clone, Copy, PartialEq, PartialOrd)]
struct Cost {
    short: usize,
    uncertain: usize,
    /// Sealed rolls this would open.
    opened: usize,
    grams: f64,
}

/// Gives each item a spool, looking at the whole print at once. Going one item at a time could use up
/// the only spool that a later item can take.
struct Search<'a> {
    needs: &'a [Need],
    options: Vec<Vec<usize>>,
    order: Vec<usize>,
    full: Vec<f64>,
    sealed: Vec<bool>,
    left: Vec<Option<Free>>,
    picks: Vec<Option<usize>>,
    best: Option<(Cost, Vec<Option<usize>>)>,
    steps: usize,
}

impl<'a> Search<'a> {
    fn run(needs: &'a [Need], matches: &[Vec<usize>], free: &[Option<Free>], sealed: Vec<bool>) -> Vec<Option<usize>> {
        let full: Vec<f64> = (0..free.len()).map(|row| amount(free, row)).collect();
        let options: Vec<Vec<usize>> = matches
            .iter()
            .zip(needs)
            .map(|(rows, need)| {
                let mut rows: Vec<usize> = rows
                    .iter()
                    .copied()
                    .filter(|&row| free[row].is_some_and(|left| left.covers(*need) != Answer::NotEnough))
                    .collect();
                rows.sort_by(|&a, &b| {
                    free[a]
                        .map(|left| left.covers(*need))
                        .cmp(&free[b].map(|left| left.covers(*need)))
                        .then(sealed[a].cmp(&sealed[b]))
                        .then(full[a].total_cmp(&full[b]))
                });
                rows
            })
            .collect();
        // Items with the fewest choices go first, which finds good answers sooner.
        let mut order: Vec<usize> = (0..needs.len()).collect();
        order.sort_by_key(|&item| options[item].len());
        let mut search = Search {
            needs,
            options,
            order,
            full,
            sealed,
            left: free.to_vec(),
            picks: vec![None; needs.len()],
            best: None,
            steps: 0,
        };
        search.step(
            0,
            Cost {
                short: 0,
                uncertain: 0,
                opened: 0,
                grams: 0.0,
            },
        );
        search.best.map_or_else(|| vec![None; needs.len()], |(_, picks)| picks)
    }

    fn step(&mut self, depth: usize, cost: Cost) {
        self.steps += 1;
        if self.best.as_ref().is_some_and(|(best, _)| cost >= *best) || (self.steps > MAX_STEPS && self.best.is_some()) {
            return;
        }
        let Some(&item) = self.order.get(depth) else {
            self.best = Some((cost, self.picks.clone()));
            return;
        };
        let need = self.needs[item];
        for row in self.options[item].clone() {
            let Some(left) = self.left[row] else { continue };
            let uncertain = match left.covers(need) {
                Answer::Enough => 0,
                Answer::Uncertain => 1,
                Answer::NotEnough => continue,
            };
            let opens = self.sealed[row] && !self.picks.contains(&Some(row));
            self.left[row] = Some(left.less(need.with_reserve));
            self.picks[item] = Some(row);
            self.step(
                depth + 1,
                Cost {
                    short: cost.short,
                    uncertain: cost.uncertain + uncertain,
                    opened: cost.opened + usize::from(opens),
                    grams: cost.grams + self.full[row],
                },
            );
            self.left[row] = Some(left);
            self.picks[item] = None;
        }
        self.step(
            depth + 1,
            Cost {
                short: cost.short + 1,
                ..cost
            },
        );
    }
}

pub fn definition() -> Value {
    let text = |about: &str| json!({ "type": "string", "description": about });
    json!({
        "name": "plan_print",
        "title": "Check filament for a print",
        "description": "Before a print, check whether Mike has enough filament, which spool to load and where it is. \
            Send one item for each filament in the print, with the slicer's grams including purge and supports. \
            It keeps a 10% reserve, uses open spools before sealed rolls, and leaves alone what other projects have reserved. \
            If the answer is \"uncertain\", tell him to have the backup ready. If a spool is sealed, tell him to open it, weigh it and log that before the print. If nothing matches, other_colors lists what he has: offer a similar one, but let him choose. \
            It changes nothing. When you send the print to the printer, log it right then by passing log_when_sent to log_spools as its events.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "items": {
                    "type": "array", "minItems": 1, "maxItems": MAX_ITEMS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "grams": { "type": "number", "exclusiveMinimum": 0, "description": "Grams this print needs of it" },
                            "spool": { "type": "integer", "description": "Sticker number, if he picked a spool" },
                            "material": text("Exact material, such as PLA. HTPLA is a different material"),
                            "color": text("Words in the color name, such as pink"),
                            "text": text("Words in the brand, line, material or color"),
                            "diameter_mm": { "type": "number", "description": "1.75 if left out" }
                        },
                        "required": ["grams"],
                        "additionalProperties": false
                    }
                },
                "project": text("Project name. Filament already reserved for it can be used"),
                "reserve_pct": { "type": "number", "minimum": 0, "maximum": 100, "description": "Extra to keep in hand. 10 if left out" }
            },
            "required": ["items"],
            "additionalProperties": false
        },
        "annotations": { "readOnlyHint": true, "openWorldHint": false }
    })
}
