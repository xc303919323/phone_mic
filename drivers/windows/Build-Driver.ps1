param(
    [Parameter(Mandatory = $true)][string]$SampleCheckout,
    [Parameter(Mandatory = $true)][string]$BuildDirectory,
    [ValidateSet("x64", "ARM64")][string]$Architecture = "x64"
)

$ErrorActionPreference = "Stop"
python "$PSScriptRoot/prepare-driver.py" $SampleCheckout $BuildDirectory
if ($LASTEXITCODE -ne 0) { throw "Could not prepare the PhoneMic driver sources." }

msbuild "$BuildDirectory/SimpleAudioSample.sln" /m /t:Build /p:Configuration=Release "/p:Platform=$Architecture" /p:SignMode=Off
if ($LASTEXITCODE -ne 0) { throw "WDK build failed. Run this from a Visual Studio WDK developer shell." }

Write-Host "Build completed. Submit the INF, SYS and catalog for Microsoft driver signing before packaging."
