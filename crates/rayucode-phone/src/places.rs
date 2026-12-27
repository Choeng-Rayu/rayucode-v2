//! Where a phone can reach this computer, and what the computer is called.

use std::net::Ipv4Addr;

/// The Wi-Fi at home first, then Tailscale, then the name of the computer.
pub fn addresses() -> Vec<String> {
    let all = if_addrs::get_if_addrs().unwrap_or_else(|error| {
        rayucode_logging::warn(&format!("phone: no addresses of this computer: {error}"));
        Vec::new()
    });
    let found = all.into_iter().filter(if_addrs::Interface::is_oper_up);
    let found = found.filter_map(|one| match one.addr {
        if_addrs::IfAddr::V4(address) => Some((one.name, address.ip)),
        if_addrs::IfAddr::V6(_) => None,
    });
    best(found, &host_name())
}

/// Networks of virtual machines exist only on this computer.
const VIRTUAL: &[&str] = &[
    "bridge",
    "docker",
    "veth",
    "vmnet",
    "vboxnet",
    "br-",
    "virbr",
    "vEthernet",
    "VMware",
    "VirtualBox",
];

fn best(all: impl Iterator<Item = (String, Ipv4Addr)>, host: &str) -> Vec<String> {
    let mut found: Vec<Ipv4Addr> = Vec::new();
    for (name, address) in all {
        let is_near = !address.is_loopback() && !address.is_link_local();
        let is_virtual = VIRTUAL.iter().any(|it| name.starts_with(it));
        if is_near && !is_virtual && !found.contains(&address) {
            found.push(address);
        }
    }
    found.sort_by_key(rank);
    let mut best: Vec<String> = found.iter().take(3).map(ToString::to_string).collect();
    let is_plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    if host
        .strip_suffix(".local")
        .is_some_and(|name| !name.is_empty() && name.chars().all(is_plain))
    {
        best.push(host.to_lowercase());
    }
    best
}

fn rank(address: &Ipv4Addr) -> u8 {
    match address.octets() {
        [192, 168, ..] => 0,
        [10, ..] | [172, 16..=31, ..] => 1,
        // Tailscale.
        [100, 64..=127, ..] => 2,
        _ => 3,
    }
}

/// What people call this computer.
pub fn computer_name() -> String {
    if cfg!(target_os = "macos")
        && let Ok(out) = std::process::Command::new("scutil")
            .args(["--get", "ComputerName"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
        && out.status.success()
        && let name = String::from_utf8_lossy(&out.stdout)
        && !name.trim().is_empty()
    {
        return name.trim().to_string();
    }
    let host = host_name();
    let name = [".local", ".lan", ".home"]
        .iter()
        .find_map(|ending| host.strip_suffix(ending))
        .unwrap_or(&host);
    if name.is_empty() {
        "Computer".to_string()
    } else {
        name.to_string()
    }
}

#[cfg(unix)]
fn host_name() -> String {
    let mut name = [0_u8; 256];
    // SAFETY: the buffer is that long, and the last byte stays a zero.
    let failed = unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len() - 1) } != 0;
    if failed {
        return String::new();
    }
    let end = name.iter().position(|byte| *byte == 0).unwrap_or(0);
    String::from_utf8_lossy(&name[..end]).into_owned()
}

#[cfg(not(unix))]
fn host_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| String::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_best_addresses_come_first() {
        let all = [
            ("lo0", [127, 0, 0, 1]),
            ("utun4", [100, 77, 1, 2]),
            ("bridge100", [192, 168, 64, 1]),
            ("en5", [169, 254, 3, 4]),
            ("en1", [10, 0, 0, 5]),
            ("en0", [192, 168, 0, 7]),
            ("en7", [192, 168, 0, 7]),
            ("en9", [8, 8, 4, 4]),
        ];
        let all = || {
            all.map(|(name, ip)| (name.to_string(), ip.into()))
                .into_iter()
        };
        let three = ["192.168.0.7", "10.0.0.5", "100.77.1.2"];
        assert_eq!(
            best(all(), "My-Mac.local"),
            [&three[..], &["my-mac.local"]].concat()
        );
        // Names that a phone could not find, or that would break the link.
        for host in [
            "",
            "my-mac",
            ".local",
            "a b.local",
            "a.b.local",
            "ខ្មែរ.local",
        ] {
            assert_eq!(best(all(), host), three, "{host}");
        }
    }

    #[test]
    fn this_computer_has_a_name() {
        assert!(!computer_name().is_empty());
        assert!(!host_name().contains('\0'));
        assert!(addresses().iter().all(|it| !it.starts_with("127.")));
    }
}
