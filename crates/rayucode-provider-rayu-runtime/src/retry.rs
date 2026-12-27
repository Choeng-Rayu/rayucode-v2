//! Bounded replay of a Rayu gateway request after a transient transport fault.
//!
//! The gateway path (client -> Cloudflare -> Traefik -> gateway -> provider)
//! can drop a streaming body mid-flight. reqwest reports every such body-read
//! failure as "error decoding response body", and before this module the turn
//! simply ended. Other v2 providers (Anthropic, OpenAI, OpenRouter, Copilot)
//! already replay the request and emit [`StreamEvent::RetryRollback`] when
//! partial output had reached the consumer; this brings Rayu in line.
//!
//! Replaying is safe because tools only run after a stream completes, so a
//! discarded partial attempt has no side effects. A stream that already
//! reported its end is never replayed.

use crate::RetryFuture;
use anyhow::Result;
use futures::StreamExt;
use rayucode_message_types::{ConnectionPhase, StreamEvent};
use rayucode_provider_core::EventStream;
use std::sync::Arc;
use std::time::Duration;

/// Total attempts per logical request, including the first. Tries that wait out
/// capacity, an outage or a lost connection have limits of their own and do not
/// count.
pub(crate) const MAX_ATTEMPTS: u32 = 3;

/// Longest total time spent waiting out gateway capacity answers (429/503)
/// before any output, across all of their retries. Tracked independently of
/// transport/connect retry time so a slow reconnect never consumes the capacity
/// wait budget.
pub(crate) const CAPACITY_BUDGET: Duration = Duration::from_secs(120);

/// Default recovery window for pre-response connectivity/connect-timeout
/// interruptions (e.g. a brief local internet drop or Wi-Fi handoff).
/// Overridable via `RAYU_CONNECTIVITY_RECOVERY_WINDOW_SECS`.
pub(crate) const DEFAULT_CONNECTIVITY_RECOVERY_WINDOW: Duration = Duration::from_secs(120);
pub(crate) const CONNECTIVITY_RECOVERY_WINDOW_ENV: &str = "RAYU_CONNECTIVITY_RECOVERY_WINDOW_SECS";

/// Longest time spent waiting out a gateway outage (502, 504 or Cloudflare
/// 520-524, see [`TransientGatewayError`]) before any output. A budget of time,
/// not of tries: it starts with the first such failure, and both the waits and
/// the time later tries take to fail use it up. Tracked independently of
/// [`CAPACITY_BUDGET`] and the connectivity window.
pub(crate) const OUTAGE_BUDGET: Duration = Duration::from_secs(90);

/// Longest single wait between two tries during a gateway outage.
const OUTAGE_MAX_WAIT: Duration = Duration::from_secs(15);

/// Wait used when a capacity answer carries no `Retry-After`.
const CAPACITY_DEFAULT_WAIT: Duration = Duration::from_secs(3);

/// Statuses that MAY mean "the gateway has no free provider slot right now".
/// Whether one is worth waiting out is decided by [`is_transient_capacity`],
/// because the gateway also answers 429 for limits a short wait cannot clear
/// (daily turns, credit allowances).
fn is_capacity_status(status: u16) -> bool {
    matches!(status, 429 | 503)
}

/// The longest `Retry-After` still treated as a short capacity wait when the
/// response carries no explicit transient reason or Cloudflare edge marker.
const CAPACITY_MAX_RETRY_AFTER: Duration = Duration::from_secs(30);

/// The longest `Retry-After` waited out for explicitly transient capacity
/// denials (Cloudflare 1015, gateway `transient: true`, or a known transient
/// `X-Rayu-Limit` reason).
const TRANSIENT_CAPACITY_MAX_RETRY_AFTER: Duration = Duration::from_secs(60);

/// Transport client selection passed to each attempt opened by [`open_with_retry`]
/// and [`transport_retry_stream`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RetryTransportMode {
    /// Initial attempt: reuse the pooled chat HTTP client.
    Pooled,
    /// Retry attempt: open a fresh TCP+TLS connection without idle pool reuse.
    Fresh,
    /// Retry attempt after an HTTP/2 stream/protocol/keep-alive failure:
    /// open a fresh HTTP/1.1-only connection to bypass poisoned H2 state.
    FreshHttp1,
}

/// Whether `text` indicates an HTTP/2 protocol, stream reset, GOAWAY, or
/// keep-alive failure where retrying over HTTP/1.1 avoids reusing broken H2
/// framing or middlebox state.
pub(crate) fn is_http2_transport_error(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("http2 error")
        || lower.contains("h2 protocol error")
        || lower.contains("stream error received")
        || lower.contains("keep-alive timed out")
        || lower.contains("unspecific protocol error")
        || lower.contains("refused_stream")
        || lower.contains("goaway")
}

pub(crate) fn transport_mode_for_retry(attempt: u32, saw_http2_error: bool) -> RetryTransportMode {
    if attempt <= 1 {
        RetryTransportMode::Pooled
    } else if saw_http2_error {
        RetryTransportMode::FreshHttp1
    } else {
        RetryTransportMode::Fresh
    }
}

fn is_cloudflare_rate_limit(parsed: &rayucode_base::rayu::ParsedRayuError) -> bool {
    parsed.cloudflare_error
        || parsed.message.as_deref().is_some_and(|msg| {
            let lower = msg.to_ascii_lowercase();
            lower.contains("error code: 1015") || lower.contains("rate limited by cloudflare")
        })
}

/// Gateway denial reasons a short wait CAN clear. Every other `reason` (daily
/// turns, weekly/session/period credit limits, API-key caps) is a balance or
/// quota state and is surfaced immediately.
const TRANSIENT_REASONS: &[&str] = &[
    "concurrency",
    "requests",
    "ingress_rate_limit",
    "ingress_capacity",
    "authentication_unavailable",
    "account_rate_limit",
    "api_key_rate_limit",
    "metadata_rate_limit",
    "control_capacity",
    "priority_capacity",
    "limiter_unavailable",
    "body_capacity",
    "audio_capacity",
    // The gateway's global in-flight valve (`error.type: gateway_capacity`).
    "gateway_capacity",
];

/// Whether a parsed gateway 429/503 is a short capacity wait worth retrying.
///
/// * A `Retry-After` above [`CAPACITY_MAX_RETRY_AFTER`] is never transient.
/// * Admin-authored per-model outage notices (`rayu_custom: true`) are never
///   transient (the gateway already exhausted its own routes).
/// * `"transient": true` in the body (the gateway's own flag) is transient;
///   `"transient": false` is never transient.
/// * An explicit `X-Rayu-Limit` header or body `reason` is transient only for
///   [`TRANSIENT_REASONS`].
/// * Otherwise (a 503 "no usable route right now", or a provider rate limit
///   relayed without a reason) it is transient, bounded by the wait budget.
pub(crate) fn is_transient_capacity_for_parsed(
    status: u16,
    parsed: &rayucode_base::rayu::ParsedRayuError,
    retry_after: Option<Duration>,
) -> bool {
    if !is_capacity_status(status) {
        return false;
    }
    if parsed.rayu_custom {
        return false;
    }
    let explicitly_transient = parsed.transient == Some(true)
        || is_cloudflare_rate_limit(parsed)
        || parsed
            .reason
            .as_deref()
            .is_some_and(|reason| TRANSIENT_REASONS.contains(&reason));
    let max_retry_after = if explicitly_transient {
        TRANSIENT_CAPACITY_MAX_RETRY_AFTER
    } else {
        CAPACITY_MAX_RETRY_AFTER
    };
    if retry_after.is_some_and(|d| d > max_retry_after) {
        return false;
    }
    if let Some(transient) = parsed.transient {
        return transient;
    }
    if is_cloudflare_rate_limit(parsed) {
        return true;
    }
    if let Some(reason) = parsed.reason.as_deref() {
        return TRANSIENT_REASONS.contains(&reason);
    }
    true
}

#[cfg(test)]
pub(crate) fn is_transient_capacity_with_header(
    status: u16,
    body: &str,
    limit_header: Option<&str>,
    retry_after: Option<Duration>,
) -> bool {
    let parsed =
        rayucode_base::rayu::ParsedRayuError::parse(Some(status), body, limit_header, None);
    is_transient_capacity_for_parsed(status, &parsed, retry_after)
}

#[cfg(test)]
pub(crate) fn is_transient_capacity(
    status: u16,
    body: &str,
    retry_after: Option<Duration>,
) -> bool {
    is_transient_capacity_with_header(status, body, None, retry_after)
}

/// A 429/503 the gateway marked retryable, with its requested wait.
#[derive(Debug)]
pub(crate) struct CapacityError {
    message: String,
    source: Option<rayucode_base::rayu::RayuGatewayError>,
    retry_after: Option<rayucode_provider_core::retry_after::RetryAfter>,
}

/// Upstream/edge 5xx proxy faults (Cloudflare/Traefik/gateway) eligible for
/// bounded replay before any output reaches the consumer.
pub(crate) fn is_transient_gateway_status(
    status: u16,
    parsed: &rayucode_base::rayu::ParsedRayuError,
) -> bool {
    if !matches!(status, 502 | 504 | 520..=524) {
        return false;
    }
    if parsed.rayu_custom || parsed.transient == Some(false) {
        return false;
    }
    true
}

/// Wraps a transient Rayu token refresh failure so `open_with_retry` and
/// `State::replay` can retry it cleanly instead of falsely reporting missing
/// credentials.
#[derive(Debug)]
pub(crate) struct TransientCredentialRefreshError {
    message: String,
    retry_after: Option<Duration>,
}

impl TransientCredentialRefreshError {
    pub(crate) fn new(message: impl Into<String>, retry_after: Option<Duration>) -> Self {
        Self {
            message: message.into(),
            retry_after: retry_after.filter(|d| !d.is_zero()),
        }
    }

    pub(crate) fn retry_after(&self) -> Option<Duration> {
        self.retry_after
    }
}

impl std::fmt::Display for TransientCredentialRefreshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TransientCredentialRefreshError {}

fn credential_refresh_wait(error: &anyhow::Error) -> Option<Duration> {
    error
        .chain()
        .find_map(|e| e.downcast_ref::<TransientCredentialRefreshError>())
        .and_then(TransientCredentialRefreshError::retry_after)
}

/// Wraps a [`rayucode_base::rayu::RayuGatewayError`] for transient upstream
/// statuses (`502`, `504`, Cloudflare `520..=524`) so `open_with_retry` and
/// `State::replay` can replay it, within [`OUTAGE_BUDGET`] before any output and
/// within `MAX_ATTEMPTS` after it, while preserving the underlying
/// [`rayucode_base::rayu::RayuGatewayError`] on the error chain.
#[derive(Debug)]
pub(crate) struct TransientGatewayError(pub(crate) rayucode_base::rayu::RayuGatewayError);

impl std::fmt::Display for TransientGatewayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, f)
    }
}

impl std::error::Error for TransientGatewayError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

impl CapacityError {
    pub(crate) fn from_gateway(
        gateway_error: rayucode_base::rayu::RayuGatewayError,
        retry_after: Option<rayucode_provider_core::retry_after::RetryAfter>,
    ) -> Self {
        let message = gateway_error.to_string();
        Self {
            message,
            source: Some(gateway_error),
            retry_after,
        }
    }

    fn wait(&self) -> Duration {
        self.retry_after
            .map(|r| r.remaining())
            .filter(|d| !d.is_zero())
            .unwrap_or(CAPACITY_DEFAULT_WAIT)
    }
}

impl std::fmt::Display for CapacityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CapacityError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_ref()
            .map(|err| err as &(dyn std::error::Error + 'static))
    }
}

/// The wait a capacity error asks for, or `None` for any other error.
fn capacity_wait(error: &anyhow::Error) -> Option<Duration> {
    error
        .chain()
        .find_map(|e| e.downcast_ref::<CapacityError>())
        .map(CapacityError::wait)
}

/// Whether the gateway, or the provider behind it, is down for the moment.
fn is_gateway_outage(error: &anyhow::Error) -> bool {
    error.chain().any(|e| e.is::<TransientGatewayError>())
}

/// Opens one full attempt (credential lookup, send, 401 refresh) using the
/// requested [`RetryTransportMode`].
pub(crate) type OpenFn = Arc<dyn Fn(RetryTransportMode) -> RetryFuture + Send + Sync>;

/// Prefix of a non-2xx response error from `complete_once`. A status reply is
/// a real answer from the gateway, not a transport fault, so it is not replayed
/// here even if its body mentions a timeout.
const HTTP_STATUS_ERROR_PREFIX: &str = "Rayu gateway request failed (HTTP";

/// The gateway's mid-stream failure message (`UPSTREAM_ENDED_UNEXPECTEDLY`),
/// sent as an SSE `error` event when the provider stream breaks or stalls.
const GATEWAY_UPSTREAM_ENDED: &str = "ended the response unexpectedly";

/// Whether a send/stream error is a transient transport or upstream-proxy fault
/// worth replaying within `MAX_ATTEMPTS`.
pub(crate) fn is_retryable_error(error: &anyhow::Error) -> bool {
    if error
        .chain()
        .any(|e| e.is::<TransientGatewayError>() || e.is::<TransientCredentialRefreshError>())
    {
        return true;
    }
    if error
        .chain()
        .any(|e| e.is::<rayucode_base::rayu::RayuGatewayError>() || e.is::<CapacityError>())
    {
        return false;
    }
    let text = format!("{error:#}");
    !text.starts_with(HTTP_STATUS_ERROR_PREFIX)
        && rayucode_provider_core::is_transient_transport_error(&text)
}

/// Whether an initial send failure is a pre-response connectivity interruption
/// (connect timeout, DNS failure, unreachable host, refused connection) eligible
/// for bounded recovery across the connectivity recovery window.
pub(crate) fn is_connectivity_send_error(error: &anyhow::Error) -> bool {
    if error.chain().any(|e| {
        e.is::<rayucode_base::rayu::RayuGatewayError>()
            || e.is::<CapacityError>()
            || e.is::<TransientGatewayError>()
            || e.is::<TransientCredentialRefreshError>()
    }) {
        return false;
    }
    let text = format!("{error:#}");
    if text.starts_with(HTTP_STATUS_ERROR_PREFIX) {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    // A refused connection to a local loopback test mock or closed local port
    // should fail fast under MAX_ATTEMPTS rather than sleeping for the full
    // 2-minute internet-recovery window.
    let is_loopback_refused = lower.contains("connection refused")
        && (lower.contains("127.0.0.1")
            || lower.contains("://localhost")
            || lower.contains("[::1]"));
    if is_loopback_refused {
        return false;
    }
    lower.contains("client error (connect)")
        || lower.contains("error trying to connect")
        || lower.contains("connection refused")
        || lower.contains("connection timed out")
        || lower.contains("dns error")
        || lower.contains("failed to lookup address")
        || lower.contains("temporary failure in name resolution")
        || lower.contains("network is unreachable")
        || lower.contains("no route to host")
        || lower.contains("host is unreachable")
}

/// Whether an in-band gateway `error` event reports a broken upstream stream.
fn is_retryable_stream_event(message: &str) -> bool {
    message.contains(GATEWAY_UPSTREAM_ENDED)
}

fn jitter_fraction_ms(base_ms: u64, attempt: u32) -> u64 {
    let max_jitter = (base_ms / 4).max(1);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    (nanos.wrapping_add(u64::from(attempt).wrapping_mul(2654435761))) % (max_jitter + 1)
}

fn backoff(attempt: u32) -> Duration {
    let shift = attempt.saturating_sub(1).min(4);
    let base_ms = (500u64 << shift).min(8_000);
    Duration::from_millis(base_ms + jitter_fraction_ms(base_ms, attempt))
}

/// The wait before retry 0, 1, 2, ...: 1s, 2s, 4s, ..., up to `max_wait`, plus jitter.
fn growing_backoff(retry: u32, max_wait: Duration) -> Duration {
    let base_ms = (1_000u64 << retry.min(4)).min(max_wait.as_millis() as u64);
    Duration::from_millis(base_ms + jitter_fraction_ms(base_ms, retry + 1))
}

fn connectivity_backoff(connectivity_attempt: u32, window: Duration) -> Duration {
    let max_wait = (window / 8).clamp(Duration::from_millis(50), Duration::from_secs(10));
    growing_backoff(connectivity_attempt, max_wait)
}

pub(crate) fn connectivity_recovery_window() -> Duration {
    if let Ok(raw) = std::env::var(CONNECTIVITY_RECOVERY_WINDOW_ENV)
        && let Ok(secs) = raw.trim().parse::<u64>()
    {
        return Duration::from_secs(secs);
    }
    DEFAULT_CONNECTIVITY_RECOVERY_WINDOW
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct RetryPolicyConfig {
    pub(crate) capacity_budget: Duration,
    pub(crate) connectivity_window: Duration,
    pub(crate) outage_budget: Duration,
}

impl Default for RetryPolicyConfig {
    fn default() -> Self {
        Self {
            capacity_budget: CAPACITY_BUDGET,
            connectivity_window: connectivity_recovery_window(),
            outage_budget: OUTAGE_BUDGET,
        }
    }
}

fn publish_retry_notice(session_id: Option<&str>, notice: String) {
    let activity = rayucode_base::bus::UiActivity::background(
        session_id.map(str::to_string),
        "",
        Some(notice),
    );
    rayucode_base::bus::Bus::global().publish(rayucode_base::bus::BusEvent::UiActivity(activity));
}

/// How much of its outage budget one request has used up.
#[derive(Default)]
struct OutageWait {
    spent: Duration,
    retries: u32,
}

impl OutageWait {
    /// Sleeps until the next try is due, or returns `false` at once when that
    /// sleep would end after `budget`. `tried_for` is how long the try that
    /// ended in `error` took. The first one is free: the budget starts when it
    /// fails.
    async fn next_try(
        &mut self,
        error: &anyhow::Error,
        tried_for: Duration,
        budget: Duration,
        session_id: Option<&str>,
    ) -> bool {
        if self.retries > 0 {
            self.spent += tried_for;
        }
        let wait = growing_backoff(self.retries, OUTAGE_MAX_WAIT);
        if self.spent + wait > budget {
            return false;
        }
        self.spent += wait;
        self.retries += 1;
        let wait_secs = wait.as_secs().max(1);
        publish_retry_notice(
            session_id,
            format!("Service interrupted — retrying in {wait_secs}s..."),
        );
        rayucode_base::logging::warn(&format!(
            "Rayu gateway outage (retry #{}, {:.1}s of {}s used); retrying in {:.2}s on fresh connection: {}",
            self.retries,
            self.spent.as_secs_f64(),
            budget.as_secs(),
            wait.as_secs_f64(),
            error.to_string().lines().next().unwrap_or("")
        ));
        tokio::time::sleep(wait).await;
        true
    }
}

/// Opens the first attempt, replaying transient send failures, recovering
/// through temporary connectivity drops across the configured recovery window,
/// and waiting out gateway capacity answers and gateway outages (each bounded
/// independently, by [`CAPACITY_BUDGET`] and [`OUTAGE_BUDGET`]).
pub(crate) async fn open_with_retry(
    open: &OpenFn,
    session_id: Option<&str>,
) -> Result<(EventStream, u32)> {
    open_with_retry_config(open, session_id, RetryPolicyConfig::default()).await
}

pub(crate) async fn open_with_retry_config(
    open: &OpenFn,
    session_id: Option<&str>,
    config: RetryPolicyConfig,
) -> Result<(EventStream, u32)> {
    let mut attempt = 1u32;
    let mut saw_http2_error = false;
    let mut used_fresh_retry = false;
    let mut retried = false;
    let mut capacity_spent = Duration::ZERO;
    let mut connectivity_started: Option<std::time::Instant> = None;
    let mut connectivity_attempts = 0u32;
    let mut outage = OutageWait::default();
    loop {
        let mode = if attempt > 1 || used_fresh_retry {
            transport_mode_for_retry(attempt.max(2), saw_http2_error)
        } else {
            RetryTransportMode::Pooled
        };
        let tried_at = tokio::time::Instant::now();
        match open(mode).await {
            Ok(stream) => {
                if retried {
                    publish_retry_notice(
                        session_id,
                        "Connection restored — continuing...".to_string(),
                    );
                }
                return Ok((stream, attempt));
            }
            Err(error) if capacity_wait(&error).is_some() => {
                let wait = capacity_wait(&error).unwrap_or(CAPACITY_DEFAULT_WAIT);
                if capacity_spent + wait > config.capacity_budget {
                    return Err(error);
                }
                capacity_spent += wait;
                retried = true;
                let wait_secs = wait.as_secs().max(1);
                publish_retry_notice(
                    session_id,
                    format!("Gateway busy — retrying in {wait_secs}s..."),
                );
                rayucode_base::logging::warn(&format!(
                    "Rayu gateway at capacity; retrying in {:.1}s (waited {:.1}s of {}s): {}",
                    wait.as_secs_f64(),
                    capacity_spent.as_secs_f64(),
                    config.capacity_budget.as_secs(),
                    error.to_string().lines().next().unwrap_or_default()
                ));
                tokio::time::sleep(wait).await;
                used_fresh_retry = true;
            }
            Err(error)
                if !config.connectivity_window.is_zero() && is_connectivity_send_error(&error) =>
            {
                let started = *connectivity_started.get_or_insert_with(std::time::Instant::now);
                let elapsed = started.elapsed();
                let wait = connectivity_backoff(connectivity_attempts, config.connectivity_window);
                if elapsed + wait >= config.connectivity_window {
                    return Err(error);
                }
                connectivity_attempts = connectivity_attempts.saturating_add(1);
                retried = true;
                let wait_secs = wait.as_secs().max(1);
                publish_retry_notice(
                    session_id,
                    format!("Connection temporarily unavailable — retrying in {wait_secs}s..."),
                );
                rayucode_base::logging::warn(&format!(
                    "Rayu gateway unreachable (connect retry #{connectivity_attempts}, elapsed {:.1}s/{}s); retrying in {:.2}s on fresh connection: {error:#}",
                    elapsed.as_secs_f64(),
                    config.connectivity_window.as_secs(),
                    wait.as_secs_f64(),
                ));
                tokio::time::sleep(wait).await;
                used_fresh_retry = true;
            }
            Err(error) if is_gateway_outage(&error) => {
                let tried_for = tried_at.elapsed();
                if !outage
                    .next_try(&error, tried_for, config.outage_budget, session_id)
                    .await
                {
                    return Err(error);
                }
                retried = true;
                used_fresh_retry = true;
            }
            Err(error) if attempt < MAX_ATTEMPTS && is_retryable_error(&error) => {
                let error_text = format!("{error:#}");
                saw_http2_error |= is_http2_transport_error(&error_text);
                retried = true;
                let wait = credential_refresh_wait(&error)
                    .map(|d| d.min(TRANSIENT_CAPACITY_MAX_RETRY_AFTER))
                    .unwrap_or_else(|| backoff(attempt));
                let wait_secs = wait.as_secs().max(1);
                if error
                    .chain()
                    .any(|e| e.is::<TransientCredentialRefreshError>())
                {
                    publish_retry_notice(
                        session_id,
                        format!("Renewing Rayu session — retrying in {wait_secs}s..."),
                    );
                } else {
                    publish_retry_notice(
                        session_id,
                        format!(
                            "Connection interrupted — retrying ({}/{})...",
                            attempt + 1,
                            MAX_ATTEMPTS
                        ),
                    );
                }
                rayucode_base::logging::warn(&format!(
                    "Rayu gateway send failed (attempt {attempt}/{MAX_ATTEMPTS}, next_mode={:?}); retrying in {:.2}s: {error_text}",
                    transport_mode_for_retry(attempt + 1, saw_http2_error),
                    wait.as_secs_f64()
                ));
                tokio::time::sleep(wait).await;
                attempt += 1;
            }
            Err(error) => return Err(error),
        }
    }
}

struct State {
    inner: EventStream,
    open: OpenFn,
    attempt: u32,
    saw_http2_error: bool,
    /// Whether this attempt already yielded content the consumer accumulates
    /// (text, thinking, tools, charge). Phase notices and usage counters do
    /// not count: the turn overwrites usage with each new value.
    saw_output: bool,
    ended: bool,
    done: bool,
    /// Time spent waiting out gateway capacity during replays.
    capacity_spent: Duration,
    /// Time spent waiting out a gateway outage during replays.
    outage: OutageWait,
    /// Session that is told about such a wait.
    session_id: Option<String>,
    /// Events to yield before polling `inner` again (rollback/phase notices).
    queued: std::collections::VecDeque<Result<StreamEvent>>,
}

impl State {
    /// Replays the request. Returns the terminal error when replay is no
    /// longer possible.
    async fn replay(&mut self, mut cause: String) -> Option<anyhow::Error> {
        self.saw_http2_error |= is_http2_transport_error(&cause);
        let mut skip_backoff = false;
        let mut next_wait_override: Option<Duration> = None;
        loop {
            if !skip_backoff {
                let wait = next_wait_override
                    .take()
                    .unwrap_or_else(|| backoff(self.attempt));
                rayucode_base::logging::warn(&format!(
                    "Rayu gateway stream failed (attempt {}/{MAX_ATTEMPTS}, partial_output={}, next_mode={:?}); replaying request in {:.2}s: {cause}",
                    self.attempt,
                    self.saw_output,
                    transport_mode_for_retry(self.attempt + 1, self.saw_http2_error),
                    wait.as_secs_f64(),
                ));
                tokio::time::sleep(wait).await;
            }
            skip_backoff = false;
            self.attempt += 1;
            let mode = transport_mode_for_retry(self.attempt, self.saw_http2_error);
            let tried_at = tokio::time::Instant::now();
            match (self.open)(mode).await {
                Ok(stream) => {
                    self.inner = stream;
                    let event = if self.saw_output {
                        StreamEvent::RetryRollback {
                            attempt: self.attempt,
                            max: MAX_ATTEMPTS,
                        }
                    } else {
                        StreamEvent::ConnectionPhase {
                            phase: ConnectionPhase::Retrying {
                                attempt: self.attempt,
                                max: MAX_ATTEMPTS,
                            },
                        }
                    };
                    self.saw_output = false;
                    self.queued.push_back(Ok(event));
                    return None;
                }
                // The replay landed on an outage and the consumer holds no
                // output: wait it out (its own budget) without spending a
                // transport attempt.
                Err(error) if !self.saw_output && is_gateway_outage(&error) => {
                    let tried_for = tried_at.elapsed();
                    let session_id = self.session_id.as_deref();
                    if !self
                        .outage
                        .next_try(&error, tried_for, OUTAGE_BUDGET, session_id)
                        .await
                    {
                        return Some(error);
                    }
                    self.attempt -= 1;
                    skip_backoff = true;
                }
                // Keep `saw_output`: the consumer still holds the partial
                // output from the earlier attempt.
                Err(error) if self.attempt < MAX_ATTEMPTS && is_retryable_error(&error) => {
                    cause = format!("{error:#}");
                    self.saw_http2_error |= is_http2_transport_error(&cause);
                    next_wait_override = credential_refresh_wait(&error)
                        .map(|d| d.min(TRANSIENT_CAPACITY_MAX_RETRY_AFTER));
                }
                // The replay landed on a full gateway: wait out capacity (its
                // own budget) without spending a transport attempt.
                Err(error) if capacity_wait(&error).is_some() => {
                    let wait = capacity_wait(&error).unwrap_or(CAPACITY_DEFAULT_WAIT);
                    if self.capacity_spent + wait > CAPACITY_BUDGET {
                        return Some(error);
                    }
                    self.capacity_spent += wait;
                    rayucode_base::logging::warn(&format!(
                        "Rayu gateway at capacity during replay; retrying in {:.1}s (waited {:.1}s of {}s): {}",
                        wait.as_secs_f64(),
                        self.capacity_spent.as_secs_f64(),
                        CAPACITY_BUDGET.as_secs(),
                        error.to_string().lines().next().unwrap_or("")
                    ));
                    tokio::time::sleep(wait).await;
                    // Retry the same attempt number immediately after the capacity wait.
                    self.attempt -= 1;
                    skip_backoff = true;
                    cause = format!("{error:#}");
                }
                Err(error) => return Some(error),
            }
        }
    }
}

/// Wraps an open stream so transient mid-stream faults replay the request.
pub(crate) fn transport_retry_stream(
    inner: EventStream,
    open: OpenFn,
    attempt: u32,
    session_id: Option<String>,
) -> EventStream {
    let state = State {
        inner,
        open,
        attempt,
        saw_http2_error: false,
        saw_output: false,
        ended: false,
        done: false,
        capacity_spent: Duration::ZERO,
        outage: OutageWait::default(),
        session_id,
        queued: Default::default(),
    };
    Box::pin(futures::stream::unfold(state, |mut state| async move {
        loop {
            if let Some(item) = state.queued.pop_front() {
                return Some((item, state));
            }
            if state.done {
                return None;
            }
            match state.inner.next().await {
                None => return None,
                Some(Ok(event)) => {
                    if let StreamEvent::Error { message, .. } = &event
                        && !state.ended
                        && state.attempt < MAX_ATTEMPTS
                        && is_retryable_stream_event(message)
                    {
                        let cause = message.clone();
                        if let Some(error) = state.replay(cause).await {
                            state.done = true;
                            return Some((Err(error), state));
                        }
                        continue;
                    }
                    if !matches!(
                        event,
                        StreamEvent::ConnectionPhase { .. }
                            | StreamEvent::RetryRollback { .. }
                            | StreamEvent::TokenUsage { .. }
                    ) {
                        state.saw_output = true;
                    }
                    if matches!(event, StreamEvent::MessageEnd { .. }) {
                        state.ended = true;
                    }
                    return Some((Ok(event), state));
                }
                Some(Err(error)) => {
                    if state.ended && is_retryable_error(&error) {
                        // The message already finished; a connection that
                        // drops afterwards loses nothing.
                        rayucode_base::logging::warn(&format!(
                            "Rayu gateway connection dropped after message end; treating the stream as complete: {error:#}"
                        ));
                        return None;
                    }
                    if !state.ended && state.attempt < MAX_ATTEMPTS && is_retryable_error(&error) {
                        if let Some(error) = state.replay(format!("{error:#}")).await {
                            state.done = true;
                            return Some((Err(error), state));
                        }
                        continue;
                    }
                    state.done = true;
                    return Some((Err(error), state));
                }
            }
        }
    }))
}
