//! What the bridge says about itself on stderr.

/// Like `eprintln!`, but it does not matter whether anybody reads it. This code
/// also runs inside the shared daemon, and that goes on when the program that has
/// started it ends. Its stderr is closed then: `eprintln!` would panic, and the
/// connection would end with it.
macro_rules! note {
    ($($words:tt)*) => {
        $crate::notes::write(format_args!($($words)*))
    };
}

pub(crate) fn write(words: std::fmt::Arguments<'_>) {
    use std::io::Write;
    // There is no other place to say that it could not be said.
    writeln!(std::io::stderr().lock(), "{words}").unwrap_or(());
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::process::{Command, Stdio};

    /// Runs itself once more, with a stderr that is closed at the other end.
    #[test]
    fn a_closed_stderr_ends_nothing() {
        const INSIDE: &str = "RAYU_TEST_CLOSED_STDERR";
        if std::env::var_os(INSIDE).is_some() {
            // It ends when the other side has closed everything.
            let _ = std::io::stdin().read_to_end(&mut Vec::new());
            note!("nobody reads {}", "this");
            return;
        }
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "notes::tests::a_closed_stderr_ends_nothing"])
            .arg("--nocapture")
            .env(INSIDE, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        drop(child.stderr.take());
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
    }
}
