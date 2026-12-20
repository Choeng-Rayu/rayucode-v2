use anyhow::{Context, Result, anyhow, bail, ensure};
use async_trait::async_trait;
use rayucode_tool_types::questions::{Question, QuestionOption, QuestionResponse};
use serde_json::{Value, json};

use super::{Tool, ToolContext, ToolExecutionMode, ToolOutput, ask_user_question, permission_gate};
use crate::protocol::PermissionMode;

pub(crate) const EXIT_PLAN_MODE: &str = "exit_plan_mode";
pub(crate) const PLAN_APPROVAL_HEADER: &str = "Plan Approval";

struct ModeChoice {
    mode: PermissionMode,
    label: &'static str,
    description: &'static str,
}

const DEFAULT_MODE_CHOICES: [ModeChoice; 4] = [
    ModeChoice {
        mode: PermissionMode::Orchestrator,
        label: "Approve & Orchestrate (Swarm)",
        description: "Approve plan, enter Orchestrator Mode, and force swarm worker delegation.",
    },
    ModeChoice {
        mode: PermissionMode::FullManage,
        label: "Approve & Full Manage",
        description: "Approve plan and execute edits and commands directly without prompts.",
    },
    ModeChoice {
        mode: PermissionMode::AcceptEdits,
        label: "Approve & Auto-edit",
        description: "Approve plan, auto-apply file edits, and prompt before shell commands.",
    },
    ModeChoice {
        mode: PermissionMode::Default,
        label: "Approve & Ask",
        description: "Approve plan and ask for approval before each file edit and command.",
    },
];

pub(super) struct ExitPlanModeTool;

pub(crate) fn definition() -> crate::message::ToolDefinition {
    ExitPlanModeTool.to_definition()
}

fn parse_recommended_mode(raw: Option<&str>) -> Option<PermissionMode> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    let parsed = super::permission_modes::parse_lenient(raw)?;
    (parsed != PermissionMode::Plan).then_some(parsed)
}

fn ordered_choices(recommended: Option<PermissionMode>) -> Vec<&'static ModeChoice> {
    let mut choices: Vec<&'static ModeChoice> = DEFAULT_MODE_CHOICES.iter().collect();
    if let Some(target) = recommended
        && let Some(pos) = choices.iter().position(|choice| choice.mode == target)
    {
        let preferred = choices.remove(pos);
        choices.insert(0, preferred);
    }
    choices
}

fn handoff_message(mode: PermissionMode, notes: Option<&str>) -> String {
    let base = match mode {
        PermissionMode::Orchestrator => {
            "User approved your plan and switched the session to Orchestrator Mode. \
             Direct file edits remain disabled on this coordinator session (while `bash` is \
             available for commands and verification) — immediately delegate the plan's \
             workstreams to swarm workers using `swarm` (`action: \"spawn\"`), coordinate via \
             `await_members`, and verify the results."
        }
        PermissionMode::FullManage => {
            "User approved your plan and switched the session to Full Manage Mode. \
             Edit and command tools are now enabled without approval prompts. \
             Proceed directly with implementing the approved plan."
        }
        PermissionMode::AcceptEdits => {
            "User approved your plan and switched the session to Auto-edit Mode. \
             File edits apply directly and shell commands will prompt for approval. \
             Proceed with implementing the approved plan."
        }
        PermissionMode::Default => {
            "User approved your plan and switched the session to Ask Mode. \
             File edits and commands are now available with per-action approval prompts. \
             Proceed with implementing the approved plan."
        }
        PermissionMode::Plan => "Plan Mode remains active.",
    };
    match notes.map(str::trim).filter(|n| !n.is_empty()) {
        Some(notes) => format!("{base}\n\nUser notes: {notes}"),
        None => base.to_string(),
    }
}

#[async_trait]
impl Tool for ExitPlanModeTool {
    fn name(&self) -> &str {
        EXIT_PLAN_MODE
    }

    fn model_visible(&self) -> bool {
        // Injected dynamically by `Agent::add_plan_exit_definition` only while
        // the session is in Plan Mode and connected to an interactive client.
        false
    }

    fn description(&self) -> &str {
        "Present your finished Markdown implementation plan to the user for approval and exit Plan Mode. Only call this in Plan Mode once you have explored the codebase, clarified ambiguities, and written a complete, concrete plan. The user can approve and choose the execution mode (Orchestrator/Swarm, Full Manage, Auto-edit, or Ask) or decline with revision feedback to stay in Plan Mode."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "required": ["plan"],
            "additionalProperties": false,
            "properties": {
                "title": {
                    "type": "string",
                    "description": "Optional short heading summarizing the plan."
                },
                "plan": {
                    "type": "string",
                    "description": "Complete Markdown implementation plan for user review."
                },
                "recommended_mode": {
                    "type": "string",
                    "enum": ["orchestrator", "full_manage", "accept_edits", "default"],
                    "description": "Optional execution mode to highlight first as recommended."
                }
            }
        })
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        ensure!(
            ctx.execution_mode == ToolExecutionMode::AgentTurn,
            "exit_plan_mode is only available during an interactive agent turn."
        );
        let current_mode = permission_gate::current_mode(&ctx.session_id);
        if current_mode != Some(PermissionMode::Plan) {
            let active = current_mode
                .map(permission_gate::mode_label)
                .unwrap_or("non-Plan");
            bail!("You are not in Plan Mode (active mode: {active}).");
        }

        let object = input
            .as_object()
            .context("exit_plan_mode input must be a JSON object")?;
        for key in object.keys() {
            ensure!(
                matches!(
                    key.as_str(),
                    "title" | "plan" | "recommended_mode" | "accept_large_output"
                ),
                "Unexpected field: {key}"
            );
        }

        let plan = input
            .get("plan")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .context("plan must be non-empty Markdown text")?;
        let title = input
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let recommended =
            parse_recommended_mode(input.get("recommended_mode").and_then(Value::as_str));

        let choices = ordered_choices(recommended);
        let question_text = match title {
            Some(heading) => format!("{heading} — Approve plan and exit Plan Mode?"),
            None => "Approve plan and exit Plan Mode?".to_string(),
        };
        let options: Vec<QuestionOption> = choices
            .iter()
            .enumerate()
            .map(|(index, choice)| {
                let label = if index == 0 && recommended.is_some() {
                    format!("{} (Recommended)", choice.label)
                } else {
                    choice.label.to_string()
                };
                QuestionOption {
                    label,
                    description: choice.description.to_string(),
                    preview: Some(plan.to_string()),
                }
            })
            .collect();

        let question = Question {
            question: question_text.clone(),
            header: PLAN_APPROVAL_HEADER.to_string(),
            options,
            multi_select: false,
        };

        let response = ask_user_question::ask_questions(&ctx, &[question]).await?;
        let QuestionResponse::Answered { answers } = response else {
            return Ok(ToolOutput::new(
                "Plan was not approved (user declined). Stay in Plan Mode and ask what the user wants to adjust or revise the plan before calling `exit_plan_mode` again.",
            ));
        };

        let answer = answers
            .get(&question_text)
            .ok_or_else(|| anyhow!("Missing answer for plan approval"))?;

        // Custom "Other" feedback means the user wants changes before approving.
        if !answer.custom.is_empty() || answer.selected.is_empty() {
            let mut feedback_parts: Vec<&str> = answer
                .custom
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect();
            if let Some(notes) = answer
                .notes
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                feedback_parts.push(notes);
            }
            let feedback = feedback_parts.join("\n");
            return Ok(ToolOutput::new(format!(
                "Plan was not approved. Stay in Plan Mode and revise the plan based on user feedback: {feedback}"
            )));
        }

        let selected_idx = answer.selected[0];
        let chosen = choices
            .get(selected_idx)
            .ok_or_else(|| anyhow!("Invalid plan approval option index: {selected_idx}"))?;

        permission_gate::transition_mode_from_tool(&ctx.session_id, chosen.mode).await?;

        Ok(
            ToolOutput::new(handoff_message(chosen.mode, answer.notes.as_deref()))
                .with_title(format!(
                    "Plan Approved -> {}",
                    permission_gate::mode_label(chosen.mode)
                ))
                .with_metadata(json!({
                    "approved": true,
                    "mode": chosen.mode.as_str(),
                })),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::ServerEvent;
    use rayucode_tool_types::questions::QuestionAnswer;
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use tokio::sync::mpsc;

    fn ctx(session_id: &str) -> ToolContext {
        ToolContext {
            session_id: session_id.to_string(),
            message_id: "msg-1".to_string(),
            tool_call_id: "call-1".to_string(),
            working_dir: None,
            execution_mode: ToolExecutionMode::AgentTurn,
            stdin_request_tx: None,
            graceful_shutdown_signal: None,
        }
    }

    #[tokio::test]
    async fn rejects_when_not_in_plan_mode() {
        let session = crate::id::new_id("epm-not-plan");
        let (tx, _rx) = mpsc::unbounded_channel();
        let perm = Arc::new(
            permission_gate::PermissionConnection::new_interactive_with_mode(
                tx.clone(),
                PermissionMode::FullManage,
            ),
        );
        let qconn = Arc::new(ask_user_question::QuestionConnection::new(tx));

        let err = permission_gate::scope(
            &session,
            Some(perm),
            ask_user_question::scope(&session, Some(qconn), async {
                ExitPlanModeTool
                    .execute(json!({"plan": "1. Do step A"}), ctx(&session))
                    .await
            }),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("not in Plan Mode"), "{err}");
    }

    #[tokio::test]
    async fn approve_transitions_mode_invalidates_tools_and_emits_event() {
        let session = crate::id::new_id("epm-approve");
        let (tx, mut rx) = mpsc::unbounded_channel();
        let perm = Arc::new(
            permission_gate::PermissionConnection::new_interactive_with_mode(
                tx.clone(),
                PermissionMode::Plan,
            ),
        );
        let qconn = Arc::new(ask_user_question::QuestionConnection::new(tx));

        let runner = {
            let session = session.clone();
            let perm = Arc::clone(&perm);
            let qconn = Arc::clone(&qconn);
            tokio::spawn(async move {
                permission_gate::scope(
                    &session,
                    Some(perm),
                    ask_user_question::scope(&session, Some(qconn), async {
                        ExitPlanModeTool
                            .execute(
                                json!({
                                    "title": "Refactor Auth",
                                    "plan": "## Steps\n1. Update handler",
                                    "recommended_mode": "orchestrator"
                                }),
                                ctx(&session),
                            )
                            .await
                    }),
                )
                .await
            })
        };

        let ServerEvent::QuestionRequest {
            request_id,
            questions,
            ..
        } = rx.recv().await.expect("expected QuestionRequest")
        else {
            panic!("expected QuestionRequest");
        };
        assert_eq!(questions.len(), 1);
        assert_eq!(questions[0].header, PLAN_APPROVAL_HEADER);
        assert!(questions[0].options[0].label.contains("Orchestrate"));
        assert!(questions[0].options[0].label.contains("(Recommended)"));
        assert_eq!(
            questions[0].options[0].preview.as_deref(),
            Some("## Steps\n1. Update handler")
        );

        let mut answers = BTreeMap::new();
        answers.insert(
            questions[0].question.clone(),
            QuestionAnswer {
                selected: vec![0],
                custom: Vec::new(),
                notes: Some("Start with tests".into()),
            },
        );
        qconn
            .respond(
                &session,
                &request_id,
                QuestionResponse::Answered { answers },
            )
            .unwrap();

        let output = runner.await.unwrap().unwrap();
        assert!(output.output.contains("Orchestrator Mode"));
        assert!(output.output.contains("Start with tests"));
        assert_eq!(perm.mode_for(&session), PermissionMode::Orchestrator);

        // Drain QuestionClosed + verify PermissionModeChanged was emitted.
        let mut saw_mode_changed = false;
        while let Ok(ev) = rx.try_recv() {
            if matches!(
                ev,
                ServerEvent::PermissionModeChanged {
                    mode: PermissionMode::Orchestrator,
                    ..
                }
            ) {
                saw_mode_changed = true;
            }
        }
        assert!(saw_mode_changed, "expected PermissionModeChanged event");
    }

    #[tokio::test]
    async fn custom_feedback_or_decline_keeps_plan_mode_active() {
        let session = crate::id::new_id("epm-revise");
        let (tx, mut rx) = mpsc::unbounded_channel();
        let perm = Arc::new(
            permission_gate::PermissionConnection::new_interactive_with_mode(
                tx.clone(),
                PermissionMode::Plan,
            ),
        );
        let qconn = Arc::new(ask_user_question::QuestionConnection::new(tx));

        // 1. Custom feedback keeps Plan Mode active.
        let runner = {
            let session = session.clone();
            let perm = Arc::clone(&perm);
            let qconn = Arc::clone(&qconn);
            tokio::spawn(async move {
                permission_gate::scope(
                    &session,
                    Some(perm),
                    ask_user_question::scope(&session, Some(qconn), async {
                        ExitPlanModeTool
                            .execute(json!({"plan": "Initial plan"}), ctx(&session))
                            .await
                    }),
                )
                .await
            })
        };

        let ServerEvent::QuestionRequest {
            request_id,
            questions,
            ..
        } = rx.recv().await.expect("expected QuestionRequest")
        else {
            panic!("expected QuestionRequest");
        };
        let mut answers = BTreeMap::new();
        answers.insert(
            questions[0].question.clone(),
            QuestionAnswer {
                selected: Vec::new(),
                custom: vec!["Split step 2 into two phases".into()],
                notes: None,
            },
        );
        qconn
            .respond(
                &session,
                &request_id,
                QuestionResponse::Answered { answers },
            )
            .unwrap();

        let output = runner.await.unwrap().unwrap();
        assert!(output.output.contains("Stay in Plan Mode"));
        assert!(output.output.contains("Split step 2 into two phases"));
        assert_eq!(perm.mode_for(&session), PermissionMode::Plan);

        // Drain QuestionClosed.
        while rx.try_recv().is_ok() {}

        // 2. Declining also keeps Plan Mode active.
        let runner2 = {
            let session = session.clone();
            let perm = Arc::clone(&perm);
            let qconn = Arc::clone(&qconn);
            tokio::spawn(async move {
                permission_gate::scope(
                    &session,
                    Some(perm),
                    ask_user_question::scope(&session, Some(qconn), async {
                        ExitPlanModeTool
                            .execute(json!({"plan": "Revised plan"}), ctx(&session))
                            .await
                    }),
                )
                .await
            })
        };
        let ServerEvent::QuestionRequest { request_id, .. } =
            rx.recv().await.expect("expected QuestionRequest")
        else {
            panic!("expected QuestionRequest");
        };
        qconn
            .respond(&session, &request_id, QuestionResponse::Declined)
            .unwrap();
        let output2 = runner2.await.unwrap().unwrap();
        assert!(output2.output.contains("Stay in Plan Mode"));
        assert_eq!(perm.mode_for(&session), PermissionMode::Plan);
    }
}
