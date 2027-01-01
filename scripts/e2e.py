#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = ["cryptography>=43"]
# ///
"""Runs the Worker in `wrangler dev` with a local database and a stand-in for Cloudflare Access.

There is no switch that turns sign-in off, so this signs its own tokens with its own key.
"""

import base64, concurrent.futures, http.server, json, os, signal, subprocess, sys, tempfile, threading, time
import urllib.error, urllib.request
from pathlib import Path

from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import padding, rsa

ROOT = Path(__file__).resolve().parent.parent
PORT = 8799
URL = f"http://127.0.0.1:{PORT}"
failures = 0


def b64(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def number(value: int) -> str:
    return b64(value.to_bytes((value.bit_length() + 7) // 8, "big"))


key, stranger = (rsa.generate_private_key(public_exponent=65537, key_size=2048) for _ in range(2))
public = key.public_key().public_numbers()
JWKS = json.dumps({"keys": [{"kid": "test", "kty": "RSA", "n": number(public.n), "e": number(public.e)}]}).encode()


class Keys(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200 if self.path == "/cdn-cgi/access/certs" else 404)
        self.end_headers()
        self.wfile.write(JWKS)

    def log_message(self, *_):
        pass


def token(signer=key, **changes) -> str:
    claims = {"iss": ISSUER, "aud": ["test-aud"], "exp": int(time.time()) + 300, "email": "me@example.com"} | changes
    signed = f"{b64(json.dumps({'alg': 'RS256', 'kid': 'test'}).encode())}.{b64(json.dumps(claims).encode())}"
    return f"{signed}.{b64(signer.sign(signed.encode(), padding.PKCS1v15(), hashes.SHA256()))}"


def send(body=None, *, jwt=None, path="/mcp", method="POST", **headers):
    data = None if body is None else body if isinstance(body, bytes) else json.dumps(body).encode()
    request = urllib.request.Request(URL + path, data=data, method=method)
    request.add_header("Content-Type", "application/json")
    if jwt:
        request.add_header("Cf-Access-Jwt-Assertion", jwt)
    for name, value in headers.items():
        request.add_header(name.replace("_", "-"), value)
    try:
        with urllib.request.urlopen(request, timeout=20) as response:
            status, text = response.status, response.read()
    except urllib.error.HTTPError as error:
        status, text = error.code, error.read()
    try:
        return status, json.loads(text)
    except ValueError:
        return status, None


def check(name: str, actual, expected):
    global failures
    ok = actual == expected
    failures += not ok
    print("PASS" if ok else "FAIL", name, "" if ok else f"got {actual!r}, expected {expected!r}")


def run_checks():
    ping = {"jsonrpc": "2.0", "id": 1, "method": "ping"}
    check("no sign-in", send(ping)[0], 403)
    check("nonsense token", send(ping, jwt="a.b.c")[0], 403)
    check("someone else's key", send(ping, jwt=token(stranger))[0], 403)
    check("expired", send(ping, jwt=token(exp=int(time.time()) - 60))[0], 403)
    check("another app's token", send(ping, jwt=token(aud=["other"]))[0], 403)
    check("no sign-in, other path", send(path="/", method="GET")[0], 403)

    jwt = token()
    check("ping", send(ping, jwt=jwt), (200, {"jsonrpc": "2.0", "id": 1, "result": {}}))
    check("GET is refused", send(method="GET", jwt=jwt)[0], 405)
    check("unknown path", send(ping, path="/nope", jwt=jwt)[0], 404)
    check("strange website", send(ping, jwt=jwt, Origin="https://evil.com")[0], 403)
    check("oversized body", send(b" " * 300_000, jwt=jwt)[0], 413)
    check("notification", send({"jsonrpc": "2.0", "method": "notifications/initialized"}, jwt=jwt), (202, None))

    def tool(name, arguments):
        body = {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": name, "arguments": arguments}}
        result = send(body, jwt=jwt)[1]["result"]
        return result["content"][0]["text"] if result["isError"] else result["structuredContent"]

    def call(arguments):
        return tool("find_places", arguments)

    check("all places", call({})["count"], 34)
    check("boxes", call({"kind": "box"})["count"], 24)
    check("Box 1 only", [place["name"] for place in call({"name": "box 1"})["places"]], ["Box 1"])
    check("quotes are data, not SQL", call({"name": "' OR 1=1 --"})["count"], 0)
    check("beads due", call({"beads_due": True})["count"], 0)

    meta = {"io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientCapabilities": {}}
    body = {"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "find_places", "arguments": {"name": "AMS"}, "_meta": meta}}
    status, reply = send(body, jwt=jwt, MCP_Protocol_Version="2026-07-28", Mcp_Method="tools/call", Mcp_Name="find_places")
    check("new protocol", (status, reply["result"]["resultType"], reply["result"]["structuredContent"]["places"][0]["capacity"]), (200, "complete", 9))

    pink = {"brand": "Protopasta", "material": "HTPLA", "color": "Fluorescent Pink", "gross_g": 657, "spool_type": "Protopasta white plastic, 500 g", "place": "AMS", "slot": "1"}
    green = {"brand": "Overture", "material": "PETG", "color": "Green", "gross_g": 344, "spool_type": "Overture black plastic"}
    request = {"spools": [pink, green]}
    preview = tool("add_spools", request | {"dry_run": True})
    check("dry run", ([spool["spool"] for spool in preview["added"]], tool("find_spools", {})["count"]), ([1, 2], 0))
    check("a key is required", "key is required" in tool("add_spools", request), True)
    saved = tool("add_spools", request | {"key": preview["key"]})
    check("add two", [(spool["spool"], spool["remaining_g"], spool["place"], spool["home"]) for spool in saved["added"]], [(1, 497, "AMS", "Box 1"), (2, 109, "Box 2", "Box 2")])
    repeat = tool("add_spools", request | {"key": preview["key"]})
    check("same key again", (repeat["added"], repeat["repeat"], tool("find_spools", {})["count"]), (saved["added"], True, 2))
    check("same key, other request", "already used" in tool("add_spools", {"spools": [green], "key": preview["key"]}), True)
    bad = tool("add_spools", {"spools": [green, pink], "key": "bad"})
    check("one bad spool saves nothing", ("already in slot" in bad, tool("find_spools", {})["count"]), (True, 2))
    fixed = tool("add_spools", {"spools": [green], "key": "bad"})
    check("a refused key can be used again", fixed["added"][0]["spool"], 3)
    found = tool("find_spools", {"text": "green petg"})
    check("find by color", [(spool["spool"], spool["remaining_low_g"], spool["remaining_high_g"]) for spool in found["spools"]], [(2, 95, 109), (3, 95, 109)])

    with concurrent.futures.ThreadPoolExecutor(6) as pool:
        racing = list(pool.map(lambda _: tool("add_spools", {"spools": [green], "key": "race"}), range(6)))
    check("six retries at once", ({json.dumps(result["added"]) if isinstance(result, dict) else result for result in racing}.__len__(), tool("find_spools", {})["count"]), (1, 4))

    changed = tool("save_places", {"key": "beads", "places": [{"name": "Box 2", "beads_days": 30}], "events": [{"place": "Box 2", "kind": "beads_changed", "at": "2026-12-01T00:00:00Z"}]})
    check("bead change", (changed["now"][0]["name"], changed["now"][0]["beads_due"], changed["now"][0]["spools_here"]), ("Box 2", "2026-12-31", 3))
    again = tool("save_places", {"key": "beads", "places": [{"name": "Box 2", "beads_days": 30}], "events": [{"place": "Box 2", "kind": "beads_changed", "at": "2026-12-01T00:00:00Z"}]})
    check("bead change retried", again.get("repeat"), True)

    events = [{"spool": 1, "kind": "reserve", "reserve_g": 100, "project": "Case"}, {"spool": 1, "kind": "use", "used_g": 60, "project": "Case"}, {"spool": 1, "kind": "move", "place": "PolyDryer 1"}]
    preview = tool("log_spools", {"dry_run": True, "events": events})
    check("log dry run", (preview["logged"][2]["remaining_g"], tool("find_spools", {"spool": 1})["spools"][0]["remaining_g"]), (437, 497))
    logged = tool("log_spools", {"key": "log", "events": events})
    row = tool("find_spools", {"spool": 1})["spools"][0]
    check("reserve, print and move", (logged["logged"][2]["remaining_g"], row["remaining_g"], row["reserved_g"], row["place"], row["home"]), (437, 437, 40, "PolyDryer 1", "Box 1"))
    check("log retried", (tool("log_spools", {"key": "log", "events": events})["repeat"], tool("find_spools", {"spool": 1})["spools"][0]["remaining_g"]), (True, 437))
    tool("log_spools", {"key": "back", "events": [{"spool": 1, "kind": "move", "place": "home"}]})
    tool("log_spools", {"key": "log", "events": events})
    check("late retry of an old move", tool("find_spools", {"spool": 1})["spools"][0]["place"], "Box 1")
    bad = tool("log_spools", {"key": "bad log", "events": [{"spool": 1, "kind": "use", "used_g": 5}, {"spool": 1, "kind": "weigh", "gross_g": 100}]})
    check("one bad event saves nothing", ("Event 2 of 2" in bad, tool("find_spools", {"spool": 1})["spools"][0]["remaining_g"]), (True, 437))
    with concurrent.futures.ThreadPoolExecutor(5) as pool:
        list(pool.map(lambda n: tool("log_spools", {"key": f"print {n}", "events": [{"spool": 1, "kind": "use", "used_g": 10}]}), range(5)))
    check("five prints at once all count", tool("find_spools", {"spool": 1})["spools"][0]["remaining_g"], 387)
    done = tool("log_spools", {"key": "done", "events": [{"spool": 1, "kind": "finish", "empty_g": 163}]})["logged"][0]
    check("finish", (done["projects_short"][0]["still_needs_g"], tool("find_spools", {"spool": 1})["spools"][0].get("finished_at") is not None), (40, True))
    back = tool("log_spools", {"key": "undo", "events": [{"spool": 1, "kind": "reopen", "place": "home"}]})["logged"][0]
    check("reopen", (back["remaining_g"], back["reservations_not_restored"][0]["project"]), (384, "Case"))
    asked = tool("log_spools", {"key": "type", "type_weights": [{"spool_type": "Overture black plastic", "empty_g": 240}]})
    check("a shared weight needs a yes", "get his yes first" in asked, True)
    tool("log_spools", {"key": "type", "type_weights": [{"spool_type": "Overture black plastic", "empty_g": 240, "from_g": 235}]})
    check("shared weight changed", tool("find_spools", {"spool": 2})["spools"][0]["remaining_g"], 104)

    plan = tool("plan_print", {"items": [{"color": "pink", "grams": 120}, {"material": "PETG", "color": "green", "grams": 60}]})
    check("plan a print", (plan["ready"], [item["main"]["spool"] for item in plan["plans"]], plan["plans"][0]["main"]["place"]), (True, [1, 2], "Box 1"))
    sent = tool("log_spools", {"key": "sent", "events": plan["log_when_sent"]})
    check("log it when it's sent", [event["remaining_g"] for event in sent["logged"]], [264, 44])
    waste = tool("log_spools", {"key": "waste", "events": [{"spool": 1, "kind": "weigh", "gross_g": 400}]})["logged"][0]
    check("the scale shows the waste", (waste["less_than_expected_g"], waste["remaining_g"]), (27, 237))
    check("not enough", tool("plan_print", {"items": [{"color": "pink", "grams": 300}]})["plans"][0]["answer"], "not enough")
    roll = tool("add_spools", {"key": "roll", "spools": [{"brand": "Polymaker", "material": "PETG", "color": "Orange", "sealed_g": 1000}]})["added"][0]
    check("add a sealed roll", (roll["sealed"], roll["remaining_g"]), (True, 1000))
    check("plan with a sealed roll", tool("plan_print", {"items": [{"color": "orange", "grams": 319}]})["plans"][0]["main"]["sealed"], True)
    opened = tool("log_spools", {"key": "open", "events": [{"spool": roll["spool"], "kind": "weigh", "gross_g": 1180}]})["logged"][0]
    check("open it", (opened["estimated_empty_g"], opened["remaining_g"], "sealed" in opened), (180, 1000, False))
    check("ChatGPT's address", send(ping, jwt=jwt, Origin="https://chatgpt.com")[0], 200)


with tempfile.TemporaryDirectory() as state, http.server.ThreadingHTTPServer(("127.0.0.1", 0), Keys) as keys:
    threading.Thread(target=keys.serve_forever, daemon=True).start()
    ISSUER = f"http://127.0.0.1:{keys.server_port}"
    wrangler = ["npx", "wrangler"]
    subprocess.run([*wrangler, "d1", "migrations", "apply", "filament-db", "--local", "--persist-to", state], cwd=ROOT, check=True, stdout=subprocess.DEVNULL)
    log = open(Path(state) / "dev.log", "w+")
    dev = subprocess.Popen(
        [*wrangler, "dev", "--ip", "127.0.0.1", "--port", str(PORT), "--persist-to", state, "--var", f"ACCESS_ISSUER:{ISSUER}", "--var", "ACCESS_AUD:test-aud"],
        cwd=ROOT, stdout=log, stderr=log, stdin=subprocess.DEVNULL, start_new_session=True,
    )
    try:
        for _ in range(300):
            try:
                send(method="GET")
                break
            except (urllib.error.URLError, ConnectionError, TimeoutError):
                if dev.poll() is not None:
                    break
                time.sleep(1)
        run_checks()
    except Exception:
        log.seek(0)
        print(log.read()[-4000:], file=sys.stderr)
        raise
    finally:
        os.killpg(dev.pid, signal.SIGTERM)
        dev.wait(timeout=20)
        keys.shutdown()

sys.exit(f"{failures} failed" if failures else 0)
