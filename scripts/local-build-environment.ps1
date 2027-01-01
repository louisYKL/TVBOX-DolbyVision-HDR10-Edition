$ErrorActionPreference = 'Stop'
$tvboxToolsRoot = 'E:\tools'
$tvboxCacheRoot = Join-Path $tvboxToolsRoot 'toolscache\tvbox'
$tvboxDataRoot = Join-Path $tvboxToolsRoot 'tvbox'

function Assert-TvboxChildPath([string]$Path, [string]$Parent) {
    $resolvedPath = [IO.Path]::GetFullPath($Path)
    $resolvedParent = [IO.Path]::GetFullPath($Parent).TrimEnd('\') + '\'
    if (-not $resolvedPath.StartsWith($resolvedParent, [StringComparison]::OrdinalIgnoreCase)) {
        throw "Path must be inside $resolvedParent : $resolvedPath"
    }
}

function Remove-TvboxCache([string]$Path) {
    Assert-TvboxChildPath $Path $tvboxCacheRoot
    if (-not (Test-Path -LiteralPath $Path)) { return }
    for ($attempt = 0; $attempt -lt 3; $attempt++) {
        try {
            if (-not (Test-Path -LiteralPath $Path)) { return }
            $directories = @((Get-Item -LiteralPath $Path -Force)) +
                @(Get-ChildItem -LiteralPath $Path -Directory -Recurse -Force)
            if ($directories | Where-Object { $_.Attributes -band [IO.FileAttributes]::ReparsePoint }) {
                throw "Refusing to clean a cache containing directory links: $Path"
            }
            Get-ChildItem -LiteralPath $Path -Recurse -File -Force | Where-Object {
                $_.Attributes -band [IO.FileAttributes]::ReadOnly
            } | ForEach-Object {
                $_.Attributes = $_.Attributes -band (-bnot [IO.FileAttributes]::ReadOnly)
            }
            [IO.Directory]::Delete($Path, $true)
            return
        } catch {
            if ($attempt -eq 2) { throw }
            Start-Sleep -Milliseconds 500
        }
    }
}

function New-TvboxBuildEnvironment([ValidateSet('build', 'setup')][string]$Kind) {
    New-Item -ItemType Directory -Force $tvboxDataRoot, $tvboxCacheRoot | Out-Null
    $buildLock = [IO.File]::Open((Join-Path $tvboxDataRoot 'build.lock'),
        [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
    $runId = (Get-Date -Format 'yyyyMMdd-HHmmss') + '-' + [guid]::NewGuid().ToString('N')
    $runRoot = Join-Path $tvboxCacheRoot "$Kind-$($runId.Substring($runId.Length - 16))"
    $rustBin = Join-Path $tvboxToolsRoot 'rustup\toolchains\stable-x86_64-pc-windows-gnu\bin'
    $mingwBin = Join-Path $tvboxToolsRoot 'mingw64\bin'
    $cargoTargetDir = Join-Path $tvboxCacheRoot 'rust-android-target'
    $userHome = Join-Path $runRoot 'user-home'
    $tempRoot = Join-Path $runRoot 'temp'
    $systemRoot = [Environment]::GetFolderPath('System')
    $environment = @{
        JAVA_HOME = Join-Path $tvboxToolsRoot 'jdk-11'
        ANDROID_HOME = Join-Path $tvboxToolsRoot 'android-sdk'
        ANDROID_SDK_ROOT = Join-Path $tvboxToolsRoot 'android-sdk'
        ANDROID_USER_HOME = Join-Path $runRoot 'android-user-home'
        # Keep AVD metadata, emulator snapshots, crash data and netsim state
        # beside the existing E-drive cache when this environment is reused by
        # a local emulator smoke run.
        ANDROID_EMULATOR_HOME = Join-Path $tvboxCacheRoot 'emulator'
        ANDROID_AVD_HOME = Join-Path $tvboxCacheRoot 'emulator\avd'
        ANDROID_SDK_HOME = $null
        HOME = $userHome
        USERPROFILE = $userHome
        TMPDIR = $tempRoot
        CARGO_HOME = Join-Path $tvboxToolsRoot 'cargo'
        CARGO_TARGET_DIR = $cargoTargetDir
        CARGO_NET_OFFLINE = 'true'
        RUSTUP_HOME = Join-Path $tvboxToolsRoot 'rustup'
        RUSTUP_AUTO_INSTALL = '0'
        TVBOX_RUSTC = Join-Path $rustBin 'rustc.exe'
        PATH = "$rustBin;$mingwBin;$systemRoot"
        APPDATA = Join-Path $runRoot 'appdata'
        LOCALAPPDATA = Join-Path $runRoot 'localappdata'
        XDG_CACHE_HOME = Join-Path $runRoot 'xdg-cache'
        XDG_CONFIG_HOME = Join-Path $runRoot 'xdg-config'
        XDG_DATA_HOME = Join-Path $runRoot 'xdg-data'
        TEMP = $tempRoot
        TMP = $tempRoot
        JAVA_TOOL_OPTIONS = "-Duser.home=$userHome -Djava.io.tmpdir=$tempRoot -Dfile.encoding=UTF-8"
        TVBOX_KEYSTORE = Join-Path $tvboxDataRoot 'signing\debug.keystore'
    }
    $previousEnvironment = @{}
    try {
        New-Item -ItemType Directory -Force $runRoot, $tempRoot, $userHome, $cargoTargetDir,
            $environment.ANDROID_USER_HOME, $environment.ANDROID_EMULATOR_HOME,
            $environment.ANDROID_AVD_HOME, $environment.APPDATA, $environment.LOCALAPPDATA,
            $environment.XDG_CACHE_HOME, $environment.XDG_CONFIG_HOME, $environment.XDG_DATA_HOME | Out-Null
        foreach ($name in $environment.Keys) {
            $previousEnvironment[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
            if ($null -eq $environment[$name]) {
                Remove-Item -LiteralPath "Env:\$name" -ErrorAction SilentlyContinue
            } else {
                [Environment]::SetEnvironmentVariable($name, $environment[$name], 'Process')
            }
        }
    } catch {
        foreach ($name in $previousEnvironment.Keys) {
            if ($null -eq $previousEnvironment[$name]) {
                Remove-Item -LiteralPath "Env:\$name" -ErrorAction SilentlyContinue
            } else {
                [Environment]::SetEnvironmentVariable($name, $previousEnvironment[$name], 'Process')
            }
        }
        $buildLock.Dispose()
        Remove-TvboxCache $runRoot
        throw
    }
    return [pscustomobject]@{
        Kind = $Kind
        RunId = $runId
        RunRoot = $runRoot
        PreviousEnvironment = $previousEnvironment
        Lock = $buildLock
    }
}

function Close-TvboxBuildEnvironment($Context) {
    try {
        # Shared dependencies and Cargo target cache under E:\tools\toolscache\tvbox are retained.
        Remove-TvboxCache $Context.RunRoot
    } finally {
        try {
            foreach ($name in $Context.PreviousEnvironment.Keys) {
                if ($null -eq $Context.PreviousEnvironment[$name]) {
                    Remove-Item -LiteralPath "Env:\$name" -ErrorAction SilentlyContinue
                } else {
                    [Environment]::SetEnvironmentVariable($name, $Context.PreviousEnvironment[$name], 'Process')
                }
            }
        } finally {
            $Context.Lock.Dispose()
        }
    }
}
