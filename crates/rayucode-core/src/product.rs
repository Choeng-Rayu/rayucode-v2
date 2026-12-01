//! Which RayuCode product this process runs as: CLI/TUI, VS Code, or Desktop.
//!
//! Every product shares one `~/.rayu` home: sessions, skills, MCP servers,
//! configuration, memory, provider credentials and the `RAYU_API_KEY` are the
//! same for all three. Only two things are separated per product:
//!
//! - the Rayu account sign-in file (see `rayucode-base::rayu::session`), so
//!   signing out of one product never signs out the others, and
//! - the runtime directory holding the daemon/API sockets, so each product
//!   runs its own daemon and never steals another product's socket.
//!
//! The product is chosen once at startup with `rayu --product <p>` (which
//! sets [`RAYU_PRODUCT_ENV`]) and is inherited by the daemon the process
//! spawns. It is deliberately a different variable from
//! `RAYU_CLIENT_PRODUCT`: that one is attribution only and may be changed
//! while running (ACP sets it from the client's `initialize`), which must not
//! move sockets or credentials mid-process.
//!
//! When `RAYU_PRODUCT` is unset the product is [`Product::Cli`], which keeps
//! every path exactly where it was before product separation existed.

/// Environment variable carrying the canonical product for this process tree.
pub const RAYU_PRODUCT_ENV: &str = "RAYU_PRODUCT";

/// A RayuCode product surface that signs in and runs a daemon of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Product {
    Cli,
    Vscode,
    Desktop,
}

impl Product {
    pub const ALL: [Product; 3] = [Product::Cli, Product::Vscode, Product::Desktop];

    /// Canonical identifier: `cli`, `vscode` or `desktop`.
    pub fn as_str(self) -> &'static str {
        match self {
            Product::Cli => "cli",
            Product::Vscode => "vscode",
            Product::Desktop => "desktop",
        }
    }

    /// Parse a canonical id or a legacy alias (`rayucode` = VS Code,
    /// `studio` = Desktop). Case-insensitive; surrounding whitespace ignored.
    pub fn parse(raw: &str) -> Option<Product> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "cli" | "tui" => Some(Product::Cli),
            "vscode" | "rayucode" | "vs-code" => Some(Product::Vscode),
            "desktop" | "studio" => Some(Product::Desktop),
            _ => None,
        }
    }

    /// The product of this process: `RAYU_PRODUCT`, or CLI when unset or
    /// unrecognized.
    pub fn current() -> Product {
        std::env::var(RAYU_PRODUCT_ENV)
            .ok()
            .and_then(|raw| Product::parse(&raw))
            .unwrap_or(Product::Cli)
    }

    /// Subdirectory of the platform runtime dir holding this product's
    /// sockets. `None` for the CLI, whose sockets stay at the top level so
    /// every existing CLI/TUI client keeps finding the shared daemon.
    pub fn runtime_subdir(self) -> Option<&'static str> {
        match self {
            Product::Cli => None,
            Product::Vscode => Some("rayu-vscode"),
            Product::Desktop => Some("rayu-desktop"),
        }
    }
}

impl std::fmt::Display for Product {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_canonical_ids_and_legacy_aliases() {
        assert_eq!(Product::parse("cli"), Some(Product::Cli));
        assert_eq!(Product::parse(" VSCode "), Some(Product::Vscode));
        assert_eq!(Product::parse("rayucode"), Some(Product::Vscode));
        assert_eq!(Product::parse("desktop"), Some(Product::Desktop));
        assert_eq!(Product::parse("studio"), Some(Product::Desktop));
        assert_eq!(Product::parse("api"), None);
        assert_eq!(Product::parse(""), None);
    }

    #[test]
    fn canonical_ids_round_trip() {
        for product in Product::ALL {
            assert_eq!(Product::parse(product.as_str()), Some(product));
        }
    }

    #[test]
    fn only_cli_keeps_top_level_runtime_dir() {
        assert_eq!(Product::Cli.runtime_subdir(), None);
        assert_eq!(Product::Vscode.runtime_subdir(), Some("rayu-vscode"));
        assert_eq!(Product::Desktop.runtime_subdir(), Some("rayu-desktop"));
    }
}
