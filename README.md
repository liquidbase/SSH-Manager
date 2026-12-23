# SSH-Manager

Ein grafischer SSH-Manager für Linux: links die Liste deiner Verbindungen, rechts das Terminal. Geschrieben in Rust mit GTK4 und VTE.

Die App speichert deine Verbindungen selbst, eine `~/.ssh/config` ist nicht nötig. Hast du bereits eine, erscheinen ihre Einträge automatisch in der Liste.

## Funktionen

- Verbindungen anlegen, bearbeiten und löschen, mit eigenem Speicher oder in `~/.ssh/config`
- Suche und frei benennbare, einklappbare Gruppen
- Schriftart, Schriftgröße und Farben des Terminals einstellbar
- SSH-Key je Verbindung auswählen oder neu erzeugen
- Mehrere Sitzungen gleichzeitig in Tabs, auch mehrere zum selben Server
- Dateien und Ordner per SCP hoch- und herunterladen, ohne sich erneut anzumelden
- Hochladen auch per Drag-and-drop aus dem Dateimanager
- Rückfrage, bevor eine offene Verbindung getrennt wird
- Liest auch per `Include` eingebundene Konfigurationsdateien

## Voraussetzungen

- Linux mit grafischer Oberfläche
- OpenSSH-Client (`ssh`, `ssh-keygen`)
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
./install.sh
```

Das Programm liegt danach unter `~/.cargo/bin/ssh-manager` und erscheint mit Symbol im Startmenü. Root-Rechte sind nicht nötig. Zum Aktualisieren `git pull` und danach erneut `./install.sh` ausführen. Zum Ausprobieren ohne Installation genügt `cargo run --release`.

Zum Entfernen:

```sh
cargo uninstall ssh-manager
rm ~/.local/share/applications/local.ssh_manager.SshManager.desktop
rm ~/.local/share/icons/hicolor/512x512/apps/local.ssh_manager.SshManager.png
```

Deine Verbindungen in `~/.config/ssh-manager` bleiben dabei erhalten.

## Bedienung

| Aktion | So geht's |
|---|---|
| Verbindung anlegen | „+“ oben links |
| Verbinden | Verbindung in der Liste anklicken |
| Suchen | Suchfeld über der Liste, Enter öffnet den ersten Treffer |
| Verbindung in eine Gruppe verschieben | Auf die Gruppe oder eine Verbindung darin ziehen |
| Neue Gruppe anlegen, aus Gruppe entfernen | Verbindung auf die Fläche ziehen, die dabei unter der Liste erscheint |
| Gruppe per Eingabe festlegen | Im Dialog der Verbindung den Gruppennamen eintragen |
| Gruppe ein- oder ausklappen | Gruppe anklicken |
| Gruppe umbenennen oder auflösen | Stift-Symbol neben der Gruppe |
| Schrift und Farben ändern | Zahnrad oben rechts |
| Bearbeiten oder löschen | Stift-Symbol neben der Verbindung |
| Weiteren Tab öffnen | „+“ in der Tab-Leiste, bei nur einem Tab der Knopf oben rechts |
| Dateien übertragen | Senden-Symbol oben rechts, bei offener Verbindung |
| Hochladen per Drag-and-drop | Dateien oder Ordner auf das Terminal ziehen |
| Nach dem Verbindungsende neu verbinden | Verbindung in der Liste erneut anklicken |
| Liste neu laden | Kreispfeil oben links |

Die Tab-Leiste erscheint, sobald mehr als ein Tab offen ist.

| Tasten | Wirkung |
|---|---|
| Strg+Tab / Strg+Umschalt+Tab | Nächster / vorheriger Tab |
| Strg+Umschalt+T | Weiterer Tab zur aktuellen Verbindung |
| Strg+Umschalt+W | Tab schließen |
| Strg+Umschalt+C / Strg+Umschalt+V | Kopieren / Einfügen |
| Strg+Umschalt+F | Verbindung suchen |
| Strg+Plus / Strg+Minus / Strg+0 | Schrift größer / kleiner / Standardgröße |

## Dateien übertragen

Melde dich zuerst im gewünschten Tab an. Das Terminal bleibt während einer Übertragung benutzbar.

**Hochladen:** Klicke oben rechts auf das Senden-Symbol und wähle „Dateien hochladen“ oder „Ordner hochladen“, oder ziehe beides aus dem Dateimanager auf das Terminal. Gib dann den Zielordner auf dem Server an, zum Beispiel `/var/www` oder `~/backup`. Bleibt das Feld leer, ist das Home-Verzeichnis das Ziel.

**Herunterladen:** Wähle im selben Menü „Herunterladen“. Im Fenster blätterst du durch die Ordner des Servers: Ein Doppelklick öffnet einen Ordner, mit Strg oder Umschalt wählst du mehrere Einträge aus.

- Nach einer erfolgreichen Übertragung schließt sich das Fenster von selbst. Bei Fehlern, Abbruch oder übersprungenen Dateien bleibt es offen.
- Vor dem Überschreiben fragt die App nach. Vorhandene Ordner werden zusammengeführt, gleichnamige Dateien darin ersetzt.
- Dateien und Ordner erscheinen erst am Ziel, wenn sie vollständig übertragen sind. Bei einem Abbruch oder Verbindungsverlust wird Unvollständiges gelöscht, vorhandene Dateien bleiben unverändert. Deshalb braucht das Ziel währenddessen zusätzlichen Platz.
- Die App spricht das SCP-Protokoll selbst und nutzt die bereits angemeldete Verbindung des Tabs. Auf dem Server muss `scp` installiert sein.
- Es gelten die Rechte des angemeldeten Benutzers, `sudo` im Terminal ändert daran nichts.

## SSH-Keys

Im Dialog der Verbindung wählst du den **privaten** Schlüssel aus, also die Datei ohne `.pub`.

Falls du noch keinen hast, klicke dort auf „Neuen SSH-Key erzeugen …“. Die App ruft dafür `ssh-keygen` auf, legt einen Ed25519-Key, auf Wunsch mit Passphrase, in `~/.ssh` ab und trägt ihn in die Verbindung ein. Vorhandene Dateien überschreibt sie nicht.

Danach zeigt sie den **öffentlichen** Schlüssel zum Kopieren an. Der Server nimmt den Key erst an, wenn dieser dort in `~/.ssh/authorized_keys` steht. Das geht auch im Terminal:

```sh
ssh-copy-id -i ~/.ssh/id_ed25519.pub benutzer@server
```

Die Datei darf nur für dich lesbar sein, sonst lehnt `ssh` sie ab. Das behebst du mit `chmod 600 <datei>`.

## Was gespeichert wird

| Datei | Inhalt |
|---|---|
| `~/.config/ssh-manager/connections.toml` | Verbindungen und Gruppen |
| `~/.config/ssh-manager/settings.toml` | Schrift, Farben, eingeklappte Gruppen |

Zum Sichern oder Umziehen auf einen anderen Rechner genügt es, diesen Ordner zu kopieren. SSH-Keys gehören nicht dazu und müssen getrennt gesichert werden. Ein Eintrag sieht so aus:

```toml
[[host]]
id = 1
name = "webserver"
hostname = "192.0.2.10"
user = "admin"
port = 22
identity = "/home/name/.ssh/id_ed25519"
group = "Arbeit"
```

- Die `id` vergibt die App, sie unterscheidet Verbindungen mit gleichem Namen.
- Vom SSH-Key wird nur der Pfad gespeichert, nie der Inhalt.
- Passwörter und Passphrasen speichert die App nicht. `ssh` fragt sie im Terminal ab.

### Zusammenspiel mit `~/.ssh/config`

- Beim Anlegen kannst du als Speicherort auch `~/.ssh/config` wählen. Solche Verbindungen funktionieren zusätzlich im normalen Terminal mit `ssh <name>`.
- „In SSH-Manager übernehmen“ im Bearbeiten-Dialog kopiert Name, Adresse, Benutzer, Port und SSH-Key eines Eintrags in die App. Weitere Optionen wie `ProxyJump` wirken nur, solange der Eintrag in `~/.ssh/config` bestehen bleibt.
- Eine übernommene Verbindung ersetzt den ursprünglichen Eintrag in der Liste. Löschst du sie, erscheint er wieder.
- Namen in der App dürfen Leerzeichen enthalten und mehrfach vorkommen. In `~/.ssh/config` geht beides nicht.
- Andere Einträge und Einstellungen in `~/.ssh/config` bleiben beim Bearbeiten erhalten.

## Bekannte Grenzen

- Einträge für mehrere Hosts (`Host a b`) und Einträge aus eingebundenen Dateien lassen sich verwenden und gruppieren, aber nicht in der App ändern oder löschen.
- Muster wie `Host *` erscheinen nicht in der Liste, `ssh` wendet sie aber an.
- Die App erkennt nicht, ob auf dem Server noch etwas läuft. Sie fragt deshalb bei jeder offenen Verbindung nach.
- Bricht die Verbindung ab, können laufende Befehle auf dem Server enden. Starte lange Vorgänge wie Updates am besten in `tmux`.
- Beim Hochladen von Ordnern werden darin verlinkte Ordner (Symlinks) und Sonderdateien übersprungen und angezeigt. Beim Herunterladen folgt der Server solchen Links.
- Beim Herunterladen zeigt der Balken den Fortschritt der aktuellen Datei, nicht der gesamten Übertragung.
- Stürzt der Zielrechner während einer Übertragung ab, kann im Zielordner ein versteckter Ordner `.ssh-manager-…` zurückbleiben. Er kann gelöscht werden.

## Entwicklung

```sh
cargo test
cargo clippy
```

- `src/main.rs`: Oberfläche, Tabs und Terminals
- `src/store.rs`: Eigener Speicher für Verbindungen und Gruppen
- `src/ssh_config.rs`: Lesen und Schreiben der SSH-Konfiguration
- `src/keygen.rs`: Erzeugen von SSH-Keys und der Dialog dazu (die Tests brauchen `ssh-keygen`)
- `src/settings.rs`: Einstellungen und ihr Dialog
- `src/transfer.rs`: Übertragung über das SCP-Protokoll (die Tests brauchen `scp`)
- `src/transfer_ui.rs`: Dialoge zum Hoch- und Herunterladen

Fehler und Vorschläge gern als [Issue](https://github.com/liquidbase/SSH-Manager/issues) melden.

## Lizenz

Copyright (C) 2026 liquidbase

Dieses Programm ist freie Software und steht unter der [GNU General Public License, Version 3](LICENSE) (`GPL-3.0-only`). Du darfst es verwenden, verändern und weitergeben. Weitergegebene Fassungen müssen unter derselben Lizenz stehen, und der Quellcode muss verfügbar sein. Das Programm wird ohne jede Gewährleistung bereitgestellt.

Ausgenommen ist das App-Icon `data/local.ssh_manager.SshManager.png`. Es steht nicht unter der GPL, dafür gelten die Bedingungen von Flaticon: <a href="https://www.flaticon.com/free-icons/ssh" title="ssh icons">Ssh icons created by surang - Flaticon</a>
