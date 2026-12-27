//! `rayu phone`: lets a phone in, and shows which phones there are.
//!
//! The engine does the work and knows everything. This asks it with the runtime
//! command `phone`, draws the answer, and sends what the user presses.

use crate::server::{self, Client};
use anyhow::{Context, Result, ensure};
use crossterm::event::{Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use futures::StreamExt;
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use rayucode_harness_api::{PHONE_CAPABILITY, PairedPhone, PhoneStatus};
use rayucode_terminal_prompt::qr::render_small_qr;
use std::io::IsTerminal;
use std::time::Duration;

const ANSWER_WITHIN: Duration = Duration::from_secs(20);
const ASK_EVERY: Duration = Duration::from_millis(700);
const MARGIN: u16 = 2;

const TOO_OLD: &str = "The running RayuCode engine does not know phones yet. When no chat is working, run `rayu server reload`, then try again.";
const FROM_NOW_ON: &str = "You can close this window. Your phone connects by itself from now on.";

/// The two colors of the logo.
const BLUE: Color = Color::Indexed(33);
const TEAL: Color = Color::Indexed(37);

#[derive(clap::Args, Debug)]
pub(crate) struct PhoneArgs {
    /// Ask the engine directly instead of opening the window: status, on, off,
    /// pair, confirm <number> <may>, decline, may <key> <may>, remove <key>.
    /// Options come before it
    #[arg(value_name = "REQUEST", allow_hyphen_values = true)]
    request: Vec<String>,

    /// Print the answer of the engine as JSON
    #[arg(long)]
    json: bool,
}

/// Phones speak the same API as Desktop and VS Code. The bridge for it is built
/// next to the daemon, so the executable brings the two together.
pub(crate) fn register_api() {
    server::phone::register_api(|stream, socket| {
        Box::pin(async move {
            rayucode_harness_api_server::allocator::leave_to_host();
            let (from, to) = tokio::io::split(stream);
            let serving = rayucode_harness_api_server::run_bridge_stream(from, to, socket);
            if let Err(error) = serving.await {
                crate::logging::debug(&format!("phone: a connection to the engine ended: {error}"));
            }
        })
    });
}

pub(crate) async fn run(PhoneArgs { request, json }: PhoneArgs) -> Result<()> {
    ensure!(
        !server::socket_path_is_custom(),
        "Phones connect to the shared RayuCode engine, not to one on a socket of its own."
    );
    let mut engine = Engine::start(true).await?;
    let is_terminal = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    if is_terminal && request.is_empty() && !json {
        return show(engine).await;
    }
    let (status, sentence) = engine.ask(&request).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&status)?);
    } else {
        println!("{}", as_text(&status, &sentence));
    }
    Ok(())
}

fn as_text(status: &PhoneStatus, sentence: &str) -> String {
    let mut out = sentence.to_string();
    if let Some(code) = &status.code {
        out += &format!("\n\n{}", code.link);
    }
    for phone in &status.phones {
        out += &format!("\n\n{}\n  {}", describe(phone), phone.key);
    }
    out
}

/// The connection to the daemon.
struct Engine(Client);

impl Engine {
    async fn start(is_loud: bool) -> Result<Self> {
        use super::{dispatch, provider_init::ProviderChoice};
        if !dispatch::server_is_running().await {
            let program = Some(std::env::current_exe()?);
            let auto = &ProviderChoice::Auto;
            if is_loud {
                dispatch::spawn_server_with_executable(auto, None, None, program).await?;
            } else {
                dispatch::spawn_server_quiet(auto, None, None).await?;
            }
        }
        let connecting = async {
            let mut client = Client::connect().await?;
            let capabilities = client.capabilities().await?;
            anyhow::Ok((client, capabilities))
        };
        let connecting = tokio::time::timeout(ANSWER_WITHIN, connecting).await;
        let (client, capabilities) =
            connecting.context("The RayuCode engine did not answer.")??;
        let knows =
            |capabilities: Vec<String>| capabilities.iter().any(|it| it == PHONE_CAPABILITY);
        ensure!(capabilities.is_some_and(knows), TOO_OLD);
        Ok(Self(client))
    }

    async fn ask(&mut self, request: &[String]) -> Result<(PhoneStatus, String)> {
        let asking = self.0.global_runtime_command("phone", request.to_vec());
        let answer = tokio::time::timeout(ANSWER_WITHIN, asking).await;
        let (status, sentence) = answer.context("The RayuCode engine did not answer.")??;
        Ok((serde_json::from_value(status)?, sentence))
    }
}

async fn show(mut engine: Engine) -> Result<()> {
    let (status, _) = engine.ask(&[]).await?;
    let mut window = Window::new(status);
    let mut terminal = ratatui::try_init()?;
    let shown = window.run(&mut terminal, &mut engine).await;
    ratatui::try_restore()?;
    shown
}

#[derive(Debug, PartialEq, Eq)]
enum View {
    Main,
    Phones,
    Phone(String),
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Stay,
    Ask(Vec<String>),
    Quit,
}

fn ask(request: &[&str]) -> Step {
    Step::Ask(request.iter().map(|it| (*it).to_string()).collect())
}

struct Window {
    status: PhoneStatus,
    view: View,
    /// What has happened last.
    note: Option<(Color, String)>,
    /// The user has said no to the phone that asks.
    has_declined: bool,
    is_lost: bool,
}

impl Window {
    fn new(status: PhoneStatus) -> Self {
        Self {
            status,
            view: View::Main,
            note: None,
            has_declined: false,
            is_lost: false,
        }
    }

    async fn run(
        &mut self,
        terminal: &mut ratatui::DefaultTerminal,
        engine: &mut Engine,
    ) -> Result<()> {
        let mut keys = EventStream::new();
        let mut clock = tokio::time::interval(ASK_EVERY);
        if self.status.phones.is_empty() && self.status.asking.is_none() {
            self.send(engine, &["pair".to_string()]).await;
        }
        loop {
            let asked = self.status.asking.clone();
            terminal.draw(|frame| {
                let mut area = frame.area();
                area.x += MARGIN.min(area.width);
                area.width = area.width.saturating_sub(MARGIN);
                let lines = self.lines(area.width, area.height);
                frame.render_widget(Paragraph::new(lines), area);
            })?;
            let step = tokio::select! {
                _ = clock.tick() => Step::Ask(Vec::new()),
                event = keys.next() => match event {
                    Some(Ok(Event::Key(key))) if key.kind != KeyEventKind::Release => self.press(key),
                    Some(event) => event.map(|_| Step::Stay)?,
                    None => Step::Quit,
                },
            };
            match step {
                Step::Stay => {}
                Step::Ask(request) => self.send(engine, &request).await,
                Step::Quit => {
                    // A code that nobody can see any more has to end.
                    if self.status.code.is_some() {
                        self.send(engine, &["stop_pairing".to_string()]).await;
                    }
                    return Ok(());
                }
            }
            if self.status.asking.is_some() && self.status.asking != asked {
                // Somebody has to look at the number.
                crossterm::execute!(std::io::stdout(), crossterm::style::Print('\u{7}'))?;
            }
        }
    }

    async fn send(&mut self, engine: &mut Engine, request: &[String]) {
        if self.is_lost {
            match Engine::start(false).await {
                Ok(new) => {
                    *engine = new;
                    (self.is_lost, self.note) = (false, None);
                }
                Err(error) => self.note = Some((Color::Red, error.to_string())),
            }
            return;
        }
        match engine.ask(request).await {
            Ok((status, _)) => self.take(status),
            Err(_) if request.is_empty() => {
                self.is_lost = true;
                self.note = Some((Color::Yellow, "The engine is starting again…".into()));
            }
            Err(error) => self.note = Some((Color::Red, error.to_string())),
        }
    }

    fn take(&mut self, status: PhoneStatus) {
        let before = std::mem::replace(&mut self.status, status);
        let now = &self.status;
        if before.on != now.on {
            self.note = None;
        }
        match (&before.asking, &now.asking) {
            (Some(asking), None) => {
                let name = &asking.name;
                let is_new =
                    |phone: &&PairedPhone| before.phones.iter().all(|it| it.key != phone.key);
                self.note = Some(match now.phones.iter().find(is_new) {
                    Some(phone) if phone.online => (
                        TEAL,
                        format!("{name} is connected. You can use the phone now."),
                    ),
                    Some(_) => (TEAL, format!("{name} is paired.")),
                    None if self.has_declined => (Color::Yellow, format!("{name} was not let in.")),
                    None => (
                        Color::Yellow,
                        format!("{name} did not connect. Press n for a new code."),
                    ),
                });
                self.has_declined = false;
            }
            (None, Some(_)) => (self.note, self.view) = (None, View::Main),
            (None, None) if before.code.is_some() && now.code.is_none() => {
                let what = "The code has ended. Press n for a new one.";
                self.note = Some((Color::Yellow, what.into()));
            }
            (None, None) if before.code.is_none() && now.code.is_some() => self.note = None,
            _ => {}
        }
        if self.chosen().is_none() && matches!(self.view, View::Phone(_)) {
            self.view = View::Main;
        }
    }

    fn chosen(&self) -> Option<&PairedPhone> {
        let View::Phone(key) = &self.view else {
            return None;
        };
        self.status.phones.iter().find(|phone| phone.key == *key)
    }

    fn press(&mut self, key: KeyEvent) -> Step {
        let KeyCode::Char(letter) = key.code else {
            // Any other key goes back, but it does not answer a question.
            self.view = View::Main;
            return Step::Stay;
        };
        let letter = letter.to_ascii_lowercase();
        if letter == 'c' && key.modifiers.contains(KeyModifiers::CONTROL) {
            return Step::Quit;
        }
        let may = match letter {
            'y' => Some("default"),
            'e' => Some("accept_edits"),
            'f' => Some("full_manage"),
            _ => None,
        };
        if let Some(asking) = &self.status.asking {
            return match (may, letter) {
                (Some(may), _) => ask(&["confirm", &asking.number, may]),
                (None, 'n') => {
                    self.has_declined = true;
                    ask(&["decline"])
                }
                _ => Step::Stay,
            };
        }
        match std::mem::replace(&mut self.view, View::Main) {
            View::Main => match letter {
                'q' => return Step::Quit,
                'n' => return ask(&["pair"]),
                'o' => return ask(&[if self.status.on { "off" } else { "on" }]),
                'p' if !self.status.phones.is_empty() => self.view = View::Phones,
                _ => {}
            },
            View::Phones => {
                let number = letter.to_digit(10).and_then(|it| it.checked_sub(1));
                let phone = number.and_then(|at| self.status.phones.get(at as usize));
                if let Some(phone) = phone {
                    self.view = View::Phone(phone.key.clone());
                }
            }
            View::Phone(key) => {
                if let Some(may) = may {
                    return ask(&["may", &key, may]);
                }
                if letter == 'r' {
                    let phone = self.status.phones.iter().find(|phone| phone.key == key);
                    let removed = phone.map(|phone| format!("{} was removed.", phone.name));
                    self.note = removed.map(|what| (Color::Yellow, what));
                    return ask(&["remove", &key]);
                }
            }
        }
        Step::Stay
    }

    // --- What is on the screen -----------------------------------------------

    fn lines(&self, width: u16, height: u16) -> Vec<Line<'static>> {
        let title = Line::from(vec!["RayuCode".fg(BLUE).bold(), " for your phone".bold()]);
        let mut lines = vec![Line::default(), title, Line::default()];
        if self.status.asking.is_some() {
            lines.extend(self.question());
        } else if let Some(phone) = self.chosen() {
            lines.extend(choices(phone));
        } else if self.view == View::Phones {
            lines.extend(list(&self.status.phones));
        } else {
            lines.extend(self.overview(width, height));
        }
        lines.into_iter().map(|line| fit(line, width)).collect()
    }

    fn question(&self) -> Vec<Line<'static>> {
        let Some(asking) = &self.status.asking else {
            return Vec::new();
        };
        let yes = |key: &'static str, may: &str| choice(key, format!("Yes. It {}.", meaning(may)));
        let mut usual = yes("y", "default");
        usual.push_span(" Recommended".dim());
        vec![
            Line::from(format!("\"{}\" wants to connect.", asking.name).bold()),
            Line::default(),
            Line::from(vec![
                "Does the phone show this number?   ".into(),
                asking.number.clone().fg(BLUE).bold(),
            ]),
            Line::default(),
            usual,
            yes("e", "accept_edits"),
            yes("f", "full_manage"),
            choice("n", "No"),
        ]
    }

    fn overview(&self, width: u16, height: u16) -> Vec<Line<'static>> {
        let status = &self.status;
        let mut lines = Vec::new();
        let online = names(&status.phones, |phone| phone.online);
        if let Some(problem) = &status.problem {
            lines.push(Line::from(problem.clone().fg(Color::Red)));
        } else if let Some(code) = &status.code {
            let what = "Open RayuCode on your phone, tap \"Connect a computer\" and scan this:";
            lines.extend([Line::from(what), Line::default()]);
            lines.extend(qr(&code.link, width, height));
            lines.push(Line::default());
            let network = "The phone needs the same Wi-Fi as this computer.";
            let once = "The code works once, for 5 minutes.";
            lines.extend([Line::from(network.dim()), Line::from(once.dim())]);
        } else if !status.on {
            lines.push(Line::from("Phones cannot connect. It is switched off."));
        } else if let Some(online) = online {
            lines.push(Line::from(format!("● {}", online.join(", ")).fg(TEAL)));
            lines.extend([Line::default(), Line::from(FROM_NOW_ON)]);
        } else if let Some(all) = names(&status.phones, |_| true) {
            lines.push(Line::from(format!("Waiting for {}.", all.join(" or "))));
            lines.extend([Line::default(), Line::from(FROM_NOW_ON)]);
        } else {
            lines.push(Line::from("No phone is paired yet."));
        }
        if let Some((color, note)) = &self.note {
            lines.extend([Line::default(), Line::from(note.clone().fg(*color))]);
        }
        let mut keys = vec!["n".bold(), " new code   ".into()];
        if !status.phones.is_empty() {
            let switch = if status.on {
                " switch off   "
            } else {
                " switch on   "
            };
            keys.extend(["p".bold(), " phones   ".into(), "o".bold(), switch.into()]);
        }
        keys.extend(["q".bold(), " close".into()]);
        lines.extend([
            Line::default(),
            Line::from(status.name.clone().dim()),
            Line::from(keys),
        ]);
        lines
    }
}

/// `None` if there are none.
fn names(phones: &[PairedPhone], is_meant: impl Fn(&PairedPhone) -> bool) -> Option<Vec<String>> {
    let meant = phones.iter().filter(|phone| is_meant(phone));
    let names: Vec<String> = meant.map(|phone| phone.name.clone()).collect();
    (!names.is_empty()).then_some(names)
}

fn meaning(may: &str) -> &'static str {
    match may {
        "plan" => "only plans",
        "default" => "asks before changes and commands",
        "accept_edits" => "changes files, asks before commands",
        _ => "may do everything without asking",
    }
}

fn describe(phone: &PairedPhone) -> String {
    let seen = i64::try_from(phone.seen_ms).map(chrono::DateTime::from_timestamp_millis);
    let seen = match seen {
        _ if phone.online => "connected".to_string(),
        Ok(Some(seen)) => {
            let seen = seen.with_timezone(&chrono::Local);
            format!("last seen {}", seen.format("%Y-%m-%d %H:%M"))
        }
        _ => "not connected".to_string(),
    };
    format!("{} · {seen} · {}", phone.name, meaning(&phone.may))
}

fn choice(key: impl Into<String>, what: impl Into<String>) -> Line<'static> {
    let (key, what): (String, String) = (key.into(), what.into());
    Line::from(vec![key.bold(), Span::from(format!("  {what}"))])
}

fn list(phones: &[PairedPhone]) -> Vec<Line<'static>> {
    let numbered = phones.iter().zip(1..=9);
    let numbered = numbered.map(|(phone, number)| choice(number.to_string(), describe(phone)));
    let mut lines = vec![Line::from("Your phones".bold()), Line::default()];
    lines.extend(numbered);
    let hint = "Press a number, or any other key to go back";
    lines.extend([Line::default(), Line::from(hint.dim())]);
    lines
}

fn choices(phone: &PairedPhone) -> Vec<Line<'static>> {
    let may = |key: &'static str, may: &str| {
        let mut line = choice(key, format!("It {}", meaning(may)));
        if phone.may == may {
            line.push_span(" · now".dim());
        }
        line
    };
    let mut remove = choice("r", "");
    remove.push_span("Remove this phone".fg(Color::Red));
    vec![
        Line::from(phone.name.clone().bold()),
        Line::default(),
        may("y", "default"),
        may("e", "accept_edits"),
        may("f", "full_manage"),
        remove,
        Line::default(),
        Line::from("Any other key: go back".dim()),
    ]
}

/// Always dark on light, also in a dark window: cameras need that.
fn qr(link: &str, width: u16, height: u16) -> Vec<Line<'static>> {
    let Ok(code) = render_small_qr(link) else {
        return vec![Line::from("The code could not be drawn.".fg(Color::Red))];
    };
    let style = Style::new().fg(Color::Indexed(16)).bg(Color::Indexed(231));
    let lines: Vec<Line> = code
        .lines()
        .map(|line| Line::from(Span::styled(line.to_string(), style)))
        .collect();
    // The title, what to do, and the keys.
    let needed = lines.len() + 11;
    if lines.iter().any(|line| line.width() > width.into()) || needed > height.into() {
        let what = "Make this window larger. The QR code does not fit.";
        return vec![Line::from(what.fg(Color::Yellow))];
    }
    lines
}

/// One line stays one line, also in a narrow window.
fn fit(line: Line<'static>, width: u16) -> Line<'static> {
    let width = usize::from(width);
    if line.width() <= width {
        return line;
    }
    let Some(mut left) = width.checked_sub(1) else {
        return Line::default();
    };
    let mut spans = Vec::new();
    for span in line.spans {
        let mut kept = String::new();
        for letter in span.content.chars() {
            let wide = Span::raw(letter.to_string()).width();
            if wide > left {
                left = 0;
                break;
            }
            left -= wide;
            kept.push(letter);
        }
        spans.push(Span::styled(kept, span.style));
        if left == 0 {
            break;
        }
    }
    spans.push("…".into());
    Line::from(spans)
}

#[cfg(test)]
#[path = "phone_tests.rs"]
mod tests;
