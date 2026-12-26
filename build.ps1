# Butler Public Edition build helper.
# Auto-detects the active rustc host target. Only requires WinLibs MinGW
# (dlltool.exe + as.exe) when building for a windows-gnu target.
param(
    [ValidateSet('build', 'test', 'release', 'clippy', 'audit')]
    [string]$Task = 'release',
    [string]$Filter = ''
)

$ErrorActionPreference = 'Continue'
$cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
$origPath = $env:Path
$mingw = $null

$rustc = if (Get-Command rustc -ErrorAction SilentlyContinue) { 'rustc' } else { Join-Path $cargoBin 'rustc.exe' }
$hostTarget = ''
if (Test-Path $rustc -ErrorAction SilentlyContinue) {
    $hostTarget = (& $rustc -vV 2>$null | Select-String '^host:\s*(.+)$').Matches.Groups[1].Value.Trim()
} elseif (Get-Command rustc -ErrorAction SilentlyContinue) {
    $hostTarget = (& rustc -vV 2>$null | Select-String '^host:\s*(.+)$').Matches.Groups[1].Value.Trim()
}

if ($hostTarget -like '*windows-gnu*') {
    if (-not (Get-Command dlltool.exe -ErrorAction SilentlyContinue) -or -not (Get-Command as.exe -ErrorAction SilentlyContinue)) {
        $pkg = Get-ChildItem (Join-Path $env:LOCALAPPDATA 'Microsoft\WinGet\Packages') -Directory -Filter 'BrechtSanders.WinLibs*' -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($pkg) { $mingw = Join-Path $pkg.FullName 'mingw64\bin' }
        if (-not $mingw -or -not (Test-Path (Join-Path $mingw 'as.exe'))) {
            Write-Error 'MinGW binutils (as.exe/dlltool.exe) not found for windows-gnu target. Install WinLibs (e.g. winget install BrechtSanders.WinLibs.POSIX.UCRT) or switch to x86_64-pc-windows-msvc.'
            exit 1
        }
    }
}

function Invoke-AllTests {
    $exes = cargo test --offline --no-run --message-format=json-render-diagnostics | ForEach-Object {
        $m = $_ | ConvertFrom-Json -ErrorAction SilentlyContinue
        if ($m -and $m.reason -eq 'compiler-artifact' -and $m.profile.test -and $m.executable) { $m.executable }
    }
    if ($LASTEXITCODE -ne 0) { return }
    $runs = foreach ($exe in $exes) {
        $out = [IO.Path]::GetTempFileName()
        $p = Start-Process $exe -WorkingDirectory $PSScriptRoot -NoNewWindow -PassThru -RedirectStandardOutput $out -RedirectStandardError "$out.err"
        $null = $p.Handle
        [pscustomobject]@{ P = $p; Out = $out; Name = [IO.Path]::GetFileNameWithoutExtension($exe) }
    }
    $passed = 0; $failed = 0
    foreach ($r in $runs) {
        $r.P.WaitForExit()
        $text = Get-Content $r.Out
        "== $($r.Name)"; $text | Where-Object { $_ }
        Get-Content "$($r.Out).err" | Where-Object { $_ }
        Remove-Item $r.Out, "$($r.Out).err" -ErrorAction SilentlyContinue
        $m = [regex]::Match(($text -join "`n"), 'test result: .*? (\d+) passed; (\d+) failed')
        if ($m.Success) { $passed += [int]$m.Groups[1].Value; $failed += [int]$m.Groups[2].Value }
        if ($r.P.ExitCode -ne 0 -and -not ($m.Success -and [int]$m.Groups[2].Value)) { $failed++ }
    }
    "TOTAL: $passed passed; $failed failed"
    $global:LASTEXITCODE = [int]($failed -gt 0)
}

function Invoke-Audit {
    # Generic public-source checks. Do not include private audit vocabulary or paths.
    $patterns = @(
        '(?i)[a-z]:[\\/]+Users[\\/]+[^\\/\s]+',
        '(?i)gh[pousr]_[A-Za-z0-9_]{30,}',
        '(?i)github_pat_[A-Za-z0-9_]{30,}',
        '(?i)sk-[A-Za-z0-9_\-]{20,}',
        '(?i)AIza[0-9A-Za-z_-]{35}',
        '-----BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY-----'
    )
    $files = Get-ChildItem -Recurse -File $PSScriptRoot | Where-Object {
        $_.FullName -notmatch '\\target\\' -and
        $_.FullName -notmatch '\\\.git\\' -and
        $_.Name -ne 'build.ps1'
    }
    $hits = @($files | Select-String -Pattern $patterns)
    if ($hits.Count -gt 0) {
        "AUDIT: FAIL ($($hits.Count) potential secret/personal path hits)"
        $hits | ForEach-Object { "  $($_.Filename):$($_.LineNumber)" }
        $global:LASTEXITCODE = 1
        return
    }
    "AUDIT: PASS (0 potential secret/personal path hits across $($files.Count) files)"
    $global:LASTEXITCODE = 0
}
$prefix = (@($cargoBin, $mingw) | Where-Object { $_ }) -join ';'
$env:Path = "$prefix;$origPath"
Set-Location $PSScriptRoot

switch ($Task) {
    'build'   { cargo build --offline }
    'test'    { if ($Filter) { cargo test --offline --test "${Filter}_tests" } else { Invoke-AllTests } }
    'release' {
        $cargoHome = Join-Path $env:USERPROFILE '.cargo'
        $prevRustFlags = $env:RUSTFLAGS
        $remap = @(
            "--remap-path-prefix=$PSScriptRoot=/src/butler",
            "--remap-path-prefix=$cargoHome=/cargo",
            "--remap-path-prefix=$env:USERPROFILE=/user"
        ) -join ' '
        $env:RUSTFLAGS = if ($prevRustFlags) { "$prevRustFlags $remap" } else { $remap }
        try {
            cargo build --offline --release
        } finally {
            $env:RUSTFLAGS = $prevRustFlags
        }
    }
    'clippy'  { cargo clippy --offline --all-targets -- -D warnings }
    'audit'   { Invoke-Audit }
}
exit $LASTEXITCODE
