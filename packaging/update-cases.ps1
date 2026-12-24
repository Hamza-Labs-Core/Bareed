# Updates released versions of Bareed with this setup, and lets updates fail, on a
# disposable Windows runner. Needs what legacy-setups.ps1 fetches.
param([Parameter(Mandatory)][string]$Setup)
$ErrorActionPreference = 'Stop'
$Setup = (Resolve-Path -LiteralPath $Setup).Path
$env:BAREED_TEST_VERSION = [IO.Path]::GetFileNameWithoutExtension($Setup) -replace '^BareedSetup-', '' -replace '-windows-x64$', ''
# This case mostly waits, so it runs beside the others. It has its own
# folder and, started before the key below is set, its own registry key.
$lockedLog = Join-Path $env:RUNNER_TEMP 'locked.txt'
$locked = Start-Process pwsh -ArgumentList '-NoProfile','-File',"`"$PSScriptRoot/update-e2e.ps1`"",'-Case','locked','-Setup',"`"$Setup`"" -NoNewWindow -PassThru -RedirectStandardOutput $lockedLog -RedirectStandardError "$lockedLog.err"
$null = $locked.Handle # keeps the exit code
# Keep every test install's Settings > Apps entry under a throwaway key.
$testKey = "Software\BareedTest-$([guid]::NewGuid().ToString('N'))"
$env:BAREED_TEST_REGISTRY_ROOT = "HKCU\$testKey"
try {
  foreach ($case in 'legacy-0.6.10','legacy-0.6.33','legacy-0.6.34','rollback-0.6.34','legacy-0.6.57','rollback-0.6.57','legacy-0.6.60','rollback-0.6.60','legacy-0.6.61','rollback-0.6.61','legacy-0.6.64','rollback-0.6.64','legacy-0.6.65','rollback-0.6.65','notice-0.6.10','notice-0.6.61','notice-0.6.64','notice-0.6.65','legacy-failure','upgrade','downgrade','fast') {
    & "$PSScriptRoot/update-e2e.ps1" -Case $case -Setup $Setup
  }
  $ended = $locked.WaitForExit(180000)
  Get-Content $lockedLog, "$lockedLog.err"
  if (!$ended -or $locked.ExitCode -ne 0) { throw "The locked case failed (ended: $ended)" }
} finally {
  Remove-Item -LiteralPath "HKCU:\$testKey" -Recurse -Force -ErrorAction SilentlyContinue
  $env:BAREED_TEST_REGISTRY_ROOT = $null
}
