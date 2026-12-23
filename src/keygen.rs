//! Erzeugt Ed25519-Keys mit `ssh-keygen`, samt Dialog.

use std::fs::{self, DirBuilder};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use gtk::{gio, glib, pango, prelude::*};

/// Über diese Variable erhält die App als Askpass-Programm die Passphrase.
pub const ASKPASS_VAR: &str = "SSH_MANAGER_KEY_PASSPHRASE";

/// Üblicher Dateiname von `ssh-keygen`.
const DEFAULT_NAME: &str = "id_ed25519";

struct Request {
    dir: PathBuf,
    name: String,
    comment: String,
    passphrase: String,
}

#[derive(Debug)]
struct Key {
    path: PathBuf,
    public: String,
}

fn public_path(path: &Path) -> PathBuf {
    let mut public = path.as_os_str().to_owned();
    public.push(".pub");
    public.into()
}

fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// Freier Dateiname, bevorzugt der übliche von `ssh-keygen`.
fn suggest_name(dir: &Path, alias: &str) -> String {
    let base = DEFAULT_NAME;
    let alias: String = alias
        .chars()
        .map(|c| if c.is_alphanumeric() || "-_.".contains(c) { c } else { '_' })
        .collect();
    let named = if alias.is_empty() { base.to_string() } else { format!("{base}_{alias}") };
    [base.to_string(), named.clone()]
        .into_iter()
        .chain((2..).map(|n| format!("{named}_{n}")))
        .find(|name| !exists(&dir.join(name)) && !exists(&public_path(&dir.join(name))))
        .unwrap_or_default()
}

fn check(request: &Request) -> Result<PathBuf, String> {
    let name = &request.name;
    if name.is_empty() {
        return Err("Bitte einen Dateinamen angeben.".into());
    }
    if name.contains('/') || name.contains(char::is_control) || name == "." || name == ".." {
        return Err("Der Dateiname enthält nicht erlaubte Zeichen.".into());
    }
    if name.ends_with(".pub") {
        return Err("Bitte den Namen ohne „.pub“ angeben.".into());
    }
    if request.comment.contains(char::is_control) {
        return Err("Der Kommentar enthält nicht erlaubte Zeichen.".into());
    }
    // `ssh` liest höchstens 1023 Byte und schneidet den Rest stillschweigend ab.
    if request.passphrase.len() > 1000 {
        return Err("Die Passphrase ist zu lang.".into());
    }
    let path = request.dir.join(name);
    if exists(&path) || exists(&public_path(&path)) {
        return Err(format!("„{name}“ gibt es bereits in {}.", request.dir.display()));
    }
    Ok(path)
}

/// Erzeugt das Schlüsselpaar. `askpass` gibt den Inhalt von [`ASKPASS_VAR`] aus.
fn generate(request: &Request, askpass: &Path) -> Result<Key, String> {
    let path = check(request)?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&request.dir)
        .map_err(|e| format!("{} lässt sich nicht anlegen: {e}", request.dir.display()))?;

    let mut command = Command::new("ssh-keygen");
    command.args(["-q", "-t", "ed25519"]);
    command.arg("-f").arg(&path).stdin(Stdio::null());
    if !request.comment.is_empty() {
        command.args(["-C", &request.comment]);
    }
    if request.passphrase.is_empty() {
        command.args(["-N", ""]);
    } else {
        // Nicht per `-N`, sonst stünde die Passphrase in der Prozessliste.
        command
            .env("SSH_ASKPASS", askpass)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env(ASKPASS_VAR, &request.passphrase);
    }
    let output = command
        .output()
        .map_err(|e| format!("ssh-keygen lässt sich nicht starten: {e}"))?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        return Err(format!("ssh-keygen ist fehlgeschlagen. {}", message.trim()));
    }
    // Scheitert das Askpass-Programm, nimmt ssh-keygen eine leere Passphrase an.
    if !request.passphrase.is_empty() && opens_without_passphrase(&path)? {
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(public_path(&path));
        return Err("Die Passphrase wurde nicht übernommen, der Key ist wieder gelöscht.".into());
    }
    let public = fs::read_to_string(public_path(&path))
        .map_err(|e| format!("Öffentlicher Schlüssel nicht lesbar: {e}"))?;
    Ok(Key {
        path,
        public: public.trim().to_string(),
    })
}

fn opens_without_passphrase(path: &Path) -> Result<bool, String> {
    Command::new("ssh-keygen")
        .args(["-y", "-P", "", "-f"])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .map(|output| output.status.success())
        .map_err(|e| format!("Der Key lässt sich nicht prüfen: {e}"))
}

/// Zeigt den Dialog. `on_created` erhält den Pfad des privaten Schlüssels.
pub fn show(parent: &gtk::Window, dir: &Path, alias: &str, on_created: impl Fn(&Path) + 'static) {
    let grid = gtk::Grid::builder()
        .row_spacing(10)
        .column_spacing(12)
        .margin_top(18)
        .margin_bottom(18)
        .margin_start(18)
        .margin_end(18)
        .build();
    let attach = |row: i32, label: &str, widget: &gtk::Widget| {
        widget.set_hexpand(true);
        let label = gtk::Label::builder().label(label).xalign(1.0).build();
        grid.attach(&label, 0, row, 1, 1);
        grid.attach(widget, 1, row, 1, 1);
    };
    let name = gtk::Entry::builder()
        .text(suggest_name(dir, alias))
        .activates_default(true)
        .tooltip_text(format!("Wird in {} angelegt", dir.display()))
        .build();
    let comment = gtk::Entry::builder()
        .placeholder_text("optional, sonst benutzer@rechner")
        .activates_default(true)
        .build();
    let secret = |hint: &str| {
        gtk::PasswordEntry::builder()
            .placeholder_text(hint)
            .show_peek_icon(true)
            .activates_default(true)
            .build()
    };
    let passphrase = secret("optional, schützt den Key");
    let repeat = secret("");
    attach(0, "Dateiname", name.upcast_ref());
    attach(1, "Kommentar", comment.upcast_ref());
    attach(2, "Passphrase", passphrase.upcast_ref());
    attach(3, "Wiederholen", repeat.upcast_ref());
    let error = gtk::Label::builder()
        .wrap(true)
        .xalign(0.0)
        .css_classes(["error"])
        .visible(false)
        .build();
    grid.attach(&error, 0, 4, 2, 1);

    let cancel = gtk::Button::with_label("Abbrechen");
    let create = gtk::Button::builder()
        .label("Erzeugen")
        .css_classes(["suggested-action"])
        .build();
    let header = gtk::HeaderBar::builder().show_title_buttons(false).build();
    header.pack_start(&cancel);
    header.pack_end(&create);
    let dialog = gtk::Window::builder()
        .title("Neuer SSH-Key")
        .transient_for(parent)
        .modal(true)
        .default_width(460)
        .titlebar(&header)
        .child(&grid)
        .default_widget(&create)
        .build();
    crate::close_on_escape(&dialog);
    name.grab_focus();

    cancel.connect_clicked({
        let dialog = dialog.downgrade();
        move |_| {
            if let Some(dialog) = dialog.upgrade() {
                dialog.close();
            }
        }
    });
    let on_created = std::rc::Rc::new(on_created);
    let dir = dir.to_path_buf();
    let weak = dialog.downgrade();
    create.connect_clicked(move |create| {
        let Some(dialog) = weak.upgrade() else { return };
        let fail = |message: &str| {
            error.set_label(message);
            error.set_visible(true);
        };
        if passphrase.text() != repeat.text() {
            return fail("Die beiden Passphrasen stimmen nicht überein.");
        }
        let request = Request {
            dir: dir.clone(),
            name: name.text().trim().to_string(),
            comment: comment.text().trim().to_string(),
            passphrase: passphrase.text().to_string(),
        };
        error.set_visible(false);
        create.set_sensitive(false);
        create.set_label("Wird erzeugt …");
        // Zeigt auch dann auf dieses Programm, wenn es inzwischen ersetzt wurde.
        let askpass = PathBuf::from(format!("/proc/{}/exe", std::process::id()));
        let (create, error, on_created) = (create.clone(), error.clone(), on_created.clone());
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || generate(&request, &askpass))
                .await
                .unwrap_or_else(|_| Err("Unerwarteter Fehler beim Erzeugen.".into()));
            match result {
                Ok(key) => {
                    on_created(&key.path);
                    show_public_key(&dialog, &key);
                }
                Err(message) => {
                    create.set_label("Erzeugen");
                    create.set_sensitive(true);
                    error.set_label(&message);
                    error.set_visible(true);
                }
            }
        });
    });
    dialog.present();
}

/// Ersetzt den Inhalt des Dialogs durch den fertigen öffentlichen Schlüssel.
fn show_public_key(dialog: &gtk::Window, key: &Key) {
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(10)
        .margin_top(18)
        .margin_bottom(18)
        .margin_start(18)
        .margin_end(18)
        .build();
    let text = |text: &str| {
        gtk::Label::builder()
            .label(text)
            .wrap(true)
            .wrap_mode(pango::WrapMode::WordChar)
            .max_width_chars(50)
            .xalign(0.0)
            .build()
    };
    content.append(&text(&format!("Gespeichert als {}", key.path.display())));
    content.append(&text(
        "Damit der Server den Key annimmt, muss dieser öffentliche Schlüssel dort als eigene \
         Zeile in ~/.ssh/authorized_keys stehen:",
    ));
    let public = text(&key.public);
    public.set_selectable(true);
    public.add_css_class("monospace");
    // Bindestriche an Umbrüchen sähen aus, als gehörten sie zum Schlüssel.
    let attributes = pango::AttrList::new();
    attributes.insert(pango::AttrInt::new_insert_hyphens(false));
    public.set_attributes(Some(&attributes));
    content.append(&public);
    let copy = gtk::Button::builder()
        .label("Öffentlichen Schlüssel kopieren")
        .halign(gtk::Align::Start)
        .build();
    let value = key.public.clone();
    copy.connect_clicked(move |copy| {
        copy.clipboard().set_text(&value);
        copy.set_label("Kopiert");
    });
    content.append(&copy);

    let done = gtk::Button::builder()
        .label("Fertig")
        .css_classes(["suggested-action"])
        .build();
    let weak = dialog.downgrade();
    done.connect_clicked(move |_| {
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
    });
    let header = gtk::HeaderBar::builder().show_title_buttons(false).build();
    header.pack_end(&done);
    dialog.set_title(Some("SSH-Key erzeugt"));
    dialog.set_titlebar(Some(&header));
    dialog.set_child(Some(&content));
    dialog.set_default_widget(Some(&done));
    copy.grab_focus();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ssh-manager-key-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn request(dir: &Path, passphrase: &str) -> Request {
        Request {
            dir: dir.join("ssh"),
            name: "id mit % Leerzeichen".into(),
            comment: "-test \"kommentar\"".into(),
            passphrase: passphrase.into(),
        }
    }

    fn askpass(dir: &Path, script: &str) -> PathBuf {
        let path = dir.join("askpass");
        fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    fn opens_with(path: &Path, passphrase: &str) -> bool {
        Command::new("ssh-keygen")
            .args(["-y", "-P", passphrase, "-f"])
            .arg(path)
            .output()
            .unwrap()
            .status
            .success()
    }

    #[test]
    fn creates_key_without_passphrase_and_never_overwrites() {
        let dir = temp_dir("plain");
        let request = request(&dir, "");
        let key = generate(&request, Path::new("/nonexistent")).unwrap();
        assert!(key.public.starts_with("ssh-ed25519 "));
        assert!(key.public.ends_with(" -test \"kommentar\""));
        assert!(opens_with(&key.path, ""));
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&key.path), mode(&request.dir)), (0o600, 0o700));

        let before = fs::read(&key.path).unwrap();
        assert!(generate(&request, Path::new("/nonexistent")).is_err());
        assert_eq!(fs::read(&key.path).unwrap(), before);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn passphrase_protects_the_key() {
        let dir = temp_dir("secret");
        let askpass = askpass(&dir, &format!("printf '%s\\n' \"${ASKPASS_VAR}\""));
        let secret = "geheim $HOME 'ä\"";
        let key = generate(&request(&dir, secret), &askpass).unwrap();
        assert!(opens_with(&key.path, secret));
        assert!(!opens_with(&key.path, ""));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failing_askpass_leaves_no_unprotected_key() {
        let dir = temp_dir("askpass");
        let askpass = askpass(&dir, "exit 1");
        let request = request(&dir, "geheim123");
        assert!(generate(&request, &askpass).is_err());
        assert_eq!(fs::read_dir(&request.dir).unwrap().count(), 0);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_bad_names_and_suggests_free_ones() {
        let dir = temp_dir("names");
        for name in ["", "..", "a/b", "id.pub", "a\nb"] {
            let request = Request { name: name.into(), ..request(&dir, "") };
            assert!(check(&request).is_err(), "{name:?}");
        }
        let suggest = |alias| suggest_name(&dir, alias);
        assert_eq!(suggest("web"), "id_ed25519");
        fs::write(dir.join("id_ed25519.pub"), "").unwrap();
        assert_eq!(suggest("web 1/a"), "id_ed25519_web_1_a");
        assert_eq!(suggest(""), "id_ed25519_2");
        fs::remove_dir_all(dir).unwrap();
    }
}
