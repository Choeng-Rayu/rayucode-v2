# Code Signing Policy (`rayucode-v2`)

Free code signing provided by [SignPath.io](https://signpath.io), certificate by [SignPath Foundation](https://signpath.org).

## Scope of Signed Artifacts

This policy applies to official Windows release executables built from the public [`Choeng-Rayu/rayucode-v2`](https://github.com/Choeng-Rayu/rayucode-v2) repository (MIT license):

- `rayu-windows-x86_64.exe` (and the identical executable inside `rayu-windows-x86_64.tar.gz`)
- `rayu-windows-aarch64.exe` (and the identical executable inside `rayu-windows-aarch64.tar.gz`)

Third-party binaries not compiled from this repository are not signed under this policy. Because the open-source certificate is issued to the SignPath Foundation, Windows displays **SignPath Foundation** as the verified publisher.

## Build Provenance & Signing Pipeline

- All signed Windows binaries are compiled exclusively on GitHub-hosted runners in [`.github/workflows/release.yml`](.github/workflows/release.yml) directly from tagged commits on `main` with a locked `Cargo.lock` (`cargo build --locked --release`).
- Both `x86_64` and `aarch64` binaries are transferred to the dedicated x64 `sign-windows` job, uploaded as a workflow artifact, and submitted via `signpath/github-action-submit-signing-request@v3`.
- Production signing uses the `release-signing` policy, which requires explicit human approval by a designated Approver after reviewing the workflow run and commit SHA.
- Before publication, CI verifies `Get-AuthenticodeSignature` (`Status == Valid` with an RFC 3161 timestamp) and checks the PE Authenticode Security Directory via `scripts/verify_public_release.py --check-windows-pe --require-signed`.

## Team Roles & Security Controls

All Committers, Reviewers, and Approvers must maintain active multi-factor authentication (MFA) on both GitHub and SignPath.

| Role | Responsibility | Members |
|---|---|---|
| **Committers / Authors** | Author code, maintain dependencies, and cut release tags on `main` | Repository maintainers (`Choeng-Rayu`) |
| **Reviewers** | Review pull requests, release workflows, and dependency updates | Repository maintainers (`Choeng-Rayu`) |
| **Approvers** | Inspect GitHub Actions build provenance and approve `release-signing` requests in SignPath | Repository owner (`Choeng-Rayu`) |

## Privacy & Telemetry

RayuCode will not transmit any personal data without clear notice and user control. Telemetry behavior, opt-out controls (`RAYU_NO_TELEMETRY=1`), and data handling are documented in [TELEMETRY.md](TELEMETRY.md).

## Reporting Security Issues

If you discover a vulnerability or suspect a compromised release artifact, please open a private security advisory on GitHub Security Advisories for `Choeng-Rayu/rayucode-v2` and verify hashes against `SHA256SUMS` before executing any binary.
