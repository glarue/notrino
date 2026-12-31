# Runs handcheck.ps1 for real, as its owner does (Windows PowerShell 5.1, a process of its own), with stand-in apps,
# never ours. -Dist is a folder that holds handcheck.ps1 and notrino-bench.exe; the results files made there are removed
# again. CI's Windows job runs it. Exit 0 when every check passed, 1 otherwise. ASCII only, as handcheck.ps1.
#   powershell -ExecutionPolicy Bypass -File scripts/tests/handcheck-test.ps1 -Dist dist
[CmdletBinding()]
param([Parameter(Mandatory = $true)][string]$Dist)
Set-StrictMode -Version 2
$ErrorActionPreference = 'Stop'
$distPath = (Resolve-Path -LiteralPath $Dist).ProviderPath
$tempRoot = Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'Temp'
$fails = 0

function Check([string]$What, [bool]$Ok) {
    if ($Ok) {
        Write-Host "ok: $What"
    } else {
        Write-Host "FAIL: $What"
        $script:fails++
    }
}

# One hand check of $App, which quits by itself with 0. Checks the exit code, the one results file and that no sandbox is
# left; returns the results file's text.
function Invoke-HandCheck([string]$App) {
    Write-Host "== $App"
    $before = @(Get-ChildItem -LiteralPath $tempRoot -Filter 'notrino-bench.*' -Force | ForEach-Object { $_.Name })
    & powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $distPath 'handcheck.ps1') -Exe $App -Notes 20 | Out-Host
    $code = $LASTEXITCODE
    Check "handcheck.ps1 exits 0 (it gave $code)" ($code -eq 0)
    $results = @(Get-ChildItem -LiteralPath $distPath -Filter 'results-*.txt')
    Check "one results file beside the script (found $($results.Count))" ($results.Count -eq 1)
    $text = ''
    foreach ($r in $results) {
        $text += [IO.File]::ReadAllText($r.FullName)
        Remove-Item -LiteralPath $r.FullName
    }
    Check 'the exit code is in it' ($text -match '(?m)^exit code: 0\r?$')
    $left = @(Get-ChildItem -LiteralPath $tempRoot -Filter 'notrino-bench.*' -Force | Where-Object { $before -notcontains $_.Name })
    Check "no sandbox is left (found $($left.Count))" ($left.Count -eq 0)
    return $text
}

# An app that prints one line and never makes a log.
$hostname = Join-Path $env:SystemRoot 'System32\hostname.exe'
$name = (& $hostname | Out-String).Trim()
$text = Invoke-HandCheck $hostname
Check "the app's stdout is in it" ($text -match ('(?m)^-- app stdout:\r?\n' + [regex]::Escape($name) + '\r?$'))
Check 'the missing log is named' ($text.Contains('(no log at ') -and $text.Contains('\AppData\Local\Notrino\logs\notrino.log)'))

# TEMP and TMP name another folder (one inside LocalAppData\Temp here): the sandbox is still made in LocalAppData\Temp,
# where the app's guard takes it, and the seeder takes it there too.
$elsewhere = Join-Path $tempRoot ('handcheck-test.' + [guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $elsewhere
$was = @{ TEMP = $env:TEMP; TMP = $env:TMP }
try {
    $env:TEMP = $elsewhere
    $env:TMP = $elsewhere
    Write-Host "(TEMP and TMP are $elsewhere)"
    $null = Invoke-HandCheck $hostname
} finally {
    $env:TEMP = $was.TEMP
    $env:TMP = $was.TMP
    Remove-Item -LiteralPath $elsewhere -Recurse -Force -ErrorAction SilentlyContinue
}

# An app that logs one line of each level where ours does.
$source = @'
using System;
using System.IO;
public static class StandIn {
    public static int Main() {
        string logs = Path.Combine(Environment.GetEnvironmentVariable("NOTRINO_HOME"), @"AppData\Local\Notrino\logs");
        Directory.CreateDirectory(logs);
        File.WriteAllLines(Path.Combine(logs, "notrino.log"), new string[] {
            "2026-12-29T12:00:00.000-05:00 INFO stand_in: all is well",
            "2026-12-29T12:00:00.001-05:00 WARN stand_in: something is off",
            "2026-12-29T12:00:00.002-05:00 ERROR stand_in: something broke"
        });
        return 0;
    }
}
'@
$work = Join-Path $tempRoot ('handcheck-test.' + [guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $work
try {
    $standIn = Join-Path $work 'stand-in.exe'
    Add-Type -TypeDefinition $source -OutputType ConsoleApplication -OutputAssembly $standIn
    $text = Invoke-HandCheck $standIn
    Check 'the log''s WARN and ERROR lines are in it' ($text.Contains(' WARN stand_in: something is off') -and $text.Contains(' ERROR stand_in: something broke'))
    Check 'its INFO line is not' (-not $text.Contains('all is well'))
} finally {
    # Windows may hold the exe for a moment after it exits: a leftover here is no failure.
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}

if ($fails -gt 0) {
    Write-Host "$fails failure(s)"
    exit 1
}
Write-Host 'PASS'
exit 0
