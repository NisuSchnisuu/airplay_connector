# EduTools AirPlay Connector

Kabelloser **AirPlay-2-Screen-Mirroring-Sender** für Windows 11 (mit optionalem **virtuellem 2. Bildschirm** via Parsec VDD) — nutzbar sowohl **standalone** per 1-Klick-Oberfläche als auch integriert in **EduTools**.

## Funktionen

- **AirPlay 2 (HAP) Screen Mirroring:** Hardware-beschleunigtes H.264-Encoding (Windows Media Foundation / DXGI Desktop Duplication) + System-Audio (ALAC/WASAPI) direkt in reinem Rust (`rustplay-core` & `rustplay-tx`).
- **Zwei Modi:**
  - **Erweitern (Beamer-Bühne):** Erstellt temporär einen virtuellen 2. Monitor (`1920x1080@60Hz` via signiertem Parsec VDD, ohne den physischen Hauptmonitor zu verändern) und streamt exakt diesen Monitor an den Beamer/Apple TV. Beim Trennen wird der virtuelle Monitor automatisch wieder entfernt.
  - **Duplizieren:** Spiegelt direkt den ausgewählten physischen Monitor.
- **Standalone & System-Tray:** Doppelklick auf `airplay-connector.exe` startet ohne Konsolenfenster im Windows-System-Tray und öffnet eine 1-Klick-Weboberfläche (`http://127.0.0.1:47823`).
- **Lokaler Helfer-Server (`127.0.0.1:47823`):** REST-API mit CORS & Private-Network-Access-Headern für direkte 1-Klick-Steuerung aus EduTools.

## Installation (Windows 10/11)

1. `airplay-connector.exe` aus dem [neuesten Release](https://github.com/NisuSchnisuu/airplay_connector/releases/latest) herunterladen oder `installer\Install-AirPlayConnector.cmd` ausführen.
2. Der Installer kopiert `airplay-connector.exe` nach `%LOCALAPPDATA%\EduToolsAirPlayConnector\` (ohne Admin-Rechte), richtet den stillen Autostart (`--tray`) sowie eine Startmenü-Verknüpfung ein und bietet optional die einmalige Installation des signierten [Parsec Virtual Display Drivers](https://github.com/nomi-san/parsec-vdd) an.

## Nutzung

- **Standalone:** `EduTools AirPlay Connector` im Startmenü öffnen (oder `airplay-connector.exe` doppelklicken).
- **Still im Hintergrund (für EduTools):** `airplay-connector.exe --tray`
- **CLI:**
  ```powershell
  airplay-connector list
  airplay-connector monitors
  airplay-connector vdd status
  airplay-connector send --target "Apple TV" --mode extend
  airplay-connector send --target "Apple TV" --mode duplicate --monitor 0
  ```

## Selber bauen

Voraussetzungen: Windows 10/11, Rust 1.85+ (`x86_64-pc-windows-msvc`), Visual Studio Build Tools.

```powershell
cargo build --release
# Ergebnis: target\release\airplay-connector.exe
```

## Lizenz & Danksagung

Dieses Projekt steht unter der **GNU General Public License v3.0 or later** ([LICENSE](LICENSE)), da es die Bibliotheken `rustplay-core` und `rustplay-tx` aus [alvarilloo/rustplay](https://github.com/alvarilloo/rustplay) (GPL-3.0-or-later) verwendet. Die Parsec-VDD-IOCTL-Konstanten stammen aus [nomi-san/parsec-vdd](https://github.com/nomi-san/parsec-vdd) (BSD-2-Clause).
