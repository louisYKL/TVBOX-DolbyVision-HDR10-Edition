# Local Build Environment

Windows tools, downloads and generated files use `E:\tools`. All build caches and intermediate files use `E:\tools\toolscache\tvbox`.

`E:\tvbox\TVBoxOS-main` is the single TVBox source checkout. Java32 and Java64 share this checkout and its player code.

## Tool and output paths

| Content | Path |
| --- | --- |
| JDK 11 | `E:\tools\jdk-11` |
| JDK 17, needed when installing SDK packages | `E:\tools\jdk-17` |
| Android SDK, NDK and CMake | `E:\tools\android-sdk` |
| Gradle 7.3.3 installation | `E:\tools\gradle-7.3.3` |
| Existing signing material | `E:\tools\tvbox\signing\debug.keystore` |
| Gradle dependency cache | `E:\tools\toolscache\tvbox\gradle-home` |
| Per-run build, native staging, project cache, Android preferences and temporary files | `E:\tools\toolscache\tvbox\build-<run>` |
| Setup downloads and extraction | `E:\tools\toolscache\tvbox\setup-<run>` |
| Final APKs, SHA-256, build log and verification reports | `E:\tools\tvbox\artifacts\<run>` |

## Setup and build

```powershell
.\setup-local-runtime.ps1
.\build-local.ps1
```

Setup reuses installed tools and downloads missing components inside its cache directory. It removes installation archives and temporary files on exit. Keep the existing signing file at the path above. Builds check its historical certificate fingerprint before invoking Gradle.

The default build produces Java32 (`armeabi-v7a`) and Java64 (`arm64-v8a`) release APKs together. Select one task when needed.

```powershell
.\build-local.ps1 -Tasks ':app:assembleNormalRelease'
.\build-local.ps1 -Tasks ':app:assembleJava64Release'
.\build-local.ps1 -Tasks ':player:testReleaseUnitTest'
```

Each build preserves its final outputs and reports, stops its Gradle processes, and deletes its dependency cache, project cache, native staging and intermediate files, including after failure. Subsequent builds download dependencies again. Installed tools, signing material and final artifacts stay outside the cache directory. TVBox setup and builds are serialized to keep cleanup from racing another build.

The wrapper sets process-local Android, Java, Python and temporary directories and restores the caller's environment on exit. It clears `ANDROID_SDK_HOME` during the build to avoid conflicting with `ANDROID_USER_HOME`. The optional Python module reads `TVBOX_BUILD_PYTHON`, defaulting to `E:\tools\python312\python.exe` on Windows.

Use `build-local.ps1` on Windows for automatic cleanup. The Gradle configuration also redirects module build directories and native staging into the selected workspace. Linux CI retains its runner-local paths and debug-signing workflow.
