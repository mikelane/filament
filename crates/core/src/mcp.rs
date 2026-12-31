//! A small, stateless MCP server: tools only, plain JSON replies, no sessions.
//!
//! It speaks the 2026-07-28 revision, where every request carries its own version, and the
//! older revisions that start with an `initialize` handshake.

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use crate::add::{self, AddSpools};
use crate::log::{self, LogSpools};
use crate::places::{self, FindPlaces};
use crate::print::{self, PlanPrint};
use crate::save::{self, SavePlaces};
use crate::spools::{self, FindSpools};

pub const MODERN: &str = "2026-07-28";
const LEGACY: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];

const PARSE_ERROR: i32 = -32700;
const INVALID_REQUEST: i32 = -32600;
const METHOD_NOT_FOUND: i32 = -32601;
const INVALID_PARAMS: i32 = -32602;
const HEADER_MISMATCH: i32 = -32020;
const UNSUPPORTED_VERSION: i32 = -32022;

const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const CAPABILITIES_KEY: &str = "io.modelcontextprotocol/clientCapabilities";
const SERVER_KEY: &str = "io.modelcontextprotocol/serverInfo";

/// The request headers the protocol cares about.
#[derive(Debug, Default, Clone)]
pub struct McpHeaders {
    pub version: Option<String>,
    pub method: Option<String>,
    pub name: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Era {
    Modern,
    Legacy,
}

#[derive(Debug, PartialEq)]
pub enum Tool {
    FindSpools(FindSpools),
    FindPlaces(FindPlaces),
    PlanPrint(PlanPrint),
    AddSpools(AddSpools),
    LogSpools(LogSpools),
    SavePlaces(SavePlaces),
}

impl Tool {
    pub fn name(&self) -> &'static str {
        match self {
            Self::FindSpools(_) => "find_spools",
            Self::FindPlaces(_) => "find_places",
            Self::PlanPrint(_) => "plan_print",
            Self::AddSpools(_) => "add_spools",
            Self::LogSpools(_) => "log_spools",
            Self::SavePlaces(_) => "save_places",
        }
    }
}

#[derive(Debug)]
pub struct Reply {
    pub status: u16,
    /// `None` for an accepted notification, which gets no body.
    pub body: Option<Value>,
}

/// A tool call waiting for its result.
#[derive(Debug)]
pub struct Pending {
    era: Era,
    id: Value,
}

#[derive(Debug)]
pub enum Step {
    Done(Reply),
    Run(Tool, Pending),
}

pub fn handle(headers: &McpHeaders, body: &[u8]) -> Step {
    match route(headers, body) {
        Ok(step) => step,
        Err(reply) => Step::Done(*reply),
    }
}

impl Pending {
    /// Wraps a tool's result. A failure is an ordinary result with `isError`, so Claude can read it and recover.
    pub fn finish(self, outcome: Result<Value, String>) -> Reply {
        let result = match outcome {
            Ok(value) => json!({
                "content": [{ "type": "text", "text": value.to_string() }],
                "structuredContent": value,
                "isError": false,
            }),
            Err(message) => json!({ "content": [{ "type": "text", "text": message }], "isError": true }),
        };
        success(self.era, &self.id, result)
    }
}

fn route(headers: &McpHeaders, body: &[u8]) -> Result<Step, Box<Reply>> {
    let message: Value =
        serde_json::from_slice(body).map_err(|_| failure(400, &Value::Null, PARSE_ERROR, "The body is not valid JSON"))?;
    let method = message.get("method").and_then(Value::as_str);
    let (Some(method), Some("2.0")) = (method, message.get("jsonrpc").and_then(Value::as_str)) else {
        return Err(failure(400, &Value::Null, INVALID_REQUEST, "Send one JSON-RPC 2.0 request"));
    };

    let id = match message.get("id") {
        None => return Ok(Step::Done(Reply { status: 202, body: None })),
        Some(id @ (Value::String(_) | Value::Number(_))) => id.clone(),
        Some(_) => {
            return Err(failure(
                400,
                &Value::Null,
                INVALID_REQUEST,
                "The id must be a string or number",
            ));
        }
    };
    let params = message.get("params").cloned().unwrap_or_else(|| json!({}));
    let era = era(headers, method, &params, &id)?;

    let result = match (era, method) {
        (Era::Legacy, "initialize") => {
            let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or_default();
            let version = LEGACY.into_iter().find(|known| *known == asked).unwrap_or(LEGACY[0]);
            json!({ "protocolVersion": version, "capabilities": { "tools": {} }, "serverInfo": server_info(), "instructions": INSTRUCTIONS })
        }
        (Era::Legacy, "ping") => json!({}),
        (Era::Modern, "server/discover") => {
            let versions: Vec<_> = std::iter::once(MODERN).chain(LEGACY).collect();
            cacheable(
                json!({ "supportedVersions": versions, "capabilities": { "tools": {} }, "serverInfo": server_info(), "instructions": INSTRUCTIONS }),
            )
        }
        (Era::Modern, "tools/list") => cacheable(json!({ "tools": definitions() })),
        (Era::Legacy, "tools/list") => json!({ "tools": definitions() }),
        (_, "tools/call") => {
            let tool = tool(&params).map_err(|problem| failure(era.error_status(), &id, INVALID_PARAMS, &problem))?;
            return Ok(Step::Run(tool, Pending { era, id }));
        }
        _ => {
            let status = if era == Era::Modern { 404 } else { 200 };
            return Err(failure(status, &id, METHOD_NOT_FOUND, "Method not found"));
        }
    };
    Ok(Step::Done(success(era, &id, result)))
}

impl Era {
    /// Older clients expect JSON-RPC errors inside a 200.
    fn error_status(self) -> u16 {
        match self {
            Self::Modern => 400,
            Self::Legacy => 200,
        }
    }
}

/// Works out which revision the client speaks. Modern requests must repeat their details in headers.
fn era(headers: &McpHeaders, method: &str, params: &Value, id: &Value) -> Result<Era, Box<Reply>> {
    let meta = params.get("_meta");
    let in_body = meta.and_then(|meta| meta.get(VERSION_KEY)).and_then(Value::as_str);
    let in_header = headers.version.as_deref();

    if in_body.is_none() && (method == "initialize" || in_header.is_none_or(|version| LEGACY.contains(&version))) {
        return Ok(Era::Legacy);
    }

    let mismatch = |what: &str| {
        failure(
            400,
            id,
            HEADER_MISMATCH,
            &format!("Header mismatch: {what} is missing or differs from the body"),
        )
    };
    if in_header.is_none() || in_body != in_header {
        return Err(mismatch("MCP-Protocol-Version"));
    }
    if in_header != Some(MODERN) {
        let mut reply = failure(400, id, UNSUPPORTED_VERSION, "Unsupported protocol version");
        if let Some(body) = &mut reply.body {
            let supported: Vec<_> = std::iter::once(MODERN).chain(LEGACY).collect();
            body["error"]["data"] = json!({ "supported": supported, "requested": in_header });
        }
        return Err(reply);
    }
    if headers.method.as_deref() != Some(method) {
        return Err(mismatch("Mcp-Method"));
    }
    if method == "tools/call"
        && headers.name.as_deref().and_then(plain) != params.get("name").and_then(Value::as_str).map(String::from)
    {
        return Err(mismatch("Mcp-Name"));
    }
    if !meta.and_then(|meta| meta.get(CAPABILITIES_KEY)).is_some_and(Value::is_object) {
        return Err(failure(400, id, INVALID_PARAMS, &format!("_meta needs {CAPABILITIES_KEY}")));
    }
    Ok(Era::Modern)
}

/// Header values that aren't plain ASCII arrive as `=?base64?…?=`.
fn plain(value: &str) -> Option<String> {
    match value.strip_prefix("=?base64?").and_then(|rest| rest.strip_suffix("?=")) {
        Some(encoded) => String::from_utf8(STANDARD.decode(encoded).ok()?).ok(),
        None => Some(value.to_owned()),
    }
}

/// Always in the same order, so clients can cache the list.
fn definitions() -> [Value; 6] {
    [
        spools::definition(),
        places::definition(),
        print::definition(),
        add::definition(),
        log::definition(),
        save::definition(),
    ]
}

fn tool(params: &Value) -> Result<Tool, String> {
    let name = params.get("name").and_then(Value::as_str).ok_or("params.name is required")?;
    let arguments = match params.get("arguments") {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(arguments) => arguments.clone(),
    };
    fn read<T: DeserializeOwned>(name: &str, arguments: Value, tool: fn(T) -> Tool) -> Result<Tool, String> {
        serde_json::from_value(arguments)
            .map(tool)
            .map_err(|error| format!("{name}: {error}"))
    }
    match name {
        "find_spools" => read(name, arguments, Tool::FindSpools),
        "find_places" => read(name, arguments, Tool::FindPlaces),
        "plan_print" => read(name, arguments, Tool::PlanPrint),
        "add_spools" => read(name, arguments, Tool::AddSpools),
        "log_spools" => read(name, arguments, Tool::LogSpools),
        "save_places" => read(name, arguments, Tool::SavePlaces),
        _ => Err(format!("Unknown tool: {name}")),
    }
}

const INSTRUCTIONS: &str = "The live record of Mike's 3D printer filament: his spools and the storage boxes, dry boxes, dryers, AMS, \
    printers and shelf that hold them. Check here first for any question about his filament, spools or filament boxes, before \
    email, past chats or memory, which can be out of date. For a print: use plan_print to check there's enough and pick the spools. \
    When you send it to the printer, call log_spools right away with the expected grams for each spool, without waiting to be asked. \
    A failed or canceled print doesn't need undoing, because the next weigh-in corrects the total.";

fn server_info() -> Value {
    json!({ "name": "filament", "title": "Filament inventory", "version": env!("CARGO_PKG_VERSION") })
}

/// A minute, so new tools show up soon after a deploy. Private, because the server needs a sign-in.
fn cacheable(mut result: Value) -> Value {
    result["ttlMs"] = json!(60_000);
    result["cacheScope"] = json!("private");
    result
}

fn success(era: Era, id: &Value, mut result: Value) -> Reply {
    if era == Era::Modern {
        result["resultType"] = json!("complete");
        result["_meta"] = json!({ SERVER_KEY: server_info() });
    }
    Reply {
        status: 200,
        body: Some(json!({ "jsonrpc": "2.0", "id": id, "result": result })),
    }
}

fn failure(status: u16, id: &Value, code: i32, message: &str) -> Box<Reply> {
    let body = json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } });
    Box::new(Reply {
        status,
        body: Some(body),
    })
}

/// Browsers always send `Origin`. Anything but Claude, ChatGPT, this site or a local client is refused.
pub fn origin_allowed(origin: Option<&str>, own_host: &str) -> bool {
    let Some(origin) = origin else { return true };
    let Some((scheme, host)) = origin.split_once("://") else {
        return false;
    };
    match scheme {
        "https" => host == own_host || ["claude.ai", "claude.com", "chatgpt.com"].contains(&host),
        "http" => {
            let name = host.rsplit_once(':').map_or(host, |(name, _port)| name);
            name == "localhost" || name == "127.0.0.1"
        }
        _ => false,
    }
}
