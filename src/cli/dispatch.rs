#![cfg_attr(test, allow(clippy::await_holding_lock))]

use anyhow::{Context, Result};
use std::io::IsTerminal;
use std::process::{Command as ProcessCommand, Stdio};
use std::time::Instant;

use super::args::{
    AmbientCommand, Args, AuthCommand, CloudCommand, CloudSessionsCommand, Command, MemoryCommand,
    ModelCommand, ProviderCommand, RestartCommand, ServerCommand, SessionCommand,
    TranscriptModeArg,
};
use crate::{
    agent, auth, build, provider, provider_catalog, server, session, setup_hints, startup_profile,
    tui,
};

use super::{
    acp, commands, debug, hot_exec, login, output, provider_init, selfdev, terminal, tui_launch,
};
use provider_init::ProviderChoice;

#[cfg(any(target_os = "linux", test))]
fn is_file_controlled_debug_client() -> bool {
    std::env::var_os("RAYU_DEBUG_CMD_PATH").is_some()
}

#[cfg(target_os = "linux")]
fn is_orphan_adopter_name(name: &str) -> bool {
    matches!(name.trim(), "init" | "systemd")
}

#[cfg(target_os = "linux")]
fn parent_is_orphan_adopter(parent_pid: libc::pid_t) -> bool {
    if parent_pid <= 1 {
        return true;
    }
    std::fs::read_to_string(format!("/proc/{parent_pid}/comm"))
        .is_ok_and(|name| is_orphan_adopter_name(&name))
}

/// Tie file-controlled debug clients to the process that launched them.
///
/// These clients are automation helpers, not user-owned terminals. Without a
/// parent-death signal they are reparented to init when a verification script
/// or debug server exits, retaining a full TUI and session history indefinitely.
#[cfg(target_os = "linux")]
fn arm_debug_client_parent_death_signal() {
    if !is_file_controlled_debug_client() {
        return;
    }

    // Capture the parent first, then check it again after prctl. This closes the
    // race where the launcher exits immediately before the signal is armed.
    // Safety: getppid has no preconditions and does not dereference pointers.
    let parent_pid = unsafe { libc::getppid() };
    // Safety: PR_SET_PDEATHSIG accepts a signal number as its scalar argument.
    let armed = unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) } == 0;
    // Safety: getppid has no preconditions and does not dereference pointers.
    let current_parent_pid = unsafe { libc::getppid() };
    if armed
        && (parent_is_orphan_adopter(parent_pid)
            || current_parent_pid != parent_pid
            || parent_is_orphan_adopter(current_parent_pid))
    {
        std::process::exit(0);
    }
}

#[cfg(not(target_os = "linux"))]
fn arm_debug_client_parent_death_signal() {}

/// Bounded wait for a replaced `rayu` process to exit during an idle runtime
/// upgrade handoff (`SEC-9`). Always caps total wait at 5s and on Windows
/// verifies the target PID is a same-session `rayu.exe` image before waiting.
/// A PID that already exited is not an error; open/wait failures are propagated.
fn wait_for_replaced_pid(pid: u32) -> Result<()> {
    if pid <= 1 || pid == std::process::id() {
        return Ok(());
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, HANDLE};
        use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            QueryFullProcessImageNameW, WaitForSingleObject,
        };
        let mut my_session: u32 = 0;
        let mut target_session: u32 = 0;
        let same_session = unsafe {
            ProcessIdToSessionId(std::process::id(), &mut my_session) != 0
                && ProcessIdToSessionId(pid, &mut target_session) != 0
                && my_session == target_session
        };
        if !same_session {
            return Ok(());
        }
        let handle: HANDLE = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            )
        };
        if handle.is_null() {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                return Ok(());
            }
            return Err(anyhow::Error::new(err))
                .with_context(|| format!("failed to open replaced rayu process {pid}"));
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let is_rayu_exe =
            unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len) } != 0 && {
                let image = String::from_utf16_lossy(&buf[..len as usize]);
                std::path::Path::new(&image)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| {
                        let lower = name.to_ascii_lowercase();
                        lower == "rayu.exe" || lower.starts_with("rayu-") && lower.ends_with(".exe")
                    })
            };
        let wait_result = if is_rayu_exe {
            let status = unsafe { WaitForSingleObject(handle, 5_000) };
            classify_wait_status(status, pid)
        } else {
            Ok(())
        };
        unsafe {
            CloseHandle(handle);
        }
        return wait_result;
    }
    #[cfg(unix)]
    {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            let alive = unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
                || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
            if !alive {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        Ok(())
    }
    #[cfg(not(any(windows, unix)))]
    {
        Ok(())
    }
}

#[cfg(windows)]
fn classify_wait_status(status: u32, pid: u32) -> Result<()> {
    use windows_sys::Win32::Foundation::{WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT};
    match status {
        WAIT_OBJECT_0 => Ok(()),
        WAIT_TIMEOUT => {
            anyhow::bail!("timed out after 5s waiting for replaced rayu process {pid} to exit")
        }
        WAIT_FAILED => {
            let err = std::io::Error::last_os_error();
            Err(anyhow::Error::new(err)).with_context(|| {
                format!("WaitForSingleObject failed for replaced rayu process {pid}")
            })
        }
        other => anyhow::bail!(
            "WaitForSingleObject returned unexpected status {other:#x} for replaced rayu process {pid}"
        ),
    }
}

#[cfg(all(test, windows))]
mod replaced_pid_wait_tests {
    use super::{classify_wait_status, wait_for_replaced_pid};
    use windows_sys::Win32::Foundation::{WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT};

    #[test]
    fn classify_wait_status_accepts_signaled() {
        assert!(classify_wait_status(WAIT_OBJECT_0, 42).is_ok());
    }

    #[test]
    fn classify_wait_status_rejects_timeout_and_failure() {
        let timeout = classify_wait_status(WAIT_TIMEOUT, 42).unwrap_err();
        assert!(timeout.to_string().contains("timed out"));
        let failed = classify_wait_status(WAIT_FAILED, 42).unwrap_err();
        assert!(failed.to_string().contains("WaitForSingleObject failed"));
        let unexpected = classify_wait_status(0x80, 42).unwrap_err();
        assert!(unexpected.to_string().contains("unexpected status"));
    }

    #[test]
    fn skips_invalid_and_self_pid() {
        assert!(wait_for_replaced_pid(0).is_ok());
        assert!(wait_for_replaced_pid(1).is_ok());
        assert!(wait_for_replaced_pid(std::process::id()).is_ok());
    }
}

pub(crate) async fn run_main(mut args: Args) -> Result<()> {
    arm_debug_client_parent_death_signal();
    if args.ssh.is_some() {
        // A remote session ID and working directory belong to the remote host.
        // Do not run local resume lookup, provider bootstrap, or self-dev setup.
        return super::ssh::run(args).await;
    }
    // The Claude launches replace the whole command: they start the daemon,
    // configure a client, and hand it the terminal. Routing here keeps them
    // clear of resume lookup, provider bootstrap, self-dev detection, and the
    // auth gate (each launch states its own credential requirement).
    if args.claude_launch_mode().is_some() {
        return super::claude_launch::run(args).await;
    }
    if !crate::rayu::other_providers_enabled() {
        if !matches!(
            args.provider,
            ProviderChoice::Auto | ProviderChoice::Rayu | ProviderChoice::RayuApi
        ) {
            anyhow::bail!("{}", crate::rayu::other_providers_disabled_message());
        }
        if args
            .provider_profile
            .as_deref()
            .map(str::trim)
            .is_some_and(|value| !value.is_empty())
        {
            anyhow::bail!("{}", crate::rayu::other_providers_disabled_message());
        }
    }
    // Import is a narrow stdin-only credential operation. Do not trigger config
    // migrations, provider discovery, or unrelated credential imports first.
    if let Some(Command::Auth(AuthCommand::Import { json, .. })) = &args.command {
        return super::auth_import::run(&args.provider, *json);
    }
    // Explicit MCP management is independent of provider profiles, sessions,
    // and the daemon. In particular, list must remain offline and scriptable.
    if let Some(Command::Telegram { action }) = args.command {
        return super::telegram::run(
            action,
            &args.provider,
            args.model.as_deref(),
            args.provider_profile.as_deref(),
        )
        .await;
    }
    if matches!(args.command, Some(Command::Mcp { .. })) {
        let Some(Command::Mcp { action }) = args.command else {
            unreachable!("MCP command checked above");
        };
        return super::mcp::run(action).await;
    }
    if matches!(args.command, Some(Command::Skills { .. })) {
        let Some(Command::Skills { action }) = args.command else {
            unreachable!("Skills command checked above");
        };
        return super::skills::run(action).await;
    }
    if matches!(args.command, Some(Command::Init { .. })) {
        let Some(Command::Init {
            deep,
            refresh,
            force,
            dry_run,
            status,
            json,
            path,
        }) = args.command
        else {
            unreachable!("Init command checked above");
        };
        let mut init_args = Vec::new();
        if deep {
            init_args.push("--deep".to_string());
        }
        if refresh {
            init_args.push("--refresh".to_string());
        }
        if force {
            init_args.push("--force".to_string());
        }
        if dry_run {
            init_args.push("--dry-run".to_string());
        }
        if status {
            init_args.push("--status".to_string());
        }
        let opts = crate::project_init::parse_init_args(&init_args)?;
        let root = match path {
            Some(dir) => dir,
            None => std::env::current_dir()?,
        };
        let outcome = crate::project_init::run_init(&root, opts)?;
        if json {
            println!("{}", serde_json::to_string_pretty(&outcome)?);
        } else {
            println!("{}", outcome.summary_message());
        }
        return Ok(());
    }
    // The standalone picker is the entire command, not a resume ID lookup.
    // In particular, cancelling it must not continue into provider/agent startup
    // with an empty session ID.
    if args.resume.as_deref() == Some("") {
        return tui_launch::list_sessions();
    }
    resolve_resume_arg(&mut args)?;

    // One-time config migration: users whose config.toml still carries the old
    // baked-in `swarm_spawn_mode = "visible"` default get flipped to the
    // current `inline` default. Cheap (single file read, marker-gated), and it
    // must run before the config cache is first populated.
    crate::config::Config::migrate_legacy_swarm_spawn_mode_once();
    // One-time config migration: force idle_animation off for all existing
    // users; anyone re-enabling it afterwards keeps their choice.
    crate::config::Config::migrate_idle_animation_off_once();

    if let Some(profile_name) = args
        .provider_profile
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        crate::rayu::require_other_providers_enabled()?;
        provider_catalog::apply_named_provider_profile_env(profile_name)?;
        crate::env::set_var("RAYU_PROVIDER_PROFILE_NAME", profile_name);
        crate::env::set_var("RAYU_PROVIDER_PROFILE_ACTIVE", "1");
        args.provider = provider_choice_for_named_profile(profile_name);
    }

    if let Some(tool_profile) = args.tool_profile.as_deref() {
        crate::env::set_var("RAYU_TOOL_PROFILE", tool_profile);
    }
    if let Some(tools) = args.tools.as_deref() {
        crate::env::set_var("RAYU_TOOLS", tools);
    }
    if let Some(disabled_tools) = args.disabled_tools.as_deref() {
        crate::env::set_var("RAYU_DISABLED_TOOLS", disabled_tools);
    }
    if args.disable_base_tools {
        crate::env::set_var("RAYU_DISABLE_BASE_TOOLS", "1");
    }
    if let Some(mcp_tools) = args.mcp_tools.as_deref() {
        crate::env::set_var("RAYU_MCP_TOOLS", mcp_tools);
    }
    if let Some(threshold) = args.mcp_tools_token_threshold {
        crate::env::set_var("RAYU_MCP_TOOLS_TOKEN_THRESHOLD", threshold.to_string());
    }
    if args.tool_profile.is_some()
        || args.tools.is_some()
        || args.disabled_tools.is_some()
        || args.disable_base_tools
        || args.mcp_tools.is_some()
        || args.mcp_tools_token_threshold.is_some()
    {
        crate::config::invalidate_config_cache();
    }

    match args.command {
        Some(Command::Telegram { .. }) => {
            unreachable!("Telegram command handled before provider setup")
        }
        Some(Command::Mcp { action }) => super::mcp::run(action).await?,
        Some(Command::Skills { action }) => super::skills::run(action).await?,
        Some(Command::Init { .. }) => unreachable!("Init command handled before provider startup"),
        Some(Command::Serve {
            temporary_server,
            owner_pid,
            temp_idle_timeout_secs,
            wait_for_pid,
            server_name,
            ..
        }) => {
            if let Some(old_pid) = wait_for_pid {
                wait_for_replaced_pid(old_pid)?;
            }
            let serve_start = Instant::now();
            crate::env::set_var("RAYU_NON_INTERACTIVE", "1");
            if temporary_server {
                server::configure_temporary_server(owner_pid, temp_idle_timeout_secs);
            }
            let provider_start = Instant::now();
            let provider =
                provider_init::init_provider_for_serve(&args.provider, args.model.as_deref())
                    .await?;
            let provider_ms = provider_start.elapsed().as_millis();
            let server_new_start = Instant::now();
            let server = server::Server::new_with_name(provider, server_name);
            let server_new_ms = server_new_start.elapsed().as_millis();
            crate::logging::info(&format!(
                "[TIMING] serve bootstrap: provider_init={}ms, server_new={}ms, before_run={}ms",
                provider_ms,
                server_new_ms,
                serve_start.elapsed().as_millis()
            ));
            if !temporary_server {
                super::claude_launch::spawn_desktop_profile_sync();
            }
            server.run().await?;
        }
        Some(Command::Acp { profile, product }) => {
            acp::run_acp_command(
                args.provider,
                args.model.clone(),
                args.provider_profile.clone(),
                args.tool_profile.is_some(),
                profile,
                product,
            )
            .await?;
        }
        Some(Command::Connect) => {
            tui_launch::run_client().await?;
        }
        Some(Command::ApiBridge {
            api_socket,
            stdio,
            wait_for_pid,
            ..
        }) => {
            if let Some(old_pid) = wait_for_pid {
                wait_for_replaced_pid(old_pid)?;
            }
            // IDE and headless clients launch api-bridge with RAYU_DEFERRED_AUTH_BOOTSTRAP=1
            // so users on fresh machines can reach onboarding/login in the UI first.
            if std::env::var_os("RAYU_DEFERRED_AUTH_BOOTSTRAP").is_none() {
                super::startup::require_cli_auth_gate()?;
            }
            if stdio {
                #[cfg(unix)]
                {
                    crate::env::set_var("RAYU_NON_INTERACTIVE", "1");
                    tokio::time::timeout(
                        std::time::Duration::from_secs(30),
                        spawn_server_with_executable(
                            &args.provider,
                            args.model.as_deref(),
                            args.provider_profile.as_deref(),
                            Some(std::env::current_exe()?),
                        ),
                    )
                    .await
                    .map_err(|_| {
                        anyhow::anyhow!("api --stdio: timed out starting the rayu server")
                    })??;
                    rayucode_harness_api_server::run_bridge_stdio(
                        rayucode_harness_api_server::legacy_socket_path(),
                    )
                    .await?;
                    return Ok(());
                }
                #[cfg(not(unix))]
                {
                    anyhow::bail!("`rayu api-bridge --stdio` is only supported on Unix platforms");
                }
            }
            // A bridge without a native daemon can bind the API socket but
            // cannot complete any client handshake. Surface bootstrap errors
            // to the launcher so it can retry instead of publishing that state.
            spawn_server_with_executable(
                &args.provider,
                args.model.as_deref(),
                args.provider_profile.as_deref(),
                std::env::current_exe().ok(),
            )
            .await
            .context("api-bridge: could not start the rayu server")?;
            let api_socket = api_socket
                .map(std::path::PathBuf::from)
                .unwrap_or_else(rayucode_harness_api_server::api_socket_path);
            let legacy_socket = rayucode_harness_api_server::legacy_socket_path();
            rayucode_harness_api_server::run_bridge(api_socket, legacy_socket).await?;
        }
        Some(Command::Server { action }) => match action {
            #[cfg(unix)]
            ServerCommand::Stdio => {
                super::startup::require_cli_auth_gate()?;
                crate::env::set_var("RAYU_NON_INTERACTIVE", "1");
                tokio::time::timeout(
                    std::time::Duration::from_secs(30),
                    spawn_server_with_executable(
                        &args.provider,
                        args.model.as_deref(),
                        args.provider_profile.as_deref(),
                        Some(std::env::current_exe()?),
                    ),
                )
                .await
                .map_err(|_| {
                    anyhow::anyhow!("server stdio: timed out starting the remote daemon")
                })??;
                super::ssh_transport::run_stdio(server::socket_path()).await?;
            }
            ServerCommand::Start { json } => {
                super::startup::require_cli_auth_gate()?;
                spawn_server(
                    &args.provider,
                    args.model.as_deref(),
                    args.provider_profile.as_deref(),
                )
                .await?;
                if json {
                    println!(
                        "{}",
                        serde_json::json!({
                            "status": "running",
                        })
                    );
                } else {
                    println!("Rayu server is running.");
                }
            }
            ServerCommand::Keepalive => {
                super::startup::require_cli_auth_gate()?;
                run_server_keepalive(
                    &args.provider,
                    args.model.as_deref(),
                    args.provider_profile.as_deref(),
                )
                .await?;
            }
            ServerCommand::Promote { version, json } => {
                commands::run_server_promote_command(version.as_deref(), json)?;
            }
            ServerCommand::Reload { force, json } => {
                commands::run_server_reload_command(force, json).await?;
            }
            ServerCommand::Stop { force, json } => {
                commands::run_server_stop_command(force, json).await?;
            }
        },
        Some(Command::Run {
            message,
            json,
            ndjson,
            permission_mode,
        }) => {
            // Headless `rayu run` defaults to the focused `coding` tool profile
            // unless the caller or config explicitly chose another profile/list.
            // This avoids loading ~2.5k tokens of desktop/personal tools
            // (gmail, calendar, panel, open, browser, schedule, etc.) in CLI
            // and benchmark containers while preserving `--tool-profile full`.
            if args.tool_profile.is_none()
                && args.tools.is_none()
                && !args.disable_base_tools
                && std::env::var_os("RAYU_TOOL_PROFILE").is_none()
                && std::env::var_os("RAYU_TOOLS").is_none()
            {
                let cfg_tools = &crate::config::config().tools;
                let profile_is_default = cfg_tools.profile.trim().is_empty()
                    || cfg_tools.profile.eq_ignore_ascii_case("full");
                if profile_is_default
                    && cfg_tools.enabled.is_empty()
                    && !cfg_tools.disable_base_tools
                {
                    crate::env::set_var("RAYU_TOOL_PROFILE", "coding");
                    IMPLICIT_RUN_TOOL_PROFILE.store(true, std::sync::atomic::Ordering::Release);
                    crate::config::invalidate_config_cache();
                }
            }
            // Disable automatic foreground-to-background handoff in headless
            // `rayu run` unless explicitly configured via env, so builds/tests
            // run synchronously up to `bash`'s timeout instead of splitting
            // turns unnecessarily.
            if std::env::var_os("RAYU_AUTO_BACKGROUND_TIMEOUT_MS").is_none() {
                crate::env::set_var("RAYU_AUTO_BACKGROUND_TIMEOUT_MS", "0");
                IMPLICIT_RUN_AUTO_BACKGROUND.store(true, std::sync::atomic::Ordering::Release);
                crate::config::invalidate_config_cache();
            }
            register_on_demand_server_spawner_for_run(
                args.provider,
                args.model.clone(),
                args.provider_profile.clone(),
            );
            commands::run_single_message_command(
                &args.provider,
                args.model.as_deref(),
                args.resume.as_deref(),
                &message,
                json,
                ndjson,
                permission_mode.as_deref(),
            )
            .await?;
        }
        Some(Command::Login {
            provider: login_provider,
            account,
            no_browser,
            print_auth_url,
            callback_url,
            auth_code,
            json,
            complete,
            flow_id,
            cancel,
            no_validate,
            google,
            api_base,
            api_key,
            api_key_env,
        }) => {
            let mut options = login::LoginOptions {
                no_browser,
                print_auth_url,
                callback_url,
                auth_code,
                json,
                complete,
                flow_id,
                cancel,
                no_validate,
                openai_compatible_api_base: api_base,
                openai_compatible_api_key: api_key,
                openai_compatible_api_key_env: api_key_env,
                openai_compatible_default_model: args.model.clone(),
                ..Default::default()
            };
            google.apply(&mut options)?;
            login::run_login(
                &login_provider.unwrap_or(args.provider),
                account.as_deref(),
                options,
            )
            .await?;
        }
        Some(Command::Logout {
            provider: logout_provider,
        }) => {
            let target = logout_provider.unwrap_or(args.provider);
            match target {
                ProviderChoice::Auto | ProviderChoice::Rayu | ProviderChoice::RayuApi => {
                    super::startup::run_rayu_logout_cli().await?;
                }
                _ => {
                    if !crate::rayu::other_providers_enabled() {
                        anyhow::bail!("{}", crate::rayu::other_providers_disabled_message());
                    }
                    anyhow::bail!(
                        "CLI `rayu logout` supports `rayu`. Use `/logout {}` in the TUI for other providers.",
                        target.as_arg_value()
                    );
                }
            }
        }
        Some(Command::Repl) => {
            super::startup::require_cli_auth_gate()?;
            let (provider, registry) =
                provider_init::init_provider_and_registry(&args.provider, args.model.as_deref())
                    .await?;
            let mut agent = agent::Agent::new(provider, registry);
            agent.repl().await?;
        }
        Some(Command::Update { channel }) => {
            hot_exec::run_update(channel.as_deref())?;
        }
        Some(Command::Version { json }) => {
            commands::run_version_command(json)?;
        }
        Some(Command::Usage { json }) => {
            commands::run_usage_command(json).await?;
        }
        Some(Command::Telemetry(action)) => super::telemetry::run(action)?,
        Some(Command::SelfDev { build }) => {
            selfdev::run_self_dev(build, args.resume).await?;
        }
        Some(Command::Debug {
            command,
            arg,
            session,
            socket,
            wait,
        }) => {
            debug::run_debug_command(&command, &arg, session, socket, wait).await?;
        }
        Some(Command::Auth(subcmd)) => match subcmd {
            AuthCommand::Import { .. } => unreachable!("auth import handled before bootstrap"),
            AuthCommand::Status { json } => commands::run_auth_status_command(json)?,
            AuthCommand::Doctor {
                provider,
                validate,
                json,
            } => {
                let provider_arg = auth_doctor_provider_arg(provider.as_deref(), &args.provider);
                commands::run_auth_doctor_command(provider_arg, validate, json).await?
            }
        },
        Some(Command::Provider(subcmd)) => match subcmd {
            ProviderCommand::List { json } => {
                commands::run_provider_list_command(json)?;
            }
            ProviderCommand::Current { json } => {
                commands::run_provider_current_command(&args.provider, args.model.as_deref(), json)
                    .await?;
            }
            ProviderCommand::Add {
                name,
                base_url,
                model,
                context_window,
                api_key_env,
                api_key,
                api_key_stdin,
                no_api_key,
                auth,
                auth_header,
                env_file,
                set_default,
                overwrite,
                provider_routing,
                model_catalog,
                json,
            } => {
                commands::run_provider_add_command(commands::ProviderAddOptions {
                    name,
                    base_url,
                    model,
                    context_window,
                    api_key_env,
                    api_key,
                    api_key_stdin,
                    no_api_key,
                    auth,
                    auth_header,
                    env_file,
                    set_default,
                    overwrite,
                    provider_routing,
                    model_catalog,
                    json,
                })?;
            }
        },
        Some(Command::Memory(subcmd)) => {
            commands::run_memory_command(map_memory_subcommand(subcmd)).await?;
        }
        Some(Command::Session(subcmd)) => match subcmd {
            SessionCommand::Rename {
                session,
                name,
                clear,
                json,
            } => commands::run_session_rename_command(&session, name.as_deref(), clear, json)?,
        },
        Some(Command::Ambient(subcmd)) => {
            commands::run_ambient_command(map_ambient_subcommand(subcmd)).await?;
        }
        Some(Command::Cloud(CloudCommand::Sessions { action })) => {
            commands::run_cloud_command(commands::CloudSubcommand::Sessions(
                map_cloud_sessions_subcommand(action),
            ))?;
        }
        Some(Command::Cloud(subcmd)) => {
            super::cloud_move::run_cli(subcmd)?;
        }
        Some(Command::Pair { list, revoke }) => {
            commands::run_pair_command(list, revoke)?;
        }
        Some(Command::Permissions) => {
            tui::theme_detect::init_theme_mode();
            tui::permissions::run_permissions()?;
        }
        Some(Command::Transcript {
            text,
            mode,
            session,
        }) => {
            commands::run_transcript_command(text, map_transcript_mode(mode), session).await?;
        }
        Some(Command::Companion {
            status,
            no_voice,
            no_voice_waveform,
            no_voice_notifications,
            no_open,
            no_spawn_terminal,
            no_lid,
            no_browser_updates,
        }) => {
            commands::run_companion_command(
                status,
                commands::CompanionFlags {
                    no_voice,
                    no_voice_waveform,
                    no_voice_notifications,
                    no_open,
                    no_spawn_terminal,
                    no_lid,
                    no_browser_updates,
                },
            )
            .await?;
        }
        Some(Command::Dictate { r#type }) => {
            commands::run_dictate_command(r#type).await?;
        }
        Some(Command::SetupHotkey {
            listen_macos_hotkey,
            notify_cli_launch,
            listen_windows_hotkey,
            uninstall,
        }) => {
            setup_hints::run_setup_hotkey(
                listen_macos_hotkey,
                listen_windows_hotkey,
                uninstall,
                notify_cli_launch.as_deref(),
            )?;
        }
        Some(Command::SetupLauncher) => {
            setup_hints::run_setup_launcher()?;
        }
        Some(Command::SetupKhmerFont) => {
            use std::io::IsTerminal;
            let mut keyboard = std::io::stdin().lock();
            let can_ask = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
            let ask = can_ask.then_some(&mut keyboard as &mut dyn std::io::BufRead);
            let note = tui::khmer_font::set_up_at_install(ask);
            if !note.is_empty() {
                println!("{note}");
            }
        }
        Some(Command::Browser { action, browser }) => {
            commands::run_browser(&action, browser.as_deref()).await?;
        }
        Some(Command::Replay {
            session,
            swarm,
            export,
            speed,
            timeline,
            auto_edit,
            video,
            cols,
            rows,
            fps,
            centered,
            no_centered,
        }) => {
            let centered_override = if centered {
                Some(true)
            } else if no_centered {
                Some(false)
            } else {
                None
            };
            tui_launch::run_replay_command(
                &session,
                swarm,
                export,
                auto_edit,
                speed,
                timeline.as_deref(),
                video.as_deref(),
                cols,
                rows,
                fps,
                centered_override,
            )
            .await?;
        }
        Some(Command::Model(subcmd)) => match subcmd {
            ModelCommand::List { json, verbose } => {
                commands::run_model_command(&args.provider, args.model.as_deref(), json, verbose)
                    .await?;
            }
        },
        Some(Command::ProviderTestCoverage {
            provider_query,
            model_query,
            coverage_file,
            coverage_limit,
        }) => {
            let coverage_path = coverage_file.as_deref().map(std::path::Path::new);
            let colorize = std::io::stdout().is_terminal()
                && std::env::var_os("NO_COLOR").is_none()
                && std::env::var_os("RAYU_NO_COLOR").is_none();
            if let Some(provider) = provider_query {
                let model = model_query
                    .or_else(|| args.model.clone())
                    .unwrap_or_else(|| "*".to_string());
                let report = crate::live_tests::format_provider_test_coverage_report(
                    &provider,
                    &model,
                    coverage_path,
                );
                print_provider_test_coverage_report(&report, colorize);
            } else {
                let (coverage, path) = crate::live_tests::load_coverage(coverage_path)?;
                let summary = crate::live_tests::strict_live_provider_model_coverage_summary(
                    &coverage,
                    path.display().to_string(),
                );
                let report = crate::live_tests::format_strict_live_provider_model_coverage_summary(
                    &summary,
                    coverage_limit,
                );
                print_provider_test_coverage_report(&report, colorize);
            }
        }
        Some(Command::ProviderDoctor {
            provider,
            tier,
            json,
        }) => {
            crate::cli::provider_doctor::run_provider_doctor_command(
                &provider,
                args.model.as_deref(),
                &tier,
                json,
            )
            .await?;
        }
        Some(Command::AuthTest {
            login,
            all_configured,
            no_smoke,
            no_tool_smoke,
            prompt,
            json,
            output,
            coverage,
            context_audit,
            coverage_file,
            coverage_limit,
        }) => {
            if coverage {
                commands::run_auth_test_coverage_command(
                    json,
                    output.as_deref(),
                    coverage_file.as_deref(),
                    coverage_limit,
                )?;
            } else if context_audit {
                commands::run_auth_test_context_audit_command(
                    &args.provider,
                    all_configured,
                    json,
                    output.as_deref(),
                )
                .await?;
            } else {
                commands::run_auth_test_command(
                    &args.provider,
                    args.model.as_deref(),
                    login,
                    all_configured,
                    no_smoke,
                    no_tool_smoke,
                    prompt.as_deref(),
                    json,
                    output.as_deref(),
                )
                .await?;
            }
        }
        Some(Command::Restart { action }) => match action {
            RestartCommand::Save { auto_restore } => {
                commands::run_restart_save_command(auto_restore).await?
            }
            RestartCommand::Restore => commands::run_restart_restore_command()?,
            RestartCommand::Status => commands::run_restart_status_command()?,
            RestartCommand::Clear => commands::run_restart_clear_command()?,
        },
        Some(Command::Menubar { once, json }) => {
            commands::run_menubar_command(once, json)?;
        }
        None => run_default_command(args).await?,
    }

    Ok(())
}

/// Transport for `--provider-profile <name>` (issue #1560: this used to force
/// OpenAI-compatible unconditionally). Anthropic-compatible profiles go
/// through `Auto`, the same path as `default_provider = "<name>"`: the env
/// applied by `apply_named_provider_profile_env` already selects the
/// Anthropic Messages runtime with the profile's base URL and auth, while
/// `AnthropicApi` would pin an Anthropic API-key credential the profile may
/// not have (e.g. `auth = "none"`).
#[path = "dispatch/named_profiles.rs"]
mod named_profiles;
use named_profiles::provider_choice_for_named_profile;
#[cfg(test)]
use named_profiles::provider_choice_for_named_profile_in;

fn auth_doctor_provider_arg<'a>(
    positional_provider: Option<&'a str>,
    global_provider: &'a ProviderChoice,
) -> Option<&'a str> {
    positional_provider.or_else(|| {
        if *global_provider == ProviderChoice::Auto {
            None
        } else {
            Some(global_provider.as_arg_value())
        }
    })
}

fn resolve_resume_arg(args: &mut Args) -> Result<()> {
    if let Some(ref resume_id) = args.resume {
        let resume_id = resume_id.clone();
        match resolve_resume_id(&resume_id) {
            Ok(full_id) => {
                args.resume = Some(full_id);
            }
            Err(e) => {
                match resume_resolution_failure_action(&resume_id, |key| std::env::var_os(key)) {
                    // During a reload/update/restart handoff the client re-execs
                    // itself with `--resume <id>` and `RAYU_RESUMING=1`. In the
                    // client/server architecture the shared server is the authority
                    // for session lifecycle, so an id that is not in the local store
                    // can still be valid server-side. Hard-exiting here dumped the
                    // user back to a shell with "No session found matching ...",
                    // making rayu unusable after an auto-update (issue #328).
                    // Instead, keep the raw id and let the remote connection resolve
                    // it; if the server cannot find it either, the TUI surfaces a
                    // recoverable message and falls back to a fresh session rather
                    // than killing the process.
                    ResumeResolutionFailureAction::DeferToServer => {
                        crate::logging::warn(&format!(
                            "Resume id '{}' not found locally during reload handoff ({}); deferring resolution to the server instead of exiting",
                            resume_id, e
                        ));
                        // Leave args.resume as the raw id for the server to resolve.
                    }
                    ResumeResolutionFailureAction::Exit => {
                        eprintln!("Error: {}", e);
                        if !output::quiet_enabled() {
                            eprintln!("\nUse `rayu --resume` to list available sessions.");
                        }
                        std::process::exit(1);
                    }
                }
            }
        }
    }

    Ok(())
}

/// What to do when a `--resume <id>` cannot be resolved from the local session
/// store. Extracted as a pure function so the reload-handoff recovery path can
/// be unit-tested without invoking `std::process::exit` (issue #328).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResumeResolutionFailureAction {
    /// Keep the raw id and let the shared server resolve it (reload handoff).
    DeferToServer,
    /// No live handoff in progress; the id is genuinely bad, so exit.
    Exit,
}

fn resume_resolution_failure_action<F, V>(
    _resume_id: &str,
    var_os: F,
) -> ResumeResolutionFailureAction
where
    F: Fn(&str) -> Option<V>,
{
    if var_os("RAYU_RESUMING").is_some() {
        ResumeResolutionFailureAction::DeferToServer
    } else {
        ResumeResolutionFailureAction::Exit
    }
}

fn resolve_resume_id(resume_id: &str) -> Result<String> {
    match session::find_session_by_name_or_id(resume_id) {
        Ok(full_id) => Ok(full_id),
        Err(native_err) => match crate::import::import_external_resume_id(resume_id)? {
            Some(imported_id) => Ok(imported_id),
            None => Err(native_err),
        },
    }
}

mod subcommand_mapping;
use subcommand_mapping::*;

async fn run_default_command(args: Args) -> Result<()> {
    startup_profile::mark("run_main_none_branch");
    // The TUI's first frame reads the auth snapshot (welcome/onboarding gate).
    // Probe it now on a side thread so it overlaps the setup work below.
    crate::auth::AuthStatus::prewarm_fast_in_background();

    let explicit_provider_or_model = args.provider != ProviderChoice::Auto
        || args.model.is_some()
        || args.provider_profile.is_some();
    let explicit_tool_options = args.tool_profile.is_some()
        || args.tools.is_some()
        || args.disabled_tools.is_some()
        || args.disable_base_tools;
    if args.resume.is_none()
        && !explicit_provider_or_model
        && !explicit_tool_options
        && commands::maybe_run_pending_restart_restore_on_startup().await?
    {
        return Ok(());
    }

    let startup_hints = if args.fresh_spawn {
        None
    } else {
        // One-time: bake per-repo launch hotkeys from session history into config,
        // then reinstall so the new chords take effect. Scanning session history
        // can take a few hundred ms, so run it on a detached thread to keep it off
        // the first-frame critical path. It is gated by an `imported` flag, so it
        // does real work at most once and no-ops on every later launch.
        if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
            std::thread::Builder::new()
                .name("launch-hotkey-bake".to_string())
                .spawn(|| {
                    if crate::config::Config::bake_launch_hotkeys_once() {
                        setup_hints::reinstall_launch_hotkeys_after_config_change();
                    }
                })
                .ok();
        }

        // Prefer existing setup hints (alignment/welcome/terminal nudges); only
        // surface the keybinding-conflict heads-up when nothing else is queued,
        // so we never clobber an early-launch tip. The conflict hint is
        // self-debouncing (shown once per distinct conflict set).
        setup_hints::maybe_show_setup_hints()
            .or_else(|| {
                setup_hints::maybe_show_keymap_conflict_hint(&crate::config::config().keybindings)
            })
            .or_else(setup_hints::maybe_show_glyph_safe_notice)
    };
    startup_profile::mark("setup_hints");

    // Best-effort: make sure the macOS menu bar session-count indicator is
    // running so it shows up automatically for every macOS user.
    commands::ensure_menubar_helper_running();

    if args.resume.is_none() {
        terminal::show_crash_resume_hint();
    }
    startup_profile::mark("crash_resume_hint");

    let cwd = std::env::current_dir()?;
    let in_rayu_repo = build::is_rayucode_repo(&cwd);
    startup_profile::mark("is_rayucode_repo");
    let already_in_selfdev = crate::cli::selfdev::client_selfdev_requested();

    // Record where this interactive launch happened so the system-wide launch
    // hotkeys can reopen rayu in the last project directory (Cmd+') and the
    // last rayu repo for self-dev (Cmd+Shift+'). Best-effort; ignored unless a
    // real TTY and not a fresh-spawn re-entry.
    if !args.fresh_spawn && std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        let repo_dir = build::get_repo_dir();
        setup_hints::record_launch_dirs(&cwd, repo_dir.as_deref());
    }

    // Resuming an existing non-selfdev session from inside the rayu repo must
    // preserve that session's normal mode (including `rayu_docs`) rather than
    // silently flipping it into canary self-dev. Explicit `rayu self-dev --resume`
    // already sets `CLIENT_SELFDEV_ENV` (`already_in_selfdev == true`).
    let resuming_regular_session = args.resume.as_deref().is_some_and(|target| {
        crate::session::Session::load(target)
            .map(|session| !session.is_canary)
            .unwrap_or(false)
    });
    if in_rayu_repo && !already_in_selfdev && !args.no_selfdev && !resuming_regular_session {
        output::stderr_info("📍 Detected rayu repository - enabling self-dev mode");
        output::stderr_info("   Using shared server with self-dev session mode");
        output::stderr_info("   (use --no-selfdev to disable auto-detection)");
        output::stderr_blank_line();

        crate::env::set_var(selfdev::CLIENT_SELFDEV_ENV, "1");
        crate::cli::proctitle::set_initial_title(&args);
    }

    startup_profile::mark("client_mode_start");
    // The terminal background (OSC 11) query is a blocking round trip that used
    // to sit directly in front of TUI init. Start it here so it overlaps the
    // server check/spawn below. Safe only because nothing has entered raw mode
    // or started reading stdin yet, and it is skipped for exec handoffs where
    // the inherited terminal is already live.
    if !super::pre_ui_setup::ensure_ready_for_interactive_launch(&args).await? {
        return Ok(());
    }
    // Before the server spawns, so the folder's own MCP servers cannot start yet.
    if !super::folder_trust::ensure_folder_trusted(&args)? {
        return Ok(());
    }
    let mut server_running = if args.fresh_spawn {
        true
    } else {
        server_is_running().await
    };
    startup_profile::mark("server_check");

    if !server_running {
        server_running = wait_for_existing_reload_server("client startup").await;
    }

    if !server_running && std::env::var("RAYU_RESUMING").is_ok() {
        server_running = wait_for_resuming_server(
            "client startup without reload marker",
            std::time::Duration::from_secs(5),
        )
        .await;
    }

    if server_running && explicit_provider_or_model {
        output::stderr_info(
            "Server already running; provider/model flags only apply when starting a new server.",
        );
        output::stderr_info(format!(
            "Current server settings control `/model`. Restart server to apply: --provider {}{}",
            args.provider.as_arg_value(),
            args.model
                .as_ref()
                .map(|m| format!(" --model {}", m))
                .unwrap_or_default()
        ));
    }

    if server_running && explicit_tool_options {
        output::stderr_info(
            "Server already running; tool flags only apply when starting a new server. Restart server or edit [tools] in config.toml to change the active toolset.",
        );
    }

    if !server_running {
        // No live server and no in-flight reload/resume. If a dead socket was
        // left behind by a crashed or upgraded daemon, reap it now so the spawn
        // below binds cleanly instead of wedging the client in a connect-retry
        // loop against a stale socket (issues #277/#291). This only removes a
        // socket that has no live listener AND whose daemon lock is free, so it
        // can never disturb a running server.
        if server::reap_stale_socket_if_dead(&server::socket_path()).await {
            output::stderr_info("Removed a stale rayu socket from a previous server.");
        }
        // Dead servers leave their registry entries behind, the Windows analog
        // of a stale socket file (issue #1887). Prune them before the spawn so
        // this cannot race the new server's own registration.
        if let Ok(mut registry) = crate::registry::ServerRegistry::load().await {
            let _ = registry.cleanup_stale().await;
        }

        maybe_prompt_server_bootstrap_login(&args.provider).await?;
        spawn_server(
            &args.provider,
            args.model.as_deref(),
            args.provider_profile.as_deref(),
        )
        .await?;
    }

    startup_profile::mark("pre_tui_client");
    if std::env::var("RAYU_RESUMING").is_err() && server_running {
        output::stderr_info("Connecting to server...");
    }
    tui_launch::run_tui_client(
        args.resume,
        startup_hints,
        !server_running,
        args.fresh_spawn,
        args.remote_working_dir,
        args.onboarding_sim,
        args.update_sim,
    )
    .await?;

    Ok(())
}

fn print_provider_test_coverage_report(report: &str, colorize: bool) {
    if colorize {
        print!(
            "{}",
            crate::live_tests::colorize_provider_test_coverage_output(report)
        );
    } else {
        print!("{}", report);
    }
}

pub(crate) async fn server_is_running() -> bool {
    server_is_running_at(&server::socket_path()).await
}

async fn wait_for_existing_reload_server(context: &str) -> bool {
    if let Some(state) = server::recent_reload_state(std::time::Duration::from_secs(30)) {
        match state.phase {
            server::ReloadPhase::Starting => {
                crate::logging::info(&format!(
                    "Reload state=starting during {}; waiting for existing server to return",
                    context
                ));
                return wait_for_reloading_server().await;
            }
            server::ReloadPhase::Failed => {
                crate::logging::warn(&format!(
                    "Reload state=failed during {} on {}: {}; recent_state={}",
                    context,
                    server::socket_path().display(),
                    state
                        .detail
                        .unwrap_or_else(|| "unknown reload failure".to_string()),
                    server::reload_state_summary(std::time::Duration::from_secs(60))
                ));
            }
            server::ReloadPhase::SocketReady => {}
        }
    }

    false
}

pub(crate) async fn wait_for_resuming_server(context: &str, timeout: std::time::Duration) -> bool {
    let socket_path = server::socket_path();
    let start = std::time::Instant::now();
    let mut announced = false;

    while start.elapsed() < timeout {
        if server_is_running_at(&socket_path).await {
            crate::logging::info(&format!(
                "Server became available during resume wait for {} after {}ms",
                context,
                start.elapsed().as_millis()
            ));
            return true;
        }

        if !announced {
            crate::logging::info(&format!(
                "Server not ready during {}; waiting up to {}ms for a resumed/reloading server before spawning a replacement",
                context,
                timeout.as_millis()
            ));
            announced = true;
        }

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    false
}

pub(crate) async fn wait_for_reloading_server() -> bool {
    match server::await_reload_handoff(&server::socket_path(), std::time::Duration::from_secs(30))
        .await
    {
        server::ReloadWaitStatus::Ready => true,
        server::ReloadWaitStatus::Failed(detail) => {
            crate::logging::warn(&format!(
                "Reload handoff failed while waiting for server on {}: {}; recent_state={}",
                server::socket_path().display(),
                detail.unwrap_or_else(|| "unknown reload failure".to_string()),
                server::reload_state_summary(std::time::Duration::from_secs(60))
            ));
            false
        }
        server::ReloadWaitStatus::Idle => false,
        server::ReloadWaitStatus::Waiting { .. } => false,
    }
}

async fn server_is_running_at(path: &std::path::Path) -> bool {
    // Check liveness before performing a protocol handshake. On Windows the
    // named pipe may be busy while another client is connecting; that already
    // proves a daemon exists, while a handshake connect can otherwise wait in
    // the transport's ERROR_PIPE_BUSY retry loop and block server startup.
    server::has_live_listener(path).await || server::is_server_ready(path).await
}

#[cfg(unix)]
fn spawn_lock_path(socket_path: &std::path::Path) -> std::path::PathBuf {
    std::path::PathBuf::from(format!("{}.spawning", socket_path.display()))
}

#[cfg(unix)]
struct SpawnLockGuard {
    _file: std::fs::File,
    path: std::path::PathBuf,
}

#[cfg(unix)]
impl Drop for SpawnLockGuard {
    fn drop(&mut self) {
        use std::os::unix::fs::MetadataExt;

        let same_inode = self
            ._file
            .metadata()
            .ok()
            .zip(std::fs::metadata(&self.path).ok())
            .is_some_and(|(held, on_disk)| {
                held.dev() == on_disk.dev() && held.ino() == on_disk.ino()
            });
        if same_inode {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(unix)]
fn try_acquire_spawn_lock(path: &std::path::Path) -> Result<Option<SpawnLockGuard>> {
    use std::fs::OpenOptions;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;

    // The client acquires this lock before the daemon creates its socket directory.
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).with_context(|| {
            format!(
                "Failed to create Rayu runtime directory {}",
                parent.display()
            )
        })?;
    }

    // Verify the locked fd still refers to the inode linked at `path`, because
    // releasing a SpawnLockGuard unlinks the path.
    for _ in 0..16 {
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(path)?;
        let fd = file.as_raw_fd();
        let ret = unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) };
        if ret != 0 {
            return Ok(None);
        }

        let locked_meta = file.metadata()?;
        match std::fs::metadata(path) {
            Ok(path_meta)
                if path_meta.dev() == locked_meta.dev() && path_meta.ino() == locked_meta.ino() =>
            {
                return Ok(Some(SpawnLockGuard {
                    _file: file,
                    path: path.to_path_buf(),
                }));
            }
            Ok(_) => continue,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        }
    }

    Ok(None)
}

#[cfg(unix)]
async fn acquire_spawn_lock_or_wait(
    socket_path: &std::path::Path,
    emit_stderr: bool,
) -> Result<Option<SpawnLockGuard>> {
    let lock_path = spawn_lock_path(socket_path);
    let wait_start = std::time::Instant::now();
    let wait_timeout = std::time::Duration::from_secs(10);
    let mut announced_wait = false;

    loop {
        if let Some(lock) = try_acquire_spawn_lock(&lock_path)? {
            return Ok(Some(lock));
        }

        if server_is_running_at(socket_path).await {
            return Ok(None);
        }

        if !announced_wait {
            if emit_stderr {
                output::stderr_info("Another client is starting the server, waiting...");
            } else {
                crate::logging::info("Another client is starting the server, waiting...");
            }
            announced_wait = true;
        }

        if wait_start.elapsed() >= wait_timeout {
            anyhow::bail!(
                "Timed out waiting for another client to start server at {}",
                socket_path.display()
            );
        }

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

pub(crate) async fn maybe_prompt_server_bootstrap_login(
    provider_choice: &ProviderChoice,
) -> Result<()> {
    startup_profile::mark("cred_check_start");

    // Normal interactive launches perform onboarding inside the TUI, and an
    // explicit provider choice never needs auto-detection here. Avoid probing
    // every credential backend unless the caller explicitly opted into the
    // legacy headless CLI bootstrap flow. On Windows those reads may trigger
    // expensive security-product inspection even when credentials are already
    // configured, delaying every cold launch before the server is spawned.
    let cli_bootstrap_requested = std::env::var_os("RAYU_CLI_BOOTSTRAP_LOGIN").is_some();
    if !should_detect_cli_bootstrap_credentials(provider_choice, cli_bootstrap_requested) {
        startup_profile::mark("cred_check_done");
        return Ok(());
    }
    super::startup::require_cli_auth_gate()?;

    let cred_state = detect_bootstrap_credentials().await;
    startup_profile::mark("cred_check_done");

    // Onboarding now happens entirely inside the TUI. We deliberately do *not*
    // run the blocking CLI "Approve sources" import prompt or the
    // "Choose a provider" selection menu here: a brand-new user launches
    // straight into the TUI, which detects the missing credentials and walks
    // them through login / external-auth import / model selection in the guided
    // first-run flow. The server is happy to spawn unauthenticated and the TUI
    // drives `/login` from there.
    //
    // The only thing left to honor at the CLI layer is an explicit headless
    // bootstrap (e.g. CI / non-interactive provisioning), which opts in via the
    // `RAYU_CLI_BOOTSTRAP_LOGIN` env var.
    if cred_state.has_any {
        return Ok(());
    }

    if auth::AuthStatus::has_any_untrusted_external_auth() {
        let _ = provider_init::maybe_run_external_auth_auto_import_flow().await?;
        if detect_bootstrap_credentials().await.has_any {
            return Ok(());
        }
    }

    let provider = provider_init::prompt_login_provider_selection(
        &provider_catalog::server_bootstrap_login_providers(),
        "No credentials found. Let's log in!\n\nChoose a provider:",
    )?;
    login::run_login_provider(provider, None, login::LoginOptions::default()).await?;
    provider_init::apply_login_provider_profile_env(provider);
    output::stderr_blank_line();

    Ok(())
}

fn should_detect_cli_bootstrap_credentials(
    provider_choice: &ProviderChoice,
    cli_bootstrap_requested: bool,
) -> bool {
    cli_bootstrap_requested && *provider_choice == ProviderChoice::Auto
}

struct BootstrapCredentialState {
    has_any: bool,
}

async fn detect_bootstrap_credentials() -> BootstrapCredentialState {
    if !crate::rayu::other_providers_enabled() {
        return BootstrapCredentialState {
            has_any: crate::rayu::has_credentials(),
        };
    }
    let (has_claude, has_openai) = tokio::join!(
        tokio::task::spawn_blocking(|| auth::claude::load_credentials().is_ok()),
        tokio::task::spawn_blocking(|| auth::codex::load_credentials().is_ok()),
    );
    let has_claude = has_claude.unwrap_or(false);
    let has_openai = has_openai.unwrap_or(false);
    let has_openrouter = provider::openrouter::has_credentials();
    let has_copilot = auth::copilot::has_copilot_credentials();
    let has_api_key = std::env::var("ANTHROPIC_API_KEY").is_ok();
    let has_rayu = crate::rayu::has_credentials();

    BootstrapCredentialState {
        has_any: has_rayu
            || has_claude
            || has_openai
            || has_openrouter
            || has_copilot
            || has_api_key,
    }
}

pub(crate) async fn spawn_server(
    provider_choice: &ProviderChoice,
    model: Option<&str>,
    provider_profile: Option<&str>,
) -> Result<()> {
    spawn_server_with_executable(provider_choice, model, provider_profile, None).await
}

/// Spawn the shared daemon without writing progress banners to stderr.
///
/// Used by callbacks that may run while an interactive TUI owns the alternate
/// screen (e.g., server reload/crash recovery in the reconnect loop).
pub(crate) async fn spawn_server_quiet(
    provider_choice: &ProviderChoice,
    model: Option<&str>,
    provider_profile: Option<&str>,
) -> Result<()> {
    spawn_server_with_lifetime(
        provider_choice,
        model,
        provider_profile,
        None,
        ServerLifetime::Shared,
        false,
    )
    .await
}

/// Lifecycle of a spawned `rayu serve` child.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ServerLifetime {
    /// The long-lived shared daemon: survives this process and serves later
    /// clients.
    #[default]
    Shared,
    /// A server owned by this process: `rayu serve --temporary-server
    /// --owner-pid <pid>` self-destructs once the owner exits, so a one-shot
    /// run leaves no daemon behind.
    OwnedByThisProcess,
}

pub(super) async fn spawn_server_with_executable(
    provider_choice: &ProviderChoice,
    model: Option<&str>,
    provider_profile: Option<&str>,
    executable: Option<std::path::PathBuf>,
) -> Result<()> {
    spawn_server_with_lifetime(
        provider_choice,
        model,
        provider_profile,
        executable,
        ServerLifetime::Shared,
        true,
    )
    .await
}

/// Start an ephemeral server owned by this process on the socket it dials.
///
/// Headless `rayu run` runs its agent in-process, so `--socket X` selects a
/// path that nothing ever binds and the `swarm` tool has no server to talk to
/// (issue #1748). This gives that run a server for as long as it lives: the
/// child is marked `--temporary-server --owner-pid <our pid>`, so it shuts
/// itself down within seconds of the run exiting.
///
/// The current executable is used deliberately instead of the shared-server
/// update candidate: a run started from a locally built binary must be served
/// by that same binary, or `--socket`-isolated self-dev checks would silently
/// measure the installed build (see AGENTS.md, "Verifying a change at
/// runtime").
pub(crate) async fn spawn_owned_server(
    provider_choice: &ProviderChoice,
    model: Option<&str>,
    provider_profile: Option<&str>,
) -> Result<()> {
    spawn_server_with_lifetime(
        provider_choice,
        model,
        provider_profile,
        std::env::current_exe().ok(),
        ServerLifetime::OwnedByThisProcess,
        true,
    )
    .await
}

/// Let a headless one-shot `rayu run` start a server on demand.
///
/// `rayu run` hosts its agent in-process, so there is no server for tools
/// that need one. Registering the spawner here (rather than at startup) keeps
/// it to the `run` command: interactive and client launches already bootstrap
/// a daemon through their own paths. Nothing is started by registering. The
/// first tool that cannot reach a server triggers the spawn, so runs that never
/// use `swarm` keep their current startup cost.
///
/// Which server gets started follows the dialed socket:
///
/// - Shared socket (no `--socket`): the long-lived daemon, exactly as
///   `rayu server start` or a TUI launch would start it. An ephemeral server
///   here would squat the path every later client uses and then vanish with
///   this run.
/// - Custom `--socket`: a server owned by this run. The caller asked for an
///   isolated socket, so nobody else is waiting on it, and the run must not
///   leave a daemon behind on a one-off path.
fn register_on_demand_server_spawner_for_run(
    provider_choice: ProviderChoice,
    model: Option<String>,
    provider_profile: Option<String>,
) {
    crate::server_spawn::register_on_demand_server_spawner(Box::new(move || {
        let model = model.clone();
        let provider_profile = provider_profile.clone();
        Box::pin(async move {
            let model = model.as_deref();
            let provider_profile = provider_profile.as_deref();
            if server::socket_path_is_custom() {
                spawn_owned_server(&provider_choice, model, provider_profile).await
            } else {
                spawn_server(&provider_choice, model, provider_profile).await
            }
        })
    }));
}

/// True when `Command::Run` synthesized `RAYU_TOOL_PROFILE=coding` for its
/// in-process agent rather than receiving an explicit user `--tool-profile` or
/// env override. Stripped when spawning the long-lived shared daemon so a
/// one-shot `rayu run` cannot downgrade subsequent TUI/Desktop sessions.
static IMPLICIT_RUN_TOOL_PROFILE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static IMPLICIT_RUN_AUTO_BACKGROUND: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn apply_spawn_server_env(
    cmd: &mut ProcessCommand,
    lifetime: ServerLifetime,
    client_requested_selfdev: bool,
    implicit_run_tool_profile: bool,
) {
    cmd.env_remove(selfdev::CLIENT_SELFDEV_ENV);
    if lifetime == ServerLifetime::Shared && implicit_run_tool_profile {
        cmd.env_remove("RAYU_TOOL_PROFILE");
    }
    if client_requested_selfdev {
        cmd.env("RAYU_DEBUG_CONTROL", "1");
    }
    // The interactive TUI owns first-run onboarding/login. Let the spawned
    // server boot with a deferred (credential-less) provider when nothing is
    // configured yet, instead of bailing; the TUI activates a provider via the
    // in-TUI `/login` flow. See init_provider_with_options.
    cmd.env("RAYU_DEFERRED_AUTH_BOOTSTRAP", "1");
}

/// The `serve` subcommand argv for a spawned server of the given lifetime.
///
/// Split out so the contract with `Command::Serve` is testable without
/// starting a process.
fn should_prefer_current_exe_for_server_spawn() -> bool {
    if crate::product::Product::current() != crate::product::Product::Cli {
        return true;
    }
    matches!(
        std::env::var("RAYU_NO_AUTO_UPDATE")
            .ok()
            .as_deref()
            .map(str::trim),
        Some("1" | "true" | "TRUE" | "yes" | "YES")
    )
}

fn resolve_spawn_server_executable(
    explicit: Option<std::path::PathBuf>,
    client_requested_selfdev: bool,
) -> Option<std::path::PathBuf> {
    if let Some(path) = explicit {
        return Some(path);
    }
    if should_prefer_current_exe_for_server_spawn() {
        return std::env::current_exe().ok();
    }
    build::shared_server_update_candidate(client_requested_selfdev)
        .map(|(path, _)| path)
        .or_else(|| std::env::current_exe().ok())
}

fn serve_subcommand_args(lifetime: ServerLifetime, owner_pid: u32) -> Vec<String> {
    let mut args = vec!["serve".to_string()];
    if lifetime == ServerLifetime::OwnedByThisProcess {
        args.push("--temporary-server".to_string());
        args.push("--owner-pid".to_string());
        args.push(owner_pid.to_string());
    }
    args
}

async fn spawn_server_with_lifetime(
    provider_choice: &ProviderChoice,
    model: Option<&str>,
    provider_profile: Option<&str>,
    executable: Option<std::path::PathBuf>,
    lifetime: ServerLifetime,
    emit_stderr: bool,
) -> Result<()> {
    let socket_path = server::socket_path();
    if server_is_running_at(&socket_path).await {
        startup_profile::mark("server_ready");
        return Ok(());
    }

    // The reload marker describes the shared daemon's handoff. An owned server
    // has no predecessor to wait for, and waiting on a marker written by the
    // shared daemon would stall this run for the handoff timeout.
    let awaits_reload_handoff = lifetime == ServerLifetime::Shared;

    if awaits_reload_handoff && wait_for_existing_reload_server("server spawn").await {
        startup_profile::mark("server_ready");
        return Ok(());
    }

    #[cfg(unix)]
    let _spawn_lock = acquire_spawn_lock_or_wait(&socket_path, emit_stderr).await?;

    if server_is_running_at(&socket_path).await {
        startup_profile::mark("server_ready");
        return Ok(());
    }

    if awaits_reload_handoff && wait_for_existing_reload_server("server spawn after lock").await {
        startup_profile::mark("server_ready");
        return Ok(());
    }

    startup_profile::mark("server_spawn_start");
    let start_notice = match lifetime {
        ServerLifetime::Shared => "Starting server...".to_string(),
        ServerLifetime::OwnedByThisProcess => format!(
            "Starting a temporary server on {} for this run...",
            socket_path.display()
        ),
    };
    if emit_stderr {
        output::stderr_info(start_notice);
    } else {
        crate::logging::info(&start_notice);
    }
    let client_requested_selfdev = selfdev::client_selfdev_requested();
    let exe = resolve_spawn_server_executable(executable, client_requested_selfdev)
        .ok_or_else(|| anyhow::anyhow!("Could not determine executable path for server spawn"))?;
    let mut cmd = ProcessCommand::new(&exe);
    apply_spawn_server_env(
        &mut cmd,
        lifetime,
        client_requested_selfdev,
        IMPLICIT_RUN_TOOL_PROFILE.load(std::sync::atomic::Ordering::Acquire),
    );
    if lifetime == ServerLifetime::Shared
        && IMPLICIT_RUN_AUTO_BACKGROUND.load(std::sync::atomic::Ordering::Acquire)
    {
        cmd.env_remove("RAYU_AUTO_BACKGROUND_TIMEOUT_MS");
    }
    cmd.arg("--provider").arg(provider_choice.as_arg_value());
    if let Some(provider_profile) = provider_profile {
        cmd.arg("--provider-profile").arg(provider_profile);
    }
    if let Some(model) = model {
        cmd.arg("--model").arg(model);
    }
    cmd.args(serve_subcommand_args(lifetime, std::process::id()));
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    #[cfg(unix)]
    {
        let mut child = server::spawn_server_notify(&mut cmd).await?;
        // Reap the spawned daemon child asynchronously so long-lived callers
        // such as `api-bridge` never leave `[rayu] <defunct>` zombie processes.
        // A detached thread also lets short-lived launchers exit while the
        // daemon is still running. Tokio waits for blocking tasks at shutdown.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        startup_profile::mark("server_ready");
    }
    #[cfg(not(unix))]
    {
        use std::io::Read;

        // Detach the long-lived daemon into its own hidden console and process
        // group (`CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW`) even when
        // launched from an interactive CLI console. Sharing the CLI console
        // lets Ctrl+C or closing the terminal tab kill the shared daemon and
        // leaks console handles.
        let mut child = crate::platform::spawn_detached_without_console_window(&mut cmd)?;
        // Continuously drain child stderr on a background thread so:
        // 1. >4 KiB of startup diagnostics never deadlocks the child before bind.
        // 2. Returning Ok(()) does not close the pipe read end while `rayu serve`
        //    is running (which would cause `eprintln!` in the daemon to panic
        //    with ERROR_BROKEN_PIPE).
        let captured_stderr = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        let stderr_drain_handle = child.stderr.take().map(|mut pipe| {
            let captured = std::sync::Arc::clone(&captured_stderr);
            std::thread::spawn(move || {
                const MAX_CAPTURE_BYTES: usize = 64 * 1024;
                let mut buf = [0u8; 4096];
                while let Ok(n) = pipe.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    if let Ok(mut guard) = captured.lock()
                        && guard.len() < MAX_CAPTURE_BYTES
                    {
                        let remaining = MAX_CAPTURE_BYTES - guard.len();
                        guard.extend_from_slice(&buf[..n.min(remaining)]);
                    }
                }
            })
        });
        let start = std::time::Instant::now();
        // Windows server bootstrap can legitimately take tens of seconds on
        // slow hosts (auth preflights + provider init were observed at 15-60s
        // on a Windows Server VPS, issue #503). The child's liveness is
        // checked every poll, so a generous budget only delays the error for
        // a genuinely hung server, while a crashed server still fails fast
        // with its stderr.
        let timeout = std::time::Duration::from_secs(120);
        while start.elapsed() < timeout {
            if server::has_live_listener(&socket_path).await {
                startup_profile::mark("server_ready");
                return Ok(());
            }

            if let Some(status) = child.try_wait()? {
                if let Some(handle) = stderr_drain_handle {
                    let _ = handle.join();
                }
                let stderr_bytes = captured_stderr
                    .lock()
                    .map(|guard| guard.clone())
                    .unwrap_or_default();
                let stderr = String::from_utf8_lossy(&stderr_bytes);
                let detail = stderr.trim();
                if detail.is_empty() {
                    anyhow::bail!("Server exited before becoming ready (status: {})", status);
                }
                anyhow::bail!(
                    "Server exited before becoming ready (status: {}). {}",
                    status,
                    detail
                );
            }

            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }

        anyhow::bail!(
            "Timed out waiting for server to become ready at {} after {}ms",
            server::socket_path().display(),
            timeout.as_millis()
        );
    }

    #[cfg(unix)]
    Ok(())
}

/// True when the shared server accepts a fresh connection and answers a ping.
///
/// A Ping is a one-shot control request, so sending it over the held keepalive
/// connection would make the server close that connection after replying.
/// Probe through a short-lived client instead.
async fn keepalive_server_answers_ping() -> bool {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let mut probe = server::Client::connect().await?;
        probe.ping().await
    })
    .await
    .is_ok_and(|result| result.unwrap_or(false))
}

mod keepalive;
use keepalive::run_server_keepalive;

#[cfg(test)]
#[path = "dispatch_tests.rs"]
mod dispatch_tests;
