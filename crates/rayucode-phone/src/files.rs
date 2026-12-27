//! Files of a chat for the phone, and those that stay on the computer.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

const MAX_FILE: u64 = 12 * 1024 * 1024;
pub const LONGEST_PATH: usize = 4096;

/// They begin with a dot, and have nothing to hide.
const HARMLESS: &[&str] = &[
    ".github",
    ".gitignore",
    ".gitattributes",
    ".editorconfig",
    ".vscode",
    ".prettierrc",
    ".eslintrc",
    ".eslintrc.json",
    ".eslintrc.js",
    ".nvmrc",
    ".dockerignore",
    ".env.example",
];

/// Folders of the home folder that are there for keys and sign-ins.
const KEYS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".config/gcloud",
    ".config/gh",
    ".password-store",
    "Library/Keychains",
];
const KEY_NAMES: &[&str] = &["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"];
const KEY_ENDINGS: &[&str] = &[".pem", ".key", ".p12", ".pfx", ".jks", ".keystore", ".kdbx"];

/// The folders of this user that everything is measured against.
pub struct Homes {
    pub user: PathBuf,
    pub rayu: PathBuf,
}

/// Only files inside the folder of the chat, and none with keys. The name and
/// the content as base64, or a sentence for the user.
pub fn read(homes: &Homes, folder: &str, file: &str) -> Result<(String, String), String> {
    let gone = |_| "This file does not exist any more.".to_string();
    let root = Path::new(folder).canonicalize().map_err(gone)?;
    let real = join(&root, Path::new(file));
    let real = real.canonicalize().map_err(gone)?;
    if real == root || !real.starts_with(&root) {
        return Err("This file is outside the folder of the chat.".into());
    }
    if is_hidden(homes, &root, &real) {
        return Err(crate::rights::NOT_THIS_FILE.into());
    }
    // Opening something else can wait for ever, for example a pipe.
    let not_a_file = || "This is not a file.".to_string();
    if !real.metadata().map_err(gone)?.is_file() {
        return Err(not_a_file());
    }
    let open = std::fs::File::open(&real).map_err(|error| error.to_string())?;
    let about = open.metadata().map_err(|error| error.to_string())?;
    if !about.is_file() {
        return Err(not_a_file());
    }
    let too_large = |size: u64| {
        let megabytes = (size as f64 / 1024.0 / 1024.0).round();
        format!("This file is too large for the phone ({megabytes} MB).")
    };
    if about.len() > MAX_FILE {
        return Err(too_large(about.len()));
    }
    let mut data = Vec::with_capacity(about.len() as usize + 1);
    // It can grow while it is read.
    open.take(MAX_FILE + 1)
        .read_to_end(&mut data)
        .map_err(|error| error.to_string())?;
    if data.len() as u64 > MAX_FILE {
        return Err(too_large(data.len() as u64));
    }
    let name = real.file_name().map(OsStr::to_string_lossy);
    let name = name.map_or_else(|| "file".to_string(), |name| name.into_owned());
    Ok((name, STANDARD.encode(data)))
}

/// Like `path.join`, but what is written as `..` is gone before anybody looks
/// at the disk.
fn join(root: &Path, file: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in root.join(file).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            part => out.push(part),
        }
    }
    out
}

/// One folder can have two names, on a Mac for example `/var` and
/// `/private/var`. And a link can point to a key.
fn real_path(path: &Path) -> PathBuf {
    for above in path.ancestors() {
        if let (Ok(real), Ok(rest)) = (above.canonicalize(), path.strip_prefix(above)) {
            return if rest.as_os_str().is_empty() {
                real
            } else {
                real.join(rest)
            };
        }
    }
    path.to_path_buf()
}

/// For what the engine looks up itself. For a changed file it also tries the
/// name without spaces around it, and with `\` as `/`.
pub fn is_hidden_from_requests(homes: &Homes, folder: &Path, file: &str) -> bool {
    let other = file.trim().replace('\\', "/");
    is_hidden(homes, folder, Path::new(file)) || is_hidden(homes, folder, Path::new(&other))
}

/// Keys and sign-ins are mostly in files that begin with a dot. A chat in the
/// home folder reaches all of them.
pub fn is_hidden(homes: &Homes, folder: &Path, file: &Path) -> bool {
    if file.as_os_str().len() > LONGEST_PATH {
        return true;
    }
    let home = real_path(&homes.user);
    let rayu = real_path(&homes.rayu);
    let root = real_path(&join(folder, Path::new("")));
    let whole = real_path(&join(folder, file));
    if root == home || root == rayu {
        return true;
    }
    let is_inside = |outer: PathBuf| whole.starts_with(real_path(&outer));
    if ["auth", "phone"].iter().any(|it| is_inside(rayu.join(it)))
        || KEYS.iter().any(|it| is_inside(home.join(it)))
        || whole.file_name().is_some_and(is_key)
    {
        return true;
    }
    let below = if whole.starts_with(&root) {
        &root
    } else {
        &home
    };
    let same = whole.components().zip(below.components());
    let same = same.take_while(|(one, other)| one == other).count();
    whole
        .components()
        .skip(same)
        .any(|part| is_dotted(part.as_os_str()))
}

fn is_dotted(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    name.starts_with('.') && name != ".." && !HARMLESS.contains(&&*name)
}

fn is_key(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    // On Windows `server.pem::$DATA` is the same file as `server.pem`.
    if cfg!(windows) && name.contains(':') {
        return true;
    }
    if name.ends_with(".pub") {
        return false;
    }
    let name = name.to_lowercase();
    let is_named = |key: &&str| {
        name.strip_prefix(*key)
            .is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_'))
    };
    KEY_NAMES.iter().any(is_named) || KEY_ENDINGS.iter().any(|it| name.ends_with(it))
}

#[cfg(test)]
#[path = "files_tests.rs"]
mod tests;
