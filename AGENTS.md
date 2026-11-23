# App-Regeln — `note_task_app/` (VaultNotes · `com.vaultnotes.app`)

Übergeordnete Workspace-Regeln stehen in `../AGENTS.md` (mitlesen bei Architektur- oder Git-Fragen). Für tiefe Slint/JNI/On-Device-Muster existiert der Hermes-Skill `android-rust-slint`.

## Bevorzugte Hermes-Tools (`android-dev`-Plugin)
- **Build & Install:** `android_build(app="note_task_app", abis=["arm64-v8a"], install=true)` — prüft echte Cargo-Exit-Codes, `.so`-Frische und APK-Größensprünge (Vollbuild: `abis="all"` oder `.\build-android.ps1`).
- **Rust-Lint:** `android_clippy(app="note_task_app")` — setzt automatisch SDK/NDK-Env und hebt `dead_code`-Warnungen separat hervor.
- **Gerät / ADB:** `android_device(action="status|wake|launch_cold|launch_warm|logcat_crashes|pull_app_file|apk_inspect", app="note_task_app")`.
- **UI-Verifikation:** `android_screen_probe(action="capture|tap_and_capture|color_census|strip_sample|diff")` — geräteseitiges Mid-Frame-Timing, exakte Maße & MIUI-AOD-Prüfung.

## Architektur- & Sicherheits-Invarianten
- **Slint-Version gepinnt auf `=1.10.0`** in `rust/Cargo.toml` — vor Nutzung neuerer Slint-Features (z. B. 1.19-Syntax) immer Kompatibilität mit `1.10.0` prüfen.
- **Verschlüsselung:** ChaCha20-Poly1305 + Argon2 + `zeroize` (`rust/src/crypto.rs`, `vault.rs`) — Passwörter, abgeleitete Schlüssel und Klartext-Notizinhalte niemals ins Logcat oder in Dateien loggen.
- **Android-Schicht:** Java-Bridge (`MainActivity.java`) + Erinnerungen über `AlarmActivity`, `ReminderReceiver`, `BootReceiver`.
- **Startup-Theme:** `drawable/splash_transparent.xml` ist unreferenziertes Relikt — nicht als Vorlage kopieren; Theme-Muster aus `../AGENTS.md` beachten.
- **JNI-Context:** Bridge-Methoden immer typsicher gegen `android.content.Context` deklarieren, nicht gegen `Activity`.

## Sprache & Git
- Chat, Doku, Kommentare: Deutsch. Code-Bezeichner/Klassen: Englisch.
- Erst nach grünem Build + On-Device-Verifikation committen.
