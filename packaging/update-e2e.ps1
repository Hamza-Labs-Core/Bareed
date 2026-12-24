param(
  [Parameter(Mandatory)][ValidateSet("upgrade","downgrade","fast","locked","legacy-0.6.10","legacy-0.6.33","legacy-0.6.34","rollback-0.6.34","legacy-0.6.57","rollback-0.6.57","legacy-0.6.60","rollback-0.6.60","legacy-0.6.61","rollback-0.6.61","legacy-0.6.64","rollback-0.6.64","legacy-0.6.65","rollback-0.6.65","notice-0.6.10","notice-0.6.61","notice-0.6.64","notice-0.6.65","legacy-failure")][string]$Case,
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
# Setup lists every install in Settings > Apps: keep this one's entry under a
# throwaway key, removed at the end, unless the caller already chose one.
$ownKey = $null
if (-not $env:BAREED_TEST_REGISTRY_ROOT) {
  $ownKey = "Software\BareedTest-$([guid]::NewGuid().ToString('N'))"
  $env:BAREED_TEST_REGISTRY_ROOT = "HKCU\$ownKey"
}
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
if ($Case -in "legacy-0.6.10","notice-0.6.10") {
  $initial = (Resolve-Path -LiteralPath $env:BAREED_LEGACY_SETUP_10).Path
} elseif ($Case -eq "legacy-0.6.33") {
  $initial = (Resolve-Path -LiteralPath $env:BAREED_LEGACY_SETUP).Path
} elseif ($Case -in "legacy-0.6.34","rollback-0.6.34") {
  $initial = (Resolve-Path -LiteralPath $env:BAREED_LEGACY_SETUP_34).Path
} elseif ($Case -in "legacy-0.6.65","rollback-0.6.65","notice-0.6.65") {
  $initial = (Resolve-Path -LiteralPath $env:BAREED_LEGACY_SETUP_65).Path
} elseif ($Case -in "legacy-0.6.64","rollback-0.6.64","notice-0.6.64") {
  $initial = (Resolve-Path -LiteralPath $env:BAREED_LEGACY_SETUP_64).Path
} elseif ($Case -in "legacy-0.6.61","rollback-0.6.61","notice-0.6.61") {
  $initial = (Resolve-Path -LiteralPath $env:BAREED_LEGACY_SETUP_61).Path
} elseif ($Case -in "legacy-0.6.60","rollback-0.6.60") {
  $initial = (Resolve-Path -LiteralPath $env:BAREED_LEGACY_SETUP_60).Path
} elseif ($Case -in "legacy-0.6.57","rollback-0.6.57") {
  $initial = (Resolve-Path -LiteralPath $env:BAREED_LEGACY_SETUP_57).Path
}
$p = Start-Iso $initial "--quiet"
if (!$p.WaitForExit(30000) -or $p.ExitCode -ne 0) {throw "fixture installation failed"}
$version = (Get-Content "$App\.bareed-version").Trim()
"install --quiet exit=$($p.ExitCode) marker=$((Get-Content "$App\.bareed-version").Trim())"

try {
switch ($Case) {
  { $_ -in "legacy-0.6.10","legacy-0.6.33","legacy-0.6.34","rollback-0.6.34","legacy-0.6.57","rollback-0.6.57","legacy-0.6.60","rollback-0.6.60","legacy-0.6.61","rollback-0.6.61","legacy-0.6.64","rollback-0.6.64","legacy-0.6.65","rollback-0.6.65","notice-0.6.10","notice-0.6.61","notice-0.6.64","notice-0.6.65","legacy-failure" } {
    $modern = $Case -eq "legacy-failure"
    $rollback = $Case -like "rollback-*"
    $failure = $modern -or $rollback
    # Setup keeps a window open only when it has something to say: a file of
    # the user's it kept, or a failure that 0.6.34 cannot show by itself.
    $notice = $Case -like "notice-*"
    $window = $notice -or $Case -eq "rollback-0.6.34"
    $expectsFlag = $modern -or ($rollback -and $Case -ne "rollback-0.6.34")
    $installed = if ($modern) { "999.0.0" } else { ($Case -split "-", 2)[1] }
    if ($modern) {
      [IO.File]::WriteAllText("$App\.bareed-version", $installed)
    } elseif ($version -ne $installed) {
      throw "Expected the released $installed client"
    }
    [IO.File]::WriteAllText("$App\old-install", "legacy")
    if ($notice) { [IO.File]::WriteAllText("$App\README.md", "my notes") }
    $original = (Get-FileHash "$App\Bareed.exe").Hash
    if ($installed -in "0.6.61","0.6.64" -and !(Test-Path "$H\Local\Programs\Bareed\.bareed-files-$($original.ToLowerInvariant())")) { throw "Missing released Bareed receipt" }
    # The first release whose own setup records its files.
    if ($installed -eq "0.6.65" -and !(Test-Path "$App\.maktab-manifest")) { throw "Missing released file record" }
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
    $createdId = "created-$([guid]::NewGuid())"
    Register-ObjectEvent -InputObject $watch -EventName Created -SourceIdentifier $createdId | Out-Null
    $watch.EnableRaisingEvents = $true
    # 0.6.10..0.6.34 pass only --update; 0.6.57 and later pass --update <lang> <theme> <sha256:size>.
    $arguments = if ($Case -in "legacy-0.6.57","legacy-0.6.60","legacy-0.6.61","notice-0.6.61","legacy-0.6.64","notice-0.6.64","legacy-0.6.65","notice-0.6.65") { $update } else { "--update" }
    $previous = Join-Path $reasonDir ".bareed-previous"
    if ($rollback) {
      # Reproduce an interrupted swap, then fail before the worker starts.
      do {
        Start-Sleep -Milliseconds 100
        $old.Refresh()
      } while (!$old.HasExited -and $old.MainWindowHandle -eq [IntPtr]::Zero -and $timer.Elapsed.TotalSeconds -lt 25)
      if (!$old.CloseMainWindow() -or !$old.WaitForExit(10000)) { throw "could not close fixture" }
      for ($try = 0; $try -lt 40; $try++) {
        try { [IO.Directory]::Move($App, $previous); break }
        catch [UnauthorizedAccessException],[IO.IOException] {
          if ($try -eq 39) { throw }
          Start-Sleep -Milliseconds 150
        }
      }
      $arguments = "--update en Dark invalid"
    } elseif ($Case -eq "legacy-0.6.34") {
      # An empty backup left by a prior update must allow the swap.
      New-Item -ItemType Directory -Path $previous | Out-Null
    }
    $p = Start-Iso $Setup $arguments
    if (!$old.WaitForExit(15000)) {throw "original client did not close"}
    if ($window) {
      # The window must not hold up the update or the relaunch.
      $b = Wait-Bareed 30000
      if (!$b -or $b.ProcessId -eq $old.Id) { throw "setup did not relaunch Bareed before reporting" }
      $shown = [Diagnostics.Stopwatch]::StartNew()
      do {
        if ($p.HasExited) { throw "setup exited with $($p.ExitCode) without reporting" }
        Start-Sleep -Milliseconds 200
        $p.Refresh()
      } while ($p.MainWindowHandle -eq [IntPtr]::Zero -and $shown.Elapsed.TotalSeconds -lt 15)
      # The progress window may still be the one found at first.
      Start-Sleep 2
      $p.Refresh()
      if ($p.HasExited -or $p.MainWindowHandle -eq [IntPtr]::Zero) { throw "setup did not report anything" }
    }
    # A report stays open until the end of this case, as if nobody is there.
    if ($notice) {
      if ($p.HasExited) { throw "setup ended before anyone read its report" }
    } else {
      if ($window -and !$p.CloseMainWindow()) { throw "setup window could not be closed" }
      # Without anything to report, setup must end by itself.
      if (!$p.WaitForExit(30000)) {throw "legacy setup did not exit: window '$($p.MainWindowTitle)'"}
      if ($p.ExitCode -ne [int]$failure) {throw "unexpected legacy setup result $($p.ExitCode)"}
    }
    $b = Wait-Bareed 10000
    if (!$b -or $b.ProcessId -eq $old.Id -or (($b.CommandLine -match "--update-failed") -ne $expectsFlag)) {
      throw "legacy client was not relaunched with compatible arguments"
    }
    $wanted = if ($failure) { $installed } else { $env:BAREED_TEST_VERSION }
    if ($expectsFlag -and !(Wait-Event -SourceIdentifier $eventId -Timeout 10)) {
      throw "relaunched desktop did not consume the failure reason"
    }
    if ((Get-Content "$App\old-install" -Raw) -ne "legacy" -or
        (Get-Content "$App\.bareed-version").Trim() -ne $wanted) {throw "wrong legacy installation after update"}
    Start-Sleep 3
    if (!(Get-Bareed | Where-Object ProcessId -eq $b.ProcessId)) { throw "relaunched client exited" }
    if ((Test-Path (Join-Path $reasonDir $reason)) -or
        (!$expectsFlag -and (Get-Event -SourceIdentifier $eventId -ErrorAction SilentlyContinue))) {
      throw "failure reason file disagrees with the legacy update outcome"
    }
    if (!$expectsFlag -and (Get-Event -SourceIdentifier $createdId -ErrorAction SilentlyContinue)) {
      throw "legacy client was given a failure file"
    }
    $kept = @(Get-ChildItem -LiteralPath $App -Force | Where-Object Name -like "*(kept)*" | ForEach-Object Name)
    if (($kept -join ",") -ne $(if ($notice) { "README (kept).md" } else { "" })) { throw "unexpected kept files: $($kept -join ', ')" }
    if ($notice -and [IO.File]::ReadAllText("$App\README (kept).md") -ne "my notes") { throw "edited file changed" }
    if ($wanted -ne $installed -and (Test-Path "$H\Local\Programs\Bareed\.bareed-files-*")) { throw "legacy receipt was left behind" }
    if ($failure -and (Get-FileHash "$App\Bareed.exe").Hash -ne $original) { throw "legacy binary changed" }
    if ($rollback -and (Test-Path $previous)) { throw "backup was not restored" }
    if ($notice) {
      # The unread report must not hold up the next installation, and one
      # without a window ends by itself even with a kept file to mention.
      [IO.File]::WriteAllText("$App\README.md", "more notes")
      $q = Start-Iso $Setup "--quiet --close"
      if (!$q.WaitForExit(60000)) { throw "quiet setup waited for the open report" }
      if ($q.ExitCode -ne 0) { throw "quiet setup failed with $($q.ExitCode) beside the open report" }
      if (!(Get-ChildItem -LiteralPath $App | Where-Object { $_.Name -like "README (kept*" -and [IO.File]::ReadAllText($_.FullName) -eq "more notes" })) { throw "quiet setup lost an edited file" }
      $p.Refresh()
      if ($p.HasExited -or !$p.CloseMainWindow()) { throw "setup window could not be closed" }
      if (!$p.WaitForExit(30000) -or $p.ExitCode -ne 0) { throw "setup did not end after its report was closed" }
    }
    "$Case --update exit=$($p.ExitCode) closed $($old.Id) and relaunched $($b.ProcessId)"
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
    # A crash on the way out shows only in the exit code.
    if ($live.ExitCode -ne 0) {throw "Bareed closed with exit code $($live.ExitCode)"}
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
    Unregister-Event -SourceIdentifier $createdId
    $watch.Dispose()
  }
  Close-Fixture
  if ($ownKey) {
    Remove-Item -LiteralPath "HKCU:\$ownKey" -Recurse -Force -ErrorAction SilentlyContinue
    Remove-Item Env:\BAREED_TEST_REGISTRY_ROOT
  }
}
