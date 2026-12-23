# SSH-Manager

Ein grafischer SSH-Manager für Linux: links die Liste deiner Verbindungen, rechts das Terminal. Geschrieben in Rust mit GTK4 und VTE.

Die Verbindungen stehen in deiner normalen `~/.ssh/config`. Alles, was du in der App anlegst, funktioniert deshalb auch im Terminal mit `ssh <name>`, und vorhandene Einträge erscheinen automatisch in der Liste.

## Funktionen

- Verbindungen anlegen, bearbeiten und löschen
- SSH-Key je Verbindung auswählen
- Mehrere Sitzungen gleichzeitig in Tabs, auch mehrere zum selben Server
- Dateien per SCP hochladen, ohne sich erneut anzumelden
- Rückfrage, bevor eine offene Verbindung getrennt wird
- Liest auch per `Include` eingebundene Konfigurationsdateien

## Voraussetzungen

- Linux mit grafischer Oberfläche
- OpenSSH-Client (`ssh`)
- GTK 4.12 oder neuer und VTE für GTK4
- Zum Bauen: Rust 1.92 oder neuer, ein C-Compiler und `pkg-config`

Entwickelt und getestet wird auf CachyOS (Arch Linux). Die Paketnamen für die anderen Distributionen sind nicht getestet.

| Distribution | Pakete |
|---|---|
| Arch Linux, CachyOS | `sudo pacman -S --needed base-devel rust gtk4 vte4 openssh` |
| Debian, Ubuntu | `sudo apt install build-essential pkg-config libgtk-4-dev libvte-2.91-gtk4-dev openssh-client` |
| Fedora | `sudo dnf install gcc pkgconf-pkg-config gtk4-devel vte291-gtk4-devel openssh-clients` |

Unter Arch ist `rust` nicht nötig, wenn du bereits `rustup` verwendest. Für Debian, Ubuntu und Fedora bekommst du Rust über [rustup.rs](https://rustup.rs).

## Installation

```sh
git clone https://github.com/liquidbase/SSH-Manager.git
cd SSH-Manager
cargo install --locked --path .
```

Das Programm liegt danach unter `~/.cargo/bin/ssh-manager`. Zum Ausprobieren ohne Installation genügt `cargo run --release`.

## Bedienung

| Aktion | So geht's |
|---|---|
| Verbindung anlegen | „+“ oben links |
| Verbinden | Verbindung in der Liste anklicken |
| Bearbeiten oder löschen | Stift-Symbol neben der Verbindung |
| Weiteren Tab öffnen | „+“ in der Tab-Leiste, bei nur einem Tab der Knopf oben rechts |
| Dateien hochladen | Pfeil-Symbol (Senden) oben rechts, bei offener Verbindung |
| Nach dem Verbindungsende neu verbinden | Verbindung in der Liste erneut anklicken |
| Liste neu laden | Kreispfeil oben links |

Die Tab-Leiste erscheint, sobald mehr als ein Tab offen ist.

| Tasten | Wirkung |
|---|---|
| Strg+Tab / Strg+Umschalt+Tab | Nächster / vorheriger Tab |
| Strg+Umschalt+T | Weiterer Tab zur aktuellen Verbindung |
| Strg+Umschalt+W | Tab schließen |
| Strg+Umschalt+C / Strg+Umschalt+V | Kopieren / Einfügen |

## Dateien hochladen

1. Im gewünschten Tab anmelden und oben rechts auf das Senden-Symbol klicken.
2. Eine oder mehrere Dateien auswählen.
3. Zielordner auf dem Server angeben, zum Beispiel `/var/www` oder `~/backup`. Bleibt das Feld leer, landen die Dateien im Home-Verzeichnis.

Gibt es eine Datei dort schon, fragt die App vor dem Überschreiben nach. Das Terminal bleibt währenddessen benutzbar.

Eine Datei erscheint erst am Ziel, wenn sie vollständig übertragen ist. Bei einem Abbruch oder Verbindungsverlust wird die unvollständige Datei auf dem Server gelöscht, und eine vorhandene ältere Fassung bleibt unverändert. Während des Uploads braucht der Zielordner deshalb Platz für beide Fassungen.

Die App spricht das SCP-Protokoll selbst und nutzt die bereits angemeldete Verbindung des Tabs. Auf dem Server muss `scp` installiert sein. Geschrieben wird mit den Rechten des angemeldeten Benutzers, `sudo` im Terminal ändert daran nichts.

## SSH-Keys

Im Dialog wählst du den **privaten** Schlüssel aus, also die Datei ohne `.pub`. Falls du noch keinen hast:

```sh
ssh-keygen -t ed25519
ssh-copy-id -i ~/.ssh/id_ed25519.pub benutzer@server
```

Die Datei darf nur für dich lesbar sein, sonst lehnt `ssh` sie ab. Das behebst du mit `chmod 600 <datei>`.

## Was gespeichert wird

Ein Eintrag in `~/.ssh/config` sieht so aus:

```
Host webserver
    HostName 192.0.2.10
    User admin
    Port 22
    IdentityFile "/home/name/.ssh/id_ed25519"
    IdentitiesOnly yes
```

- Vom SSH-Key wird nur der Pfad gespeichert, nie der Inhalt.
- Passwörter und Passphrasen speichert die App nicht. `ssh` fragt sie im Terminal ab.
- Andere Einträge und Einstellungen in der Datei bleiben beim Bearbeiten erhalten.

## Bekannte Grenzen

- Einträge für mehrere Hosts (`Host a b`) und Einträge aus eingebundenen Dateien lassen sich verwenden, aber nicht in der App ändern oder löschen.
- Muster wie `Host *` erscheinen nicht in der Liste, `ssh` wendet sie aber an.
- Die App erkennt nicht, ob auf dem Server noch etwas läuft. Sie fragt deshalb bei jeder offenen Verbindung nach.
- Bricht die Verbindung ab, können laufende Befehle auf dem Server enden. Starte lange Vorgänge wie Updates am besten in `tmux`.
- Hochladen lassen sich nur Dateien, keine ganzen Ordner. Herunterladen geht noch nicht.
- Stürzt der Server während eines Uploads ab, kann im Zielordner ein versteckter Ordner `.ssh-manager-…` zurückbleiben. Er kann gelöscht werden.

## Entwicklung

```sh
cargo test
cargo clippy
```

- `src/main.rs`: Oberfläche, Tabs und Terminals
- `src/ssh_config.rs`: Lesen und Schreiben der SSH-Konfiguration
- `src/upload.rs`: Hochladen über das SCP-Protokoll (die Tests brauchen `scp`)

Fehler und Vorschläge gern als [Issue](https://github.com/liquidbase/SSH-Manager/issues) melden.

## Lizenz

Copyright (C) 2026 liquidbase

Dieses Programm ist freie Software und steht unter der [GNU General Public License, Version 3](LICENSE) (`GPL-3.0-only`). Du darfst es verwenden, verändern und weitergeben. Weitergegebene Fassungen müssen unter derselben Lizenz stehen, und der Quellcode muss verfügbar sein. Das Programm wird ohne jede Gewährleistung bereitgestellt.
