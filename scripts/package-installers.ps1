# RustCode Windows installers (Phase 12 M3).
#
# Takes the bundle produced by scripts/package.ps1 (dist\rustcode-<version>-windows-<arch>\ with
# bin\, resources\, ext-host-js\) and builds, into dist\installers\:
#   - RustCodeSetup-<arch>-<version>.exe  (Inno Setup 6, packaging/windows/rustcode.iss)
#   - RustCode-<version>-<arch>.msi        (WiX Toolset v5, packaging/windows/rustcode.wxs)
#   - winget\<version>\*.yaml              (winget manifests pointing at the Inno installer)
#   - SHA256SUMS
# Nothing is compiled here.
#
# Code signing is optional (CI secrets): WINDOWS_SIGNING_CERT_BASE64 (.pfx) and
# WINDOWS_SIGNING_CERT_PASSWORD sign rustcode.exe, rustcode-server.exe and both installers with
# signtool. Unsigned builds succeed and say so.
param(
    [string]$Version = "",
    [string]$BundleDir = "",
    [string]$OutDir = "",
    [string[]]$Formats = @("inno", "msi", "winget"),
    [string]$ReleaseBaseUrl = "",
    [switch]$RequireAll
)

$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoRoot = Split-Path -Parent $ScriptDir
if (-not $Version) {
    $AppManifest = Get-Content -Raw (Join-Path $RepoRoot "crates\rustcode-app\Cargo.toml")
    if ($AppManifest -match '(?m)^version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        throw "Could not read the version from crates/rustcode-app/Cargo.toml"
    }
}
$Arch = switch ($env:PROCESSOR_ARCHITECTURE) {
    "ARM64" { "aarch64" }
    default { "x86_64" }
}
$InstallerArch = if ($Arch -eq "aarch64") { "arm64" } else { "x64" }
if (-not $BundleDir) {
    $BundleDir = Join-Path $RepoRoot "dist\rustcode-$Version-windows-$Arch"
}
if (-not (Test-Path (Join-Path $BundleDir "bin\rustcode.exe"))) {
    throw "Bundle not found at '$BundleDir' (expected bin\rustcode.exe); run scripts/package.ps1 -Build first."
}
$BundleDir = (Resolve-Path $BundleDir).Path
if (-not $OutDir) {
    $OutDir = Join-Path $RepoRoot "dist\installers"
}
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$OutDir = (Resolve-Path $OutDir).Path
if (-not $ReleaseBaseUrl) {
    $ReleaseBaseUrl = "https://github.com/revelino01/vscode-in-rust/releases/download/v$Version"
}
# MSI ProductVersion must be numeric major.minor.build.
$MsiVersion = ($Version -split '[-+]')[0]

$WorkDir = Join-Path ([System.IO.Path]::GetTempPath()) ("rustcode-installers-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $WorkDir | Out-Null
$Produced = New-Object System.Collections.Generic.List[string]

function Find-Tool([string]$Name, [string[]]$Candidates) {
    $cmd = Get-Command $Name -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    foreach ($c in $Candidates) {
        if ($c -and (Test-Path $c)) { return $c }
    }
    return $null
}

function Skip-Or-Throw([string]$Message) {
    if ($RequireAll) { throw $Message }
    Write-Warning $Message
}

# ---------------------------------------------------------------------------------------------
# Icon (.ico) from resources/icons/rustcode.svg when ImageMagick is available.
# ---------------------------------------------------------------------------------------------
$IconSvg = Join-Path $RepoRoot "resources\icons\rustcode.svg"
$IconIco = Join-Path $WorkDir "rustcode.ico"
$Magick = Find-Tool "magick" @()
if ($Magick) {
    & $Magick -background none -density 384 $IconSvg -define icon:auto-resize=256,128,64,48,32,16 $IconIco
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path $IconIco)) {
        Write-Warning "ImageMagick failed to render rustcode.ico; installers use default icons"
        $IconIco = $null
    }
} else {
    Write-Warning "ImageMagick (magick) not found; installers use default icons"
    $IconIco = $null
}

# ---------------------------------------------------------------------------------------------
# Code signing (optional)
# ---------------------------------------------------------------------------------------------
$SignTool = $null
$PfxPath = $null
if ($env:WINDOWS_SIGNING_CERT_BASE64) {
    $kitsRoot = Join-Path ${env:ProgramFiles(x86)} "Windows Kits\10\bin"
    $kitCandidates = @()
    if (Test-Path $kitsRoot) {
        $kitCandidates = Get-ChildItem -Path $kitsRoot -Recurse -Filter "signtool.exe" -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -match "\\x64\\" } |
            Sort-Object FullName -Descending |
            ForEach-Object { $_.FullName }
    }
    $SignTool = Find-Tool "signtool" $kitCandidates
    if (-not $SignTool) { throw "WINDOWS_SIGNING_CERT_BASE64 is set but signtool.exe was not found" }
    $PfxPath = Join-Path $WorkDir "signing.pfx"
    [System.IO.File]::WriteAllBytes($PfxPath, [System.Convert]::FromBase64String($env:WINDOWS_SIGNING_CERT_BASE64))
} else {
    Write-Host "note: WINDOWS_SIGNING_CERT_BASE64 not set; binaries and installers are unsigned"
}

function Invoke-Sign([string]$Path) {
    if (-not $SignTool) { return }
    $signArgs = @("sign", "/fd", "sha256", "/tr", "http://timestamp.digicert.com", "/td", "sha256", "/f", $PfxPath)
    if ($env:WINDOWS_SIGNING_CERT_PASSWORD) { $signArgs += @("/p", $env:WINDOWS_SIGNING_CERT_PASSWORD) }
    $signArgs += $Path
    & $SignTool @signArgs
    if ($LASTEXITCODE -ne 0) { throw "signtool failed for $Path" }
}

try {
    # Sign the executables inside a staged copy of the bundle so dist\ keeps the original zip input.
    $Staged = Join-Path $WorkDir "bundle"
    Copy-Item -Recurse -Path $BundleDir -Destination $Staged
    foreach ($exe in @("rustcode.exe", "rustcode-server.exe")) {
        $p = Join-Path $Staged "bin\$exe"
        if (Test-Path $p) { Invoke-Sign $p }
    }

    # ------------------------------------------------------------------------------------------
    # Inno Setup
    # ------------------------------------------------------------------------------------------
    $InnoExe = $null
    if ($Formats -contains "inno" -or $Formats -contains "winget") {
        $Iscc = Find-Tool "ISCC" @(
            (Join-Path ${env:ProgramFiles(x86)} "Inno Setup 6\ISCC.exe"),
            (Join-Path $env:ProgramFiles "Inno Setup 6\ISCC.exe"),
            (Join-Path $env:LOCALAPPDATA "Programs\Inno Setup 6\ISCC.exe")
        )
        if ($Iscc) {
            $isccArgs = @("/Qp", "/DAppVersion=$Version", "/DSourceDir=$Staged", "/DOutputDir=$OutDir", "/DArch=$InstallerArch")
            if ($IconIco) { $isccArgs += "/DIconFile=$IconIco" }
            $isccArgs += (Join-Path $RepoRoot "packaging\windows\rustcode.iss")
            & $Iscc @isccArgs
            if ($LASTEXITCODE -ne 0) { throw "ISCC failed with exit code $LASTEXITCODE" }
            $InnoExe = Join-Path $OutDir "RustCodeSetup-$InstallerArch-$Version.exe"
            Invoke-Sign $InnoExe
            $Produced.Add($InnoExe)
        } else {
            Skip-Or-Throw "Inno Setup 6 (ISCC.exe) not found; skipping the .exe installer"
        }
    }

    # ------------------------------------------------------------------------------------------
    # WiX MSI
    # ------------------------------------------------------------------------------------------
    if ($Formats -contains "msi") {
        $Wix = Find-Tool "wix" @((Join-Path $env:USERPROFILE ".dotnet\tools\wix.exe"))
        if ($Wix) {
            $Msi = Join-Path $OutDir "RustCode-$Version-$InstallerArch.msi"
            $wixArgs = @("build", (Join-Path $RepoRoot "packaging\windows\rustcode.wxs"), "-arch", $InstallerArch,
                "-d", "AppVersion=$MsiVersion", "-d", "SourceDir=$Staged", "-o", $Msi)
            if ($IconIco) { $wixArgs += @("-d", "IconFile=$IconIco") }
            & $Wix @wixArgs
            if ($LASTEXITCODE -ne 0) { throw "wix build failed with exit code $LASTEXITCODE" }
            Invoke-Sign $Msi
            $Produced.Add($Msi)
        } else {
            Skip-Or-Throw "WiX Toolset (wix) not found; install with 'dotnet tool install --global wix'. Skipping the .msi"
        }
    }

    # ------------------------------------------------------------------------------------------
    # winget manifests (schema 1.6), pointing at the Inno installer of this release
    # ------------------------------------------------------------------------------------------
    if ($Formats -contains "winget") {
        if ($InnoExe -and (Test-Path $InnoExe)) {
            $sha = (Get-FileHash -Algorithm SHA256 $InnoExe).Hash.ToUpperInvariant()
            $wingetDir = Join-Path $OutDir "winget\$Version"
            New-Item -ItemType Directory -Force -Path $wingetDir | Out-Null
            $id = "RustCode.RustCode"
            $installerName = Split-Path -Leaf $InnoExe
            $versionYaml = @"
# yaml-language-server: `$schema=https://aka.ms/winget-manifest.version.1.6.0.schema.json
PackageIdentifier: $id
PackageVersion: $Version
DefaultLocale: en-US
ManifestType: version
ManifestVersion: 1.6.0
"@
            $installerYaml = @"
# yaml-language-server: `$schema=https://aka.ms/winget-manifest.installer.1.6.0.schema.json
PackageIdentifier: $id
PackageVersion: $Version
InstallerType: inno
Scope: user
InstallModes:
  - interactive
  - silent
  - silentWithProgress
UpgradeBehavior: install
Commands:
  - rustcode
Installers:
  - Architecture: $InstallerArch
    InstallerUrl: $ReleaseBaseUrl/$installerName
    InstallerSha256: $sha
    InstallerSwitches:
      Custom: /mergetasks=addtopath
ManifestType: installer
ManifestVersion: 1.6.0
"@
            $localeYaml = @"
# yaml-language-server: `$schema=https://aka.ms/winget-manifest.defaultLocale.1.6.0.schema.json
PackageIdentifier: $id
PackageVersion: $Version
PackageLocale: en-US
Publisher: RustCode Contributors
PublisherUrl: https://github.com/revelino01/vscode-in-rust
PackageName: RustCode
PackageUrl: https://github.com/revelino01/vscode-in-rust
License: MIT
ShortDescription: High-performance Rust rewrite of Visual Studio Code
Tags:
  - editor
  - ide
  - rust
  - vscode
ManifestType: defaultLocale
ManifestVersion: 1.6.0
"@
            $utf8 = New-Object System.Text.UTF8Encoding($false)
            [System.IO.File]::WriteAllText((Join-Path $wingetDir "$id.yaml"), $versionYaml.Replace("`r`n", "`n"), $utf8)
            [System.IO.File]::WriteAllText((Join-Path $wingetDir "$id.installer.yaml"), $installerYaml.Replace("`r`n", "`n"), $utf8)
            [System.IO.File]::WriteAllText((Join-Path $wingetDir "$id.locale.en-US.yaml"), $localeYaml.Replace("`r`n", "`n"), $utf8)
            Write-Host "==> winget manifests written to $wingetDir"
        } else {
            Skip-Or-Throw "winget manifests need the Inno installer; skipping"
        }
    }

    if ($Produced.Count -eq 0) {
        throw "No installers were produced (formats: $($Formats -join ','))"
    }

    $sumLines = foreach ($artifact in $Produced) {
        $h = (Get-FileHash -Algorithm SHA256 $artifact).Hash.ToLowerInvariant()
        "$h  $(Split-Path -Leaf $artifact)"
    }
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::AppendAllText((Join-Path $OutDir "SHA256SUMS"), (($sumLines -join "`n") + "`n"), $utf8NoBom)

    Write-Host "==> Installers written to ${OutDir}:"
    foreach ($artifact in $Produced) {
        Write-Host "    $(Split-Path -Leaf $artifact) ($((Get-Item $artifact).Length) bytes)"
    }
} finally {
    if ($PfxPath -and (Test-Path $PfxPath)) { Remove-Item -Force $PfxPath }
    Remove-Item -Recurse -Force $WorkDir -ErrorAction SilentlyContinue
}
