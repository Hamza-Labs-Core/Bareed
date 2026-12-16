# Run in an MSVC shell after building both Windows release binaries.
param([Parameter(Mandatory)][string]$Desktop, [Parameter(Mandatory)][string]$Setup)
$ErrorActionPreference = 'Stop'
foreach ($binary in @($Desktop,$Setup)) {
    $manifest = [IO.Path]::GetTempFileName()
    try {
        mt.exe -nologo "-inputresource:$binary;#1" "-out:$manifest"
        if ($LASTEXITCODE) { throw "Missing application manifest in $binary" }
        $xml = Get-Content -Raw -LiteralPath $manifest
        foreach ($expected in 'asInvoker','uiAccess="false"','8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a','PerMonitorV2') {
            if (!$xml.Contains($expected)) { throw "Missing $expected in $binary" }
        }
    } finally { Remove-Item -LiteralPath $manifest }
}
