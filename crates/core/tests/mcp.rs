use filament_core::mcp::{McpHeaders, Reply, Step, Tool, handle, origin_allowed};
use filament_core::places::{FindPlaces, PlaceKind};
use serde_json::{Value, json};

fn legacy(body: Value) -> Step {
    handle(
        &McpHeaders {
            version: Some("2025-11-25".into()),
            ..Default::default()
        },
        body.to_string().as_bytes(),
    )
}

fn modern_headers(method: &str, name: Option<&str>) -> McpHeaders {
    McpHeaders {
        version: Some("2026-07-28".into()),
        method: Some(method.into()),
        name: name.map(Into::into),
    }
}

fn modern_body(method: &str, mut params: Value) -> Value {
    params["_meta"] =
        json!({ "io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientCapabilities": {} });
    json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })
}

fn done(step: Step) -> (u16, Value) {
    match step {
        Step::Done(Reply { status, body }) => (status, body.unwrap_or(Value::Null)),
        Step::Run(tool, _) => panic!("unexpected call to {}", tool.name()),
    }
}

#[test]
fn legacy_handshake() {
    let init =
        |version: &str| json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": { "protocolVersion": version } });
    let (status, body) = done(handle(&McpHeaders::default(), init("2025-06-18").to_string().as_bytes()));
    assert_eq!((status, &body["result"]["protocolVersion"]), (200, &json!("2025-06-18")));
    assert!(body["result"].get("resultType").is_none());

    let (_, body) = done(handle(&McpHeaders::default(), init("1999-01-01").to_string().as_bytes()));
    assert_eq!(body["result"]["protocolVersion"], "2025-11-25");

    assert_eq!(
        done(legacy(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))),
        (202, Value::Null)
    );
    assert_eq!(
        done(legacy(json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))).1["result"],
        json!({})
    );
    let (_, body) = done(legacy(json!({ "jsonrpc": "2.0", "id": "a", "method": "tools/list" })));
    assert_eq!(body["id"], "a");
    let names: Vec<_> = body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "find_spools",
            "find_places",
            "plan_print",
            "add_spools",
            "log_spools",
            "save_places"
        ]
    );
}

#[test]
fn modern_requests() {
    let (status, body) = done(handle(
        &modern_headers("server/discover", None),
        modern_body("server/discover", json!({})).to_string().as_bytes(),
    ));
    assert_eq!((status, &body["result"]["supportedVersions"][0]), (200, &json!("2026-07-28")));
    let (_, body) = done(handle(
        &modern_headers("tools/list", None),
        modern_body("tools/list", json!({})).to_string().as_bytes(),
    ));
    let result = &body["result"];
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["cacheScope"], "private");
    assert!(result["ttlMs"].is_u64());
    assert_eq!(result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"], "filament");
}

#[test]
fn modern_requests_must_match_their_headers() {
    let call = modern_body("tools/call", json!({ "name": "find_places" })).to_string();
    let code = |headers: McpHeaders| {
        let (status, body) = done(handle(&headers, call.as_bytes()));
        (status, body["error"]["code"].as_i64().unwrap())
    };
    assert_eq!(code(modern_headers("tools/list", Some("find_places"))), (400, -32020));
    assert_eq!(code(modern_headers("tools/call", Some("other"))), (400, -32020));
    assert_eq!(code(modern_headers("tools/call", None)), (400, -32020));
    assert_eq!(code(McpHeaders::default()), (400, -32020));

    // "find_places" in Base64 is the same name.
    let encoded = modern_headers("tools/call", Some("=?base64?ZmluZF9wbGFjZXM=?="));
    assert!(matches!(handle(&encoded, call.as_bytes()), Step::Run(..)));
}

#[test]
fn unknown_versions_and_methods() {
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": { "_meta": { "io.modelcontextprotocol/protocolVersion": "2099-01-01" } } });
    let headers = McpHeaders {
        version: Some("2099-01-01".into()),
        method: Some("tools/list".into()),
        name: None,
    };
    let (status, reply) = done(handle(&headers, body.to_string().as_bytes()));
    assert_eq!((status, &reply["error"]["code"]), (400, &json!(-32022)));
    assert_eq!(reply["error"]["data"]["supported"][0], "2026-07-28");

    let (status, reply) = done(handle(
        &modern_headers("nope", None),
        modern_body("nope", json!({})).to_string().as_bytes(),
    ));
    assert_eq!((status, &reply["error"]["code"]), (404, &json!(-32601)));
    assert_eq!(
        done(legacy(json!({ "jsonrpc": "2.0", "id": 1, "method": "nope" }))).1["error"]["code"],
        -32601
    );
}

#[test]
fn malformed_bodies() {
    for body in [
        "",
        "{",
        "[]",
        "null",
        "{}",
        r#"{"jsonrpc":"1.0","id":1,"method":"ping"}"#,
        r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#,
    ] {
        assert_eq!(done(handle(&McpHeaders::default(), body.as_bytes())).0, 400, "{body}");
    }
}

#[test]
fn tool_calls() {
    let call = |params: Value| legacy(json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": params }));
    let Step::Run(tool, pending) = call(json!({ "name": "find_places", "arguments": { "name": "Box 3", "kind": "box" } })) else {
        panic!()
    };
    assert_eq!(
        tool,
        Tool::FindPlaces(FindPlaces {
            name: Some("Box 3".into()),
            kind: Some(PlaceKind::Box),
            beads_due: None
        })
    );
    let body = pending.finish(Ok(json!({ "count": 1 }))).body.unwrap();
    assert_eq!(
        (&body["id"], &body["result"]["structuredContent"]["count"]),
        (&json!(7), &json!(1))
    );
    assert_eq!(body["result"]["content"][0]["text"], r#"{"count":1}"#);

    let Step::Run(_, pending) = call(json!({ "name": "find_places" })) else {
        panic!()
    };
    assert_eq!(pending.finish(Err("no".into())).body.unwrap()["result"]["isError"], true);

    for params in [
        json!({}),
        json!({ "name": "drop_tables" }),
        json!({ "name": "find_places", "arguments": { "kind": "drawer" } }),
        json!({ "name": "find_places", "arguments": { "colour": "x" } }),
    ] {
        assert_eq!(done(call(params)).1["error"]["code"], -32602);
    }
}

#[test]
fn origins() {
    let ok = |origin| origin_allowed(origin, "filament.mikelane.io");
    for origin in [
        None,
        Some("https://claude.ai"),
        Some("https://chatgpt.com"),
        Some("https://filament.mikelane.io"),
        Some("http://localhost:6274"),
        Some("http://127.0.0.1:1"),
    ] {
        assert!(ok(origin), "{origin:?}");
    }
    for origin in [
        "https://evil.com",
        "https://claude.ai.evil.com",
        "https://chatgpt.com.evil.com",
        "http://chatgpt.com",
        "http://claude.ai",
        "http://localhost.evil.com",
        "null",
        "",
    ] {
        assert!(!ok(Some(origin)), "{origin}");
    }
}
