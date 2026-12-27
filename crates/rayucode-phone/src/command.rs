//! What the apps and the terminal can ask about phones: the command `phone`.
//! A phone can never send it.

use crate::Host;
use crate::channel::{self, invitation_link, to_text};
use crate::computer::{Computer, now_ms};
use crate::places;
use crate::rights::May;
use crate::server::Server;
use crate::state::{Code, Listening, State};
use anyhow::{Context, Result, bail};
use rayucode_harness_api::{PairedPhone, PhoneAsking, PhoneCode, PhoneStatus};
use std::io::ErrorKind;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::net::TcpListener;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const USAGE: &str = "Usage: phone [status | pair | stop_pairing | confirm <number> <may> | decline | may <key> <may> | remove <key> | on | off]";
const NO_SUCH_RIGHT: &str =
    "A phone may do one of these: plan, default, accept_edits, full_manage.";

/// The phones of this computer.
#[derive(Clone)]
pub struct Phones {
    server: Arc<Server>,
    /// Commands come one after the other.
    turn: Arc<tokio::sync::Mutex<()>>,
    is_retrying: Arc<AtomicBool>,
}

impl Phones {
    /// Does nothing yet.
    pub fn new(host: Host) -> Self {
        Self {
            server: Arc::new(Server::new(host)),
            turn: Arc::default(),
            is_retrying: Arc::default(),
        }
    }

    /// Phones can connect from now on, if that was switched on before.
    pub async fn start(&self) {
        let _turn = self.turn.lock().await;
        if self.load().await && self.server.state().is_on() {
            self.listen().await;
        }
    }

    /// While a phone can come, the engine must not end by itself.
    pub fn keeps_alive(&self) -> bool {
        let state = self.server.state();
        state.is_on() && !state.phones().is_empty()
    }

    /// Waits until a phone comes.
    pub async fn somebody_comes(&self) {
        self.server.arrived.notified().await;
    }

    /// A phone is connected, or the AI works for one. A computer that sleeps
    /// cannot be reached.
    pub fn is_busy(&self) -> bool {
        self.server.state().is_busy()
    }

    #[cfg(test)]
    pub fn kept_bytes(&self) -> usize {
        self.server.state().kept_bytes()
    }

    /// The status after it, and a sentence about it.
    pub async fn command(&self, args: &[String]) -> Result<(PhoneStatus, String)> {
        let _turn = self.turn.lock().await;
        if self.server.state().listening.is_none() {
            self.catch_up().await;
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        match args[..] {
            [] | ["status"] => {}
            ["pair"] => self.pair().await?,
            ["stop_pairing"] => self.server.state().code = None,
            ["confirm", number, may] => self.confirm(number, may).await?,
            ["decline"] => self.server.state().decline(None),
            ["may", key, may] => self.allow(key, may).await?,
            ["remove", key] => self.remove(key).await?,
            ["on"] => self.switch_on().await?,
            ["off"] => self.switch_off().await?,
            _ => bail!(USAGE),
        }
        if self.server.state().name.is_empty() {
            self.find_name().await;
        }
        self.server.find_addresses().await;
        let mut state = self.server.state();
        Ok((self.status(&mut state), sentence(&mut state)))
    }

    async fn find_name(&self) {
        if let Ok(name) = tokio::task::spawn_blocking(places::computer_name).await {
            self.server.state().name = name;
        }
    }

    // --- On and off ----------------------------------------------------------

    /// While nothing is open somebody else may have changed the file. But what
    /// could not be saved before is newer: a phone that was removed stays out.
    async fn catch_up(&self) -> bool {
        let is_changed = self.server.state().is_changed;
        if is_changed {
            // If the disk is still full, whoever asks for something new hears
            // about it.
            drop(self.server.save().await);
            return true;
        }
        self.load().await
    }

    /// False if there is a file that cannot be read. It is not touched then.
    async fn load(&self) -> bool {
        let file = self.server.file();
        let loading = tokio::task::spawn_blocking(move || Computer::load(&file));
        let loaded = loading.await.map_err(anyhow::Error::from);
        let mut state = self.server.state();
        match loaded.and_then(|loaded| loaded) {
            Ok(loaded) => {
                let is_on = state.is_on();
                state.computer = loaded;
                // An older program next to the engine leaves this out.
                if let Some(computer) = &mut state.computer {
                    computer.on |= is_on;
                }
                state.file_problem = None;
                true
            }
            Err(error) => {
                state.computer = None;
                state.file_problem = Some(format!("{error}"));
                false
            }
        }
    }

    async fn switch_on(&self) -> Result<()> {
        let was_on = {
            let mut state = self.server.state();
            if let Some(problem) = &state.file_problem {
                bail!("{problem}");
            }
            if state.computer.is_none() {
                state.computer = Some(Computer::new()?);
            }
            let is_on = |computer: &mut Computer| std::mem::replace(&mut computer.on, true);
            state.computer.as_mut().is_some_and(is_on)
        };
        if !was_on && let Err(error) = self.server.save().await {
            self.set_on(false);
            return Err(error);
        }
        self.listen().await;
        Ok(())
    }

    fn set_on(&self, on: bool) {
        if let Some(computer) = &mut self.server.state().computer {
            computer.on = on;
        }
    }

    async fn switch_off(&self) -> Result<()> {
        self.server.state().close();
        self.set_on(false);
        self.server.state().port_problem = None;
        self.server.save().await
    }

    /// If the port is taken this is tried again until it is free.
    async fn listen(&self) {
        if !self.try_to_listen().await && !self.is_retrying.swap(true, Ordering::Relaxed) {
            tokio::spawn(self.clone().listen_later());
        }
    }

    async fn try_to_listen(&self) -> bool {
        if self.server.state().listening.is_some() {
            return true;
        }
        self.find_name().await;
        let address = self.server.host.listen;
        match TcpListener::bind(address).await {
            Ok(listener) => {
                let port = listener.local_addr().map_or(address.port(), |it| it.port());
                let stop = CancellationToken::new();
                {
                    let mut state = self.server.state();
                    state.port_problem = None;
                    state.listening = Some(Listening {
                        port,
                        _until: stop.clone().drop_guard(),
                    });
                }
                self.server.run(listener, &stop);
                rayucode_logging::info(&format!("phone: phones can connect on port {port}"));
                true
            }
            Err(error) => {
                let port = address.port();
                let problem = if error.kind() == ErrorKind::AddrInUse {
                    format!("Port {port} is used by another program.")
                } else {
                    format!("Port {port} cannot be opened: {error}")
                };
                if self.server.state().port_problem.as_ref() != Some(&problem) {
                    rayucode_logging::warn(&format!("phone: {problem}"));
                }
                self.server.state().port_problem = Some(problem);
                false
            }
        }
    }

    async fn listen_later(self) {
        loop {
            tokio::time::sleep(self.server.host.times.retry).await;
            let _turn = self.turn.lock().await;
            let is_over =
                !self.server.state().is_on() || self.catch_up().await && self.try_to_listen().await;
            if is_over {
                self.is_retrying.store(false, Ordering::Relaxed);
                return;
            }
        }
    }

    // --- Pairing -------------------------------------------------------------

    async fn pair(&self) -> Result<()> {
        self.switch_on().await?;
        let value = to_text(&channel::random::<12>()?);
        let lifetime = self.server.host.times.code;
        let mut state = self.server.state();
        // Without the port nobody could use it.
        state.code = state.listening.is_some().then(|| Code {
            value,
            until: Instant::now() + lifetime,
            until_ms: now_ms() + lifetime.as_millis() as u64,
            wrong: 0,
        });
        Ok(())
    }

    async fn confirm(&self, number: &str, may: &str) -> Result<()> {
        let may = May::parse(may).context(NO_SUCH_RIGHT)?;
        let key = {
            let mut state = self.server.state();
            let asking = state.asking.as_ref().context("No phone is waiting.")?;
            if asking.number != number {
                bail!("The phone shows another number. Nobody was let in.");
            }
            state.accept(may).context("No phone is waiting.")?
        };
        let saved = self.server.save().await;
        let mut state = self.server.state();
        if saved.is_err() {
            if let Some(computer) = &mut state.computer {
                computer.phones.retain(|phone| phone.key != key);
            }
            state.decline(None);
            // It can have come back in the meantime.
            state.dismiss(&key, "removed");
            return saved;
        }
        state.let_in(&self.server, &key);
        rayucode_logging::info("phone: a new phone was let in");
        Ok(())
    }

    async fn allow(&self, key: &str, may: &str) -> Result<()> {
        let may = May::parse(may).context(NO_SUCH_RIGHT)?;
        {
            let mut state = self.server.state();
            state.phone(key).context(NOT_PAIRED)?.may = may;
            state.tell_rights(key);
            state.end_what_is_always_allowed(key);
        }
        self.server.save().await
    }

    async fn remove(&self, key: &str) -> Result<()> {
        {
            let mut state = self.server.state();
            state.phone(key).context(NOT_PAIRED)?;
            if let Some(computer) = &mut state.computer {
                computer.phones.retain(|phone| phone.key != key);
            }
            state.dismiss(key, "removed");
        }
        rayucode_logging::info("phone: a phone was removed");
        self.server.save().await
    }

    // --- Status --------------------------------------------------------------

    fn status(&self, state: &mut State) -> PhoneStatus {
        let port = state.listening.as_ref().map(|it| it.port);
        let port = port.unwrap_or_else(|| self.server.host.listen.port());
        let code = state.code_now();
        let code = code.map(|code| (code.value.clone(), code.until_ms));
        let code = code.zip(state.computer.as_ref());
        let code = code.map(|((code, expires_at_ms), computer)| {
            let places = state.addresses.iter().map(|it| format!("{it}:{port}"));
            let places: Vec<String> = places.collect();
            PhoneCode {
                link: invitation_link(&computer.keys, &code, &places, &state.name),
                expires_at_ms,
            }
        });
        let phones = state.phones().iter().map(|phone| PairedPhone {
            key: phone.key.clone(),
            name: phone.name.clone(),
            may: phone.may.as_str().to_string(),
            added_ms: phone.added,
            seen_ms: phone.seen,
            online: state.is_online(&phone.key),
        });
        PhoneStatus {
            on: state.is_on(),
            name: state.name.clone(),
            port,
            addresses: state.addresses.clone(),
            code,
            asking: state.asking.as_ref().map(|asking| PhoneAsking {
                name: asking.name.clone(),
                number: asking.number.clone(),
                expires_at_ms: asking.until_ms,
            }),
            phones: phones.collect(),
            problem: problem(state),
        }
    }
}

const NOT_PAIRED: &str = "This phone is not paired.";

fn problem(state: &State) -> Option<String> {
    let known = state.file_problem.as_ref().or(state.port_problem.as_ref());
    let has_no_network = state.is_on() && state.addresses.is_empty();
    let no_network = || "This computer is not in a network.".to_string();
    known.cloned().or_else(|| has_no_network.then(no_network))
}

/// For whoever only shows a text. Never the code.
fn sentence(state: &mut State) -> String {
    if let Some(problem) = problem(state) {
        return problem;
    }
    if let Some(asking) = &state.asking {
        return format!(
            "\"{}\" wants to connect. It shows {}.",
            asking.name, asking.number
        );
    }
    if state.code_now().is_some() {
        return "A phone can scan the code now.".to_string();
    }
    if !state.is_on() {
        return "Phones cannot connect. It is switched off.".to_string();
    }
    let phones = state.phones();
    let online = phones.iter().filter(|phone| state.is_online(&phone.key));
    format!("{} paired, {} connected.", phones.len(), online.count())
}
