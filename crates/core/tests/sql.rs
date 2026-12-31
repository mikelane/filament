//! Runs the real migrations and queries against in-memory SQLite.

use chrono::{DateTime, Utc};
use filament_core::places::{FIND_PLACES_SQL, PlaceKind, describe};
use filament_core::spools::{self, SPOOLS_SQL};
use filament_core::store::{Param, Plan, SNAPSHOT_SQL, Snapshot};
use filament_core::{add, save};
use rusqlite::{Connection, params, types::ValueRef};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

fn database() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("PRAGMA foreign_keys = ON").unwrap();
    db.execute_batch(include_str!("../../../migrations/0001_baseline.sql"))
        .unwrap();
    db.execute_batch(include_str!("../../../migrations/0002_boxes.sql")).unwrap();
    db
}

fn rows<T: DeserializeOwned>(db: &Connection, sql: &str, params: impl rusqlite::Params) -> Vec<T> {
    let mut statement = db.prepare(sql).unwrap();
    let names: Vec<String> = statement.column_names().iter().map(|name| name.to_string()).collect();
    let mut rows = statement.query(params).unwrap();
    let mut found = Vec::new();
    while let Some(row) = rows.next().unwrap() {
        let fields = names.iter().enumerate().map(|(index, name)| {
            let value = match row.get_ref(index).unwrap() {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(value) => json!(value),
                ValueRef::Real(value) => json!(value),
                ValueRef::Text(value) => json!(std::str::from_utf8(value).unwrap()),
                ValueRef::Blob(_) => panic!("no blobs here"),
            };
            (name.clone(), value)
        });
        found.push(serde_json::from_value(Value::Object(fields.collect())).unwrap());
    }
    found
}

fn find(db: &Connection, name: Option<&str>, kind: Option<PlaceKind>, beads_due: bool) -> Value {
    describe(rows(
        db,
        FIND_PLACES_SQL,
        params![name, kind.map(PlaceKind::as_str), beads_due],
    ))
    .unwrap()
}

fn spools(db: &Connection, filter: Value) -> Value {
    spools::find(rows(db, SPOOLS_SQL, []), &serde_json::from_value(filter).unwrap())
}

fn snapshot(db: &Connection) -> Snapshot {
    let [filaments, types, places, spools] = SNAPSHOT_SQL;
    Snapshot {
        filaments: rows(db, filaments, []),
        types: rows(db, types, []),
        places: rows(db, places, []),
        spools: rows(db, spools, []),
    }
}

/// Saves a plan the way the Worker does: everything in one transaction.
fn save(db: &mut Connection, plan: Plan) -> Result<Value, String> {
    let batch = db.transaction().unwrap();
    for statement in &plan.statements {
        let values = statement.params.iter().map(|param| match param {
            Param::Null => rusqlite::types::Value::Null,
            Param::Int(value) => rusqlite::types::Value::Real(*value as f64),
            Param::Real(value) => rusqlite::types::Value::Real(*value),
            Param::Text(value) => rusqlite::types::Value::Text(value.clone()),
        });
        batch
            .execute(statement.sql, rusqlite::params_from_iter(values))
            .map_err(|error| error.to_string())?;
    }
    batch.commit().unwrap();
    Ok(plan.result)
}

fn now() -> DateTime<Utc> {
    "2026-12-31T16:00:00Z".parse().unwrap()
}

fn add(db: &mut Connection, request: Value) -> Result<Value, String> {
    let plan = add::plan(&serde_json::from_value(request).unwrap(), snapshot(db), now())?;
    save(db, plan)
}

fn save_places(db: &mut Connection, request: Value) -> Result<Value, String> {
    let plan = save::plan(&serde_json::from_value(request).unwrap(), snapshot(db), now())?;
    save(db, plan)
}

fn first_six() -> Value {
    json!({ "spools": [
        { "brand": "MatterHackers", "line": "Build", "material": "PLA", "color": "Red", "gross_g": 480, "spool_type": "MatterHackers Build" },
        { "brand": "MatterHackers", "line": "Pro", "material": "PLA", "color": "Teal Blue", "gross_g": 377, "lot": "27391" },
        { "brand": "MatterHackers", "line": "Pro", "material": "PLA", "color": "Electric Yellow", "gross_g": 751, "lot": "25639" },
        { "brand": "Overture", "material": "PETG", "color": "Green", "gross_g": 344, "spool_type": "Overture black plastic" },
        { "brand": "MatterHackers", "line": "Build", "material": "PLA", "color": "Blue", "gross_g": 613, "spool_type": "MatterHackers Build" },
        { "brand": "Protopasta", "material": "HTPLA", "color": "Fluorescent Pink", "gross_g": 657, "spool_type": "Protopasta white plastic, 500 g" }
    ] })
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

#[test]
fn the_first_six_spools() {
    let mut db = database();
    let added = add(&mut db, first_six()).unwrap()["added"].clone();
    let of = |field: &str| {
        added
            .as_array()
            .unwrap()
            .iter()
            .map(|spool| spool[field].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(of("spool"), [1, 2, 3, 4, 5, 6].map(|n| json!(n)));
    assert_eq!(
        of("remaining_g"),
        [
            json!(268.0),
            json!(null),
            json!(null),
            json!(109.0),
            json!(401.0),
            json!(497.0)
        ]
    );
    assert_eq!(
        (&added[3]["remaining_low_g"], &added[3]["remaining_high_g"]),
        (&json!(95.0), &json!(109.0))
    );
    // PLA stays together until Box 1 has its four. The others start boxes of their own.
    assert_eq!(
        of("home"),
        ["Box 1", "Box 1", "Box 1", "Box 2", "Box 1", "Box 3"].map(|name| json!(name))
    );
    assert_eq!(of("place"), of("home"));
    assert_eq!(
        added[1]["warnings"][0],
        "Its empty spool weight is unknown, so the filament left is unknown."
    );

    // The views agree with what the tool promised.
    let stored = spools(&db, json!({}));
    assert_eq!(stored["count"], 6);
    assert_eq!(
        stored["spools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|spool| spool["remaining_g"].clone())
            .collect::<Vec<_>>(),
        of("remaining_g")
    );
    assert_eq!(stored["spools"][1]["problem"], "empty weight unknown");
    assert_eq!(stored["spools"][0]["last_weighed"], "2026-12-31T16:00:00Z");
}

#[test]
fn searching_spools() {
    let mut db = database();
    add(&mut db, first_six()).unwrap();
    let numbers = |filter: Value| {
        spools(&db, filter)["spools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|spool| spool["spool"].as_i64().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(numbers(json!({ "text": "pink" })), [6]);
    assert_eq!(numbers(json!({ "text": "BLUE matterhackers" })), [2, 5]);
    assert_eq!(numbers(json!({ "material": "pla" })), [1, 2, 3, 5]);
    assert_eq!(numbers(json!({ "place": "box 1" })), [1, 2, 3, 5]);
    assert_eq!(numbers(json!({ "min_g": 200 })), [1, 5, 6]);
    assert_eq!(numbers(json!({ "text": "27391" })), [2]);
    assert_eq!(numbers(json!({ "text": "purple" })), [0i64; 0]);
    db.execute_batch("UPDATE spools SET finished_at = '2026-12-31T17:00:00Z', place_id = NULL WHERE id = 6")
        .unwrap();
    let numbers = |filter: Value| {
        spools(&db, filter)["spools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|spool| spool["spool"].as_i64().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(numbers(json!({ "text": "pink" })), [0i64; 0]);
    assert_eq!(numbers(json!({ "finished": true })), [6]);
    assert_eq!(numbers(json!({ "spool": 6 })), [6]);
}

#[test]
fn numbers_are_never_reused_and_filaments_are_shared() {
    let mut db = database();
    add(&mut db, first_six()).unwrap();
    db.execute_batch("UPDATE spools SET finished_at = '2026-12-31T17:00:00Z', place_id = NULL WHERE id = 6")
        .unwrap();
    let again = add(&mut db, json!({ "spools": [{ "brand": "protopasta", "material": "htpla", "color": "fluorescent pink", "gross_g": 700, "spool_type": "protopasta white plastic, 500 g" }] })).unwrap();
    assert_eq!(
        (&again["added"][0]["spool"], &again["added"][0]["same_filament"]),
        (&json!(7), &json!([]))
    );
    assert_eq!(rows::<Value>(&db, "SELECT count(*) AS n FROM filaments", [])[0]["n"], 6);
}

#[test]
fn placing_new_spools() {
    let mut db = database();
    let spool = |extra: Value| {
        let mut spool = json!({ "brand": "A", "material": "PLA", "color": "Red" });
        spool.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        json!({ "spools": [spool] })
    };
    let first = add(&mut db, spool(json!({ "place": "ams", "slot": "1", "lot": "L1" }))).unwrap()["added"][0].clone();
    assert_eq!((&first["place"], &first["home"]), (&json!("AMS"), &json!("Box 1")));
    let twin = add(&mut db, spool(json!({ "place": "AMS", "slot": "2", "lot": "l1" }))).unwrap()["added"][0].clone();
    assert_eq!(
        (&twin["home_reason"], &twin["same_filament"]),
        (&json!("already holds this filament"), &json!([1]))
    );
    assert!(
        twin["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning.as_str().unwrap().contains("same spool twice"))
    );

    for (extra, problem) in [
        (json!({ "place": "AMS", "slot": "1" }), "already in slot"),
        (json!({ "place": "Bx 3" }), "no place called"),
        (json!({ "home": "MK4S" }), "can't be a home"),
        (json!({ "spool_type": "Mystery" }), "no spool type"),
        (
            json!({ "spool_type": "MatterHackers Build", "gross_g": 200 }),
            "lighter than an empty",
        ),
        (json!({ "gross_g": -5 }), "more than 0"),
        (json!({ "color": "  " }), "color can't be blank"),
        (json!({ "weighed_at": "2026-12-31 08:00" }), "UTC offset"),
        (json!({ "weighed_at": "2027-06-01T00:00:00Z" }), "in the future"),
    ] {
        let error = add(&mut db, spool(extra)).unwrap_err();
        assert!(error.contains(problem), "{error}");
    }
    add(&mut db, spool(json!({ "place": "MK4S" }))).unwrap();
    assert!(
        add(&mut db, spool(json!({ "place": "MK4S" })))
            .unwrap_err()
            .contains("MK4S is full")
    );
    assert!(add(&mut db, json!({ "spools": [] })).is_err());

    let local = add(
        &mut db,
        spool(json!({ "gross_g": 900, "weighed_at": "2026-12-30T12:27:00-08:00" })),
    )
    .unwrap()["added"][0]["spool"]
        .clone();
    assert_eq!(
        spools(&db, json!({ "spool": local }))["spools"][0]["last_weighed"],
        "2026-12-30T20:27:00Z"
    );
}

#[test]
fn one_bad_spool_saves_nothing() {
    let mut db = database();
    let mut request = first_six();
    request["spools"][5]["place"] = json!("Nowhere");
    let error = add(&mut db, request).unwrap_err();
    assert!(error.starts_with("Spool 6 of 6 (Fluorescent Pink):"), "{error}");
    assert_eq!(spools(&db, json!({}))["count"], 0);

    // The database refuses too, if the snapshot was out of date.
    let request =
        serde_json::from_value(json!({ "spools": [{ "brand": "A", "material": "PLA", "color": "Red", "place": "MK4S" }] }))
            .unwrap();
    let (first, second) = (
        add::plan(&request, snapshot(&db), now()).unwrap(),
        add::plan(&request, snapshot(&db), now()).unwrap(),
    );
    save(&mut db, first).unwrap();
    let error = save(&mut db, second).unwrap_err();
    assert!(filament_core::store::refusal(&error).is_some(), "{error}");
    assert_eq!(spools(&db, json!({}))["count"], 1);
}

#[test]
fn full_boxes_and_overdue_beads() {
    let mut db = database();
    save_places(&mut db, json!({ "places": [{ "name": "Box 1", "beads_days": 30 }], "events": [{ "place": "Box 1", "kind": "beads_changed", "at": "2020-01-01T00:00:00Z" }] })).unwrap();
    let request = |color: &str| json!({ "spools": [{ "brand": "A", "material": "PLA", "color": color }] });
    assert_eq!(add(&mut db, request("Red")).unwrap()["added"][0]["home"], "Box 2");
    db.execute_batch("UPDATE places SET retired_at = '2026-01-01T00:00:00Z' WHERE kind = 'box' AND name NOT IN ('Box 1', 'Box 2'); UPDATE places SET capacity = 1 WHERE kind = 'box'").unwrap();
    let overdue = add(&mut db, request("Blue")).unwrap()["added"][0].clone();
    assert_eq!(overdue["home"], "Box 1");
    assert!(
        overdue["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning.as_str().unwrap().contains("beads"))
    );
    let homeless = add(&mut db, request("Green")).unwrap()["added"][0].clone();
    assert_eq!((&homeless["home"], &homeless["place"]), (&Value::Null, &Value::Null));
    // A full box is a warning when it's chosen on purpose.
    let mut squeezed = request("Black");
    squeezed["spools"][0]["place"] = json!("Box 2");
    let warnings = add(&mut db, squeezed).unwrap()["added"][0]["warnings"].to_string();
    assert!(
        warnings.contains("Box 2 now holds 2 spools, more than its usual number"),
        "{warnings}"
    );
}

#[test]
fn new_spool_types() {
    let mut db = database();
    let request = json!({
        "new_spool_types": [{ "name": "Prusament cardboard", "empty_g": 193, "empty_low_g": 190, "empty_high_g": 200, "empty_source": "reported" }],
        "spools": [{ "brand": "Prusament", "material": "PETG", "color": "Orange", "gross_g": 693, "spool_type": "prusament cardboard" }]
    });
    let added = add(&mut db, request.clone()).unwrap()["added"][0].clone();
    assert_eq!(
        (&added["remaining_g"], &added["remaining_low_g"], &added["remaining_high_g"]),
        (&json!(500.0), &json!(493.0), &json!(503.0))
    );
    assert!(add(&mut db, request).unwrap_err().contains("already exists"));
}

#[test]
fn changing_places() {
    let mut db = database();
    let saved = save_places(
        &mut db,
        json!({
            "places": [
                { "name": "box 3", "beads": "orange silica", "beads_g": 100, "beads_days": 60 },
                { "name": "PolyDryer 6", "kind": "dryer", "capacity": 1 },
                { "name": "Box 24", "retired": true },
                { "name": "Box 23", "new_name": "Travel box" }
            ],
            "events": [{ "place": "Box 3", "kind": "beads_changed", "at": "2026-12-31T00:00:00-08:00" }, { "place": "Box 3", "kind": "humidity", "rh_pct": 18.5 }]
        }),
    )
    .unwrap();
    assert_eq!(
        (&saved["added"], &saved["changed"]),
        (&json!(["PolyDryer 6"]), &json!(["Box 3", "Box 24", "Travel box"]))
    );
    let box3 = find(&db, Some("Box 3"), None, false)["places"][0].clone();
    assert_eq!(
        (&box3["capacity"], &box3["beads"], &box3["beads_due"], &box3["last_rh_pct"]),
        (&json!(4), &json!("orange silica"), &json!("2027-03-01"), &json!(18.5))
    );
    assert_eq!(find(&db, None, Some(PlaceKind::Box), false)["count"], 23);
    assert_eq!(
        save_places(&mut db, json!({ "places": [{ "name": "Box 24", "retired": false }] })).unwrap()["changed"],
        json!(["Box 24"])
    );

    add(&mut db, first_six()).unwrap();
    for (request, problem) in [
        (json!({}), "1 to 50"),
        (json!({ "places": [{ "name": "Bx 3", "beads": "x" }] }), "include its kind"),
        (
            json!({ "places": [{ "name": "Box 3", "kind": "dryer" }] }),
            "kind can't change",
        ),
        (json!({ "places": [{ "name": "Box 3" }] }), "nothing to change"),
        (json!({ "places": [{ "name": "Box 3", "capacity": 0 }] }), "at least 1"),
        (
            json!({ "places": [{ "name": "Box 3", "new_name": "box 4" }] }),
            "already a place",
        ),
        (
            json!({ "places": [{ "name": "Box 1", "retired": true }] }),
            "still has spools",
        ),
        (
            json!({ "events": [{ "place": "Box 99", "kind": "beads_changed" }] }),
            "no place called",
        ),
        (
            json!({ "events": [{ "place": "Box 3", "kind": "humidity" }] }),
            "needs rh_pct",
        ),
        (
            json!({ "events": [{ "place": "Box 3", "kind": "humidity", "rh_pct": 101 }] }),
            "needs rh_pct",
        ),
        (
            json!({ "events": [{ "place": "Box 3", "kind": "beads_changed", "rh_pct": 5 }] }),
            "goes with a humidity",
        ),
    ] {
        let error = save_places(&mut db, request).unwrap_err();
        assert!(error.contains(problem), "{error}");
    }
}
