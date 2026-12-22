//! Authoritative backend reconciliation and adopt-first hosted pairing.
//!
//! Keeps local `telegram-remote.json` aligned with the Rayu hosted backend's
//! `GET /telegram/link` state so a link completed in Telegram (or already linked
//! for the signed-in Rayu account) is adopted immediately without stranding the
//! CLI/TUI/Desktop/VS Code host in a stale pending or disconnected state.

use anyhow::{Context, Result, bail};
use rayucode_base::telegram::remote::{Link as RemoteLink, Mode, Pairing, Transport};
use rayucode_core::product::Product;

use super::{Link, claim_setup, load, replace, select_hosted_session_for};

pub const DEFAULT_HOSTED_BOT_USERNAME: &str = "rayu_clawbot";

#[derive(Clone)]
pub struct ReconcileOutcome {
    pub link: Option<Link>,
    pub changed: bool,
    pub error: Option<String>,
}

#[derive(Clone)]
pub enum HostedPairingOutcome {
    AlreadyLinked(Link),
    Pending {
        link: Link,
        url: String,
        code: String,
    },
}

fn clean_bot_username(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('@');
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn parse_rfc3339_timestamp(raw: Option<&str>) -> Option<i64> {
    let value = raw?.trim();
    if value.is_empty() {
        return None;
    }
    match chrono::DateTime::parse_from_rfc3339(value) {
        Ok(parsed) => Some(parsed.timestamp()),
        Err(error) => {
            crate::logging::debug(&format!(
                "Invalid Telegram pairing expiresAt timestamp `{value}`: {error}"
            ));
            None
        }
    }
}

fn resolve_pairing_url(username: &str, pairing: &Pairing) -> Result<String> {
    if let Some(deep_link) =
        pairing.deep_link.as_deref().map(str::trim).filter(|link| {
            link.starts_with("https://t.me/") && !link.chars().any(char::is_whitespace)
        })
    {
        return Ok(deep_link.to_owned());
    }
    rayucode_base::telegram::remote::pairing_url(username, &pairing.code)
}

async fn resolve_hosted_bot_username(
    transport: &Transport,
    remote_username: Option<&str>,
    fallback_username: Option<&str>,
    fail_when_unconfigured: bool,
) -> Result<String> {
    if let Some(name) = remote_username.and_then(clean_bot_username) {
        return Ok(name);
    }
    if let Some(name) = fallback_username.and_then(clean_bot_username) {
        return Ok(name);
    }
    match transport.hosted_bot().await {
        Ok(bot) => {
            if fail_when_unconfigured && !bot.configured {
                bail!("The hosted Telegram bot is unavailable");
            }
            if let Some(name) = bot.username.as_deref().and_then(clean_bot_username) {
                return Ok(name);
            }
            if fail_when_unconfigured {
                bail!("The hosted Telegram bot is unavailable");
            }
        }
        Err(error) => {
            crate::logging::debug(&format!(
                "Could not fetch hosted Telegram bot metadata: {error}"
            ));
        }
    }
    Ok(DEFAULT_HOSTED_BOT_USERNAME.to_owned())
}

fn mode_account(mode: &Mode) -> Option<i64> {
    match mode {
        Mode::Hosted { account, .. } => Some(*account),
        Mode::BotFather { .. } => None,
    }
}

fn resolve_reconcile_mode(
    local: Option<&Link>,
    preferred_product: Option<Product>,
) -> Option<Mode> {
    match local {
        Some(link) => match &link.mode {
            Mode::BotFather { .. } => None,
            Mode::Hosted { .. } => {
                if link.active_account() {
                    Some(link.mode.clone())
                } else if link.owner.is_none() && link.expired() {
                    select_hosted_session_for(preferred_product).map(|(product, session)| {
                        Mode::Hosted {
                            account: session.user.id,
                            auth_product: Some(product.as_str().to_string()),
                        }
                    })
                } else {
                    None
                }
            }
        },
        None => {
            select_hosted_session_for(preferred_product).map(|(product, session)| Mode::Hosted {
                account: session.user.id,
                auth_product: Some(product.as_str().to_string()),
            })
        }
    }
}

async fn apply_remote_hosted_link(
    local: Option<Link>,
    mode: Mode,
    remote: &RemoteLink,
    transport: &Transport,
) -> Result<ReconcileOutcome> {
    let target_account = mode_account(&mode);
    let same_account = local
        .as_ref()
        .is_some_and(|existing| mode_account(&existing.mode) == target_account);

    if remote.linked {
        let Some(owner) = remote.owner_chat_id() else {
            let msg = "Rayu backend reports Telegram is linked, but did not return a valid chat ID. Retry sync or run rayu telegram link --replace-existing.".to_string();
            crate::logging::warn(&format!("Telegram hosted reconcile: {msg}"));
            return Ok(ReconcileOutcome {
                link: local,
                changed: false,
                error: Some(msg),
            });
        };

        if same_account && let Some(existing) = local {
            if existing.owner.is_none() {
                let was_expired = existing.expired();
                if let Some(completed) = super::complete_pending_owner(
                    existing.generation,
                    owner,
                    remote.bot_username.as_deref(),
                )? {
                    crate::logging::info(&format!(
                        "Reconciled Telegram hosted link for @{} (chat {owner})",
                        completed.username
                    ));
                    if !was_expired
                        && let Err(error) = transport
                            .send(
                                owner,
                                "Rayu is linked. Use /sessions to choose a session.",
                                None,
                            )
                            .await
                    {
                        crate::logging::warn(&format!(
                            "Telegram welcome message skipped after reconcile: {error}"
                        ));
                    }
                    return Ok(ReconcileOutcome {
                        link: Some(completed),
                        changed: true,
                        error: None,
                    });
                }
                return Ok(ReconcileOutcome {
                    link: load()?,
                    changed: true,
                    error: None,
                });
            }
            if let Some(local_owner) = existing.owner
                && local_owner != owner
            {
                // Same account, different chat: the account was re-paired
                // elsewhere. Do not silently move control of this host to that
                // chat; unlink locally and require an explicit pairing here.
                let msg = format!(
                    "Telegram for @{} is now paired to a different chat; this host was unlinked. Run rayu telegram link here to pair it again.",
                    existing.username
                );
                crate::logging::warn(&format!(
                    "Telegram hosted reconcile: owner changed ({local_owner} -> {owner}); unlinking this host"
                ));
                replace(Some(existing.generation), None)?;
                return Ok(ReconcileOutcome {
                    link: None,
                    changed: true,
                    error: Some(msg),
                });
            }
            let mut updated = existing.clone();
            if let Some(remote_name) = remote.bot_username.as_deref().and_then(clean_bot_username) {
                updated.username = remote_name;
            }
            let changed = updated.owner != Some(owner)
                || updated.pending.is_some()
                || updated.pending_until.is_some()
                || updated.pairing_url.is_some()
                || updated.pairing_code.is_some()
                || updated.username != existing.username;
            updated.owner = Some(owner);
            updated.clear_pending_pairing();
            if !changed {
                return Ok(ReconcileOutcome {
                    link: Some(updated),
                    changed: false,
                    error: None,
                });
            }
            if replace(Some(updated.generation), Some(&updated))? {
                crate::logging::info(&format!(
                    "Reconciled Telegram hosted link for @{} (chat {owner})",
                    updated.username
                ));
                return Ok(ReconcileOutcome {
                    link: Some(updated),
                    changed: true,
                    error: None,
                });
            }
            return Ok(ReconcileOutcome {
                link: load()?,
                changed: true,
                error: None,
            });
        }

        let username =
            resolve_hosted_bot_username(transport, remote.bot_username.as_deref(), None, false)
                .await?;
        let mut adopted = Link::new(username, mode);
        adopted.owner = Some(owner);
        adopted.clear_pending_pairing();
        let expected = local.as_ref().map(|existing| existing.generation);
        if replace(expected, Some(&adopted))? {
            crate::logging::info(&format!(
                "Adopted existing Telegram hosted link for @{} (chat {owner})",
                adopted.username
            ));
            return Ok(ReconcileOutcome {
                link: Some(adopted),
                changed: true,
                error: None,
            });
        }
        return Ok(ReconcileOutcome {
            link: load()?,
            changed: true,
            error: None,
        });
    }

    if same_account
        && let Some(existing) = local.as_ref()
        && existing.owner.is_some()
    {
        if replace(Some(existing.generation), None)? {
            crate::logging::info(&format!(
                "Cleared stale local Telegram hosted link for @{} (backend reports unlinked)",
                existing.username
            ));
            return Ok(ReconcileOutcome {
                link: None,
                changed: true,
                error: None,
            });
        }
        return Ok(ReconcileOutcome {
            link: load()?,
            changed: true,
            error: None,
        });
    }

    Ok(ReconcileOutcome {
        link: local,
        changed: false,
        error: None,
    })
}

/// Reconcile local `telegram-remote.json` against the authoritative Rayu hosted
/// backend (`GET /telegram/link`).
///
/// Network/authentication/payload failures from the backend do not delete local
/// settings; they are returned in [`ReconcileOutcome::error`] alongside the
/// preserved local state.
pub async fn reconcile_hosted_link(preferred_product: Option<Product>) -> Result<ReconcileOutcome> {
    let local = load()?;
    let Some(mode) = resolve_reconcile_mode(local.as_ref(), preferred_product) else {
        return Ok(ReconcileOutcome {
            link: local,
            changed: false,
            error: None,
        });
    };
    let transport = Transport::new(mode.clone())?;
    let remote = match transport.link().await {
        Ok(remote) => remote,
        Err(error) => {
            return Ok(ReconcileOutcome {
                link: local,
                changed: false,
                error: Some(error.to_string()),
            });
        }
    };
    apply_remote_hosted_link(local, mode, &remote, &transport).await
}

/// Adopt an existing hosted Telegram link for the active Rayu account (when
/// `replace_existing` is `false`) or create a fresh hosted pairing link.
pub async fn hosted_pairing_outcome_for(
    preferred_product: Option<Product>,
    replace_existing: bool,
) -> Result<HostedPairingOutcome> {
    let _setup = claim_setup()?;
    let existing_local = load()?;
    if let Some(existing) = existing_local.as_ref()
        && matches!(existing.mode, Mode::BotFather { .. })
        && !existing.expired()
        && !replace_existing
    {
        bail!("Run rayu telegram disconnect before pairing another bot.");
    }

    let (auth_product_enum, session) = select_hosted_session_for(preferred_product)
        .context("Sign in locally with rayu login rayu before pairing the hosted bot.")?;
    let account = session.user.id;

    if let Some(existing) = existing_local.as_ref()
        && let Mode::Hosted {
            account: existing_account,
            ..
        } = existing.mode
        && existing_account != account
        && !existing.expired()
        && !replace_existing
    {
        bail!("Run rayu telegram disconnect before pairing another bot.");
    }

    let mode = Mode::Hosted {
        account,
        auth_product: Some(auth_product_enum.as_str().to_string()),
    };
    let transport = Transport::new(mode.clone())?;
    let remote = transport.link().await?;
    if remote.linked {
        if !replace_existing {
            let outcome =
                apply_remote_hosted_link(existing_local, mode, &remote, &transport).await?;
            if let Some(error) = outcome.error {
                bail!("{error}");
            }
            if let Some(link) = outcome.link
                && link.owner.is_some()
            {
                return Ok(HostedPairingOutcome::AlreadyLinked(link));
            }
            bail!(
                "This Rayu account already has a Telegram link, but local settings could not be updated. Retry or run rayu telegram link --replace-existing."
            );
        }
        transport.unlink().await?;
    }

    let pairing = transport.pair().await?;
    let username =
        resolve_hosted_bot_username(&transport, pairing.bot_username.as_deref(), None, true)
            .await?;
    let url = resolve_pairing_url(&username, &pairing)?;
    let mut link = Link::new(username, transport.mode);
    if let Some(expires_at) = parse_rfc3339_timestamp(pairing.expires_at.as_deref()) {
        link.pending_until = Some(expires_at);
    }
    link.pairing_url = Some(url.clone());
    link.pairing_code = Some(pairing.code.clone());
    let expected = existing_local.map(|current| current.generation);
    let saved = if replace(expected, Some(&link))? {
        true
    } else if replace_existing && expected.is_some() {
        // After `transport.unlink()`, an active bridge poll may have already
        // cleared the previous generation before we finished `transport.pair()`.
        // We still hold `telegram-remote.setup.lock`, so replacing `None` is safe.
        replace(None, Some(&link))?
    } else {
        false
    };
    if !saved {
        bail!("Another Telegram setup is active");
    }
    Ok(HostedPairingOutcome::Pending {
        link,
        url,
        code: pairing.code,
    })
}

#[cfg(test)]
#[path = "reconcile_tests.rs"]
mod reconcile_tests;

#[cfg(test)]
mod owner_change_tests {
    use super::*;

    /// The account re-paired to a different chat elsewhere: this host must be
    /// unlinked, never silently driven by the new chat.
    #[tokio::test]
    async fn owner_change_unlinks_instead_of_switching_chat() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::tempdir().unwrap();
        crate::env::set_var("RAYU_HOME", temp.path());

        let mode = Mode::Hosted {
            account: 42,
            auth_product: None,
        };
        let mut local = Link::new("rayu_bot".into(), mode.clone());
        local.owner = Some(111);
        assert!(replace(None, Some(&local)).unwrap());
        let local = load().unwrap().expect("stored");

        let remote: RemoteLink = serde_json::from_value(serde_json::json!({
            "linked": true,
            "chatId": "222",
            "bot_username": "rayu_bot"
        }))
        .unwrap();
        let transport = Transport::new(mode.clone()).unwrap();
        let outcome = apply_remote_hosted_link(Some(local), mode, &remote, &transport)
            .await
            .unwrap();

        assert!(outcome.link.is_none(), "not re-pointed at chat 222");
        assert!(outcome.error.is_some_and(|e| e.contains("different chat")));
        assert!(load().unwrap().is_none(), "this host is unlinked");
        crate::env::remove_var("RAYU_HOME");
    }
}
