//! Dialoge zum Hoch- und Herunterladen.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gtk::{gio, glib, pango, prelude::*};

use crate::transfer::{self, Entry, Job, Listing, Target};

/// So lange bleibt die Erfolgsmeldung stehen, bevor sich das Fenster schließt.
const CLOSE_DELAY: Duration = Duration::from_millis(1500);
const CRASHED: &str = "Interner Fehler bei der Übertragung.";

/// Gemeinsames Gerüst: Fenster mit Fortschritt, Status, Abbrechen und einer
/// Aktion. Nicht modal, damit das Terminal währenddessen benutzbar bleibt.
struct Panel {
    dialog: gtk::Window,
    content: gtk::Box,
    bar: gtk::ProgressBar,
    status: gtk::Label,
    cancel: gtk::Button,
    action: gtk::Button,
    /// Eingaben, die während einer Übertragung gesperrt sind.
    inputs: RefCell<Vec<gtk::Widget>>,
    /// Gesetzt, solange etwas läuft.
    running: RefCell<Option<Arc<Job>>>,
    /// Zählt die Vorgänge, um Neues seit dem letzten Abschluss zu erkennen.
    started: Cell<u32>,
}

impl Panel {
    fn new(parent: &gtk::ApplicationWindow, title: &str, action: &str) -> Rc<Self> {
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(10)
            .margin_top(18)
            .margin_bottom(18)
            .margin_start(18)
            .margin_end(18)
            .build();
        let cancel = gtk::Button::with_label("Abbrechen");
        let action = gtk::Button::builder()
            .label(action)
            .css_classes(["suggested-action"])
            .build();
        let header = gtk::HeaderBar::builder().show_title_buttons(false).build();
        header.pack_start(&cancel);
        header.pack_end(&action);
        let dialog = gtk::Window::builder()
            .title(title)
            .transient_for(parent)
            .default_width(480)
            .titlebar(&header)
            .child(&content)
            .default_widget(&action)
            .build();
        let status = text("");
        status.set_visible(false);
        let panel = Rc::new(Panel {
            dialog,
            content,
            bar: gtk::ProgressBar::builder().visible(false).build(),
            status,
            cancel,
            action,
            inputs: RefCell::default(),
            running: RefCell::default(),
            started: Cell::new(0),
        });

        panel.cancel.connect_clicked({
            let panel = Rc::downgrade(&panel);
            move |_| {
                let Some(panel) = panel.upgrade() else { return };
                let job = panel.running.borrow().clone();
                match job {
                    // Fenster offen lassen, damit das Ergebnis lesbar bleibt.
                    Some(job) => job.cancel(),
                    None => panel.dialog.close(),
                }
            }
        });
        // Das Fenster hält das Gerüst am Leben, bis es geschlossen wird.
        panel.dialog.connect_close_request({
            let panel = panel.clone();
            move |_| {
                if let Some(job) = &*panel.running.borrow() {
                    job.cancel();
                }
                glib::Propagation::Proceed
            }
        });
        panel
    }

    /// Hängt Fortschritt und Status unten an und zeigt das Fenster.
    fn present(&self) {
        self.content.append(&self.bar);
        self.content.append(&self.status);
        self.dialog.present();
    }

    fn show_status(&self, text: &str, is_error: bool) {
        if is_error {
            self.status.add_css_class("error");
        } else {
            self.status.remove_css_class("error");
        }
        self.status.set_label(text);
        self.status.set_visible(!text.is_empty());
    }

    fn begin(self: &Rc<Self>, status: &str) -> Arc<Job> {
        let job = Arc::new(Job::default());
        self.running.replace(Some(job.clone()));
        self.started.set(self.started.get() + 1);
        self.action.set_sensitive(false);
        for input in self.inputs.borrow().iter() {
            input.set_sensitive(false);
        }
        self.cancel.set_label("Abbrechen");
        self.show_status(status, false);
        self.bar.set_fraction(0.0);

        glib::timeout_add_local(Duration::from_millis(100), {
            let (panel, job) = (Rc::downgrade(self), job.clone());
            move || {
                let Some(panel) = panel.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                if !panel.is_running(&job) {
                    return glib::ControlFlow::Break;
                }
                let name = job.current();
                if job.is_cancelled() {
                    panel.show_status("Wird abgebrochen und aufgeräumt …", false);
                } else if !name.is_empty() {
                    panel.bar.set_visible(true);
                    panel.bar.set_fraction(job.fraction());
                    let done = glib::format_size(job.done());
                    panel.show_status(&format!("{name}\n{done} übertragen"), false);
                }
                glib::ControlFlow::Continue
            }
        });
        job
    }

    fn is_running(&self, job: &Arc<Job>) -> bool {
        let running = self.running.borrow();
        running.as_ref().is_some_and(|r| Arc::ptr_eq(r, job))
    }

    fn end(&self) {
        self.running.replace(None);
        self.action.set_sensitive(true);
        for input in self.inputs.borrow().iter() {
            input.set_sensitive(true);
        }
        self.cancel.set_label("Schließen");
        self.bar.set_visible(false);
    }

    /// Zeigt das Ergebnis an und schließt das Fenster, wenn alles geklappt hat.
    /// `Ok(false)` heißt, der Nutzer hat abgelehnt.
    fn show_result(self: &Rc<Self>, result: &Result<bool, String>, done: &str, job: &Job) {
        let skipped = job.skipped();
        match result {
            Ok(true) if skipped.is_empty() => {
                self.show_status(done, false);
                self.close_soon();
            }
            Ok(true) => {
                let list = shorten(skipped.iter().map(String::as_str), "\n");
                self.show_status(&format!("{done}\n\nÜbersprungen:\n{list}"), true);
            }
            Ok(false) => self.show_status("Nichts übertragen.", false),
            Err(message) => self.show_status(message, true),
        }
    }

    fn close_soon(self: &Rc<Self>) {
        let panel = Rc::downgrade(self);
        let started = self.started.get();
        glib::timeout_add_local_once(CLOSE_DELAY, move || {
            // Offen lassen, wenn inzwischen weitergearbeitet wird.
            if let Some(panel) = panel.upgrade().filter(|p| p.started.get() == started) {
                panel.dialog.close();
            }
        });
    }

    async fn confirm_overwrite(&self, existing: &[String]) -> bool {
        let names = shorten(existing.iter().map(String::as_str), ", ");
        let answer = gtk::AlertDialog::builder()
            .modal(true)
            .message("Vorhandenes überschreiben?")
            .detail(format!(
                "Am Ziel gibt es bereits: {names}.\n\nDateien werden ersetzt. Ordner werden \
                 zusammengeführt, gleichnamige Dateien darin ersetzt."
            ))
            .buttons(["Abbrechen", "Überschreiben"])
            .cancel_button(0)
            .default_button(0)
            .build()
            .choose_future(Some(&self.dialog))
            .await;
        answer == Ok(1)
    }
}

/// Führt blockierende Arbeit in einem eigenen Thread aus.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    gio::spawn_blocking(work)
        .await
        .unwrap_or_else(|_| Err(CRASHED.into()))
}

fn text(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .build()
}

/// Kurze Aufzählung: höchstens fünf Einträge, dann die Anzahl der übrigen.
fn shorten<'a>(items: impl ExactSizeIterator<Item = &'a str>, separator: &str) -> String {
    const SHOWN: usize = 5;
    let rest = items.len().saturating_sub(SHOWN);
    let mut text = items.take(SHOWN).collect::<Vec<_>>().join(separator);
    if rest > 0 {
        text += &format!(" und {rest} weitere");
    }
    text
}

/// Fragt den Zielordner ab und lädt Dateien und Ordner hoch.
pub fn upload(parent: &gtk::ApplicationWindow, title: &str, target: Target, files: Vec<PathBuf>) {
    let panel = Panel::new(parent, &format!("Hochladen auf „{title}“"), "Hochladen");
    let names: Vec<String> = files
        .iter()
        .map(|f| f.file_name().unwrap_or_default().to_string_lossy().into_owned())
        .collect();
    let summary = shorten(names.iter().map(String::as_str), ", ");
    panel.content.append(&text(&summary));
    let dir = gtk::Entry::builder()
        .placeholder_text("Zielordner auf dem Server, leer = Home-Verzeichnis")
        .activates_default(true)
        .build();
    panel.content.append(&dir);
    panel.inputs.borrow_mut().push(dir.clone().upcast());

    let files = Arc::new(files);
    panel.action.connect_clicked({
        let weak = Rc::downgrade(&panel);
        move |_| {
            let Some(panel) = weak.upgrade() else { return };
            let job = panel.begin("Zielordner wird geprüft …");
            let path = dir.text().trim().to_string();
            let (target, files, summary) = (target.clone(), files.clone(), summary.clone());
            glib::spawn_future_local(async move {
                let result = run_upload(&panel, target, path, files, &job).await;
                panel.end();
                panel.show_result(&result, &format!("Hochgeladen: {summary}"), &job);
                if result == Ok(true) {
                    panel.action.set_visible(false);
                    panel.cancel.grab_focus();
                }
            });
        }
    });
    panel.present();
}

async fn run_upload(
    panel: &Panel,
    target: Target,
    dir: String,
    files: Arc<Vec<PathBuf>>,
    job: &Arc<Job>,
) -> Result<bool, String> {
    let existing = blocking({
        let (target, dir, files, job) = (target.clone(), dir.clone(), files.clone(), job.clone());
        move || target.existing(&dir, &files, &job)
    })
    .await?;
    if !existing.is_empty() && !panel.confirm_overwrite(&existing).await {
        return Ok(false);
    }
    let job = job.clone();
    blocking(move || target.send(&dir, &files, &job)).await?;
    Ok(true)
}

/// Fenster zum Durchblättern des Servers und Herunterladen.
struct Browser {
    panel: Rc<Panel>,
    target: Target,
    path: gtk::Entry,
    /// Zuletzt geladener Ordner, unabhängig vom Text im Eingabefeld.
    current: RefCell<String>,
    entries: RefCell<Vec<Entry>>,
    /// Namen für die Anzeige, gleiche Reihenfolge wie `entries`.
    names: gtk::StringList,
    selection: gtk::MultiSelection,
    loaded: Cell<bool>,
}

pub fn download(parent: &gtk::ApplicationWindow, title: &str, target: Target) {
    let panel = Panel::new(parent, &format!("Herunterladen von „{title}“"), "Herunterladen");
    panel.dialog.set_default_size(560, 560);

    let up = gtk::Button::builder()
        .icon_name("go-up-symbolic")
        .tooltip_text("Übergeordneter Ordner")
        .build();
    let path = gtk::Entry::builder()
        .placeholder_text("Ordner auf dem Server")
        .hexpand(true)
        .build();
    let bar = gtk::Box::builder().spacing(6).build();
    bar.append(&up);
    bar.append(&path);
    panel.content.append(&bar);

    let names = gtk::StringList::new(&[]);
    let selection = gtk::MultiSelection::new(Some(names.clone()));
    let view = gtk::ListView::builder().model(&selection).build();
    let scroller = gtk::ScrolledWindow::builder()
        .child(&view)
        .has_frame(true)
        .vexpand(true)
        .build();
    panel.content.append(&scroller);
    let hint = text("Doppelklick öffnet einen Ordner. Mit Strg oder Umschalt mehrere auswählen.");
    hint.add_css_class("dim-label");
    panel.content.append(&hint);
    panel
        .inputs
        .borrow_mut()
        .extend([bar.upcast::<gtk::Widget>(), scroller.upcast()]);

    let browser = Rc::new(Browser {
        panel: panel.clone(),
        target,
        path,
        current: RefCell::default(),
        entries: RefCell::default(),
        names,
        selection,
        loaded: Cell::new(false),
    });
    view.set_factory(Some(&browser.row_factory()));
    view.connect_activate({
        let browser = Rc::downgrade(&browser);
        move |_, index| {
            if let Some(browser) = browser.upgrade() {
                browser.open_entry(index);
            }
        }
    });
    browser.selection.connect_selection_changed({
        let browser = Rc::downgrade(&browser);
        move |_, _, _| {
            if let Some(browser) = browser.upgrade() {
                browser.update_action();
            }
        }
    });
    up.connect_clicked({
        let browser = Rc::downgrade(&browser);
        move |_| {
            if let Some(browser) = browser.upgrade() {
                let parent = format!("{}/..", browser.current.borrow());
                browser.load(parent);
            }
        }
    });
    browser.path.connect_activate({
        let browser = Rc::downgrade(&browser);
        move |path| {
            if let Some(browser) = browser.upgrade() {
                browser.load(path.text().trim().to_string());
            }
        }
    });
    panel.action.connect_clicked({
        let browser = Rc::downgrade(&browser);
        move |_| {
            if let Some(browser) = browser.upgrade() {
                glib::spawn_future_local(async move { browser.download().await });
            }
        }
    });
    // Wie beim Gerüst: Das Fenster hält den Browser am Leben.
    panel.dialog.connect_close_request({
        let browser = browser.clone();
        move |_| {
            browser.loaded.set(false);
            glib::Propagation::Proceed
        }
    });
    panel.present();
    browser.load(String::new());
}

impl Browser {
    fn row_factory(self: &Rc<Self>) -> gtk::SignalListItemFactory {
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(|_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let row = gtk::Box::builder().spacing(8).build();
            row.append(&gtk::Image::new());
            row.append(
                &gtk::Label::builder()
                    .xalign(0.0)
                    .ellipsize(pango::EllipsizeMode::Middle)
                    .build(),
            );
            item.set_child(Some(&row));
        });
        let browser = Rc::downgrade(self);
        factory.connect_bind(move |_, item| {
            let (Some(browser), Some(item)) =
                (browser.upgrade(), item.downcast_ref::<gtk::ListItem>())
            else {
                return;
            };
            let entries = browser.entries.borrow();
            let Some(entry) = entries.get(item.position() as usize) else {
                return;
            };
            let icon = item.child().and_then(|row| row.first_child());
            let label = icon.as_ref().and_then(|icon| icon.next_sibling());
            if let Some(icon) = icon.and_downcast::<gtk::Image>() {
                icon.set_icon_name(Some(if entry.is_dir {
                    "folder-symbolic"
                } else {
                    "text-x-generic-symbolic"
                }));
            }
            if let Some(label) = label.and_downcast::<gtk::Label>() {
                label.set_label(&entry.name);
            }
        });
        factory
    }

    fn open_entry(self: &Rc<Self>, index: u32) {
        let entry = self.entries.borrow().get(index as usize).cloned();
        if let Some(entry) = entry.filter(|e| e.is_dir) {
            let path = format!("{}/{}", self.current.borrow(), entry.name);
            self.load(path);
        }
    }

    fn selected(&self) -> Vec<String> {
        let entries = self.entries.borrow();
        entries
            .iter()
            .enumerate()
            .filter(|(i, _)| self.selection.is_selected(*i as u32))
            .map(|(_, entry)| entry.name.clone())
            .collect()
    }

    fn update_action(&self) {
        let idle = self.panel.running.borrow().is_none();
        self.panel
            .action
            .set_sensitive(idle && self.loaded.get() && !self.selection.selection().is_empty());
    }

    fn load(self: &Rc<Self>, path: String) {
        let browser = self.clone();
        glib::spawn_future_local(async move {
            let panel = &browser.panel;
            let job = panel.begin("Ordner wird gelesen …");
            let result = blocking({
                let target = browser.target.clone();
                let job = job.clone();
                move || target.list(&path, &job)
            })
            .await;
            panel.end();
            match result {
                Ok(listing) => browser.show(listing),
                Err(message) => panel.show_status(&message, true),
            }
            browser.update_action();
        });
    }

    fn show(&self, listing: Listing) {
        self.path.set_text(&listing.path);
        // `/` würde beim Anhängen von Namen zu `//`.
        self.current
            .replace(listing.path.trim_end_matches('/').to_string());
        let names: Vec<String> = listing.entries.iter().map(|e| e.name.clone()).collect();
        // Erst die Einträge: Das Füllen der Liste greift sofort darauf zu.
        self.entries.replace(listing.entries);
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        self.names.splice(0, self.names.n_items(), &names);
        self.selection.unselect_all();
        self.loaded.set(true);
        self.panel.show_status(
            &match (names.len(), listing.hidden) {
                (0, 0) => "Dieser Ordner ist leer.".to_string(),
                (_, 0) => String::new(),
                (_, n) => format!("{n} Einträge mit nicht darstellbaren Namen ausgeblendet."),
            },
            false,
        );
    }

    async fn download(&self) {
        let names = self.selected();
        if names.is_empty() {
            return;
        }
        let chooser = gtk::FileDialog::builder()
            .title("Speichern in")
            .accept_label("Hier speichern")
            .build();
        if let Some(downloads) = glib::user_special_dir(glib::UserDirectory::Downloads) {
            chooser.set_initial_folder(Some(&gio::File::for_path(downloads)));
        }
        let folder = chooser.select_folder_future(Some(&self.panel.dialog)).await;
        let Some(local_dir) = folder.ok().and_then(|f| f.path()) else {
            return; // abgebrochen
        };
        let existing = transfer::local_existing(&local_dir, &names);
        if !existing.is_empty() && !self.panel.confirm_overwrite(&existing).await {
            return;
        }

        let job = self.panel.begin("Übertragung wird gestartet …");
        // Vom Wurzelverzeichnis ist nur der Schrägstrich abgeschnitten.
        let dir = match self.current.borrow().as_str() {
            "" => "/".to_string(),
            path => path.to_string(),
        };
        let result = blocking({
            let (target, job) = (self.target.clone(), job.clone());
            let local_dir = local_dir.clone();
            move || target.receive(&dir, &names, &local_dir, &job)
        })
        .await;
        self.panel.end();
        self.update_action();
        let done = match &result {
            Ok(stored) if !stored.is_empty() => format!(
                "Gespeichert in {}: {}",
                local_dir.display(),
                shorten(stored.iter().map(String::as_str), ", ")
            ),
            _ => "Nichts heruntergeladen.".to_string(),
        };
        self.panel.show_result(&result.map(|_| true), &done, &job);
    }
}
