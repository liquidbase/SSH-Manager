//! Liest Verbindungen aus der OpenSSH-Konfiguration und ergänzt neue Einträge.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const MAX_INCLUDE_DEPTH: usize = 16;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Host {
    #[serde(rename = "name")]
    pub alias: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Pfad zum privaten Schlüssel, so wie er in der Konfiguration steht.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
}

impl Host {
    /// Anzeige in der Form `user@hostname:port`.
    pub fn address(&self) -> String {
        let mut text = String::new();
        if let Some(user) = &self.user {
            text += &format!("{user}@");
        }
        text += self.hostname.as_deref().unwrap_or(&self.alias);
        if let Some(port) = self.port.filter(|p| *p != 22) {
            text += &format!(":{port}");
        }
        text
    }

    /// Prüft Eingaben vor dem Speichern. Für Namen in `~/.ssh/config` gilt
    /// zusätzlich [`is_alias`].
    pub fn validate(&self) -> Result<(), String> {
        if self.alias.trim().is_empty() || self.alias.contains(char::is_control) {
            return Err("Der Name fehlt oder enthält nicht erlaubte Zeichen.".into());
        }
        if self.hostname.as_deref().is_none_or(bad) {
            return Err("Die Adresse fehlt oder ist ungültig.".into());
        }
        if self.user.as_deref().is_some_and(bad) {
            return Err("Der Benutzername ist ungültig.".into());
        }
        if self.port == Some(0) {
            return Err("Der Port ist ungültig.".into());
        }
        if self.identity.as_deref().is_some_and(|p| {
            p.contains(['"', '\\']) || p.contains("${") || p.chars().any(char::is_control)
        }) {
            return Err("Der Schlüsselpfad enthält nicht erlaubte Zeichen.".into());
        }
        Ok(())
    }

    /// Die Einstellungen als Paare aus Schlüsselwort und Konfigurationswert.
    fn settings(&self) -> [(&'static str, Option<String>); 5] {
        [
            ("HostName", self.hostname.clone()),
            ("User", self.user.clone()),
            ("Port", self.port.map(|p| p.to_string())),
            ("IdentityFile", self.identity.as_ref().map(|p| format!("\"{p}\""))),
            // Nur den gewählten Schlüssel anbieten, sonst kann der Server nach
            // zu vielen Schlüsseln aus dem Agent abbrechen.
            ("IdentitiesOnly", self.identity.as_ref().map(|_| "yes".into())),
        ]
    }

    /// Die Einstellungen als Optionen für die Befehlszeile von `ssh`.
    pub fn ssh_options(&self) -> Vec<String> {
        self.settings()
            .into_iter()
            .filter_map(|(key, value)| Some(["-o".to_string(), format!("{key}={}", value?)]))
            .flatten()
            .collect()
    }

    fn to_block(&self) -> String {
        let mut block = format!("Host {}\n", self.alias);
        for (key, value) in self.settings() {
            if let Some(value) = value {
                block += &format!("    {key} {value}\n");
            }
        }
        block
    }
}

fn bad(value: &str) -> bool {
    value.is_empty()
        || value.starts_with('-')
        || value
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "\"'\\#=".contains(c))
}

/// Taugt der Name als `Host` in der Konfiguration und als Ziel für `ssh`?
pub fn is_alias(name: &str) -> bool {
    !bad(name) && !is_pattern(name) && !name.contains(',')
}

fn is_pattern(name: &str) -> bool {
    name.contains(['*', '?', '!'])
}

/// Prüft, ob der Pfad auf einen privaten Schlüssel zeigt, den ssh akzeptiert.
pub fn check_identity(identity: &str, home: &Path) -> Result<(), String> {
    let path = match identity.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(identity),
    };
    if !path.is_absolute() {
        return Err("Bitte den vollständigen Pfad zum SSH-Key angeben.".into());
    }
    // `%%` steht in der Konfiguration für ein einzelnes Prozentzeichen.
    let path = PathBuf::from(path.to_string_lossy().replace("%%", "%"));
    let content = fs::read(&path).map_err(|e| format!("SSH-Key nicht lesbar: {e}"))?;
    let first_line = content.split(|b| *b == b'\n').next().unwrap_or_default();
    let first_line = String::from_utf8_lossy(first_line);
    if !(first_line.starts_with("-----BEGIN") && first_line.contains("PRIVATE KEY")) {
        return Err("Das ist kein privater OpenSSH-Schlüssel. \
                    Bitte die Datei ohne „.pub“ wählen."
            .into());
    }
    let mode = fs::metadata(&path).map_err(|e| e.to_string())?.permissions().mode();
    if mode & 0o077 != 0 {
        return Err(format!(
            "Der SSH-Key ist für andere Benutzer zugänglich, ssh lehnt ihn so ab. \
             Abhilfe: chmod 600 \"{}\"",
            path.display()
        ));
    }
    Ok(())
}

/// Zerlegt eine Zeile in Schlüsselwort (klein geschrieben) und Argumente.
fn parse_line(line: &str) -> Option<(String, Vec<String>)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let end = line
        .find(|c: char| c.is_whitespace() || c == '=')
        .unwrap_or(line.len());
    let rest = line[end..].trim_start();
    let rest = rest.strip_prefix('=').unwrap_or(rest);

    let mut args = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for c in rest.chars() {
        match c {
            '"' => quoted = !quoted,
            '#' if !quoted && current.is_empty() => break,
            c if c.is_whitespace() && !quoted => {
                if !current.is_empty() {
                    args.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        args.push(current);
    }
    Some((line[..end].to_lowercase(), args))
}

/// Lädt alle konkreten Hosts (ohne Platzhalter) samt `Include`-Dateien.
pub fn load(ssh_dir: &Path) -> io::Result<Vec<Host>> {
    let mut hosts = Vec::new();
    match fs::read_to_string(ssh_dir.join("config")) {
        Ok(text) => parse(&text, ssh_dir, 0, &mut hosts),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    Ok(hosts)
}

fn parse(text: &str, ssh_dir: &Path, depth: usize, hosts: &mut Vec<Host>) {
    // Indizes der Hosts, für die der aktuelle Block gilt.
    let mut current: Vec<usize> = Vec::new();
    for (key, args) in text.lines().filter_map(parse_line) {
        match key.as_str() {
            "host" => {
                current.clear();
                for alias in args.into_iter().filter(|a| !is_pattern(a)) {
                    let index = hosts.iter().position(|h| h.alias == alias);
                    current.push(index.unwrap_or_else(|| {
                        hosts.push(Host { alias, ..Default::default() });
                        hosts.len() - 1
                    }));
                }
            }
            "match" => current.clear(),
            "include" if depth < MAX_INCLUDE_DEPTH => {
                for path in args.iter().flat_map(|a| include_paths(a, ssh_dir)) {
                    if let Ok(text) = fs::read_to_string(path) {
                        parse(&text, ssh_dir, depth + 1, hosts);
                    }
                }
            }
            "hostname" | "user" | "port" | "identityfile" => {
                let Some(value) = args.into_iter().next() else { continue };
                // Wie bei OpenSSH gilt der zuerst gefundene Wert.
                for &i in &current {
                    let host = &mut hosts[i];
                    match key.as_str() {
                        "hostname" => {
                            let name = value.replace("%h", &host.alias);
                            host.hostname.get_or_insert(name);
                        }
                        "user" => {
                            host.user.get_or_insert(value.clone());
                        }
                        "identityfile" => {
                            host.identity.get_or_insert(value.clone());
                        }
                        _ => host.port = host.port.or(value.parse().ok()),
                    }
                }
            }
            _ => {}
        }
    }
}

fn include_paths(pattern: &str, ssh_dir: &Path) -> Vec<PathBuf> {
    let path = match pattern.strip_prefix("~/") {
        Some(rest) => ssh_dir.parent().unwrap_or(ssh_dir).join(rest),
        None => ssh_dir.join(pattern), // absolute Pfade bleiben erhalten
    };
    glob::glob(&path.to_string_lossy())
        .map(|paths| paths.flatten().collect())
        .unwrap_or_default()
}

/// Fügt den Host vor dem ersten Platzhalter- oder Match-Block ein, damit
/// allgemeine Vorgaben (`Host *`) seine Werte nicht überstimmen.
fn insert_block(text: &str, host: &Host) -> String {
    let mut offset = text.len();
    let mut pos = 0;
    for line in text.split_inclusive('\n') {
        if let Some((key, args)) = parse_line(line)
            && (key == "match" || (key == "host" && args.iter().any(|a| is_pattern(a))))
        {
            offset = pos;
            break;
        }
        pos += line.len();
    }
    let (before, after) = text.split_at(offset);
    let mut result = before.to_string();
    if !result.is_empty() {
        if !result.ends_with('\n') {
            result.push('\n');
        }
        if !result.ends_with("\n\n") {
            result.push('\n');
        }
    }
    result += &host.to_block();
    if !after.is_empty() {
        result.push('\n');
        result += after;
    }
    result
}

/// Sucht den ersten Block, der ausschließlich für `alias` gilt: Index der
/// Host-Zeile und Ende (exklusiv).
fn find_block(lines: &[String], alias: &str) -> Result<(usize, usize), String> {
    let is_block_start =
        |line: &String| parse_line(line).is_some_and(|(key, _)| key == "host" || key == "match");
    let start = lines
        .iter()
        .position(|line| names_host(line, alias))
        .ok_or("Dieser Host steht in einer eingebundenen Datei. Bitte dort ändern.")?;
    if parse_line(&lines[start]).is_some_and(|(_, args)| args.len() != 1) {
        return Err("Dieser Eintrag gilt für mehrere Hosts. \
                    Bitte direkt in ~/.ssh/config ändern."
            .into());
    }
    let end = lines[start + 1..]
        .iter()
        .position(is_block_start)
        .map_or(lines.len(), |i| start + 1 + i);
    Ok((start, end))
}

fn names_host(line: &str, alias: &str) -> bool {
    parse_line(line).is_some_and(|(key, args)| key == "host" && args.iter().any(|a| a == alias))
}

/// Entfernt alle Blöcke des Hosts. Kommentare, die am Zeilenanfang vor dem
/// nächsten Block stehen, gehören zu diesem und bleiben erhalten.
fn remove_block(text: &str, alias: &str) -> Result<String, String> {
    let mut lines: Vec<String> = text.split_inclusive('\n').map(String::from).collect();
    loop {
        let (start, block_end) = find_block(&lines, alias)?;
        let mut end = block_end;
        while end > start + 1 && (lines[end - 1].trim().is_empty() || lines[end - 1].starts_with('#')) {
            end -= 1;
        }
        while end < block_end && lines[end].trim().is_empty() {
            end += 1;
        }
        lines.drain(start..end);
        if !lines.iter().any(|line| names_host(line, alias)) {
            return Ok(lines.concat());
        }
    }
}

/// Übernimmt die Unterschiede zwischen `old` und `new` in den Block von `old`.
/// Alle anderen Zeilen der Konfiguration bleiben unverändert.
fn edit_block(text: &str, old: &Host, new: &Host) -> Result<String, String> {
    let mut lines: Vec<String> = text.split_inclusive('\n').map(String::from).collect();
    let (start, mut end) = find_block(&lines, &old.alias)?;
    if !lines[end - 1].ends_with('\n') {
        lines[end - 1].push('\n');
    }
    if old.alias != new.alias {
        lines[start] = format!("Host {}\n", new.alias);
    }
    let mut insert_at = start + 1;
    for ((key, before), (_, after)) in old.settings().into_iter().zip(new.settings()) {
        if before == after {
            continue;
        }
        let matches = |line: &String| {
            parse_line(line).is_some_and(|(found, _)| found == key.to_lowercase())
        };
        let found = (start + 1..end).find(|&i| matches(&lines[i]));
        match (after, found) {
            (Some(value), Some(i)) => {
                let indent: String =
                    lines[i].chars().take_while(|c| *c == ' ' || *c == '\t').collect();
                lines[i] = format!("{indent}{key} {value}\n");
            }
            (Some(value), None) => {
                lines.insert(insert_at, format!("    {key} {value}\n"));
                insert_at += 1;
                end += 1;
            }
            (None, _) => {
                for i in (start + 1..end).rev() {
                    if matches(&lines[i]) {
                        lines.remove(i);
                        end -= 1;
                        if i < insert_at {
                            insert_at -= 1;
                        }
                    }
                }
            }
        }
    }
    Ok(lines.concat())
}

/// Speichert einen neuen Host in `config`.
pub fn add(ssh_dir: &Path, host: &Host) -> Result<(), String> {
    rewrite(&ssh_dir.join("config"), |text| Ok(insert_block(text, host)))
}

/// Speichert Änderungen an einem vorhandenen Host in `config`.
pub fn update(ssh_dir: &Path, old: &Host, new: &Host) -> Result<(), String> {
    rewrite(&ssh_dir.join("config"), |text| edit_block(text, old, new))
}

/// Löscht einen Host aus `config`. Schlüsseldateien bleiben unberührt.
pub fn remove(ssh_dir: &Path, alias: &str) -> Result<(), String> {
    rewrite(&ssh_dir.join("config"), |text| remove_block(text, alias))
}

/// Ändert eine Datei in einem Schritt und legt sie bei Bedarf samt Ordner an,
/// lesbar nur für den eigenen Benutzer.
pub fn rewrite(
    path: &Path,
    change: impl FnOnce(&str) -> Result<String, String>,
) -> Result<(), String> {
    let failed = |e: io::Error| format!("Speichern fehlgeschlagen: {e}");
    let (target, text, mode) = read_for_update(path).map_err(failed)?;
    write_atomic(&target, &change(&text)?, mode).map_err(failed)
}

fn read_for_update(path: &Path) -> io::Result<(PathBuf, String, u32)> {
    if let Some(dir) = path.parent() {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    // Symlinks (z. B. auf ein Dotfiles-Repo) auflösen, statt sie zu ersetzen.
    let target = match fs::canonicalize(path) {
        Ok(path) => path,
        Err(e) if e.kind() == io::ErrorKind::NotFound && !path.is_symlink() => path.to_path_buf(),
        Err(e) => return Err(e),
    };
    if target.exists() {
        let mode = fs::metadata(&target)?.permissions().mode() & 0o777;
        let text = fs::read_to_string(&target)?;
        Ok((target, text, mode))
    } else {
        Ok((target, String::new(), 0o600))
    }
}

/// Ersetzt die Datei in einem Schritt, damit sie nie halb geschrieben ist.
fn write_atomic(target: &Path, text: &str, mode: u32) -> io::Result<()> {
    let temp = target.with_file_name(format!(".config.ssh-manager.{}", std::process::id()));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&temp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temp, target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_text(text: &str) -> Vec<Host> {
        let mut hosts = Vec::new();
        parse(text, Path::new("/nonexistent"), 0, &mut hosts);
        hosts
    }

    fn host(alias: &str) -> Host {
        Host {
            alias: alias.into(),
            hostname: Some("10.0.0.1".into()),
            user: Some("root".into()),
            port: Some(2222),
            identity: Some("/keys/mein key".into()),
        }
    }

    #[test]
    fn parses_hosts_and_skips_patterns() {
        let hosts = parse_text(
            "# Kommentar\nHost web db *.lan\n  HostName=%h.example.org\n  user \"max\"\n\
             Host *\n  User other\n  Port 99\nMatch all\n  Port 1\nHOST nas # privat\n",
        );
        let names: Vec<_> = hosts.iter().map(|h| h.alias.as_str()).collect();
        assert_eq!(names, ["web", "db", "nas"]);
        assert_eq!(hosts[1].address(), "max@db.example.org");
        assert_eq!(hosts[2].address(), "nas");
    }

    #[test]
    fn inserts_before_wildcard_block() {
        let text = insert_block("Host a\n  Port 1\n\nHost *\n  User x\n", &host("neu"));
        assert!(text.find("Host neu").unwrap() < text.find("Host *").unwrap());
        assert!(text.ends_with("Host *\n  User x\n"));
        assert_eq!(parse_text(&text)[1], host("neu"));
        assert_eq!(parse_text(&insert_block("Host a", &host("b"))).len(), 2);
    }

    #[test]
    fn rejects_unsafe_input() {
        assert!(host("ok").validate().is_ok());
        for alias in ["", "-oProxyCommand=x", "a b", "a\nb", "*"] {
            assert!(!is_alias(alias), "{alias:?}");
        }
        assert!(is_alias("web-1.lan"));
        assert!(host("Mein Server (alt)").validate().is_ok());
        for name in ["", " ", "a\nb"] {
            assert!(host(name).validate().is_err(), "{name:?}");
        }
        let mut h = host("ok");
        h.hostname = Some("x\nProxyCommand y".into());
        assert!(h.validate().is_err());
    }

    #[test]
    fn adds_to_files_and_follows_includes() {
        let home = std::env::temp_dir().join(format!("ssh-manager-test-{}", std::process::id()));
        let dir = home.join(".ssh");
        add(&dir, &host("eins")).unwrap();
        let mode = fs::metadata(dir.join("config")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        fs::create_dir(dir.join("conf.d")).unwrap();
        fs::write(dir.join("conf.d/a.conf"), "Host inkludiert\n").unwrap();
        fs::write(dir.join("echt"), "Include conf.d/*\n").unwrap();
        fs::remove_file(dir.join("config")).unwrap();
        std::os::unix::fs::symlink("echt", dir.join("config")).unwrap();
        add(&dir, &host("zwei")).unwrap();
        assert!(dir.join("config").is_symlink());
        let names: Vec<_> = load(&dir).unwrap().into_iter().map(|h| h.alias).collect();
        fs::remove_dir_all(&home).unwrap();
        assert_eq!(names, ["inkludiert", "zwei"]);
    }

    #[test]
    fn edits_only_changed_lines() {
        let text = "Host a\n  HostName %h.lan\n  ForwardAgent yes # wichtig\n  Port 22\n\nHost b\n  Port 5";
        let old = parse_text(text).remove(0);
        let mut new = old.clone();
        new.alias = "neu".into();
        new.port = Some(2200);
        new.identity = Some("/keys/mein key".into());
        let edited = edit_block(text, &old, &new).unwrap();
        assert_eq!(
            edited,
            "Host neu\n    IdentityFile \"/keys/mein key\"\n    IdentitiesOnly yes\n  HostName %h.lan\n  \
             ForwardAgent yes # wichtig\n  Port 2200\n\nHost b\n  Port 5"
        );
        // Key und Port wieder entfernen.
        let mut plain = new.clone();
        plain.identity = None;
        plain.port = None;
        assert_eq!(
            edit_block(&edited, &new, &plain).unwrap(),
            "Host neu\n  HostName %h.lan\n  ForwardAgent yes # wichtig\n\nHost b\n  Port 5"
        );
        // Letzter Block ohne Zeilenende.
        let b = parse_text(text).remove(1);
        let mut b2 = b.clone();
        b2.user = Some("max".into());
        let edited = edit_block(text, &b, &b2).unwrap();
        assert!(edited.ends_with("Host b\n    User max\n  Port 5\n"));
    }

    #[test]
    fn removes_only_the_host() {
        let text = "Host a\n  Port 1\n  # zu a\n\n# zu b\nHost b\n  Port 2\n\nHost a\n  User x\n\nHost *\n  User y\n";
        assert_eq!(
            remove_block(text, "a").unwrap(),
            "# zu b\nHost b\n  Port 2\n\nHost *\n  User y\n"
        );
        assert_eq!(remove_block("Host a", "a").unwrap(), "");
        assert!(remove_block("Host a b\n", "a").is_err());
        assert!(remove_block("Host a\n\nHost a b\n", "a").is_err());
        assert!(remove_block("Include x\n", "a").is_err());
    }

    #[test]
    fn refuses_shared_or_included_blocks() {
        let text = "Host a b\n  Port 1\n";
        let a = parse_text(text).remove(0);
        assert!(edit_block(text, &a, &host("a")).is_err());
        assert!(edit_block("Include x\n", &a, &host("a")).is_err());
    }

    #[test]
    fn checks_identity_files() {
        let dir = std::env::temp_dir().join(format!("ssh-manager-key-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let write = |name: &str, text: &str, mode| {
            fs::write(dir.join(name), text).unwrap();
            fs::set_permissions(dir.join(name), fs::Permissions::from_mode(mode)).unwrap();
            check_identity(&format!("~/{name}"), &dir)
        };
        let private = "-----BEGIN OPENSSH PRIVATE KEY-----\n";
        let results = [
            write("ok", private, 0o600),
            write("offen", private, 0o644),
            write("ok.pub", "ssh-ed25519 AAAA", 0o600),
            check_identity("~/fehlt", &dir),
            check_identity("relativ", &dir),
        ];
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(results.map(|r| r.is_ok()), [true, false, false, false, false]);
    }
}
