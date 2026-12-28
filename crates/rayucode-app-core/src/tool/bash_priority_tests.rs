use super::*;

/// Agents can build on all cores. The windows the user works in go first.
#[tokio::test]
async fn commands_step_back_with_all_that_they_start() {
    const ASK: &str = "bash -c 'ps -o nice= -p $$'";
    let output = build_shell_command(ASK).output().await.expect("run a command");
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "10");

    let output = build_detached_shell_wrapper(ASK).output().expect("run in the background");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.trim().starts_with("10"), "{text}");
}
