# VaultNotes – Notizen, Aufgaben und Kalender für Android

VaultNotes bündelt persönliche Notizen, To-do-Listen und Termine in einer Android-App. Die Oberfläche läuft nativ mit Rust und Slint; eine Java-Brücke übernimmt Android-spezifische Aufgaben wie Erinnerungen.

## Was kannst du damit machen?

- Notizen verfassen, anpinnen, teilen und in den Papierkorb verschieben.
- Notizen über `[[Notiztitel]]` verknüpfen und mit Tags organisieren.
- Aufgaben aus Checklisten übernehmen, bearbeiten und mit Erinnerungen versehen.
- Termine, heutige und überfällige Aufgaben in der Agenda verfolgen.
- Den Tresor optional mit einer Passphrase sperren sowie Backups exportieren und importieren.

## Installation und Entwicklung

| Voraussetzung | Stand im Projekt |
| --- | --- |
| Android | 8.0 (API 26) oder neuer |
| SDK | Compile- und Target-SDK 35 |
| Java | JDK 17 |
| Native Bibliothek | Rust, cargo-ndk, Slint 1.10.0 |
| NDK | Bevorzugt 29.0.14206865 |
| Standard-ABIs | arm64-v8a und x86_64 |

Repository klonen und in dessen Stammordner wechseln. Unter Arch/CachyOS:

```bash
sudo pacman -S --needed jdk17-openjdk android-tools
cargo install cargo-ndk
```

`android-tools` liefert `adb`; das Android SDK kommt über Android Studio oder
das AUR-Paket `android-sdk`.

Unter Linux:

```bash
./build-android.sh
./build-android.sh --abi arm64-v8a
```

Unter Windows mit PowerShell:

```powershell
.\build-android.ps1
.\build-android.ps1 -Abi arm64-v8a
```

Der erste Befehl baut beide Standardarchitekturen, der zweite nur ARM64. Die Debug-APK liegt in `app/build/outputs/apk/debug/app-debug.apk`. Mit einem verbundenen Testgerät und ADB lässt sie sich über `adb install -r app/build/outputs/apk/debug/app-debug.apk` installieren.

Für Release-Builds gibt es `-Release` (PowerShell) bzw. `--release` (bash), für Android App Bundles zusätzlich `-Bundle`/`--bundle`. Eine eigene Release-Signatur kann über die in `app/build.gradle.kts` definierten VAULTNOTES_KEYSTORE- und KEY-Umgebungsvariablen eingerichtet werden. Keine Schlüssel oder Passwörter ins Repository einchecken.

## Datenschutz und Erinnerungen

Die App enthält eine Tresor-Verschlüsselung mit ChaCha20-Poly1305 und Argon2. Die optionale Tresorsperre ist nicht mit einer Garantie gleichzusetzen, dass jede Datei oder jedes Backup verschlüsselt ist. Bewahre Backups geschützt auf und überprüfe die Wiederherstellung, bevor du Daten löschst.

Benachrichtigungen, exakte Alarme und gegebenenfalls Vollbild-Erinnerungen benötigen passende Android-Freigaben. Android kann Hintergrundaktivität je nach Gerät und Energiesparmodus einschränken.

## Projektstruktur

| Pfad | Aufgabe |
| --- | --- |
| [rust/ui/](rust/ui/) | Slint-Oberfläche und Theme |
| [rust/src/](rust/src/) | App-Zustand, Datenbank, Kalender, Tresor und Kryptografie |
| [app/src/main/](app/src/main/) | Android-Einstiegspunkt, Java-Brücke, Ressourcen und Reminder-Receiver |
| [build-android.ps1](build-android.ps1) | Native Bibliotheken und Android-Build (Windows) |
| [build-android.sh](build-android.sh) | Native Bibliotheken und Android-Build (Linux/macOS) |
| [AGENTS.md](AGENTS.md) | Entwicklungsregeln und technische Invarianten |

## Änderungen testen

Prüfe nach Änderungen insbesondere Notizspeicherung, Aufgaben und Termine, Tresor sperren/entsperren, Backup-Import sowie Erinnerungen nach App-Neustart und Geräte-Neustart. Nutze Testdaten, keine persönlichen Notizen. Die projektinternen Regeln verlangen einen erfolgreichen Build und einen Test auf einem echten Gerät.

## Lizenz

Eine separate Lizenzdatei liegt derzeit nicht im Repository. Die öffentliche Sichtbarkeit allein ist keine allgemeine Nutzungserlaubnis.
