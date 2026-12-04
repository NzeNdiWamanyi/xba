//! XBA — X Browser Assistant.
//!
//! A lightweight, general-purpose AI browser agent. See `xba_prd.md` for the
//! product requirements.

/// Crate version, from the cargo manifest.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// HTTP server: environment-based configuration, routing, health check
/// (PRD section 4, 5, 11).
pub mod server;

/// SQLite persistence: migrations and schema (PRD section 10).
pub mod persistence;

/// Supabase REST client: device lookup, heartbeat and revocation via
/// PostgREST (issue #5).
pub mod supabase;

/// Authentication store: token primitives, Telegram user upsert and SQLite
/// session lifecycle (issue #5).
pub mod auth;

/// Browser session lifecycle and control via CDP (PRD section 5, 6).
pub mod browser;

/// Agent loop: planning, execution, verification (PRD section 6, 8).
pub mod agent;

/// AI provider abstraction: providers, models, capabilities (PRD section 7).
pub mod providers;

#[cfg(test)]
mod tests {
    #[test]
    fn version_matches_cargo_manifest() {
        assert_eq!(super::VERSION, env!("CARGO_PKG_VERSION"));
        assert_eq!(super::VERSION, "0.1.0");
    }
}
