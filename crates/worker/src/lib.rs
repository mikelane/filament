//! The Cloudflare side: HTTP, sign-in and running tools. The rules live in `filament-core`.

mod access;
mod db;

use filament_core::mcp::{self, McpHeaders, Reply, Step, Tool};
use worker::{Context, Date, Env, Headers, Method, Request, Response, Result, console_error, console_log, event};

const MAX_BODY_BYTES: usize = 256 * 1024;

#[event(fetch)]
async fn fetch(mut request: Request, env: Env, _ctx: Context) -> Result<Response> {
    // Every path is checked, so nothing here can be reached without a sign-in.
    if let Err(reason) = access::check(request.headers(), &env).await {
        console_log!("refused: {reason}");
        return Response::error("Forbidden", 403);
    }
    let url = request.url()?;
    if !mcp::origin_allowed(
        request.headers().get("Origin")?.as_deref(),
        url.host_str().unwrap_or_default(),
    ) {
        return Response::error("Forbidden origin", 403);
    }
    match (url.path(), request.method()) {
        ("/mcp", Method::Post) => serve(&mut request, &env).await,
        ("/mcp", _) => {
            let headers = Headers::new();
            headers.set("Allow", "POST")?;
            Ok(Response::error("Method not allowed", 405)?.with_headers(headers))
        }
        _ => Response::error("Not found", 404),
    }
}

async fn serve(request: &mut Request, env: &Env) -> Result<Response> {
    let headers = request.headers();
    let declared = headers.get("Content-Length")?.and_then(|length| length.parse::<usize>().ok());
    if declared.is_some_and(|length| length > MAX_BODY_BYTES) {
        return Response::error("Request too large", 413);
    }
    let mcp_headers = McpHeaders {
        version: headers.get("MCP-Protocol-Version")?,
        method: headers.get("Mcp-Method")?,
        name: headers.get("Mcp-Name")?,
    };
    let body = request.bytes().await?;
    if body.len() > MAX_BODY_BYTES {
        return Response::error("Request too large", 413);
    }

    match mcp::handle(&mcp_headers, &body) {
        Step::Done(reply) => respond(reply),
        Step::Run(tool, pending) => {
            let started = Date::now().as_millis();
            let name = tool.name();
            let outcome = run(tool, env).await.map_err(|error| {
                console_error!("{name} failed: {error}");
                format!("{name} failed. The details are in the Worker's logs.")
            });
            console_log!("{name} ok={} ms={}", outcome.is_ok(), Date::now().as_millis() - started);
            respond(pending.finish(outcome))
        }
    }
}

async fn run(tool: Tool, env: &Env) -> Result<serde_json::Value> {
    match tool {
        Tool::FindPlaces(filter) => db::find_places(env, filter).await,
    }
}

fn respond(reply: Reply) -> Result<Response> {
    let response = match reply.body {
        Some(body) => Response::from_json(&body)?,
        None => Response::empty()?,
    };
    Ok(response.with_status(reply.status))
}
