//! Every D1 call. The Rust bindings for D1 are still alpha, so they stay in this one file.

use filament_core::mcp::Tool;
use filament_core::places::{self, FindPlaces, PlaceRow};
use filament_core::print::{self, Held};
use filament_core::spools::{self, SpoolRow};
use filament_core::store::{self, NextId, Operation, Param, Plan, Snapshot, Statement};
use filament_core::{add, log, save, time};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use worker::{D1Database, D1PreparedStatement, D1Type, Date, Env, js_sys};

pub enum ToolError {
    /// The request can't be done. Claude sees why.
    Refused(String),
    /// Something broke. The details go to the logs.
    Fault(worker::Error),
}

impl From<worker::Error> for ToolError {
    fn from(error: worker::Error) -> Self {
        Self::Fault(error)
    }
}

impl From<serde_json::Error> for ToolError {
    fn from(error: serde_json::Error) -> Self {
        Self::Fault(error.into())
    }
}

type Outcome<T> = Result<T, ToolError>;

pub async fn run(tool: Tool, env: &Env) -> Outcome<Value> {
    let db = env.d1("DB")?;
    let now = time::from_millis(Date::now().as_millis());
    let name = tool.name();
    match tool {
        Tool::FindPlaces(filter) => Ok(places::describe(find_places(&db, &filter).await?)?),
        Tool::FindSpools(filter) => {
            let rows: Vec<SpoolRow> = db.prepare(spools::SPOOLS_SQL).all().await?.results()?;
            Ok(spools::find(rows, &filter))
        }
        Tool::PlanPrint(request) => {
            let results = db
                .batch(vec![db.prepare(spools::SPOOLS_SQL), db.prepare(print::HELD_SQL)])
                .await?;
            let [spools, held] = results.as_slice() else {
                return Err(ToolError::Fault("missing plan result".into()));
            };
            print::plan(&request, &spools.results::<SpoolRow>()?, &held.results::<Held>()?).map_err(ToolError::Refused)
        }
        Tool::AddSpools(request) => {
            write(&db, name, request.key.as_deref(), request.dry_run, &request, &[], |stock| {
                add::plan(&request, stock, now)
            })
            .await
        }
        Tool::LogSpools(request) => {
            write(
                &db,
                name,
                request.key.as_deref(),
                request.dry_run,
                &request,
                &request.spools(),
                |stock| log::plan(&request, stock, now),
            )
            .await
        }
        Tool::SavePlaces(request) => {
            let mut result = write(&db, name, request.key.as_deref(), request.dry_run, &request, &[], |stock| {
                save::plan(&request, stock, now)
            })
            .await?;
            if !request.dry_run {
                result["now"] = touched(&db, &result).await?;
            }
            Ok(result)
        }
    }
}

/// Runs a write once. Its key, request and result are saved in the same batch as its changes.
async fn write<T: Serialize>(
    db: &D1Database,
    tool: &str,
    key: Option<&str>,
    dry_run: bool,
    request: &T,
    spools: &[i64],
    plan: impl FnOnce(Snapshot) -> Result<Plan, String>,
) -> Outcome<Value> {
    // Written back out from the parsed request, so spacing and field order don't matter.
    let request = serde_json::to_string(request)?;
    if dry_run {
        let mut result = plan(snapshot(db, spools).await?).map_err(ToolError::Refused)?.result;
        result["dry_run"] = true.into();
        result["key"] = new_key(tool).into();
        return Ok(result);
    }
    let key = key
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .ok_or_else(|| ToolError::Refused("key is required to save. Nothing was saved.".into()))?;
    if let Some(earlier) = operation(db, key).await? {
        return earlier.replay(tool, &request).map_err(ToolError::Refused);
    }

    let Plan { statements, result } = plan(snapshot(db, spools).await?)
        .map_err(|problem| ToolError::Refused(format!("{}. Nothing was saved.", problem.trim_end_matches('.'))))?;
    let at = time::stamp(time::from_millis(Date::now().as_millis()));
    let record = Statement {
        sql: store::SAVE_OPERATION_SQL,
        params: vec![
            key.into(),
            tool.into(),
            request.as_str().into(),
            result.to_string().into(),
            at.into(),
        ],
    };
    let batch = std::iter::once(&record)
        .chain(&statements)
        .map(|statement| prepare(db, statement))
        .collect::<worker::Result<Vec<_>>>()?;
    let saved = db
        .batch(batch)
        .await
        .and_then(|results| match results.iter().find_map(|result| result.error()) {
            Some(error) => Err(error.into()),
            None => Ok(()),
        });
    match saved {
        Ok(()) => Ok(result),
        Err(error) => {
            // The same call may have been saved a moment earlier, by a retry that overlapped this one.
            if let Some(earlier) = operation(db, key).await? {
                return earlier.replay(tool, &request).map_err(ToolError::Refused);
            }
            Err(store::refusal(&error.to_string()).map_or(ToolError::Fault(error), ToolError::Refused))
        }
    }
}

fn prepare(db: &D1Database, statement: &Statement) -> worker::Result<D1PreparedStatement> {
    let values: Vec<D1Type> = statement
        .params
        .iter()
        .map(|param| match param {
            Param::Null => D1Type::Null,
            // JavaScript has one number type, so whole numbers go as reals. SQLite stores them by column type.
            Param::Int(value) => D1Type::Real(*value as f64),
            Param::Real(value) => D1Type::Real(*value),
            Param::Text(value) => D1Type::Text(value),
        })
        .collect();
    db.prepare(statement.sql).bind_refs(&values)
}

async fn operation(db: &D1Database, key: &str) -> worker::Result<Option<Operation>> {
    db.prepare(store::FIND_OPERATION_SQL)
        .bind_refs(&D1Type::Text(key))?
        .first(None)
        .await
}

/// The state a plan works from, with the weight history of the spools it touches.
async fn snapshot(db: &D1Database, spools: &[i64]) -> worker::Result<Snapshot> {
    let mut statements: Vec<_> = store::SNAPSHOT_SQL.iter().map(|sql| db.prepare(*sql)).collect();
    let spools = serde_json::to_string(spools)?;
    statements.push(db.prepare(store::READINGS_SQL).bind_refs(&D1Type::Text(&spools))?);
    let results = db.batch(statements).await?;
    fn rows<T: DeserializeOwned>(result: Option<&worker::D1Result>) -> worker::Result<Vec<T>> {
        result.ok_or("missing snapshot result")?.results()
    }
    let next: Vec<NextId> = rows(results.get(5))?;
    Ok(Snapshot {
        filaments: rows(results.first())?,
        types: rows(results.get(1))?,
        places: rows(results.get(2))?,
        spools: rows(results.get(3))?,
        reservations: rows(results.get(4))?,
        next_reservation: next.first().map_or(1, |next| next.id),
        gross: rows(results.get(6))?,
        readings: rows(results.get(7))?,
    })
}

async fn find_places(db: &D1Database, filter: &FindPlaces) -> worker::Result<Vec<PlaceRow>> {
    let name = filter.name.as_deref().map(str::trim).filter(|name| !name.is_empty());
    db.prepare(places::FIND_PLACES_SQL)
        .bind_refs(&[
            name.map_or(D1Type::Null, D1Type::Text),
            filter.kind.map_or(D1Type::Null, |kind| D1Type::Text(kind.as_str())),
            D1Type::Integer(filter.beads_due.unwrap_or(false).into()),
        ])?
        .all()
        .await?
        .results()
}

/// The places a save touched, as they stand now.
async fn touched(db: &D1Database, result: &Value) -> Outcome<Value> {
    let list = |field: &str| result[field].as_array().cloned().unwrap_or_default();
    let mut names = [list("added"), list("changed")].concat();
    names.extend(list("recorded").iter().map(|event| event["place"].clone()));
    let mut rows = find_places(db, &FindPlaces::default()).await?;
    rows.retain(|row| names.iter().any(|name| name == row.name.as_str()));
    Ok(places::describe(rows)?["places"].take())
}

fn new_key(tool: &str) -> String {
    let random = (js_sys::Math::random() * 1e9) as u32;
    format!("{tool}-{:x}-{random:x}", Date::now().as_millis())
}
