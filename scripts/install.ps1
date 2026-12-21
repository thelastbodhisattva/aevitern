# Audited, zero-dependency installer for Evitern on Windows (PowerShell 5.1+ / 7+).
# Auto-detects CPU architecture, verifies SHA-256 before extraction, installs to
# %LOCALAPPDATA%\Evitern\bin, and adds that folder to the user PATH if missing.
$ErrorActionPreference = "Stop"
$ProgressPreference = 'SilentlyContinue'

try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12 -bor [Net.ServicePointManager]::SecurityProtocol
} catch {
    # PowerShell Core uses modern OS TLS defaults automatically.
}

$DefaultRepo = "__EVITERN_DEFAULT_REPO__"
$DefaultVersion = "__EVITERN_DEFAULT_VERSION__"

$Repo = if ($env:EVITERN_REPO) { $env:EVITERN_REPO } else { $DefaultRepo }
$Version = if ($env:EVITERN_VERSION) { $env:EVITERN_VERSION } else { $DefaultVersion }
$InstallDir = if ($env:EVITERN_INSTALL_DIR) { $env:EVITERN_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "Evitern\bin" }

if ([string]::IsNullOrWhiteSpace($Repo) -or $Repo -like "*DEFAULT_REPO__*") {
    throw "EVITERN_REPO must be set to '<owner>/<repo>' when running install.ps1 directly from source."
}
if ($Repo -notmatch '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$') {
    throw "Invalid EVITERN_REPO '$Repo' (expected '<owner>/<repo>')."
}

$ArchRaw = ""
try {
    $ArchRaw = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString().ToUpperInvariant()
} catch {
    $ArchEnv = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
    $ArchRaw = ($ArchEnv).ToUpperInvariant()
}

switch ($ArchRaw) {
    "ARM64" { $Platform = "windows-arm64" }
    "X64"   { $Platform = "windows-x64" }
    "AMD64" { $Platform = "windows-x64" }
    default { throw "Unsupported Windows architecture '$ArchRaw'. Supported: X64, ARM64." }
}

if ([string]::IsNullOrWhiteSpace($Version) -or $Version -eq "latest" -or $Version -like "*DEFAULT_VERSION__*") {
    $latestUri = "https://github.com/$Repo/releases/latest"
    $req = [System.Net.HttpWebRequest]::Create($latestUri)
    $req.Method = "HEAD"
    $req.AllowAutoRedirect = $true
    $req.UserAgent = "evitern-installer"
    $resp = $req.GetResponse()
    try {
        $finalUrl = $resp.ResponseUri.AbsoluteUri.TrimEnd('/')
    } finally {
        $resp.Close()
    }
    $Version = $finalUrl.Substring($finalUrl.LastIndexOf('/') + 1)
    if ([string]::IsNullOrWhiteSpace($Version) -or $Version -eq "releases" -or $Version -eq "latest") {
        throw "Could not resolve latest release tag for $Repo."
    }
}
if ($Version -notmatch '^v?[0-9A-Za-z._-]+$') {
    throw "Invalid EVITERN_VERSION '$Version'."
}

$Archive = "evitern-$Version-$Platform.zip"
$BaseUrl = "https://github.com/$Repo/releases/download/$Version"
$TempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("evitern-install-" + [System.Guid]::NewGuid().ToString("N"))

New-Item -ItemType Directory -Path $TempDir -Force | Out-Null
try {
    $ArchivePath = Join-Path $TempDir $Archive
    $SumsPath = Join-Path $TempDir "SHA256SUMS.txt"

    Write-Host "Downloading $Archive ($Version)..."
    Invoke-WebRequest -Uri "$BaseUrl/$Archive" -OutFile $ArchivePath -UseBasicParsing
    Invoke-WebRequest -Uri "$BaseUrl/SHA256SUMS.txt" -OutFile $SumsPath -UseBasicParsing

    $ExpectedHash = $null
    foreach ($line in (Get-Content -Path $SumsPath)) {
        $trimmed = $line.Trim()
        if ($trimmed -match '^([0-9a-fA-F]{64})\s+\*?(.+)$') {
            if ($Matches[2].Trim() -eq $Archive) {
                $ExpectedHash = $Matches[1].ToLowerInvariant()
                break
            }
        }
    }

    if (-not $ExpectedHash) {
        throw "Checksum for $Archive not found in SHA256SUMS.txt."
    }

    $ActualHash = (Get-FileHash -Path $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($ActualHash -ne $ExpectedHash) {
        throw "SHA-256 verification failed for $Archive (expected $ExpectedHash, got $ActualHash)."
    }

    $ExtractDir = Join-Path $TempDir "extract"
    Expand-Archive -Path $ArchivePath -DestinationPath $ExtractDir -Force

    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    $TargetExe = Join-Path $InstallDir "evitern.exe"
    $OldExe = Join-Path $InstallDir "evitern.exe.old"
    if (Test-Path $OldExe) {
        Remove-Item -Path $OldExe -Force -ErrorAction SilentlyContinue
    }
    if (Test-Path $TargetExe) {
        Move-Item -Path $TargetExe -Destination $OldExe -Force
    }
    Copy-Item -Path (Join-Path $ExtractDir "evitern.exe") -Destination $TargetExe -Force

    $EnvKey = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey("Environment", $true)
    try {
        $UserPath = $EnvKey.GetValue("Path", "", [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        if (-not $UserPath) { $UserPath = "" }
        $PathEntries = $UserPath -split ';' | Where-Object { $_ -ne "" }
        $AlreadyInPath = $PathEntries | Where-Object { $_.TrimEnd('\').Equals($InstallDir.TrimEnd('\'), [System.StringComparison]::OrdinalIgnoreCase) }

        if (-not $AlreadyInPath) {
            $NewUserPath = if ([string]::IsNullOrWhiteSpace($UserPath)) { $InstallDir } else { "$UserPath;$InstallDir" }
            $EnvKey.SetValue("Path", $NewUserPath, [Microsoft.Win32.RegistryValueKind]::ExpandString)
            $env:Path = "$InstallDir;$env:Path"
            Write-Host "Added $InstallDir to your user PATH."
        }
    } finally {
        if ($EnvKey) { $EnvKey.Dispose() }
    }

    Write-Host "Installed evitern.exe to $(Join-Path $InstallDir 'evitern.exe')."
    Write-Host "Run 'evitern init' to connect your AI provider and start."
} finally {
    if (Test-Path $TempDir) {
        Remove-Item -Recurse -Force $TempDir
    }
}
