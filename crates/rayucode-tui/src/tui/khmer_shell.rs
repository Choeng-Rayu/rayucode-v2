//! Khmer outside Rayu, such as at the prompt of the shell.
//!
//! Rayu only draws its own text. khmer-font (<https://github.com/MuyleangIng/khmer-font>)
//! joins Khmer in everything else that the terminal shows. The installer of Rayu offers
//! it and gives it the font that the user chose for Rayu.

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use super::khmer_font::Letters;

#[cfg(not(windows))]
const BY_HAND: &str =
    "curl -fsSL https://github.com/MuyleangIng/khmer-font/releases/latest/download/install.sh | sh";
#[cfg(windows)]
const BY_HAND: &str =
    "irm https://github.com/MuyleangIng/khmer-font/releases/latest/download/install.ps1 | iex";

/// The name that khmer-font has for these letters.
fn font_name(letters: Letters) -> Option<&'static str> {
    match letters {
        Letters::KantumruyPro => Some("Kantumruy Pro"),
        Letters::NotoSansKhmer => Some("Noto Sans Khmer"),
        Letters::Siemreap => Some("Siemreap"),
        Letters::Terminal => None,
    }
}

fn program() -> Option<PathBuf> {
    #[cfg(windows)]
    let (dir, name) = (dirs::data_local_dir()?, "khmer-font.exe");
    #[cfg(not(windows))]
    let (dir, name) = (dirs::home_dir()?.join(".local/share"), "khmer-font");
    Some(dir.join("khmer-font").join("bin").join(name))
}

/// Offer khmer-font, once, to a user of these `letters`. Returns what to print at the
/// end, or nothing if they do not want it or have it.
pub(super) fn offer(letters: Letters, input: &mut dyn io::BufRead) -> Option<String> {
    let font = font_name(letters)?;
    let program = program()?;
    let out = &mut io::stdout();
    let asked = crate::storage::rayu_dir().ok()?.join("khmer-shell-asked");
    if program.exists() || asked.exists() {
        return None;
    }
    let wanted = wants_it(input, out)?;
    if let Err(error) = crate::storage::write_bytes(&asked, b"") {
        crate::logging::warn(&format!(
            "the installer will offer khmer-font again: {error}"
        ));
    }
    if !wanted {
        return None;
    }
    let _ = writeln!(out, "Installing khmer-font...");
    Some(match install(&program, font) {
        Ok(()) => format!(
            "khmer-font joins Khmer in your shell now, with {font}. {} \
             Change or remove it with: khmer-font",
            if cfg!(target_os = "macos") {
                "Quit your terminal with Cmd+Q and open it again to use it."
            } else {
                "Close all windows of your terminal and open it again to use it."
            }
        ),
        Err(error) => {
            crate::logging::warn(&format!("could not install khmer-font: {error}"));
            format!(
                "Could not install khmer-font. Rayu works without it. Try it later with:\n  {BY_HAND}"
            )
        }
    })
}

/// `None` without an answer. This changes the shell of the user, so it needs one.
fn wants_it(input: &mut dyn io::BufRead, out: &mut dyn Write) -> Option<bool> {
    let question = "\nJoin Khmer in your shell too, outside Rayu?\n  \
        This downloads khmer-font (6 MB) from github.com/MuyleangIng/khmer-font\n  \
        and adds it to the start of your shell.\n\
        y or n, or Enter for y: ";
    let mut line = String::new();
    write!(out, "{question}").ok()?;
    out.flush().ok()?;
    if input.read_line(&mut line).ok()? == 0 {
        return None;
    }
    Some(matches!(
        line.trim().to_lowercase().as_str(),
        "" | "y" | "yes"
    ))
}

/// Its installer asks nothing when it has no terminal.
fn install(program: &std::path::Path, font: &str) -> anyhow::Result<()> {
    #[cfg(not(windows))]
    let mut installer = Command::new("sh");
    #[cfg(not(windows))]
    installer.args(["-c", BY_HAND]);
    #[cfg(windows)]
    let mut installer = Command::new("powershell");
    #[cfg(windows)]
    installer.args([
        "-NoProfile",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        BY_HAND,
    ]);
    run(&mut installer)?;
    // A failed download leaves the pipe above without an error.
    anyhow::ensure!(program.exists(), "it is not there after its installer ran");
    run(Command::new(program).args(["font", font]))?;
    run(Command::new(program).arg("on"))
}

fn run(command: &mut Command) -> anyhow::Result<()> {
    let done = command.stdin(Stdio::null()).output()?;
    anyhow::ensure!(
        done.status.success(),
        "{}: {}",
        done.status,
        String::from_utf8_lossy(&done.stderr).trim()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_yes_or_enter_installs_it() {
        for (typed, expected) in [
            ("y\n", Some(true)),
            (" Yes\r\n", Some(true)),
            ("\n", Some(true)),
            ("n\n", Some(false)),
            ("1\n", Some(false)),
            ("", None),
        ] {
            let mut out = Vec::new();
            assert_eq!(wants_it(&mut typed.as_bytes(), &mut out), expected);
            assert!(String::from_utf8(out).unwrap().contains("khmer-font"));
        }
    }

    #[test]
    fn it_is_not_offered_with_the_letters_of_the_terminal() {
        assert_eq!(offer(Letters::Terminal, &mut "y\n".as_bytes()), None);
    }
}
