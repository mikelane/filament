//! Runs the real migrations and queries against in-memory SQLite.

use filament_core::places::{FIND_PLACES_SQL, PlaceKind, PlaceRow, describe};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

fn database() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("PRAGMA foreign_keys = ON").unwrap();
    db.execute_batch(include_str!("../../../migrations/0001_baseline.sql"))
        .unwrap();
    db.execute_batch(include_str!("../../../migrations/0002_boxes.sql")).unwrap();
    db
}

fn find(db: &Connection, name: Option<&str>, kind: Option<PlaceKind>, beads_due: bool) -> Value {
    let mut statement = db.prepare(FIND_PLACES_SQL).unwrap();
    let rows = statement
        .query_map(params![name, kind.map(PlaceKind::as_str), beads_due], |row| {
            let kind: String = row.get("kind")?;
            Ok(PlaceRow {
                name: row.get("name")?,
                kind: serde_json::from_value(json!(kind)).unwrap(),
                capacity: row.get("capacity")?,
                spools_here: row.get("spools_here")?,
                spools_away: row.get("spools_away")?,
                beads: row.get("beads")?,
                beads_changed_at: row.get("beads_changed_at")?,
                beads_due: row.get("beads_due")?,
                last_rh_pct: row.get("last_rh_pct")?,
                last_rh_at: row.get("last_rh_at")?,
                spools: row.get("spools")?,
            })
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    describe(rows).unwrap()
}

#[test]
fn filters() {
    let db = database();
    assert_eq!(find(&db, None, None, false)["count"], 34);
    assert_eq!(find(&db, None, Some(PlaceKind::Box), false)["count"], 24);
    assert_eq!(find(&db, Some("polydryer"), None, false)["count"], 5);
    assert_eq!(find(&db, Some("Box 99"), None, false)["count"], 0);
    assert_eq!(find(&db, Some("%"), None, false)["count"], 0);
    assert_eq!(find(&db, None, None, true)["count"], 0);
}

#[test]
fn an_exact_name_wins() {
    let found = find(&database(), Some("box 1"), None, false);
    assert_eq!(
        found["places"],
        json!([{ "name": "Box 1", "kind": "box", "capacity": 4, "spools_here": 0, "spools_away": 0 }])
    );
}

#[test]
fn shows_spools_and_beads() {
    let db = database();
    db.execute_batch(
        "INSERT INTO filaments (brand, material, color) VALUES ('Protopasta', 'HTPLA', 'Fluorescent Pink');
         INSERT INTO spools (filament_id, spool_type_id, place_id, slot, home_id)
           SELECT 1, 4, a.id, '1', b.id FROM places a, places b WHERE a.name = 'AMS' AND b.name = 'Box 3';
         INSERT INTO readings (spool_id, kind, gross_g) VALUES (1, 'scale', 657);
         UPDATE places SET beads_days = 30 WHERE name = 'Box 3';
         INSERT INTO place_events (place_id, kind, at) SELECT id, 'beads_changed', '2020-01-01T00:00:00Z' FROM places WHERE name = 'Box 3';",
    )
    .unwrap();
    let ams = find(&db, Some("AMS"), None, false);
    assert_eq!(
        ams["places"][0]["spools"],
        json!([{ "spool": 1, "filament": "Protopasta HTPLA Fluorescent Pink", "slot": "1", "remaining_g": 497.0, "problem": null }])
    );
    let due = find(&db, None, None, true);
    assert_eq!(
        (&due["count"], &due["places"][0]["name"], &due["places"][0]["spools_away"]),
        (&json!(1), &json!("Box 3"), &json!(1))
    );
    assert_eq!(due["places"][0]["beads_due"], "2020-01-31");
}
