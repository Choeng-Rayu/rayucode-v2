use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=RAYU_RELEASE_NOTICES");
    let release_notices = std::env::var_os("RAYU_RELEASE_NOTICES").map(PathBuf::from);
    let path = release_notices.clone().unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("THIRD_PARTY_NOTICES")
    });
    println!("cargo:rustc-check-cfg=cfg(rayu_embedded_release_notices)");
    if release_notices.is_some() {
        println!("cargo:rustc-cfg=rayu_embedded_release_notices");
    }
    println!("cargo:rerun-if-changed={}", path.display());
    println!("cargo:rustc-env=RAYU_BUNDLED_NOTICES={}", path.display());
    describe_windows_program();
}

/// Windows shows this in the properties of `rayu.exe` and in security messages, and
/// code signing services require it.
fn describe_windows_program() {
    println!("cargo:rerun-if-env-changed=RAYU_BUILD_SEMVER");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    // Releases set the tag, such as v3.0.123.
    let version = std::env::var("RAYU_BUILD_SEMVER").unwrap_or_default();
    let version = match version.trim().trim_start_matches('v') {
        "" => std::env::var("CARGO_PKG_VERSION").unwrap(),
        version => version.to_string(),
    };
    let mut numbers = version
        .split(['.', '-', '+'])
        .map_while(|part| part.parse::<u16>().ok());
    let packed = (0..4).fold(0u64, |packed, _| {
        packed << 16 | u64::from(numbers.next().unwrap_or(0))
    });
    let mut resource = winresource::WindowsResource::new();
    resource
        .set("ProductName", "RayuCode")
        .set("FileDescription", "RayuCode")
        .set("CompanyName", "Rayu")
        .set("OriginalFilename", "rayu.exe")
        .set("InternalName", "rayu")
        .set("LegalCopyright", "MIT License")
        .set("ProductVersion", &version)
        .set("FileVersion", &version)
        .set_version_info(winresource::VersionInfo::PRODUCTVERSION, packed)
        .set_version_info(winresource::VersionInfo::FILEVERSION, packed);
    // The program works without it, so a missing resource compiler is no error.
    if let Err(error) = resource.compile() {
        println!("cargo:warning=rayu.exe has no name and version: {error}");
    }
}
