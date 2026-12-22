//! Which Khmer font the user's Apple Terminal draws with.
use std::sync::OnceLock;

/// PostScript name of the font whose Khmer letters fill whole columns.
const FONT: &[u8] = b"RayuKhmerMono";

/// Whether Terminal's default profile uses Rayu Khmer Mono. `RAYU_KHMER_FONT`
/// set to `rayu` or `system` decides it for windows with another profile.
pub(crate) fn fills_columns() -> bool {
    static FILLS: OnceLock<bool> = OnceLock::new();
    *FILLS.get_or_init(|| match std::env::var("RAYU_KHMER_FONT").as_deref() {
        Ok("rayu") => true,
        Ok("system") => false,
        _ => default_profile_uses_font().unwrap_or(false),
    })
}

fn default_profile_uses_font() -> Option<bool> {
    let output = std::process::Command::new("/usr/bin/defaults")
        .args(["export", "com.apple.Terminal", "-"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    profile_uses_font(&String::from_utf8_lossy(&output.stdout))
}

/// Look for the font in Terminal's settings, an XML property list. Each profile
/// keeps its font as an archived object that holds the font's name.
fn profile_uses_font(settings: &str) -> Option<bool> {
    let profile = after(settings, "<key>Default Window Settings</key>")?;
    let profile = between(profile, "<string>", "</string>")?;
    let profiles = after(settings, "<key>Window Settings</key>")?;
    let profile = after(profiles, &format!("<key>{profile}</key>"))?;
    // Profiles are the only dictionaries here, one level deep.
    let profile = profile.split("</dict>").next()?;
    let font = between(after(profile, "<key>Font</key>")?, "<data>", "</data>")?;
    Some(
        decode_base64(font)
            .windows(FONT.len())
            .any(|part| part == FONT),
    )
}

fn after<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.split_once(key).map(|(_, rest)| rest)
}

fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<&'a str> {
    after(text, open)?
        .split_once(close)
        .map(|(inside, _)| inside)
}

fn decode_base64(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut bits, mut count) = (0u32, 0);
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        bits = bits << 6 | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(default: &str) -> String {
        // "..RayuKhmerMono-Regular" and "..SFMonoTerminal-Regular"
        format!(
            "<dict><key>Default Window Settings</key>\n<string>{default}</string>\n\
             <key>Window Settings</key><dict>\n\
             <key>Clear Dark</key><dict><key>Font</key><data>\n\tLi5TRk1vbm9UZXJtaW5hbC1S\n\tZWd1bGFy\n\t</data></dict>\n\
             <key>Khmer</key><dict><key>Font</key><data>\n\tLi5SYXl1S2htZXJNb25vLVJl\n\tZ3VsYXI=\n\t</data></dict>\n\
             </dict></dict>"
        )
    }

    #[test]
    fn finds_the_font_of_the_default_profile() {
        assert_eq!(profile_uses_font(&settings("Khmer")), Some(true));
        assert_eq!(profile_uses_font(&settings("Clear Dark")), Some(false));
        assert_eq!(profile_uses_font(&settings("Gone")), None);
        assert_eq!(profile_uses_font(""), None);
    }
}
