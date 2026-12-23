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
    $gradleUserHome = Join-Path $tvboxCacheRoot 'gradle-home'
    $javaUserHome = Join-Path $runRoot 'user-home'
    $tempRoot = Join-Path $runRoot 'temp'
    $environment = @{
        JAVA_HOME = Join-Path $tvboxToolsRoot 'jdk-11'
        GRADLE_USER_HOME = $gradleUserHome
        ANDROID_HOME = Join-Path $tvboxToolsRoot 'android-sdk'
        ANDROID_SDK_ROOT = Join-Path $tvboxToolsRoot 'android-sdk'
        ANDROID_USER_HOME = Join-Path $runRoot 'android-user-home'
        ANDROID_SDK_HOME = $null
        USERPROFILE = $javaUserHome
        APPDATA = Join-Path $runRoot 'appdata'
        LOCALAPPDATA = Join-Path $runRoot 'localappdata'
        TEMP = $tempRoot
        TMP = $tempRoot
        JAVA_TOOL_OPTIONS = "$env:JAVA_TOOL_OPTIONS -Duser.home=$javaUserHome -Djava.io.tmpdir=$tempRoot -Dfile.encoding=UTF-8".Trim()
        PIP_CACHE_DIR = Join-Path $runRoot 'pip-cache'
        PYTHONPYCACHEPREFIX = Join-Path $runRoot 'pycache'
        PYTHONUSERBASE = Join-Path $runRoot 'python-user'
        TVBOX_BUILD_ROOT = Join-Path $runRoot 'build'
        TVBOX_KEYSTORE = Join-Path $tvboxDataRoot 'signing\debug.keystore'
    }
    $previousEnvironment = @{}
    try {
        New-Item -ItemType Directory -Force $runRoot, $tempRoot, $javaUserHome,
            $environment.ANDROID_USER_HOME, $environment.APPDATA, $environment.LOCALAPPDATA | Out-Null
        New-Item -ItemType Directory -Force (Join-Path $javaUserHome '.android') | Out-Null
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
        GradleUserHome = $gradleUserHome
        BuildRoot = $environment.TVBOX_BUILD_ROOT
        PreviousEnvironment = $previousEnvironment
        Lock = $buildLock
    }
}

function Close-TvboxBuildEnvironment($Context) {
    try {
        if ($Context.Kind -eq 'build') { Remove-TvboxCache $Context.GradleUserHome }
    } finally {
        try {
            Remove-TvboxCache $Context.RunRoot
        } finally {
            foreach ($name in $Context.PreviousEnvironment.Keys) {
                if ($null -eq $Context.PreviousEnvironment[$name]) {
                    Remove-Item -LiteralPath "Env:\$name" -ErrorAction SilentlyContinue
                } else {
                    [Environment]::SetEnvironmentVariable($name, $Context.PreviousEnvironment[$name], 'Process')
                }
            }
            $Context.Lock.Dispose()
        }
    }
}
