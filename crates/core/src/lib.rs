//! Everything that doesn't need Cloudflare: sign-in checks, the MCP protocol, the tools'
//! rules and SQL. It builds and tests natively.

pub mod add;
pub mod auth;
pub mod log;
pub mod mcp;
pub mod places;
pub mod print;
pub mod save;
pub mod spools;
pub mod store;
pub mod time;
