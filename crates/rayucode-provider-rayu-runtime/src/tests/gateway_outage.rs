//! A gateway that is down for a while (502, 504, 520-524) is waited out within
//! a budget of time. Most of these tests pause the clock, so the waits take no
//! real time.

use super::*;
use rayucode_base::rayu::{RayuErrorContext, RayuGatewayError};
use tokio::time::Instant;

/// What `complete_once` returns when Cloudflare or the gateway answers `status`.
fn outage(status: u16, request_id: &str) -> anyhow::Error {
    retry::TransientGatewayError(RayuGatewayError::from_http_response(
        status,
        &format!("error code: {status}"),
        None,
        None,
        RayuErrorContext {
            request_id: Some(request_id),
            ..Default::default()
        },
    ))
    .into()
}

/// What `complete_once` returns when every slot of the gateway is taken.
fn busy(retry_after_secs: u64) -> anyhow::Error {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(reqwest::header::RETRY_AFTER, retry_after_secs.into());
    let error = RayuGatewayError::from_http_response(
        503,
        r#"{"reason":"gateway_capacity"}"#,
        None,
        None,
        RayuErrorContext::default(),
    );
    let retry_after = rayucode_provider_core::retry_after::retry_after(&headers);
    retry::CapacityError::from_gateway(error, retry_after).into()
}

/// A connection that is cut while the answer is on its way.
fn cut_off() -> anyhow::Error {
    anyhow::anyhow!("Rayu gateway stream transport error: error decoding response body")
}

fn answer(text: &str) -> EventStream {
    stream_of(vec![
        Ok(StreamEvent::TextDelta(text.into())),
        Ok(StreamEvent::MessageEnd {
            stop_reason: Some("end_turn".into()),
        }),
    ])
}

/// A stand-in for the gateway. `reply` answers try number 1, 2, 3, ...
struct Gateway {
    open: retry::OpenFn,
    tries: Arc<Mutex<Vec<(Instant, retry::RetryTransportMode)>>>,
}

impl Gateway {
    fn new<F, R>(reply: F) -> Self
    where
        F: Fn(usize) -> R + Send + Sync + 'static,
        R: Future<Output = Result<EventStream>> + Send + 'static,
    {
        let tries = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&tries);
        let open: retry::OpenFn = Arc::new(move |mode| {
            let mut log = log.lock().unwrap();
            log.push((Instant::now(), mode));
            Box::pin(reply(log.len()))
        });
        Self { open, tries }
    }

    /// Down for `duration` from now on, then it answers `text`.
    fn down_for(duration: Duration, text: &'static str) -> Self {
        let started = Instant::now();
        Self::new(move |_| async move {
            if started.elapsed() < duration {
                Err(outage(502, "rv2_down"))
            } else {
                Ok(answer(text))
            }
        })
    }

    /// Never comes back. Every try takes `tried_for` to fail.
    fn down_for_good(status: u16, tried_for: Duration) -> Self {
        Self::new(move |number| async move {
            tokio::time::sleep(tried_for).await;
            Err(outage(status, &format!("rv2_try_{number}")))
        })
    }

    fn tries(&self) -> usize {
        self.tries.lock().unwrap().len()
    }
}

/// The status notices `session_id` got since `events` was subscribed.
fn notices(
    events: &mut tokio::sync::broadcast::Receiver<rayucode_base::bus::BusEvent>,
    session_id: &str,
) -> Vec<String> {
    use tokio::sync::broadcast::error::TryRecvError;
    let mut notices = Vec::new();
    loop {
        match events.try_recv() {
            Ok(rayucode_base::bus::BusEvent::UiActivity(activity))
                if activity.session_id.as_deref() == Some(session_id) =>
            {
                notices.extend(activity.status_notice);
            }
            Ok(_) | Err(TryRecvError::Lagged(_)) => {}
            Err(_) => return notices,
        }
    }
}

fn gateway_error(error: &anyhow::Error) -> &RayuGatewayError {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<RayuGatewayError>())
        .expect("the gateway's own error must stay on the chain")
}

#[tokio::test(start_paused = true)]
async fn a_gateway_that_is_down_for_40_seconds_does_not_end_the_turn() {
    let gateway = Gateway::down_for(Duration::from_secs(40), "back again");
    let (stream, attempt) = retry::open_with_retry(&gateway.open, None)
        .await
        .expect("an outage shorter than the budget must be waited out");
    let events: Vec<StreamEvent> = stream.map(|item| item.unwrap()).collect().await;
    assert_eq!(joined_text(&events), "back again");
    assert_eq!(attempt, 1, "an outage spends no transport attempt");

    let tries = gateway.tries.lock().unwrap();
    let waits: Vec<Duration> = tries.windows(2).map(|two| two[1].0 - two[0].0).collect();
    assert_eq!(waits.len(), 6, "{waits:?}");
    for (wait, seconds) in waits.iter().zip([1, 2, 4, 8, 15, 15]) {
        // Up to a quarter of jitter on top. Timers have a resolution of 1ms.
        let base = Duration::from_secs(seconds);
        let longest = base * 5 / 4 + Duration::from_millis(2);
        assert!((base..=longest).contains(wait), "{waits:?}");
    }
    assert!(
        tries[1..]
            .iter()
            .all(|(_, mode)| *mode == retry::RetryTransportMode::Fresh),
        "every retry needs a connection of its own"
    );
}

#[tokio::test(start_paused = true)]
async fn an_outage_longer_than_the_budget_ends_with_the_error_of_the_last_try() {
    let gateway = Gateway::down_for_good(502, Duration::ZERO);
    let started = Instant::now();
    let error = retry::open_with_retry(&gateway.open, None)
        .await
        .err()
        .expect("the turn must end once the budget is used up");

    let elapsed = started.elapsed();
    let longest_wait = Duration::from_secs(19);
    assert!(elapsed > retry::OUTAGE_BUDGET - longest_wait, "{elapsed:?}");
    assert!(
        elapsed < retry::OUTAGE_BUDGET + Duration::from_millis(100),
        "no wait may end after the budget: {elapsed:?}"
    );
    let tries = gateway.tries();
    assert!((8..=10).contains(&tries), "{tries} tries");
    assert_eq!(gateway_error(&error).status, Some(502));
    assert_eq!(
        gateway_error(&error).request_id,
        Some(format!("rv2_try_{tries}"))
    );
    assert!(
        error
            .to_string()
            .starts_with("Rayu gateway upstream error (HTTP 502): error code: 502"),
        "{error}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_gateway_that_takes_long_to_fail_gets_few_tries() {
    // Cloudflare gives up on a gateway that says nothing after 100 seconds.
    for (seconds, tries) in [(30, 4), (100, 2)] {
        let gateway = Gateway::down_for_good(524, Duration::from_secs(seconds));
        let error = retry::open_with_retry(&gateway.open, None)
            .await
            .err()
            .expect("the turn must end once the budget is used up");
        assert_eq!(gateway_error(&error).status, Some(524));
        assert_eq!(gateway.tries(), tries, "{seconds} seconds for each try");
    }
}

#[tokio::test(start_paused = true)]
async fn an_outage_and_a_busy_gateway_do_not_use_up_each_others_budget() {
    // 30 to 38 seconds of outage, 60 of capacity, 15 to 19 of outage: longer
    // than the outage budget in sum, and all the capacity budget there is.
    let gateway = Gateway::new(|number| async move {
        match number {
            1..=5 | 7 => Err(outage(502, "rv2_down")),
            6 => Err(busy(60)),
            _ => Ok(answer("both are over")),
        }
    });
    let started = Instant::now();
    let policy = retry::RetryPolicyConfig {
        capacity_budget: Duration::from_secs(60),
        ..Default::default()
    };
    let (stream, _attempt) = retry::open_with_retry_config(&gateway.open, None, policy)
        .await
        .expect("each of the two waits has a budget of its own");
    let events: Vec<StreamEvent> = stream.map(|item| item.unwrap()).collect().await;
    assert_eq!(joined_text(&events), "both are over");
    assert!(started.elapsed() > retry::OUTAGE_BUDGET);
}

#[tokio::test(start_paused = true)]
async fn a_cancel_during_the_wait_takes_effect_at_once() {
    let gateway = Gateway::down_for_good(502, Duration::ZERO);
    let started = Instant::now();
    // A cancelled turn drops the request. Here that happens in the third wait,
    // which lasts from about second 3 to second 7.
    let request = retry::open_with_retry(&gateway.open, None);
    let cancelled = tokio::time::timeout(Duration::from_secs(5), request).await;
    assert!(cancelled.is_err(), "the outage was still being waited out");
    assert!(started.elapsed() < Duration::from_millis(5_100));

    tokio::time::sleep(retry::OUTAGE_BUDGET).await;
    assert_eq!(gateway.tries(), 3, "no try after the cancel");
}

#[tokio::test(start_paused = true)]
async fn the_user_is_told_that_the_service_is_interrupted_and_when_it_is_back() {
    let mut events = rayucode_base::bus::Bus::global().subscribe();
    let session_id = "session-outage-before-the-stream";
    let gateway = Gateway::down_for(Duration::from_secs(2), "back again");
    let opened = retry::open_with_retry(&gateway.open, Some(session_id)).await;
    assert!(opened.is_ok(), "a short outage must be waited out");
    assert_eq!(
        notices(&mut events, session_id),
        [
            "Service interrupted — retrying in 1s...",
            "Service interrupted — retrying in 2s...",
            "Connection restored — continuing...",
        ]
    );
}

/// The gateway restarts while it holds a request that has no output yet: the
/// connection is cut, and the replays find it down.
#[tokio::test(start_paused = true)]
async fn an_outage_during_a_replay_is_waited_out_while_there_is_no_output() {
    let mut events = rayucode_base::bus::Bus::global().subscribe();
    let session_id = "session-outage-in-a-replay";
    let gateway = Gateway::down_for(Duration::from_secs(20), "second answer");
    let stream = retry::transport_retry_stream(
        stream_of(vec![Err(cut_off())]),
        Arc::clone(&gateway.open),
        // Only the last transport attempt is left.
        retry::MAX_ATTEMPTS - 1,
        Some(session_id.to_string()),
    );
    let received: Vec<StreamEvent> = stream.map(|item| item.unwrap()).collect().await;
    assert!(
        matches!(
            received[0],
            StreamEvent::ConnectionPhase {
                phase: rayucode_message_types::ConnectionPhase::Retrying { attempt: 3, max: 3 }
            }
        ),
        "nothing to roll back, and one attempt spent: {received:?}"
    );
    assert_eq!(joined_text(&received), "second answer");
    assert_eq!(
        notices(&mut events, session_id)[..2],
        [
            "Service interrupted — retrying in 1s...",
            "Service interrupted — retrying in 2s...",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn an_outage_after_output_has_started_still_ends_after_three_attempts() {
    let gateway = Gateway::down_for_good(502, Duration::ZERO);
    let started = Instant::now();
    let stream = retry::transport_retry_stream(
        stream_of(vec![
            Ok(StreamEvent::TextDelta("half an ".into())),
            Err(cut_off()),
        ]),
        Arc::clone(&gateway.open),
        1,
        None,
    );
    let mut items: Vec<_> = stream.collect().await;
    assert_eq!(items.len(), 2);
    let error = items.pop().unwrap().expect_err("the outage must surface");
    assert_eq!(
        gateway_error(&error).request_id.as_deref(),
        Some("rv2_try_2")
    );
    assert_eq!(gateway.tries(), 2, "the second and the third attempt");
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn an_exhausted_504_keeps_the_gateway_error_and_the_id_of_its_request() {
    let test = test_env();
    let timeout = (
        "504 Gateway Timeout",
        r#"{"error":{"message":"upstream timeout"}}"#.to_string(),
    );
    let (address, server) = spawn_mock(vec![timeout.clone(), timeout]);
    let provider = api_key_provider(&test, address);
    let open: retry::OpenFn = Arc::new(move |mode| {
        let provider = provider.clone();
        Box::pin(async move {
            let messages = Arc::new(user_message("hi"));
            let logical_id = Arc::new(new_request_id());
            provider
                .open_attempt(
                    messages,
                    Arc::default(),
                    Arc::default(),
                    Arc::default(),
                    logical_id,
                    mode,
                )
                .await
        })
    });
    // Enough for the first wait of one second, not for the second one.
    let policy = retry::RetryPolicyConfig {
        outage_budget: Duration::from_millis(1_300),
        ..Default::default()
    };
    let error = retry::open_with_retry_config(&open, None, policy)
        .await
        .err()
        .expect("an exhausted 504 must surface");

    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 2);
    let request_id = requests[1].header("x-rayu-request-id").unwrap();
    assert_eq!(
        gateway_error(&error).request_id.as_deref(),
        Some(request_id)
    );
    let shown = error.to_string();
    assert!(shown.contains("HTTP 504"), "{shown}");
    assert!(
        shown.contains(&format!("request_id: {request_id}")),
        "{shown}"
    );
}

#[tokio::test]
async fn a_502_that_no_wait_can_fix_is_shown_at_once() {
    let test = test_env();
    let answers = [
        // The admin's own message about a model.
        (
            "",
            r#"{"type":"error","error":{"type":"provider_unavailable","message":"Maintenance until 15:00 UTC.","rayu_custom":true}}"#,
        ),
        (
            "",
            r#"{"error":{"message":"this route is gone"},"transient":false}"#,
        ),
        ("x-should-retry: false\r\n", "error code: 502"),
    ];
    let (address, server) = spawn_mock_with_headers(
        answers
            .iter()
            .map(|(headers, body)| ("502 Bad Gateway", *headers, body.to_string()))
            .collect(),
    );
    let provider = api_key_provider(&test, address);
    for expected in [
        "Maintenance until 15:00 UTC",
        "this route is gone",
        "error code: 502",
    ] {
        let error = provider
            .complete(&user_message("hi"), &[], "", None)
            .await
            .err()
            .expect("an error that stays must surface");
        assert!(error.to_string().contains(expected), "{error}");
    }
    // A retry would also have taken the answer meant for the next request.
    assert_eq!(server.join().unwrap().len(), answers.len());
}
