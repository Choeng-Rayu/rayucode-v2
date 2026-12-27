use super::*;

struct Shop {
    homes: Homes,
    shop: PathBuf,
    _keep: tempfile::TempDir,
}

fn shop() -> Shop {
    let keep = tempfile::tempdir().unwrap();
    let user = keep.path().join("home");
    let shop = user.join("shop");
    for folder in ["src", ".git", "keys", "deploy"] {
        std::fs::create_dir_all(shop.join(folder)).unwrap();
    }
    std::fs::write(shop.join("src/price.ts"), "export const price = 1999\n").unwrap();
    std::fs::write(shop.join(".env"), "SECRET=1\n").unwrap();
    std::fs::write(user.join("outside.txt"), "no\n").unwrap();
    let homes = Homes {
        rayu: user.join(".rayu"),
        user,
    };
    Shop {
        homes,
        shop,
        _keep: keep,
    }
}

impl Shop {
    fn read(&self, file: &str) -> Result<(String, String), String> {
        read(&self.homes, self.shop.to_str().unwrap(), file)
    }

    fn hides(&self, folder: &str, file: &str) -> bool {
        is_hidden(&self.homes, &self.homes.user.join(folder), Path::new(file))
    }
}

#[test]
fn files_outside_the_chat_and_files_with_keys_stay_on_the_computer() {
    let it = shop();
    let price = STANDARD.encode("export const price = 1999\n");
    assert_eq!(
        it.read("src/price.ts"),
        Ok(("price.ts".into(), price.clone()))
    );
    assert_eq!(it.read("src/../src/./price.ts").unwrap().1, price);
    let whole = it.shop.join("src/price.ts");
    assert_eq!(it.read(whole.to_str().unwrap()).unwrap().1, price);
    for (file, why) in [
        ("../outside.txt", "outside the folder"),
        (
            &format!("{}etc/hosts", "../".repeat(40)),
            "outside the folder",
        ),
        ("/etc/hosts", "outside the folder"),
        ("", "outside the folder"),
        (".", "outside the folder"),
        (".env", "stays on the computer"),
        ("src/../.env", "stays on the computer"),
        ("src", "not a file"),
        ("nothing.ts", "does not exist"),
        ("a\0b", "does not exist"),
        (&"a/".repeat(1_000_000), "does not exist"),
    ] {
        let answer = it.read(file).unwrap_err();
        assert!(
            answer.contains(why),
            "{}: {answer}",
            &file[..file.len().min(40)]
        );
    }
    assert!(read(&it.homes, "/no/such/folder", "a").is_err());
    // A chat in the home folder reaches everything.
    let home = it.homes.user.to_str().unwrap();
    let answer = read(&it.homes, home, "outside.txt").unwrap_err();
    assert!(answer.contains("stays on the computer"));
}

#[test]
fn a_file_that_is_too_large_is_not_read() {
    let it = shop();
    let file = std::fs::File::create(it.shop.join("film.mov")).unwrap();
    file.set_len(MAX_FILE).unwrap();
    assert!(it.read("film.mov").is_ok());
    file.set_len(40 * 1024 * 1024).unwrap();
    let answer = it.read("film.mov").unwrap_err();
    assert_eq!(answer, "This file is too large for the phone (40 MB).");
}

#[cfg(unix)]
#[test]
fn links_are_followed_before_anybody_decides_and_a_pipe_is_no_file() {
    let it = shop();
    let link = |to: &Path, name: &str| {
        std::os::unix::fs::symlink(to, it.shop.join(name)).unwrap();
    };
    link(&it.homes.user.join("outside.txt"), "link.txt");
    link(&it.shop.join(".env"), "settings.txt");
    assert!(it.read("link.txt").unwrap_err().contains("outside"));
    assert!(it.read("settings.txt").unwrap_err().contains("stays on"));
    assert!(it.hides("shop", "settings.txt"));
    let pipe = std::ffi::CString::new(it.shop.join("pipe").to_str().unwrap()).unwrap();
    // SAFETY: a path that ends with a zero.
    assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
    assert_eq!(it.read("pipe").unwrap_err(), "This is not a file.");
}

#[test]
fn folders_and_files_that_are_there_for_keys_are_hidden() {
    let it = shop();
    for (folder, file) in [
        ("", "notes.txt"),
        (".ssh", "config"),
        (".ssh", "id_ed25519"),
        (".aws/x", "a.txt"),
        (".config/gh", "hosts.yml"),
        (".rayu", "config.toml"),
        (".rayu/phone", "computer.json"),
        (".rayu/auth/x", "a.json"),
        ("shop", ".env"),
        ("shop", "keys/server.pem"),
        ("shop", "keys/SERVER.KEY"),
        ("shop", "deploy/id_rsa"),
        ("shop", "deploy/id_rsa.bak"),
        ("shop", ".git/config"),
        ("shop", "../.zshrc"),
        ("shop", "../.rayu/rayu-auth.json"),
        ("shop", "../.ssh/config"),
    ] {
        assert!(it.hides(folder, file), "{folder} {file}");
    }
    for (folder, file) in [
        ("shop", "src/price.ts"),
        ("shop", "src/key.ts"),
        ("shop", ".github/workflows/a.yml"),
        ("shop", "deploy/id_rsa.pub"),
        ("shop", "id_rsa_test.ts"),
        (".rayu/worktrees/a", "src/a.ts"),
        (".config/nvim", "init.lua"),
        ("shop", "../outside.txt"),
    ] {
        assert!(!it.hides(folder, file), "{folder} {file}");
    }
    assert!(it.hides("shop", &"a/".repeat(1_000_000)));
}

/// The engine looks for a changed file under more names than one.
#[test]
fn another_way_to_write_a_name_does_not_help() {
    let it = shop();
    let hides = |file: &str| is_hidden_from_requests(&it.homes, &it.shop, file);
    for file in [
        ".env",
        " .env",
        "\t.env\n",
        "src\\..\\.env",
        "deploy\\.env",
        "./.env ",
        "src/../.env",
    ] {
        assert!(hides(file), "{file:?}");
    }
    for file in ["src/price.ts", " src/price.ts", "src\\price.ts", "a b.txt"] {
        assert!(!hides(file), "{file:?}");
    }
    #[cfg(unix)]
    {
        // A name like this can be a link to anything.
        std::os::unix::fs::symlink(it.shop.join(".env"), it.shop.join("a\\b")).unwrap();
        assert!(hides("a\\b"));
    }
}

/// On a Mac and on Windows large and small letters are the same.
#[test]
fn large_letters_do_not_help_either() {
    let it = shop();
    let keys = it.homes.user.join("Library/Keychains");
    std::fs::create_dir_all(&keys).unwrap();
    std::fs::write(keys.join("login.db"), "").unwrap();
    for file in [
        "Keychains/login.db",
        "keychains/login.db",
        "KEYCHAINS/LOGIN.DB",
    ] {
        let folder = it.homes.user.join("Library");
        if folder.join(file).exists() {
            assert!(it.hides("Library", file), "{file}");
        }
    }
}
