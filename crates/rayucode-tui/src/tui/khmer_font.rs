//! The font with Rayu's own Khmer letters: installing it, and telling the
//! terminal to use it. `/config-font` is the front end.
//!
//! The font has the letters of several Khmer fonts, its styles. It has only private
//! characters, so it changes no other text on the computer. Most terminals look for missing letters in every installed font.
//! Others only use the fonts that their settings name; there the font is added
//! behind the user's own one.
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use super::jsonc;

const FAMILY: &str = "Rayu Khmer";

macro_rules! font_file {
    ($name:literal) => {
        (
            $name,
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../assets/fonts/rayu-khmer/",
                $name
            ))
            .as_slice(),
        )
    };
}

const FILES: [(&str, &[u8]); 2] = [
    font_file!("RayuKhmer-Regular.ttf"),
    font_file!("RayuKhmer-Bold.ttf"),
];

/// Which letters to draw Khmer with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Letters {
    // Rayu's own, made from these fonts. The order is that of the styles in the font.
    KantumruyPro,
    NotoSansKhmer,
    Siemreap,
    /// Those of the terminal.
    Terminal,
}

impl Letters {
    pub(crate) const ALL: [Self; 4] = [
        Self::KantumruyPro,
        Self::NotoSansKhmer,
        Self::Siemreap,
        Self::Terminal,
    ];

    /// In the config.
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::KantumruyPro => "kantumruy-pro",
            Self::NotoSansKhmer => "noto-sans-khmer",
            Self::Siemreap => "siemreap",
            Self::Terminal => "terminal",
        }
    }

    /// For the user. The licence of Siemreap keeps its name for the original font.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::KantumruyPro => "Kantumruy Pro",
            Self::NotoSansKhmer => "Noto Sans Khmer",
            Self::Siemreap => "Like Khmer OS Siemreap",
            Self::Terminal => "Your terminal's letters",
        }
    }

    /// The style in Rayu's font.
    pub(crate) fn style(self) -> Option<usize> {
        match self {
            Self::KantumruyPro => Some(0),
            Self::NotoSansKhmer => Some(1),
            Self::Siemreap => Some(2),
            Self::Terminal => None,
        }
    }

    pub(crate) fn from_id(id: &str) -> Option<Self> {
        let id = id.trim();
        if id.eq_ignore_ascii_case("rayu") {
            return Some(Self::KantumruyPro);
        }
        let named = |letters: &Self| letters.id().eq_ignore_ascii_case(id);
        Self::ALL.into_iter().find(named)
    }
}

/// What the user chose with `/config-font`, if anything yet.
pub(crate) fn chosen() -> Option<Letters> {
    Letters::from_id(&crate::config::config().display.khmer_font)
}

/// The style to start with, if the user chose one of Rayu's and this terminal has it.
///
/// `RAYU_KHMER_FONT` with the name of a style, or `terminal`, decides it, whatever the
/// terminal says.
#[cfg_attr(test, allow(dead_code))] // every test decides for itself
pub(crate) fn style_at_start() -> Option<usize> {
    let forced = env("RAYU_KHMER_FONT").and_then(|id| Letters::from_id(&id));
    let style = forced.or_else(chosen)?.style()?;
    let source = Source::of_this_terminal();
    if matches!(source, Source::Elsewhere) {
        return Some(style);
    }
    // On a new computer with the same config the font is not there yet.
    let installed = match font_dir().map(|dir| install(&dir)) {
        Some(Ok(new)) => new.is_empty() || !FONTS_NEED_RESTART,
        _ => false,
    };
    let ready = match source {
        // The text screen of Linux shows no fonts from files.
        _ if env("TERM").as_deref() == Some("linux") => false,
        Source::Settings(settings) => settings.name_the_font(),
        _ => true,
    };
    (forced.is_some() || installed && ready).then_some(style)
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// Where the terminal finds letters that its own font does not have.
enum Source {
    /// In every font of this computer.
    Installed,
    /// Only in the fonts that its settings name.
    Settings(Settings),
    /// On the user's own computer, and this is another one.
    Elsewhere,
}

impl Source {
    fn of_this_terminal() -> Self {
        let system = crate::perf::profile();
        let container = [
            "CODESPACES",
            "GITPOD_WORKSPACE_ID",
            "DEVCONTAINER",
            "REMOTE_CONTAINERS",
        ];
        if system.is_ssh || system.is_wsl || container.iter().any(|name| env(name).is_some()) {
            return Self::Elsewhere;
        }
        let settings = if env("TERM_PROGRAM").as_deref() == Some("vscode") {
            let askpass = env("VSCODE_GIT_ASKPASS_MAIN").map(PathBuf::from);
            dirs::config_dir().map(|dir| Settings::vs_code(askpass.as_deref(), &dir))
        } else if cfg!(windows) && env("WT_SESSION").is_some() {
            let profile = env("WT_PROFILE_ID").unwrap_or_default();
            dirs::data_local_dir().and_then(|dir| Settings::windows_terminal(&profile, &dir))
        } else {
            None
        };
        settings.map_or(Self::Installed, Self::Settings)
    }
}

/// The settings of a terminal that only uses the fonts they name.
#[derive(Debug, PartialEq, Eq)]
struct Settings {
    /// Its name, for the user.
    terminal: String,
    file: PathBuf,
    /// Where they can name fonts. The first place that does counts; without any,
    /// the last one is added.
    places: Vec<Vec<String>>,
    /// Where they name the fonts to use when none of the places does.
    otherwise: Vec<String>,
    /// And when that names none either.
    default: &'static str,
}

fn path<const N: usize>(parts: [&str; N]) -> Vec<String> {
    parts.map(String::from).to_vec()
}

fn fonts_at(text: &str, place: &[String]) -> Option<String> {
    let place: Vec<&str> = place.iter().map(String::as_str).collect();
    jsonc::string(text, &place).filter(|fonts| !fonts.trim().is_empty())
}

impl Settings {
    /// `askpass` is a file inside the editor, which it names in its terminals.
    fn vs_code(askpass: Option<&Path>, config_dir: &Path) -> Self {
        // Editors made from VS Code keep their settings under their own name.
        let name = askpass
            .into_iter()
            .flat_map(Path::ancestors)
            .find_map(|dir| {
                let product = std::fs::read_to_string(dir.join("product.json")).ok()?;
                jsonc::string(&product, &["nameShort"])
            })
            .unwrap_or_else(|| "Code".to_string());
        Self {
            file: config_dir.join(&name).join("User").join("settings.json"),
            terminal: if name == "Code" {
                "VS Code".into()
            } else {
                name
            },
            places: vec![path(["terminal.integrated.fontFamily"])],
            otherwise: path(["editor.fontFamily"]),
            default: if cfg!(target_os = "macos") {
                "Menlo, Monaco, 'Courier New', monospace"
            } else if cfg!(windows) {
                "Consolas, 'Courier New', monospace"
            } else {
                "'Droid Sans Mono', monospace"
            },
        }
    }

    /// It takes a list of fonts since version 1.21, like VS Code.
    fn windows_terminal(profile: &str, local_dir: &Path) -> Option<Self> {
        let file = [
            "Packages/Microsoft.WindowsTerminal_8wekyb3d8bbwe/LocalState/settings.json",
            "Packages/Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe/LocalState/settings.json",
            "Microsoft/Windows Terminal/settings.json",
        ]
        .into_iter()
        .map(|file| local_dir.join(file))
        .find(|file| file.is_file())?;
        Some(Self {
            terminal: "Windows Terminal".to_string(),
            file,
            places: vec![
                path(["profiles", "list", profile, "font", "face"]),
                path(["profiles", "list", profile, "fontFace"]),
                path(["profiles", "defaults", "fontFace"]),
                path(["profiles", "defaults", "font", "face"]),
            ],
            otherwise: Vec::new(),
            default: "Cascadia Mono",
        })
    }

    fn fonts(&self, text: &str) -> Option<String> {
        self.places.iter().find_map(|place| fonts_at(text, place))
    }

    fn name_the_font(&self) -> bool {
        std::fs::read_to_string(&self.file)
            .ok()
            .and_then(|text| self.fonts(&text))
            .is_some_and(|fonts| fonts.contains(FAMILY))
    }

    /// `text` with the font added behind those in use, `None` if it cannot be.
    fn with_font(&self, text: &str) -> Option<String> {
        let place = self
            .places
            .iter()
            .find(|place| fonts_at(text, place).is_some())
            .or(self.places.last())?;
        let fonts = fonts_at(text, place)
            .or_else(|| fonts_at(text, &self.otherwise))
            .unwrap_or_else(|| self.default.to_string());
        let fonts = fonts.trim_end_matches([',', ' ']);
        let place: Vec<&str> = place.iter().map(String::as_str).collect();
        jsonc::with_string(text, &place, &format!("{fonts}, '{FAMILY}'"))
    }

    /// Add the font to the settings file.
    fn add_font(&self) -> anyhow::Result<Option<Change>> {
        let file = std::fs::canonicalize(&self.file).unwrap_or_else(|_| self.file.clone());
        let before = match std::fs::read_to_string(&file) {
            Ok(text) => Some(text),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let text = before.clone().unwrap_or_default();
        if self
            .fonts(&text)
            .is_some_and(|fonts| fonts.contains(FAMILY))
        {
            return Ok(None);
        }
        let Some(after) = self.with_font(&text) else {
            anyhow::bail!("Rayu cannot read them");
        };
        write_file(&file, after.as_bytes())?;
        Ok(Some(Change {
            file,
            before,
            after,
        }))
    }
}

/// A changed settings file. `before` is `None` if there was none.
#[derive(Debug)]
struct Change {
    file: PathBuf,
    before: Option<String>,
    after: String,
}

impl Change {
    /// Bring the old settings back, unless someone changed them since.
    fn undo(self) {
        if std::fs::read_to_string(&self.file).ok() != Some(self.after) {
            return;
        }
        let result = match self.before {
            Some(before) => write_file(&self.file, before.as_bytes()),
            None => std::fs::remove_file(&self.file),
        };
        if let Err(error) = result {
            crate::logging::warn(&format!("could not undo the font setting: {error}"));
        }
    }
}

/// What was added so that the terminal can show Rayu's letters.
#[derive(Default)]
pub(crate) struct SetUp {
    fonts: Vec<PathBuf>,
    settings: Option<Change>,
    /// What the user should know about it, or empty.
    pub(crate) note: String,
}

/// Terminals on macOS use a new font at once. Elsewhere they look for fonts only
/// when they start, and show boxes until then.
const FONTS_NEED_RESTART: bool = cfg!(not(target_os = "macos"));

/// Install the font and add it to the settings of the terminal where needed.
pub(crate) fn set_up() -> SetUp {
    let mut done = SetUp::default();
    let source = Source::of_this_terminal();
    if matches!(source, Source::Elsewhere) {
        done.note = "You are connected to another computer. If the first line shows boxes, \
                     run /config-font once in Rayu on your own computer."
            .to_string();
        return done;
    }
    let installed = font_dir()
        .ok_or_else(|| io::Error::other("no font folder"))
        .and_then(|dir| install(&dir));
    match installed {
        Ok(fonts) => done.fonts = fonts,
        Err(error) => {
            done.note = format!("Could not install the font: {error}.");
            return done;
        }
    }
    let mut places = Vec::new();
    if !done.fonts.is_empty() {
        places.push("this computer".to_string());
    }
    if let Source::Settings(settings) = source {
        match settings.add_font() {
            Ok(change) => {
                if change.is_some() {
                    places.push(format!("the {} settings", settings.terminal));
                }
                done.settings = change;
            }
            Err(error) => {
                done.note = format!(
                    "Could not change the {} settings ({error}). Add '{FAMILY}' to the \
                     terminal font there.",
                    settings.terminal
                );
                return done;
            }
        }
    }
    if !places.is_empty() {
        done.note = format!("Rayu added its Khmer font to {}.", places.join(" and "));
        if FONTS_NEED_RESTART {
            done.note += " If you see boxes, close your terminal and open it again.";
        }
    }
    done
}

impl SetUp {
    /// Whether the letters only show up after the terminal was opened again.
    pub(crate) fn needs_restart(&self) -> bool {
        FONTS_NEED_RESTART && !self.fonts.is_empty()
    }

    /// Take away what was added.
    pub(crate) fn undo(self) {
        if let Some(change) = self.settings {
            change.undo();
        }
        announce(&self.fonts, false);
        for file in &self.fonts {
            if let Err(error) = std::fs::remove_file(file) {
                crate::logging::warn(&format!("could not remove {}: {error}", file.display()));
            }
        }
    }
}

/// The folder for the user's own fonts. Tests must not touch it.
fn font_dir() -> Option<PathBuf> {
    if cfg!(test) {
        None
    } else if cfg!(windows) {
        Some(
            dirs::data_local_dir()?
                .join("Microsoft")
                .join("Windows")
                .join("Fonts"),
        )
    } else {
        dirs::font_dir()
    }
}

/// Write the font files that are missing or older than Rayu's, and return those.
fn install(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut written = Vec::new();
    for (name, data) in FILES {
        let path = dir.join(name);
        let old = std::fs::read(&path).ok();
        if old
            .as_deref()
            .is_some_and(|old| revision(old) >= revision(data))
        {
            continue;
        }
        if old.is_some() {
            // The system would keep some facts about the old file, or lock it.
            announce(std::slice::from_ref(&path), false);
        }
        match write_file(&path, data) {
            Ok(()) => written.push(path),
            // Every piece keeps its number, so an older font works too.
            Err(_) if old.is_some() => announce(&[path], true),
            Err(error) => return Err(error),
        }
    }
    announce(&written, true);
    Ok(written)
}

/// Write a whole file or leave the old one as it is.
fn write_file(path: &Path, data: &[u8]) -> io::Result<()> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(data)?;
    if let Ok(old) = std::fs::metadata(path) {
        file.as_file().set_permissions(old.permissions())?;
    } else {
        // Temporary files are private otherwise.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let readable = std::fs::Permissions::from_mode(0o644);
            file.as_file().set_permissions(readable)?;
        }
    }
    file.persist(path)?;
    Ok(())
}

/// The version number inside a TrueType font, or `None` if it is not one.
fn revision(font: &[u8]) -> Option<u32> {
    let number = |at: usize| Some(u32::from_be_bytes(font.get(at..at + 4)?.try_into().ok()?));
    // The list of tables starts at 12: name, checksum, place, length.
    let tables = (12..font.len()).step_by(16).take(64);
    let head = tables
        .into_iter()
        .find(|at| font.get(*at..at + 4) == Some(b"head"))?;
    number(number(head + 8)? as usize + 4)
}

/// Tell the system about new fonts, or about fonts that will be removed.
///
/// macOS finds new files by itself, but a program that asks for a font too early
/// remembers that it is missing. VS Code then shows boxes until it is restarted.
#[cfg(target_os = "macos")]
fn announce(fonts: &[PathBuf], added: bool) {
    use objc2_core_foundation::CFURL;
    use objc2_core_text::{
        CTFontManagerRegisterFontsForURL, CTFontManagerScope, CTFontManagerUnregisterFontsForURL,
    };

    if cfg!(test) {
        return;
    }
    let change = if added {
        CTFontManagerRegisterFontsForURL
    } else {
        CTFontManagerUnregisterFontsForURL
    };
    for file in fonts {
        if let Some(url) = CFURL::from_file_path(file) {
            // SAFETY: the error may be null. It would only say that macOS was faster.
            unsafe { change(&url, CTFontManagerScope::Session, std::ptr::null_mut()) };
        }
    }
}

/// Tell the system about new fonts. Programs find them without this too, but
/// start more slowly.
#[cfg(not(any(target_os = "macos", windows)))]
fn announce(fonts: &[PathBuf], added: bool) {
    let dir = fonts
        .first()
        .and_then(|file| file.parent())
        .map(Path::to_path_buf);
    let Some(dir) = dir.filter(|_| added && !cfg!(test)) else {
        return;
    };
    // It can take a second.
    std::thread::spawn(move || {
        let _ = std::process::Command::new("fc-cache")
            .arg(dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    });
}

/// Tell Windows about new fonts, or about fonts that will be removed: in its list
/// of the user's fonts, and to the programs that are running.
#[cfg(windows)]
fn announce(fonts: &[PathBuf], added: bool) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Graphics::Gdi::{AddFontResourceW, RemoveFontResourceW};
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HWND_BROADCAST, SendNotifyMessageW, WM_FONTCHANGE,
    };

    if fonts.is_empty() || cfg!(test) {
        return;
    }
    let wide = |text: &std::ffi::OsStr| text.encode_wide().chain([0]).collect::<Vec<u16>>();
    let list = wide("Software\\Microsoft\\Windows NT\\CurrentVersion\\Fonts".as_ref());
    for file in fonts {
        let bold = file
            .file_stem()
            .is_some_and(|name| name.to_string_lossy().ends_with("Bold"));
        let style = if bold { " Bold" } else { "" };
        let name = wide(format!("{FAMILY}{style} (TrueType)").as_ref());
        let path = wide(file.as_os_str());
        // SAFETY: all texts end with a zero and live until the calls return.
        unsafe {
            if added {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    list.as_ptr(),
                    name.as_ptr(),
                    REG_SZ,
                    path.as_ptr().cast(),
                    (path.len() * 2) as u32,
                );
                AddFontResourceW(path.as_ptr());
            } else {
                RegDeleteKeyValueW(HKEY_CURRENT_USER, list.as_ptr(), name.as_ptr());
                RemoveFontResourceW(path.as_ptr());
            }
        }
    }
    // SAFETY: a message without pointers.
    unsafe { SendNotifyMessageW(HWND_BROADCAST, WM_FONTCHANGE, 0, 0) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installs_once_and_replaces_only_older_fonts() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("Library").join("Fonts");
        assert_eq!(install(&dir).unwrap().len(), 2);
        assert_eq!(install(&dir).unwrap(), Vec::<PathBuf>::new());

        let regular = dir.join(FILES[0].0);
        let ours = std::fs::read(&regular).unwrap();
        let revision_at = {
            let head = ours.windows(4).position(|name| name == b"head").unwrap();
            u32::from_be_bytes(ours[head + 8..head + 12].try_into().unwrap()) as usize + 4
        };
        for (revision, replaced) in [(0u32, true), (u32::MAX, false)] {
            let mut other = ours.clone();
            other[revision_at..revision_at + 4].copy_from_slice(&revision.to_be_bytes());
            std::fs::write(&regular, &other).unwrap();
            assert_eq!(install(&dir).unwrap().len(), usize::from(replaced));
            assert_eq!(std::fs::read(&regular).unwrap() == ours, replaced);
        }
        std::fs::write(&regular, "not a font").unwrap();
        assert_eq!(install(&dir).unwrap(), [regular]);
        let files = std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(files, 2, "nothing else is left behind");
    }

    fn vs_code(dir: &Path) -> Settings {
        Settings::vs_code(None, dir)
    }

    #[test]
    fn vs_code_keeps_the_fonts_in_use() {
        let dir = tempfile::tempdir().unwrap();
        let settings = vs_code(dir.path());
        for (text, fonts) in [
            // The terminal uses the font of the editor when it has none of its own.
            (
                "{\n  \"editor.fontFamily\": \"MonoLisa, monospace\"\n}",
                "MonoLisa, monospace, 'Rayu Khmer'",
            ),
            (
                "{\n  \"terminal.integrated.fontFamily\": \"Hack, \"\n}",
                "Hack, 'Rayu Khmer'",
            ),
        ] {
            let after = settings.with_font(text).unwrap();
            assert_eq!(settings.fonts(&after).as_deref(), Some(fonts));
        }
        let after = settings.with_font("").unwrap();
        let expected = format!("{}, 'Rayu Khmer'", settings.default);
        assert_eq!(settings.fonts(&after), Some(expected));
    }

    #[test]
    fn a_changed_settings_file_can_be_put_back() {
        let dir = tempfile::tempdir().unwrap();
        let settings = vs_code(dir.path());
        assert!(!settings.name_the_font());
        settings.add_font().unwrap().unwrap().undo();
        assert!(!settings.file.exists(), "there was no file");

        let before = "{\n  // mine\n  \"a\": 1\n}\n";
        std::fs::create_dir_all(settings.file.parent().unwrap()).unwrap();
        std::fs::write(&settings.file, before).unwrap();
        let change = settings.add_font().unwrap().unwrap();
        assert!(settings.name_the_font());
        assert!(settings.add_font().unwrap().is_none(), "already there");
        change.undo();
        assert_eq!(std::fs::read_to_string(&settings.file).unwrap(), before);
        let files = std::fs::read_dir(settings.file.parent().unwrap()).unwrap();
        assert_eq!(files.count(), 1, "nothing else is left behind");

        // Changes the user made since then are not lost.
        let change = settings.add_font().unwrap().unwrap();
        std::fs::write(&settings.file, "{}").unwrap();
        change.undo();
        assert_eq!(std::fs::read_to_string(&settings.file).unwrap(), "{}");

        std::fs::write(&settings.file, "{ broken").unwrap();
        assert!(settings.add_font().is_err());
        assert_eq!(std::fs::read_to_string(&settings.file).unwrap(), "{ broken");
    }

    #[test]
    fn editors_made_from_vs_code_have_their_own_settings() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("Cursor.app").join("resources").join("app");
        let askpass = app.join("extensions").join("git").join("askpass-main.js");
        std::fs::create_dir_all(askpass.parent().unwrap()).unwrap();
        std::fs::write(app.join("product.json"), "{\"nameShort\": \"Cursor\"}").unwrap();
        let settings = Settings::vs_code(Some(&askpass), dir.path());
        assert_eq!(settings.terminal, "Cursor");
        assert!(settings.file.ends_with("Cursor/User/settings.json"));
        assert_eq!(vs_code(dir.path()).terminal, "VS Code");
        assert!(
            vs_code(dir.path())
                .file
                .ends_with("Code/User/settings.json")
        );
    }

    #[test]
    fn windows_terminal_changes_the_font_that_the_profile_uses() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Settings::windows_terminal("{1}", dir.path()), None);
        let file = dir.path().join("Microsoft/Windows Terminal/settings.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "{}").unwrap();
        for (text, expected) in [
            (
                r#"{"profiles": {"defaults": {}, "list": [{"guid": "{1}"}]}}"#,
                r#"{"profiles": {"defaults": {
    "font": { "face": "Cascadia Mono, 'Rayu Khmer'" }
}, "list": [{"guid": "{1}"}]}}"#,
            ),
            (
                r#"{"profiles": {"list": [{"guid": "{1}", "font": {"face": "Hack"}}]}}"#,
                r#"{"profiles": {"list": [{"guid": "{1}", "font": {"face": "Hack, 'Rayu Khmer'"}}]}}"#,
            ),
            (
                r#"{"profiles": {"defaults": {"fontFace": "Hack"}, "list": []}}"#,
                r#"{"profiles": {"defaults": {"fontFace": "Hack, 'Rayu Khmer'"}, "list": []}}"#,
            ),
        ] {
            let settings = Settings::windows_terminal("{1}", dir.path()).unwrap();
            assert_eq!(settings.with_font(text).as_deref(), Some(expected));
        }
    }

    #[test]
    fn letters_have_names() {
        for (index, letters) in Letters::ALL.into_iter().enumerate() {
            assert_eq!(Letters::from_id(letters.id()), Some(letters));
            let last = letters == Letters::Terminal;
            assert_eq!(letters.style(), (!last).then_some(index), "as in the font");
        }
        assert_eq!(Letters::from_id(" RAYU "), Some(Letters::KantumruyPro));
        assert_eq!(Letters::from_id(""), None);
    }
}
