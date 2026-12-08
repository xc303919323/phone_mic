param(
    [Parameter(Mandatory = $true)][string]$SampleCheckout,
    [Parameter(Mandatory = $true)][string]$BuildDirectory,
    [ValidateSet("x64", "ARM64")][string]$Architecture = "x64"
)

$ErrorActionPreference = "Stop"
python "$PSScriptRoot/prepare-driver.py" $SampleCheckout $BuildDirectory
if ($LASTEXITCODE -ne 0) { throw "Could not prepare the PhoneMic driver sources." }

$previousStampInfVersion = $env:STAMPINF_VERSION
try {
    $env:STAMPINF_VERSION = "0.1.0.0"
    msbuild "$BuildDirectory/SimpleAudioSample.sln" /m /t:Build /p:Configuration=Release "/p:Platform=$Architecture" /p:SignMode=Off
    if ($LASTEXITCODE -ne 0) { throw "WDK build failed. Run this from a Visual Studio WDK developer shell." }
} finally {
    $env:STAMPINF_VERSION = $previousStampInfVersion
}

Write-Host "Build completed. Submit the INF, SYS and catalog for Microsoft driver signing before packaging."
