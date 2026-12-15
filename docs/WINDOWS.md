# Windows Support

RayuCode supports Windows as a first-class platform. The Windows implementation uses native named pipes, Windows process management, PowerShell installation, and platform-specific launch-hotkey integration.

## Support status

| Area | Status |
|---|---|
| Windows 11 x64 | Supported and manually verified |
| Windows 11 ARM64 | Release builds and automated install checks |
| PowerShell installer | Tested on Windows CI |
| Native IPC and process lifecycle | Covered by targeted and end-to-end Windows tests |
| `rayu update` | Supported with SHA-256 verification |
| Release assets | x64 and ARM64 `.exe` and `.tar.gz` assets |
| Authenticode signing | Release pipeline ready (`sign-windows` x64 job supporting SignPath Foundation $0 OSS, Azure Artifact Signing, or legacy PFX `WIN_CSC_LINK`); requires one-time setup below |

PowerShell 5.1 or later is required by the installer. The x64 build is the default for Intel and AMD Windows computers. The ARM64 build is selected automatically on ARM64 Windows.

## Install

Open PowerShell and run:

```powershell
irm https://rayucode.com/install.ps1 | iex
```

The installer:

1. Detects x64 or ARM64.
2. Downloads the matching asset from the official GitHub release.
3. Verifies it against the release's `SHA256SUMS` file.
4. Installs immutable, stable, and launcher copies under `%LOCALAPPDATA%\rayu`.
5. Adds `%LOCALAPPDATA%\rayu\bin` to the user `PATH`.

Alacritty installation and the global launch hotkey are optional and are no longer installed automatically. To request both explicitly:

```powershell
$script = [scriptblock]::Create((irm https://rayucode.com/install.ps1))
& $script -ConfigureAlacritty -ConfigureHotkey
```

RayuCode can also offer these options interactively after launch.

If a release does not contain a matching prebuilt Windows asset, the installer
fails with an actionable message rather than silently starting a long build.
To explicitly allow a source build:

```powershell
$script = [scriptblock]::Create((irm https://rayucode.com/install.ps1))
& $script -BuildFromSource
```

Source builds require Git, Rust, and Visual Studio 2022 Build Tools with the
**Desktop development with C++** workload.

### Install paths

- Launcher: `%LOCALAPPDATA%\rayu\bin\rayu.exe`
- Stable binary: `%LOCALAPPDATA%\rayu\builds\stable\rayu.exe`
- Versioned binary: `%LOCALAPPDATA%\rayu\builds\versions\<version>\rayu.exe`
- User data and configuration: `%USERPROFILE%\.rayu`

### Verify an installation

```powershell
rayu --version
Get-Command rayu
Get-FileHash (Get-Command rayu).Source -Algorithm SHA256
```

Compare the hash with `SHA256SUMS` on the matching [GitHub release](https://github.com/Choeng-Rayu/rayucode-v2/releases/latest).

After Authenticode signing is enabled, this must report `Valid`:

```powershell
Get-AuthenticodeSignature (Get-Command rayu).Source | Format-List Status,StatusMessage,SignerCertificate
```

## Microsoft Defender, SmartScreen, and Smart App Control

Three Windows security layers are commonly confused:

- **Windows 11 Smart App Control (SAC)** is a kernel-level Code Integrity / WDAC policy (`ERROR_SYSTEM_INTEGRITY_POLICY_VIOLATION`, Win32 error `4551` / `0x800711C7`). When SAC is **On**, unsigned executables downloaded from the internet are hard-blocked with **no "Run anyway" button**, and `Unblock-File` cannot bypass it. Authenticode signing with a publicly trusted RSA certificate (such as SignPath Foundation's $0 OSS certificate) is required for prebuilt binaries; until signed, users on SAC-enabled PCs can build locally from source with `-BuildFromSource`.
- **Microsoft Defender SmartScreen** shows messages such as “Windows protected your PC” when a downloaded application is unsigned or has not accumulated enough publisher reputation. Authenticode signing with a trusted, timestamped certificate is the primary fix.
- **Microsoft Defender Antivirus** reports a named threat or suspicious behavior. Signing helps establish provenance, but a heuristic false positive must also be submitted to Microsoft with the exact signed file and SHA-256 hash.

Do not tell users to disable Defender, add exclusions, or bypass a named malware detection. First verify the release URL, checksum, and Authenticode signature. If a correctly signed official build is still detected, submit it through the [Microsoft Security Intelligence file submission portal](https://www.microsoft.com/wdsi/filesubmission) as a software developer false positive.

### Heuristic-trigger reduction already in place

The Windows setup is deliberately designed to avoid unnecessary suspicious behavior:

- Release downloads are verified against `SHA256SUMS`.
- Optional terminal and global-hotkey setup requires explicit consent.
- The old hidden VBScript startup trampoline has been removed.
- The hotkey listener uses a direct PowerShell shortcut with `RemoteSigned`, not `ExecutionPolicy Bypass`.
- Release binaries are built on GitHub-hosted Windows runners and tested before publication.

## Enable Authenticode signing

The `sign-windows` job in [`.github/workflows/release.yml`](../.github/workflows/release.yml) runs on an x64 `windows-latest` runner and signs **both** `rayu-windows-x86_64.exe` and `rayu-windows-aarch64.exe` before packaging `.tar.gz`, deltas, and `SHA256SUMS`.

### Option A (Recommended, $0): SignPath Foundation (Open Source)

Free code signing provided by [SignPath.io](https://signpath.io), certificate by [SignPath Foundation](https://signpath.org). Because SignPath Foundation's open-source certificate already has established Microsoft reputation, signed releases pass Windows 11 Smart App Control without cold-start reputation delays.

1. Ensure MFA is enabled on your GitHub account and verify [CODE_SIGNING_POLICY.md](../CODE_SIGNING_POLICY.md) is pushed to `main`.
2. Apply at [`https://signpath.org/apply`](https://signpath.org/apply) for `Choeng-Rayu/rayucode-v2` (public MIT repository).
3. In SignPath, create project `rayucode-v2` with signing policy `release-signing` (manual approval enabled) and an Artifact Configuration (`default`) matching the GitHub Actions zip bundle of both executables:
   ```xml
   <?xml version="1.0" encoding="utf-8"?>
   <artifact-configuration xmlns="http://signpath.io/artifact-configuration/v1">
     <zip-file>
       <pe-file-set>
         <include path="*.exe" />
         <for-each>
           <authenticode-sign />
         </for-each>
       </pe-file-set>
     </zip-file>
   </artifact-configuration>
   ```
4. Add these GitHub Actions settings in `Choeng-Rayu/rayucode-v2` (**Settings → Secrets and variables → Actions**):
   - Secret: `SIGNPATH_API_TOKEN`
   - Variable: `SIGNPATH_ORGANIZATION_ID`
   - Optional variables (defaults shown): `SIGNPATH_PROJECT_SLUG=rayucode-v2`, `SIGNPATH_SIGNING_POLICY_SLUG=release-signing`, `SIGNPATH_ARTIFACT_CONFIGURATION_SLUG=default`
   - Variable: `WINDOWS_SIGNING_REQUIRED=true` (enforces fail-closed signing so misconfiguration can never publish unsigned Windows binaries)
5. Trigger a release and approve the single signing request in SignPath (covers both x64 and ARM64 binaries at once). Confirm `Get-AuthenticodeSignature` reports `Valid` with an RFC 3161 timestamp.

### Option B (Paid alternative): Azure Artifact Signing (GitHub OIDC or client secret)

If eligible for [Azure Artifact Signing](https://azure.microsoft.com/products/artifact-signing) (note: individual accounts require US/Canada residency; organization accounts require a registered business in supported regions):

1. Create an Artifact Signing account and a public-trust certificate profile.
2. Create a Microsoft Entra application with either a federated OIDC credential for `Choeng-Rayu/rayucode-v2` GitHub Actions or a client secret, and grant it the **Artifact Signing Certificate Profile Signer** role.
3. Add GitHub Actions secrets: `AZURE_CLIENT_ID`, `AZURE_TENANT_ID`, plus `AZURE_SUBSCRIPTION_ID` (for OIDC) or `AZURE_CLIENT_SECRET` (for client-secret auth).
4. Add GitHub Actions variables (or secrets): `WINDOWS_SIGNING_ENDPOINT` (or `AZURE_SIGNING_ENDPOINT`, e.g. `https://eus.codesigning.azure.net/`), `WINDOWS_SIGNING_ACCOUNT` (or `AZURE_SIGNING_ACCOUNT`), `WINDOWS_SIGNING_CERTIFICATE_PROFILE` (or `AZURE_SIGNING_PROFILE`), and `WINDOWS_SIGNING_REQUIRED=true`.
5. Trigger a release and confirm `sign-windows` signs both executables via `Azure/artifact-signing-action@v2.0.0` and `Get-AuthenticodeSignature` returns `Valid`.

### Option C (Legacy PFX): `WIN_CSC_LINK` + `WIN_CSC_KEY_PASSWORD`

`.github/workflows/release.yml` also supports legacy PFX signing with `signtool.exe` when secrets `WIN_CSC_LINK` (file path or base64 PFX) and `WIN_CSC_KEY_PASSWORD` are configured.

The workflow applies SHA-256 Authenticode signatures and RFC 3161 timestamps before packaging, checksum generation, and release upload. Both x64 and ARM64 executables are signed on the x64 `windows-latest` `sign-windows` runner and verified with `scripts/verify_public_release.py --check-windows-pe --require-signed`.

Do not describe the Defender and SmartScreen rollout as complete until signing enforcement is active (`WINDOWS_SIGNING_REQUIRED=true`) and a public release has a valid signature.

## Release acceptance checklist

For every release that changes Windows behavior:

- [ ] Windows x64 CI build and targeted tests pass.
- [ ] Windows lifecycle end-to-end tests pass.
- [ ] x64 and ARM64 installer verification passes.
- [ ] Both `.exe` files have a valid, timestamped Authenticode signature.
- [ ] `SHA256SUMS` contains both Windows executables and archives.
- [ ] A clean Windows 11 machine installs, launches, updates, and uninstalls successfully.
- [ ] Defender Antivirus reports no named detection on the signed release.
- [ ] SmartScreen identifies the expected publisher. Any low-reputation warning is tracked separately from malware detection.
- [ ] The website Windows button points to a published asset and contains no preview or work-in-progress wording.
- [ ] Release notes mention material Windows fixes or limitations.

## Continuous integration

Windows is covered by:

- `.github/workflows/ci.yml`: release build, test compilation, targeted platform tests, runtime smoke tests, lifecycle end-to-end tests, installer verification, and PowerShell syntax checks.
- `.github/workflows/windows-smoke.yml`: manually dispatchable x64 and ARM64 smoke validation.
- `.github/workflows/release.yml`: x64 and ARM64 builds (`build-windows`), x64 `sign-windows` job (supports SignPath Foundation, Azure Artifact Signing OIDC/secret, or `WIN_CSC_LINK`; optional unless `WINDOWS_SIGNING_REQUIRED=true`), signature verification, `.tar.gz` packaging, `zstd` binary deltas, and `SHA256SUMS`. `publish-public-release` enforces that all 8 assets across all 6 OS/arch targets exist before publishing (so a missing Windows asset fails the release), followed by `verify-public-release` and `notify-desktop-repo` (`engine-released` dispatch to `Choeng-Rayu/rayucode-app`).

## Architecture notes

Unix domain sockets are replaced by Windows named pipes under `crates/rayucode-transport/src/windows.rs`. Platform-specific filesystem, process, update, and replacement behavior is selected at compile time with `#[cfg(windows)]`, so Windows support does not add runtime branching to Unix builds.

Windows launch-hotkey setup is implemented in `crates/rayucode-setup-hints/src/windows_setup.rs` and is only installed after explicit user consent.

## Reporting Windows problems

Include the following in a GitHub issue:

- Windows edition, version, and architecture
- RayuCode version from `rayu --version`
- Installation method
- Terminal and PowerShell version (`$PSVersionTable.PSVersion`)
- Exact Defender or SmartScreen message
- Defender threat name, if one was shown
- SHA-256 from `Get-FileHash`
- Authenticode status from `Get-AuthenticodeSignature`

Do not upload private configuration, credentials, session transcripts, or `.rayu` authentication files.
