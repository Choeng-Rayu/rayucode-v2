//! Interactive Rayu account login via a loopback browser redirect.
//!
//! Mirrors rayu-cli's `loginRayu`:
//!   1. start a loopback HTTP server on 127.0.0.1:<ephemeral port>;
//!   2. open the browser to `{web}/cli-login?port=<port>&state=<state>`;
//!   3. the website signs the user in and redirects the browser to
//!      `http://127.0.0.1:<port>/callback?code=<code>&state=<state>`;
//!   4. verify state, exchange the one-time code at `POST {api}/cli/token`
//!      (`/vscode/token` or `/desktop/token` when the engine runs as that
//!      product, so the backend records which product signed in);
//!   5. persist the session (0600).
//!
//! VS Code and Desktop open the same loopback page with `client=<product>`;
//! the website then mints a code bound to that product. The CLI's URL and
//! endpoint are exactly what they always were.
//!
//! Binding explicitly to 127.0.0.1 (IPv4) matches the website's redirect and
//! avoids the "localhost resolves to ::1" mismatch on IPv6-first systems.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::session::{RayuSession, RayuSessionUser, write_session_for};
use super::urls::{api_base, web_base};
use rayucode_core::product::Product;

const LOGIN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const CALLBACK_READ_TIMEOUT: Duration = Duration::from_secs(5);

pub struct RayuLoginOptions {
    /// Do not launch a browser; the user opens the printed URL themselves.
    pub no_browser: bool,
    /// Print the login URL to the terminal.
    pub print_auth_url: bool,
    /// A pre-captured callback URL (manual flow). When set, no loopback
    /// server is started; the code/state pair is exchanged directly and the
    /// backend verifies their binding.
    pub callback_url: Option<String>,
}

/// An initialized loopback Rayu OAuth login session.
///
/// Split into `prepare()` + `wait_and_exchange()` so interactive UIs (such as
/// the pre-UI setup screen and in-TUI `/login rayu`) can immediately render the
/// exact `{web}/cli-login?port=<port>&state=<state>` URL while waiting for the
/// browser redirect (and cancel cleanly by dropping/aborting the future).
pub struct PreparedRayuLogin {
    listener: tokio::net::TcpListener,
    state: String,
    url: String,
    product: Product,
}

impl PreparedRayuLogin {
    /// Synchronously bind an ephemeral loopback listener on `127.0.0.1:0` inside
    /// an active Tokio runtime so synchronous UI callers can display the exact
    /// sign-in URL immediately before spawning `wait_and_exchange`.
    pub fn prepare_sync() -> Result<Self> {
        Self::prepare_sync_for(Product::current())
    }

    /// Synchronously bind an ephemeral loopback listener for `product`.
    pub fn prepare_sync_for(product: Product) -> Result<Self> {
        if tokio::runtime::Handle::try_current().is_err() {
            anyhow::bail!("Rayu login requires an active Tokio runtime");
        }
        let state = new_state();
        let std_listener = std::net::TcpListener::bind("127.0.0.1:0")
            .context("Could not start the Rayu login callback server on 127.0.0.1")?;
        std_listener.set_nonblocking(true)?;
        let listener = tokio::net::TcpListener::from_std(std_listener)
            .context("Could not register Rayu login callback listener with Tokio")?;
        let port = listener.local_addr()?.port();
        let url = build_login_url(&web_base(), port, &state, product);
        Ok(Self {
            listener,
            state,
            url,
            product,
        })
    }

    /// Bind an ephemeral loopback listener on `127.0.0.1:0` and build the login URL.
    pub async fn prepare() -> Result<Self> {
        Self::prepare_for(Product::current()).await
    }

    /// Bind an ephemeral loopback listener on `127.0.0.1:0` for `product`.
    pub async fn prepare_for(product: Product) -> Result<Self> {
        let state = new_state();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .context("Could not start the Rayu login callback server on 127.0.0.1")?;
        let port = listener.local_addr()?.port();
        let url = build_login_url(&web_base(), port, &state, product);
        Ok(Self {
            listener,
            state,
            url,
            product,
        })
    }

    /// Exact website sign-in URL bound to this loopback listener.
    pub fn auth_url(&self) -> &str {
        &self.url
    }

    /// Best-effort open the sign-in URL in the system browser.
    pub fn open_browser(&self) {
        crate::companion_client::open_url(&self.url);
    }

    /// Wait for the loopback redirect (up to 5 minutes) and exchange the code
    /// for a persisted Rayu session.
    pub async fn wait_and_exchange(self) -> Result<RayuSessionUser> {
        let code = tokio::time::timeout(
            LOGIN_TIMEOUT,
            wait_for_callback(&self.listener, &self.state),
        )
        .await
        .map_err(|_| anyhow!("Rayu login timed out (5 minutes)."))??;
        exchange_code_for(self.product, &code, &self.state).await
    }
}

/// Exchange a manually pasted callback URL (for SSH / headless browsers) into
/// a persisted Rayu session for the running product.
pub async fn exchange_callback_url(callback_url: &str) -> Result<RayuSessionUser> {
    exchange_callback_url_for(Product::current(), callback_url).await
}

/// Exchange a manually pasted callback URL for `product`.
pub async fn exchange_callback_url_for(
    product: Product,
    callback_url: &str,
) -> Result<RayuSessionUser> {
    let (code, state) = parse_callback_url(callback_url)?;
    exchange_code_for(product, &code, &state).await
}

/// Build the website login URL the browser is pointed at. Pure (testable).
pub(super) fn build_login_url(
    web_base_url: &str,
    port: u16,
    state: &str,
    product: Product,
) -> String {
    let mut url = url::Url::parse(&format!("{}/cli-login", web_base_url.trim_end_matches('/')))
        .expect("validated web base");
    {
        let mut query = url.query_pairs_mut();
        query
            .append_pair("port", &port.to_string())
            .append_pair("state", state);
        if product != Product::Cli {
            query.append_pair("client", product.as_str());
        }
    }
    url.to_string()
}

/// Backend endpoint that redeems a one-time code for `product`. Codes are
/// bound to the product that requested them, so this must match the
/// `client` the login page was opened with.
pub(super) fn token_endpoint(product: Product) -> &'static str {
    match product {
        Product::Cli => "/cli/token",
        Product::Vscode => "/vscode/token",
        Product::Desktop => "/desktop/token",
    }
}

fn new_state() -> String {
    let bytes: [u8; 16] = rand::random();
    hex::encode(bytes)
}

/// Run the interactive login for the running product. Resolves with the
/// signed-in user on success. Errors on timeout, redirect/state failure, or
/// token exchange failure.
pub async fn login(opts: RayuLoginOptions) -> Result<RayuSessionUser> {
    login_for(Product::current(), opts).await
}

/// Run the interactive login for `product`.
pub async fn login_for(product: Product, opts: RayuLoginOptions) -> Result<RayuSessionUser> {
    if let Some(callback_url) = opts.callback_url.as_deref() {
        return exchange_callback_url_for(product, callback_url).await;
    }
    let prepared = PreparedRayuLogin::prepare_for(product).await?;
    if opts.print_auth_url {
        crate::terminal_println!("Open this URL to sign in to Rayu:\n{}", prepared.auth_url());
    }
    if !opts.no_browser {
        prepared.open_browser();
    }
    prepared.wait_and_exchange().await
}

/// Parse `code` and `state` from a pasted callback URL (manual flow).
fn parse_callback_url(input: &str) -> Result<(String, String)> {
    let trimmed = input.trim();
    let url = url::Url::parse(trimmed)
        .or_else(|_| url::Url::parse(&format!("http://127.0.0.1{trimmed}")))
        .map_err(|_| anyhow!("Paste the full callback URL from the browser address bar."))?;
    let mut code = None;
    let mut state = None;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "code" => code = Some(value.into_owned()),
            "state" => state = Some(value.into_owned()),
            _ => {}
        }
    }
    let code = code.filter(|value| !value.is_empty()).ok_or_else(|| {
        anyhow!(
            "The callback URL contains no authorization code. Copy the full URL after signing in."
        )
    })?;
    let state = state
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow!("The callback URL contains no state parameter."))?;
    Ok((code, state))
}

async fn read_request_line<R>(reader: &mut BufReader<R>) -> Result<Option<String>>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut line = String::new();
    match tokio::time::timeout(CALLBACK_READ_TIMEOUT, reader.read_line(&mut line)).await {
        Ok(Ok(0)) => Ok(None),
        Ok(Ok(_)) => Ok(Some(line)),
        Ok(Err(error)) => Err(error.into()),
        Err(_) => Ok(None),
    }
}

async fn drain_headers<R>(reader: &mut BufReader<R>) -> Result<bool>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut line = String::new();
    loop {
        line.clear();
        match tokio::time::timeout(CALLBACK_READ_TIMEOUT, reader.read_line(&mut line)).await {
            Ok(Ok(0)) => return Ok(false),
            Ok(Ok(_)) if line.trim().is_empty() => return Ok(true),
            Ok(Ok(_)) => {}
            Ok(Err(error)) => return Err(error.into()),
            Err(_) => return Ok(false),
        }
    }
}

fn http_response(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// Wait for the website's redirect on the loopback listener. Probes without
/// a code (favicon, prefetch) get a 204 and are ignored; a state mismatch is
/// a possible CSRF and aborts the flow.
pub(super) async fn wait_for_callback(
    listener: &tokio::net::TcpListener,
    expected_state: &str,
) -> Result<String> {
    loop {
        let (stream, _) = listener.accept().await?;
        let (reader, mut writer) = stream.into_split();
        let mut reader = BufReader::new(reader);
        let Some(request_line) = read_request_line(&mut reader).await? else {
            continue;
        };
        if !drain_headers(&mut reader).await? {
            continue;
        }
        let Some(path) = request_line.split_whitespace().nth(1) else {
            continue;
        };
        let Ok(url) = url::Url::parse(&format!("http://127.0.0.1{path}")) else {
            continue;
        };
        let mut code = None;
        let mut state = None;
        for (key, value) in url.query_pairs() {
            match key.as_ref() {
                "code" => code = Some(value.into_owned()),
                "state" => state = Some(value.into_owned()),
                _ => {}
            }
        }
        let Some(code) = code.filter(|value| !value.is_empty()) else {
            // Ignore favicon / unrelated probes that carry no code.
            let _ = writer
                .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .await;
            continue;
        };
        if state.as_deref() != Some(expected_state) {
            let _ = writer
                .write_all(http_response("400 Bad Request", "Invalid state parameter.").as_bytes())
                .await;
            bail!("OAuth state mismatch (possible CSRF). Please try signing in again.");
        }
        let body = format!(
            "<html><body style=\"font-family:sans-serif\"><h3>Signed in to Rayu.</h3><p>You can close this tab and return to your terminal.</p><p>View your dashboard: <a href=\"{}\" target=\"_blank\">here</a></p></body></html>",
            super::urls::account_url()
        );
        let _ = writer
            .write_all(http_response("200 OK", &body).as_bytes())
            .await;
        return Ok(code);
    }
}

/// Exchange the one-time code for Rayu tokens and persist the session for the
/// running product.
#[allow(dead_code)]
pub(super) async fn exchange_code(code: &str, state: &str) -> Result<RayuSessionUser> {
    exchange_code_for(Product::current(), code, state).await
}

/// Exchange the one-time code for Rayu tokens and persist `product`'s session.
pub(super) async fn exchange_code_for(
    product: Product,
    code: &str,
    state: &str,
) -> Result<RayuSessionUser> {
    let endpoint = token_endpoint(product);
    let response = super::http_client()
        .post(format!("{}{endpoint}", api_base()))
        .header("x-rayu-client", super::client_product_for(product))
        .json(&serde_json::json!({ "code": code, "state": state }))
        .send()
        .await
        .map_err(|_| anyhow!("Could not reach the Rayu account service to finish sign-in."))?;
    let status = response.status();
    if !status.is_success() {
        let (code, limit_header, retry_after_secs, body) =
            super::error::read_http_error_parts(response).await;
        crate::logging::warn(&format!(
            "Rayu {endpoint} exchange failed (HTTP {code}): {}",
            crate::util::truncate_str(body.trim(), 400)
        ));
        let parsed = super::error::ParsedRayuError::parse(
            Some(code),
            &body,
            limit_header.as_deref(),
            retry_after_secs,
        );
        if let Some(detail) = parsed
            .message
            .as_deref()
            .map(super::error::sanitize_custom_error_message)
            .map(|s| s.trim_end_matches('.').trim().to_string())
            .filter(|s| !s.is_empty())
        {
            bail!("Token exchange failed (HTTP {code}): {detail}. Please try signing in again.");
        }
        bail!("Token exchange failed (HTTP {code}). Please try signing in again.");
    }
    let session: RayuSession = response
        .json()
        .await
        .map_err(|_| anyhow!("The Rayu account service returned an invalid token response."))?;
    if session.access_token.is_empty() {
        bail!("The Rayu account service returned an empty access token.");
    }
    let previous_user_id = super::session::read_session_for(product).map(|s| s.user.id);
    write_session_for(product, &session).context("Could not save the Rayu session")?;
    // RayuCode Auth and Rayu API key are strictly mutually exclusive for the
    // CLI: a browser sign-in clears any saved RAYU_API_KEY in rayu.env AND any
    // in-process RAYU_API_KEY env copy so the CLI process never holds two
    // credentials (even when recovering from an invalid shell-exported key).
    // Desktop and VS Code keep their own sessions isolated from shared rayu.env.
    if product == Product::Cli {
        if let Err(err) = super::apikey::clear_saved_api_key() {
            crate::logging::warn(&format!(
                "Could not clear saved Rayu API key during CLI login: {err}"
            ));
        }
        if std::env::var_os(super::RAYU_API_KEY_ENV).is_some() {
            crate::env::remove_var(super::RAYU_API_KEY_ENV);
        }
    } else {
        super::apikey::clear_apikey_state();
    }
    super::session::clear_account_caches_for(product, previous_user_id.or(Some(session.user.id)));
    crate::auth::AuthStatus::invalidate_cache_for(product);
    Ok(session.user)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_url_carries_port_and_state() {
        let url = build_login_url("https://rayucode.com/", 43210, "abc123", Product::Cli);
        assert_eq!(
            url,
            "https://rayucode.com/cli-login?port=43210&state=abc123"
        );
    }

    #[test]
    fn non_cli_products_name_their_client_and_token_endpoint() {
        let url = build_login_url("https://rayucode.com", 1, "s", Product::Desktop);
        assert_eq!(
            url,
            "https://rayucode.com/cli-login?port=1&state=s&client=desktop"
        );
        let url = build_login_url("https://rayucode.com", 1, "s", Product::Vscode);
        assert!(url.ends_with("&client=vscode"), "{url}");
        assert_eq!(token_endpoint(Product::Cli), "/cli/token");
        assert_eq!(token_endpoint(Product::Vscode), "/vscode/token");
        assert_eq!(token_endpoint(Product::Desktop), "/desktop/token");
    }

    #[test]
    fn state_is_16_random_bytes_hex() {
        let a = new_state();
        let b = new_state();
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn callback_url_parsing_extracts_code_and_state() {
        let (code, state) =
            parse_callback_url("http://127.0.0.1:43210/callback?code=the-code&state=the-state")
                .unwrap();
        assert_eq!(code, "the-code");
        assert_eq!(state, "the-state");
        // Bare query strings are accepted too.
        let (code, state) = parse_callback_url("/callback?code=c2&state=s2").unwrap();
        assert_eq!((code.as_str(), state.as_str()), ("c2", "s2"));
        assert!(parse_callback_url("http://127.0.0.1:1/callback").is_err());
        assert!(parse_callback_url("http://127.0.0.1:1/callback?code=x").is_err());
        assert!(parse_callback_url("not a url at all").is_err());
    }

    #[tokio::test]
    async fn prepared_login_exposes_bound_url_with_port_and_state() {
        let _env = crate::rayu::test_support::RayuTestEnv::new();
        crate::env::set_var("RAYU_WEB_URL", "https://rayucode.com");
        let prepared = PreparedRayuLogin::prepare().await.unwrap();
        let parsed = url::Url::parse(prepared.auth_url()).unwrap();
        assert_eq!(parsed.scheme(), "https");
        assert_eq!(parsed.host_str(), Some("rayucode.com"));
        assert_eq!(parsed.path(), "/cli-login");
        let pairs: std::collections::HashMap<_, _> = parsed.query_pairs().into_owned().collect();
        let port: u16 = pairs.get("port").unwrap().parse().unwrap();
        assert!(port > 0);
        let state = pairs.get("state").unwrap();
        assert_eq!(state.len(), 32);
        assert!(state.chars().all(|c| c.is_ascii_hexdigit()));
    }

    fn spawn_token_mock_server() -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let expires_at = chrono::Utc::now().timestamp_millis() + 3_600_000;
        let body = serde_json::json!({
            "accessToken": "access-fresh",
            "refreshToken": "refresh-1",
            "expiresAt": expires_at,
            "user": { "id": 7, "email": "seven@rayu.dev", "displayName": "Seven", "role": "user" }
        })
        .to_string();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn cli_oauth_login_clears_saved_api_key_enforcing_single_auth() {
        let _env = crate::rayu::test_support::RayuTestEnv::new();
        let base = spawn_token_mock_server();
        crate::env::set_var("RAYU_API_URL", &base);

        let key = "rayu_sk_live_prior_cli_key_1234";
        crate::rayu::activate_api_key(key).unwrap();
        // Even an independent shell-exported key must be cleared in-process on CLI OAuth sign-in.
        crate::env::set_var(crate::rayu::RAYU_API_KEY_ENV, "rayu_sk_live_shell_env_9999");
        assert!(crate::rayu::has_saved_api_key());
        assert!(!crate::rayu::has_usable_session());

        login(RayuLoginOptions {
            no_browser: true,
            print_auth_url: false,
            callback_url: Some(
                "http://127.0.0.1:43210/callback?code=cli-exclusive&state=state-1".into(),
            ),
        })
        .await
        .unwrap();

        assert!(crate::rayu::has_usable_session());
        assert!(
            !crate::rayu::has_saved_api_key(),
            "CLI OAuth login must clear any saved RAYU_API_KEY in rayu.env"
        );
        assert!(
            !crate::rayu::has_env_api_key(),
            "CLI OAuth login must clear matching in-process RAYU_API_KEY"
        );
        assert_eq!(
            crate::rayu::gateway_credential().await.as_deref(),
            Some("access-fresh")
        );
    }

    #[tokio::test]
    async fn desktop_oauth_login_preserves_shared_saved_api_key() {
        let _env = crate::rayu::test_support::RayuTestEnv::new();
        let base = spawn_token_mock_server();
        crate::env::set_var("RAYU_API_URL", &base);

        let key = "rayu_sk_live_shared_cli_key_5678";
        crate::rayu::save_api_key(key).unwrap();
        assert!(crate::rayu::has_saved_api_key());

        login_for(
            Product::Desktop,
            RayuLoginOptions {
                no_browser: true,
                print_auth_url: false,
                callback_url: Some(
                    "http://127.0.0.1:43210/callback?code=desktop-isolated&state=state-2".into(),
                ),
            },
        )
        .await
        .unwrap();

        assert!(crate::rayu::has_usable_session_for(Product::Desktop));
        assert!(
            crate::rayu::has_saved_api_key(),
            "Desktop OAuth login must not clear shared rayu.env used by other products"
        );
    }
}
