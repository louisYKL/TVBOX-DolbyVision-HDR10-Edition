param([Parameter(Mandatory)][string]$RunId)
$ErrorActionPreference = 'Stop'
if ($RunId -notmatch '^\d{8}-\d{6}-[a-f0-9]{32}$') { throw 'Specify an existing local build ID.' }
. (Join-Path $PSScriptRoot 'local-build-environment.ps1')
$root = Join-Path $tvboxDataRoot "artifacts\$RunId"
$packages = @(Get-ChildItem -LiteralPath $root -Filter '*.apk' -File)
if ($packages.Count -ne 2) { throw 'Expected exactly two release APKs.' }
$checksumPath = Join-Path $root 'SHA256SUMS.txt'
if (-not (Test-Path -LiteralPath $checksumPath -PathType Leaf)) {
    throw 'Missing SHA256SUMS.txt.'
}
$checksums = @(Get-Content -LiteralPath $checksumPath | Where-Object { $_.Trim().Length -gt 0 })
if ($checksums.Count -ne 2) { throw 'SHA256SUMS.txt must contain exactly two APK entries.' }
Add-Type -AssemblyName System.IO.Compression.FileSystem

function Test-TvboxNativeElf([string]$Library, [string]$Abi, [string]$Report) {
    $readelf = Join-Path $env:ANDROID_HOME 'ndk\26.3.11579264\toolchains\llvm\prebuilt\windows-x86_64\bin\llvm-readelf.exe'
    $elf = & $readelf --file-header --program-headers --dynamic --dyn-syms --wide $Library
    if ($LASTEXITCODE -ne 0) { throw "Cannot inspect native ELF for $Abi" }
    $elf | Set-Content -LiteralPath $Report -Encoding UTF8
    $class, $machine = switch ($Abi) {
        'armeabi-v7a' { 'ELF32', 'ARM' }
        'arm64-v8a'   { 'ELF64', 'AArch64' }
        default { throw "Unsupported ABI $Abi" }
    }
    if (!($elf -cmatch "^\s*Class:\s+$class\s*$") -or !($elf -cmatch "^\s*Machine:\s+$machine\s*$")) {
        throw "Unexpected native ELF architecture for $Abi"
    }
    $loads = @($elf -cmatch '^\s*LOAD\s+')
    if (!$loads.Count -or ($loads -notmatch '\s0x4000\s*$')) {
        throw "Expected 16 KiB LOAD alignment for $Abi"
    }
    if (!($elf -cmatch '\sFUNC\s+GLOBAL\s+DEFAULT\s+\d+\s+ANativeActivity_onCreate\s*$')) {
        throw "Missing Rust NativeActivity entry for $Abi"
    }
    if (!($elf -cmatch '\sFUNC\s+GLOBAL\s+DEFAULT\s+\d+\s+__wrap_avio_find_protocol_name\s*$')) {
        throw "Missing FFmpeg protocol wrapper export for $Abi"
    }
    [pscustomobject]@{
        Class = $class
        Machine = $machine
        LoadSegments = $loads.Count
        Alignment = '0x4000'
        NativeActivityEntry = $true
        FfmpegProtocolWrapper = $true
    }
}

$context = New-TvboxBuildEnvironment 'build'
try {
    $tools = Join-Path $env:ANDROID_HOME 'build-tools\34.0.0'
    $expected = @{'arm32' = 'armeabi-v7a'; 'arm64' = 'arm64-v8a'}
    $verified = foreach ($apk in ($packages | Sort-Object Name)) {
        if ($apk.Name -notmatch '^TVBox_v0\.3\.22_(arm32|arm64)\.apk$') { throw "Unexpected APK name: $($apk.Name)" }
        $variant = $Matches[1]
        $abi = $expected[$variant]
        if (!$abi) { throw "Duplicate ABI: $variant" }
        $expected.Remove($variant)
        $prefix = Join-Path $root $variant
        $hash = (Get-FileHash $apk.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        $relative = $apk.FullName.Substring($root.Length + 1).Replace('\', '/')
        if ($checksums -notcontains "$hash  $relative") { throw "Hash mismatch: $variant" }
        $badge = & "$tools\aapt2.exe" dump badging $apk.FullName
        if ($LASTEXITCODE -ne 0) { throw 'Badging failed.' }
        $badge | Set-Content -LiteralPath "$prefix.badging.txt" -Encoding UTF8
        $badgeText = $badge -join "`n"
        if ($badgeText -notmatch "package: name='com\.github\.tvbox\.osc' versionCode='30023' versionName='0\.3\.23'" `
                -or $badge -notcontains "sdkVersion:'29'" `
                -or $badgeText -notmatch "launchable-activity: name='android\.app\.NativeActivity'") {
            throw "Wrong manifest for pure-Rust NativeActivity: $variant"
        }
        $xml = & "$tools\aapt2.exe" dump xmltree --file AndroidManifest.xml $apk.FullName
        if ($LASTEXITCODE -ne 0 -or ($xml -join "`n") -notmatch 'android:hasCode\(0x0101000c\)=false') {
            throw "APK manifest must disable DEX code for pure Rust: $variant"
        }
        & "$tools\zipalign.exe" -c -p 4 $apk.FullName | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "ZIP alignment check failed: $variant" }
        & "$tools\aapt2.exe" dump resources $apk.FullName | Set-Content -LiteralPath "$prefix.resources.txt" -Encoding UTF8
        if ($LASTEXITCODE -ne 0 -or !(Select-String -LiteralPath "$prefix.resources.txt" -Pattern 'string/app_name' -Quiet)) {
            throw 'Resource table check failed.'
        }
        $signature = & "$env:JAVA_HOME\bin\java.exe" -jar "$tools\lib\apksigner.jar" verify --verbose --print-certs $apk.FullName
        if ($LASTEXITCODE -ne 0 -or !($signature -match '^Signer #1 certificate SHA-256 digest: 7c05de517bc51e22f782b2369704c74d459aa15d4e0074f1f2c3491cc76d6bbc$')) {
            throw "Signature mismatch: $variant"
        }
        $signature | Set-Content -LiteralPath "$prefix.signature.txt" -Encoding UTF8

        $zip = [IO.Compression.ZipFile]::OpenRead($apk.FullName)
        try {
            $names = $zip.Entries.FullName
            $dex = @($names -match '^classes\d*\.dex$')
            if ($dex.Count -ne 0) {
                throw "Pure-Rust APK must contain 0 DEX files, found $($dex.Count): $variant"
            }
            $libraries = @($names -match '^lib/[^/]+/[^/]+\.so$')
            if ($libraries -notcontains "lib/$abi/libtvbox_app.so" `
                    -or $libraries -notcontains "lib/$abi/libtvbox_python_worker.so" `
                    -or $libraries -notcontains "lib/$abi/libpython3.11.so" `
                    -or ($libraries -notmatch "^lib/$abi/") `
                    -or $names -notcontains 'assets/python-sdk/python311.zip' `
                    -or $names -notcontains 'resources.arsc' `
                    -or $names -notcontains 'AndroidManifest.xml') {
                throw "Unexpected APK contents: $variant"
            }
            $libraries | Set-Content -LiteralPath "$prefix.libraries.txt" -Encoding UTF8
            $appLibEntry = $zip.GetEntry("lib/$abi/libtvbox_app.so")
            $extractedLib = Join-Path $context.RunRoot "$variant-libtvbox_app.so"
            [IO.Compression.ZipFileExtensions]::ExtractToFile($appLibEntry, $extractedLib)
            $elfInfo = Test-TvboxNativeElf $extractedLib $abi "$prefix.elf.txt"
        } finally {
            $zip.Dispose()
        }
        [pscustomobject]@{
            Package = $apk.Name
            ABI = $abi
            Bytes = $apk.Length
            SHA256 = $hash
            Libraries = $libraries.Count
            Dex = $dex.Count
            PureRust = ($dex.Count -eq 0)
            NativeElf = $elfInfo
        }
    }
    $verified | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $root 'verification.json') -Encoding UTF8
    $verified | Format-List
} finally {
    Close-TvboxBuildEnvironment $context
}
