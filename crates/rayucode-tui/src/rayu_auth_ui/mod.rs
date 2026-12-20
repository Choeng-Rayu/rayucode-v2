//! Shared Rayu authentication state machine, async runner, and theme-aware
//! ratatui renderer for the standalone first-launch & post-logout auth screen.
//!
//! Enforces the CLI single-auth rule: users choose either RayuCode Auth
//! (browser OAuth) or a Rayu API key — never both simultaneously.

pub mod render;
pub mod runner;
pub mod state;

#[cfg(test)]
mod tests;

pub use runner::{RayuAuthOutcome, RayuAuthRunner};
pub use state::{
    AuthPromptReason, RayuAuthConfig, RayuAuthEffect, RayuAuthInitialView, RayuAuthState,
    RayuAuthView,
};
