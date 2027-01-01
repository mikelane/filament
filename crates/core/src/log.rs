//! The `log_spools` tool: weights, prints, moves, drying, reservations, corrections, and finished spools.
//!
//! Each event is worked out here in full, so Claude can say what's left. The database's views do the
//! same sums on their own, and the tests check that the two always agree.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::add::{self, NewSpool};
use crate::places::PlaceKind;
use crate::store::{Place, Plan, Reading, Reservation, Snapshot, Spool, Statement, positive, required, round, text};
use crate::time;

const MAX_EVENTS: usize = 25;
/// Scales and slicers aren't perfect, so smaller surprises aren't worth a warning.
const SCALE_NOISE_G: f64 = 2.0;
const NEARLY_EMPTY_G: f64 = 50.0;
const DIFFERENT_DESIGN_G: f64 = 15.0;
/// Labels are rounded and rolls are often overfilled, so only a big gap from the label means something.
const LABEL_GAP_G: f64 = 50.0;
/// An empty spool is rarely lighter than this share of what it holds.
const LIGHT_SPOOL: f64 = 0.08;

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LogSpools {
    #[serde(default, skip_serializing)]
    pub key: Option<String>,
    #[serde(default, skip_serializing)]
    pub dry_run: bool,
    #[serde(default)]
    pub events: Vec<Event>,
    #[serde(default)]
    pub type_weights: Vec<TypeWeight>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Weigh,
    Use,
    Move,
    Dry,
    Reserve,
    Release,
    Correct,
    Finish,
    Reopen,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub spool: i64,
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gross_g: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_g: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserve_g: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub empty_g: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<Fix>,
}

/// What a `correct` event changes. Fields left out stay as they are.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Fix {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brand: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diameter_mm: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed_g: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spool_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// A new shared empty weight. `from_g` must be the current one, which shows the effect was seen first.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TypeWeight {
    pub spool_type: String,
    pub empty_g: f64,
    #[serde(default)]
    pub from_g: Option<f64>,
}

impl LogSpools {
    pub fn spools(&self) -> Vec<i64> {
        self.events.iter().map(|event| event.spool).collect()
    }
}

const READING_SQL: &str = "INSERT INTO readings (spool_id, kind, gross_g, used_g, reservation_id, note, at, entered_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)";
const MOVE_SQL: &str = "UPDATE spools SET place_id = ?2, slot = ?3 WHERE id = ?1";
const DRY_SQL: &str = "UPDATE spools SET dried_at = ?2 WHERE id = ?1";
const RESERVE_SQL: &str = "INSERT INTO reservations (id, project, spool_id, grams, created_at) VALUES (?1, ?2, ?3, ?4, ?5)";
const RELEASE_SQL: &str =
    "UPDATE reservations SET closed_at = ?2, closed_reason = 'released' WHERE id = ?1 AND closed_at IS NULL";
/// A trigger closes the spool's reservations.
const FINISH_SQL: &str =
    "UPDATE spools SET finished_at = ?2, place_id = NULL, slot = NULL, empty_g = COALESCE(?3, empty_g) WHERE id = ?1";
const REOPEN_SQL: &str = "UPDATE spools SET finished_at = NULL, place_id = ?2, slot = ?3 WHERE id = ?1";
const CORRECT_SQL: &str = "UPDATE spools SET filament_id = ?2, spool_type_id = ?3, empty_g = ?4, home_id = ?5, lot = COALESCE(?6, lot), notes = COALESCE(?7, notes), sealed_g = ?8 WHERE id = ?1";
const TYPE_SQL: &str =
    "UPDATE spool_types SET empty_g = ?2, empty_low_g = NULL, empty_high_g = NULL, empty_source = 'measured' WHERE id = ?1";

pub fn plan(request: &LogSpools, stock: Snapshot, now: DateTime<Utc>) -> Result<Plan, String> {
    let count = request.events.len() + request.type_weights.len();
    if count == 0 || count > MAX_EVENTS {
        return Err(format!("Send 1 to {MAX_EVENTS} events at a time"));
    }
    let mut book = Book {
        stock,
        statements: Vec::new(),
        now,
    };
    let mut logged = Vec::new();
    for (index, event) in request.events.iter().enumerate() {
        let result = book.log(event);
        logged.push(result.map_err(|problem| {
            format!(
                "Event {} of {} (spool {}): {problem}",
                index + 1,
                request.events.len(),
                event.spool
            )
        })?);
    }
    let mut result = json!({ "logged": logged });
    if !request.type_weights.is_empty() {
        result["type_weights"] = request
            .type_weights
            .iter()
            .map(|change| book.reweigh_type(change))
            .collect::<Result<_, _>>()?;
    }
    Ok(Plan {
        statements: book.statements,
        result,
    })
}

/// The inventory as it stands partway through a request.
struct Book {
    stock: Snapshot,
    statements: Vec<Statement>,
    now: DateTime<Utc>,
}

/// Grams left: best, low and high.
#[derive(Clone, Copy)]
struct Left {
    best: f64,
    low: f64,
    high: f64,
}

impl Book {
    fn log(&mut self, event: &Event) -> Result<Value, String> {
        let index = self
            .stock
            .spools
            .iter()
            .position(|spool| spool.id == event.spool)
            .ok_or("There is no spool with that number")?;
        only_its_fields(event)?;
        let finished = self.stock.spools[index].finished != 0;
        match (finished, event.kind) {
            (true, Kind::Reopen | Kind::Correct) | (false, _) if event.kind != Kind::Reopen || finished => {}
            (true, _) => return Err("It's finished. Reopen it first if that's wrong".into()),
            (false, _) => return Err("It isn't finished, so it can't be reopened".into()),
        }
        let mut warnings = Vec::new();
        let mut result = Map::new();
        match event.kind {
            Kind::Weigh => self.weigh(event, index, &mut result, &mut warnings)?,
            Kind::Use => self.use_up(event, index, &mut result, &mut warnings)?,
            Kind::Move => self.relocate(event, index, MOVE_SQL, &mut warnings)?,
            Kind::Dry => {
                let at = self.time(event)?;
                self.push(DRY_SQL, vec![event.spool.into(), at.as_str().into()]);
                result.insert("dried_at".into(), at.into());
            }
            Kind::Reserve => self.reserve(event, index, &mut result, &mut warnings)?,
            Kind::Release => self.release(event, &mut result)?,
            Kind::Correct => self.correct(event, index, &mut warnings)?,
            Kind::Finish => self.finish(event, index, &mut result, &mut warnings)?,
            Kind::Reopen => self.reopen(event, index, &mut result, &mut warnings)?,
        }
        Ok(self.summary(event.kind, index, result, &warnings))
    }

    fn push(&mut self, sql: &'static str, params: Vec<crate::store::Param>) {
        self.statements.push(Statement { sql, params });
    }

    fn time(&self, event: &Event) -> Result<String, String> {
        time::parse(text(&event.at), self.now, "at")
    }

    // Weight sums. These must match the `spool_stock` view.

    fn last_scale(&self, spool: i64) -> Option<&Reading> {
        self.stock
            .readings
            .iter()
            .filter(|reading| reading.spool_id == spool && reading.gross_g.is_some())
            .max_by_key(|reading| (reading.at.as_str(), reading.id))
    }

    /// The last scale weight, less what was used after it.
    fn gross_now(&self, spool: i64) -> Option<f64> {
        let scale = self.last_scale(spool)?;
        let used: f64 = self
            .stock
            .readings
            .iter()
            .filter(|reading| reading.spool_id == spool && (reading.at.as_str(), reading.id) > (scale.at.as_str(), scale.id))
            .filter_map(|reading| reading.used_g)
            .sum();
        Some(scale.gross_g? - used)
    }

    /// The first scale weight shows what an unopened roll's spool weighs, if the label was right.
    fn guess(&self, spool: &Spool) -> Option<f64> {
        let mine = || self.stock.readings.iter().filter(|reading| reading.spool_id == spool.id);
        let first = mine()
            .filter(|reading| reading.gross_g.is_some())
            .min_by_key(|reading| (reading.at.as_str(), reading.id))?;
        let used: f64 = mine()
            .filter(|reading| (reading.at.as_str(), reading.id) < (first.at.as_str(), first.id))
            .filter_map(|reading| reading.used_g)
            .sum();
        Some(first.gross_g? - spool.sealed_g? + used)
    }

    fn empty(&self, spool: &Spool) -> Option<(f64, f64, f64)> {
        let guess = || {
            self.guess(spool)
                .filter(|guess| *guess > 0.0)
                .map(|guess| (guess, guess, guess))
        };
        self.known_empty(spool).or_else(guess)
    }

    /// Empty weights: best, lightest and heaviest.
    fn known_empty(&self, spool: &Spool) -> Option<(f64, f64, f64)> {
        if let Some(own) = spool.empty_g {
            return Some((own, own, own));
        }
        let kind = self.stock.types.iter().find(|kind| Some(kind.id) == spool.spool_type_id)?;
        let best = kind.empty_g?;
        Some((best, kind.empty_low_g.unwrap_or(best), kind.empty_high_g.unwrap_or(best)))
    }

    fn left(&self, index: usize) -> Option<Left> {
        let spool = &self.stock.spools[index];
        let Some(gross) = self.gross_now(spool.id) else {
            let left = round(spool.sealed_g? - self.used(spool.id));
            return Some(Left {
                best: left,
                low: left,
                high: left,
            });
        };
        let (best, lightest, heaviest) = self.empty(spool)?;
        Some(Left {
            best: round(gross - best),
            low: round(gross - heaviest),
            high: round(gross - lightest),
        })
    }

    fn used(&self, spool: i64) -> f64 {
        let mine = self.stock.readings.iter().filter(|reading| reading.spool_id == spool);
        mine.filter_map(|reading| reading.used_g).sum()
    }

    fn is_sealed(&self, spool: &Spool) -> bool {
        spool.sealed_g.is_some() && !self.stock.readings.iter().any(|reading| reading.spool_id == spool.id)
    }

    fn open(&self, spool: i64) -> impl Iterator<Item = &Reservation> {
        self.stock
            .reservations
            .iter()
            .filter(move |held| held.spool_id == spool && held.closed == 0)
    }

    fn reserved(&self, spool: i64) -> f64 {
        self.open(spool).map(|held| held.open_g).sum()
    }

    // One function for each kind of event.

    fn weigh(
        &mut self,
        event: &Event,
        index: usize,
        result: &mut Map<String, Value>,
        warnings: &mut Vec<String>,
    ) -> Result<(), String> {
        let gross = event.gross_g.ok_or("weigh needs gross_g, the scale weight with the spool")?;
        positive(event.gross_g, "gross_g")?;
        if let Some((_, lightest, _)) = self.known_empty(&self.stock.spools[index])
            && gross < lightest
        {
            return Err(format!(
                "{gross} g is lighter than the empty spool ({lightest} g). Check the number and the spool"
            ));
        }
        let at = self.time(event)?;
        if let Some(last) = self.last_scale(event.spool) {
            if last.at > at {
                warnings.push("It has been weighed since then, so this is kept as history and changes nothing.".into());
            } else {
                // Prints are logged at their expected weight, so this is where waste and canceled prints show up.
                let used: f64 = (self.stock.readings.iter())
                    .filter(|reading| {
                        reading.spool_id == event.spool && (&last.at, last.id) < (&reading.at, reading.id) && reading.at <= at
                    })
                    .filter_map(|reading| reading.used_g)
                    .sum();
                let was = last.gross_g.unwrap_or_default();
                let surprise = round(gross - (was - used));
                result.insert("last_weighed".into(), json!(last.at));
                if surprise < 0.0 {
                    result.insert("less_than_expected_g".into(), json!(-surprise));
                } else if surprise > 0.0 {
                    result.insert("more_than_expected_g".into(), json!(surprise));
                }
                // More than expected is normal after a canceled print. More than last time isn't.
                if gross > was + SCALE_NOISE_G {
                    warnings.push(format!(
                        "It's heavier than the {was} g it weighed last time. Check it's the right spool."
                    ));
                }
            }
        }
        let first = self.last_scale(event.spool).is_none();
        self.read(event, Some(gross), None, None, at);
        if first {
            self.opened(index, result, warnings);
        }
        Ok(())
    }

    /// An unopened roll's first weigh-in.
    fn opened(&self, index: usize, result: &mut Map<String, Value>, warnings: &mut Vec<String>) {
        let spool = &self.stock.spools[index];
        let (Some(full), Some(guess)) = (spool.sealed_g, self.guess(spool)) else {
            return;
        };
        let guess = round(guess);
        match self.known_empty(spool) {
            Some((known, ..)) if (known - guess).abs() > LABEL_GAP_G => warnings.push(format!(
                "The {full} g on the label would make the empty spool {guess} g, but it's recorded as {known} g. Check the label, the spool type and the scale."
            )),
            Some(_) => {}
            None if guess <= 0.0 => warnings.push(format!(
                "That's less than the {full} g on the label, so the empty weight can't be estimated. Was it used before this?"
            )),
            None => {
                result.insert("estimated_empty_g".into(), json!(guess));
                if guess < full * LIGHT_SPOOL {
                    warnings.push(format!("That leaves only {guess} g for the empty spool. Was it used before this?"));
                }
            }
        }
    }

    fn use_up(
        &mut self,
        event: &Event,
        index: usize,
        result: &mut Map<String, Value>,
        warnings: &mut Vec<String>,
    ) -> Result<(), String> {
        let used = event.used_g.ok_or("use needs used_g, the grams printed")?;
        positive(event.used_g, "used_g")?;
        let at = self.time(event)?;
        let mut from = None;
        if let Some(project) = text(&event.project) {
            let held =
                self.stock.reservations.iter_mut().filter(|held| {
                    held.spool_id == event.spool && held.closed == 0 && held.project.eq_ignore_ascii_case(project)
                });
            match held.max_by(|a, b| (a.open_g > 0.0).cmp(&(b.open_g > 0.0)).then(b.id.cmp(&a.id))) {
                Some(held) => {
                    held.open_g = (held.open_g - used).max(0.0);
                    from = Some(held.id);
                    result.insert("still_reserved_for_project_g".into(), json!(round(held.open_g)));
                }
                None => warnings.push(format!(
                    "Nothing on this spool was reserved for {project}. The grams used were still logged."
                )),
            }
        }
        match self.last_scale(event.spool) {
            None if self.stock.spools[index].sealed_g.is_some() => {
                if self.is_sealed(&self.stock.spools[index]) {
                    warnings.push(
                        "It hasn't been weighed since it was opened, so what's left comes from the label. Weigh it when you can."
                            .into(),
                    );
                }
            }
            None => warnings.push("It has never been weighed, so the filament left is still unknown.".into()),
            Some(scale) if scale.at > at => warnings.push(
                "It was weighed after this print, so the scale already counted it. Logged, but not subtracted again.".into(),
            ),
            Some(_) => {}
        }
        self.read(event, None, Some(used), from, at);
        if self.left(index).is_some_and(|left| left.high < 0.0) {
            warnings.push("That's more than was left, so the weight was off. Weigh it.".into());
        }
        Ok(())
    }

    fn read(&mut self, event: &Event, gross: Option<f64>, used: Option<f64>, reservation: Option<i64>, at: String) {
        let kind = if gross.is_some() { "scale" } else { "use" };
        let entered = time::stamp(self.now);
        self.push(
            READING_SQL,
            vec![
                event.spool.into(),
                kind.into(),
                gross.into(),
                used.into(),
                reservation.into(),
                text(&event.note).into(),
                at.as_str().into(),
                entered.into(),
            ],
        );
        // The database numbers readings in this same order, which is all that matters for a tie.
        let id = self.stock.readings.iter().map(|reading| reading.id).max().unwrap_or(0) + 1;
        self.stock.readings.push(Reading {
            id,
            spool_id: event.spool,
            gross_g: gross,
            used_g: used,
            at,
        });
    }

    /// Moves a spool, or brings a finished one back. "home" means its home box.
    fn relocate(&mut self, event: &Event, index: usize, sql: &'static str, warnings: &mut Vec<String>) -> Result<(), String> {
        let name = text(&event.place).ok_or("place is needed: where is it now?")?;
        let place: Place = if name.eq_ignore_ascii_case("home") {
            let home = self.stock.spools[index].home_id.ok_or("It has no home box. Name a place")?;
            let home = self
                .stock
                .places
                .iter()
                .find(|place| place.id == home)
                .ok_or("Its home box is missing")?
                .name
                .clone();
            self.stock.place(&home)?.clone()
        } else {
            self.stock.place(name)?.clone()
        };
        let slot = text(&event.slot);
        // Take it out first, so it doesn't count against its own place or slot.
        self.stock.spools[index].place_id = None;
        self.stock.spools[index].slot = None;
        add::check_place(&place, slot, &self.stock, warnings)?;
        self.stock.spools[index].place_id = Some(place.id);
        self.stock.spools[index].slot = slot.map(Into::into);
        self.push(sql, vec![event.spool.into(), place.id.into(), slot.into()]);
        Ok(())
    }

    fn reserve(
        &mut self,
        event: &Event,
        index: usize,
        result: &mut Map<String, Value>,
        warnings: &mut Vec<String>,
    ) -> Result<(), String> {
        let project = required(event.project.as_deref().unwrap_or_default(), "project")?;
        let grams = event.reserve_g.ok_or("reserve needs reserve_g, the grams to set aside")?;
        positive(event.reserve_g, "reserve_g")?;
        let left = self
            .left(index)
            .ok_or("The filament left is unknown, so it can't be reserved. Weigh it, or find its empty weight")?;
        let free = round(left.best - self.reserved(event.spool));
        if grams > free {
            return Err(format!("Only {} g is free to reserve", free.max(0.0)));
        }
        if grams > left.low - self.reserved(event.spool) {
            warnings.push("It may hold less than that, because its empty weight isn't certain.".into());
        }
        let id = self.stock.next_reservation;
        self.stock.next_reservation += 1;
        let at = time::stamp(self.now);
        self.push(
            RESERVE_SQL,
            vec![id.into(), project.into(), event.spool.into(), grams.into(), at.into()],
        );
        self.stock.reservations.push(Reservation {
            id,
            project: project.into(),
            spool_id: event.spool,
            closed: 0,
            open_g: grams,
        });
        result.insert("project".into(), project.into());
        Ok(())
    }

    fn release(&mut self, event: &Event, result: &mut Map<String, Value>) -> Result<(), String> {
        let project = required(event.project.as_deref().unwrap_or_default(), "project")?;
        let held: Vec<i64> = self
            .open(event.spool)
            .filter(|held| held.project.eq_ignore_ascii_case(project))
            .map(|held| held.id)
            .collect();
        if held.is_empty() {
            let projects: Vec<_> = self.open(event.spool).map(|held| held.project.as_str()).collect();
            return Err(if projects.is_empty() {
                "Nothing on it is reserved".into()
            } else {
                format!("Nothing is reserved for {project}. It has: {}", projects.join(", "))
            });
        }
        let at = time::stamp(self.now);
        let released: f64 = self
            .open(event.spool)
            .filter(|open| held.contains(&open.id))
            .map(|open| open.open_g)
            .sum();
        for id in &held {
            self.push(RELEASE_SQL, vec![(*id).into(), at.as_str().into()]);
        }
        self.stock.reservations.retain(|open| !held.contains(&open.id));
        result.insert("released_g".into(), json!(round(released)));
        Ok(())
    }

    fn correct(&mut self, event: &Event, index: usize, warnings: &mut Vec<String>) -> Result<(), String> {
        let fix = event.fix.clone().unwrap_or_default();
        if fix == Fix::default() && event.empty_g.is_none() {
            return Err("correct needs fix or empty_g".into());
        }
        positive(event.empty_g, "empty_g")?;
        positive(fix.diameter_mm, "diameter_mm")?;
        let mut spool = self.stock.spools[index].clone();

        let is = self
            .stock
            .filaments
            .iter()
            .find(|known| known.id == spool.filament_id)
            .cloned()
            .ok_or("Its filament is missing")?;
        let keep = |new: &Option<String>, old: &str| text(new).unwrap_or(old).to_owned();
        let wanted = NewSpool {
            brand: keep(&fix.brand, &is.brand),
            line: Some(keep(&fix.line, &is.line)),
            material: keep(&fix.material, &is.material),
            color: keep(&fix.color, &is.color),
            diameter_mm: Some(fix.diameter_mm.unwrap_or(is.diameter_mm)),
            ..NewSpool::default()
        };
        spool.filament_id = add::filament(&wanted, &mut self.stock, &mut self.statements)?.id;
        if let Some(name) = text(&fix.spool_type) {
            spool.spool_type_id = Some(self.type_named(name)?);
        }
        if let Some(name) = text(&fix.home) {
            let home = self.stock.place(name)?;
            if matches!(home.kind, PlaceKind::Printer | PlaceKind::Ams) {
                return Err(format!("{} can't be a home. Use a box, dryer or shelf", home.name));
            }
            spool.home_id = Some(home.id);
        }
        positive(fix.sealed_g, "sealed_g")?;
        if fix.sealed_g.is_some() && spool.sealed_g.is_none() {
            return Err("It wasn't added as a sealed roll, so it has no label weight to fix".into());
        }
        spool.sealed_g = fix.sealed_g.or(spool.sealed_g);
        spool.empty_g = event.empty_g.or(spool.empty_g);
        if let Some(lot) = text(&fix.lot) {
            spool.lot = Some(lot.into());
        }
        self.push(
            CORRECT_SQL,
            vec![
                spool.id.into(),
                spool.filament_id.into(),
                spool.spool_type_id.into(),
                spool.empty_g.into(),
                spool.home_id.into(),
                text(&fix.lot).into(),
                text(&fix.notes).into(),
                spool.sealed_g.into(),
            ],
        );
        self.stock.spools[index] = spool;
        if self.left(index).is_some_and(|left| left.high < 0.0) {
            warnings.push("Its last weight is lighter than that empty spool, so one of them is wrong. Weigh it again.".into());
        }
        Ok(())
    }

    fn finish(
        &mut self,
        event: &Event,
        index: usize,
        result: &mut Map<String, Value>,
        warnings: &mut Vec<String>,
    ) -> Result<(), String> {
        positive(event.empty_g, "empty_g")?;
        let at = self.time(event)?;
        if self.left(index).is_some_and(|left| left.low > NEARLY_EMPTY_G) {
            let left = self.left(index).map_or(0.0, |left| left.best);
            warnings.push(format!(
                "The last figures said about {left} g was left. Check it's the right spool."
            ));
        }
        let unmet: Vec<_> = self
            .open(event.spool)
            .filter(|held| held.open_g > 0.0)
            .map(|held| json!({ "project": held.project, "still_needs_g": round(held.open_g) }))
            .collect();
        if !unmet.is_empty() {
            result.insert("projects_short".into(), unmet.into());
        }
        self.push(FINISH_SQL, vec![event.spool.into(), at.into(), event.empty_g.into()]);
        for held in self.stock.reservations.iter_mut().filter(|held| held.spool_id == event.spool) {
            held.closed = 1;
        }
        let spool = &mut self.stock.spools[index];
        (spool.finished, spool.place_id, spool.slot) = (1, None, None);
        spool.empty_g = event.empty_g.or(spool.empty_g);
        let spool = spool.clone();

        let others: Vec<i64> = self
            .stock
            .active()
            .filter(|other| other.filament_id == spool.filament_id)
            .map(|other| other.id)
            .collect();
        result.insert("same_filament_left".into(), others.into());
        if let Some(measured) = event.empty_g {
            let suggestion = match spool
                .spool_type_id
                .and_then(|id| self.stock.types.iter().find(|kind| kind.id == id))
            {
                Some(kind) if kind.empty_g == Some(measured) => None,
                Some(kind) => Some(self.effect(kind.id, measured)),
                None => Some(json!(
                    "This spool has no type. When adding another like it, use new_spool_types with this empty weight."
                )),
            };
            if let Some(suggestion) = suggestion {
                result.insert("suggested_type_weight".into(), suggestion);
            }
        }
        Ok(())
    }

    fn reopen(
        &mut self,
        event: &Event,
        index: usize,
        result: &mut Map<String, Value>,
        warnings: &mut Vec<String>,
    ) -> Result<(), String> {
        self.relocate(event, index, REOPEN_SQL, warnings)?;
        self.stock.spools[index].finished = 0;
        let lost: Vec<_> = self
            .stock
            .reservations
            .iter()
            .filter(|held| held.spool_id == event.spool && held.closed != 0)
            .map(|held| json!({ "project": held.project, "g": round(held.open_g) }))
            .collect();
        if !lost.is_empty() {
            result.insert("reservations_not_restored".into(), lost.into());
        }
        self.stock
            .reservations
            .retain(|held| held.spool_id != event.spool || held.closed == 0);
        Ok(())
    }

    // Shared empty weights.

    fn type_named(&self, name: &str) -> Result<i64, String> {
        self.stock
            .types
            .iter()
            .find(|kind| kind.name.eq_ignore_ascii_case(name))
            .map(|kind| kind.id)
            .ok_or_else(|| {
                let known: Vec<_> = self.stock.types.iter().map(|kind| kind.name.as_str()).collect();
                format!("There is no spool type \"{name}\". Known types: {}", known.join("; "))
            })
    }

    /// What a new shared empty weight would do to every spool that relies on it.
    fn effect(&self, id: i64, empty: f64) -> Value {
        let Some(kind) = self.stock.types.iter().find(|kind| kind.id == id) else {
            return Value::Null;
        };
        let changes: Vec<_> = self
            .stock
            .active()
            .filter(|spool| spool.spool_type_id == Some(id) && spool.empty_g.is_none())
            .filter_map(|spool| {
                let known = self.stock.readings.iter().any(|reading| reading.spool_id == spool.id);
                let gross = if known {
                    self.gross_now(spool.id)
                } else {
                    self.stock.gross.iter().find(|row| row.spool_id == spool.id)?.gross_g
                }?;
                let after = round(gross - empty);
                let mut change =
                    json!({ "spool": spool.id, "from_g": kind.empty_g.map(|was| round(gross - was)), "to_g": after });
                let reserved = self.reserved(spool.id);
                if after < 0.0 {
                    change["problem"] = json!("below zero");
                } else if after < reserved {
                    change["problem"] = json!(format!("less than the {} g reserved", round(reserved)));
                }
                Some(change)
            })
            .collect();
        let mut effect = json!({ "spool_type": kind.name, "from_g": kind.empty_g, "empty_g": empty, "spools": changes });
        if kind.empty_g.is_some_and(|was| (was - empty).abs() > DIFFERENT_DESIGN_G) {
            effect["warning"] = json!(format!(
                "That differs by more than {DIFFERENT_DESIGN_G} g, so this may be a different spool design."
            ));
        }
        effect
    }

    fn reweigh_type(&mut self, change: &TypeWeight) -> Result<Value, String> {
        positive(Some(change.empty_g), "empty_g")?;
        let id = self.type_named(change.spool_type.trim())?;
        let effect = self.effect(id, change.empty_g);
        let index = self
            .stock
            .types
            .iter()
            .position(|kind| kind.id == id)
            .ok_or("The spool type is missing")?;
        if self.stock.types[index].empty_g != change.from_g {
            return Err(format!(
                "This changes several spools at once, so show Mike the effect and get his yes first: {effect}. Then repeat it with from_g set to the current empty weight"
            ));
        }
        self.push(TYPE_SQL, vec![id.into(), change.empty_g.into()]);
        let kind = &mut self.stock.types[index];
        (kind.empty_g, kind.empty_low_g, kind.empty_high_g) = (Some(change.empty_g), None, None);
        Ok(effect)
    }

    fn summary(&self, kind: Kind, index: usize, mut result: Map<String, Value>, warnings: &[String]) -> Value {
        let spool = &self.stock.spools[index];
        let place = |id: Option<i64>| {
            id.and_then(|id| self.stock.places.iter().find(|place| place.id == id))
                .map(|place| place.name.clone())
        };
        let filament = self
            .stock
            .filaments
            .iter()
            .find(|known| known.id == spool.filament_id)
            .map(add::name);
        result.insert("spool".into(), spool.id.into());
        result.insert("kind".into(), json!(kind));
        result.insert("filament".into(), json!(filament));
        if spool.finished != 0 {
            result.insert("finished".into(), true.into());
        } else {
            if self.is_sealed(spool) {
                result.insert("sealed".into(), true.into());
            }
            let left = self.left(index);
            result.insert("remaining_g".into(), json!(left.map(|left| left.best)));
            if let Some(left) = left.filter(|left| left.low != left.high) {
                result.insert("remaining_low_g".into(), json!(left.low));
                result.insert("remaining_high_g".into(), json!(left.high));
            }
            let reserved = round(self.reserved(spool.id));
            if reserved > 0.0 {
                result.insert("reserved_g".into(), json!(reserved));
            }
            result.insert("place".into(), json!(place(spool.place_id)));
            result.insert("slot".into(), json!(spool.slot));
            result.insert("home".into(), json!(place(spool.home_id)));
        }
        let mut warnings = warnings.to_vec();
        if spool.finished == 0 && self.left(index).is_some_and(|left| left.best < self.reserved(spool.id)) {
            warnings.push("More is reserved on it than is left.".into());
        }
        result.insert("warnings".into(), json!(warnings));
        result.retain(|_, value| !value.is_null() && value.as_array().is_none_or(|list| !list.is_empty()));
        Value::Object(result)
    }
}

/// Refuses a field that the event would ignore, so nothing Claude sends is quietly dropped.
fn only_its_fields(event: &Event) -> Result<(), String> {
    let given = [
        ("gross_g", event.gross_g.is_some()),
        ("used_g", event.used_g.is_some()),
        ("reserve_g", event.reserve_g.is_some()),
        ("empty_g", event.empty_g.is_some()),
        ("project", event.project.is_some()),
        ("place", event.place.is_some()),
        ("slot", event.slot.is_some()),
        ("at", event.at.is_some()),
        ("note", event.note.is_some()),
        ("fix", event.fix.is_some()),
    ];
    let allowed: &[&str] = match event.kind {
        Kind::Weigh => &["gross_g", "at", "note"],
        Kind::Use => &["used_g", "project", "at", "note"],
        Kind::Move | Kind::Reopen => &["place", "slot"],
        Kind::Dry => &["at"],
        Kind::Reserve => &["reserve_g", "project"],
        Kind::Release => &["project"],
        Kind::Correct => &["fix", "empty_g"],
        Kind::Finish => &["empty_g", "at"],
    };
    match given.iter().find(|(field, given)| *given && !allowed.contains(field)) {
        Some((field, _)) => Err(format!(
            "{field} doesn't go with this kind of event. It takes: {}",
            allowed.join(", ")
        )),
        None => Ok(()),
    }
}

pub fn definition() -> Value {
    let text = |about: &str| json!({ "type": "string", "description": about });
    let grams = |about: &str| json!({ "type": "number", "exclusiveMinimum": 0, "description": about });
    json!({
        "name": "log_spools",
        "title": "Log spool changes",
        "description": "Record what happened to Mike's filament spools: weighed one, printed with one, moved one, dried one, \
            set some aside for a project, used one up, or fixed a mistake. Spools are named by sticker number, so use find_spools first if he gives a color. \
            Events happen in order, and all are saved or none. Tell him what's left and any warnings.\n\
            - weigh: gross_g, when it isn't printing. less_than_expected_g or more_than_expected_g is waste, or a canceled print, since the last weigh-in. \
            For a roll that was sealed, weigh it once it's out of the bag and before its first print. That gives estimated_empty_g, which comes from the label, so don't use it for a shared empty weight\n\
            - use: used_g, the expected grams from the slicer. Log this when you send a print to the printer, for every spool it uses, and don't log it again when it ends. \
            Add project if the filament was reserved. A failed or canceled print doesn't need undoing, because the next weigh-in corrects it\n- move: place, or \"home\"\n- dry: when it was dried\n\
            - reserve: reserve_g and project\n- release: project, to free what it held\n\
            - finish: the spool is used up. Add empty_g if he weighed the empty spool\n- reopen: undo a finish, with place\n\
            - correct: fix for wrong details, or empty_g for this spool's own empty weight\n\
            type_weights changes the empty weight shared by every spool of a type. Always show him the effect and get a yes first.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "key": text("Unique text for this call. Reuse it only to retry the same call. Required unless dry_run"),
                "dry_run": { "type": "boolean", "description": "True to see what would happen without saving" },
                "events": {
                    "type": "array", "maxItems": MAX_EVENTS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "spool": { "type": "integer", "description": "The number on its sticker" },
                            "kind": { "type": "string", "enum": ["weigh", "use", "move", "dry", "reserve", "release", "correct", "finish", "reopen"] },
                            "gross_g": grams("Scale weight, spool included"),
                            "used_g": grams("Grams the print uses, including purge and supports"),
                            "reserve_g": grams("Grams to set aside"),
                            "empty_g": grams("Measured weight of this empty spool"),
                            "project": text("Project name, for use, reserve and release"),
                            "place": text("Where it is now, such as \"PolyDryer 2\", or \"home\""),
                            "slot": text("Slot in the AMS or printer"),
                            "at": text("When it happened, with a UTC offset. Now if left out. For a print, when it was sent"),
                            "note": text("For a print, always say what was printed"),
                            "fix": {
                                "type": "object",
                                "description": "Right values for a correct event",
                                "properties": {
                                    "brand": text(""), "line": text(""), "material": text(""), "color": text(""),
                                    "diameter_mm": { "type": "number" },
                                    "sealed_g": grams("Net grams on a sealed roll's label"),
                                    "spool_type": text("Name of a known empty spool design"),
                                    "home": text("The box it belongs in"),
                                    "lot": text(""), "notes": text("Replaces the notes")
                                },
                                "additionalProperties": false
                            }
                        },
                        "required": ["spool", "kind"],
                        "additionalProperties": false
                    }
                },
                "type_weights": {
                    "type": "array", "maxItems": MAX_EVENTS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "spool_type": text("Name of a known empty spool design"),
                            "empty_g": grams("The measured empty weight"),
                            "from_g": { "type": "number", "description": "The current empty weight. Leave it out to see the effect without changing anything" }
                        },
                        "required": ["spool_type", "empty_g"],
                        "additionalProperties": false
                    }
                }
            },
            "additionalProperties": false
        },
        "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false }
    })
}
