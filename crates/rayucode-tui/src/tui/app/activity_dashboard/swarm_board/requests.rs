//! What the board asks of the server, and what comes back.

use super::super::DashboardInlineAction;
use super::crew::main_agent;
use super::needs::NeedKind;
use super::plan_key;
use crate::protocol::{PermissionDecision, SwarmPlanProposal};
use crate::tui::app::App;
use crate::tui::app::activity_dashboard::DashboardRemoteAction;
use crate::tui::app::permission_dialog::{PendingPermissionPrompt, PermissionDialog};
use crate::tui::backend::RemoteConnection;
use std::time::{Duration, Instant};

/// Nobody can read a question faster than this. When one takes the place of
/// another, the key was meant for the one before.
const READ_FIRST: Duration = Duration::from_millis(500);
/// A key that is held down repeats faster than this.
const KEY_REPEAT: Duration = Duration::from_millis(150);

/// Queued by a key, sent by the loop that owns the connection.
#[derive(Debug, Clone)]
pub(crate) enum BoardRequest {
    AnswerPermission {
        prompt: Box<PendingPermissionPrompt>,
        decision: PermissionDecision,
    },
    AnswerPlan {
        plan: Box<SwarmPlanProposal>,
        name: String,
        accept: bool,
    },
    /// Let an agent without a task in the plan try again.
    TryAgain { agent: String, name: String },
}

impl PartialEq for BoardRequest {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::AnswerPermission { prompt, decision },
                Self::AnswerPermission {
                    prompt: other,
                    decision: answer,
                },
            ) => prompt.request_id == other.request_id && decision == answer,
            (
                Self::AnswerPlan { plan, accept, .. },
                Self::AnswerPlan {
                    plan: other,
                    accept: answer,
                    ..
                },
            ) => plan == other && accept == answer,
            (Self::TryAgain { agent, .. }, Self::TryAgain { agent: other, .. }) => agent == other,
            _ => false,
        }
    }
}

impl Eq for BoardRequest {}

impl App {
    fn ask_server(&mut self, request: BoardRequest) {
        self.activity_dashboard
            .pending_actions
            .push_back(DashboardRemoteAction::Board(request));
    }

    pub(super) fn board_notice(&mut self, text: impl Into<String>) {
        let dashboard = &mut self.activity_dashboard;
        dashboard.status_banner = Some(text.into());
        // It is said now, even if it was said before.
        super::view::lock(&dashboard.board.frame).notice = None;
    }

    /// Whether the user has seen this question, so that a key can be about it.
    fn has_read(&self, need: &NeedKind) -> bool {
        let state = &self.activity_dashboard.board;
        let chosen = state.marked.as_ref() == Some(need);
        let shown = super::view::lock(&state.frame).marked.clone();
        chosen || shown.is_some_and(|(shown, at)| shown == *need && at.elapsed() >= READ_FIRST)
    }

    /// Answer the marked question. Returns what to say if that is not possible.
    pub(super) fn answer_marked_need(
        &mut self,
        decision: PermissionDecision,
    ) -> Result<(), &'static str> {
        let now = Instant::now();
        let last_key = self.activity_dashboard.board.answer_key_at.replace(now);
        let held_down = last_key.is_some_and(|last| now.duration_since(last) < KEY_REPEAT);
        let board = self.board();
        let Some(need) = board.needs.get(board.marked) else {
            return Err("Nothing waits for an answer");
        };
        if held_down || !self.has_read(&need.kind) {
            return Ok(());
        }
        let name = need.line.who.clone();
        match &need.kind {
            NeedKind::Permission(request_id) => {
                let mut prompts = self.permission_prompts();
                let Some(prompt) = prompts.find(|p| p.request_id == *request_id).cloned() else {
                    return Ok(());
                };
                drop(prompts);
                self.keep_permission_prompts(|p| p.request_id != prompt.request_id);
                let words = match decision {
                    PermissionDecision::Allow => "Allowed once",
                    PermissionDecision::AllowAlways => "Allowed for this session",
                    PermissionDecision::Deny => "Denied",
                };
                self.board_notice(format!("{words}: {name}"));
                self.ask_server(BoardRequest::AnswerPermission {
                    prompt: Box::new(prompt),
                    decision,
                });
            }
            NeedKind::Plan(proposer) => {
                let accept = match decision {
                    PermissionDecision::Allow => true,
                    PermissionDecision::Deny => false,
                    PermissionDecision::AllowAlways => {
                        return Err("y accepts this plan, n rejects it");
                    }
                };
                let plans = self.open_plans();
                let plan = plans
                    .into_iter()
                    .find(|p| p.proposer.session_id == *proposer);
                let Some(plan) = plan else {
                    return Ok(());
                };
                let state = &mut self.activity_dashboard.board;
                state.answered_plans.insert(plan_key(&plan));
                self.ask_server(BoardRequest::AnswerPlan {
                    plan: Box::new(plan),
                    name,
                    accept,
                });
            }
            NeedKind::Trouble(_) => return Err("r lets it try again, x ends it"),
        }
        self.activity_dashboard.board.scroll = 0;
        Ok(())
    }

    /// The main agent of this team. The server takes answers to plans, retries and
    /// stops only from it, and this chat may be with one of its agents.
    pub(in crate::tui::app::activity_dashboard) fn team_session_id(&self) -> String {
        let here = self.current_activity_session_id();
        let main = main_agent(self.board_members().0, &here).map(str::to_string);
        main.unwrap_or(here)
    }

    /// The server refused an answer. A question that is still open comes back.
    pub(in crate::tui::app) fn board_answer_failed(&mut self, id: u64, message: &str) -> bool {
        let dashboard = &mut self.activity_dashboard;
        if let Some(plan) = dashboard.board.plan_answers.remove(&id) {
            dashboard.board.answered_plans.remove(&plan);
            dashboard.pending_control_ids.remove(&id);
            dashboard.pending_control_done_notices.remove(&id);
            self.board_notice(format!("Not answered: {message}"));
            return true;
        }
        let Some(prompt) = dashboard.board.answers.remove(&id) else {
            return false;
        };
        let over = [
            "Unknown or closed permission request",
            "Permission request was cancelled",
            "Permission request belongs to another session",
        ];
        if over.iter().any(|over| message.contains(over)) {
            self.board_notice("That question was over already");
        } else {
            self.board_notice(format!("Not answered: {message}"));
            self.put_question_back(prompt);
        }
        true
    }

    fn put_question_back(&mut self, prompt: PendingPermissionPrompt) {
        match &mut self.permission_dialog {
            Some(dialog) => dialog.enqueue(prompt),
            None => self.permission_dialog = Some(PermissionDialog::new(prompt)),
        }
    }

    /// Let an agent that failed or got stuck go on.
    pub(super) fn try_again(&mut self, agent: &str, name: String) {
        self.board_notice(format!("{name} tries again"));
        let stuck_task = self.swarm_plan_items.iter().find(|item| {
            item.assigned_to.as_deref() == Some(agent)
                && matches!(item.status.as_str(), "failed" | "blocked" | "error")
        });
        if let Some(task_id) = stuck_task.map(|task| task.id.clone()) {
            let action = DashboardRemoteAction::CommTaskControlRetry {
                session_id: self.team_session_id(),
                task_id,
            };
            self.activity_dashboard.pending_actions.push_back(action);
        } else {
            self.ask_server(BoardRequest::TryAgain {
                agent: agent.to_string(),
                name,
            });
        }
    }

    /// Open the chat with an agent in this window.
    pub(super) fn open_chat_of(&mut self, agent: String, name: String) {
        let here = self.current_activity_session_id();
        if agent == here {
            self.close_activity_dashboard();
            return;
        }
        // This window answers for all agents while it shows this chat. It cannot
        // from another one, and the server then says no.
        let open = self.permission_prompts().count();
        if open > 0 {
            self.activity_dashboard.inline_action = Some(DashboardInlineAction::ConfirmOpenChat {
                session_id: agent,
                label: name,
                questions: open,
            });
            return;
        }
        self.switch_to_chat(agent);
    }

    pub(in crate::tui::app::activity_dashboard) fn switch_to_chat(&mut self, agent: String) {
        let here = self.current_activity_session_id();
        self.push_session_return_target(here);
        self.close_activity_dashboard();
        let action = DashboardRemoteAction::SwitchSession {
            target_session_id: agent,
            allow_takeover: false,
        };
        self.activity_dashboard.pending_actions.push_back(action);
    }
}

/// Send what a key asked for.
pub(in crate::tui::app) async fn send(
    app: &mut App,
    remote: &mut RemoteConnection,
    request: BoardRequest,
) {
    let team = app.team_session_id();
    match request {
        BoardRequest::AnswerPermission { prompt, decision } => {
            let sent = remote
                .send_permission_response(&prompt.session_id, &prompt.request_id, decision)
                .await;
            match sent {
                Ok(id) => {
                    app.activity_dashboard.board.answers.insert(id, *prompt);
                }
                Err(error) => {
                    app.board_notice(format!("Not answered: {error}"));
                    app.put_question_back(*prompt);
                }
            }
        }
        BoardRequest::AnswerPlan { plan, name, accept } => {
            let proposer = &plan.proposer.session_id;
            match remote.answer_plan(&team, proposer, accept).await {
                Ok(id) => {
                    let answers = &mut app.activity_dashboard.board.plan_answers;
                    answers.insert(id, plan_key(&plan));
                    let done = if accept { "Accepted" } else { "Rejected" };
                    app.expect_answer(id, format!("{done} the plan of {name}"));
                }
                Err(error) => {
                    app.board_notice(format!("Not answered: {error}"));
                    let answered = &mut app.activity_dashboard.board.answered_plans;
                    answered.remove(&plan_key(&plan));
                }
            }
        }
        BoardRequest::TryAgain { agent, name } => {
            match remote.let_agent_try_again(&team, &agent).await {
                Ok(id) => app.expect_answer(id, format!("{name} tries again")),
                Err(error) => app.board_notice(format!("{name} could not try again: {error}")),
            }
        }
    }
}

impl App {
    /// Say `notice` as soon as the server has done what request `id` asked.
    fn expect_answer(&mut self, id: u64, notice: String) {
        let dashboard = &mut self.activity_dashboard;
        dashboard.pending_control_ids.insert(id);
        dashboard.pending_control_done_notices.insert(id, notice);
    }
}
