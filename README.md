# filament

A personal filament inventory that Claude and ChatGPT can use. One Rust Worker on Cloudflare serves an
[MCP](https://modelcontextprotocol.io) endpoint, and one D1 database holds the spools, their weights
and where they are.

It is built for one person, so it has no accounts, settings or web interface.

## How it works

- `crates/core` holds the rules: sign-in checks, the MCP protocol, tool definitions and SQL. It has no Cloudflare dependency and tests natively.
- `crates/worker` is a thin layer for HTTP, D1 and signing keys.
- `migrations` is the whole database schema.
- Cloudflare Access handles sign-in. The Worker also checks Access's signature on every request, and has no switch to turn that off.

## Tools

| Tool | What it does |
|---|---|
| `find_spools` | Finds spools by color, material, place or grams left |
| `find_places` | Lists boxes, dryers, the AMS and printers, with the spools in each and when beads are due |
| `plan_print` | Checks there is enough filament for a print, and picks the spools |
| `add_spools` | Adds spools, usually from photos of the label and scale, and picks a home box |
| `log_spools` | Records weights, prints, moves, drying, reservations, corrections and finished spools |
| `save_places` | Adds or changes places, and records bead changes and humidity |

A print is logged at its expected weight when it is sent. The next weigh-in corrects it, and shows the waste.

A roll still in its vacuum seal counts as full, using the net weight on its label. Its first weigh-in marks it as
opened and estimates what the empty spool weighs.

Every write takes a `key`. Repeating a call with the same key returns the first result and changes nothing.

## Test

You need Rust, Node and [uv](https://docs.astral.sh/uv/).

```sh
rustup target add wasm32-unknown-unknown
npm install
npm test
```

`npm test` runs the Rust tests, then calls the Worker in `wrangler dev` with a throwaway database.

## Deploy

```sh
npx wrangler login
npm run deploy
```

This runs the tests, applies any new migrations, then deploys.

To run your own copy, create a D1 database and an Access application with Managed OAuth, then change the
address, `ACCESS_ISSUER`, `ACCESS_AUD` and `database_id` in `wrangler.jsonc`. None of those values is a secret.

## License

[MIT](LICENSE)
