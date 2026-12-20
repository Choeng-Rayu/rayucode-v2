//! Safe Windows toast notifications.
//!
//! The PowerShell script is a fixed literal and user text is passed only
//! through child environment variables, then inserted into the toast XML
//! through `XmlDocument` text nodes so XML metacharacters are escaped by the
//! DOM and never interpreted as script or markup.

use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};

const WINDOWS_TOAST_TITLE_ENV: &str = "RAYU_TOAST_TITLE";
const WINDOWS_TOAST_BODY_ENV: &str = "RAYU_TOAST_BODY";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const WINDOWS_TOAST_SCRIPT: &str = r#"$ErrorActionPreference = 'Stop';
[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] > $null;
[Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom, ContentType = WindowsRuntime] > $null;
$xml = New-Object Windows.Data.Xml.Dom.XmlDocument;
$xml.LoadXml('<toast><visual><binding template="ToastGeneric"><text></text><text></text></binding></visual></toast>');
$title = [Environment]::GetEnvironmentVariable('RAYU_TOAST_TITLE');
$body = [Environment]::GetEnvironmentVariable('RAYU_TOAST_BODY');
if ($null -eq $title) { $title = '' };
if ($null -eq $body) { $body = '' };
$nodes = $xml.GetElementsByTagName('text');
$nodes.Item(0).InnerText = [string]$title;
$nodes.Item(1).InnerText = [string]$body;
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('RayuCode').Show([Windows.UI.Notifications.ToastNotification]::new($xml));"#;

fn windows_toast_command(title: &str, body: &str) -> Command {
    let mut command = Command::new("powershell");
    command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            WINDOWS_TOAST_SCRIPT,
        ])
        .env(WINDOWS_TOAST_TITLE_ENV, title)
        .env(WINDOWS_TOAST_BODY_ENV, body)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

/// Show a Windows toast notification without blocking.
///
/// A missing PowerShell or toast runtime is best-effort and never fails the
/// caller.
pub fn send_windows_toast(title: &str, body: &str) {
    if let Err(error) = windows_toast_command(title, body).spawn() {
        rayucode_logging::warn(&format!(
            "Failed to show Windows toast notification: {error}"
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn windows_toast_command_passes_text_only_through_environment() {
        let title = "Rayu <title> & $env:PATH";
        let body = "body $(Get-Process) 'quoted' \"double\" <tag>";
        let command = windows_toast_command(title, body);

        assert_eq!(command.get_program(), OsStr::new("powershell"));
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(
            args,
            vec![
                OsStr::new("-NoProfile"),
                OsStr::new("-NonInteractive"),
                OsStr::new("-Command"),
                OsStr::new(WINDOWS_TOAST_SCRIPT),
            ]
        );
        assert!(!args.iter().any(|arg| arg.to_string_lossy().contains(title)));
        assert!(!args.iter().any(|arg| arg.to_string_lossy().contains(body)));

        let envs: Vec<_> = command.get_envs().collect();
        let env_value = |key: &str| {
            envs.iter()
                .find(|(name, _)| *name == OsStr::new(key))
                .and_then(|(_, value)| *value)
        };
        assert_eq!(env_value(WINDOWS_TOAST_TITLE_ENV), Some(OsStr::new(title)));
        assert_eq!(env_value(WINDOWS_TOAST_BODY_ENV), Some(OsStr::new(body)));
    }

    #[test]
    fn windows_toast_script_is_fixed_and_escapes_text_through_dom() {
        assert!(WINDOWS_TOAST_SCRIPT.contains(WINDOWS_TOAST_TITLE_ENV));
        assert!(WINDOWS_TOAST_SCRIPT.contains(WINDOWS_TOAST_BODY_ENV));
        assert!(WINDOWS_TOAST_SCRIPT.contains("GetEnvironmentVariable"));
        assert!(WINDOWS_TOAST_SCRIPT.contains("LoadXml('<toast>"));
        assert!(WINDOWS_TOAST_SCRIPT.contains("<text></text>"));
        assert!(WINDOWS_TOAST_SCRIPT.contains("$nodes.Item(0).InnerText"));
        assert!(WINDOWS_TOAST_SCRIPT.contains("$nodes.Item(1).InnerText"));
        assert!(WINDOWS_TOAST_SCRIPT.contains("CreateToastNotifier('RayuCode')"));
        assert!(!WINDOWS_TOAST_SCRIPT.contains("LoadXml(\"<toast>"));
    }
}
