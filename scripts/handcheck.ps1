# The hand check of the GPUI app's bench build on Windows: makes a throwaway sandbox, seeds it with notrino-bench.exe
# (from this script's folder), starts -Exe there and waits for it to quit, then removes the sandbox (-Keep leaves it and
# prints its path).
#   powershell -ExecutionPolicy Bypass -File handcheck.ps1 -Exe <the bench build's notrino-gpui.exe> [-Notes 2000] [-Keep]
#       [-Behavior normal|hide_on_click_away|always_on_top] [-Bench [-Rounds 3] [-Cycles 20]]
# The sandbox is <LocalAppData>\Temp\notrino-bench.<random>, LocalAppData being the system's known folder (whatever
# TEMP, TMP or LOCALAPPDATA say): the bench build's guard takes a sandbox only there. It holds
# home\AppData\Roaming\Notrino\settings.toml (no shortcut, no capture, the notes root inside), tmp, trash and notes.
# -Exe gets NOTRINO_HOME, TEMP, TMP, NOTRINO_TRACE=1, NOTRINO_SANDBOX and NOTRINO_TRASH_DIR, set for that process only;
# the seeder gets TEMP and TMP set to LocalAppData\Temp, so that it takes the sandbox there too.
# -Behavior is the settings' window_behavior for the hand check (default hide_on_click_away, Windows' default; the app
# gets NOTRINO_SANDBOX_HANDCHECK=1, which lets its sandbox guard take that value). -Bench ignores it: it is unattended,
# runs with normal and never sets the opt-in.
# When the app has quit, its exit code is printed; it goes to the results file too.
# -Bench replaces the wait: per round, in a fresh sandbox seeded also with one dismissed draft of 18000 characters
# (in home\AppData\Local\Notrino\drafts), it starts -Exe, runs notrino-bench.exe on that pid (-Cycles show, type and
# hide cycles, the idle windows, then the long-draft phase: that draft restored with Alt+Ctrl+Z and keys typed into
# it), stops that pid and removes the sandbox; then notrino-bench.exe --summary. Results go to results.jsonl beside
# this script, and the run's output to results-<run id>.txt. Don't touch the keyboard or mouse meanwhile.
# Both modes write results-<run id>.txt beside this script. When the app has quit or been stopped, its stdout and stderr
# (a guard refusal, a panic) are copied into it, and the WARN and ERROR lines of its log (a host warning goes only
# there): send that file back.
# Ctrl+C stops the app and removes the sandbox. Exit 0 when the app quit cleanly (-Bench: every round measured), 1
# otherwise. Only the owner runs it with the app (docs/notes/bench.md); CI runs it with stand-ins
# (scripts/tests/handcheck-test.ps1). ASCII only: Windows PowerShell 5.1 reads a script without a BOM as ANSI.
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Exe,
    [ValidateRange(0, 1000000)][int]$Notes = 2000,
    [switch]$Keep,
    [ValidateSet('hide_on_click_away', 'normal', 'always_on_top')][string]$Behavior = 'hide_on_click_away',
    [switch]$Bench,
    [ValidateRange(1, 100)][int]$Rounds = 3,
    [ValidateRange(1, 1000)][int]$Cycles = 20
)
Set-StrictMode -Version 2
$ErrorActionPreference = 'Stop'

# -Bench's long draft, in characters, as scripts/bench.sh seeds it.
$DraftChars = 18000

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
$benchExe = Join-Path $PSScriptRoot 'notrino-bench.exe'
if (-not (Test-Path -LiteralPath $benchExe -PathType Leaf)) { throw "no notrino-bench.exe beside this script ($PSScriptRoot)" }

# A new sandbox: New-Item fails if the name is taken, so the notes folder the seeder gets is new and empty. Returns the
# sandbox's folders, with the settings written (the template, its window_behavior line set to -Behavior).
function New-Sandbox([string]$WindowBehavior) {
    $name = 'notrino-bench.' + [guid]::NewGuid().ToString('N').Substring(0, 12)
    $root = (New-Item -ItemType Directory -Path (Join-Path $tempRoot $name)).FullName
    $sb = @{
        S     = $root
        Home  = Join-Path $root 'home'
        Tmp   = Join-Path $root 'tmp'
        Trash = Join-Path $root 'trash'
        Notes = Join-Path $root 'notes'
    }
    $sb.Trace = Join-Path $sb.Home 'Library\Logs\jot-spike\notrino.jsonl'
    try {
        $config = Join-Path $sb.Home 'AppData\Roaming\Notrino'
        foreach ($d in @($config, $sb.Tmp, $sb.Trash, $sb.Notes)) { $null = New-Item -ItemType Directory -Path $d }
        # The notes root as a TOML basic string; UTF-8 without a BOM.
        $rootToml = $sb.Notes.Replace('\', '\\').Replace('"', '\"')
        $settings = $SettingsTemplate.Replace('@NOTES@', $rootToml)
        $line = 'window_behavior = "' + $WindowBehavior + '"'
        $settings = [regex]::Replace($settings, '(?m)^window_behavior = [^\r\n]*', $line)
        if (-not $settings.Contains($line)) { throw "no window_behavior line in the settings template" }
        $utf8 = New-Object System.Text.UTF8Encoding -ArgumentList $false
        [IO.File]::WriteAllText((Join-Path $config 'settings.toml'), $settings + "`n", $utf8)
    } catch {
        Remove-Sandbox $root $tempRoot
        throw
    }
    return $sb
}

# Seeds -Notes notes and, when $Chars is more than 0, one dismissed draft of $Chars characters beside them. The seeder
# takes only a sandbox below its own temp folder (TMP, then TEMP), so it gets both set to $tempRoot, where the sandbox
# is, whatever they say here.
function Initialize-Notes($sb, [int]$Chars) {
    $seedArgs = @('seed', '--root', $sb.Notes, '--notes', "$Notes")
    if ($Chars -gt 0) { $seedArgs += @('--draft-chars', "$Chars") }
    $was = @{ TEMP = $env:TEMP; TMP = $env:TMP }
    try {
        $env:TEMP = $tempRoot
        $env:TMP = $tempRoot
        & $benchExe @seedArgs
    } finally {
        # $null removes a variable that wasn't set.
        $env:TEMP = $was.TEMP
        $env:TMP = $was.TMP
    }
    if ($LASTEXITCODE -ne 0) { throw "seeding $($sb.S) failed (exit $LASTEXITCODE)" }
}

# Starts -Exe in the sandbox with only the sandbox's env changed, for that process alone. $HandCheck adds the guard's
# opt-in for hide_on_click_away; the unattended bench run never sets it.
function Start-App($sb, [bool]$HandCheck) {
    $script:Capture = $null
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $exePath
    $psi.WorkingDirectory = $sb.S
    $psi.UseShellExecute = $false
    $vars = [ordered]@{
        NOTRINO_HOME      = $sb.Home
        TEMP              = $sb.Tmp
        TMP               = $sb.Tmp
        NOTRINO_TRACE     = '1'
        NOTRINO_SANDBOX   = $sb.S
        NOTRINO_TRASH_DIR = $sb.Trash
    }
    if ($HandCheck) { $vars['NOTRINO_SANDBOX_HANDCHECK'] = '1' }
    foreach ($k in $vars.Keys) { $psi.EnvironmentVariables[$k] = $vars[$k] }
    # The app's output goes to two files in the sandbox, copied by .NET tasks while it runs (no script block, so no
    # event needs this script's thread); Add-AppOutput appends them to the results file.
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $proc = [System.Diagnostics.Process]::Start($psi)
    $outFile = $null
    $errFile = $null
    try {
        $outPath = Join-Path $sb.S 'app-stdout.txt'
        $errPath = Join-Path $sb.S 'app-stderr.txt'
        $outFile = New-Object IO.FileStream -ArgumentList $outPath, ([IO.FileMode]::Create), ([IO.FileAccess]::Write), ([IO.FileShare]::Read)
        $errFile = New-Object IO.FileStream -ArgumentList $errPath, ([IO.FileMode]::Create), ([IO.FileAccess]::Write), ([IO.FileShare]::Read)
        $script:Capture = @{
            OutPath = $outPath
            ErrPath = $errPath
            Files   = @($outFile, $errFile)
            Tasks   = @($proc.StandardOutput.BaseStream.CopyToAsync($outFile), $proc.StandardError.BaseStream.CopyToAsync($errFile))
        }
    } finally {
        # The capture threw: the caller never gets $proc, so the app is stopped here, and the files are closed for
        # Close-Sandbox.
        if ($null -eq $script:Capture) {
            Stop-App $proc
            foreach ($f in @($outFile, $errFile)) { if ($null -ne $f) { $f.Dispose() } }
        }
    }
    return $proc
}

# Never throws, so that what follows it in a finally still runs (Kill throws when the app exits just before it).
function Stop-App($proc) {
    if ($null -eq $proc) { return }
    try {
        if (-not $proc.HasExited) {
            $proc.Kill()
            $null = $proc.WaitForExit(10000)
        }
    } catch { Write-Warning "while stopping the app: $($_.Exception.Message)" }
}

# Ends the capture: waits briefly for the copies to drain (the app has exited or been killed), then closes the files.
function Close-Capture {
    $c = $script:Capture
    if ($null -eq $c) { return }
    try { $null = [Threading.Tasks.Task]::WaitAll([Threading.Tasks.Task[]]$c.Tasks, 5000) } catch { }
    foreach ($f in $c.Files) { $f.Dispose() }
}

# Appends what the app printed (stdout, then stderr) to the results file, under $Label, and on screen.
function Add-AppOutput([string]$Txt, [string]$Label) {
    $c = $script:Capture
    if ($null -eq $c) { return }
    Close-Capture
    foreach ($pair in @(@('stdout', $c.OutPath), @('stderr', $c.ErrPath))) {
        $text = ''
        try { $text = [IO.File]::ReadAllText($pair[1], [Text.Encoding]::UTF8).TrimEnd() } catch { $text = "(unreadable: $($_.Exception.Message))" }
        if ($text.Length -eq 0) { $text = '(nothing)' }
        Write-Both "-- ${Label} $($pair[0]):" $Txt
        Write-Both $text $Txt
    }
    $script:Capture = $null
}

# Appends the WARN and ERROR lines of the app's log to the results file, under $Label, and on screen: "(none)" when it has
# none, "(no log at <path>)" when the app wrote no log. The log is in the sandbox: before Close-Sandbox.
function Add-AppWarnings($sb, [string]$Txt, [string]$Label) {
    $log = Join-Path $sb.Home 'AppData\Local\Notrino\logs\notrino.log'
    $found = @()
    try {
        if (Test-Path -LiteralPath $log -PathType Leaf) {
            # A line is "<time> <LEVEL> <target>: <message>".
            foreach ($l in [IO.File]::ReadAllLines($log)) {
                if ($l -cmatch '^\S+ (WARN|ERROR) ') { $found += $l }
            }
            if ($found.Count -eq 0) { $found = @('(none)') }
        } else {
            $found = @("(no log at $log)")
        }
    } catch { $found = @("(unreadable: $($_.Exception.Message))") }
    Write-Both "-- ${Label} warnings and errors, from its log:" $Txt
    foreach ($l in $found) { Write-Both $l $Txt }
}

# The sandbox goes, or stays with -Keep.
function Close-Sandbox($sb) {
    if ($Keep) {
        Write-Host "handcheck: kept the sandbox $($sb.S)"
    } else {
        Remove-Sandbox $sb.S $tempRoot
    }
}

function Write-Both([string]$Text, [string]$Txt) {
    Write-Host $Text
    Add-Content -LiteralPath $Txt -Value $Text -Encoding UTF8
}

# Runs notrino-bench.exe with its output and its errors on screen and in $Txt. Returns its exit code. Continue, so that
# Windows PowerShell 5.1 doesn't stop at the first line the exe writes to stderr.
function Invoke-Bench([string]$Txt, [string[]]$BenchArgs) {
    $ErrorActionPreference = 'Continue'
    & $benchExe @BenchArgs 2>&1 | ForEach-Object { Write-Both "$_" $Txt }
    return $LASTEXITCODE
}

$code = 1
$runId = Get-Date -Format 'yyyyMMdd-HHmmss'
$txt = Join-Path $PSScriptRoot "results-${runId}.txt"
$script:Capture = $null
if (-not $Bench) {
    $sb = $null
    $p = $null
    $null = New-Item -ItemType File -Path $txt
    Write-Both "hand check ${runId}: $([IO.Path]::GetFileName($exePath)), window_behavior $Behavior" $txt
    try {
        $sb = New-Sandbox $Behavior
        Initialize-Notes $sb 0
        $p = Start-App $sb $true
        Write-Host "Press Ctrl+Alt+Shift+J to open the panel. Quit N$([char]0x014D)trino from its tray icon to finish."
        # Half a second at a time, so a Ctrl+C is seen between waits.
        while (-not $p.WaitForExit(500)) { }
        $p.WaitForExit()
        Write-Both "exit code: $($p.ExitCode)" $txt
        if ($p.ExitCode -eq 0) {
            $code = 0
        } else {
            Write-Warning "the app exited with code $($p.ExitCode)"
        }
    } finally {
        Stop-App $p
        # Each guarded: when one fails, the other is still kept and the sandbox still goes.
        try { Add-AppOutput $txt 'app' } catch { Write-Warning "the app's output isn't all in ${txt}: $($_.Exception.Message)" }
        if ($null -ne $p) {
            try { Add-AppWarnings $sb $txt 'app' } catch { Write-Warning "the app's warnings aren't all in ${txt}: $($_.Exception.Message)" }
        }
        Write-Host "handcheck: this output is also in $txt (send it back)"
        if ($null -ne $sb) { Close-Sandbox $sb }
    }
    exit $code
}

# -Bench is unattended: the template's normal settings, and no hand-check opt-in, whatever -Behavior says.
Write-Host "-Bench runs with window_behavior normal (-Behavior applies to the hand check only)."
# A hotkey is global, so another copy of the app must not run.
$others = @(Get-Process -Name ([IO.Path]::GetFileNameWithoutExtension($exePath)) -ErrorAction SilentlyContinue)
if ($others.Count -gt 0) {
    $ids = ($others | ForEach-Object { $_.Id }) -join ', '
    throw "refusing: $($others[0].ProcessName) already runs (pid $ids); quit it first"
}
$results = Join-Path $PSScriptRoot 'results.jsonl'
$null = New-Item -ItemType File -Path $txt
Write-Both "run ${runId}: $Rounds round(s) of $([IO.Path]::GetFileName($exePath)), $Cycles cycles each, $Notes notes, a draft of $DraftChars characters, window_behavior normal" $txt
Write-Both "Don't touch the keyboard or mouse until SUMMARY appears (about $([math]::Ceiling($Rounds * (($Cycles * 1.7 + 60) / 60))) minutes)." $txt
$failed = $false
for ($round = 1; $round -le $Rounds; $round++) {
    $sb = $null
    $p = $null
    try {
        Write-Both "== round $round/$Rounds" $txt
        $sb = New-Sandbox 'normal'
        Initialize-Notes $sb $DraftChars
        $p = Start-App $sb $false
        $rc = Invoke-Bench $txt @('--stack', 'gpui', '--log', $sb.Trace, '--pid', "$($p.Id)", '--results', $results,
            '--cycles', "$Cycles", '--draft-chars', "$DraftChars", '--run-id', $runId, '--round', "$round")
        if ($rc -ne 0) {
            Write-Both "round ${round}: the harness failed (exit $rc)" $txt
            $failed = $true
        }
    } catch {
        Write-Both "round ${round}: $($_.Exception.Message)" $txt
        $failed = $true
    } finally {
        Stop-App $p
        # Each guarded: when one fails, the other is still kept and the sandbox still goes.
        try { Add-AppOutput $txt "round ${round} app" } catch { Write-Warning "the app's output isn't all in ${txt}: $($_.Exception.Message)" }
        if ($null -ne $p) {
            try { Add-AppWarnings $sb $txt "round ${round} app" } catch { Write-Warning "the app's warnings aren't all in ${txt}: $($_.Exception.Message)" }
        }
        if ($null -ne $sb) { Close-Sandbox $sb }
    }
    if ($failed) { break }
}
$rc = Invoke-Bench $txt @('--summary', '--run-id', $runId, '--results', $results)
if ($rc -ne 0) { $failed = $true }
Write-Both "results: $results (run id $runId); this output: $txt" $txt
if (-not $failed) { $code = 0 }
exit $code
