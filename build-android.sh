#!/usr/bin/env bash
# Linux-Gegenstück zu build-android.ps1: baut Rust/Slint und die Android-App.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ABIS="${ABIS:-arm64-v8a x86_64}"
RELEASE=0
SKIP_RUST=0
BUNDLE=0

usage() {
    cat <<'EOF'
Aufruf: ./build-android.sh [Optionen]

Optionen:
  --release        Release statt Debug bauen
  --skip-rust      Native Bibliothek überspringen
  --bundle         Android App Bundle (AAB) statt APK bauen
  --abi <liste>    Ziel-ABIs, z. B. "arm64-v8a x86_64"
  -h, --help       Diese Hilfe anzeigen

Ohne Optionen werden arm64-v8a und x86_64 als Debug-APK gebaut.
EOF
}

while [ $# -gt 0 ]; do
    case "$1" in
        --release) RELEASE=1 ;;
        --skip-rust) SKIP_RUST=1 ;;
        --bundle) BUNDLE=1 ;;
        --abi)
            shift
            if [ -z "${1:-}" ]; then
                echo "--abi erwartet eine ABI-Liste." >&2
                exit 1
            fi
            ABIS="$1"
            ;;
        --abi=*) ABIS="${1#--abi=}" ;;
        -h|--help) usage; exit 0 ;;
        *) echo "Unbekannte Option: $1 (siehe --help)" >&2; exit 1 ;;
    esac
    shift
done

ABIS="${ABIS//,/ }"
read -r -a ABI_LIST <<< "$ABIS"
if [ "${#ABI_LIST[@]}" -eq 0 ]; then
    echo "Keine Ziel-ABI angegeben." >&2
    exit 1
fi
for abi in "${ABI_LIST[@]}"; do
    case "$abi" in
        arm64-v8a|x86_64|armeabi-v7a|x86) ;;
        *)
            echo "Nicht unterstützte ABI '$abi'. Unterstützt: arm64-v8a, x86_64, armeabi-v7a, x86" >&2
            exit 1
            ;;
    esac
done

SDK_DIR="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}"
if [ -z "$SDK_DIR" ] && [ -f "$ROOT/local.properties" ]; then
    SDK_DIR="$(sed -n 's/^[[:space:]]*sdk\.dir[[:space:]]*=[[:space:]]*//p' "$ROOT/local.properties" | tail -n 1 | sed 's/\\\\/\\/g; s/\\:/:/g')"
fi
if [ -z "$SDK_DIR" ]; then
    SDK_DIR="$HOME/Android/Sdk"
fi
if [ ! -d "$SDK_DIR" ]; then
    echo "Android SDK nicht gefunden. Setze ANDROID_HOME oder trage sdk.dir in local.properties ein." >&2
    exit 1
fi

NDK_DIR="${ANDROID_NDK_HOME:-${ANDROID_NDK_ROOT:-}}"
if [ -z "$NDK_DIR" ]; then
    if [ -d "$SDK_DIR/ndk/29.0.14206865" ]; then
        NDK_DIR="$SDK_DIR/ndk/29.0.14206865"
    elif [ -d "$SDK_DIR/ndk" ]; then
        NDK_DIR="$(find "$SDK_DIR/ndk" -mindepth 1 -maxdepth 1 -type d | sort -V | tail -n 1)"
    fi
fi
if [ -z "$NDK_DIR" ]; then
    echo "Android NDK nicht gefunden unter '$SDK_DIR/ndk'. Setze ANDROID_NDK_HOME." >&2
    exit 1
fi

ANDROID_JAR="$SDK_DIR/platforms/android-35/android.jar"
if [ ! -f "$ANDROID_JAR" ]; then
    echo "Android Platform 35 (android.jar) fehlt: $ANDROID_JAR" >&2
    exit 1
fi

export ANDROID_HOME="$SDK_DIR"
export ANDROID_SDK_ROOT="$SDK_DIR"
export ANDROID_NDK_HOME="$NDK_DIR"
# Slint-Android-Backend: android.jar explizit setzen; cargo-ndk nutzt sonst eine nicht installierte API-Stufe.
export ANDROID_JAR="${ANDROID_JAR:-$ANDROID_HOME/platforms/android-35/android.jar}"
export ANDROID_JAR
export PATH="$HOME/.cargo/bin:$PATH"

if [ "$SKIP_RUST" -eq 0 ]; then
    if ! command -v cargo >/dev/null 2>&1; then
        echo "'cargo' nicht im PATH. Installiere Rust über rustup." >&2
        exit 1
    fi
    if ! cargo ndk --version >/dev/null 2>&1; then
        echo "'cargo-ndk' ist nicht installiert. Installiere es mit: cargo install cargo-ndk" >&2
        exit 1
    fi

    NDK_ARGS=()
    for abi in "${ABI_LIST[@]}"; do
        NDK_ARGS+=(-t "$abi")
    done
    NDK_ARGS+=(-o "$ROOT/app/src/main/jniLibs" build --release)

    echo "Baue Rust/Slint-Bibliotheken für ${ABI_LIST[*]} ..."
    (cd "$ROOT/rust" && cargo ndk "${NDK_ARGS[@]}")
else
    echo "Überspringe Rust-Build (--skip-rust)."
fi

if [ "$BUNDLE" -eq 1 ]; then
    if [ "$RELEASE" -eq 1 ]; then TASK="bundleRelease"; else TASK="bundleDebug"; fi
else
    if [ "$RELEASE" -eq 1 ]; then TASK="assembleRelease"; else TASK="assembleDebug"; fi
fi
ABI_PROP="-Pvaultnotes.abis=$(IFS=,; echo "${ABI_LIST[*]}")"

echo "Führe Gradle-Task '$TASK' aus (ABIs: ${ABI_LIST[*]}) ..."
"$ROOT/gradlew" -p "$ROOT" "$TASK" "$ABI_PROP"

if [ "$BUNDLE" -eq 1 ]; then
    if [ "$RELEASE" -eq 1 ]; then
        ARTIFACT="$ROOT/app/build/outputs/bundle/release/app-release.aab"
    else
        ARTIFACT="$ROOT/app/build/outputs/bundle/debug/app-debug.aab"
    fi
else
    if [ "$RELEASE" -eq 1 ]; then
        ARTIFACT="$ROOT/app/build/outputs/apk/release/app-release-unsigned.apk"
    else
        ARTIFACT="$ROOT/app/build/outputs/apk/debug/app-debug.apk"
    fi
fi
echo "Build fertig: $ARTIFACT"
