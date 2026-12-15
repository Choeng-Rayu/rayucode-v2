# Releasing RayuCode

Official releases are published from **`Choeng-Rayu/rayucode-v2`** by `.github/workflows/release.yml` across all 6 OS/architecture targets with `SHA256SUMS`, zstd binary deltas, `release-metadata` branch state, anonymous public download verification, and a downstream `engine-released` dispatch to `Choeng-Rayu/rayucode-app`. Local preparation can save build time, but it does not bypass workflow gates.



## How to Release a New Version (`rayucode-v2`)

### Patch Release (`v3.0.1` → `v3.0.2` → `v3.0.3`)

Work on `dev`, then merge and push to `main`:

```bash
git checkout main
git merge dev
git push origin main
```

GitHub Actions automatically bumps the patch version, compiles all 6 targets (Linux x64/ARM64, macOS Apple Silicon/Intel, Windows x64/ARM64), creates the git tag, and publishes to GitHub Releases + `rayu update`.

### Minor / Major Release (e.g. v3.1.0 or v4.0.0)

1. Update version in `Cargo.toml`.
2. Run `cargo check` (updates `Cargo.lock`).
3. Commit and push/merge to `main`.

### Skip a Release on main

Include `[skip release]` in the commit message (e.g. `docs: fix typo [skip release]`).

### If `scripts/install.sh` or `scripts/install.ps1` changed

Copy the updated script(s) to `rayu-web/public/` and deploy `rayu-web`.

### VS Code extension

RayuCode for VS Code lives in [`Choeng-Rayu/rayucode-app`](https://github.com/Choeng-Rayu/rayucode-app) (`vscode/`) alongside RayuCode Desktop. It ships on its own version line from `vscode/extension.manifest.json` and automatically downloads and updates the Rust `rayu` engine binary from `Choeng-Rayu/rayucode-v2` GitHub Releases; see `how-to-release-vscode.md` in `Choeng-Rayu/rayucode-app`.



## Release Workflow (`.github/workflows/release.yml`)

Pushing to `main` (without `[skip release]`), pushing a non-preview `v*` tag, or triggering `workflow_dispatch` on `Choeng-Rayu/rayucode-v2` runs `.github/workflows/release.yml`:

```text
Push to main / tag v* / workflow_dispatch (Choeng-Rayu/rayucode-v2)
    |
    +--> prepare-release
    |      Resolve tag/SHA via scripts/resolve_release_version.py
    |      Verify Cargo.lock --locked, installer scripts, & changelog notes
    |
    +--> build-unix (4-target matrix)
    |      x86_64-unknown-linux-gnu, aarch64-unknown-linux-gnu
    |      aarch64-apple-darwin, x86_64-apple-darwin
    |
    +--> sign-windows (after windows builds in matrix)
    |      x86_64-pc-windows-msvc & aarch64-pc-windows-msvc
    |      SignPath / Azure Artifact Signing / PFX (or explicit unsigned disclosure)
    |
    +--> publish-public-release
    |      Verify all 8 platform assets, build zstd deltas (scripts/build_release_deltas.py)
    |      Generate SHA256SUMS, update `release-metadata` branch, publish GitHub Release
    |
    +--> verify-public-release
    |      Run unauthenticated (`unset GITHUB_TOKEN GH_TOKEN`) download + SHA-256 check
    |      Run sandboxed scripts/install.sh smoke test & check `rayu --version`
    |
    +--> notify-desktop-repo
           Trigger `repository_dispatch` (`engine-released`) on Choeng-Rayu/rayucode-app
```

### Required Release Assets

Publication requires all 8 platform assets across 6 OS/arch targets (plus `SHA256SUMS` and generated zstd delta files):

- `rayu-linux-x86_64.tar.gz`
- `rayu-linux-aarch64.tar.gz`
- `rayu-macos-aarch64.tar.gz`
- `rayu-macos-x86_64.tar.gz`
- `rayu-windows-x86_64.exe` and `rayu-windows-x86_64.tar.gz`
- `rayu-windows-aarch64.exe` and `rayu-windows-aarch64.tar.gz`

A missing asset fails `publish-public-release`. Verify a published release locally with:

```bash
python3 scripts/verify_public_release.py v3.0.1 --repo Choeng-Rayu/rayucode-v2 \
  --sha "$(git rev-parse 'refs/tags/v3.0.1^{commit}')"
```

### Windows Signing Configuration

`release.yml` checks configured signing credentials cleanly (and falls back to explicit unsigned disclosure in release notes when unconfigured):

- **SignPath** (`signpath`): `SIGNPATH_ORGANIZATION_ID`, `SIGNPATH_PROJECT_SLUG`, `SIGNPATH_SIGNING_POLICY_SLUG`, `SIGNPATH_API_TOKEN`
- **Azure Artifact Signing** (`azure-oidc` / `azure-secret`): `AZURE_CLIENT_ID`, `AZURE_TENANT_ID`, `AZURE_SUBSCRIPTION_ID` (plus optional `AZURE_CLIENT_SECRET`), `WINDOWS_SIGNING_ENDPOINT` (`AZURE_SIGNING_ENDPOINT`), `WINDOWS_SIGNING_ACCOUNT` (`AZURE_SIGNING_ACCOUNT`), `WINDOWS_SIGNING_CERTIFICATE_PROFILE` (`AZURE_SIGNING_PROFILE`)
- **Authenticode PFX** (`pfx`): `WIN_CSC_LINK`, `WIN_CSC_KEY_PASSWORD`

### Opt-in Preview Channel (`rayu update --channel`)

Current `rayu` binaries implement `rayu update --channel preview` and `rayu update --channel stable` (see [`docs/UPDATE_CHANNELS.md`](docs/UPDATE_CHANNELS.md)):

- `rayu update --channel preview` persists `[features] update_channel = "preview"` and checks published prereleases named `v1.0.0-preview.N` on `Choeng-Rayu/rayucode-v2` with matching platform archives and `SHA256SUMS`.
- `rayu update --channel stable` switches back and permits returning to the latest tagged stable release.
- Setting `update_channel = "main"` in `config.toml` falls back to stable checks on public release builds (`crates/rayucode-app-core/src/update.rs`).

> **Note:** Legacy `.github/workflows/preview.yml` still carries `Choeng-Rayu/rayucode` repository conditions from pre-v2 history and is inactive on `Choeng-Rayu/rayucode-v2`.

### Helper Scripts & Release Regression Checks

```bash
bash -n scripts/install.sh scripts/install_release.sh scripts/uninstall.sh scripts/quick-release.sh
python3 scripts/test_quick_release.py
python3 scripts/test_build_release_deltas.py
python3 tests/test_release_ci.py
python3 tests/test_verify_public_release.py
python3 tests/test_public_release_builds.py
bash scripts/test_install_conversion.sh
bash scripts/test_legacy_migration.sh
```

See [`docs/RELEASE_CICD_GUIDE.md`](docs/RELEASE_CICD_GUIDE.md), [`docs/PUBLIC_RELEASE_BUILDS.md`](docs/PUBLIC_RELEASE_BUILDS.md), [`docs/WINDOWS.md`](docs/WINDOWS.md), and [`PROVENANCE.md`](PROVENANCE.md) for license notice packaging (`LICENSE`, `THIRD_PARTY_NOTICES`, `dependency-inventory.json`) and CI details.
