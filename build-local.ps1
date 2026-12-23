param(
    [string[]]$Tasks = @(
        ':app:assembleNormalRelease',
        ':app:assembleJava64Release'
    )
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
. (Join-Path $repoRoot 'scripts\local-build-environment.ps1')
$context = New-TvboxBuildEnvironment 'build'
$gradle = Join-Path $tvboxToolsRoot 'gradle-7.3.3\bin\gradle.bat'
$artifactRoot = Join-Path $tvboxDataRoot "artifacts\$($context.RunId)"
$exitCode = 1
$gradleStarted = $false

try {
    foreach ($requiredFile in @($gradle, (Join-Path $env:JAVA_HOME 'bin\java.exe'),
            (Join-Path $env:ANDROID_HOME 'platforms\android-34\android.jar'), $env:TVBOX_KEYSTORE)) {
        if (-not (Test-Path -LiteralPath $requiredFile -PathType Leaf)) {
            throw "Missing $requiredFile. Run setup-local-runtime.ps1 and restore the existing signing file."
        }
    }
    $certificate = & (Join-Path $env:JAVA_HOME 'bin\keytool.exe') -list -v `
        -keystore $env:TVBOX_KEYSTORE -storepass android -alias androiddebugkey 2>&1
    if ($LASTEXITCODE -ne 0 -or ($certificate -join "`n") -notmatch
            '7C:05:DE:51:7B:C5:1E:22:F7:82:B2:36:97:04:C7:4D:45:9A:A1:5D:4E:00:74:F1:F2:C3:49:1C:C7:6D:6B:BC') {
        throw 'The signing certificate does not match the historical TVBox certificate.'
    }

    New-Item -ItemType Directory -Force $artifactRoot | Out-Null
    Write-Host "Build workspace $($context.RunRoot)"
    Write-Host "Final artifacts $artifactRoot"
    $gradleStarted = $true
    & $gradle --project-dir $repoRoot --project-cache-dir (Join-Path $context.RunRoot 'project-cache') `
        --no-daemon --no-build-cache --console=plain @Tasks 2>&1 |
        Tee-Object -FilePath (Join-Path $artifactRoot 'build.log')
    $exitCode = $LASTEXITCODE
} catch {
    Write-Warning $_
    $exitCode = 1
} finally {
    try {
        # Preserve APKs, metadata and verification reports before deleting intermediates.
        if (Test-Path -LiteralPath $context.BuildRoot) {
            foreach ($module in Get-ChildItem -LiteralPath $context.BuildRoot -Directory) {
                foreach ($name in @('outputs', 'reports', 'test-results')) {
                    $source = Join-Path $module.FullName $name
                    if (Test-Path -LiteralPath $source) {
                        $target = Join-Path $artifactRoot $module.Name
                        New-Item -ItemType Directory -Force $target | Out-Null
                        Copy-Item -LiteralPath $source -Destination $target -Recurse -Force
                    }
                }
            }
        }
        if (Test-Path -LiteralPath $artifactRoot) {
            $checksums = @(Get-ChildItem -LiteralPath $artifactRoot -Recurse -Filter '*.apk' | ForEach-Object {
                $relative = $_.FullName.Substring($artifactRoot.Length + 1).Replace('\', '/')
                (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant() + "  $relative"
            })
            if ($checksums.Count) {
                $checksums | Set-Content -LiteralPath (Join-Path $artifactRoot 'SHA256SUMS.txt') -Encoding ASCII
            }
        }
    } catch {
        Write-Warning "Could not preserve build artifacts. $_"
        $exitCode = 1
    } finally {
        try {
            if ($gradleStarted) {
                & $gradle --stop --console=plain *> $null
                if ($LASTEXITCODE -ne 0) { $exitCode = 1 }
            }
        } catch {
            Write-Warning "Could not stop the build's Gradle processes. $_"
            $exitCode = 1
        } finally {
            try {
                Close-TvboxBuildEnvironment $context
                Write-Host 'TVBox build caches and intermediates removed.'
            } catch {
                Write-Warning "Cache cleanup failed. $_"
                $exitCode = 1
            }
        }
    }
}
exit $exitCode
