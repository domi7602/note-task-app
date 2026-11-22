param(
    [switch]$Release,
    [switch]$SkipRust,
    [string[]]$Abi = @("arm64-v8a", "x86_64"),
    [switch]$Bundle
)

$ErrorActionPreference = "Stop"

$abiToRustTarget = @{
    "arm64-v8a"   = "aarch64-linux-android"
    "x86_64"      = "x86_64-linux-android"
    "armeabi-v7a" = "armv7-linux-androideabi"
    "x86"         = "i686-linux-android"
}

$selectedAbis = @()
foreach ($entry in $Abi) {
    foreach ($part in ($entry -split ",")) {
        $trimmed = $part.Trim()
        if ($trimmed) {
            if (-not $abiToRustTarget.ContainsKey($trimmed)) {
                throw "Unsupported ABI '$trimmed'. Supported values: $($abiToRustTarget.Keys -join ', ')"
            }
            if ($selectedAbis -notcontains $trimmed) {
                $selectedAbis += $trimmed
            }
        }
    }
}
if ($selectedAbis.Count -eq 0) {
    throw "No target ABI specified."
}

function Resolve-SdkDir {
    if ($env:ANDROID_HOME -and (Test-Path $env:ANDROID_HOME)) {
        return $env:ANDROID_HOME
    }
    if ($env:ANDROID_SDK_ROOT -and (Test-Path $env:ANDROID_SDK_ROOT)) {
        return $env:ANDROID_SDK_ROOT
    }
    $localProps = Join-Path $PSScriptRoot "local.properties"
    if (Test-Path $localProps) {
        foreach ($line in Get-Content $localProps) {
            if ($line -match '^\s*sdk\.dir\s*=\s*(.+)$') {
                $raw = $Matches[1].Trim()
                $unescaped = $raw -replace '\\\\', '\' -replace '\\:', ':'
                if (Test-Path $unescaped) {
                    return $unescaped
                }
            }
        }
    }
    $defaultSdk = Join-Path $env:LOCALAPPDATA "Android\Sdk"
    if (Test-Path $defaultSdk) {
        return $defaultSdk
    }
    throw "Android SDK not found. Set ANDROID_HOME or ANDROID_SDK_ROOT, or configure local.properties."
}

function Resolve-NdkDir([string]$sdkDir) {
    if ($env:ANDROID_NDK_HOME -and (Test-Path $env:ANDROID_NDK_HOME)) {
        return $env:ANDROID_NDK_HOME
    }
    if ($env:ANDROID_NDK_ROOT -and (Test-Path $env:ANDROID_NDK_ROOT)) {
        return $env:ANDROID_NDK_ROOT
    }
    $preferred = Join-Path $sdkDir "ndk\29.0.14206865"
    if (Test-Path $preferred) {
        return $preferred
    }
    $ndkParent = Join-Path $sdkDir "ndk"
    if (Test-Path $ndkParent) {
        $latest = Get-ChildItem -Path $ndkParent -Directory | Sort-Object Name -Descending | Select-Object -First 1
        if ($latest) {
            return $latest.FullName
        }
    }
    throw "Android NDK not found under '$sdkDir\ndk'. Set ANDROID_NDK_HOME."
}

$sdkDir = Resolve-SdkDir
$androidJar = Join-Path $sdkDir "platforms\android-35\android.jar"
if (-not (Test-Path $androidJar)) {
    throw "Android platform 35 (android.jar) not found at '$androidJar'. Install Android SDK Platform 35."
}

$gradlew = Join-Path $PSScriptRoot "gradlew.bat"
if (-not (Test-Path $gradlew)) {
    throw "Gradle wrapper not found at '$gradlew'."
}

$ndkDir = Resolve-NdkDir $sdkDir
$env:ANDROID_HOME = $sdkDir
$env:ANDROID_SDK_ROOT = $sdkDir
$env:ANDROID_NDK_HOME = $ndkDir
$env:ANDROID_JAR = $androidJar

$cargoBin = Join-Path $env:USERPROFILE ".cargo\bin"
if (Test-Path $cargoBin) {
    $env:PATH = "$cargoBin;$env:PATH"
}

if (-not $SkipRust) {
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        throw "'cargo' not found in PATH. Install Rust via rustup first."
    }
    if (-not (Get-Command rustup -ErrorAction SilentlyContinue)) {
        throw "'rustup' not found in PATH. Install Rust via rustup first."
    }

    & cargo ndk --version *> $null
    if ($LASTEXITCODE -ne 0) {
        throw "'cargo-ndk' is not installed or failed. Install with: cargo install cargo-ndk"
    }

    $installedTargets = (& rustup target list --installed) | ForEach-Object { $_.Trim() }
    foreach ($abiName in $selectedAbis) {
        $target = $abiToRustTarget[$abiName]
        if ($installedTargets -notcontains $target) {
            throw "Missing Rust target '$target' for ABI '$abiName'. Run: rustup target add $target"
        }
    }

    if (-not (Get-Command dlltool.exe -ErrorAction SilentlyContinue)) {
        $toolsDir = Join-Path $PSScriptRoot "rust\.tools"
        $dlltoolShim = Join-Path $toolsDir "dlltool.exe"
        if (-not (Test-Path $dlltoolShim)) {
            $llvmDlltool = Join-Path $ndkDir "toolchains\llvm\prebuilt\windows-x86_64\bin\llvm-dlltool.exe"
            if (-not (Test-Path $llvmDlltool)) {
                throw "Neither dlltool.exe nor llvm-dlltool.exe found (checked '$llvmDlltool')."
            }
            New-Item -ItemType Directory -Force -Path $toolsDir | Out-Null
            Copy-Item $llvmDlltool $dlltoolShim -Force
        }
        $env:PATH = "$toolsDir;$env:PATH"
    }

    Write-Host "Building Rust + Slint native libraries for Android ($($selectedAbis -join ', '))..." -ForegroundColor Cyan
    $ndkArgs = @()
    foreach ($abiName in $selectedAbis) {
        $ndkArgs += @("-t", $abiName)
    }
    $ndkArgs += @("-o", (Join-Path $PSScriptRoot "app\src\main\jniLibs"), "build", "--release")

    Push-Location (Join-Path $PSScriptRoot "rust")
    try {
        & cargo ndk @ndkArgs
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    } finally {
        Pop-Location
    }
} else {
    Write-Host "Skipping Rust native build (-SkipRust)." -ForegroundColor Yellow
}

$gradleTask = if ($Bundle) {
    if ($Release) { "bundleRelease" } else { "bundleDebug" }
} else {
    if ($Release) { "assembleRelease" } else { "assembleDebug" }
}
$abiProp = "-Pvaultnotes.abis=$($selectedAbis -join ',')"

Write-Host "Running Gradle task '$gradleTask' (ABIs: $($selectedAbis -join ', '))..." -ForegroundColor Cyan
Push-Location $PSScriptRoot
try {
    & $gradlew $gradleTask $abiProp
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
} finally {
    Pop-Location
}

$outputArtifact = if ($Bundle) {
    if ($Release) {
        Join-Path $PSScriptRoot "app\build\outputs\bundle\release\app-release.aab"
    } else {
        Join-Path $PSScriptRoot "app\build\outputs\bundle\debug\app-debug.aab"
    }
} else {
    if ($Release) {
        Join-Path $PSScriptRoot "app\build\outputs\apk\release\app-release-unsigned.apk"
    } else {
        Join-Path $PSScriptRoot "app\build\outputs\apk\debug\app-debug.apk"
    }
}
Write-Host "Build complete! Output: $outputArtifact" -ForegroundColor Green
