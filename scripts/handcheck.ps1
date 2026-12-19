# The hand check of the bench build on Windows: makes a throwaway sandbox, seeds it with notrino-bench.exe (from this
# script's folder), starts -Exe there and waits for it to quit, then removes the sandbox (-Keep leaves it and prints
# its path).
#   powershell -ExecutionPolicy Bypass -File handcheck.ps1 -Exe <the bench build's notrino.exe> [-Notes 2000] [-Keep]
# The sandbox is <LocalAppData>\Temp\notrino-bench.<random>, LocalAppData being the system's known folder (whatever
# TEMP, TMP or LOCALAPPDATA say): the bench build's guard takes a sandbox only there. It holds
# home\AppData\Roaming\Notrino\settings.toml (no shortcut, no capture, the notes root inside), tmp, trash and notes.
# -Exe gets NOTRINO_HOME, TEMP, TMP, NOTRINO_TRACE=1, NOTRINO_SANDBOX and NOTRINO_TRASH_DIR, set for that process only.
# Ctrl+C stops it and removes the sandbox. Exit 0 when the app quit cleanly, 1 otherwise. Only the owner runs it
# (docs/notes/bench.md). ASCII only: Windows PowerShell 5.1 reads a script without a BOM as ANSI.
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Exe,
    [ValidateRange(0, 1000000)][int]$Notes = 2000,
    [switch]$Keep
)
Set-StrictMode -Version 2
$ErrorActionPreference = 'Stop'

# scripts/smoke/settings.toml.in, as the macOS sandbox has it (scripts/tests/sandbox-lib-test.sh checks they match).
$SettingsTemplate = @'
root = "@NOTES@"
hotkey = ""
hotkey_screenshot = ""
precapture = false
screenshot_default = false
ocr_enabled = false
menu_bar_icon = true
window_behavior = "normal"
panel_position = "center"
'@

# The system's LocalAppData\Temp: the known folder, never TEMP or TMP (which may point elsewhere).
function Get-TempRoot {
    $local = [Environment]::GetFolderPath('LocalApplicationData')
    if ([string]::IsNullOrEmpty($local) -or -not [IO.Path]::IsPathRooted($local)) {
        throw 'the system names no LocalAppData folder'
    }
    $root = Join-Path $local 'Temp'
    if (-not (Test-Path -LiteralPath $root -PathType Container)) { throw "$root isn't a folder" }
    return (Get-Item -LiteralPath $root -Force).FullName.TrimEnd('\')
}

# Whether $Path is a sandbox this script may remove: non-empty, absolute and already in full form (no . or .., no
# trailing separator), named notrino-bench.*, directly in $TempRoot, and a folder that is not a link or junction.
function Test-Sandbox([string]$Path, [string]$TempRoot) {
    if ([string]::IsNullOrEmpty($Path) -or [string]::IsNullOrEmpty($TempRoot)) { return $false }
    if (-not [IO.Path]::IsPathRooted($Path) -or $Path.EndsWith('\')) { return $false }
    try { $full = [IO.Path]::GetFullPath($Path) } catch { return $false }
    if ($full -cne $Path) { return $false }
    $name = [IO.Path]::GetFileName($Path)
    $prefix = 'notrino-bench.'
    if ($name.Length -le $prefix.Length -or -not $name.StartsWith($prefix, [StringComparison]::Ordinal)) { return $false }
    $parent = [IO.Path]::GetDirectoryName($Path)
    if (-not [string]::Equals($parent, $TempRoot, [StringComparison]::OrdinalIgnoreCase)) { return $false }
    if (-not (Test-Path -LiteralPath $Path -PathType Container)) { return $false }
    $item = Get-Item -LiteralPath $Path -Force
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { return $false }
    return $true
}

# Removes $Path, only when Test-Sandbox takes it. The guard comes first: anything else is left as it is.
function Remove-Sandbox([string]$Path, [string]$TempRoot) {
    if (-not (Test-Sandbox $Path $TempRoot)) {
        Write-Warning "not removing '$Path': it isn't a notrino-bench.* folder of its own in $TempRoot"
        return
    }
    # Directory.Delete removes a link or junction found inside without following it.
    [IO.Directory]::Delete($Path, $true)
}

$tempRoot = Get-TempRoot
$exePath = (Resolve-Path -LiteralPath $Exe).ProviderPath
if (-not (Test-Path -LiteralPath $exePath -PathType Leaf)) { throw "-Exe $Exe isn't a file" }
$seeder = Join-Path $PSScriptRoot 'notrino-bench.exe'
if (-not (Test-Path -LiteralPath $seeder -PathType Leaf)) { throw "no notrino-bench.exe beside this script ($PSScriptRoot)" }

$S = $null
$p = $null
$code = 1
try {
    # A new folder: New-Item fails if the name is taken, so the notes folder the seeder gets is new and empty.
    $name = 'notrino-bench.' + [guid]::NewGuid().ToString('N').Substring(0, 12)
    $S = (New-Item -ItemType Directory -Path (Join-Path $tempRoot $name)).FullName
    $sbHome = Join-Path $S 'home'
    $sbTmp = Join-Path $S 'tmp'
    $sbTrash = Join-Path $S 'trash'
    $sbNotes = Join-Path $S 'notes'
    $config = Join-Path $sbHome 'AppData\Roaming\Notrino'
    foreach ($d in @($config, $sbTmp, $sbTrash, $sbNotes)) { $null = New-Item -ItemType Directory -Path $d }
    # The notes root as a TOML basic string; UTF-8 without a BOM.
    $rootToml = $sbNotes.Replace('\', '\\').Replace('"', '\"')
    $settings = $SettingsTemplate.Replace('@NOTES@', $rootToml) + "`n"
    $utf8 = New-Object System.Text.UTF8Encoding -ArgumentList $false
    [IO.File]::WriteAllText((Join-Path $config 'settings.toml'), $settings, $utf8)

    & $seeder seed --root $sbNotes --notes $Notes
    if ($LASTEXITCODE -ne 0) { throw "seeding $sbNotes failed (exit $LASTEXITCODE)" }

    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $exePath
    $psi.WorkingDirectory = $S
    $psi.UseShellExecute = $false
    $vars = [ordered]@{
        NOTRINO_HOME      = $sbHome
        TEMP              = $sbTmp
        TMP               = $sbTmp
        NOTRINO_TRACE     = '1'
        NOTRINO_SANDBOX   = $S
        NOTRINO_TRASH_DIR = $sbTrash
    }
    foreach ($k in $vars.Keys) { $psi.EnvironmentVariables[$k] = $vars[$k] }
    $p = [System.Diagnostics.Process]::Start($psi)
    Write-Host "Press Ctrl+Alt+Shift+J to open the panel. Quit N$([char]0x014D)trino from its tray icon to finish."
    # Half a second at a time, so a Ctrl+C is seen between waits.
    while (-not $p.WaitForExit(500)) { }
    $p.WaitForExit()
    if ($p.ExitCode -eq 0) {
        $code = 0
    } else {
        Write-Warning "the app exited with code $($p.ExitCode)"
    }
} finally {
    if ($null -ne $p -and -not $p.HasExited) {
        $p.Kill()
        $null = $p.WaitForExit(10000)
    }
    if ($null -ne $S) {
        if ($Keep) {
            Write-Host "handcheck: kept the sandbox $S"
        } else {
            Remove-Sandbox $S $tempRoot
        }
    }
}
exit $code
