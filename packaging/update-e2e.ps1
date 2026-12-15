param(
  [Parameter(Mandatory)][ValidateSet("upgrade","downgrade","fast","locked","legacy-0.6.33","legacy-failure")][string]$Case,
  [Parameter(Mandatory)][string]$Setup
)
$ErrorActionPreference = "Stop"
$S = [IO.Path]::GetTempPath()
$Setup = (Resolve-Path -LiteralPath $Setup).Path
$expected = (Get-FileHash $Setup).Hash.ToLowerInvariant() + ":" + (Get-Item $Setup).Length
$update = "--update en Dark $expected"
$H = Join-Path $S "bareed-e2e-$Case-$([guid]::NewGuid())"
"root=$H"
New-Item -ItemType Directory -Force "$H\Local", "$H\Roaming" | Out-Null
$App = "$H\Local\Programs\Bareed\current"
function Start-Iso([string]$exe, [string]$arguments) {
  $psi = New-Object System.Diagnostics.ProcessStartInfo
  $psi.FileName = $exe; $psi.Arguments = $arguments; $psi.UseShellExecute = $false
  $psi.EnvironmentVariables["LOCALAPPDATA"] = "$H\Local"
  $psi.EnvironmentVariables["APPDATA"] = "$H\Roaming"
  $psi.EnvironmentVariables["TEMP"] = $H
  $psi.EnvironmentVariables["TMP"] = $H
  return [Diagnostics.Process]::Start($psi)
}
function Get-Bareed { Get-CimInstance Win32_Process -Filter "Name='Bareed.exe'" | Where-Object { $_.ExecutablePath -eq "$App\Bareed.exe" } }
function Wait-Bareed([int]$ms) {
  $sw = [Diagnostics.Stopwatch]::StartNew()
  while ($sw.ElapsedMilliseconds -lt $ms) { $b = Get-Bareed; if ($b) { return $b }; Start-Sleep -Milliseconds 200 }
  return $null
}
function Close-Fixture { Get-Bareed | ForEach-Object { $owned = Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue; if ($owned -and $owned.Path -eq "$App\Bareed.exe") { [void]$owned.CloseMainWindow() } } }

$initial = $Setup
if ($Case -eq "legacy-0.6.33") {
  $initial = (Resolve-Path -LiteralPath $env:BAREED_LEGACY_SETUP).Path
}
$p = Start-Iso $initial "--quiet"
if (!$p.WaitForExit(30000) -or $p.ExitCode -ne 0) {throw "fixture installation failed"}
$version = (Get-Content "$App\.bareed-version").Trim()
"install --quiet exit=$($p.ExitCode) marker=$((Get-Content "$App\.bareed-version").Trim())"

# This branch may still carry the 0.6.33 package version. The failure
# fixtures exercise a desktop that understands the new argument.
if ($Case -in "fast","locked" -and [version]$version -lt [version]"0.6.34") {
  [IO.File]::WriteAllText("$App\.bareed-version", "0.6.34")
}
try {
switch ($Case) {
  { $_ -in "legacy-0.6.33","legacy-failure" } {
    $failure = $Case -eq "legacy-failure"
    $installed = if ($failure) { "999.0.0" } else { "0.6.33" }
    if ($failure) {
      [IO.File]::WriteAllText("$App\.bareed-version", $installed)
    } elseif ($version -ne "0.6.33") {
      throw "Expected the released 0.6.33 client"
    }
    [IO.File]::WriteAllText("$App\old-install", "legacy")
    $old = Start-Iso "$App\Bareed.exe" ""
    $timer = [Diagnostics.Stopwatch]::StartNew()
    while (!(Test-Path "$H\Local\Bareed\Desktop\mail.rocks\CURRENT")) {
      if ($old.HasExited -or $timer.Elapsed.TotalSeconds -gt 20) {throw "legacy client did not open its mailbox"}
      Start-Sleep -Milliseconds 100
    }
    if ($old.HasExited) {throw "legacy client exited before setup"}
    $reasonDir = "$H\Local\Programs\Bareed"
    $reason = ".bareed-update-failed"
    $watch = [IO.FileSystemWatcher]::new($reasonDir, $reason)
    $eventId = "consumed-$([guid]::NewGuid())"
    Register-ObjectEvent -InputObject $watch -EventName Deleted -SourceIdentifier $eventId | Out-Null
    $watch.EnableRaisingEvents = $true
    $p = Start-Iso $Setup "--update"
    if (!$old.WaitForExit(15000)) {throw "original client did not close"}
    if (!$p.WaitForExit(30000) -or $p.ExitCode -ne [int]$failure) {throw "unexpected legacy setup result"}
    $b = Wait-Bareed 10000
    if (!$b -or $b.ProcessId -eq $old.Id -or (($b.CommandLine -match "--update-failed") -ne $failure)) {
      throw "legacy client was not relaunched with compatible arguments"
    }
    $wanted = if ($failure) { $installed } else { $env:BAREED_TEST_VERSION }
    if ($failure -and !(Wait-Event -SourceIdentifier $eventId -Timeout 10)) {
      throw "relaunched desktop did not consume the failure reason"
    }
    if ((Test-Path "$App\old-install") -ne $failure -or
        (Get-Content "$App\.bareed-version").Trim() -ne $wanted) {throw "wrong legacy installation after update"}
    Start-Sleep 3
    if (!(Get-Bareed | Where-Object ProcessId -eq $b.ProcessId)) { throw "relaunched client exited" }
    if ((Test-Path (Join-Path $reasonDir $reason)) -or
        (!$failure -and (Get-Event -SourceIdentifier $eventId -ErrorAction SilentlyContinue))) {
      throw "failure reason file disagrees with the legacy update outcome"
    }
    "legacy --update exit=$($p.ExitCode) closed $($old.Id) and relaunched $($b.ProcessId)"
  }
  "upgrade" {
    [IO.File]::WriteAllText("$App\.bareed-version", "0.1.0`n")
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $p = Start-Iso $Setup $update; if (!$p.WaitForExit(25000)) { throw "setup hung" }
    "setup --update exit=$($p.ExitCode) in $($sw.ElapsedMilliseconds)ms marker=$((Get-Content "$App\.bareed-version").Trim())"
    $b = Wait-Bareed 10000
    if (!$b -or $p.ExitCode -ne 0 -or $b.CommandLine -match "update-failed" -or
        (Get-Content "$App\.bareed-version").Trim() -ne $version) {throw "upgrade failed"}
    "relaunched $($b.CommandLine)"
    Start-Sleep 3
  }
  "downgrade" {
    [IO.File]::WriteAllText("$App\.bareed-version", "999.0.0`n")
    $p = Start-Iso $Setup $update; if (!$p.WaitForExit(25000)) { throw "setup hung" }
    "setup --update exit=$($p.ExitCode) marker=$((Get-Content "$App\.bareed-version").Trim())"
    $b = Wait-Bareed 10000
    if (!$b -or $p.ExitCode -ne 1 -or $b.CommandLine -notmatch "update-failed" -or
        (Get-Content "$App\.bareed-version").Trim() -ne "999.0.0") {throw "downgrade guard failed"}
    "relaunched $($b.CommandLine)"
    Start-Sleep 3
    if (Test-Path "$H\Local\Programs\Bareed\.bareed-update-failed") {throw "unconsumed failure reason"}
  }
  "fast" {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $p = Start-Iso $Setup "--update en Dark invalid"
    if (!$p.WaitForExit(6000) -or $p.ExitCode -ne 1) {throw "fast failure did not exit"}
    "fast failure $($sw.ElapsedMilliseconds)ms"
    $b = Wait-Bareed 10000
    if (!$b -or $b.CommandLine -notmatch "update-failed") {throw "failed relaunch"}
    "relaunch $($b.CommandLine)"
    Start-Sleep 3
  }
  "locked" {
    # Bareed owns BOTH locks. Keep the close-request channel shared so the
    # running app stays responsive and does not voluntarily close for setup.
    Add-Type @"
using System;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;
public class RequestGate {
  [DllImport("kernel32.dll", SetLastError=true)]
  public static extern bool LockFileEx(SafeFileHandle f, uint flags, uint unused, uint size, uint high, IntPtr offset);
}
"@
    $gate = [IO.File]::Open("$H\Local\Programs\Bareed\.bareed-quit","OpenOrCreate","ReadWrite","ReadWrite")
    $over = [Runtime.InteropServices.Marshal]::AllocHGlobal(32)
    [Runtime.InteropServices.Marshal]::Copy([byte[]]::new(32),0,$over,32)
    if (![RequestGate]::LockFileEx($gate.SafeFileHandle,1,0,1,0,$over)) {throw 'gate failed'}
    $live = Start-Iso "$App\Bareed.exe" ""
    $db = "$H\Local\Bareed\Desktop\mail.rocks\LOCK"
    $install = "$H\Local\Programs\Bareed\.bareed-install.lock"
    function Assert-Held($path) {
      if (!(Test-Path $path)) {throw "missing $path"}
      try {
        $probe = [IO.File]::Open($path,"Open","ReadWrite","ReadWrite")
        try { $probe.Lock(0,1); $probe.Unlock(0,1) } finally { $probe.Dispose() }
      } catch [IO.IOException] { "held $path"; return }
      throw "not locked $path"
    }
    Start-Sleep 5
    Assert-Held $db
    Assert-Held $install
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $p = Start-Iso $Setup $update
    if ($p.WaitForExit(60000)) {throw "early timeout"}
    $wins = (Get-Process -Id $p.Id).MainWindowHandle
    "after 60s hwnd=$wins"
    Assert-Held $db
    Assert-Held $install
    if ($wins -eq [IntPtr]::Zero) { throw "missing progress window" }
    if (!$p.WaitForExit(42000) -or $p.ExitCode -ne 1) {throw 'timeout missing'}
    "timeout $($sw.ElapsedMilliseconds)ms"
    $gate.Dispose()
    [Runtime.InteropServices.Marshal]::FreeHGlobal($over)
    Start-Sleep -Milliseconds 600
    [void]$live.CloseMainWindow()
    if (!$live.WaitForExit(5000)) {throw 'old app did not close'}
    Start-Sleep 4
    $b = Wait-Bareed 10000
    "relaunch $($b.CommandLine)"
    if (!$b -or $b.CommandLine -notmatch 'update-failed') {throw 'missing failure flag'}
    Assert-Held $db
    Assert-Held $install
    if (Test-Path "$H\Local\Programs\Bareed\.bareed-update-failed") {throw 'failure reason not consumed'}
    "failure consumed and mailbox reopened"
  }
}
} finally {
  if ($watch) {
    Unregister-Event -SourceIdentifier $eventId
    $watch.Dispose()
  }
  Close-Fixture
}
