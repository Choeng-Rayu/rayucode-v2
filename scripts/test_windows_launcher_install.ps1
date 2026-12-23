param()

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$repoRoot = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$installScript = Join-Path $repoRoot 'scripts\install.ps1'

$originalLocalAppData = $env:LOCALAPPDATA
$originalImportOnly = $env:RAYU_INSTALL_PS1_IMPORT_ONLY
$testRoot = Join-Path $env:TEMP ("rayu-windows-launcher-tests-{0}" -f ([guid]::NewGuid().ToString('N')))
New-Item -ItemType Directory -Path $testRoot -Force | Out-Null

function Assert-True($Condition, [string]$Message) {
    if (-not $Condition) { throw $Message }
}

function Assert-Equal($Expected, $Actual, [string]$Message) {
    if ($Expected -ne $Actual) {
        throw "$Message`nExpected: $Expected`nActual:   $Actual"
    }
}

function Assert-PathCount([string]$PathValue, [string]$Entry, [int]$ExpectedCount, [string]$Message) {
    $entryKey = ConvertTo-RayuPathKey $Entry
    $count = 0
    foreach ($candidate in (Split-RayuPathList $PathValue)) {
        if ((ConvertTo-RayuPathKey $candidate) -eq $entryKey) { $count += 1 }
    }
    Assert-Equal $ExpectedCount $count $Message
}

try {
    $env:LOCALAPPDATA = Join-Path $testRoot 'LocalAppData'
    $env:RAYU_INSTALL_PS1_IMPORT_ONLY = '1'
    . $installScript

    $installDir = Join-Path $env:LOCALAPPDATA 'rayu\bin'
    $launcherPath = Join-Path $installDir 'rayu.exe'

    Write-Host 'test_launcher_path_localappdata'
    Assert-Equal $installDir (Get-DefaultRayuInstallDir) 'default installer path should live under LOCALAPPDATA\rayu\bin'
    Assert-Equal $launcherPath (Join-Path (Get-DefaultRayuInstallDir) 'rayu.exe') 'launcher path should be LOCALAPPDATA\rayu\bin\rayu.exe'

    Write-Host 'test_path_add_idempotent_dedupes_case_and_slashes'
    $installVariant = ($installDir.ToUpperInvariant() + '\')
    $currentPath = "C:\Tools;$installVariant;$installDir;C:\Tools\;C:\Other"
    $pathUpdate = Resolve-RayuPathUpdate -InstallDir $installDir -CurrentPath $currentPath
    Assert-Equal "$installDir;C:\Tools;C:\Tools\;C:\Other" $pathUpdate.Path 'install path update should prepend the canonical launcher dir without rewriting unrelated entries'
    Assert-PathCount $pathUpdate.Path $installDir 1 'updated PATH should contain exactly one rayu launcher dir'
    Assert-Equal 2 $pathUpdate.RemovedManagedEntries 'path update should remove both stale rayu launcher entries before re-adding one'
    Assert-Equal 0 $pathUpdate.RemovedDuplicateEntries 'path update should preserve unrelated duplicate entries'
    $secondUpdate = Resolve-RayuPathUpdate -InstallDir $installDir -CurrentPath $pathUpdate.Path
    Assert-Equal $false $secondUpdate.Changed 'second install path update should be idempotent'
    Assert-PathCount $secondUpdate.Path $installDir 1 'idempotent update should still contain exactly one launcher dir'

    Write-Host 'test_env_broadcast_called_once_when_path_changes'
    $script:setCalls = 0
    $script:broadcastCalls = 0
    $appliedPath = $null
    $setPathAction = { param($value) $script:setCalls += 1; $script:appliedPath = $value }
    $broadcastAction = { $script:broadcastCalls += 1 }
    $mockUpdate = Set-RayuUserPath -InstallDir $installDir -CurrentPath 'C:\Tools' -SetUserPathAction $setPathAction -BroadcastAction $broadcastAction
    Assert-Equal 1 $script:setCalls 'user PATH setter should be called once when PATH changes'
    Assert-Equal 1 $script:broadcastCalls 'environment broadcast should be called once when PATH changes'
    Assert-Equal $true $mockUpdate.Broadcasted 'path update should report broadcast when changed'
    $noChangeUpdate = Set-RayuUserPath -InstallDir $installDir -CurrentPath $script:appliedPath -SetUserPathAction $setPathAction -BroadcastAction $broadcastAction
    Assert-Equal 1 $script:setCalls 'user PATH setter should not be called when PATH is already correct'
    Assert-Equal 1 $script:broadcastCalls 'environment broadcast should not be called when PATH is unchanged'
    Assert-Equal $false $noChangeUpdate.Broadcasted 'unchanged path update should not report broadcast'

    Write-Host 'test_local_binary_version_output_parsing'
    Assert-Equal 'v0.47.0' (ConvertFrom-RayuVersionOutput 'rayu v0.47.0 (f7f5898c)') 'local artifact version parser should accept normal rayu --version output'
    Assert-Equal 'v0.47.0' (ConvertFrom-RayuVersionOutput 'rayu collects anonymous usage statistics. rayu v0.47.0 (f7f5898c)') 'local artifact version parser should accept fresh-profile telemetry before version output'
    Assert-Equal $null (ConvertFrom-RayuVersionOutput 'not a rayu binary') 'local artifact version parser should reject unrelated output'
    $freshProfileBinary = Join-Path $testRoot 'fresh-profile-version.cmd'
    Set-Content -LiteralPath $freshProfileBinary -Value "@echo off`r`n>&2 echo rayu collects anonymous usage statistics.`r`necho rayu v0.47.0 (f7f5898c)" -NoNewline
    Assert-Equal 'v0.47.0' (Get-RayuVersionFromBinary $freshProfileBinary) 'binary version probe should tolerate a successful fresh-profile telemetry notice on stderr'
    Assert-Equal '0xC0000135' (Format-RayuExitCode -1073741515) 'negative NTSTATUS exit codes should format as unsigned 8-digit hex'
    Assert-Equal '1' (Format-RayuExitCode 1) 'positive exit codes should format as decimal'
    $missingDllBinary = Join-Path $testRoot 'missing-dll.cmd'
    Set-Content -LiteralPath $missingDllBinary -Value "@echo off`r`nexit /b -1073741515" -NoNewline
    $missingDllMessage = ''
    try {
        Assert-RayuBinaryCandidate -BinaryPath $missingDllBinary -ExpectedVersion 'v3.0.3' | Out-Null
    } catch {
        $missingDllMessage = [string]$_
    }
    Assert-True ($missingDllMessage -match '0xC0000135' -and $missingDllMessage -match 'VCRUNTIME140\.dll') "missing DLL exit code should surface 0xC0000135 and VCRUNTIME140.dll guidance (got: $missingDllMessage)"
    Assert-Equal 0 $global:LASTEXITCODE 'version probe failures must not leave a non-zero global LASTEXITCODE'

    Write-Host 'test_windows_architecture_detection_prefers_native_arm64'
    Assert-Equal 'rayu-windows-x86_64' (Resolve-RayuWindowsArtifact @('X64', 'AMD64')) 'x64 Windows should select the x64 release asset'
    Assert-Equal 'rayu-windows-aarch64' (Resolve-RayuWindowsArtifact @('Arm64')) 'native ARM64 Windows should select the ARM64 release asset'
    Assert-Equal 'rayu-windows-aarch64' (Resolve-RayuWindowsArtifact @('X64', 'AMD64', 'ARM64')) 'emulated x64 PowerShell on Windows ARM64 should prefer the native ARM64 release asset'
    Assert-Equal $null (Resolve-RayuWindowsArtifact @('x86', 'unknown')) 'unsupported architectures should not silently select an asset'

    Write-Host 'test_release_checksum_validation'
    $checksumFile = Join-Path $testRoot 'checksum.bin'
    Set-Content -LiteralPath $checksumFile -Value 'known-content' -NoNewline
    $digest = (Get-FileHash -LiteralPath $checksumFile -Algorithm SHA256).Hash.ToLowerInvariant()
    $manifest = "$digest  nested/path/rayu-windows-x86_64.exe"
    $manifestBytes = [System.Text.Encoding]::UTF8.GetBytes($manifest)
    Assert-Equal $manifest (ConvertFrom-RayuWebContent -Content $manifest) 'web response decoder should preserve string content'
    Assert-Equal $manifest (ConvertFrom-RayuWebContent -Content $manifestBytes) 'web response decoder should decode Windows PowerShell 5.1 byte-array content as UTF-8'
    Assert-Equal $digest (Get-RayuSha256FromManifest -ManifestText (ConvertFrom-RayuWebContent -Content $manifestBytes) -AssetName 'rayu-windows-x86_64.exe') 'checksum parser should accept a manifest decoded from a byte-array web response'
    Assert-Equal $digest (Get-RayuSha256FromManifest -ManifestText $manifest -AssetName 'rayu-windows-x86_64.exe') 'checksum parser should match release assets by file name'
    Assert-Equal $null (Get-RayuSha256FromManifest -ManifestText $manifest -AssetName 'missing.exe') 'checksum parser should fail closed when the requested asset is absent'
    Assert-Equal $digest (Assert-RayuFileChecksum -FilePath $checksumFile -ExpectedSha256 $digest -AssetName 'rayu-windows-x86_64.exe') 'checksum validation should accept the matching digest'
    $checksumThrew = $false
    try {
        Assert-RayuFileChecksum -FilePath $checksumFile -ExpectedSha256 ('0' * 64) -AssetName 'rayu-windows-x86_64.exe' | Out-Null
    } catch {
        $checksumThrew = $true
    }
    Assert-Equal $true $checksumThrew 'checksum validation should reject a mismatched digest'
    Assert-Equal $false (Test-Path -LiteralPath $checksumFile) 'checksum validation should delete a mismatched download'
    $armManifest = "$digest  nested/path/rayu-windows-aarch64.exe"
    Assert-Equal $digest (Get-RayuSha256FromManifest -ManifestText $armManifest -AssetName 'rayu-windows-aarch64.exe') 'checksum parser should match the Windows ARM64 release asset'

    Write-Host 'test_temp_cleanup_tolerates_windows_short_paths'
    $installText = Get-Content -LiteralPath $installScript -Raw
    Assert-True ($installText -match '(?m)^\s*Get-Item -LiteralPath \$TempDir -ErrorAction SilentlyContinue \|\r?\n\s*Remove-Item -Recurse -Force -ErrorAction SilentlyContinue\s*$') 'temporary cleanup should resolve the item before removal so Windows 8.3 TEMP paths are tolerated'

    Write-Host 'test_optional_setup_and_source_build_are_opt_in'
    Assert-Equal $false ([bool]$ConfigureAlacritty) 'core install should not install an optional terminal by default'
    Assert-Equal $false ([bool]$ConfigureHotkey) 'core install should not add login persistence by default'
    Assert-Equal $false ([bool]$BuildFromSource) 'installer should not start a source build by default'
    Assert-True ($installText.Contains('will not start a long source build automatically')) 'missing release assets should produce an explicit source-build opt-in message'
    Assert-True ($installText.Contains('"--locked", "-p", "rayucode", "--bin", "rayu"')) 'source-build fallback should compile only the locked rayu binary target'

    Write-Host 'test_hotkey_shortcut_script_is_valid_powershell'
    $shortcutScript = Get-RayuHotkeyShortcutScript -StartupShortcutPath "C:\Users\Test User\AppData\Roaming\rayu's hotkey.lnk" -RayuExePath "C:\Program Files\rayu's bin\rayu.exe"
    Assert-True ($shortcutScript -match "(?m)^\`$shortcut\.TargetPath = 'powershell\.exe'\r?$") 'shortcut script should target PowerShell directly'
    Assert-True ($shortcutScript -match '(?m)^\$shortcut\.Arguments = .*ExecutionPolicy RemoteSigned.*--listen-windows-hotkey.*\r?$') 'shortcut script should launch the native listener with RemoteSigned'
    Assert-True (-not $shortcutScript.Contains('ExecutionPolicy Bypass')) 'shortcut script should not bypass PowerShell execution policy'
    Assert-True ($shortcutScript -match '(?m)^\$shortcut\.WindowStyle = 7\r?$') 'shortcut script should assign WindowStyle without escaping the variable name'
    Assert-True ($shortcutScript -match '(?m)^\$shortcut\.Save\(\)\r?$') 'shortcut script should call Save without escaping the variable name'
    Assert-True (-not $shortcutScript.Contains('`$shortcut')) 'shortcut script should not contain literal backticks before shortcut variables'
    [void][scriptblock]::Create($shortcutScript)
    Assert-True ($installText.Contains('RAYU_WINDOWS_SETUP_SKIP_PROCESS_LIFECYCLE')) 'isolated verification should be able to create shortcut files without stopping or spawning real user listeners'

    Write-Host 'test_upgrade_replaces_launcher_no_extra_path'
    $sourceDir = Join-Path $testRoot 'sources'
    New-Item -ItemType Directory -Path $sourceDir -Force | Out-Null
    $sourceV1 = Join-Path $sourceDir 'rayu-v1.exe'
    $sourceV2 = Join-Path $sourceDir 'rayu-v2.exe'
    Set-Content -Path $sourceV1 -Value 'version-one' -NoNewline
    Set-Content -Path $sourceV2 -Value 'version-two' -NoNewline
    Install-RayuLauncher -SourcePath $sourceV1 -LauncherPath $launcherPath | Out-Null
    Install-RayuLauncher -SourcePath $sourceV2 -LauncherPath $launcherPath | Out-Null
    Assert-Equal 'version-two' (Get-Content -Path $launcherPath -Raw) 'upgrade should replace launcher contents with the new build'
    $tempLaunchers = @(Get-ChildItem -LiteralPath $installDir -Filter '.rayu-launcher-*.tmp.exe' -Force -ErrorAction SilentlyContinue)
    Assert-Equal 0 $tempLaunchers.Count 'launcher upgrade should clean temporary files'
    $upgradePath = Resolve-RayuPathUpdate -InstallDir $installDir -CurrentPath $pathUpdate.Path
    Assert-Equal $false $upgradePath.Changed 'upgrade should not add another PATH entry when launcher dir is already present'
    Assert-PathCount $upgradePath.Path $installDir 1 'upgrade should preserve exactly one launcher PATH entry'

    Write-Host 'test_running_launcher_can_be_replaced'
    $runningDir = Join-Path $testRoot 'running-launcher'
    New-Item -ItemType Directory -Path $runningDir -Force | Out-Null
    $runningLauncher = Join-Path $runningDir 'rayu.exe'
    $replacementLauncher = Join-Path $runningDir 'replacement.exe'
    Copy-Item -LiteralPath (Join-Path $env:WINDIR 'System32\ping.exe') -Destination $runningLauncher
    Copy-Item -LiteralPath (Join-Path $env:WINDIR 'System32\where.exe') -Destination $replacementLauncher
    $runningProcess = Start-Process -FilePath $runningLauncher -ArgumentList @('-n', '30', '127.0.0.1') -WindowStyle Hidden -PassThru
    try {
        Start-Sleep -Milliseconds 500
        Assert-Equal $false $runningProcess.HasExited 'test launcher process should still be running before replacement'

        Install-RayuLauncher -SourcePath $replacementLauncher -LauncherPath $runningLauncher | Out-Null

        Assert-Equal (Get-FileHash -LiteralPath $replacementLauncher -Algorithm SHA256).Hash (Get-FileHash -LiteralPath $runningLauncher -Algorithm SHA256).Hash 'live upgrade should place the replacement at the stable launcher path'
        Assert-Equal $false $runningProcess.HasExited 'live upgrade should not terminate the process using the previous launcher'
        $runningBackups = @(Get-ChildItem -LiteralPath $runningDir -Filter '.rayu-launcher-old-*.exe' -Force -ErrorAction SilentlyContinue)
        Assert-Equal 1 $runningBackups.Count 'live upgrade should retain exactly one locked old launcher until the process exits'
    } finally {
        Stop-ProcessTree -ProcessId $runningProcess.Id
        try { Wait-Process -Id $runningProcess.Id -Timeout 10 -ErrorAction SilentlyContinue } catch {}
    }
    Remove-RayuStaleReplacementBackups -Directory $runningDir
    $runningBackups = @(Get-ChildItem -LiteralPath $runningDir -Filter '.rayu-launcher-old-*.exe' -Force -ErrorAction SilentlyContinue)
    Assert-Equal 0 $runningBackups.Count 'stale live-upgrade launchers should be removable after the old process exits'

    Write-Host 'test_launcher_replacement_failure_rolls_back'
    $rollbackDir = Join-Path $testRoot 'launcher-rollback'
    New-Item -ItemType Directory -Path $rollbackDir -Force | Out-Null
    $rollbackLauncher = Join-Path $rollbackDir 'rayu.exe'
    $rollbackSource = Join-Path $rollbackDir 'replacement.exe'
    Set-Content -LiteralPath $rollbackLauncher -Value 'known-good' -NoNewline
    Set-Content -LiteralPath $rollbackSource -Value 'replacement' -NoNewline
    $script:injectLauncherMoveFailure = $true
    function Move-Item {
        [CmdletBinding()]
        param(
            [string]$Path,
            [string]$LiteralPath,
            [Parameter(Mandatory = $true)][string]$Destination,
            [switch]$Force
        )
        $source = if ($PSBoundParameters.ContainsKey('LiteralPath')) { $LiteralPath } else { $Path }
        if ($script:injectLauncherMoveFailure -and $source -like '*.tmp.exe' -and $Destination -eq $rollbackLauncher) {
            $script:injectLauncherMoveFailure = $false
            throw 'simulated final launcher move failure'
        }
        $moveArgs = @{ Destination = $Destination }
        if ($PSBoundParameters.ContainsKey('LiteralPath')) { $moveArgs.LiteralPath = $LiteralPath } else { $moveArgs.Path = $Path }
        if ($Force) { $moveArgs.Force = $true }
        Microsoft.PowerShell.Management\Move-Item @moveArgs
    }
    $rollbackThrew = $false
    try {
        Install-RayuLauncher -SourcePath $rollbackSource -LauncherPath $rollbackLauncher | Out-Null
    } catch {
        $rollbackThrew = $true
    } finally {
        Remove-Item Function:\Move-Item -ErrorAction SilentlyContinue
    }
    Assert-Equal $true $rollbackThrew 'launcher replacement should surface a final move failure'
    Assert-Equal 'known-good' (Get-Content -LiteralPath $rollbackLauncher -Raw) 'launcher replacement should restore the previous stable launcher after a final move failure'
    Assert-Equal 0 @(Get-ChildItem -LiteralPath $rollbackDir -Filter '.rayu-launcher-*.tmp.exe' -Force -ErrorAction SilentlyContinue).Count 'rollback should remove temporary launcher files'
    Assert-Equal 0 @(Get-ChildItem -LiteralPath $rollbackDir -Filter '.rayu-launcher-old-*.exe' -Force -ErrorAction SilentlyContinue).Count 'rollback should restore rather than retain the previous launcher backup'

    Write-Host 'test_stable_and_version_executables_use_staged_replacement'
    Assert-True ($installText -match 'Install-RayuExecutable -SourcePath \$VersionSource -DestinationPath \$DestBin -ValidateStaged \$validateVersionStaged') 'versioned executable should use staged validation and move-aside replacement'
    Assert-True ($installText -match 'Install-RayuExecutable -SourcePath \$DestBin -DestinationPath \$StableBin') 'stable executable should use staged move-aside replacement'
    Assert-True ($installText -match 'Install-RayuLauncher -SourcePath \$StableBin -LauncherPath \$LauncherPath') 'launcher should keep using the shared move-aside replacement helper'

    Write-Host 'test_locked_stable_and_version_executables_can_be_replaced'
    $executableRoot = Join-Path $testRoot 'locked-executables'
    $stableDir = Join-Path $executableRoot 'stable'
    $versionDir = Join-Path $executableRoot 'versions\1.2.3'
    $siblingVersionDir = Join-Path $executableRoot 'versions\1.2.2'
    New-Item -ItemType Directory -Path $stableDir, $versionDir, $siblingVersionDir -Force | Out-Null
    $stableBinary = Join-Path $stableDir 'rayu.exe'
    $versionBinary = Join-Path $versionDir 'rayu.exe'
    $siblingVersionBinary = Join-Path $siblingVersionDir 'rayu.exe'
    $siblingManifest = Join-Path $siblingVersionDir '.sha256'
    # The bin-mode download path is `rayu.download` without an `.exe` suffix.
    # Staging must still validate and execute it through the `.tmp.exe` name.
    $replacementSource = Join-Path $executableRoot 'rayu.download'
    Copy-Item -LiteralPath (Join-Path $env:WINDIR 'System32\ping.exe') -Destination $stableBinary
    Copy-Item -LiteralPath (Join-Path $env:WINDIR 'System32\ping.exe') -Destination $versionBinary
    Copy-Item -LiteralPath (Join-Path $env:WINDIR 'System32\where.exe') -Destination $replacementSource
    Set-Content -LiteralPath $siblingVersionBinary -Value 'immutable-sibling' -NoNewline
    Set-Content -LiteralPath $siblingManifest -Value 'immutable-manifest' -NoNewline
    $stableProcess = Start-Process -FilePath $stableBinary -ArgumentList @('-n', '30', '127.0.0.1') -WindowStyle Hidden -PassThru
    $versionProcess = Start-Process -FilePath $versionBinary -ArgumentList @('-n', '30', '127.0.0.1') -WindowStyle Hidden -PassThru
    try {
        Start-Sleep -Milliseconds 500
        Assert-Equal $false $stableProcess.HasExited 'test stable binary process should be running before replacement'
        Assert-Equal $false $versionProcess.HasExited 'test version binary process should be running before replacement'

        Install-RayuExecutable -SourcePath $replacementSource -DestinationPath $stableBinary | Out-Null
        Install-RayuExecutable -SourcePath $replacementSource -DestinationPath $versionBinary | Out-Null

        $replacementHash = (Get-FileHash -LiteralPath $replacementSource -Algorithm SHA256).Hash
        Assert-Equal $replacementHash (Get-FileHash -LiteralPath $stableBinary -Algorithm SHA256).Hash 'locked stable binary should be replaced via move-aside'
        Assert-Equal $replacementHash (Get-FileHash -LiteralPath $versionBinary -Algorithm SHA256).Hash 'locked versioned binary should be replaced via move-aside'
        Assert-Equal $false $stableProcess.HasExited 'stable replacement should not terminate the process using the previous executable'
        Assert-Equal $false $versionProcess.HasExited 'version replacement should not terminate the process using the previous executable'
        Assert-Equal 1 @(Get-ChildItem -LiteralPath $stableDir -Filter '.rayu-launcher-old-*.exe' -Force -ErrorAction SilentlyContinue).Count 'stable replacement should retain one locked backup until the process exits'
        Assert-Equal 1 @(Get-ChildItem -LiteralPath $versionDir -Filter '.rayu-launcher-old-*.exe' -Force -ErrorAction SilentlyContinue).Count 'version replacement should retain one locked backup until the process exits'
        Assert-Equal 0 @(Get-ChildItem -LiteralPath $stableDir -Filter '.rayu-launcher-*.tmp.exe' -Force -ErrorAction SilentlyContinue).Count 'stable replacement should clean temporary files'
        Assert-Equal 0 @(Get-ChildItem -LiteralPath $versionDir -Filter '.rayu-launcher-*.tmp.exe' -Force -ErrorAction SilentlyContinue).Count 'version replacement should clean temporary files'
        Assert-Equal 'immutable-sibling' (Get-Content -LiteralPath $siblingVersionBinary -Raw) 'replacing one version executable should preserve other immutable versions'
        Assert-Equal 'immutable-manifest' (Get-Content -LiteralPath $siblingManifest -Raw) 'replacing one version executable should preserve sibling integrity manifests'
    } finally {
        Stop-ProcessTree -ProcessId $stableProcess.Id
        Stop-ProcessTree -ProcessId $versionProcess.Id
        try { Wait-Process -Id $stableProcess.Id -Timeout 10 -ErrorAction SilentlyContinue } catch {}
        try { Wait-Process -Id $versionProcess.Id -Timeout 10 -ErrorAction SilentlyContinue } catch {}
    }
    Remove-RayuStaleReplacementBackups -Directory $stableDir
    Remove-RayuStaleReplacementBackups -Directory $versionDir
    Assert-Equal 0 @(Get-ChildItem -LiteralPath $stableDir -Filter '.rayu-launcher-old-*.exe' -Force -ErrorAction SilentlyContinue).Count 'stale stable backups should be removable after the old process exits'
    Assert-Equal 0 @(Get-ChildItem -LiteralPath $versionDir -Filter '.rayu-launcher-old-*.exe' -Force -ErrorAction SilentlyContinue).Count 'stale version backups should be removable after the old process exits'

    Write-Host 'test_version_replacement_validation_and_rollback'
    $versionRollbackDir = Join-Path $testRoot 'version-rollback'
    New-Item -ItemType Directory -Path $versionRollbackDir -Force | Out-Null
    $versionRollbackBinary = Join-Path $versionRollbackDir 'rayu.exe'
    $versionRollbackSource = Join-Path $versionRollbackDir 'replacement.exe'
    Set-Content -LiteralPath $versionRollbackBinary -Value 'known-good-version' -NoNewline
    Set-Content -LiteralPath $versionRollbackSource -Value 'replacement-version' -NoNewline

    $validationThrew = $false
    try {
        Install-RayuExecutable -SourcePath $versionRollbackSource -DestinationPath $versionRollbackBinary -ValidateStaged { param($staged) throw 'simulated staged validation failure' } | Out-Null
    } catch {
        $validationThrew = $true
    }
    Assert-Equal $true $validationThrew 'staged validation failure should surface'
    Assert-Equal 'known-good-version' (Get-Content -LiteralPath $versionRollbackBinary -Raw) 'staged validation failure should preserve the existing version executable'
    Assert-Equal 0 @(Get-ChildItem -LiteralPath $versionRollbackDir -Filter '.rayu-launcher-old-*.exe' -Force -ErrorAction SilentlyContinue).Count 'staged validation failure should not move the existing version executable aside'
    Assert-Equal 0 @(Get-ChildItem -LiteralPath $versionRollbackDir -Filter '.rayu-launcher-*.tmp.exe' -Force -ErrorAction SilentlyContinue).Count 'staged validation failure should remove the temporary version executable'

    $script:injectVersionMoveFailure = $true
    function Move-Item {
        [CmdletBinding()]
        param(
            [string]$Path,
            [string]$LiteralPath,
            [Parameter(Mandatory = $true)][string]$Destination,
            [switch]$Force
        )
        $source = if ($PSBoundParameters.ContainsKey('LiteralPath')) { $LiteralPath } else { $Path }
        if ($script:injectVersionMoveFailure -and $source -like '*.tmp.exe' -and $Destination -eq $versionRollbackBinary) {
            $script:injectVersionMoveFailure = $false
            throw 'simulated final version move failure'
        }
        $moveArgs = @{ Destination = $Destination }
        if ($PSBoundParameters.ContainsKey('LiteralPath')) { $moveArgs.LiteralPath = $LiteralPath } else { $moveArgs.Path = $Path }
        if ($Force) { $moveArgs.Force = $true }
        Microsoft.PowerShell.Management\Move-Item @moveArgs
    }
    $versionRollbackThrew = $false
    try {
        Install-RayuExecutable -SourcePath $versionRollbackSource -DestinationPath $versionRollbackBinary | Out-Null
    } catch {
        $versionRollbackThrew = $true
    } finally {
        Remove-Item Function:\Move-Item -ErrorAction SilentlyContinue
    }
    Assert-Equal $true $versionRollbackThrew 'version replacement should surface a final move failure'
    Assert-Equal 'known-good-version' (Get-Content -LiteralPath $versionRollbackBinary -Raw) 'version replacement should restore the previous executable after a final move failure'
    Assert-Equal 0 @(Get-ChildItem -LiteralPath $versionRollbackDir -Filter '.rayu-launcher-*.tmp.exe' -Force -ErrorAction SilentlyContinue).Count 'version rollback should remove temporary executable files'
    Assert-Equal 0 @(Get-ChildItem -LiteralPath $versionRollbackDir -Filter '.rayu-launcher-old-*.exe' -Force -ErrorAction SilentlyContinue).Count 'version rollback should restore rather than retain the previous executable backup'

    Write-Host 'test_uninstall_removes_launcher_and_only_rayu_path'
    $removeCurrentPath = "$installDir;C:\Keep;$installVariant;C:\Keep"
    $removeUpdate = Resolve-RayuPathUpdate -InstallDir $installDir -CurrentPath $removeCurrentPath -RemoveOnly
    Assert-Equal 'C:\Keep;C:\Keep' $removeUpdate.Path 'uninstall path cleanup should remove only rayu-managed entries and preserve unrelated entries'
    Assert-Equal 2 $removeUpdate.RemovedManagedEntries 'uninstall path cleanup should remove all rayu launcher dir variants'
    Assert-PathCount $removeUpdate.Path $installDir 0 'uninstall path cleanup should leave no rayu launcher dir entries'

    Write-Host 'test_sac_channel_routing_matrix'
    $script:mockSacState = 'Off'
    $script:mockBinarySigned = $false
    $script:mockStoreAvailable = $false
    function Get-RayuSmartAppControlState { return $script:mockSacState }
    function Test-RayuReleaseBinarySigned([string]$ReleaseTag) { return $script:mockBinarySigned }
    function Test-RayuMicrosoftStoreAvailable { return $script:mockStoreAvailable }
    try {
        $script:BuildFromSource = $false
        $script:mockSacState = 'Off'
        $script:mockBinarySigned = $false
        $script:mockStoreAvailable = $false
        Assert-Equal 'Release' (Resolve-RayuInstallChannel -RequestedChannel 'Auto' -ReleaseTag 'v3.0.112' -HasLocalArtifact $false) 'SAC Off should keep the native Release fast path'

        $script:mockSacState = 'Evaluation'
        Assert-Equal 'Release' (Resolve-RayuInstallChannel -RequestedChannel 'Auto' -ReleaseTag 'v3.0.112' -HasLocalArtifact $false) 'SAC Evaluation does not block and should keep the native Release fast path'

        $script:mockSacState = 'Enforcement'
        $script:mockBinarySigned = $true
        Assert-Equal 'Release' (Resolve-RayuInstallChannel -RequestedChannel 'Auto' -ReleaseTag 'v3.0.112' -HasLocalArtifact $false) 'SAC Enforcement with a signed release should keep the native Release fast path'

        $script:mockBinarySigned = $false
        $script:mockStoreAvailable = $true
        Assert-Equal 'Store' (Resolve-RayuInstallChannel -RequestedChannel 'Auto' -ReleaseTag 'v3.0.112' -HasLocalArtifact $false) 'SAC Enforcement with unsigned release and Store product should choose Store'

        $script:mockStoreAvailable = $false
        Assert-Equal 'Blocked' (Resolve-RayuInstallChannel -RequestedChannel 'Auto' -ReleaseTag 'v3.0.112' -HasLocalArtifact $false) 'SAC Enforcement with unsigned release and no Store product should ask, and never pick Node by itself'

        Assert-Equal 'Release' (Resolve-RayuInstallChannel -RequestedChannel 'Auto' -ReleaseTag 'v3.0.112' -HasLocalArtifact $true) 'Explicit local artifact should stay on Release path'
        $script:BuildFromSource = $true
        Assert-Equal 'Release' (Resolve-RayuInstallChannel -RequestedChannel 'Auto' -ReleaseTag 'v3.0.112' -HasLocalArtifact $false) 'Explicit -BuildFromSource should stay on Release path'
        $script:BuildFromSource = $false

        Assert-Equal 'Release' (Resolve-RayuInstallChannel -RequestedChannel 'Release' -ReleaseTag 'v3.0.112' -HasLocalArtifact $false) 'Explicit -Channel Release should stay on Release'
        $script:mockSacState = 'Off'
        Assert-Equal 'Node' (Resolve-RayuInstallChannel -RequestedChannel 'Node' -ReleaseTag 'v3.0.112' -HasLocalArtifact $false) 'Explicit -Channel Node should choose Node even when SAC is Off'

        $storeErr = ''
        try {
            Resolve-RayuInstallChannel -RequestedChannel 'Store' -ReleaseTag 'v3.0.112' -HasLocalArtifact $false | Out-Null
        } catch {
            $storeErr = [string]$_
        }
        Assert-True ($storeErr -match '-Channel Node') "Unavailable -Channel Store should mention -Channel Node (got: $storeErr)"

        $script:mockStoreAvailable = $true
        Assert-Equal 'Store' (Resolve-RayuInstallChannel -RequestedChannel 'Store' -ReleaseTag 'v3.0.112' -HasLocalArtifact $false) 'Explicit -Channel Store should choose Store when available'
    } finally {
        Remove-Item Function:\Get-RayuSmartAppControlState -ErrorAction SilentlyContinue
        Remove-Item Function:\Test-RayuReleaseBinarySigned -ErrorAction SilentlyContinue
        Remove-Item Function:\Test-RayuMicrosoftStoreAvailable -ErrorAction SilentlyContinue
        . $installScript
    }

    Write-Host 'test_sac_blocked_guidance_is_accurate'
    $script:mockSacGuidanceState = 'Enforcement'
    function Get-RayuSmartAppControlState { return $script:mockSacGuidanceState }
    try {
        $guidanceMsg = ''
        try {
            Write-RayuSmartAppControlBlockedGuidance -BinaryPath 'C:\test\rayu.exe' -ReleaseTag 'v3.0.112'
        } catch {
            $guidanceMsg = [string]$_
        }
        Assert-True ($guidanceMsg -match 'Smart App Control \(Enforcement mode\)') "SAC Enforcement guidance should report Enforcement mode (got: $guidanceMsg)"
        Assert-True ($guidanceMsg -match '-Channel Node') "SAC guidance should recommend -Channel Node (got: $guidanceMsg)"
        Assert-True ($guidanceMsg -match 'install-rayu-legacy\.ps1') "SAC guidance should include the direct Node installer URL (got: $guidanceMsg)"
        Assert-True ($guidanceMsg -match 'wsl --install') "SAC guidance should offer the new Rayu in WSL (got: $guidanceMsg)"
        Assert-True ($guidanceMsg.IndexOf('wsl --install') -lt $guidanceMsg.IndexOf('-Channel Node')) 'SAC guidance should name the new Rayu before the old one'
        Assert-True ($guidanceMsg -match 'NOT recommended') "SAC guidance should warn against disabling Smart App Control (got: $guidanceMsg)"
        Assert-True ($guidanceMsg -notmatch 'SignPath-signed') "SAC guidance must not falsely claim RayuCode Desktop ships SignPath-signed (got: $guidanceMsg)"
        Assert-True ($guidanceMsg -notmatch 'install-desktop\.ps1') "SAC guidance must not point SAC users to the unsigned Desktop installer (got: $guidanceMsg)"
        Assert-True ($guidanceMsg -notmatch 'local builds run under Smart App Control') "SAC guidance must not falsely claim local builds bypass Smart App Control (got: $guidanceMsg)"
        Assert-True ($guidanceMsg -notmatch '-BuildFromSource') "SAC guidance must not recommend -BuildFromSource under SAC (got: $guidanceMsg)"

        $script:mockSacGuidanceState = 'Off'
        $wdacMsg = ''
        try {
            Write-RayuSmartAppControlBlockedGuidance -BinaryPath 'C:\test\rayu.exe' -ReleaseTag 'v3.0.112'
        } catch {
            $wdacMsg = [string]$_
        }
        Assert-True ($wdacMsg -match 'Windows Application Control policy blocked') "Non-SAC 4551 block should describe Application Control policy rather than 'Off mode' (got: $wdacMsg)"
        Assert-True ($wdacMsg -notmatch 'Off mode') "Non-SAC 4551 block must not say '(Off mode)' (got: $wdacMsg)"
    } finally {
        Remove-Item Function:\Get-RayuSmartAppControlState -ErrorAction SilentlyContinue
        . $installScript
    }

    Write-Host 'test_node_channel_invokes_scriptblock_with_npm_tarball_and_strips_bom'
    $script:capturedNodeArgs = $null
    $mockLegacyScript = ([char]0xFEFF) + @'
param(
    [string]$Version,
    [string]$Dir,
    [switch]$NoModifyPath,
    [switch]$NpmTarball,
    [switch]$Quiet
)
$script:capturedNodeArgs = @{
    Version = $Version
    Dir = $Dir
    NoModifyPath = [bool]$NoModifyPath
    NpmTarball = [bool]$NpmTarball
    Quiet = [bool]$Quiet
    EnvInstallerUrl = $env:RAYU_INSTALLER_URL
}
'@
    function Invoke-WebRequest {
        param(
            [switch]$UseBasicParsing,
            [Parameter(Mandatory = $true)][string]$Uri
        )
        return [pscustomobject]@{ Content = [System.Text.Encoding]::UTF8.GetBytes($mockLegacyScript) }
    }
    $savedRayuInstallerUrl = [Environment]::GetEnvironmentVariable('RAYU_INSTALLER_URL', 'Process')
    [Environment]::SetEnvironmentVariable('RAYU_INSTALLER_URL', $null, 'Process')
    $savedNoModifyPath = $script:NoModifyPath
    $savedQuiet = $script:Quiet
    try {
        $script:NoModifyPath = $true
        $script:Quiet = $true
        Install-RayuFromNodeChannel -Reason 'Smart App Control Enforcement active' -NodeVersion '' -TargetDir ''
        Assert-True ($null -ne $script:capturedNodeArgs) 'Node channel should execute the downloaded installer scriptblock'
        Assert-Equal $true $script:capturedNodeArgs.NpmTarball 'Node channel must always pass -NpmTarball so it never attempts an unsigned native .exe'
        Assert-Equal '' $script:capturedNodeArgs.Version 'Auto fallback must pass an empty -Version so a v3 tag never leaks into npm'
        Assert-Equal $true $script:capturedNodeArgs.NoModifyPath 'Node channel should forward -NoModifyPath'
        Assert-Equal $true $script:capturedNodeArgs.Quiet 'Node channel should forward -Quiet'
        Assert-Equal $LegacyInstallerUrl $script:capturedNodeArgs.EnvInstallerUrl 'Node channel should expose LegacyInstallerUrl to the child installer'
        Assert-Equal $null ([Environment]::GetEnvironmentVariable('RAYU_INSTALLER_URL', 'Process')) 'Node channel should restore RAYU_INSTALLER_URL after finishing'
        Assert-Equal 0 $global:LASTEXITCODE 'Node channel should leave LASTEXITCODE at 0'
    } finally {
        $script:NoModifyPath = $savedNoModifyPath
        $script:Quiet = $savedQuiet
        [Environment]::SetEnvironmentVariable('RAYU_INSTALLER_URL', $savedRayuInstallerUrl, 'Process')
        Remove-Item Function:\Invoke-WebRequest -ErrorAction SilentlyContinue
    }

    Write-Host 'test_node_shadowing_removes_sac_blocked_exe_and_keeps_working_exe'
    $shadowRoot = Join-Path $testRoot 'shadow-check'
    $shadowV3Dir = Join-Path $shadowRoot 'v3bin'
    $shadowNodeDir = Join-Path $shadowRoot 'nodebin'
    New-Item -ItemType Directory -Path $shadowV3Dir, $shadowNodeDir -Force | Out-Null
    $shadowV3Exe = Join-Path $shadowV3Dir 'rayu.exe'
    $shadowV3Alias = Join-Path $shadowV3Dir 'rayucode.exe'
    $shadowNodeCmd = Join-Path $shadowNodeDir 'rayu.cmd'
    Set-Content -LiteralPath $shadowV3Exe -Value 'blocked-exe' -NoNewline
    Set-Content -LiteralPath $shadowV3Alias -Value 'blocked-alias' -NoNewline
    Set-Content -LiteralPath $shadowNodeCmd -Value '@echo 2.6.4' -NoNewline

    $savedInstallDir = $script:InstallDir
    $script:mockProbeBlocked = $true
    function Invoke-RayuVersionProbe([string]$BinaryPath) {
        if ($script:mockProbeBlocked) {
            return [pscustomobject]@{
                Version = $null
                ExitCode = 4551
                Output = ''
                ErrorMessage = 'An Application Control policy has blocked this file'
                IsApplicationControlBlocked = $true
            }
        }
        return [pscustomobject]@{
            Version = 'v3.0.110'
            ExitCode = 0
            Output = 'rayu v3.0.110'
            ErrorMessage = $null
            IsApplicationControlBlocked = $false
        }
    }
    try {
        $script:InstallDir = $shadowV3Dir
        Repair-RayuNodeShadowing -TargetDir $shadowNodeDir
        Assert-Equal $false (Test-Path -LiteralPath $shadowV3Exe) 'SAC-blocked v3 rayu.exe should be removed so rayu resolves to rayu.cmd'
        Assert-Equal $false (Test-Path -LiteralPath $shadowV3Alias) 'SAC-blocked v3 rayucode.exe should be removed alongside rayu.exe'
        Assert-Equal $true (Test-Path -LiteralPath $shadowNodeCmd) 'Node rayu.cmd launcher should remain intact'

        Set-Content -LiteralPath $shadowV3Exe -Value 'working-exe' -NoNewline
        $script:mockProbeBlocked = $false
        Repair-RayuNodeShadowing -TargetDir $shadowNodeDir
        Assert-Equal $true (Test-Path -LiteralPath $shadowV3Exe) 'Working (non-blocked) v3 rayu.exe must not be deleted silently'
    } finally {
        $script:InstallDir = $savedInstallDir
        Remove-Item Function:\Invoke-RayuVersionProbe -ErrorAction SilentlyContinue
        . $installScript
    }

    Write-Host 'test_invoke_install_auto_sac_and_explicit_node_channel'
    $script:nodeChannelCalls = @()
    $script:latestLookupCalls = 0
    function Get-LatestRayuReleaseTag {
        $script:latestLookupCalls += 1
        return 'v3.0.112'
    }
    function Get-RayuSmartAppControlState { return 'Enforcement' }
    function Test-RayuReleaseBinarySigned([string]$ReleaseTag) { return $false }
    function Test-RayuMicrosoftStoreAvailable { return $false }
    function Install-RayuFromNodeChannel {
        param([string]$Reason = '', [string]$NodeVersion = '', [string]$TargetDir = '')
        $script:nodeChannelCalls += [pscustomobject]@{
            Reason = $Reason
            NodeVersion = $NodeVersion
            TargetDir = $TargetDir
        }
    }
    $script:mockCanAsk = $true
    $script:mockWsl = 'Ubuntu'
    $script:mockReplies = @()
    $script:wslInstalls = @()
    function Test-RayuCanAsk { return $script:mockCanAsk }
    function Get-RayuWslDistribution { return $script:mockWsl }
    function Install-RayuInWsl([string]$Distribution) { $script:wslInstalls += $Distribution }
    function Read-Host([string]$Prompt) {
        $reply, $script:mockReplies = $script:mockReplies
        return $reply
    }
    $savedChannel = $script:Channel
    $savedVersion = $script:Version
    $savedArtifactExe = $script:ArtifactExePath
    $savedArtifactTgz = $script:ArtifactTgzPath
    $savedInstallDir2 = $script:InstallDir
    try {
        $script:ArtifactExePath = ''
        $script:ArtifactTgzPath = ''
        $script:InstallDir = Get-DefaultRayuInstallDir

        # Explicit -Channel Node skips GitHub latest release lookup and preserves explicit version
        $script:Channel = 'Node'
        $script:Version = '2.6.4'
        Invoke-RayuInstall
        Assert-Equal 0 $script:latestLookupCalls 'Explicit -Channel Node should not call GitHub Get-LatestRayuReleaseTag'
        Assert-Equal 1 $script:nodeChannelCalls.Count 'Explicit -Channel Node should invoke Install-RayuFromNodeChannel once'
        Assert-Equal '2.6.4' $script:nodeChannelCalls[0].NodeVersion 'Explicit -Channel Node should forward user -Version'
        Assert-Equal '' $script:nodeChannelCalls[0].TargetDir 'Default InstallDir should let Node channel install into its standard ~/.rayu/bin'

        # Auto under SAC Enforcement + unsigned release asks. Only a clear choice gets Node
        $script:Channel = 'Auto'
        $script:Version = ''
        $script:mockReplies = @('2')
        Invoke-RayuInstall
        Assert-Equal 1 $script:latestLookupCalls 'Auto mode should resolve latest release tag to check signing status'
        Assert-Equal 2 $script:nodeChannelCalls.Count 'Choosing the old version should invoke Install-RayuFromNodeChannel'
        Assert-Equal '' $script:nodeChannelCalls[1].NodeVersion 'The Rust v3 tag must not be passed to the Node installer'
        Assert-True ($script:nodeChannelCalls[1].Reason -match 'Smart App Control \(Enforcement mode\)') 'The reason should name Smart App Control'

        # Enter takes the new Rayu in WSL
        $script:Version = ''
        $script:mockReplies = @('')
        Invoke-RayuInstall
        Assert-Equal 'Ubuntu' ($script:wslInstalls -join ',') 'Enter should install the new Rayu in WSL when there is one'

        # Without WSL, Enter, a wrong answer or nobody to ask installs nothing
        $script:mockWsl = ''
        foreach ($case in @(
            @{ Ask = $true; Replies = @('') },
            @{ Ask = $true; Replies = @('x', '0', '9') },
            @{ Ask = $false; Replies = @() }
        )) {
            $script:mockCanAsk = $case.Ask
            $script:mockReplies = $case.Replies
            $script:Version = ''
            $stopped = ''
            try { Invoke-RayuInstall } catch { $stopped = [string]$_ }
            Assert-True ($stopped -match 'Nothing was installed') "Without a clear choice nothing should be installed (got: $stopped)"
        }
        Assert-Equal 2 $script:nodeChannelCalls.Count 'Node must never be installed without the choice of the user'
        Assert-Equal 1 $script:wslInstalls.Count 'WSL must not be used without the choice of the user'
    } finally {
        $script:Channel = $savedChannel
        $script:Version = $savedVersion
        $script:ArtifactExePath = $savedArtifactExe
        $script:ArtifactTgzPath = $savedArtifactTgz
        $script:InstallDir = $savedInstallDir2
        Remove-Item Function:\Get-LatestRayuReleaseTag -ErrorAction SilentlyContinue
        Remove-Item Function:\Get-RayuSmartAppControlState -ErrorAction SilentlyContinue
        Remove-Item Function:\Test-RayuReleaseBinarySigned -ErrorAction SilentlyContinue
        Remove-Item Function:\Test-RayuMicrosoftStoreAvailable -ErrorAction SilentlyContinue
        Remove-Item Function:\Install-RayuFromNodeChannel -ErrorAction SilentlyContinue
        foreach ($mock in @('Test-RayuCanAsk', 'Get-RayuWslDistribution', 'Install-RayuInWsl', 'Read-Host')) {
            Remove-Item "Function:\$mock" -ErrorAction SilentlyContinue
        }
        . $installScript
    }

    Write-Host 'test_runtime_app_control_block_fallback_in_auto_vs_release'
    $runtimeTestRoot = Join-Path $testRoot 'runtime-4551'
    New-Item -ItemType Directory -Path $runtimeTestRoot -Force | Out-Null
    $fakePayload = 'fake-unsigned-pe-bytes'
    $fakePayloadPath = Join-Path $runtimeTestRoot 'payload.bin'
    Set-Content -LiteralPath $fakePayloadPath -Value $fakePayload -NoNewline
    $fakePayloadSha = (Get-FileHash -LiteralPath $fakePayloadPath -Algorithm SHA256).Hash.ToLowerInvariant()

    $script:runtimeNodeFallbackCalls = @()
    function Get-RayuSmartAppControlState { return 'Off' }
    function Get-LatestRayuReleaseTag { return 'v3.0.112' }
    function Get-RayuReleaseDownloadBases([string]$ReleaseTag) { return @('https://example.invalid/releases/v3.0.112') }
    function Get-ReleaseChecksum([string]$ReleaseTag, [string]$AssetName) { return $fakePayloadSha }
    function Invoke-WebRequest {
        param(
            [switch]$UseBasicParsing,
            [Parameter(Mandatory = $true)][string]$Uri,
            [string]$OutFile
        )
        if ($OutFile) {
            Copy-Item -LiteralPath $fakePayloadPath -Destination $OutFile -Force
            return
        }
        return [pscustomobject]@{ Content = '' }
    }
    function Invoke-RayuVersionProbe([string]$BinaryPath) {
        return [pscustomobject]@{
            Version = $null
            ExitCode = 4551
            Output = ''
            ErrorMessage = 'An Application Control policy has blocked this file'
            IsApplicationControlBlocked = $true
        }
    }
    function Install-RayuFromNodeChannel {
        param([string]$Reason = '', [string]$NodeVersion = '', [string]$TargetDir = '')
        $script:runtimeNodeFallbackCalls += [pscustomobject]@{
            Reason = $Reason
            NodeVersion = $NodeVersion
            TargetDir = $TargetDir
        }
    }

    function Test-RayuCanAsk { return $true }
    function Get-RayuWslDistribution { return '' }
    function Read-Host([string]$Prompt) { return '1' }

    $savedChannelRt = $script:Channel
    $savedVersionRt = $script:Version
    $savedArtifactExeRt = $script:ArtifactExePath
    $savedArtifactTgzRt = $script:ArtifactTgzPath
    $savedSkipValidationRt = [Environment]::GetEnvironmentVariable('RAYU_INSTALL_SKIP_BINARY_VALIDATION', 'Process')
    [Environment]::SetEnvironmentVariable('RAYU_INSTALL_SKIP_BINARY_VALIDATION', $null, 'Process')
    try {
        $script:ArtifactExePath = ''
        $script:ArtifactTgzPath = ''
        $script:Version = ''

        # Auto mode: unexpected 4551 at staged validation asks what to do
        $script:Channel = 'Auto'
        Invoke-RayuInstall
        Assert-Equal 1 $script:runtimeNodeFallbackCalls.Count 'Auto mode should offer Node when staged validation hits error 4551'
        Assert-Equal '' $script:runtimeNodeFallbackCalls[0].NodeVersion 'Runtime 4551 fallback must not pass the Rust v3 version to npm'

        # Explicit -Channel Release: must NOT silently switch to Node; should throw accurate guidance
        $script:Channel = 'Release'
        $script:Version = ''
        $releaseErr = ''
        try {
            Invoke-RayuInstall
        } catch {
            $releaseErr = [string]$_
        }
        Assert-Equal 1 $script:runtimeNodeFallbackCalls.Count 'Explicit -Channel Release must not silently switch to Node on 4551'
        Assert-True ($releaseErr -match '-Channel Node') "Explicit -Channel Release 4551 error should point to -Channel Node (got: $releaseErr)"
    } finally {
        $script:Channel = $savedChannelRt
        $script:Version = $savedVersionRt
        $script:ArtifactExePath = $savedArtifactExeRt
        $script:ArtifactTgzPath = $savedArtifactTgzRt
        [Environment]::SetEnvironmentVariable('RAYU_INSTALL_SKIP_BINARY_VALIDATION', $savedSkipValidationRt, 'Process')
        Remove-Item Function:\Get-RayuSmartAppControlState -ErrorAction SilentlyContinue
        Remove-Item Function:\Get-LatestRayuReleaseTag -ErrorAction SilentlyContinue
        Remove-Item Function:\Get-RayuReleaseDownloadBases -ErrorAction SilentlyContinue
        Remove-Item Function:\Get-ReleaseChecksum -ErrorAction SilentlyContinue
        Remove-Item Function:\Invoke-WebRequest -ErrorAction SilentlyContinue
        Remove-Item Function:\Invoke-RayuVersionProbe -ErrorAction SilentlyContinue
        Remove-Item Function:\Install-RayuFromNodeChannel -ErrorAction SilentlyContinue
        foreach ($mock in @('Test-RayuCanAsk', 'Get-RayuWslDistribution', 'Read-Host')) {
            Remove-Item "Function:\$mock" -ErrorAction SilentlyContinue
        }
        . $installScript
    }

    Write-Host 'test_sac_audit_edge_cases'
    # 1. Nested real Win32Exception(4551) detection under StrictMode
    $win32Blocked = New-Object System.ComponentModel.Win32Exception(4551)
    $wrappedBlocked = New-Object System.Exception('Program failed to run', $win32Blocked)
    Assert-Equal $true (Test-RayuApplicationControlException $wrappedBlocked) 'Nested Win32Exception(4551) should be detected as an Application Control block'
    Assert-Equal $false (Test-RayuReleaseBinarySigned '') 'Empty release tag should return false without requesting metadata'

    # 2. Explicit -Channel Node rejects v3+ Rust release tags clearly
    $v3NodeErr = ''
    try {
        Install-RayuFromNodeChannel -NodeVersion 'v3.0.112'
    } catch {
        $v3NodeErr = [string]$_
    }
    Assert-True ($v3NodeErr -match 'Rust v3\+ release tag') "Node channel should clearly reject v3+ version tags (got: $v3NodeErr)"

    # 3. Repair-RayuNodeShadowing covers RAYU_INSTALL_DIR, custom InstallDir vs default LOCALAPPDATA\rayu\bin, and same-dir rayucode.exe
    $auditShadowRoot = Join-Path $testRoot 'audit-shadow'
    $customNodeDir = Join-Path $auditShadowRoot 'custom-node'
    $defaultV3Dir = Get-DefaultRayuInstallDir
    New-Item -ItemType Directory -Path $customNodeDir, $defaultV3Dir -Force | Out-Null
    Set-Content -LiteralPath (Join-Path $customNodeDir 'rayu.cmd') -Value '@echo 2.6.4' -NoNewline
    Set-Content -LiteralPath (Join-Path $customNodeDir 'rayucode.exe') -Value 'blocked-same-dir-alias' -NoNewline
    Set-Content -LiteralPath (Join-Path $defaultV3Dir 'rayu.exe') -Value 'blocked-default-v3' -NoNewline
    $savedInstallDirAudit = $script:InstallDir
    $savedRayuInstallDirEnv = [Environment]::GetEnvironmentVariable('RAYU_INSTALL_DIR', 'Process')
    function Invoke-RayuVersionProbe([string]$BinaryPath) {
        return [pscustomobject]@{
            Version = $null
            ExitCode = 4551
            Output = ''
            ErrorMessage = 'An Application Control policy has blocked this file'
            IsApplicationControlBlocked = $true
        }
    }
    try {
        $script:InstallDir = $customNodeDir
        [Environment]::SetEnvironmentVariable('RAYU_INSTALL_DIR', $customNodeDir, 'Process')
        Repair-RayuNodeShadowing -TargetDir ''
        Assert-Equal $false (Test-Path -LiteralPath (Join-Path $defaultV3Dir 'rayu.exe')) 'Shadow cleanup should still remove SAC-blocked default LOCALAPPDATA\rayu\bin\rayu.exe when using a custom InstallDir/RAYU_INSTALL_DIR'
        Assert-Equal $false (Test-Path -LiteralPath (Join-Path $customNodeDir 'rayucode.exe')) 'Shadow cleanup should remove SAC-blocked same-dir rayucode.exe'
        Assert-Equal $true (Test-Path -LiteralPath (Join-Path $customNodeDir 'rayu.cmd')) 'Shadow cleanup must keep rayu.cmd intact'
    } finally {
        $script:InstallDir = $savedInstallDirAudit
        [Environment]::SetEnvironmentVariable('RAYU_INSTALL_DIR', $savedRayuInstallDirEnv, 'Process')
        Remove-Item Function:\Invoke-RayuVersionProbe -ErrorAction SilentlyContinue
        . $installScript
    }

    # 4. Under SAC Enforcement, Auto mode still offers Node even if GitHub release lookup fails
    $script:githubOutageNodeCalls = @()
    function Get-RayuSmartAppControlState { return 'Enforcement' }
    function Test-RayuMicrosoftStoreAvailable { return $false }
    function Get-LatestRayuReleaseTag { throw 'simulated GitHub outage' }
    function Test-RayuCanAsk { return $true }
    function Get-RayuWslDistribution { return '' }
    function Read-Host([string]$Prompt) { return '1' }
    function Install-RayuFromNodeChannel {
        param([string]$Reason = '', [string]$NodeVersion = '', [string]$TargetDir = '')
        $script:githubOutageNodeCalls += [pscustomobject]@{
            Reason = $Reason
            NodeVersion = $NodeVersion
            TargetDir = $TargetDir
        }
    }
    $savedChannelOutage = $script:Channel
    $savedVersionOutage = $script:Version
    $savedArtifactExeOutage = $script:ArtifactExePath
    $savedArtifactTgzOutage = $script:ArtifactTgzPath
    $savedBuildFromSourceOutage = $script:BuildFromSource
    try {
        $script:Channel = 'Auto'
        $script:Version = ''
        $script:ArtifactExePath = ''
        $script:ArtifactTgzPath = ''
        $script:BuildFromSource = $false
        Invoke-RayuInstall
        Assert-Equal 1 $script:githubOutageNodeCalls.Count 'SAC Auto fallback should succeed even if GitHub release lookup fails'
        Assert-Equal '' $script:githubOutageNodeCalls[0].NodeVersion 'GitHub outage SAC fallback should pass empty NodeVersion'
        Assert-True ($script:githubOutageNodeCalls[0].Reason -notmatch '  ') "Reason message must not contain a double space when Version is empty (got: $($script:githubOutageNodeCalls[0].Reason))"

        # Conflicting -Channel Store + -BuildFromSource should error cleanly
        $script:Channel = 'Store'
        $script:BuildFromSource = $true
        $storeConflictErr = ''
        try {
            Invoke-RayuInstall
        } catch {
            $storeConflictErr = [string]$_
        }
        Assert-True ($storeConflictErr -match '-Channel Store cannot be combined with -BuildFromSource') "Conflicting -Channel Store + -BuildFromSource should error clearly (got: $storeConflictErr)"
    } finally {
        $script:Channel = $savedChannelOutage
        $script:Version = $savedVersionOutage
        $script:ArtifactExePath = $savedArtifactExeOutage
        $script:ArtifactTgzPath = $savedArtifactTgzOutage
        $script:BuildFromSource = $savedBuildFromSourceOutage
        Remove-Item Function:\Get-RayuSmartAppControlState -ErrorAction SilentlyContinue
        Remove-Item Function:\Test-RayuMicrosoftStoreAvailable -ErrorAction SilentlyContinue
        Remove-Item Function:\Get-LatestRayuReleaseTag -ErrorAction SilentlyContinue
        Remove-Item Function:\Install-RayuFromNodeChannel -ErrorAction SilentlyContinue
        foreach ($mock in @('Test-RayuCanAsk', 'Get-RayuWslDistribution', 'Read-Host')) {
            Remove-Item "Function:\$mock" -ErrorAction SilentlyContinue
        }
        . $installScript
    }

    Write-Host 'All Windows launcher install tests passed.' -ForegroundColor Green
} finally {
    if ($null -eq $originalLocalAppData) { Remove-Item Env:LOCALAPPDATA -ErrorAction SilentlyContinue } else { $env:LOCALAPPDATA = $originalLocalAppData }
    if ($null -eq $originalImportOnly) { Remove-Item Env:RAYU_INSTALL_PS1_IMPORT_ONLY -ErrorAction SilentlyContinue } else { $env:RAYU_INSTALL_PS1_IMPORT_ONLY = $originalImportOnly }
    Remove-Item -LiteralPath $testRoot -Recurse -Force -ErrorAction SilentlyContinue
}
