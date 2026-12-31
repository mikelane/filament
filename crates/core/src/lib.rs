//! Everything that doesn't need Cloudflare: sign-in checks, the MCP protocol, tool
//! definitions and SQL. It builds and tests natively.

pub mod auth;
pub mod mcp;
pub mod places;
