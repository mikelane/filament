//! Runs the real migrations and queries against in-memory SQLite.

use chrono::{DateTime, Utc};
use filament_core::places::{FIND_PLACES_SQL, PlaceKind, describe};
use filament_core::spools::{self, SPOOLS_SQL};
use filament_core::store::{NextId, Param, Plan, READINGS_SQL, SNAPSHOT_SQL, Snapshot};
use filament_core::{add, log, print, save};
use rusqlite::{Connection, params, types::ValueRef};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

fn database() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("PRAGMA foreign_keys = ON").unwrap();
    db.execute_batch(include_str!("../../../migrations/0001_baseline.sql"))
        .unwrap();
    db.execute_batch(include_str!("../../../migrations/0002_boxes.sql")).unwrap();
    db.execute_batch(include_str!("../../../migrations/0003_sealed.sql")).unwrap();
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
    let [filaments, types, places, spools, reservations, next, gross] = SNAPSHOT_SQL;
    let everything = rows::<Value>(db, "SELECT json_group_array(id) AS ids FROM spools", [])[0]["ids"]
        .as_str()
        .unwrap()
        .to_owned();
    Snapshot {
        filaments: rows(db, filaments, []),
        types: rows(db, types, []),
        places: rows(db, places, []),
        spools: rows(db, spools, []),
        reservations: rows(db, reservations, []),
        next_reservation: rows::<NextId>(db, next, [])[0].id,
        gross: rows(db, gross, []),
        readings: rows(db, READINGS_SQL, [everything]),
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

/// Saves events, then checks that the sums in Rust and in the database's views agree on every spool.
fn log(db: &mut Connection, request: Value) -> Result<Value, String> {
    let plan = log::plan(&serde_json::from_value(request).unwrap(), snapshot(db), now())?;
    let result = save(db, plan)?;
    let mut last = std::collections::BTreeMap::new();
    for event in result["logged"].as_array().unwrap() {
        last.insert(event["spool"].as_i64().unwrap(), event.clone());
    }
    if result.get("type_weights").is_none() {
        for (spool, event) in last {
            let stored = spools(db, json!({ "spool": spool }))["spools"][0].clone();
            for field in [
                "remaining_g",
                "remaining_low_g",
                "remaining_high_g",
                "reserved_g",
                "sealed",
                "place",
                "slot",
                "home",
            ] {
                assert_eq!(
                    event.get(field),
                    stored.get(field),
                    "spool {spool}: {field}\n{event}\n{stored}"
                );
            }
        }
    }
    assert!(rows::<Value>(db, "PRAGMA foreign_key_check", []).is_empty());
    Ok(result)
}

fn one(db: &mut Connection, event: Value) -> Result<Value, String> {
    log(db, json!({ "events": [event] })).map(|result| result["logged"][0].clone())
}

fn stocked() -> Connection {
    let mut db = database();
    let mut six = first_six();
    for spool in six["spools"].as_array_mut().unwrap() {
        spool["weighed_at"] = json!("2026-12-30T19:00:00Z");
    }
    add(&mut db, six).unwrap();
    db
}

fn warned(event: &Value, text: &str) -> bool {
    event["warnings"].to_string().contains(text)
}

#[test]
fn printing_and_weighing() {
    let mut db = stocked();
    // Two prints in one call both count.
    let both = log(&mut db, json!({ "events": [{ "spool": 6, "kind": "use", "used_g": 20 }, { "spool": 6, "kind": "use", "used_g": 30.5, "note": "case lid" }] })).unwrap();
    assert_eq!(
        (&both["logged"][0]["remaining_g"], &both["logged"][1]["remaining_g"]),
        (&json!(477.0), &json!(446.5))
    );
    // The scale takes over.
    let weighed = one(&mut db, json!({ "spool": 6, "kind": "weigh", "gross_g": 600 })).unwrap();
    assert_eq!((&weighed["remaining_g"], weighed.get("warnings")), (&json!(440.0), None));
    // A late report of a print from before that is kept, but not subtracted again.
    let late = one(
        &mut db,
        json!({ "spool": 6, "kind": "use", "used_g": 40, "at": "2026-12-31T06:00:00-08:00" }),
    )
    .unwrap();
    assert_eq!(late["remaining_g"], 440.0);
    assert!(warned(&late, "not subtracted again"));
    let old = one(
        &mut db,
        json!({ "spool": 6, "kind": "weigh", "gross_g": 650, "at": "2026-12-31T05:00:00-08:00" }),
    )
    .unwrap();
    assert_eq!(old["remaining_g"], 440.0);
    assert!(warned(&old, "history"));
    assert!(warned(
        &one(&mut db, json!({ "spool": 6, "kind": "weigh", "gross_g": 640 })).unwrap(),
        "heavier"
    ));
    // An uncertain empty weight stays uncertain.
    let green = one(&mut db, json!({ "spool": 4, "kind": "use", "used_g": 60 })).unwrap();
    assert_eq!(
        (&green["remaining_low_g"], &green["remaining_g"]),
        (&json!(35.0), &json!(49.0))
    );
    assert!(warned(
        &one(&mut db, json!({ "spool": 4, "kind": "use", "used_g": 60 })).unwrap(),
        "more than was left"
    ));
    let teal = one(&mut db, json!({ "spool": 2, "kind": "use", "used_g": 10 })).unwrap();
    assert!(teal.get("remaining_g").is_none());
}

#[test]
fn moving_and_drying() {
    let mut db = stocked();
    let moved = one(&mut db, json!({ "spool": 6, "kind": "move", "place": "polydryer 2" })).unwrap();
    assert_eq!((&moved["place"], &moved["home"]), (&json!("PolyDryer 2"), &json!("Box 3")));
    assert!(
        one(&mut db, json!({ "spool": 1, "kind": "move", "place": "PolyDryer 2" }))
            .unwrap_err()
            .contains("is full")
    );
    // Swapping two spools works in one call, because events happen in order.
    log(&mut db, json!({ "events": [{ "spool": 6, "kind": "move", "place": "home" }, { "spool": 1, "kind": "move", "place": "PolyDryer 2" }] })).unwrap();
    one(&mut db, json!({ "spool": 6, "kind": "move", "place": "AMS", "slot": "1" })).unwrap();
    assert!(
        one(&mut db, json!({ "spool": 5, "kind": "move", "place": "AMS", "slot": "1" }))
            .unwrap_err()
            .contains("already in slot")
    );
    assert_eq!(
        one(&mut db, json!({ "spool": 6, "kind": "move", "place": "AMS", "slot": "2" })).unwrap()["slot"],
        "2"
    );
    assert_eq!(
        one(&mut db, json!({ "spool": 6, "kind": "dry", "at": "2026-12-31T00:00:00Z" })).unwrap()["dried_at"],
        "2026-12-31T00:00:00Z"
    );
}

#[test]
fn reserving() {
    let mut db = stocked();
    assert_eq!(
        one(
            &mut db,
            json!({ "spool": 6, "kind": "reserve", "reserve_g": 250, "project": "Case" })
        )
        .unwrap()["reserved_g"],
        250.0
    );
    assert!(
        one(
            &mut db,
            json!({ "spool": 6, "kind": "reserve", "reserve_g": 250, "project": "Sign" })
        )
        .unwrap_err()
        .contains("Only 247 g is free")
    );
    // Printing for the project uses up its reservation, so the grams count once.
    let used = one(
        &mut db,
        json!({ "spool": 6, "kind": "use", "used_g": 100, "project": "case" }),
    )
    .unwrap();
    assert_eq!(
        (
            &used["remaining_g"],
            &used["reserved_g"],
            &used["still_reserved_for_project_g"]
        ),
        (&json!(397.0), &json!(150.0), &json!(150.0))
    );
    assert!(warned(
        &one(&mut db, json!({ "spool": 6, "kind": "use", "used_g": 5, "project": "Sign" })).unwrap(),
        "Nothing on this spool was reserved"
    ));
    assert!(warned(
        &one(&mut db, json!({ "spool": 6, "kind": "use", "used_g": 300 })).unwrap(),
        "More is reserved"
    ));
    assert!(
        one(&mut db, json!({ "spool": 6, "kind": "release", "project": "Sign" }))
            .unwrap_err()
            .contains("It has: Case")
    );
    let released = one(&mut db, json!({ "spool": 6, "kind": "release", "project": "Case" })).unwrap();
    assert_eq!((&released["released_g"], released.get("reserved_g")), (&json!(150.0), None));
    // Reserve and print in the same call.
    let both = log(&mut db, json!({ "events": [{ "spool": 5, "kind": "reserve", "reserve_g": 100, "project": "Box" }, { "spool": 5, "kind": "use", "used_g": 120, "project": "Box" }] })).unwrap();
    assert_eq!(
        (&both["logged"][1]["remaining_g"], both["logged"][1].get("reserved_g")),
        (&json!(281.0), None)
    );
    assert!(warned(
        &one(
            &mut db,
            json!({ "spool": 4, "kind": "reserve", "reserve_g": 100, "project": "Box" })
        )
        .unwrap(),
        "may hold less"
    ));
    assert!(
        one(
            &mut db,
            json!({ "spool": 2, "kind": "reserve", "reserve_g": 1, "project": "Box" })
        )
        .unwrap_err()
        .contains("unknown")
    );
}

#[test]
fn finishing_and_reopening() {
    let mut db = stocked();
    one(
        &mut db,
        json!({ "spool": 1, "kind": "reserve", "reserve_g": 50, "project": "Case" }),
    )
    .unwrap();
    let done = one(&mut db, json!({ "spool": 1, "kind": "finish", "empty_g": 215 })).unwrap();
    assert_eq!(
        (&done["finished"], &done["projects_short"]),
        (&json!(true), &json!([{ "project": "Case", "still_needs_g": 50.0 }]))
    );
    assert!(warned(&done, "right spool"));
    let idea = &done["suggested_type_weight"];
    assert_eq!(
        (&idea["from_g"], &idea["empty_g"], &idea["spools"]),
        (
            &json!(212.0),
            &json!(215.0),
            &json!([{ "spool": 5, "from_g": 401.0, "to_g": 398.0 }])
        )
    );
    // Nothing shared has changed yet.
    assert_eq!(spools(&db, json!({ "spool": 5 }))["spools"][0]["remaining_g"], 401.0);

    for event in [
        json!({ "spool": 1, "kind": "weigh", "gross_g": 300 }),
        json!({ "spool": 1, "kind": "finish" }),
        json!({ "spool": 1, "kind": "move", "place": "Box 1" }),
    ] {
        assert!(one(&mut db, event).unwrap_err().contains("finished"));
    }
    let back = one(&mut db, json!({ "spool": 1, "kind": "reopen", "place": "home" })).unwrap();
    assert_eq!(
        (&back["remaining_g"], &back["place"], &back["reservations_not_restored"]),
        (&json!(265.0), &json!("Box 1"), &json!([{ "project": "Case", "g": 50.0 }]))
    );
    assert!(
        one(&mut db, json!({ "spool": 1, "kind": "reopen", "place": "home" }))
            .unwrap_err()
            .contains("isn't finished")
    );
    assert_eq!(
        one(&mut db, json!({ "spool": 2, "kind": "finish", "empty_g": 250 })).unwrap()["suggested_type_weight"]
            .as_str()
            .map(|text| text.contains("no type")),
        Some(true)
    );
}

#[test]
fn changing_a_shared_empty_weight() {
    let mut db = stocked();
    one(
        &mut db,
        json!({ "spool": 5, "kind": "reserve", "reserve_g": 400, "project": "Case" }),
    )
    .unwrap();
    let asked = log(
        &mut db,
        json!({ "type_weights": [{ "spool_type": "MatterHackers Build", "empty_g": 240 }] }),
    )
    .unwrap_err();
    assert!(
        asked.contains("get his yes first")
            && asked.contains("less than the 400 g reserved")
            && asked.contains("different spool design"),
        "{asked}"
    );
    assert!(
        log(
            &mut db,
            json!({ "type_weights": [{ "spool_type": "MatterHackers Build", "empty_g": 215, "from_g": 200 }] })
        )
        .is_err()
    );
    log(
        &mut db,
        json!({ "type_weights": [{ "spool_type": "matterhackers build", "empty_g": 215, "from_g": 212 }] }),
    )
    .unwrap();
    let red = spools(&db, json!({ "spool": 1 }))["spools"][0].clone();
    assert_eq!(
        (&red["remaining_g"], &red["empty_weight_from"]),
        (&json!(265.0), &json!("measured"))
    );
    // A measured weight replaces the reported range.
    log(
        &mut db,
        json!({ "type_weights": [{ "spool_type": "Overture black plastic", "empty_g": 241, "from_g": 235 }] }),
    )
    .unwrap();
    let green = spools(&db, json!({ "spool": 4 }))["spools"][0].clone();
    assert_eq!((&green["remaining_g"], green.get("remaining_low_g")), (&json!(103.0), None));
}

#[test]
fn correcting() {
    let mut db = stocked();
    let fixed = one(
        &mut db,
        json!({ "spool": 1, "kind": "correct", "fix": { "color": "Crimson", "home": "Box 9", "notes": "sun-faded" } }),
    )
    .unwrap();
    assert_eq!(
        (&fixed["filament"], &fixed["home"], &fixed["place"]),
        (&json!("MatterHackers Build PLA Crimson"), &json!("Box 9"), &json!("Box 1"))
    );
    // Fixing it to a known filament reuses that one.
    assert_eq!(
        one(&mut db, json!({ "spool": 1, "kind": "correct", "fix": { "color": "blue" } })).unwrap()["filament"],
        "MatterHackers Build PLA Blue"
    );
    assert_eq!(
        one(&mut db, json!({ "spool": 2, "kind": "correct", "empty_g": 250 })).unwrap()["remaining_g"],
        127.0
    );
    assert!(warned(
        &one(&mut db, json!({ "spool": 2, "kind": "correct", "empty_g": 400 })).unwrap(),
        "one of them is wrong"
    ));
    for (event, problem) in [
        (json!({ "spool": 1, "kind": "correct" }), "needs fix or empty_g"),
        (
            json!({ "spool": 1, "kind": "correct", "fix": { "spool_type": "Mystery" } }),
            "no spool type",
        ),
        (
            json!({ "spool": 1, "kind": "correct", "fix": { "home": "AMS" } }),
            "can't be a home",
        ),
        (
            json!({ "spool": 99, "kind": "weigh", "gross_g": 5 }),
            "no spool with that number",
        ),
        (json!({ "spool": 1, "kind": "weigh" }), "needs gross_g"),
        (
            json!({ "spool": 1, "kind": "weigh", "gross_g": 100 }),
            "lighter than the empty spool",
        ),
        (
            json!({ "spool": 1, "kind": "weigh", "gross_g": 400, "place": "AMS" }),
            "place doesn't go with",
        ),
        (json!({ "spool": 1, "kind": "use", "used_g": 0 }), "more than 0"),
        (
            json!({ "spool": 1, "kind": "use", "used_g": 5, "at": "2030-01-01T00:00:00Z" }),
            "in the future",
        ),
        (json!({ "spool": 1, "kind": "move" }), "place is needed"),
    ] {
        let error = one(&mut db, event).unwrap_err();
        assert!(error.contains(problem), "{error}");
    }
    assert!(log(&mut db, json!({})).is_err());
}

/// Hundreds of random events. After each one, `log` checks Rust's sums against the database's.
#[test]
fn rust_and_the_database_always_agree() {
    let mut db = stocked();
    add(
        &mut db,
        json!({ "spools": [
            { "brand": "Polymaker", "material": "PETG", "color": "Orange", "sealed_g": 400 },
            { "brand": "MatterHackers", "line": "Build", "material": "PLA", "color": "Red", "sealed_g": 300, "spool_type": "MatterHackers Build" }
        ] }),
    )
    .unwrap();
    let mut seed = 7u64;
    let mut random = move |below: u64| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) % below
    };
    let mut saved = 0;
    for _ in 0..3000 {
        let events: Vec<Value> = (0..=random(3))
            .map(|_| {
                let spool = random(8) + 1;
                let at = format!("2026-12-31T{:02}:{:02}:00Z", random(16), random(3));
                let project = ["Case", "Sign"][random(2) as usize];
                let place = ["Box 1", "home", "AMS", "MK4S", "PolyDryer 1"][random(5) as usize];
                match random(10) {
                    0 | 1 => json!({ "spool": spool, "kind": "weigh", "gross_g": 170 + random(600), "at": at }),
                    2 | 3 => json!({ "spool": spool, "kind": "use", "used_g": random(300) as f64 / 10.0 + 0.1, "at": at }),
                    4 => json!({ "spool": spool, "kind": "use", "used_g": random(40) + 1, "project": project, "at": at }),
                    5 => json!({ "spool": spool, "kind": "reserve", "reserve_g": random(120) + 1, "project": project }),
                    6 => json!({ "spool": spool, "kind": "release", "project": project }),
                    7 => json!({ "spool": spool, "kind": "move", "place": place }),
                    8 if random(3) == 0 => json!({ "spool": spool, "kind": "finish", "at": at }),
                    _ => json!({ "spool": spool, "kind": "reopen", "place": place }),
                }
            })
            .collect();
        // A refusal has to come from the rules, never from the database.
        match log(&mut db, json!({ "events": events })) {
            Ok(_) => saved += 1,
            Err(error) => assert!(error.starts_with("Event "), "{error}\n{events:?}"),
        }
    }
    assert!(saved > 200, "only {saved} were saved");
}

#[test]
fn a_weigh_in_shows_the_waste() {
    let mut db = stocked();
    let weigh = |db: &mut Connection, gross: f64, at: &str| {
        one(db, json!({ "spool": 6, "kind": "weigh", "gross_g": gross, "at": at })).unwrap()
    };
    // Logged 100 g when it was sent, but purge and a failed start took 23 g more.
    one(
        &mut db,
        json!({ "spool": 6, "kind": "use", "used_g": 100, "at": "2026-12-31T01:00:00Z" }),
    )
    .unwrap();
    let less = weigh(&mut db, 534.0, "2026-12-31T02:00:00Z");
    assert_eq!(
        (&less["less_than_expected_g"], &less["remaining_g"], &less["last_weighed"]),
        (&json!(23.0), &json!(374.0), &json!("2026-12-30T19:00:00Z"))
    );
    assert!(less.get("warnings").is_none());
    // Canceled early: more is left than expected, and that's no reason to doubt the spool.
    one(
        &mut db,
        json!({ "spool": 6, "kind": "use", "used_g": 200, "at": "2026-12-31T03:00:00Z" }),
    )
    .unwrap();
    let more = weigh(&mut db, 520.0, "2026-12-31T04:00:00Z");
    assert_eq!(
        (&more["more_than_expected_g"], &more["remaining_g"], more.get("warnings")),
        (&json!(186.0), &json!(360.0), None)
    );
    // Heavier than last time is.
    assert!(warned(
        &weigh(&mut db, 560.0, "2026-12-31T05:00:00Z"),
        "heavier than the 520 g"
    ));
    let exact = weigh(&mut db, 560.0, "2026-12-31T06:00:00Z");
    assert!(exact.get("less_than_expected_g").is_none() && exact.get("more_than_expected_g").is_none());
}

fn plan_print(db: &Connection, request: Value) -> Result<Value, String> {
    print::plan(
        &serde_json::from_value(request).unwrap(),
        &rows(db, SPOOLS_SQL, []),
        &rows(db, print::HELD_SQL, []),
    )
}

#[test]
fn planning_one_color() {
    let mut db = stocked();
    let pink = |db: &Connection, grams: f64| plan_print(db, json!({ "items": [{ "color": "pink", "grams": grams }] })).unwrap();
    let plan = pink(&db, 120.0);
    let item = &plan["plans"][0];
    assert_eq!(
        (&plan["ready"], &item["answer"], &item["with_reserve_g"]),
        (&json!(true), &json!("enough"), &json!(132.0))
    );
    assert_eq!(
        (&item["main"]["spool"], &item["main"]["free_g"], &item["main"]["place"]),
        (&json!(6), &json!(497.0), &json!("Box 3"))
    );
    assert_eq!(plan["log_when_sent"], json!([{ "spool": 6, "kind": "use", "used_g": 120.0 }]));
    // 480 g fits, but not with 10% to spare.
    assert_eq!(pink(&db, 480.0)["plans"][0]["answer"], "uncertain, bring a backup");
    let short = pink(&db, 500.0);
    assert_eq!(
        (&short["plans"][0]["answer"], &short["ready"], short.get("log_when_sent")),
        (&json!("not enough"), &json!(false), None)
    );

    // The Overture spool from the review: 118 to 132 g left can't promise 120 g.
    one(&mut db, json!({ "spool": 4, "kind": "weigh", "gross_g": 367 })).unwrap();
    let green = plan_print(
        &db,
        json!({ "items": [{ "material": "PETG", "color": "green", "grams": 120 }] }),
    )
    .unwrap()["plans"][0]
        .clone();
    assert_eq!(
        (&green["answer"], &green["main"]["free_low_g"], &green["main"]["free_high_g"]),
        (&json!("uncertain, bring a backup"), &json!(118.0), &json!(132.0))
    );

    let teal = plan_print(&db, json!({ "items": [{ "color": "teal", "grams": 20 }] })).unwrap()["plans"][0].clone();
    assert_eq!(
        (&teal["answer"], &teal["amount_unknown"][0]["spool"]),
        (&json!("not enough"), &json!(2))
    );
    let purple = plan_print(
        &db,
        json!({ "items": [{ "material": "PLA", "color": "purple", "grams": 20 }] }),
    )
    .unwrap()["plans"][0]
        .clone();
    assert_eq!(purple["other_colors"].as_array().unwrap().len(), 4);
}

#[test]
fn planning_respects_reservations() {
    let mut db = stocked();
    one(
        &mut db,
        json!({ "spool": 6, "kind": "reserve", "reserve_g": 400, "project": "Case" }),
    )
    .unwrap();
    let ask = |project: Value| {
        plan_print(
            &db,
            json!({ "items": [{ "color": "pink", "grams": 120 }], "project": project }),
        )
        .unwrap()
    };
    assert_eq!(ask(json!("case"))["plans"][0]["answer"], "enough");
    assert_eq!(ask(json!("case"))["log_when_sent"][0]["project"], "case");
    assert_eq!(
        (
            &ask(json!(null))["plans"][0]["answer"],
            &ask(json!("Sign"))["plans"][0]["main"]["free_g"]
        ),
        (&json!("not enough"), &json!(97.0))
    );
}

#[test]
fn planning_looks_at_the_whole_print() {
    let mut db = database();
    let spool = |brand: &str, left: f64| json!({ "brand": brand, "material": "PLA", "color": "Pink", "gross_g": 212.0 + left, "spool_type": "MatterHackers Build" });
    add(
        &mut db,
        json!({ "spools": [spool("Alpha", 132.0), spool("Beta", 150.0), spool("Beta", 700.0)] }),
    )
    .unwrap();
    db.execute_batch("UPDATE spools SET finished_at = '2026-12-31T17:00:00Z', place_id = NULL WHERE id = 3")
        .unwrap();
    // Any pink could take the smaller Alpha spool, but the second item needs exactly that one.
    let plan = plan_print(
        &db,
        json!({ "items": [{ "color": "pink", "grams": 120 }, { "text": "Alpha pink", "grams": 120 }] }),
    )
    .unwrap();
    assert_eq!(
        (
            &plan["ready"],
            &plan["plans"][0]["main"]["spool"],
            &plan["plans"][1]["main"]["spool"]
        ),
        (&json!(true), &json!(2), &json!(1))
    );
    // With nothing competing, the smallest spool that's big enough is used up first.
    assert_eq!(
        plan_print(&db, json!({ "items": [{ "color": "pink", "grams": 100 }] })).unwrap()["plans"][0]["main"]["spool"],
        1
    );
    // 110% of 110 g is exactly what's asked of a 121 g spool, whatever floating point says.
    add(&mut db, json!({ "spools": [spool("Exact", 121.0)] })).unwrap();
    assert_eq!(
        plan_print(&db, json!({ "items": [{ "text": "exact", "grams": 110 }] })).unwrap()["ready"],
        true
    );
    // One spool isn't promised twice.
    let twice = plan_print(
        &db,
        json!({ "items": [{ "spool": 2, "grams": 80 }, { "spool": 2, "grams": 80 }] }),
    )
    .unwrap();
    assert_eq!(
        twice["plans"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|plan| plan["answer"] == "enough")
            .count(),
        1
    );

    // Two spools of the same filament can be swapped partway. Different brands can't.
    add(&mut db, json!({ "spools": [spool("Beta", 140.0)] })).unwrap();
    let swap = plan_print(&db, json!({ "items": [{ "text": "Beta pink", "grams": 250 }] })).unwrap()["plans"][0].clone();
    assert_eq!(
        (&swap["answer"], &swap["use_in_order"]),
        (&json!("enough, with a spool change"), &json!([2, 5]))
    );
    let mixed = plan_print(&db, json!({ "items": [{ "color": "pink", "grams": 400 }] })).unwrap()["plans"][0].clone();
    assert_eq!(
        (&mixed["answer"], &mixed["together_g"]),
        (&json!("not enough"), &json!(543.0))
    );
}

#[test]
fn planning_refuses_vague_requests() {
    let db = stocked();
    for (request, problem) in [
        (json!({ "items": [] }), "1 to 16"),
        (json!({ "items": [{ "grams": 50 }] }), "say which filament"),
        (json!({ "items": [{ "grams": 0, "color": "pink" }] }), "more than 0"),
        (json!({ "items": [{ "grams": 5, "spool": 99 }] }), "no spool 99"),
        (
            json!({ "items": [{ "grams": 5, "spool": 1 }], "reserve_pct": 200 }),
            "reserve_pct",
        ),
    ] {
        let error = plan_print(&db, request).unwrap_err();
        assert!(error.contains(problem), "{error}");
    }
    // The wrong diameter never matches by color.
    assert_eq!(
        plan_print(
            &db,
            json!({ "items": [{ "grams": 5, "color": "pink", "diameter_mm": 2.85 }] })
        )
        .unwrap()["plans"][0]["answer"],
        "not enough"
    );
}

/// A big inventory and a nine-color print still have to be quick.
#[test]
fn planning_a_big_print_is_quick() {
    let mut db = database();
    for batch in 0..12 {
        let spools: Vec<Value> = (0..25).map(|n| json!({ "brand": format!("Brand {}", n % 4), "material": "PLA", "color": "White", "gross_g": 262 + batch * 20 + n, "spool_type": "MatterHackers Build", "place": "Shelf" })).collect();
        add(&mut db, json!({ "spools": spools })).unwrap();
    }
    let items: Vec<Value> = (0..16).map(|n| json!({ "color": "white", "grams": 200 + n })).collect();
    let started = std::time::Instant::now();
    let plan = plan_print(&db, json!({ "items": items })).unwrap();
    assert_eq!(plan["ready"], true, "{plan}");
    assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
}

fn sealed() -> Connection {
    let mut db = database();
    let roll = json!({ "brand": "Polymaker", "material": "PETG", "color": "Orange", "sealed_g": 1000, "place": "Box 4", "home": "Box 4" });
    let added = add(&mut db, json!({ "spools": [roll] })).unwrap()["added"][0].clone();
    assert_eq!(
        (&added["sealed"], &added["remaining_g"], &added["warnings"]),
        (&json!(true), &json!(1000.0), &json!([]))
    );
    db
}

#[test]
fn a_sealed_roll_counts_as_full() {
    let mut db = sealed();
    let roll = spools(&db, json!({ "min_g": 900 }))["spools"][0].clone();
    assert_eq!((&roll["sealed"], &roll["remaining_g"]), (&json!(true), &json!(1000.0)));
    assert!(
        roll.get("problem").is_none() && roll.get("empty_weight_from").is_none(),
        "{roll}"
    );
    // Moving, drying and reserving don't open it.
    for event in [
        json!({ "spool": 1, "kind": "move", "place": "Shelf" }),
        json!({ "spool": 1, "kind": "dry" }),
        json!({ "spool": 1, "kind": "reserve", "reserve_g": 300, "project": "Case" }),
    ] {
        assert_eq!(one(&mut db, event).unwrap()["sealed"], true);
    }
    assert!(
        one(
            &mut db,
            json!({ "spool": 1, "kind": "reserve", "reserve_g": 701, "project": "Sign" })
        )
        .is_err()
    );
}

#[test]
fn opening_a_sealed_roll() {
    let mut db = sealed();
    // Weighed out of the bag, before printing.
    let open = one(&mut db, json!({ "spool": 1, "kind": "weigh", "gross_g": 1180 })).unwrap();
    assert_eq!(
        (
            &open["estimated_empty_g"],
            &open["remaining_g"],
            open.get("sealed"),
            open.get("warnings")
        ),
        (&json!(180.0), &json!(1000.0), None, None)
    );
    one(&mut db, json!({ "spool": 1, "kind": "use", "used_g": 319 })).unwrap();
    let later = one(&mut db, json!({ "spool": 1, "kind": "weigh", "gross_g": 850 })).unwrap();
    assert_eq!(
        (&later["remaining_g"], &later["less_than_expected_g"]),
        (&json!(670.0), &json!(11.0))
    );
    assert!(later.get("estimated_empty_g").is_none());
    assert_eq!(spools(&db, json!({}))["spools"][0]["empty_weight_from"], "estimated");
    // The estimate is only a guess, so a lighter reading is saved. A measured weight replaces it.
    let low = one(&mut db, json!({ "spool": 1, "kind": "weigh", "gross_g": 175 })).unwrap();
    assert_eq!(low["remaining_g"], -5.0);
    assert_eq!(spools(&db, json!({}))["spools"][0]["problem"], "below empty weight");
    let fixed = one(&mut db, json!({ "spool": 1, "kind": "correct", "empty_g": 170 })).unwrap();
    assert_eq!(fixed["remaining_g"], 5.0);
}

#[test]
fn printing_before_weighing_an_opened_roll() {
    let mut db = sealed();
    let first = one(
        &mut db,
        json!({ "spool": 1, "kind": "use", "used_g": 100, "at": "2026-12-31T01:00:00Z" }),
    )
    .unwrap();
    assert_eq!((&first["remaining_g"], first.get("sealed")), (&json!(900.0), None));
    assert!(warned(&first, "comes from the label"));
    let second = one(
        &mut db,
        json!({ "spool": 1, "kind": "use", "used_g": 50, "at": "2026-12-31T02:00:00Z" }),
    )
    .unwrap();
    assert!(second.get("warnings").is_none(), "{second}");
    let weighed = one(&mut db, json!({ "spool": 1, "kind": "weigh", "gross_g": 1030 })).unwrap();
    assert_eq!(
        (&weighed["estimated_empty_g"], &weighed["remaining_g"]),
        (&json!(180.0), &json!(850.0))
    );

    // Printed without logging it, so the label no longer helps.
    let mut db = sealed();
    let light = one(&mut db, json!({ "spool": 1, "kind": "weigh", "gross_g": 1050 })).unwrap();
    assert!(warned(&light, "only 50 g"), "{light}");
    let mut db = sealed();
    let lost = one(&mut db, json!({ "spool": 1, "kind": "weigh", "gross_g": 900 })).unwrap();
    assert!(warned(&lost, "can't be estimated") && lost["remaining_g"].is_null(), "{lost}");
    assert_eq!(spools(&db, json!({}))["spools"][0]["problem"], "empty weight unknown");
}

#[test]
fn sealed_rolls_with_a_known_spool() {
    let mut db = database();
    let roll = json!({ "brand": "MatterHackers", "line": "Build", "material": "PLA", "color": "Red", "sealed_g": 1000, "spool_type": "MatterHackers Build" });
    add(&mut db, json!({ "spools": [roll, roll] })).unwrap();
    // A known empty weight beats the estimate.
    let open = one(&mut db, json!({ "spool": 1, "kind": "weigh", "gross_g": 1230 })).unwrap();
    assert_eq!((&open["remaining_g"], open.get("warnings")), (&json!(1018.0), None));
    assert!(warned(
        &one(&mut db, json!({ "spool": 2, "kind": "weigh", "gross_g": 1100 })).unwrap(),
        "recorded as 212 g"
    ));
}

#[test]
fn sealed_mistakes() {
    let mut db = sealed();
    let both = json!({ "brand": "A", "material": "PLA", "color": "Red", "sealed_g": 1000, "gross_g": 1200 });
    assert!(add(&mut db, json!({ "spools": [both] })).unwrap_err().contains("not both"));
    let fixed = one(&mut db, json!({ "spool": 1, "kind": "correct", "fix": { "sealed_g": 750 } })).unwrap();
    assert_eq!((&fixed["remaining_g"], &fixed["sealed"]), (&json!(750.0), &json!(true)));
    let other = one(
        &mut stocked(),
        json!({ "spool": 1, "kind": "correct", "fix": { "sealed_g": 750 } }),
    );
    assert!(other.unwrap_err().contains("wasn't added as a sealed roll"));
}

#[test]
fn planning_opens_sealed_rolls_last() {
    let mut db = database();
    let roll =
        |grams: f64| json!({ "brand": "MatterHackers", "line": "Build", "material": "PLA", "color": "Red", "sealed_g": grams });
    let open = json!({ "brand": "MatterHackers", "line": "Build", "material": "PLA", "color": "Red", "gross_g": 1012, "spool_type": "MatterHackers Build" });
    add(&mut db, json!({ "spools": [roll(500.0), open, roll(1000.0)] })).unwrap();
    let plan =
        |grams: f64| plan_print(&db, json!({ "items": [{ "color": "red", "grams": grams }] })).unwrap()["plans"][0].clone();
    // The open spool has 800 g. The sealed 500 g roll is smaller, but stays shut.
    let small = plan(100.0);
    assert_eq!((&small["main"]["spool"], small["main"].get("sealed")), (&json!(2), None));
    let big = plan(850.0);
    assert_eq!(
        (
            &big["answer"],
            &big["main"]["spool"],
            &big["main"]["sealed"],
            &big["backups"][0]["spool"]
        ),
        (&json!("enough"), &json!(3), &json!(true), &json!(2))
    );
}

/// The live database already has spools and readings when 0003 runs.
#[test]
fn the_sealed_migration_keeps_every_figure() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(include_str!("../../../migrations/0001_baseline.sql"))
        .unwrap();
    db.execute_batch(include_str!("../../../migrations/0002_boxes.sql")).unwrap();
    db.execute_batch(
        "INSERT INTO filaments (brand, material, color) VALUES ('A', 'PLA', 'Red');
         INSERT INTO spools (filament_id, spool_type_id, place_id, home_id) VALUES (1, 1, 1, 1), (1, NULL, 1, 1), (1, 3, 1, 1), (1, 1, 1, 1);
         INSERT INTO readings (spool_id, kind, gross_g) VALUES (1, 'scale', 480), (2, 'scale', 377), (3, 'scale', 344);
         INSERT INTO readings (spool_id, kind, used_g) VALUES (1, 'use', 20), (4, 'use', 5);
         INSERT INTO reservations (project, spool_id, grams) VALUES ('Case', 1, 100);",
    )
    .unwrap();
    let stock = || {
        rows::<Value>(
            &db,
            "SELECT spool_id, place, home, scale_g, scale_at, empty_g, empty_source, remaining_g, remaining_low_g, remaining_high_g, reserved_g, problem FROM spool_stock ORDER BY spool_id",
            [],
        )
    };
    let before = stock();
    db.execute_batch(include_str!("../../../migrations/0003_sealed.sql")).unwrap();
    assert_eq!((before.len(), &before), (4, &stock()));
}
