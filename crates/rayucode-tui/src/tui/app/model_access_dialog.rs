use std::cell::Cell;
use std::sync::mpsc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use crate::rayu::{
    ModelAccessErrorInfo, RayuModelAccessDetail, accept_model_policy, cancel_model_access_request,
    fetch_model_access_detail, has_usable_session, model_request_url,
};
use rayucode_provider_core::ModelAccessMetadata;
use rayucode_tui_render::truncate_line_with_ellipsis_to_width;
use rayucode_tui_style::theme::{
    accent_color, border_color, dim_color, error_color, success_color, warning_color,
};

use crate::tui::markdown::wrap_line;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ModelAccessDialogAction {
    Close,
    OpenModelPicker,
    OpenUrl(String),
    RefreshCatalog,
    AcceptedAndSelect { model_code: String },
    CancelledPending { model_code: String },
}

#[derive(Debug)]
enum ModelAccessAsyncResult {
    DetailLoaded(Result<RayuModelAccessDetail, String>),
    PolicyAccepted(Result<RayuModelAccessDetail, PolicyAcceptError>),
    RequestCancelled(Result<RayuModelAccessDetail, String>),
}

#[derive(Debug)]
struct PolicyAcceptError {
    version_mismatch: bool,
    message: String,
}

#[derive(Debug, Clone)]
pub(super) enum ModelAccessDialogMode {
    NoPermission {
        status: String,
        denied_reason: Option<String>,
        rejection_reason: Option<String>,
        detail_message: Option<String>,
        cancelling: bool,
    },
    PolicyAcceptance {
        policy_title: Option<String>,
        policy_version: Option<u32>,
        risk_level: Option<String>,
        summary: Option<String>,
        terms_content: Option<String>,
        recording_disclosure: Option<String>,
        record_prompts: bool,
        prompt_retention_days: Option<u32>,
        loading: bool,
        submitting: bool,
        api_key_only: bool,
        checked_responsibility: bool,
        checked_recording: bool,
        focused_checkbox: usize,
    },
}

#[derive(Debug)]
pub(super) struct ModelAccessDialog {
    pub model_code: String,
    pub request_url: Option<String>,
    pub mode: ModelAccessDialogMode,
    pub error: Option<String>,
    pub notice: Option<String>,
    scroll: usize,
    max_scroll: Cell<usize>,
    viewport_rows: Cell<usize>,
    async_rx: Option<mpsc::Receiver<ModelAccessAsyncResult>>,
    auto_fetch_detail: bool,
}

fn safe_model_request_url(raw: Option<&str>, model_code: &str) -> String {
    if let Some(url) = raw.map(str::trim)
        && (url.starts_with("https://") || url.starts_with("http://"))
    {
        return url.to_string();
    }
    model_request_url(model_code)
}

impl ModelAccessDialog {
    pub fn from_route_access(model_code: String, access: &ModelAccessMetadata) -> Self {
        let status = access
            .access_status
            .as_deref()
            .unwrap_or("request_required")
            .to_ascii_lowercase();
        let request_url = Some(safe_model_request_url(
            access.request_url.as_deref(),
            &model_code,
        ));

        if status == "policy_acceptance_required" {
            let api_key_only = !has_usable_session();
            let mut dialog = Self {
                model_code: model_code.clone(),
                request_url,
                mode: ModelAccessDialogMode::PolicyAcceptance {
                    policy_title: access.policy_title.clone(),
                    policy_version: access.policy_version,
                    risk_level: None,
                    summary: None,
                    terms_content: None,
                    recording_disclosure: None,
                    record_prompts: access.record_prompts.unwrap_or(false),
                    prompt_retention_days: None,
                    loading: !api_key_only,
                    submitting: false,
                    api_key_only,
                    checked_responsibility: false,
                    checked_recording: false,
                    focused_checkbox: 0,
                },
                error: None,
                notice: None,
                scroll: 0,
                max_scroll: Cell::new(0),
                viewport_rows: Cell::new(8),
                async_rx: None,
                auto_fetch_detail: true,
            };
            if !api_key_only {
                dialog.spawn_fetch_detail();
            }
            dialog
        } else {
            let mut dialog = Self {
                model_code,
                request_url,
                mode: ModelAccessDialogMode::NoPermission {
                    status,
                    denied_reason: None,
                    rejection_reason: None,
                    detail_message: None,
                    cancelling: false,
                },
                error: None,
                notice: None,
                scroll: 0,
                max_scroll: Cell::new(0),
                viewport_rows: Cell::new(8),
                async_rx: None,
                auto_fetch_detail: true,
            };
            if has_usable_session() {
                dialog.spawn_fetch_detail();
            }
            dialog
        }
    }

    pub fn from_error_info(info: &ModelAccessErrorInfo, fallback_model: Option<&str>) -> Self {
        let model_code = info
            .model_code
            .clone()
            .or_else(|| fallback_model.map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string))
            .unwrap_or_else(|| "restricted-model".to_string());
        let request_url = Some(safe_model_request_url(
            info.request_url.as_deref(),
            &model_code,
        ));
        let status = match info.code.as_str() {
            "model_policy_acceptance_required" => "policy_acceptance_required",
            "model_access_request_pending" => "request_pending",
            "model_permission_required" => "permission_required",
            _ => "request_required",
        };
        let meta = ModelAccessMetadata {
            access_mode: Some("restricted".to_string()),
            access_status: Some(status.to_string()),
            request_url,
            ..Default::default()
        };
        let mut dialog = Self::from_route_access(model_code, &meta);
        if let ModelAccessDialogMode::NoPermission { detail_message, .. } = &mut dialog.mode {
            let trimmed = info.message.trim();
            if !trimmed.is_empty() {
                *detail_message = Some(trimmed.to_string());
            }
        }
        dialog
    }

    #[cfg(test)]
    pub(super) fn new_for_test(
        model_code: impl Into<String>,
        request_url: Option<String>,
        mode: ModelAccessDialogMode,
    ) -> Self {
        Self {
            model_code: model_code.into(),
            request_url,
            mode,
            error: None,
            notice: None,
            scroll: 0,
            max_scroll: Cell::new(0),
            viewport_rows: Cell::new(8),
            async_rx: None,
            auto_fetch_detail: false,
        }
    }

    fn spawn_fetch_detail(&mut self) {
        if !self.auto_fetch_detail {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let model_code = self.model_code.clone();
        let (tx, rx) = mpsc::channel();
        self.async_rx = Some(rx);
        if let ModelAccessDialogMode::PolicyAcceptance { loading, .. } = &mut self.mode {
            *loading = true;
        }
        handle.spawn(async move {
            let res = fetch_model_access_detail(&model_code)
                .await
                .map_err(|err| err.to_string());
            let _ = tx.send(ModelAccessAsyncResult::DetailLoaded(res));
        });
    }

    fn spawn_accept_policy(&mut self, version: u32, acknowledge_recording: bool) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.error = Some("No async runtime available to accept terms.".to_string());
            return;
        };
        let model_code = self.model_code.clone();
        let (tx, rx) = mpsc::channel();
        self.async_rx = Some(rx);
        self.error = None;
        self.notice = Some("Submitting policy acceptance…".to_string());
        if let ModelAccessDialogMode::PolicyAcceptance { submitting, .. } = &mut self.mode {
            *submitting = true;
        }
        handle.spawn(async move {
            let res = accept_model_policy(&model_code, version, acknowledge_recording)
                .await
                .map_err(|err| {
                    let msg = err.to_string();
                    let lower = msg.to_ascii_lowercase();
                    let version_mismatch = lower.contains("409")
                        || lower.contains("policy version")
                        || lower.contains("newer version")
                        || lower.contains("outdated");
                    PolicyAcceptError {
                        version_mismatch,
                        message: msg,
                    }
                });
            let _ = tx.send(ModelAccessAsyncResult::PolicyAccepted(res));
        });
    }

    fn spawn_cancel_request(&mut self) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.error = Some("No async runtime available to cancel request.".to_string());
            return;
        };
        let model_code = self.model_code.clone();
        let (tx, rx) = mpsc::channel();
        self.async_rx = Some(rx);
        self.error = None;
        self.notice = Some("Cancelling pending access request…".to_string());
        if let ModelAccessDialogMode::NoPermission { cancelling, .. } = &mut self.mode {
            *cancelling = true;
        }
        handle.spawn(async move {
            let res = cancel_model_access_request(&model_code)
                .await
                .map_err(|err| err.to_string());
            let _ = tx.send(ModelAccessAsyncResult::RequestCancelled(res));
        });
    }

    pub fn poll_async(&mut self) -> (bool, Option<ModelAccessDialogAction>) {
        let Some(rx) = self.async_rx.as_ref() else {
            return (false, None);
        };
        let result = match rx.try_recv() {
            Ok(res) => res,
            Err(mpsc::TryRecvError::Empty) => return (false, None),
            Err(mpsc::TryRecvError::Disconnected) => {
                self.async_rx = None;
                if let ModelAccessDialogMode::PolicyAcceptance {
                    loading,
                    submitting,
                    ..
                } = &mut self.mode
                {
                    *loading = false;
                    *submitting = false;
                }
                if let ModelAccessDialogMode::NoPermission { cancelling, .. } = &mut self.mode {
                    *cancelling = false;
                }
                return (true, None);
            }
        };
        self.async_rx = None;

        match result {
            ModelAccessAsyncResult::DetailLoaded(Ok(detail)) => {
                self.apply_loaded_detail(detail);
                (true, None)
            }
            ModelAccessAsyncResult::DetailLoaded(Err(err)) => {
                if let ModelAccessDialogMode::PolicyAcceptance { loading, .. } = &mut self.mode {
                    *loading = false;
                    self.error = Some(format!(
                        "Could not load policy terms ({err}). Press [W] to review and accept on the web."
                    ));
                }
                (true, None)
            }
            ModelAccessAsyncResult::PolicyAccepted(Ok(_detail)) => {
                if let ModelAccessDialogMode::PolicyAcceptance { submitting, .. } = &mut self.mode {
                    *submitting = false;
                }
                self.error = None;
                self.notice = Some("Terms accepted. Unlocking model…".to_string());
                (
                    true,
                    Some(ModelAccessDialogAction::AcceptedAndSelect {
                        model_code: self.model_code.clone(),
                    }),
                )
            }
            ModelAccessAsyncResult::PolicyAccepted(Err(err)) => {
                self.apply_policy_accept_error(err);
                (true, None)
            }
            ModelAccessAsyncResult::RequestCancelled(Ok(detail)) => {
                if let ModelAccessDialogMode::NoPermission { cancelling, .. } = &mut self.mode {
                    *cancelling = false;
                }
                self.apply_loaded_detail(detail);
                self.notice = Some("Pending access request cancelled.".to_string());
                (
                    true,
                    Some(ModelAccessDialogAction::CancelledPending {
                        model_code: self.model_code.clone(),
                    }),
                )
            }
            ModelAccessAsyncResult::RequestCancelled(Err(err)) => {
                if let ModelAccessDialogMode::NoPermission { cancelling, .. } = &mut self.mode {
                    *cancelling = false;
                }
                self.notice = None;
                self.error = Some(format!("Failed to cancel pending request: {err}"));
                (true, None)
            }
        }
    }

    fn apply_loaded_detail(&mut self, detail: RayuModelAccessDetail) {
        self.error = None;
        let status = detail.access_status.to_ascii_lowercase();
        if status == "policy_acceptance_required" {
            let policy = detail.policy;
            let record_prompts = policy.as_ref().is_some_and(|p| p.record_prompts);
            self.mode = ModelAccessDialogMode::PolicyAcceptance {
                policy_title: policy.as_ref().map(|p| p.title.clone()),
                policy_version: policy.as_ref().map(|p| p.version),
                risk_level: policy.as_ref().map(|p| p.risk_level.clone()),
                summary: policy.as_ref().map(|p| p.summary.clone()),
                terms_content: policy.as_ref().map(|p| p.content.clone()),
                recording_disclosure: policy
                    .as_ref()
                    .and_then(|p| p.recording_disclosure.clone()),
                record_prompts,
                prompt_retention_days: policy.as_ref().and_then(|p| p.prompt_retention_days),
                loading: false,
                submitting: false,
                api_key_only: false,
                checked_responsibility: false,
                checked_recording: false,
                focused_checkbox: 0,
            };
            self.scroll = 0;
        } else if status == "allowed" {
            self.notice = Some(
                "You already have access to this model. Press [R] to refresh the catalog."
                    .to_string(),
            );
            if let ModelAccessDialogMode::PolicyAcceptance { loading, .. } = &mut self.mode {
                *loading = false;
            }
        } else {
            let existing_detail = match &self.mode {
                ModelAccessDialogMode::NoPermission { detail_message, .. } => {
                    detail_message.clone()
                }
                _ => None,
            };
            self.mode = ModelAccessDialogMode::NoPermission {
                status,
                denied_reason: detail.denied_reason,
                rejection_reason: detail
                    .latest_request
                    .and_then(|req| req.rejection_reason),
                detail_message: existing_detail,
                cancelling: false,
            };
        }
    }

    fn apply_policy_accept_error(&mut self, err: PolicyAcceptError) {
        if let ModelAccessDialogMode::PolicyAcceptance {
            submitting,
            checked_responsibility,
            checked_recording,
            ..
        } = &mut self.mode
        {
            *submitting = false;
            if err.version_mismatch {
                *checked_responsibility = false;
                *checked_recording = false;
                self.notice = None;
                self.error = Some(
                    "Policy was updated to a newer version. Reloading latest terms—please review and accept again."
                        .to_string(),
                );
                self.spawn_fetch_detail();
                return;
            }
        }
        self.notice = None;
        self.error = Some(format!("Could not record policy acceptance: {}", err.message));
    }

    pub fn can_submit_acceptance(&self) -> bool {
        match &self.mode {
            ModelAccessDialogMode::PolicyAcceptance {
                loading,
                submitting,
                api_key_only,
                policy_version,
                record_prompts,
                checked_responsibility,
                checked_recording,
                ..
            } => {
                !*loading
                    && !*submitting
                    && !*api_key_only
                    && policy_version.is_some()
                    && *checked_responsibility
                    && (!*record_prompts || *checked_recording)
            }
            ModelAccessDialogMode::NoPermission { .. } => false,
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Option<ModelAccessDialogAction> {
        let code = key.code;
        let mods = key.modifiers;

        if code == KeyCode::Esc {
            return Some(ModelAccessDialogAction::Close);
        }

        // Scroll controls work in both modes.
        let page = self.viewport_rows.get().saturating_sub(1).max(3);
        let max_scroll = self.max_scroll.get();
        match code {
            KeyCode::Up | KeyCode::Char('k') if !mods.contains(KeyModifiers::CONTROL) => {
                self.scroll = self.scroll.saturating_sub(1);
                return None;
            }
            KeyCode::Down | KeyCode::Char('j') if !mods.contains(KeyModifiers::CONTROL) => {
                self.scroll = (self.scroll + 1).min(max_scroll);
                return None;
            }
            KeyCode::PageUp => {
                self.scroll = self.scroll.saturating_sub(page);
                return None;
            }
            KeyCode::PageDown => {
                self.scroll = (self.scroll + page).min(max_scroll);
                return None;
            }
            KeyCode::Char('m' | 'M') if !mods.contains(KeyModifiers::CONTROL) => {
                return Some(ModelAccessDialogAction::OpenModelPicker);
            }
            KeyCode::Char('r' | 'R') if !mods.contains(KeyModifiers::CONTROL) => {
                return Some(ModelAccessDialogAction::RefreshCatalog);
            }
            _ => {}
        }

        match &mut self.mode {
            ModelAccessDialogMode::NoPermission {
                status, cancelling, ..
            } => match code {
                KeyCode::Enter | KeyCode::Char('o' | 'O') => {
                    if let Some(url) = self.request_url.clone() {
                        return Some(ModelAccessDialogAction::OpenUrl(url));
                    }
                    None
                }
                KeyCode::Char('c' | 'C')
                    if status == "request_pending" && !*cancelling && has_usable_session() =>
                {
                    self.spawn_cancel_request();
                    None
                }
                _ => None,
            },
            ModelAccessDialogMode::PolicyAcceptance {
                policy_version,
                record_prompts,
                loading,
                submitting,
                api_key_only,
                checked_responsibility,
                checked_recording,
                focused_checkbox,
                ..
            } => {
                let checkbox_count = if *record_prompts { 2 } else { 1 };
                match code {
                    KeyCode::Char('w' | 'W') => {
                        if let Some(url) = self.request_url.clone() {
                            return Some(ModelAccessDialogAction::OpenUrl(url));
                        }
                        None
                    }
                    KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => {
                        if checkbox_count > 1 {
                            *focused_checkbox = (*focused_checkbox + 1) % checkbox_count;
                        }
                        None
                    }
                    KeyCode::Char('1') => {
                        if !*loading && !*submitting && !*api_key_only {
                            *focused_checkbox = 0;
                            *checked_responsibility = !*checked_responsibility;
                            self.error = None;
                        }
                        None
                    }
                    KeyCode::Char('2') if *record_prompts => {
                        if !*loading && !*submitting && !*api_key_only {
                            *focused_checkbox = 1;
                            *checked_recording = !*checked_recording;
                            self.error = None;
                        }
                        None
                    }
                    KeyCode::Char(' ') => {
                        if !*loading && !*submitting && !*api_key_only {
                            if *focused_checkbox == 0 {
                                *checked_responsibility = !*checked_responsibility;
                            } else if *record_prompts {
                                *checked_recording = !*checked_recording;
                            }
                            self.error = None;
                        }
                        None
                    }
                    KeyCode::Enter => {
                        if *api_key_only {
                            if let Some(url) = self.request_url.clone() {
                                return Some(ModelAccessDialogAction::OpenUrl(url));
                            }
                            return None;
                        }
                        if *loading || *submitting {
                            return None;
                        }
                        if !*checked_responsibility || (*record_prompts && !*checked_recording) {
                            self.error = Some(
                                "Press [Space] (or [1]/[2]) to check all required acknowledgements before accepting."
                                    .to_string(),
                            );
                            return None;
                        }
                        let Some(version) = *policy_version else {
                            self.error = Some(
                                "Policy version not loaded yet. Press [W] to accept on the web."
                                    .to_string(),
                            );
                            return None;
                        };
                        let ack_recording = *record_prompts && *checked_recording;
                        self.spawn_accept_policy(version, ack_recording);
                        None
                    }
                    _ => None,
                }
            }
        }
    }

    fn build_header_line(&self, width: usize) -> Line<'static> {
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let raw = match &self.mode {
            ModelAccessDialogMode::NoPermission { status, .. } => {
                let (badge, badge_color, heading) = match status.as_str() {
                    "request_pending" => ("PENDING", warning_color(), "Access Request Pending"),
                    "request_rejected" => ("REJECTED", error_color(), "Access Request Rejected"),
                    "denied" => ("REVOKED", error_color(), "Model Access Revoked"),
                    _ => ("RESTRICTED", warning_color(), "Permission Required"),
                };
                Line::from(vec![
                    Span::styled(format!("[{badge}] "), bold.fg(badge_color)),
                    Span::styled(format!("{heading} — {}", self.model_code), bold),
                ])
            }
            ModelAccessDialogMode::PolicyAcceptance {
                policy_title,
                policy_version,
                risk_level,
                ..
            } => {
                let risk_label = risk_level
                    .as_deref()
                    .map(|r| format!("{} RISK", r.to_ascii_uppercase()))
                    .unwrap_or_else(|| "TERMS REQUIRED".to_string());
                let title = policy_title
                    .as_deref()
                    .unwrap_or("Model Terms & Conditions");
                let ver = policy_version
                    .map(|v| format!(" (v{v})"))
                    .unwrap_or_default();
                Line::from(vec![
                    Span::styled(format!("[{risk_label}] "), bold.fg(warning_color())),
                    Span::styled(format!("{title}{ver} — {}", self.model_code), bold),
                ])
            }
        };
        truncate_line_with_ellipsis_to_width(&raw, width)
    }

    fn build_body_lines(&self, width: u16) -> Vec<Line<'static>> {
        let w = width.max(12);
        let muted = Style::default().fg(dim_color());
        let warn = Style::default().fg(warning_color());
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let mut lines = Vec::new();

        match &self.mode {
            ModelAccessDialogMode::NoPermission {
                status,
                denied_reason,
                rejection_reason,
                detail_message,
                ..
            } => {
                let primary = match status.as_str() {
                    "request_pending" => format!(
                        "Your access request for \"{}\" is currently pending review by the RayuCode team.",
                        self.model_code
                    ),
                    "request_rejected" => format!(
                        "Your previous access request for \"{}\" was rejected by the RayuCode team. You can review the reason below or submit a new request.",
                        self.model_code
                    ),
                    "denied" => format!(
                        "Your access to \"{}\" was revoked by an administrator. Contact the RayuCode team if you believe this is in error.",
                        self.model_code
                    ),
                    _ => format!(
                        "You don't have permission to use \"{}\". Please request access from the RayuCode team before using this model.",
                        self.model_code
                    ),
                };
                lines.extend(wrapped_lines(&primary, Style::default(), w));
                if let Some(reason) = denied_reason
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                {
                    lines.push(Line::default());
                    lines.extend(wrapped_lines(&format!("Reason: {reason}"), warn, w));
                }
                if let Some(reason) = rejection_reason
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                {
                    lines.push(Line::default());
                    lines.extend(wrapped_lines(
                        &format!("Rejection reason: {reason}"),
                        warn,
                        w,
                    ));
                }
                if let Some(extra) = detail_message
                    .as_deref()
                    .filter(|s| !s.trim().is_empty() && !s.contains("RayuCode team"))
                {
                    lines.push(Line::default());
                    lines.extend(wrapped_lines(extra, muted, w));
                }
                if let Some(url) = self.request_url.as_deref() {
                    lines.push(Line::default());
                    lines.push(truncate_line_with_ellipsis_to_width(
                        &Line::from(vec![
                            Span::styled("Request URL: ", bold),
                            Span::styled(url.to_string(), Style::default().fg(accent_color())),
                        ]),
                        usize::from(w),
                    ));
                }
            }
            ModelAccessDialogMode::PolicyAcceptance {
                summary,
                terms_content,
                recording_disclosure,
                record_prompts,
                prompt_retention_days,
                loading,
                api_key_only,
                ..
            } => {
                if *api_key_only {
                    lines.extend(wrapped_lines(
                        "You have access to this model, but you must accept its usage terms before first use.",
                        Style::default(),
                        w,
                    ));
                    lines.push(Line::default());
                    lines.extend(wrapped_lines(
                        "No local Rayu account login was found (for example when using API-key authentication or a remote host). Sign in with your Rayu account, or open the Web link below ([W]) to review and accept terms, then press [R] to refresh.",
                        warn,
                        w,
                    ));
                    if let Some(url) = self.request_url.as_deref() {
                        lines.push(Line::default());
                        lines.push(truncate_line_with_ellipsis_to_width(
                            &Line::from(vec![
                                Span::styled("Web URL: ", bold),
                                Span::styled(url.to_string(), Style::default().fg(accent_color())),
                            ]),
                            usize::from(w),
                        ));
                    }
                    return lines;
                }

                if *loading {
                    lines.extend(wrapped_lines(
                        "Loading active usage policy and terms from RayuCode…",
                        muted,
                        w,
                    ));
                    return lines;
                }

                if *record_prompts {
                    let retention = prompt_retention_days
                        .map(|d| format!(" (retained {d} days)"))
                        .unwrap_or_default();
                    let disclosure = recording_disclosure
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .map(ToString::to_string)
                        .unwrap_or_else(|| {
                            format!(
                                "Prompt Recording Active: Prompts and input context sent to this model are stored for administrator safety & compliance review{retention}."
                            )
                        });
                    lines.extend(wrapped_lines(&disclosure, bold.fg(warning_color()), w));
                    lines.push(Line::default());
                }

                if let Some(sum) = summary.as_deref().filter(|s| !s.trim().is_empty()) {
                    lines.extend(wrapped_lines(sum, bold, w));
                    lines.push(Line::default());
                }

                let body_text = terms_content
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(
                        "Provider vs. User Responsibility: RayuCode provides infrastructure access to this model, but you are solely responsible for all prompts you submit and how you use any generated outputs. Do not use this model for illegal, harmful, or abusive purposes.",
                    );
                for raw_para in body_text.lines() {
                    let trimmed = raw_para.trim();
                    if trimmed.is_empty() {
                        lines.push(Line::default());
                    } else if trimmed.starts_with('#') {
                        let heading = trimmed.trim_start_matches('#').trim();
                        lines.extend(wrapped_lines(heading, bold, w));
                    } else {
                        lines.extend(wrapped_lines(trimmed, Style::default(), w));
                    }
                }
            }
        }
        lines
    }

    fn build_checkbox_lines(&self, width: usize) -> Vec<Line<'static>> {
        let ModelAccessDialogMode::PolicyAcceptance {
            record_prompts,
            loading,
            api_key_only,
            checked_responsibility,
            checked_recording,
            focused_checkbox,
            ..
        } = &self.mode
        else {
            return Vec::new();
        };
        if *loading || *api_key_only {
            return Vec::new();
        }
        let make_row = |idx: usize, checked: bool, label: &str| {
            let focused = *focused_checkbox == idx;
            let pointer = if focused { "› " } else { "  " };
            let box_str = if checked { "[✓] " } else { "[ ] " };
            let box_style = if checked {
                Style::default()
                    .fg(success_color())
                    .add_modifier(Modifier::BOLD)
            } else if focused {
                Style::default().fg(accent_color())
            } else {
                Style::default().fg(dim_color())
            };
            let text_style = if focused {
                Style::default()
                    .fg(accent_color())
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            truncate_line_with_ellipsis_to_width(
                &Line::from(vec![
                    Span::styled(pointer, Style::default().fg(accent_color())),
                    Span::styled(box_str, box_style),
                    Span::styled(label.to_string(), text_style),
                ]),
                width,
            )
        };
        let mut rows = vec![make_row(
            0,
            *checked_responsibility,
            "1. I accept sole responsibility for all prompts and outputs from this model.",
        )];
        if *record_prompts {
            rows.push(make_row(
                1,
                *checked_recording,
                "2. I acknowledge my prompts are recorded and stored for admin review.",
            ));
        }
        rows
    }

    fn build_footer_line(&self, width: usize) -> Line<'static> {
        let key_style = Style::default()
            .fg(accent_color())
            .add_modifier(Modifier::BOLD);
        let dim = Style::default().fg(dim_color());
        let ok = Style::default()
            .fg(success_color())
            .add_modifier(Modifier::BOLD);

        let spans = match &self.mode {
            ModelAccessDialogMode::NoPermission {
                status, cancelling, ..
            } => {
                let mut s = Vec::new();
                if self.request_url.is_some() {
                    s.push(Span::styled("[O/Enter]", key_style));
                    s.push(Span::styled(" Open Request Page  ", dim));
                }
                if status == "request_pending" && !*cancelling && has_usable_session() {
                    s.push(Span::styled("[C]", key_style));
                    s.push(Span::styled(" Cancel Request  ", dim));
                }
                s.push(Span::styled("[R]", key_style));
                s.push(Span::styled(" Refresh  ", dim));
                s.push(Span::styled("[M]", key_style));
                s.push(Span::styled(" Switch Model  ", dim));
                s.push(Span::styled("[Esc]", key_style));
                s.push(Span::styled(" Close", dim));
                s
            }
            ModelAccessDialogMode::PolicyAcceptance {
                submitting,
                api_key_only,
                ..
            } => {
                let mut s = Vec::new();
                if !*api_key_only {
                    s.push(Span::styled("[Space]", key_style));
                    s.push(Span::styled(" Toggle  ", dim));
                    s.push(Span::styled("[↑/↓]", key_style));
                    s.push(Span::styled(" Scroll  ", dim));
                    let accept_style = if self.can_submit_acceptance() {
                        ok
                    } else {
                        dim
                    };
                    let accept_label = if *submitting {
                        " Accepting…  "
                    } else {
                        " Accept & Continue  "
                    };
                    s.push(Span::styled("[Enter]", accept_style));
                    s.push(Span::styled(accept_label, accept_style));
                }
                if self.request_url.is_some() {
                    s.push(Span::styled("[W]", key_style));
                    s.push(Span::styled(" Open Web  ", dim));
                }
                s.push(Span::styled("[M]", key_style));
                s.push(Span::styled(" Models  ", dim));
                s.push(Span::styled("[Esc]", key_style));
                s.push(Span::styled(" Close", dim));
                s
            }
        };
        truncate_line_with_ellipsis_to_width(&Line::from(spans), width)
    }

    pub fn height(&self, width: u16, budget: u16) -> u16 {
        if budget == 0 || width == 0 {
            return 0;
        }
        let body_len = self.build_body_lines(width).len();
        let checkbox_len = self.build_checkbox_lines(usize::from(width)).len();
        let feedback_len = usize::from(self.error.is_some() || self.notice.is_some());
        // Top rule (1) + header (1) + spacer (1) + body + checkboxes + feedback + footer (1) + bottom rule (1)
        let desired = 5 + body_len.clamp(3, 14) + checkbox_len + feedback_len;
        (desired as u16).min(budget).max(budget.min(6))
    }

    pub fn draw(&self, frame: &mut Frame<'_>, area: Rect) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let w = usize::from(area.width);
        let rule_style = Style::default().fg(border_color());
        let rule = Line::from(Span::styled("─".repeat(w), rule_style));

        let header = self.build_header_line(w);
        let checkboxes = self.build_checkbox_lines(w);
        let feedback = self
            .error
            .as_deref()
            .map(|msg| {
                truncate_line_with_ellipsis_to_width(
                    &Line::from(Span::styled(
                        format!("! {msg}"),
                        Style::default().fg(error_color()),
                    )),
                    w,
                )
            })
            .or_else(|| {
                self.notice.as_deref().map(|msg| {
                    truncate_line_with_ellipsis_to_width(
                        &Line::from(Span::styled(
                            msg.to_string(),
                            Style::default().fg(success_color()),
                        )),
                        w,
                    )
                })
            });
        let footer = self.build_footer_line(w);

        let chrome_rows = 4 + checkboxes.len() + usize::from(feedback.is_some());
        let body_rows = usize::from(area.height).saturating_sub(chrome_rows);
        self.viewport_rows.set(body_rows.max(1));

        let body_lines = self.build_body_lines(area.width);
        let max_scroll = body_lines.len().saturating_sub(body_rows);
        self.max_scroll.set(max_scroll);
        let offset = self.scroll.min(max_scroll);

        let mut rows: Vec<Line<'static>> = Vec::with_capacity(usize::from(area.height));
        rows.push(rule.clone());
        if rows.len() < usize::from(area.height) {
            rows.push(header);
        }
        for line in body_lines.into_iter().skip(offset).take(body_rows) {
            if rows.len() + checkboxes.len() + usize::from(feedback.is_some()) + 2
                >= usize::from(area.height)
            {
                break;
            }
            rows.push(line);
        }
        for cb in checkboxes {
            if rows.len() + usize::from(feedback.is_some()) + 2 < usize::from(area.height) {
                rows.push(cb);
            }
        }
        if let Some(fb) = feedback
            && rows.len() + 2 < usize::from(area.height)
        {
            rows.push(fb);
        }
        if rows.len() + 1 < usize::from(area.height) {
            rows.push(footer);
        }
        if rows.len() < usize::from(area.height) {
            rows.push(rule);
        }

        frame.render_widget(Paragraph::new(rows), area);
    }
}

fn wrapped_lines(text: &str, style: Style, width: u16) -> Vec<Line<'static>> {
    wrap_line(Line::from(Span::styled(text.to_string(), style)), usize::from(width))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn no_permission_dialog_renders_team_copy_and_actions_at_narrow_width() {
        let mut dialog = ModelAccessDialog::new_for_test(
            "deepseek-4.1-flash-1017-special",
            Some(
                "https://rayucode.com/dashboard/models/request/deepseek-4.1-flash-1017-special"
                    .to_string(),
            ),
            ModelAccessDialogMode::NoPermission {
                status: "request_required".to_string(),
                denied_reason: None,
                rejection_reason: None,
                detail_message: None,
                cancelling: false,
            },
        );
        let backend = TestBackend::new(48, 12);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| dialog.draw(f, Rect::new(0, 0, 48, 12)))
            .unwrap();
        let rendered: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(rendered.contains("RayuCode team"), "rendered: {rendered}");
        assert!(!rendered.contains("/plans"), "must never mention /plans");

        assert_eq!(
            dialog.handle_key(key(KeyCode::Char('o'))),
            Some(ModelAccessDialogAction::OpenUrl(
                "https://rayucode.com/dashboard/models/request/deepseek-4.1-flash-1017-special"
                    .to_string()
            ))
        );
        assert_eq!(
            dialog.handle_key(key(KeyCode::Char('m'))),
            Some(ModelAccessDialogAction::OpenModelPicker)
        );
        assert_eq!(
            dialog.handle_key(key(KeyCode::Esc)),
            Some(ModelAccessDialogAction::Close)
        );
    }

    #[test]
    fn policy_acceptance_requires_both_checkboxes_when_recording_enabled_and_resets_on_409() {
        let mut dialog = ModelAccessDialog::new_for_test(
            "uncensored-pro",
            Some("https://rayucode.com/dashboard/models/request/uncensored-pro".to_string()),
            ModelAccessDialogMode::PolicyAcceptance {
                policy_title: Some("Uncensored Model Usage Policy".to_string()),
                policy_version: Some(2),
                risk_level: Some("high".to_string()),
                summary: Some("Sole user responsibility applies.".to_string()),
                terms_content: Some("Line 1\nLine 2\nLine 3\nLine 4\nLine 5".to_string()),
                recording_disclosure: None,
                record_prompts: true,
                prompt_retention_days: Some(90),
                loading: false,
                submitting: false,
                api_key_only: false,
                checked_responsibility: false,
                checked_recording: false,
                focused_checkbox: 0,
            },
        );

        assert!(!dialog.can_submit_acceptance());
        // Pressing Enter before checking boxes sets an error instead of submitting.
        assert_eq!(dialog.handle_key(key(KeyCode::Enter)), None);
        assert!(dialog.error.is_some());

        // Toggle checkbox 1 via Space, still missing checkbox 2.
        dialog.handle_key(key(KeyCode::Char(' ')));
        assert!(!dialog.can_submit_acceptance());

        // Move to checkbox 2 via Tab and toggle via Space.
        dialog.handle_key(key(KeyCode::Tab));
        dialog.handle_key(key(KeyCode::Char(' ')));
        assert!(dialog.can_submit_acceptance());

        // Simulate 409 policy version mismatch: both checkboxes must reset!
        dialog.apply_policy_accept_error(PolicyAcceptError {
            version_mismatch: true,
            message: "HTTP 409: Policy version mismatch".to_string(),
        });
        assert!(!dialog.can_submit_acceptance());
        assert!(
            dialog
                .error
                .as_deref()
                .is_some_and(|e| e.contains("newer version"))
        );
    }

    #[test]
    fn safe_model_request_url_rejects_non_http_schemes() {
        assert_eq!(
            safe_model_request_url(Some("javascript:alert(1)"), "deepseek-special"),
            model_request_url("deepseek-special")
        );
        assert_eq!(
            safe_model_request_url(Some("file:///etc/passwd"), "deepseek-special"),
            model_request_url("deepseek-special")
        );
        assert_eq!(
            safe_model_request_url(
                Some("https://rayucode.com/dashboard/models/request/custom"),
                "deepseek-special"
            ),
            "https://rayucode.com/dashboard/models/request/custom"
        );
    }
}
