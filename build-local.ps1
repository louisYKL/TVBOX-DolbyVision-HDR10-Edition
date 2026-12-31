param(
    [ValidateSet('armeabi-v7a', 'arm64-v8a')]
    [string[]]$Abis = @('armeabi-v7a', 'arm64-v8a'),
    [switch]$SkipTests
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
. (Join-Path $repoRoot 'scripts\local-build-environment.ps1')
$context = New-TvboxBuildEnvironment 'build'
$artifactRoot = Join-Path $tvboxDataRoot "artifacts\$($context.RunId)"
$exitCode = 1

function Assert-Exit([string]$Step) {
    if ($LASTEXITCODE -ne 0) {
        throw "$Step failed with exit code $LASTEXITCODE"
    }
}

try {
    $rustBin = Join-Path $tvboxToolsRoot 'rustup\toolchains\stable-x86_64-pc-windows-gnu\bin'
    $cargo = Join-Path $rustBin 'cargo.exe'
    $ndk = Join-Path $env:ANDROID_HOME 'ndk\26.3.11579264\toolchains\llvm\prebuilt\windows-x86_64'
    $buildTools = Join-Path $env:ANDROID_HOME 'build-tools\34.0.0'
    $androidJar = Join-Path $env:ANDROID_HOME 'platforms\android-34\android.jar'
    $libclangDir = Join-Path $tvboxCacheRoot 'quickjs-build\libclang-18.1.1\clang\native'
    $ffmpegRoot = Join-Path $tvboxDataRoot 'ffmpeg-sdk'
    $pythonRoot = Join-Path $tvboxDataRoot 'python-sdk'
    $pythonStdlibZip = Join-Path $pythonRoot 'home\python311.zip'
    $javaExe = Join-Path $env:JAVA_HOME 'bin\java.exe'
    $keytoolExe = Join-Path $env:JAVA_HOME 'bin\keytool.exe'
    $manifestPath = Join-Path $repoRoot 'rust\Cargo.toml'
    $androidManifest = Join-Path $repoRoot 'rust\tvbox-app\android\AndroidManifest.xml'
    $androidResDir = Join-Path $repoRoot 'rust\tvbox-app\android\res'

    foreach ($requiredFile in @(
            $cargo,
            $env:TVBOX_RUSTC,
            (Join-Path $ndk 'bin\clang.exe'),
            (Join-Path $ndk 'bin\llvm-ar.exe'),
            (Join-Path $buildTools 'aapt2.exe'),
            (Join-Path $buildTools 'zipalign.exe'),
            (Join-Path $buildTools 'lib\apksigner.jar'),
            $androidJar,
            $javaExe,
            $keytoolExe,
            (Join-Path $libclangDir 'libclang.dll'),
            $pythonStdlibZip,
            $env:TVBOX_KEYSTORE,
            $manifestPath,
            $androidManifest)) {
        if (-not (Test-Path -LiteralPath $requiredFile -PathType Leaf)) {
            throw "Missing required offline build input: $requiredFile"
        }
    }

    $certificate = & $keytoolExe -list -v `
        -keystore $env:TVBOX_KEYSTORE -storepass android -alias androiddebugkey 2>&1
    if ($LASTEXITCODE -ne 0 -or ($certificate -join "`n") -notmatch
            '7C:05:DE:51:7B:C5:1E:22:F7:82:B2:36:97:04:C7:4D:45:9A:A1:5D:4E:00:74:F1:F2:C3:49:1C:C7:6D:6B:BC') {
        throw 'The signing certificate does not match the historical TVBox certificate.'
    }

    New-Item -ItemType Directory -Force $artifactRoot | Out-Null
    Write-Host "Build workspace $($context.RunRoot)"
    Write-Host "Final artifacts $artifactRoot"

    $logPath = Join-Path $artifactRoot 'build.log'
    "TVBox 0.3.21 pure-Rust build $($context.RunId)" | Set-Content -LiteralPath $logPath -Encoding UTF8

    & $cargo fmt --all --manifest-path $manifestPath -- --check 2>&1 |
        Tee-Object -FilePath $logPath -Append
    Assert-Exit 'cargo fmt --check'

    if (-not $SkipTests) {
        & $cargo test --offline --locked --workspace --manifest-path $manifestPath 2>&1 |
            Tee-Object -FilePath (Join-Path $artifactRoot 'rust-tests.log')
        Assert-Exit 'cargo test --workspace'
    }

    $compiledRes = Join-Path $context.RunRoot 'res.zip'
    $baseApk = Join-Path $context.RunRoot 'base.apk'
    & (Join-Path $buildTools 'aapt2.exe') compile --dir $androidResDir -o $compiledRes 2>&1 |
        Tee-Object -FilePath $logPath -Append
    Assert-Exit 'aapt2 compile'

    & (Join-Path $buildTools 'aapt2.exe') link -o $baseApk `
        --manifest $androidManifest -I $androidJar $compiledRes 2>&1 |
        Tee-Object -FilePath $logPath -Append
    Assert-Exit 'aapt2 link'

    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $ndkPosix = $ndk.Replace('\', '/')
    $clangExe = "$ndkPosix/bin/clang.exe"
    $arExe = "$ndkPosix/bin/llvm-ar.exe"
    $sysroot = "$ndkPosix/sysroot"
    $clangBuiltinInc = "$ndkPosix/lib/clang/17/include"

    $abiSpecs = @{
        'armeabi-v7a' = @{
            Target = 'armv7-linux-androideabi'
            EnvSuffix = 'armv7_linux_androideabi'
            ClangTarget = 'armv7a-linux-androideabi29'
            Variant = 'arm32'
            # armv7a Android API 29 already guarantees NEON.  Passing
            # `-C target-feature=+neon` emits an unstable rustc warning and
            # may become a hard error on a future stable toolchain.
            ExtraRustFlags = ''
        }
        'arm64-v8a' = @{
            Target = 'aarch64-linux-android'
            EnvSuffix = 'aarch64_linux_android'
            ClangTarget = 'aarch64-linux-android29'
            Variant = 'arm64'
            ExtraRustFlags = ''
        }
    }

    foreach ($abi in $Abis) {
        $spec = $abiSpecs[$abi]
        $ffmpegAbi = (Join-Path $ffmpegRoot $abi).Replace('\', '/')
        $ffmpegBindings = "$ffmpegAbi/bindings.rs"
        $ffmpegLibDir = "$ffmpegAbi/lib"
        $pythonLibsDir = Join-Path $pythonRoot "jniLibs\$abi"
        if (-not (Test-Path -LiteralPath $ffmpegBindings -PathType Leaf)) {
            throw "Missing FFmpeg bindings for $abi : $ffmpegBindings"
        }
        if (-not (Test-Path -LiteralPath (Join-Path $pythonLibsDir 'libtvbox_python_worker.so') -PathType Leaf)) {
            throw "Missing Python worker binary for $abi : $pythonLibsDir"
        }

        $abiEnv = @{
            LIBCLANG_PATH = $libclangDir.Replace('\', '/')
            TVBOX_FFMPEG_BINDINGS = $ffmpegBindings
            "CC_$($spec.EnvSuffix)" = $clangExe
            "AR_$($spec.EnvSuffix)" = $arExe
            "CFLAGS_$($spec.EnvSuffix)" = "--target=$($spec.ClangTarget) --sysroot=$sysroot"
            "BINDGEN_EXTRA_CLANG_ARGS_$($spec.EnvSuffix)" = "--target=$($spec.ClangTarget) --sysroot=$sysroot -isystem $clangBuiltinInc"
            RUSTFLAGS = ("-C linker=$clangExe -C link-arg=--target=$($spec.ClangTarget) -C link-arg=--sysroot=$sysroot -C link-arg=-Wl,-z,max-page-size=16384 -C link-arg=-Wl,--wrap=avio_find_protocol_name $($spec.ExtraRustFlags) -L native=$ffmpegLibDir -l static=avformat -l static=avcodec -l static=swresample -l static=swscale -l static=avutil -l static=xml2 -l z -l mediandk -l aaudio -l android -l log -l EGL -l GLESv3").Trim()
        }
        $savedAbiEnv = @{}
        try {
            foreach ($k in $abiEnv.Keys) {
                $savedAbiEnv[$k] = [Environment]::GetEnvironmentVariable($k, 'Process')
                [Environment]::SetEnvironmentVariable($k, $abiEnv[$k], 'Process')
            }
            Write-Host "Building pure-Rust libtvbox_app.so for $abi ($($spec.Target))..."
            & $cargo rustc --offline --locked --release --lib -p tvbox-app --crate-type cdylib `
                --target $spec.Target --manifest-path $manifestPath 2>&1 |
                Tee-Object -FilePath $logPath -Append
            Assert-Exit "cargo rustc ($abi)"
        } finally {
            foreach ($k in $savedAbiEnv.Keys) {
                if ($null -eq $savedAbiEnv[$k]) {
                    Remove-Item -LiteralPath "Env:\$k" -ErrorAction SilentlyContinue
                } else {
                    [Environment]::SetEnvironmentVariable($k, $savedAbiEnv[$k], 'Process')
                }
            }
        }

        $appSo = Join-Path $env:CARGO_TARGET_DIR "$($spec.Target)\release\libtvbox_app.so"
        if (-not (Test-Path -LiteralPath $appSo -PathType Leaf)) {
            throw "Built shared library missing: $appSo"
        }

        $unsignedApk = Join-Path $context.RunRoot "$abi-unsigned.apk"
        $alignedApk = Join-Path $context.RunRoot "$abi-aligned.apk"
        $finalApk = Join-Path $artifactRoot "TVBox_v0.3.21_$($spec.Variant).apk"
        Copy-Item -LiteralPath $baseApk -Destination $unsignedApk -Force

        $zip = [IO.Compression.ZipFile]::Open($unsignedApk, [IO.Compression.ZipArchiveMode]::Update)
        try {
            [IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
                $zip, $appSo, "lib/$abi/libtvbox_app.so",
                [IO.Compression.CompressionLevel]::Optimal) | Out-Null

            foreach ($so in Get-ChildItem -LiteralPath $pythonLibsDir -Filter '*.so' -File) {
                [IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
                    $zip, $so.FullName, "lib/$abi/$($so.Name)",
                    [IO.Compression.CompressionLevel]::Optimal) | Out-Null
            }

            [IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
                $zip, $pythonStdlibZip, 'assets/python-sdk/python311.zip',
                [IO.Compression.CompressionLevel]::NoCompression) | Out-Null
        } finally {
            $zip.Dispose()
        }

        & (Join-Path $buildTools 'zipalign.exe') -f -p 4 $unsignedApk $alignedApk 2>&1 |
            Tee-Object -FilePath $logPath -Append
        Assert-Exit "zipalign ($abi)"

        & $javaExe -jar (Join-Path $buildTools 'lib\apksigner.jar') sign `
            --ks $env:TVBOX_KEYSTORE --ks-key-alias androiddebugkey `
            --ks-pass pass:android --key-pass pass:android `
            --out $finalApk $alignedApk 2>&1 |
            Tee-Object -FilePath $logPath -Append
        Assert-Exit "apksigner ($abi)"
        Write-Host "Packaged $finalApk"
    }

    $checksums = @(Get-ChildItem -LiteralPath $artifactRoot -Filter '*.apk' -File | Sort-Object Name | ForEach-Object {
        (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant() + "  $($_.Name)"
    })
    if ($checksums.Count) {
        $checksums | Set-Content -LiteralPath (Join-Path $artifactRoot 'SHA256SUMS.txt') -Encoding ASCII
    }
    $exitCode = 0
} catch {
    Write-Warning $_
    $exitCode = 1
} finally {
    try {
        Close-TvboxBuildEnvironment $context
        Write-Host 'TVBox run intermediates removed; offline dependencies retained.'
    } catch {
        Write-Warning "Cache cleanup failed. $_"
        $exitCode = 1
    }
}
exit $exitCode
