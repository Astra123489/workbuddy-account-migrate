[CmdletBinding()]
param(
    [string]$Version = "1.0.0",
    [string]$WixPath = $env:WIX,
    [switch]$SkipCargoBuild
)

$ErrorActionPreference = "Stop"

$installerDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$appDir = Split-Path -Parent $installerDir

function Find-WixTool([string]$Name) {
    if ($WixPath) {
        foreach ($candidate in @(
            (Join-Path $WixPath "$Name.exe"),
            (Join-Path (Join-Path $WixPath "bin") "$Name.exe")
        )) {
            if (Test-Path $candidate) { return $candidate }
        }
    }
    $cmd = Get-Command "$Name.exe" -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    foreach ($candidate in @(
        "C:\Program Files (x86)\WiX Toolset v3.14\bin\$Name.exe",
        "C:\Program Files (x86)\WiX Toolset v3.11\bin\$Name.exe",
        "C:\Program Files\WiX Toolset v3.14\bin\$Name.exe"
    )) {
        if (Test-Path $candidate) { return $candidate }
    }
    throw "WiX Toolset v3 '$Name.exe' was not found. Install WiX Toolset v3.14 or pass -WixPath (or set WIX). Download: https://github.com/wixtoolset/wix3/releases/tag/wix3141rtm"
}

$candle = Find-WixTool "candle"
$light = Find-WixTool "light"

if (-not $SkipCargoBuild) {
    Write-Host "Building release binary (static CRT)..."
    $previousFlags = $env:RUSTFLAGS
    if ([string]::IsNullOrWhiteSpace($env:RUSTFLAGS)) {
        $env:RUSTFLAGS = "-C target-feature=+crt-static"
    }
    try {
        Push-Location $appDir
        try {
            & cargo build --release
            if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed (exit $LASTEXITCODE)" }
        } finally {
            Pop-Location
        }
    } finally {
        if ($null -eq $previousFlags) {
            Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue
        } else {
            $env:RUSTFLAGS = $previousFlags
        }
    }
}

$exe = Join-Path $appDir "target\release\workbuddy-quest.exe"
if (-not (Test-Path $exe)) {
    throw "Release binary not found: $exe (run without -SkipCargoBuild first)"
}

$buildDir = Join-Path $installerDir "build"
$outputDir = Join-Path $installerDir "output"
New-Item -ItemType Directory -Force -Path $buildDir, $outputDir | Out-Null

$wixobj = Join-Path $buildDir "workbuddy-quest.wixobj"
$msi = Join-Path $outputDir "WorkBuddyQuest-$Version-x64.msi"

Push-Location $installerDir
try {
    & $candle -nologo -arch x64 "-dVersion=$Version" "-dExePath=$exe" -out $wixobj "workbuddy-quest.wxs"
    if ($LASTEXITCODE -ne 0) { throw "candle failed (exit $LASTEXITCODE)" }

    Remove-Item $msi -ErrorAction SilentlyContinue
    Remove-Item "$msi.wixpdb" -ErrorAction SilentlyContinue
    & $light -nologo -ext WixUIExtension -cultures:en-us -sice:ICE61 -sice:ICE91 -out $msi $wixobj
    if ($LASTEXITCODE -ne 0) { throw "light failed (exit $LASTEXITCODE)" }
} finally {
    Pop-Location
}

$sizeMb = [math]::Round((Get-Item $msi).Length / 1MB, 2)
Write-Host "Built $msi ($sizeMb MB)"
