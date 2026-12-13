//! Which build channels a daemon may reload into.
//!
//! The `~/.rayu/builds` channels (`shared-server`, `stable`, `current`) belong to
//! the CLI's daemon. A daemon started for one product (`RAYU_PRODUCT=vscode` or
//! `desktop`, the legacy pre-v1.21 isolated fallback) runs the engine its app
//! bundled and verified, from that app's own store. Adopting the CLI channels on
//! reload once swapped VS Code's v3.0.70 engine for a stale debug build that
//! `shared-server` pointed at; the replacement then idled out and no VS Code
//! client could reconnect. Such a daemon reloads into its own binary and is
//! upgraded only through its app's `UpgradeRuntime` request.

use rayucode_core::product::Product;

/// True when this process is a product-isolated daemon.
pub(super) fn current_daemon_is_product_isolated() -> bool {
    is_product_isolated(Product::current())
}

fn is_product_isolated(product: Product) -> bool {
    product != Product::Cli
}

#[cfg(test)]
mod tests {
    use super::is_product_isolated;
    use rayucode_core::product::Product;

    #[test]
    fn only_the_cli_daemon_follows_the_shared_build_channels() {
        assert!(!is_product_isolated(Product::Cli));
        assert!(is_product_isolated(Product::Vscode));
        assert!(is_product_isolated(Product::Desktop));
    }
}
