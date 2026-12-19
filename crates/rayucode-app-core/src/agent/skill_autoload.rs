//! Engine-side skill auto-activation and synchronous context hooks.
//!
//! Both run at the start of an interactive user turn, after the user message
//! is in the transcript and before the model is called. Everything they add
//! is a transcript `<system-reminder>`, never a system-prompt change, so the
//! provider's cached prefix stays byte-stable across turns.
//!
//! Only interactive paths call in (`rayu run` and streaming chat turns).
//! Swarm workers, ambient cycles, and overnight runs use `run_once_capture`,
//! which deliberately skips this: their coordinator already scoped the task.

use super::*;
use crate::config::SkillAutoActivateMode;
use crate::skill::auto_activate::{AutoActivateThresholds, select_skill};

/// Transcript markers. Restored sessions scan for these so a skill is never
/// injected twice and the session bootstrap is not repeated.
pub(super) const AUTO_ACTIVATED_SKILL_MARKER: &str = "Auto-activated skill: ";
pub(super) const SUGGESTED_SKILL_MARKER: &str = "Suggested skill: ";
pub(super) const SESSION_CONTEXT_MARKER: &str = "# Session start context (hook)";
const TURN_CONTEXT_MARKER: &str = "# Turn context (hook)";

impl Agent {
    /// Whether this session is a child (swarm worker, overnight child, ...).
    fn is_child_session(&self) -> bool {
        self.session.parent_id.is_some()
    }

    /// Run the per-turn engine context steps for an interactive user turn.
    /// `continues_turn` is true for reminder-only continuation turns, which
    /// never trigger matching or turn-context hooks.
    pub(crate) async fn prepare_interactive_turn_context(
        &mut self,
        user_message: &str,
        continues_turn: bool,
    ) {
        if crate::telegram_remote::is_remote(self.session_id()) {
            return;
        }
        self.inject_session_start_context().await;
        if continues_turn {
            return;
        }
        self.inject_turn_start_context(user_message).await;
        if self.maybe_inject_builtin_claude_setup(user_message) {
            return;
        }
        self.maybe_auto_activate_skill(user_message);
    }

    /// Inject the built-in `/claude-code` or `/claude-desktop` AI setup playbook
    /// when the user explicitly invokes either command. Runs regardless of
    /// `[skills] auto_activate` and never fires on ordinary chat or escaped
    /// `" /claude-code"` messages.
    fn maybe_inject_builtin_claude_setup(&mut self, user_message: &str) -> bool {
        let Some(cmd) = crate::claude_setup::parse_builtin_claude_command(user_message) else {
            return false;
        };
        let reminder = crate::claude_setup::build_setup_reminder(&cmd);
        self.push_engine_reminder(reminder);
        true
    }

    /// Mark skills/bootstrap already present in the transcript (restored
    /// sessions start with empty in-memory sets).
    fn seed_skill_autoload_state_from_transcript(&mut self) {
        let start = self
            .skill_autoload_scan_index
            .min(self.session.messages.len());
        for message in &self.session.messages[start..] {
            for block in &message.content {
                let ContentBlock::Text { text, .. } = block else {
                    continue;
                };
                if text.contains(SESSION_CONTEXT_MARKER)
                    && self.session_context_injected_at.is_none()
                {
                    self.session_context_injected_at = Some(self.compaction_generation());
                }
                for marker in [AUTO_ACTIVATED_SKILL_MARKER, SUGGESTED_SKILL_MARKER] {
                    for line in text.lines() {
                        if let Some(name) = line
                            .strip_prefix(marker)
                            .and_then(|rest| rest.trim_matches('`').split('`').next())
                            .map(str::trim)
                            .filter(|name| !name.is_empty())
                        {
                            self.auto_activated_skills.insert(name.to_string());
                        }
                    }
                }
            }
        }
        self.skill_autoload_scan_index = self.session.messages.len();
    }

    /// Bumps each time the transcript is compacted, so the bootstrap can be
    /// re-injected after the summary replaced the message that carried it.
    pub(super) fn compaction_generation(&self) -> usize {
        self.session
            .compaction
            .as_ref()
            .map(|state| state.compacted_count)
            .unwrap_or(0)
    }

    /// Run `session_start_context` hooks once per session, and again after a
    /// compaction (mirrors Claude Code's `startup|clear|compact` matcher).
    async fn inject_session_start_context(&mut self) {
        if !crate::hooks::hook_configured("session_start_context") || self.is_child_session() {
            return;
        }
        self.seed_skill_autoload_state_from_transcript();
        let generation = self.compaction_generation();
        let source = match self.session_context_injected_at {
            Some(at) if at == generation => return,
            Some(_) => "compact",
            None if self
                .session
                .messages
                .iter()
                .filter(|message| message.role == Role::User)
                .count()
                > 1 =>
            {
                "resume"
            }
            None => "create",
        };
        let mut event = crate::hooks::HookEvent::new("session_start_context")
            .session_id(self.session.id.clone())
            .field("SOURCE", source)
            .field("MODEL", self.provider_model());
        if let Some(cwd) = self.working_dir() {
            event = event.cwd(cwd);
        }
        // Mark first: a hook that prints nothing must not rerun every turn.
        self.session_context_injected_at = Some(generation);
        let Some(context) = crate::hooks::run_context_hooks(&event, "").await else {
            return;
        };
        logging::info(&format!(
            "Injecting session_start_context ({source}, {} chars) session={}",
            context.len(),
            self.session.id
        ));
        self.push_engine_reminder(format!("{SESSION_CONTEXT_MARKER}\n\n{context}"));
    }

    /// Run `turn_start_context` hooks with the user message on stdin.
    async fn inject_turn_start_context(&mut self, user_message: &str) {
        if !crate::hooks::hook_configured("turn_start_context") {
            return;
        }
        let mut event = crate::hooks::HookEvent::new("turn_start_context")
            .session_id(self.session.id.clone())
            .field("MODEL", self.provider_model())
            .field("SOURCE", "chat");
        if let Some(cwd) = self.working_dir() {
            event = event.cwd(cwd);
        }
        if let Some(context) = crate::hooks::run_context_hooks(&event, user_message).await {
            self.push_engine_reminder(format!("{TURN_CONTEXT_MARKER}\n\n{context}"));
        }
    }

    /// Match the user message against installed skills and, per
    /// `[skills] auto_activate`, activate or suggest the single clear winner.
    pub(crate) fn maybe_auto_activate_skill(&mut self, user_message: &str) {
        let config = &crate::config::config().skills;
        let mode = config.auto_activate;
        if mode == SkillAutoActivateMode::Off
            || (self.is_child_session() && !config.auto_activate_workers)
            // An explicit `/skill` (or a client-selected skill) always wins.
            || self.active_skill.is_some()
            || self.session.system_prompt.is_some()
        {
            return;
        }
        let thresholds = AutoActivateThresholds {
            min_score: config.auto_activate_min_score,
            margin: config.auto_activate_margin.max(1.0),
        };
        self.seed_skill_autoload_state_from_transcript();
        let skills = self.current_skills_snapshot();
        let Some(matched) = select_skill(user_message, skills.list(), thresholds) else {
            return;
        };
        if self.auto_activated_skills.contains(&matched.name) {
            return;
        }
        let Some(skill) = skills.get(&matched.name) else {
            return;
        };
        logging::info(&format!(
            "Skill auto-activation mode={mode:?} skill={} score={:.2} runner_up={:?} session={}",
            matched.name, matched.score, matched.runner_up, self.session.id
        ));
        let text = match mode {
            SkillAutoActivateMode::On => format!(
                "{AUTO_ACTIVATED_SKILL_MARKER}`{}` (matched the user's request; follow it \
                 where it applies, and ignore it if it clearly does not fit)\n\n# Active Skill\n\n{}",
                skill.name,
                skill.get_prompt().trim()
            ),
            SkillAutoActivateMode::Suggest => format!(
                "{SUGGESTED_SKILL_MARKER}`{}` matches this request: {}\nIf it fits, load it with \
                 `skill_manage` (action `load`, name `{}`) and follow it before acting.",
                skill.name,
                skill
                    .description
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" "),
                skill.name
            ),
            SkillAutoActivateMode::Off => return,
        };
        self.auto_activated_skills.insert(matched.name);
        self.push_engine_reminder(text);
    }

    /// Append a system-display reminder to the transcript and persist it.
    fn push_engine_reminder(&mut self, body: String) {
        self.add_message_with_display_role(
            Role::User,
            vec![ContentBlock::Text {
                text: format!("<system-reminder>\n{}\n</system-reminder>", body.trim()),
                cache_control: None,
            }],
            Some(crate::session::StoredDisplayRole::System),
        );
        self.skill_autoload_scan_index = self.session.messages.len();
        self.persist_session_best_effort("engine turn context");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;

    #[derive(Clone)]
    struct DummyProvider;

    #[async_trait]
    impl Provider for DummyProvider {
        async fn complete(
            &self,
            _: &[Message],
            _: &[ToolDefinition],
            _: &str,
            _: Option<&str>,
        ) -> Result<crate::provider::EventStream> {
            anyhow::bail!("not used")
        }
        fn name(&self) -> &str {
            "test"
        }
        fn model(&self) -> String {
            "test-model".into()
        }
        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(Self)
        }
    }

    fn injected_claude_playbooks(agent: &Agent) -> Vec<String> {
        agent
            .session
            .messages
            .iter()
            .flat_map(|msg| msg.content.iter())
            .filter_map(|block| match block {
                ContentBlock::Text { text, .. }
                    if text.contains(crate::claude_setup::CLAUDE_SETUP_PLAYBOOK_MARKER) =>
                {
                    Some(text.clone())
                }
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn claude_code_and_claude_desktop_commands_inject_separate_playbooks() {
        let mut agent = Agent::new(Arc::new(DummyProvider), Registry::empty());
        agent
            .prepare_interactive_turn_context("/claude-code", false)
            .await;
        let texts = injected_claude_playbooks(&agent);
        assert_eq!(texts.len(), 1);
        assert!(texts[0].contains("`/claude-code`"));
        assert!(texts[0].contains("~/.claude/settings.json"));
        assert!(texts[0].contains("~/.claude.json"));

        let mut desktop_agent = Agent::new(Arc::new(DummyProvider), Registry::empty());
        desktop_agent
            .prepare_interactive_turn_context("/claude-desktop restore", false)
            .await;
        let desktop_texts = injected_claude_playbooks(&desktop_agent);
        assert_eq!(desktop_texts.len(), 1);
        assert!(desktop_texts[0].contains("`/claude-desktop`"));
        assert!(desktop_texts[0].contains("restore"));
    }

    #[tokio::test]
    async fn escaped_and_continuation_turns_never_inject_claude_setup_playbook() {
        let mut agent = Agent::new(Arc::new(DummyProvider), Registry::empty());
        agent
            .prepare_interactive_turn_context(" /claude-code", false)
            .await;
        agent
            .prepare_interactive_turn_context("/claude-code", true)
            .await;
        assert!(injected_claude_playbooks(&agent).is_empty());
    }
}
