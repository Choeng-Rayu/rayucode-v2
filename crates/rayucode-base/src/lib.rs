//! `rayucode-base`: foundational layer of the rayu application core.
//!
//! This crate holds the downward-closed set of modules that the upper
//! server/tool/agent layer (`rayucode-app-core`) depends on: provider, auth,
//! config, session, message, memory, telemetry, and their supporting leaves.
//! Splitting it out lets the two halves compile as separate rustc units so the
//! largest compilation unit (and its peak memory) is roughly halved.
//!
//! `rayucode-app-core` re-exports this crate via `pub use rayucode_base::*`, so every
//! existing `crate::<module>` path in the upper layers keeps resolving.
// Tests hold the std env/home serialization lock across awaits on purpose.
#![cfg_attr(test, allow(clippy::await_holding_lock))]
#![allow(
    unknown_lints,
    clippy::collapsible_match,
    clippy::manual_checked_ops,
    clippy::unnecessary_sort_by,
    clippy::useless_conversion
)]

pub mod agent_profiles;
pub mod applets;
pub mod auth;
pub mod background;
pub mod browser;
pub mod browser_detect;
pub mod bus;
pub mod cache_invalidation;
pub mod cache_tracker;
pub mod claude_bridge;
pub mod claude_live;
pub mod claude_setup;
pub mod client_focus;
pub mod client_input;
pub mod cloud_environment;
pub mod compaction;
pub mod companion_client;
pub mod config;
pub mod console;
pub mod context_usage;
pub mod copilot_usage;
pub mod detected_emails;
#[cfg(feature = "embeddings")]
pub mod embedding;
pub mod embedding_backend;
#[cfg(not(feature = "embeddings"))]
pub mod embedding_stub;
pub mod env;
pub mod external_auth;
pub mod file_changes;
pub mod gateway;
pub mod generated_image;
pub mod github;
pub mod gmail;
pub mod goal;
pub mod google_calendar;
pub mod hooks;
pub mod id;
pub mod image_normalize;
pub mod import;
pub mod inherited_children;
pub mod jev;
pub mod kv_cache_monitor;
pub mod legacy_compat;
pub mod live_tests;
pub mod logging;
pub mod mcp;
pub mod memory;
pub mod memory_agent;
pub mod memory_graph;
pub mod memory_jev;
pub mod memory_judge_metrics;
pub mod memory_log;
pub mod memory_rerank;
pub mod memory_types;
pub mod message;
pub mod model_pricing;
pub mod model_usage;
pub mod output_style;
pub mod plan;
pub mod platform;
pub mod power_inhibit;
pub mod process_memory;
pub mod process_title;
pub mod project_init;
pub mod project_map;
pub mod prompt;
pub mod protocol;
pub mod provider;
pub mod provider_activity;
pub mod provider_catalog;
pub mod rayu;
pub mod recent_session_index;
pub mod registry;
pub mod runtime_activity;
pub mod runtime_memory_log;
pub mod safety;
pub mod scratch_maintenance;
pub mod session;
pub mod session_list_cache;
pub mod session_metrics;
pub mod session_telemetry;
pub mod side_panel;
pub mod sidecar;
pub mod skill;
pub mod soft_interrupt_store;
pub mod sponsors;
pub mod stdin_detect;
pub mod storage;
pub mod telegram;
pub mod telemetry {
    pub use rayucode_telemetry_core::*;
}
pub mod terminal_launch;
pub mod todo;
pub mod transcript_sample;
pub mod transport;
pub mod usage;
pub mod util;
pub mod voice_intent;
#[cfg(not(feature = "embeddings"))]
pub use embedding_stub as embedding;
pub use rayucode_core::product;
pub use rayucode_core::{terminal_eprint, terminal_eprintln, terminal_print, terminal_println};
