use super::*;

impl App {
    pub(super) fn command_help(&self, topic: &str) -> Option<String> {
        let topic = topic.trim().trim_start_matches('/').to_lowercase();
        let other_providers = crate::rayu::other_providers_enabled();
        let help = match topic.as_str() {
            "help" | "commands" => {
                "/help\nShow general command list and keyboard shortcuts.\n\n/help <command>\nShow detailed help for one command."
            }
            "compact" => {
                "/compact\nSummarize the older messages now, so the chat has room again. The last 10 messages stay, only long tool results in them are shortened. You still see everything. The summary is written in the background, so you can go on, and the AI works from it afterwards.\n\n/compact <what to keep>\nSay what the summary has to keep, for example: /compact keep the API schema and the test results\n\n/context summary\nRead the summary that the AI works from.\n\nTo keep something every time, write it under a heading \"# Compact instructions\" in RAYU.md or AGENTS.md.\n\nWhat stays in any case: Rayu's instructions, tools and skills, your instruction files, open todos, the list of changed files, and the active skill.\n\nRayu also compacts by itself. See /help autocompact.\n\n/compact mode <reactive|proactive|semantic>\nWhen Rayu compacts this chat by itself. reactive: at the size of /autocompact (default). proactive: earlier, if the chat grows fast. semantic: when the topic changes."
            }
            "autocompact" => {
                "/autocompact\nShow when chats on this model are compacted by themselves.\n\nEvery model has its own limit. The automatic one is 80% of its window, and 400k tokens at most. Some models cost more in long chats. Their automatic limit is just below that point, for example 245k for GPT.\n\n/autocompact <size>\nChoose another limit for the model you use now: 300k, 1M, 250000 or 50%. It is saved, and counts in all your chats on this model.\n\n/autocompact auto\nBack to the automatic limit.\n\nWhen you switch to another model, the chat stays the same and the limit of the new model counts. If the chat is too big for the new model, the one you came from writes a summary first."
            }
            "cache" if other_providers => {
                "/cache  or  /cache stats\nShow KV cache stats for this session: cache read/write totals, hit ratios, active-route retention, current baseline, and recent miss attributions. Does not change cache preferences.\n\n/cache extend  or  /cache 1h\nPermanently select 1-hour Anthropic caching for subsequent requests and future sessions. Cache writes cost 2x base input tokens.\n\n/cache 5m\nSave 5-minute Anthropic caching. Existing cache entries are not extended retroactively. OpenAI retention is provider/model-managed, not changed by this preference."
            }
            "cache" => {
                "/cache  or  /cache stats\nShow KV cache stats for this session: cache read/write totals, hit ratios, active-route retention, current baseline, and recent miss attributions. Does not change cache preferences."
            }
            "fix" => {
                "/fix\nRun recovery actions when the model cannot continue.\nRepairs missing tool outputs, resets provider session state, and starts compaction when possible."
            }
            "rewind" => {
                "/rewind\nShow numbered conversation history.\n\n/rewind N\nRewind to message N (drops everything after it and resets provider session).\n\n/rewind undo\nUndo the most recent rewind and restore the removed messages."
            }
            "clear" => {
                "/clear\nClear current conversation, queue, and display; starts a fresh session."
            }
            "cls" | "clear-view" => {
                "/cls\nClear the rendered view only. The model keeps its full context; nothing is sent or forgotten. (Ctrl+L clears the screen but keeps history in scrollback.)"
            }
            "model" if other_providers => {
                "/model\nOpen model picker.\n\n/model <name>\nSwitch model.\n\n/model <name>@<provider>\nPin OpenRouter routing (@auto clears pin)."
            }
            "model" => "/model\nOpen model picker.\n\n/model <name>\nSwitch Rayu model.",
            "provider-test-coverage"
            | "provider test coverage"
            | "model-status"
            | "model status" => {
                "/provider-test-coverage\nShow rayu live verification evidence for the current provider/model.\n\n/provider-test-coverage <provider> <model>\nLook up a specific provider/model pair in the live-test coverage ledger.\n\nThe report shows last-tested time, rayu build, passed/missing checkpoints, readiness gaps, and a caveat that missing evidence is not a provider failure."
            }
            "refresh-model-list" => {
                "/refresh-model-list\nForce-refresh provider model catalogs, update /model, and persist the refreshed cache."
            }
            "agent" | "agents" => {
                "/agent (alias: /agents)\nConfigure agent models, optional profiles, and delegation settings for this session, preserved on resume.\n\n/agent <swarm|review|judge|memory|ambient>\nChoose a session override. Subagent Model opens the same picker as /subagent-model. Use default clears the override, while inherit always inherits the main model.\n\n/agent global [role] (or /agent default [role])\nEdit saved global defaults for all sessions without a session override. Ambient session choices apply to scheduled workers spawned from this session, not the daemon's independent ambient loop."
            }
            "swarm-prompt" => {
                "/swarm-prompt\nOpen the active swarm routing prompt in $VISUAL or $EDITOR.\n\nRayu uses a nonblank project override at ./.rayu/swarm-prompt.md when present, then ~/.rayu/swarm-prompt.md, then the built-in default. If no editable override exists, this command creates the global file from the built-in default. Restart or reload Rayu after editing because running agent tool registries cache the prompt."
            }
            "subagent" => {
                "/subagent <prompt>\nLaunch a subagent immediately.\n\nOptional flags:\n  --type <kind>         sets the subagent type (default general)\n  --model <name>        overrides the subagent model for this run\n  --continue <id>       resumes an existing subagent session"
            }
            "observe" => {
                "/observe\nToggle transient observe mode for the side panel.\n\n/observe on\nEnable observe mode and focus the observe page.\n\n/observe off\nDisable observe mode.\n\n/observe status\nShow whether observe mode is enabled.\n\nObserve mode shows only the latest tool call or tool result added to context, and it is not persisted to disk."
            }
            "todos" | "todo" => {
                "/todos\nShow the current session's todo list as an inline card in the chat (press again, or the todo-card hotkey, to dismiss the trailing card). The card live-updates as the todo list changes.\n\n/todos panel\nToggle the legacy dedicated todo screen in the side panel.\n\n/todos pin\nToggle pinning the full todo list to the top of the chat transcript while it scrolls (saved to config as display.pin_todos, off by default).\n\n/todos on\nEnable the side-panel todo screen and focus it.\n\n/todos off\nDisable the side-panel todo screen.\n\n/todos status\nShow todo card/panel/pin status."
            }
            "splitview" | "split-view" => {
                "/splitview\nToggle a transient split view that mirrors the current chat in the side panel.\n\n/splitview on\nEnable split view and focus the mirrored chat page.\n\n/splitview off\nDisable split view.\n\n/splitview status\nShow whether split view is enabled.\n\nThis gives the side panel its own scroll position for the same conversation so you can read older context while keeping the main composer active."
            }
            "btw" => {
                "/btw <question>\nAsk a side question without derailing the current session.\n\nForks (splits) the session into a new window with the full conversation cloned, and the forked session starts by answering the question. The original session keeps working uninterrupted."
            }
            "git" => {
                "/git\nShow git status --short --branch for the current session working directory.\n\n/git status\nAlias for /git."
            }
            "changes" => {
                "/changes [path]\nOpen the interactive file changes review overlay (also Alt+R).\n\nBrowse tracked session file edits, inspect unified diffs, keep/undo/redo per file or in batch, force-override conflicts (f), or open a file in $VISUAL/$EDITOR (o)."
            }
            "keep" => {
                "/keep\nKeep (accept) all pending tracked file changes for this session.\n\n/keep <path>\nKeep a single tracked file change."
            }
            "undo" => {
                "/undo\nRevert the most recently changed pending file.\n\n/undo all\nRevert all pending tracked file changes.\n\n/undo [--force] <path|all>\nRevert a specific file (or all files), using --force to overwrite external edits if a conflict is detected."
            }
            "redo" => {
                "/redo\nRe-apply all undone tracked file changes.\n\n/redo <path>\nRe-apply a single undone file change."
            }
            "commit" => {
                "/commit\nAsk the agent to inspect current uncommitted changes and create interactive, logical commits.\n\nThe agent should group related files or hunks, preserve unrelated work, validate as appropriate, and report the commits created plus anything left uncommitted."
            }
            "merge" => {
                "/merge\nAsk the agent to merge the current branch into main/master, then leave HEAD on that destination branch.\n\nRequires a clean worktree and an attached branch. If both main and master exist, use the unambiguous configured remote default or ask. The agent validates the changes, uses a normal merge (fast-forward when possible), and stops on conflicts, aborting its own merge and returning to the source branch when safe. Uncommitted changes are never auto-committed or stashed. Nothing is pushed and no branches are deleted."
            }
            "merge-remote-release" => {
                "/merge-remote-release\nSame as /merge, then /remote-release from the destination main/master branch. Leaves HEAD on that branch.\n\nRequires a clean worktree. Stops the entire workflow on conflicts, failed validation, an ambiguous destination, or already being on the destination branch. Uncommitted work is never auto-committed or stashed before merging. After a verified merge, pushes normally and follows the repository's remote release conventions. In Rayu, runs scripts/quick-release.sh --remote so release artifacts are built remotely. Never force-pushes, moves existing tags, deletes branches, or bypasses remote release gates. Reports the merge, validation, version, and remote release status."
            }
            "commit-push" | "commit-and-push" => {
                "/commit-push\nSame as /commit, then push the new commits to the remote tracking branch.\n\nThe agent groups related changes into logical commits, preserves unrelated work, then runs git push (using git push -u if the branch has no upstream). It will not force-push or rewrite already-pushed history, and reports the commits created plus the push result."
            }
            "fast-release" | "cut-release" | "commit-push-release" => {
                "/fast-release\nSame as /commit-push, then prepare a stage-only fast Linux artifact for a CI-gated release.\n\nAfter pushing the current source commit and verifying successful exact-SHA CI, run scripts/quick-release.sh --prepare-fast before changing Cargo.toml. This records the warm target/selfdev Linux binary. Make and push one release-metadata commit containing Cargo.toml, Cargo.lock, and the changelog, then wait for successful exact-SHA CI on that pushed metadata commit, with every mandatory job green. Only then run scripts/quick-release.sh --fast-local to wrap and stage Linux on a draft, never publish immediately. Wait for the release workflow to publish all required platform assets, signatures, and checksums, then verify published downloads and installer smoke checks before claiming success. Never bypass CI prerequisites. /cut-release is a compatibility alias."
            }
            "fast-macos-release" => {
                "/fast-macos-release\nSame as /commit-push, then prepare a stage-only macOS arm64 artifact for a CI-gated release.\n\nAfter pushing the source commit and verifying successful exact-SHA CI, run scripts/quick-release.sh --prepare-fast-macos before changing Cargo.toml. After making and pushing the release-metadata commit, wait for successful exact-SHA CI on that commit, with every mandatory job green. Only then run scripts/quick-release.sh --fast-macos-local to validate and stage the prepared asset on a draft, never publish immediately. Wait for the release workflow to finish publication of every required platform, signatures, and checksums, then verify published downloads and installer smoke checks before claiming success. Never bypass CI prerequisites. Requires osxcross."
            }
            "remote-release" => {
                "/remote-release\nSame as /commit-push, then request a CI-gated release without running any local build.\n\nPick the semver bump, update Cargo.toml/Cargo.lock and the changelog, commit and push the release metadata. Wait for successful exact-SHA CI on that pushed metadata commit, with every mandatory job green, before running scripts/quick-release.sh --remote. GitHub Actions builds, signs, checksums, and publishes every platform. The release remains a draft until the remote gates pass. Wait for completed publication, verify all required assets and published downloads, and run installer smoke checks before claiming success. Never bypass CI prerequisites."
            }
            "triage" => {
                "/triage [focus]\nTriage open GitHub issues for the current repo, then autonomously fix the safe ones.\n\nThe agent lists untriaged issues with gh, classifies each (auto-fix, needs-info, needs-human, duplicate, question), applies existing labels, fixes and verifies the clear-cut bugs, and reports back with a summary table. Every public comment is clearly signed as the RayuCode agent, and issues are never closed as wontfix/invalid without your confirmation.\n\nOptional focus text narrows the triage, for example /triage only crash reports."
            }
            "catchup" => {
                "/catchup\nOpen the Catch Up picker for finished sessions that need attention.\n\n/catchup next\nTeleport to the next session needing attention and open a Catch Up brief in the side panel.\n\n/catchup list\nAlias for opening the picker."
            }
            "board" => {
                "/board\nOpen the swarm board (also Alt+N while agents work for this chat).\n\n1 Board: what waits for you, and what agents write to each other.\n2 Agents: one row for each agent, with its task and what it does now.\n3 Graph: who started whom, and who waits for whom.\n\nAnswer with one key: y allow once or accept a plan, a allow for this session, n deny or reject. For an agent in trouble: r try again, x end it.\n\n↑↓ choose, ←→ choose another question, Enter read in full or live view, o open the chat of an agent, Alt+O open it in a new window, m write to it, / show only a text or an agent, f follow, Esc back."
            }
            "activity" => {
                "/activity\nOpen the full-screen Project Activity Dashboard on the All tab (also Alt+N without agents, or key 4 on the swarm board).\n\nShows My Swarm & Subagents, Peer Sessions, Background Tasks & Watchers, and Autonomous Runners with live Peek inspection and quick actions (Enter switch, a attention, m DM, x stop/cancel, r retry, f follow)."
            }
            "bg" => {
                "/bg\nOpen the Project Activity Dashboard focused on Background Tasks & Watchers."
            }
            "back" => {
                "/back\nReturn to the previous session (also Alt+B).\n\nWorks after switching sessions from the Project Activity Dashboard (Enter / a) or via Catch Up (/catchup next or the Catch Up picker)."
            }
            "subagent-model" => {
                "/subagent-model\nOpen the quick subagent model picker showing the effective model and its source (shared with /agent → Subagent Model).\n\n/subagent-model [global] show\nShow the effective subagent model, source, and any fallback or conflict.\n\n/subagent-model [global] <name|profile:NAME>\nPin a fixed model or profile for future subagents.\n\n/subagent-model [global] default\nClear the override at this scope and use the global or Rayu default.\n\n/subagent-model [global] inherit\nAlways inherit the current main model, even if a global or Rayu default is set."
            }
            "autoreview" => {
                "/autoreview\nShow autoreview status for this session.\n\n/autoreview on\nEnable end-of-turn autoreview for this session.\n\n/autoreview off\nDisable autoreview for this session.\n\n/autoreview now\nLaunch a headed reviewer immediately in a new window."
            }
            "autojudge" => {
                "/autojudge\nShow autojudge status for this session.\n\n/autojudge on\nEnable end-of-turn autojudge for this session. The autojudge acts like a completion manager: it tells the parent agent either to continue with specific next steps or that it is fine to stop.\n\n/autojudge off\nDisable autojudge for this session.\n\n/autojudge now\nLaunch a headed autojudge immediately in a new window."
            }
            "review" if other_providers => {
                "/review\nLaunch a one-shot headed review session immediately.\n\nThe reviewer will DM this session when done. If OpenAI ChatGPT OAuth is available, it prefers gpt-5.5."
            }
            "review" => {
                "/review\nLaunch a one-shot headed review session immediately.\n\nThe reviewer will DM this session when done."
            }
            "judge" if other_providers => {
                "/judge\nLaunch a one-shot headed judge session immediately.\n\nThe judge will DM this session when done. If OpenAI ChatGPT OAuth is available, it prefers gpt-5.5."
            }
            "judge" => {
                "/judge\nLaunch a one-shot headed judge session immediately.\n\nThe judge will DM this session when done."
            }
            "effort" => {
                "/effort\nShow current effort.\n\n/effort <level>\nSet effort (none|minimal|low|medium|high|xhigh|max|swarm). Which levels apply depends on the model. The swarm rung [Beta] appends \"Use swarms to get things done in parallel.\" to each message you send. Root reasoning is configurable via [agents] swarm_root_effort (default low).\n\nAlso: {effort_keys} to cycle."
            }
            "fast" if other_providers => {
                "/fast\nShow whether fast mode is enabled, plus the saved default.\n\n/fast on\nEnable fast mode (service_tier = priority) for the current session.\n\n/fast ultra\nEnable OpenAI Ultrafast (service_tier = ultrafast) on models that support it, such as GPT-6 Astra.\n\n/fast off\nDisable fast mode for the current session.\n\nAlt+Up / Alt+Down cycle Standard -> Fast -> Ultrafast (configure speed_increase / speed_decrease).\n\n/fast status\nShow current fast-mode status.\n\n/fast default on\nSave fast mode as the default on startup.\n\n/fast default off\nSave fast mode as the default off on startup.\n\n/fast default status\nShow the saved fast-mode default."
            }
            "fast" => {
                "/fast\nShow whether fast mode is enabled, plus the saved default.\n\n/fast on\nEnable fast mode (service_tier = priority) for the current session.\n\n/fast off\nDisable fast mode for the current session.\n\n/fast status\nShow current fast-mode status.\n\n/fast default on\nSave fast mode as the default on startup.\n\n/fast default off\nSave fast mode as the default off on startup.\n\n/fast default status\nShow the saved fast-mode default."
            }
            "memory" => "/memory [on|off|status]\nToggle memory features for this session.",
            "log" => {
                "/log mark [note]\nWrite a distinctive RAYU_LOG_MARK line to ~/.rayu/logs/rayu-YYYY-MM-DD.log with the current session, provider, model, working directory, and optional note. Use this to mark a spot for agents to inspect later."
            }
            "goals" => {
                "/goals\nOpen the goals overview in the side panel.\n\n/goals resume\nResume the most relevant active goal for this session/project.\n\n/goals show <id>\nOpen a specific goal in the side panel."
            }
            "overnight" => {
                "/overnight <hours>[h|m] [mission]\nStart one overnight coordinator with a target wake/report time. The coordinator prioritizes verifiable, low-risk work, maintains structured logs, updates review notes, and generates a review HTML page.\n\n/overnight status\nShow the latest overnight run status.\n\n/overnight log\nShow recent overnight events.\n\n/overnight review\nOpen the generated review page.\n\n/overnight cancel\nRequest cancellation after the current coordinator turn reaches a safe boundary."
            }
            "voice" => {
                "/voice\nBuilt-in voice input, like RayuCode Desktop. Run /voice or press Ctrl+Space to start recording, press again to send. On terminals that report key releases, hold Ctrl+Space and let go to send. Esc cancels.\n\nThe live transcript and a level meter show in the status line. The final text is sent to the agent wrapped in <transcription> tags, and anything already typed in the composer stays there.\n\nSetup:\n  Nari API key  NARI_API_KEY or ~/.config/rayucode/nari.env\n  microphone    auto-detects pw-record, parecord, arecord, rec, or ffmpeg\n\nConfigure in ~/.rayu/config.toml:\n  [keybindings] voice_input = \"ctrl+space\"\n  [dictation]   recorder = \"<command printing raw s16le mono 16 kHz>\"\n                vocabulary = [\"names\", \"terms\"]"
            }
            "dictate" | "dictation" => {
                "/dictate\nRun the configured external speech-to-text command and inject the transcript into rayu.\n\nConfigure [dictation] in ~/.rayu/config.toml:\n  command       shell command that prints transcript to stdout,\n                for example ~/.local/bin/my-whisper-script --grammar-target code\n  mode          insert|append|replace|send\n  key           optional hotkey (for example alt+;)\n  timeout_secs  max wait time"
            }
            "poke" => {
                "/poke [on|off|status]\nPoke the model to resume when it has stopped with incomplete todos.\n\n\
                Auto-poke now starts enabled by default, and Ctrl+P toggles it on/off.\n\
                Set auto_poke = false under [features] in ~/.rayu/config.toml to start with it disabled.\n\
                /poke or /poke on arms auto-poke and immediately pokes if work remains.\n\
                /poke off disarms auto-poke and clears any queued poke follow-ups.\n\
                /poke status shows whether auto-poke is currently armed.\n\
                Explicit todo waiting_on pauses only those todos while their background tasks run, uses no retry budget, and wakes on completion.\n\
                If a turn is currently running, the poke is queued and sent right after that turn finishes.\n\
                Injects a reminder with the number of incomplete todos and prompts the model to either\n\
                finish the work, update the todo list to reflect what is done, or ask for user input if genuinely blocked."
            }
            "transfer" => {
                "/transfer\nCompact the current session into a summary-only handoff, copy the current todo list to a fresh session, and open that transferred session in a new window.\n\nIf a turn is currently running, rayu first soft-pauses the current session at the next safe point, then performs the transfer."
            }
            "plan" => {
                "/plan [goal]\nDraft a plan without implementing anything. The model inspects the repo, then presents a structured plan (Goal, Scope, Approach, Validation, Open questions) as a dedicated plan card in the conversation.\n\nNothing is edited: it stops after presenting the plan. Once you approve, it converts the plan into a todo list and starts the work.\n\n/plan with no goal plans the task currently in focus."
            }
            "improve" => {
                "/improve [focus]\nStart an autonomous repo-improvement loop. The model inspects the project, writes a ranked todo list, implements the highest-leverage safe improvements, validates them, then keeps going until further work has diminishing returns.\n\n/improve plan [focus]\nGenerate a ranked improve todo list only, without editing files.\n\n/improve resume\nResume the last saved improve mode for this session using the current improve todos.\n\n/improve status\nShow the inferred status of the current improve run and todo batch.\n\n/improve stop\nAsk the model to stop after the next safe point, update todos, and summarize remaining work."
            }
            "refactor" => {
                "/refactor [focus]\nStart a refactor loop aimed at moving the repo toward a practical 10/10. The main agent inspects the project, writes a ranked refactor todo list, implements the best safe refactors itself, validates each batch, and asks one independent read-only subagent to review each meaningful batch before continuing.\n\n/refactor plan [focus]\nGenerate a ranked refactor todo list only, without editing files.\n\n/refactor resume\nResume the last saved refactor mode for this session using the current refactor todos.\n\n/refactor status\nShow the inferred status of the current refactor run and todo batch.\n\n/refactor stop\nAsk the model to stop after the next safe point, update todos, and summarize remaining work."
            }
            "reload" => {
                "/reload\nReload into the newest available binary if one is ready. This is fast and does not rebuild."
            }
            "restart" => {
                "/restart\nRestart rayu with the current binary. Session is preserved.\nUseful after config changes, MCP server updates, or env var changes."
            }
            "rebuild" => {
                "/rebuild\nRun git pull --ff-only, cargo build --release, and release tests in the background. rayu stays usable and reloads automatically when the build is ready."
            }
            "selfdev" => {
                "/selfdev\nSpawn a new self-dev rayu session in a separate terminal.\n\n/selfdev <prompt>\nSpawn a new self-dev session and auto-deliver the prompt to it.\n\n/selfdev status\nShow current self-dev/build status."
            }
            "fork" | "split" => {
                "/fork\nFork the current session into a new terminal pane or window. Clones the full conversation history so both sessions continue from the same point. Inside tmux, rayu automatically opens a right-side pane.\n\n/fork <prompt>\nFork the session and start the new pane/window by answering the prompt. The original session keeps working uninterrupted.\n\n/split\nAlias for /fork."
            }
            "resume" | "sessions" => {
                "/resume\nOpen the interactive session picker. Browse and search all sessions, preview conversation history, and resume the highlighted session. By default, Enter resumes in the current terminal and Ctrl+Enter opens a new terminal; keybindings.session_picker_enter can swap those actions.{resume_shortcut}\n\nPress Esc to return to your current session."
            }
            "info" => "/info\nShow session metadata and token usage.",
            "context" => {
                "/context\nShow what fills the context of this chat: messages, files the AI has read, tools, skills, instructions. The size is what the provider counted for the last request. A ~ in front means that it is an estimate, because no request has been counted yet. ◆ marks where Rayu compacts by itself.\n\n/context all\nThe same with every file, tool and skill on its own line.\n\n/context summary\nRead what the AI still knows of the messages that were compacted.\n\n/context debug\nThe state of this window and its session, for support: model, queue, todos and side panel."
            }
            "usage" if other_providers => {
                "/usage [provider]\nFetch and display usage limits for connected providers. Pass a provider (claude, openai, copilot, cursor, gemini, ...) to show a card for just that provider. This command only reports real connected-provider usage windows and reset times."
            }
            "usage" => "/usage\nFetch and display usage limits for your connected Rayu account.",
            "rayu" => {
                "/auth\nShow the active Rayu auth status (RayuCode Auth or API key), plan, and remaining credits.\n\n/auth doctor\nDiagnose Rayu authentication state and endpoints.\n\n/logout\nSign out of Rayu and return to the sign-in screen to choose RayuCode Auth or a Rayu API key."
            }
            "version" => "/version\nShow rayu version/build details.",
            "changelog" => "/changelog\nShow recent changes embedded in this build.",
            "notifications" | "announcements" => {
                "/notifications\nOpen active system announcements from RayuCode (alias: /announcements).\n\nUse n/p or ←/→ to switch announcements, j/k or scroll to read, o/Enter to open a link, r to refresh, and Esc/q to close."
            }
            "quit" => "/quit\nExit rayu.",
            "config" => {
                "/config\nShow active configuration.\n\n/config init\nCreate default config file.\n\n/config edit\nOpen config in $EDITOR."
            }
            "alignment" => {
                "/alignment\nShow the current alignment and the saved default.\n\n/alignment centered\nSave centered alignment as the default and apply it immediately.\n\n/alignment left\nSave left-aligned mode as the default and apply it immediately.\n\nPress Alt+C anytime to toggle alignment just for the current session."
            }
            "compact-notifications" => {
                "/compact-notifications\nShow whether swarm/file-activity notifications are compact.\n\n/compact-notifications on\nCollapse file-activity notifications to a single line (path · summary), dropping the intent and diff preview.\n\n/compact-notifications off\nRestore the full multi-line notification cards."
            }
            "show-agentgrep-output" => {
                "/show-agentgrep-output\nShow whether full agentgrep search output renders inline in the transcript.\n\n/show-agentgrep-output on\nRender the full agentgrep search results inline beneath each agentgrep call instead of just the one-line summary.\n\n/show-agentgrep-output off\nShow only the compact one-line agentgrep summary."
            }
            "latex" => {
                "/latex\nShow the current LaTeX math rendering mode.\n\n/latex status\nShow the current mode.\n\n/latex on|off\nEnable image rendering or disable it in favor of Unicode text.\n\n/latex none|unicode|image\nnone keeps the raw $...$ source. unicode converts supported notation to terminal-friendly text math. image typesets each formula to a PNG and shows it with the terminal image protocol (needs latex+dvipng or pdflatex+pdftocairo installed).\n\nAliases: raw for none, text/terminal for unicode, png/images for image. The choice is saved to config.toml and applies to the session immediately. RAYU_LATEX_RENDERING overrides it when set."
            }
            "tool-call-details" => {
                "/tool-call-details\nShow whether the dimmed technical detail (command, path, args) renders next to the model-provided intent on tool rows.\n\n/tool-call-details on\nShow the technical detail after the intent, e.g. `bash · Run tests · $ cargo test`.\n\n/tool-call-details off\nShow only the intent on tool rows that have one. Rows without an intent still show the technical detail, and error summaries always render."
            }
            "auth" | "login" if other_providers => {
                "/auth\nShow authentication status for all providers.\n\n/login\nInteractive provider selection - pick a provider to log into.\n\n/login <provider>\nStart login flow directly for any provider shown by /login or the /login completions.\n\nUse /login rayu to sign in to your Rayu account in the browser and connect Rayu hosted models with a live catalog. No API key is pasted into the terminal."
            }
            "auth" => {
                "/auth\nShow active Rayu authentication status (RayuCode Auth or API key), plan, and remaining credits.\n\n/auth doctor\nInspect Rayu credentials, endpoints, and validation state.\n\n/logout\nSign out and return to the Rayu sign-in screen."
            }
            "logout" if other_providers => {
                "/logout\nChoose a provider to log out of.\n\n/logout <provider>\nClear stored credentials for that provider.\n\n/logout all\nClear stored credentials for all providers."
            }
            "logout" => {
                "/logout\nSign out of Rayu (clears local session and saved API key) and return directly to the first-launch sign-in screen to choose RayuCode Auth or a Rayu API key."
            }
            "reset" if other_providers => {
                "/reset  or  /reset usage limits openai\nCheck available banked OpenAI resets without spending one. Repeating this command shows the same pending confirmation.\n\n/reset usage limits openai confirm\nSpend the reviewed reset. This cannot be undone. On an uncertain error, confirm again to retry the same request safely.\n\n/reset usage limits openai cancel\nClear the pending confirmation. An already submitted reset cannot be cancelled."
            }
            "save" => {
                "/save\nBookmark the current session for the Saved filter in /resume. Recently used bookmarks also appear at the top of All for 7 days after their last resume-menu selection.\n\n/save <label>\nBookmark with a custom label for easy identification.\n\nSaved sessions remain in the Saved filter even after their temporary top placement in All expires."
            }
            "rename" => {
                "/rename <session name>\nSet a custom display title for the current session. This updates the window title and /resume display.\n\n/rename --clear\nClear the custom name and return to the generated session title."
            }
            "unsave" => "/unsave\nRemove the bookmark from the current session.",
            "client-reload" if self.is_remote => {
                "/client-reload\nForce client binary reload in remote mode."
            }
            "server-reload" if self.is_remote => {
                "/server-reload\nForce server binary reload in remote mode."
            }
            "continue" | "resumeall" | "resume-all" if self.is_remote => {
                "/continue\nContinue every interrupted live session that would auto-resume on a reload.\n\nThe server walks all currently-live sessions and, for each idle one that still owes the model a reply (a turn that errored or was interrupted mid-generation), injects the standard \"continue where you left off\" reminder so it picks back up. Sessions that are busy, fresh, or already complete are left untouched.\n\nAlias: /resumeall."
            }
            _ => return None,
        };
        let help = help.replace(
            "{effort_keys}",
            &crate::tui::keybind::effort_switch_keys_label(),
        );
        let resume_shortcut = match crate::tui::keybind::load_open_resume_key().label {
            Some(label) => format!(" You can also press {label} to open it directly."),
            None => String::new(),
        };
        let help = help.replace("{resume_shortcut}", &resume_shortcut);
        // Mac keyboards have no "Alt" key; show the ⌥ keycap instead.
        let help = help.replace(
            "Alt+",
            &format!("{}+", rayucode_tui_core::keybind::alt_label()),
        );
        Some(help)
    }
}
