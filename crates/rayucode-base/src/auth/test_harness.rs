pub(super) fn is_test_harness_path(path: &str) -> bool {
    rayucode_build_meta::is_cargo_test_harness_path(path)
}

#[cfg(test)]
mod tests {
    use super::is_test_harness_path;

    #[test]
    fn recognizes_cargo_build_dir_test_harness_paths() {
        assert!(is_test_harness_path(
            "/work/target/debug/build/rayucode/0123456789abcdef/out/e2e-0123456789abcdef"
        ));
        assert!(is_test_harness_path(
            r"C:\build-cache\x86_64-pc-windows-msvc\debug\build\rayucode\0123456789abcdef\out\e2e-0123456789abcdef.exe"
        ));
        assert!(!is_test_harness_path(
            "/work/target/debug/build/rayucode/0123456789abcdef/out/rayu"
        ));
    }
}
