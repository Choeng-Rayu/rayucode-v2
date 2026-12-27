<div align="center">

<img src="assets/brand/rayucode-mark.png" alt="RayuCode logo" width="160">

# RayuCode (`rayu`)

RayuCode is based on [Jcode](https://github.com/1jehuang/jcode) by Jeremy Huang.
See the [MIT license](LICENSE) and [third-party notices](THIRD_PARTY_NOTICES).

<p>
  <strong>High-performance coding agents.</strong><br>
  Run dozens of agents in parallel without melting your machine. More agents, less RAM, no lag.
</p>

[![Latest Release](https://img.shields.io/github/v/release/Choeng-Rayu/rayucode-v2?style=flat-square&logo=github)](https://github.com/Choeng-Rayu/rayucode-v2/releases/latest)
[![Last Commit](https://img.shields.io/github/last-commit/Choeng-Rayu/rayucode-v2/main?style=flat-square&logo=github)](https://github.com/Choeng-Rayu/rayucode-v2/commits/main)
[![GitHub Stars](https://img.shields.io/github/stars/Choeng-Rayu/rayucode-v2?style=flat-square&logo=github)](https://github.com/Choeng-Rayu/rayucode-v2/stargazers)

</div>

<div align="center">

## Installation

</div>

```bash
# Linux & macOS (x86_64 and ARM64)
curl -fsSL https://rayucode.com/install | bash

# Or directly from GitHub:
curl -fsSL https://raw.githubusercontent.com/Choeng-Rayu/rayucode-v2/main/scripts/install.sh | bash
```

```powershell
# Windows (PowerShell — x64 and ARM64)
irm https://rayucode.com/install.ps1 | iex

# Or directly from GitHub:
irm https://raw.githubusercontent.com/Choeng-Rayu/rayucode-v2/main/scripts/install.ps1 | iex
```

Prebuilt binaries and `SHA256SUMS` for Linux, macOS, and Windows are published on [GitHub Releases](https://github.com/Choeng-Rayu/rayucode-v2/releases/latest).

### Windows and Smart App Control

Some Windows 11 computers have Smart App Control on, which blocks programs without a
trusted signature. `rayu.exe` is not signed yet, so Smart App Control must be off to use it.
The installer opens Windows Security, waits until you have turned it off, and then goes on.
`rayu update` keeps your current version if Windows blocks the new one.

Turning it off stops this protection for all apps. Older Windows 11 versions cannot turn it
on again without a reset. Rayu never turns it off by itself.

See the [Code signing policy](CODE_SIGNING_POLICY.md) for how releases will be signed.

## Product Family & Documentation

- **CLI, TUI & Shared Rust Engine** (`rayu` binary, `rayu serve`, `rayu api-bridge`, `rayu acp`, TypeScript SDK & shared packages): this repository (`Choeng-Rayu/rayucode-v2`).
- **RayuCode Desktop & RayuCode for VS Code**: [`Choeng-Rayu/rayucode-app`](https://github.com/Choeng-Rayu/rayucode-app) (Desktop installers at [`rayucode.com/desktop`](https://rayucode.com/desktop)).
- **User Documentation**: [rayucode.com/docs](https://rayucode.com/docs) ([`Rayu-Code/RayuCode-Docs`](https://github.com/Rayu-Code/RayuCode-Docs)).
- **Engine Build & Contributor Guide**: [`how-to-run.md`](how-to-run.md).

<div align="center">

## Benches

</div>

Measure headless memory usage on your build with
[`scripts/bench_headless_memory.py`](scripts/bench_headless_memory.py).

## Key CLI & TUI Capabilities

- **Interactive TUI (`rayu`)**: Cycle 5 permission modes with `Shift+Tab` (`FullManage -> Plan -> Default -> AcceptEdits -> Orchestrator`), follow your agents and answer their questions on the swarm board (`/board`, `Alt+N`), manage background tasks in `/activity` or `/bg`, plan/iterate with `/plan`, `/improve`, `/refactor`, and `/overnight`, review edits with `/changes` (`Alt+R`, `/keep`, `/undo`, `/redo`), and switch sessions/workspaces with `/resume`, `/workspace`, `/back` (`Alt+B`).
- **Headless, Daemon & Bridge Surfaces**: `rayu run [--json|--ndjson]`, persistent `rayu serve` + `rayu server <start|promote|reload|stop>`, `rayu api-bridge` (Harness API v1.21), `rayu acp` (ACP adapter), `rayu --claude-code` / `--claude-app`, and native SSH attach via `rayu --ssh <HOST>`.
- **Tools, Extensions & Cloud**: Manage MCP servers (`rayu mcp`), Agent Skills (`rayu skills`, `/skills`), persistent memory (`rayu memory`), scheduled ambient mode (`rayu ambient`), device pairing (`rayu pair`), dictation/voice (`rayu dictate`, `/voice`), cloud session migration (`rayu cloud`), session replay (`rayu replay`), and release update channels (`rayu update --channel preview|stable`).

## Swarm

Spawn two or more agents in the same repo, and they will automatically be managed by the server to allow native collaboration. When agent A edits a file that agent B has read (code shifting under its feet), the server notifies agent B. Agent B can ignore it if it is not relevant, or it can check the diff to make sure that it doesn't conflict. Each agent has messaging abilities, capable of DMing just one agent, broadcasting to all other agents hosted by the server, or just agents working in that repo.

Agents can also spawn teammates in parallel via the built-in `swarm` runtime tool. In the TUI, switch into **Orchestrator** mode with `Shift+Tab`, follow the workers on the swarm board (`/board` or `Alt+N`: what waits for you, what agents write to each other, what each one does, and who waits for whom), configure role models with `/agents`, or edit swarm instructions via `/swarm-prompt` (the legacy `/swarm` slash command has been removed).

## Authentication & Rayu Models

Production `rayucode-v2` builds route through **Rayu** hosted models using either your Rayu account sign-in or a `RAYU_API_KEY`.

### Quickstart auth

```bash
# Recommended: browser loopback login to your Rayu/RayuCode account.
# Saved for CLI/TUI at ~/.rayu/rayu-auth.json (Desktop/VS Code isolate in ~/.rayu/auth/).
rayu login --provider rayu

# Or use a Rayu API key (no browser needed):
export RAYU_API_KEY=rayu_sk_live_...

# Then run a prompt against the live Rayu model catalog:
rayu run "Say hello from rayu"
```

Rayu models are discovered live from your account entitlements (or the gateway catalog for API keys), so new models appear without a `rayu` update. See [rayucode.com/docs](https://rayucode.com/docs#models-and-providers) and [`OAUTH.md`](OAUTH.md) for the auth specification and env overrides.

## Telegram remote

Pair the shared Rayu bot with `rayu telegram link` after signing into your
Rayu account, or pair a dedicated BotFather bot with
`rayu telegram link --botfather`. Open the pairing link or scan the QR code
in a private Telegram chat. In the terminal UI, `/telegram-bot` starts pairing
with the shared bot when disconnected. Use `/telegram-bot status` to check
the link. To move an existing hosted link from a prior install, run
`rayu telegram link --replace-existing`. This disconnects the old chat before
creating the new pairing.

Use `/sessions` to select a session, then send a prompt or an image. Use
`/model` to pick among available models, `/interrupt` to
cancel a Telegram turn, and `/stop` to disconnect. The bot can request
approval for tool use or a plan and ask you a question. You can also review
these requests on the host with `rayu permissions`. Run `rayu login` on the
host when `/connect` prompts you to sign in.

`rayu telegram status` and `rayu telegram disconnect` manage the link from
the host. A BotFather bot can receive generated images and MP4 files. The
shared bot sends a text notice for generated media.

Remote uninstall is disabled by default. `rayu telegram uninstall enable`
enables it locally for a managed Unix CLI install. In Telegram, use `/status`
to find the device ID, then send `/uninstall <device-id>` and review the
confirmation. The operation removes the running managed payload and its
launcher links while preserving projects and Rayu session data.

## Customizability / Self-Dev

Tell your `rayu` agent to enter self dev mode (`rayu self-dev --build` or `/selfdev`) to iterate on its own source code, build, test, and gracefully reload (`rayu server reload` / `/reload`) while preserving active sessions.

## Other

- [Token optimization](docs/HARNESS.md#token-optimization)
- [KV cache](docs/HARNESS.md#kv-cache)
- [Hill-climbable measurements](docs/HARNESS.md#hill-climbable-measurements)
