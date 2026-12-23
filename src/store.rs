//! Eigener Speicher des SSH-Managers für Verbindungen und Gruppen.
//!
//! Verbindungen aus `~/.ssh/config` werden zusätzlich angezeigt. Für sie steht
//! hier nur die Gruppe, die Datei selbst kennt keine.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::ssh_config::{self, Host};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Source {
    App,
    SshConfig,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Connection {
    pub host: Host,
    /// Leer, wenn die Verbindung keiner Gruppe angehört.
    pub group: String,
    pub source: Source,
}

impl Connection {
    /// Optionen für `ssh`. Bei Einträgen aus `~/.ssh/config` kennt `ssh` alles.
    pub fn ssh_options(&self) -> Vec<String> {
        match self.source {
            Source::App => self.host.ssh_options(),
            Source::SshConfig => Vec::new(),
        }
    }

    /// Kommt jedes Wort der Suche in Name, Adresse oder Gruppe vor?
    fn matches(&self, query: &str) -> bool {
        let text = format!("{} {} {}", self.host.alias, self.host.address(), self.group);
        let text = text.to_lowercase();
        query.to_lowercase().split_whitespace().all(|word| text.contains(word))
    }
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    /// Gruppen der Einträge aus `~/.ssh/config`, je Name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    ssh_config_groups: BTreeMap<String, String>,
    #[serde(default, rename = "host", skip_serializing_if = "Vec::is_empty")]
    hosts: Vec<Stored>,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    #[serde(flatten)]
    host: Host,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    group: String,
}

/// Verwaltet beide Quellen.
pub struct Store {
    pub path: PathBuf,
    pub ssh_dir: PathBuf,
}

impl Store {
    /// Alle Verbindungen. Ist eine der Quellen nicht lesbar, enthält die Liste
    /// die andere, dazu kommt die Fehlermeldung.
    pub fn load(&self) -> (Vec<Connection>, Option<String>) {
        let mut errors = Vec::new();
        let file = self.read().unwrap_or_else(|e| {
            errors.push(e);
            File::default()
        });
        let config = ssh_config::load(&self.ssh_dir).unwrap_or_else(|e| {
            errors.push(format!("~/.ssh/config ist nicht lesbar: {e}"));
            Vec::new()
        });

        let mut connections: Vec<Connection> = file
            .hosts
            .into_iter()
            .map(|stored| Connection {
                host: stored.host,
                group: stored.group,
                source: Source::App,
            })
            .collect();
        for host in config {
            // Gleichnamige eigene Einträge haben Vorrang.
            if !connections.iter().any(|c| c.host.alias == host.alias) {
                connections.push(Connection {
                    group: file.ssh_config_groups.get(&host.alias).cloned().unwrap_or_default(),
                    host,
                    source: Source::SshConfig,
                });
            }
        }
        let error = (!errors.is_empty()).then(|| errors.join("\n"));
        (connections, error)
    }

    fn read(&self) -> Result<File, String> {
        match fs::read_to_string(&self.path) {
            Ok(text) => self.parse(&text),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(File::default()),
            Err(e) => Err(format!("{} ist nicht lesbar: {e}", self.path.display())),
        }
    }

    fn parse(&self, text: &str) -> Result<File, String> {
        toml::from_str(text).map_err(|e| format!("{} ist fehlerhaft: {e}", self.path.display()))
    }

    /// Eine fehlerhafte Datei führt zum Abbruch und wird nie überschrieben.
    fn edit(&self, change: impl FnOnce(&mut File)) -> Result<(), String> {
        ssh_config::rewrite(&self.path, |text| {
            let mut file = self.parse(text)?;
            change(&mut file);
            toml::to_string(&file).map_err(|e| e.to_string())
        })
    }

    pub fn add(&self, new: &Connection) -> Result<(), String> {
        if new.source == Source::SshConfig {
            ssh_config::add(&self.ssh_dir, &new.host)?;
        }
        self.edit(|file| file.put(None, new))
    }

    /// Ersetzt `old` durch `new`, beide aus derselben Quelle.
    pub fn update(&self, old: &Connection, new: &Connection) -> Result<(), String> {
        if new.source == Source::SshConfig && old.host != new.host {
            ssh_config::update(&self.ssh_dir, &old.host, &new.host)?;
        }
        self.edit(|file| file.put(Some(&old.host.alias), new))
    }

    pub fn remove(&self, connection: &Connection) -> Result<(), String> {
        let alias = &connection.host.alias;
        if connection.source == Source::SshConfig {
            ssh_config::remove(&self.ssh_dir, alias)?;
        }
        self.edit(|file| match connection.source {
            Source::App => file.hosts.retain(|h| h.host.alias != *alias),
            Source::SshConfig => drop(file.ssh_config_groups.remove(alias)),
        })
    }

    /// Steht der Name (auch) in `~/.ssh/config`?
    pub fn in_ssh_config(&self, alias: &str) -> bool {
        ssh_config::load(&self.ssh_dir).is_ok_and(|hosts| hosts.iter().any(|h| h.alias == alias))
    }

    /// Benennt eine Gruppe um, ein leerer neuer Name löst sie auf.
    pub fn rename_group(&self, old: &str, new: &str) -> Result<(), String> {
        self.edit(|file| {
            for stored in file.hosts.iter_mut().filter(|h| h.group == old) {
                stored.group = new.to_string();
            }
            for group in file.ssh_config_groups.values_mut().filter(|g| *g == old) {
                *group = new.to_string();
            }
            file.ssh_config_groups.retain(|_, group| !group.is_empty());
        })
    }
}

impl File {
    fn put(&mut self, old_alias: Option<&str>, new: &Connection) {
        match new.source {
            Source::App => {
                let stored = Stored {
                    host: new.host.clone(),
                    group: new.group.clone(),
                };
                match self.hosts.iter_mut().find(|h| Some(h.host.alias.as_str()) == old_alias) {
                    Some(existing) => *existing = stored,
                    None => self.hosts.push(stored),
                }
            }
            Source::SshConfig => {
                if let Some(alias) = old_alias {
                    self.ssh_config_groups.remove(alias);
                }
                if !new.group.is_empty() {
                    self.ssh_config_groups
                        .insert(new.host.alias.clone(), new.group.clone());
                }
            }
        }
    }
}

/// Filtert nach der Suche und ordnet nach Gruppen: alphabetisch, Verbindungen
/// ohne Gruppe (leerer Name) am Ende.
pub fn grouped<'a>(
    connections: &'a [Connection],
    query: &str,
) -> Vec<(&'a str, Vec<&'a Connection>)> {
    let mut groups: Vec<(&str, Vec<&Connection>)> = Vec::new();
    for connection in connections.iter().filter(|c| c.matches(query)) {
        match groups.iter_mut().find(|(name, _)| *name == connection.group) {
            Some((_, members)) => members.push(connection),
            None => groups.push((&connection.group, vec![connection])),
        }
    }
    groups.sort_by_cached_key(|(name, _)| (name.is_empty(), name.to_lowercase(), *name));
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct Home(Store);
    impl Home {
        fn new(name: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("ssh-manager-{name}-{}", std::process::id()));
            Home(Store {
                path: root.join("ssh-manager/connections.toml"),
                ssh_dir: root.join(".ssh"),
            })
        }
        fn config(&self) -> PathBuf {
            self.0.ssh_dir.join("config")
        }
        fn list(&self) -> Vec<(String, String, Source)> {
            let (connections, error) = self.0.load();
            assert_eq!(error, None);
            connections
                .into_iter()
                .map(|c| (c.host.alias, c.group, c.source))
                .collect()
        }
    }
    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(self.0.ssh_dir.parent().unwrap());
        }
    }

    fn connection(alias: &str, group: &str, source: Source) -> Connection {
        Connection {
            host: Host {
                alias: alias.into(),
                hostname: Some(format!("{alias}.lan")),
                user: Some("root".into()),
                port: Some(2222),
                identity: Some("/keys/mein #key".into()),
            },
            group: group.into(),
            source,
        }
    }

    #[test]
    fn stores_without_ssh_config() {
        let home = Home::new("store");
        let mut web = connection("web", "Büro \"1\"", Source::App);
        home.0.add(&web).unwrap();
        home.0.add(&connection("db", "", Source::App)).unwrap();
        assert!(!home.0.ssh_dir.exists());
        assert_eq!(home.0.load().0[0], web);
        let mode = fs::metadata(&home.0.path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        let old = web.clone();
        web.host.alias = "web2".into();
        web.host.port = None;
        home.0.update(&old, &web).unwrap();
        assert_eq!(home.0.load().0[0], web);
        home.0.remove(&web).unwrap();
        assert_eq!(home.list(), [("db".into(), String::new(), Source::App)]);
    }

    #[test]
    fn combines_both_sources() {
        let home = Home::new("sources");
        fs::create_dir_all(&home.0.ssh_dir).unwrap();
        let text = "Host a b\n  Port 1\n\nHost c\n  Port 2\n";
        fs::write(home.config(), text).unwrap();
        // Nur die Gruppe ändern: auch bei gemeinsamen Einträgen möglich, und
        // `~/.ssh/config` bleibt unberührt.
        let old = home.0.load().0[0].clone();
        let new = Connection { group: "G".into(), ..old.clone() };
        home.0.update(&old, &new).unwrap();
        assert_eq!(fs::read_to_string(home.config()).unwrap(), text);
        // Eigener Eintrag überdeckt den gleichnamigen, beim Löschen erscheint
        // der andere wieder.
        let own = connection("c", "G", Source::App);
        home.0.add(&own).unwrap();
        assert_eq!(home.list()[0], ("c".into(), "G".into(), Source::App));
        assert_eq!(home.list().len(), 3);
        assert!(home.0.in_ssh_config("c"));
        home.0.rename_group("G", "Neu").unwrap();
        assert!(home.list()[..2].iter().all(|c| c.1 == "Neu"));
        home.0.remove(&own).unwrap();
        assert_eq!(home.list()[2], ("c".into(), String::new(), Source::SshConfig));
        home.0.rename_group("Neu", "").unwrap();
        assert!(home.list().iter().all(|c| c.1.is_empty()));
    }

    #[test]
    fn never_overwrites_a_broken_file() {
        let home = Home::new("broken");
        home.0.add(&connection("a", "", Source::App)).unwrap();
        fs::write(&home.0.path, "kaputt [").unwrap();
        assert!(home.0.load().1.is_some());
        assert!(home.0.add(&connection("b", "", Source::App)).is_err());
        assert_eq!(fs::read_to_string(&home.0.path).unwrap(), "kaputt [");
    }

    #[test]
    fn groups_and_searches() {
        let all = [
            connection("ohne", "", Source::App),
            connection("web1", "zuhause", Source::App),
            connection("web2", "Arbeit", Source::App),
        ];
        let show = |query: &str| -> Vec<(String, usize)> {
            let groups = grouped(&all, query);
            groups.into_iter().map(|(g, m)| (g.to_string(), m.len())).collect()
        };
        assert_eq!(show(""), [("Arbeit".into(), 1), ("zuhause".into(), 1), (String::new(), 1)]);
        assert_eq!(show("WEB"), [("Arbeit".into(), 1), ("zuhause".into(), 1)]);
        assert_eq!(show("arbeit web"), [("Arbeit".into(), 1)]);
        assert_eq!(show("ohne.lan"), [(String::new(), 1)]);
        assert!(show("nichts").is_empty());
    }

    #[test]
    fn builds_ssh_options() {
        let options = connection("a", "", Source::App).ssh_options();
        assert_eq!(options.len(), 10);
        assert_eq!(options[1], "HostName=a.lan");
        assert_eq!(options[7], "IdentityFile=\"/keys/mein #key\"");
        assert!(connection("a", "", Source::SshConfig).ssh_options().is_empty());
    }
}
