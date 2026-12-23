param(
    [switch]$SkipJdk,
    [switch]$SkipSdk
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
. (Join-Path $repoRoot 'scripts\local-build-environment.ps1')
$context = New-TvboxBuildEnvironment 'setup'
$exitCode = 1

function Install-ZippedTool([string]$Uri, [string]$Target, [string]$EntryPattern) {
    Assert-TvboxChildPath $Target $tvboxToolsRoot
    if (Test-Path -LiteralPath $Target) { throw "Incomplete tool installation at $Target" }
    $archive = Join-Path $context.RunRoot ([IO.Path]::GetFileName($Target) + '.zip')
    $extracted = Join-Path $context.RunRoot ([IO.Path]::GetFileName($Target) + '-extract')
    Invoke-WebRequest -Uri $Uri -OutFile $archive -UseBasicParsing
    Expand-Archive -LiteralPath $archive -DestinationPath $extracted
    $entry = @(Get-ChildItem -LiteralPath $extracted -Directory | Where-Object Name -Like $EntryPattern)
    if ($entry.Count -ne 1) { throw "Unexpected archive layout for $Uri" }
    Assert-TvboxChildPath $entry[0].FullName $context.RunRoot
    New-Item -ItemType Directory -Force (Split-Path -Parent $Target) | Out-Null
    Move-Item -LiteralPath $entry[0].FullName -Destination $Target
}

try {
    $jdk11 = Join-Path $tvboxToolsRoot 'jdk-11'
    if (-not $SkipJdk -and -not (Test-Path -LiteralPath (Join-Path $jdk11 'bin\java.exe'))) {
        Install-ZippedTool 'https://github.com/adoptium/temurin11-binaries/releases/download/jdk-11.0.32.1%2B1/OpenJDK11U-jdk_x64_windows_hotspot_11.0.32.1_1.zip' $jdk11 'jdk-*'
    }

    $gradleRoot = Join-Path $tvboxToolsRoot 'gradle-7.3.3'
    if (-not (Test-Path -LiteralPath (Join-Path $gradleRoot 'bin\gradle.bat'))) {
        Install-ZippedTool 'https://services.gradle.org/distributions/gradle-7.3.3-bin.zip' $gradleRoot 'gradle-7.3.3'
    }

    if (-not $SkipSdk) {
        $sdkRoot = Join-Path $tvboxToolsRoot 'android-sdk'
        $packages = [ordered]@{
            'platform-tools' = 'platform-tools\adb.exe'
            'platforms;android-34' = 'platforms\android-34\android.jar'
            'build-tools;34.0.0' = 'build-tools\34.0.0\aapt2.exe'
            'ndk;26.3.11579264' = 'ndk\26.3.11579264\source.properties'
            'cmake;3.22.1' = 'cmake\3.22.1\bin\cmake.exe'
        }
        $missing = @($packages.Keys | Where-Object { -not (Test-Path -LiteralPath (Join-Path $sdkRoot $packages[$_])) })
        if ($missing.Count) {
            $jdk17 = Join-Path $tvboxToolsRoot 'jdk-17'
            if (-not (Test-Path -LiteralPath (Join-Path $jdk17 'bin\java.exe'))) {
                if ($SkipJdk) { throw 'JDK 17 is required to install missing Android SDK packages.' }
                Install-ZippedTool 'https://github.com/adoptium/temurin17-binaries/releases/download/jdk-17.0.13%2B11/OpenJDK17U-jdk_x64_windows_hotspot_17.0.13_11.zip' $jdk17 'jdk-*'
            }
            $env:JAVA_HOME = $jdk17
            $commandLineRoot = Join-Path $sdkRoot 'cmdline-tools\latest'
            $sdkManager = Join-Path $commandLineRoot 'bin\sdkmanager.bat'
            if (-not (Test-Path -LiteralPath $sdkManager)) {
                Install-ZippedTool 'https://dl.google.com/android/repository/commandlinetools-win-11076708_latest.zip' $commandLineRoot 'cmdline-tools'
            }
            ("y`n" * 30) | & $sdkManager "--sdk_root=$sdkRoot" --licenses
            if ($LASTEXITCODE -ne 0) { throw "sdkmanager licenses failed with exit code $LASTEXITCODE" }
            & $sdkManager "--sdk_root=$sdkRoot" @missing
            if ($LASTEXITCODE -ne 0) { throw "sdkmanager failed with exit code $LASTEXITCODE" }
        }
    }
    Write-Host "Build tools prepared under $tvboxToolsRoot. Keep the existing TVBox keystore in $tvboxDataRoot\signing."
    $exitCode = 0
} catch {
    Write-Warning $_
} finally {
    try { Close-TvboxBuildEnvironment $context } catch {
        Write-Warning "Setup cache cleanup failed. $_"
        $exitCode = 1
    }
}
exit $exitCode
