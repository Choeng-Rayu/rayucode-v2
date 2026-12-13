//! Which shared CLI resources a product-isolated daemon may adopt.
//!
//! The `~/.rayu/builds` channels (`shared-server`, `stable`, `current`) and the
//! global loopback Claude bridge ports (`7644` / `7645`) belong to the shared
//! CLI daemon (`Product::Cli`). A daemon started for one product
//! (`RAYU_PRODUCT=vscode` or `desktop`, the legacy pre-v1.21 isolated fallback)
//! runs the engine its app bundled and reads its own per-product sign-in file
//! (`~/.rayu/auth/<product>.json`).
//!
//! - Reloading from CLI build channels once swapped VS Code's engine for a
//!   stale debug build; such a daemon reloads into its own binary and is
//!   upgraded only through its app's `UpgradeRuntime` request.
//! - Binding the global Claude bridge ports in an isolated daemon squats on
//!   `127.0.0.1:7644` while serving `auth/<product>.json` instead of
//!   `rayu-auth.json`, making `rayu --claude-code` fail with HTTP 401
//!   "No Rayu credentials" right after `rayu login`.

use rayucode_core::product::Product;

/// True when this process is a product-isolated daemon.
pub(super) fn current_daemon_is_product_isolated() -> bool {
    is_product_isolated(Product::current())
}

/// True when this daemon should bind the global loopback Claude bridge
/// listeners (`7644` / `7645`).
///
/// Explicit overrides (used by the bridge's own tests on ephemeral port `0`)
/// always opt in. Otherwise, only the long-lived shared/CLI daemon binds the
/// bridge: test builds, temporary servers (`RAYU_TEMP_SERVER`), and
/// product-isolated daemons (`RAYU_PRODUCT=vscode|desktop`) stay off the
/// shared ports.
pub(super) fn should_spawn_claude_bridge(
    has_config_override: bool,
    is_test_build: bool,
    is_temporary_server: bool,
    product: Product,
) -> bool {
    if has_config_override {
        return true;
    }
    !is_test_build && !is_temporary_server && !is_product_isolated(product)
}

fn is_product_isolated(product: Product) -> bool {
    product != Product::Cli
}

#[cfg(test)]
mod tests {
    use super::{is_product_isolated, should_spawn_claude_bridge};
    use rayucode_core::product::Product;

    #[test]
    fn only_the_cli_daemon_follows_the_shared_build_channels() {
        assert!(!is_product_isolated(Product::Cli));
        assert!(is_product_isolated(Product::Vscode));
        assert!(is_product_isolated(Product::Desktop));
    }

    #[test]
    fn only_the_shared_cli_daemon_binds_the_global_claude_bridge() {
        assert!(should_spawn_claude_bridge(
            false,
            false,
            false,
            Product::Cli
        ));
        assert!(!should_spawn_claude_bridge(
            false,
            false,
            false,
            Product::Vscode
        ));
        assert!(!should_spawn_claude_bridge(
            false,
            false,
            false,
            Product::Desktop
        ));
        assert!(!should_spawn_claude_bridge(
            false,
            false,
            true,
            Product::Cli
        ));
        assert!(!should_spawn_claude_bridge(
            false,
            true,
            false,
            Product::Cli
        ));
        // Explicit test overrides (ephemeral port 0) still opt in.
        assert!(should_spawn_claude_bridge(
            true,
            true,
            true,
            Product::Vscode
        ));
    }
}
