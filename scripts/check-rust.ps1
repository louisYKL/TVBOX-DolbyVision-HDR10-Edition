param(
    [ValidateSet('host', 'armeabi-v7a', 'arm64-v8a')]
    [string[]]$Targets = @('host', 'armeabi-v7a', 'arm64-v8a'),
    [switch]$Tests,
    [switch]$Format
)
$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
. (Join-Path $repoRoot 'scripts\local-build-environment.ps1')
$context = New-TvboxBuildEnvironment 'build'
$exitCode = 1
try {
    $cargo = Join-Path $tvboxToolsRoot 'rustup\toolchains\stable-x86_64-pc-windows-gnu\bin\cargo.exe'
    $manifest = Join-Path $repoRoot 'rust\Cargo.toml'
    $stamp = (Get-Date -Format 'yyyyMMdd-HHmmss') + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 8)
    if ($Format) {
        & $cargo fmt --manifest-path $manifest --all
        if ($LASTEXITCODE -ne 0) { throw 'Rust formatting failed' }
    }
    foreach ($target in $Targets) {
        $log = Join-Path $tvboxCacheRoot "rust-parity-$target-$stamp.log"
        Write-Host "LOG: $log"
        [System.IO.File]::WriteAllText($log, "Rust parity check: $target`n")
        $saved = @{}
        try {
            if ($target -eq 'host') {
                if ($Tests) {
                    & $cargo test --offline --locked --manifest-path $manifest --workspace --quiet 2>&1 |
                        Tee-Object -FilePath $log -Append
                } else {
                    & $cargo check --offline --locked --manifest-path $manifest --workspace --quiet 2>&1 |
                        Tee-Object -FilePath $log -Append
                }
            } else {
                $ndk = (Join-Path $tvboxToolsRoot 'android-sdk\ndk\26.3.11579264\toolchains\llvm\prebuilt\windows-x86_64').Replace('\', '/')
                $arm32 = $target -eq 'armeabi-v7a'
                $rustTarget = if ($arm32) { 'armv7-linux-androideabi' } else { 'aarch64-linux-android' }
                $suffix = $rustTarget.Replace('-', '_')
                $clangTarget = if ($arm32) { 'armv7a-linux-androideabi29' } else { 'aarch64-linux-android29' }
                $ffmpeg = (Join-Path $tvboxDataRoot "ffmpeg-sdk\$target").Replace('\', '/')
                $envs = @{
                    LIBCLANG_PATH = (Join-Path $tvboxCacheRoot 'quickjs-build\libclang-18.1.1\clang\native').Replace('\', '/')
                    TVBOX_FFMPEG_BINDINGS = "$ffmpeg/bindings.rs"
                    "CC_$suffix" = "$ndk/bin/clang.exe"
                    "AR_$suffix" = "$ndk/bin/llvm-ar.exe"
                    "CFLAGS_$suffix" = "--target=$clangTarget --sysroot=$ndk/sysroot"
                    "BINDGEN_EXTRA_CLANG_ARGS_$suffix" = "--target=$clangTarget --sysroot=$ndk/sysroot -isystem $ndk/lib/clang/17/include"
                    RUSTFLAGS = "-C linker=$ndk/bin/clang.exe -C link-arg=--target=$clangTarget -C link-arg=--sysroot=$ndk/sysroot"
                }
                foreach ($name in $envs.Keys) {
                    $saved[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
                    [Environment]::SetEnvironmentVariable($name, $envs[$name], 'Process')
                }
                & $cargo check --offline --locked --release --manifest-path $manifest -p tvbox-app --target $rustTarget --quiet 2>&1 |
                    Tee-Object -FilePath $log -Append
            }
            if ($LASTEXITCODE -ne 0) { throw "Rust parity check failed for $target" }
            [System.IO.File]::AppendAllText($log, "PASS: $target`n")
            Write-Host "PASS: $target"
        } finally {
            foreach ($name in $saved.Keys) {
                [Environment]::SetEnvironmentVariable($name, $saved[$name], 'Process')
            }
        }
    }
    $exitCode = 0
} catch {
    Write-Warning $_
} finally {
    Close-TvboxBuildEnvironment $context
}
exit $exitCode
