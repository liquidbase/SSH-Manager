mod ssh_config;
mod transfer;
mod transfer_ui;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::rc::Rc;

use gtk::{gdk, gio, glib, pango, prelude::*};
use ssh_config::Host;
use vte::prelude::*;

const APP_ID: &str = "local.ssh_manager.SshManager";
const DEFAULT_WIDTH: i32 = 1200;
const DEFAULT_HEIGHT: i32 = 750;

/// Eine SSH-Sitzung, dargestellt als ein Tab.
struct Session {
    alias: RefCell<String>,
    /// Unterscheidet mehrere Tabs derselben Verbindung.
    number: usize,
    label: gtk::Label,
    /// Socket, über den Uploads die angemeldete Verbindung mitbenutzen.
    control_path: PathBuf,
    terminal: vte::Terminal,
    page: gtk::ScrolledWindow,
    running: Cell<bool>,
}

struct App {
    window: gtk::ApplicationWindow,
    list: gtk::ListBox,
    /// Zeigt den Hinweistext oder, sobald Tabs offen sind, das Notebook.
    stack: gtk::Stack,
    tabs: gtk::Notebook,
    /// Knopf in der Titelleiste, solange die Tab-Leiste ausgeblendet ist.
    header_new_tab: gtk::MenuButton,
    /// Auswahl der Verbindungen für einen neuen Tab.
    host_menu: gio::Menu,
    transfer_button: gtk::MenuButton,
    ssh_dir: PathBuf,
    control_dir: PathBuf,
    session_count: Cell<usize>,
    hosts: RefCell<Vec<Host>>,
    /// Statussymbole der Listeneinträge, je Verbindungsname.
    icons: RefCell<HashMap<String, gtk::Image>>,
    /// Alle offenen Tabs in der Reihenfolge, in der sie geöffnet wurden.
    sessions: RefCell<Vec<Rc<Session>>>,
}

fn main() -> glib::ExitCode {
    let app = gtk::Application::builder().application_id(APP_ID).build();
    app.connect_activate(|app| match app.active_window() {
        Some(window) => window.present(),
        None => build_window(app),
    });
    let code = app.run();
    // Laufende Übertragungen räumen noch ihre Zwischenordner auf.
    transfer::shutdown();
    code
}

fn build_window(application: &gtk::Application) {
    // Das Standard-Theme färbt Knöpfe in markierten Zeilen weiß auf hellgrau.
    let css = gtk::CssProvider::new();
    css.load_from_string(".navigation-sidebar row:selected button.flat { color: inherit; }");
    gtk::style_context_add_provider_for_display(
        &gdk::Display::default().expect("GTK läuft ohne Display"),
        &css,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );

    let list = gtk::ListBox::builder()
        .css_classes(["navigation-sidebar"])
        .build();
    let empty = gtk::Label::builder()
        .label("Keine Verbindungen vorhanden.\nMit „+“ eine neue anlegen.")
        .justify(gtk::Justification::Center)
        .wrap(true)
        .margin_top(24)
        .css_classes(["dim-label"])
        .build();
    list.set_placeholder(Some(&empty));
    let sidebar = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&list)
        .width_request(150)
        .build();

    let stack = gtk::Stack::builder().hexpand(true).vexpand(true).build();
    stack.add_child(
        &gtk::Label::builder()
            .label("Links eine Verbindung auswählen")
            .css_classes(["dim-label"])
            .build(),
    );
    let host_menu = gio::Menu::new();
    let tabs = gtk::Notebook::builder()
        .scrollable(true)
        .show_border(false)
        .show_tabs(false)
        .focusable(false) // die Tastatur soll beim Terminal bleiben
        .build();
    tabs.set_action_widget(&new_tab_button("list-add-symbolic", &host_menu), gtk::PackType::End);
    stack.add_child(&tabs);

    // Beide Seiten wachsen mit, dadurch bleibt das Verhältnis 1/4 zu 3/4 beim
    // Ändern der Fenstergröße erhalten. Der Trenner ist verschiebbar.
    let paned = gtk::Paned::builder()
        .start_child(&sidebar)
        .end_child(&stack)
        .resize_start_child(true)
        .resize_end_child(true)
        .shrink_start_child(false)
        .shrink_end_child(false)
        .position(DEFAULT_WIDTH / 4)
        .build();

    let add = gtk::Button::builder()
        .icon_name("list-add-symbolic")
        .tooltip_text("Neue Verbindung")
        .build();
    let reload = gtk::Button::builder()
        .icon_name("view-refresh-symbolic")
        .tooltip_text("Liste neu laden")
        .build();
    let header = gtk::HeaderBar::new();
    header.pack_start(&add);
    header.pack_start(&reload);
    let header_new_tab = new_tab_button("tab-new-symbolic", &host_menu);
    header.pack_end(&header_new_tab);
    let transfer_menu = gio::Menu::new();
    transfer_menu.append(Some("Dateien hochladen …"), Some("win.upload-files"));
    transfer_menu.append(Some("Ordner hochladen …"), Some("win.upload-folders"));
    transfer_menu.append(Some("Herunterladen …"), Some("win.download"));
    let transfer_button = gtk::MenuButton::builder()
        .icon_name("document-send-symbolic")
        .tooltip_text("Dateien übertragen")
        .menu_model(&transfer_menu)
        .sensitive(false)
        .build();
    header.pack_end(&transfer_button);

    let window = gtk::ApplicationWindow::builder()
        .application(application)
        .title("SSH-Manager")
        .default_width(DEFAULT_WIDTH)
        .default_height(DEFAULT_HEIGHT)
        .titlebar(&header)
        .child(&paned)
        .build();

    let app = Rc::new(App {
        window,
        list,
        stack,
        tabs,
        header_new_tab,
        host_menu,
        transfer_button,
        ssh_dir: glib::home_dir().join(".ssh"),
        control_dir: glib::user_runtime_dir().join("ssh-manager"),
        session_count: Cell::new(0),
        hosts: RefCell::default(),
        icons: RefCell::default(),
        sessions: RefCell::default(),
    });

    app.list.connect_row_activated({
        let app = app.clone();
        move |_, row| app.open(row.index() as usize)
    });
    add.connect_clicked({
        let app = app.clone();
        move |_| app.show_host_dialog(None)
    });
    reload.connect_clicked({
        let app = app.clone();
        move |_| app.reload()
    });

    type Handler = fn(&Rc<App>);
    let handlers: [(&str, Handler); 3] = [
        ("upload-files", |app| app.choose_uploads(false)),
        ("upload-folders", |app| app.choose_uploads(true)),
        ("download", App::show_download),
    ];
    for (name, handler) in handlers {
        let action = gio::SimpleAction::new(name, None);
        let app_ref = app.clone();
        action.connect_activate(move |_, _| handler(&app_ref));
        app.window.add_action(&action);
    }
    let new_tab = gio::SimpleAction::new("new-tab", Some(glib::VariantTy::STRING));
    new_tab.connect_activate({
        let app = app.clone();
        move |_, alias| {
            if let Some(alias) = alias.and_then(|a| a.str()) {
                app.open_tab(alias);
            }
        }
    });
    app.window.add_action(&new_tab);
    app.tabs.connect_switch_page({
        let app = app.clone();
        move |_, page, _| app.tab_shown(page)
    });
    app.add_tab_shortcuts();
    app.window.connect_close_request({
        let app = app.clone();
        move |_| app.confirm_quit()
    });

    app.reload();
    app.window.present();
}

impl Session {
    fn title(&self) -> String {
        match self.number {
            1 => self.alias.borrow().clone(),
            n => format!("{} ({n})", self.alias.borrow()),
        }
    }

    fn set_running(&self, running: bool) {
        self.running.set(running);
        let classes: &[&str] = if running { &[] } else { &["dim-label"] };
        self.label.set_css_classes(classes);
    }
}

impl App {
    fn reload(self: &Rc<Self>) {
        let hosts = match ssh_config::load(&self.ssh_dir) {
            Ok(hosts) => hosts,
            Err(e) => {
                gtk::AlertDialog::builder()
                    .message("SSH-Konfiguration nicht lesbar")
                    .detail(e.to_string())
                    .build()
                    .show(Some(&self.window));
                return;
            }
        };
        let selected = self
            .list
            .selected_row()
            .and_then(|row| Some(self.hosts.borrow().get(row.index() as usize)?.alias.clone()));

        // Nicht `remove_all`: Das würde auch den Platzhaltertext entfernen.
        while let Some(row) = self.list.row_at_index(0) {
            self.list.remove(&row);
        }
        self.icons.borrow_mut().clear();
        self.host_menu.remove_all();
        for host in &hosts {
            let (row, icon, edit) = host_row(host);
            edit.connect_clicked({
                let app = Rc::downgrade(self);
                let host = host.clone();
                move |_| {
                    if let Some(app) = app.upgrade() {
                        app.show_host_dialog(Some(host.clone()));
                    }
                }
            });
            self.list.append(&row);
            // Ein einzelner Unterstrich würde in Menüs ein Tastenkürzel markieren.
            let item = gio::MenuItem::new(Some(&host.alias.replace('_', "__")), None);
            item.set_action_and_target_value(Some("win.new-tab"), Some(&host.alias.to_variant()));
            self.host_menu.append_item(&item);
            if selected.as_ref() == Some(&host.alias) {
                self.list.select_row(Some(&row));
            }
            self.icons.borrow_mut().insert(host.alias.clone(), icon);
            self.update_icon(&host.alias);
        }
        self.hosts.replace(hosts);
        if let Some(session) = self.current() {
            self.select_host(&session.alias.borrow());
        }
    }

    fn select_host(&self, alias: &str) {
        let index = self.hosts.borrow().iter().position(|h| h.alias == alias);
        let row = index.and_then(|i| self.list.row_at_index(i as i32));
        self.list.select_row(row.as_ref());
    }

    /// Aktualisiert, was vom Zustand der Sitzungen abhängt.
    fn update_icon(&self, alias: &str) {
        self.transfer_button
            .set_sensitive(self.current().is_some_and(|s| s.running.get()));
        let running = self
            .sessions
            .borrow()
            .iter()
            .any(|s| *s.alias.borrow() == alias && s.running.get());
        if let Some(icon) = self.icons.borrow().get(alias) {
            icon.set_css_classes(&[if running { "success" } else { "dim-label" }]);
            icon.set_tooltip_text(Some(if running { "Sitzung offen" } else { "Keine Sitzung" }));
        }
    }

    fn session_for(&self, page: &gtk::Widget) -> Option<Rc<Session>> {
        let sessions = self.sessions.borrow();
        sessions
            .iter()
            .find(|s| s.page.upcast_ref::<gtk::Widget>() == page)
            .cloned()
    }

    fn current(&self) -> Option<Rc<Session>> {
        self.session_for(&self.tabs.nth_page(self.tabs.current_page())?)
    }

    /// Klick auf eine Verbindung: zeigt ihren Tab, öffnet einen, falls es noch
    /// keinen gibt, und verbindet neu, falls die Sitzung beendet ist.
    fn open(self: &Rc<Self>, index: usize) {
        let Some(alias) = self.hosts.borrow().get(index).map(|h| h.alias.clone()) else {
            return;
        };
        let matches = |s: &Rc<Session>| *s.alias.borrow() == alias;
        let existing = self
            .current()
            .filter(matches)
            .or_else(|| self.sessions.borrow().iter().find(|s| matches(s)).cloned());
        let Some(session) = existing else {
            self.open_tab(&alias);
            return;
        };
        if !session.running.get() {
            self.connect(&session);
        }
        self.tabs.set_current_page(self.tabs.page_num(&session.page));
        session.terminal.grab_focus();
    }

    /// Öffnet immer einen neuen Tab, auch wenn die Verbindung schon offen ist.
    fn open_tab(self: &Rc<Self>, alias: &str) {
        let session = self.create_session(alias);
        self.connect(&session);
        self.tabs.set_current_page(self.tabs.page_num(&session.page));
    }

    /// Schließt den Tab, bei offener Verbindung erst nach Rückfrage. Was auf dem
    /// Server gerade läuft, ist lokal nicht erkennbar, daher zählt jede.
    fn request_close_tab(self: &Rc<Self>, session: &Rc<Session>) {
        if !session.running.get() {
            self.close_tab(session);
            return;
        }
        let app = self.clone();
        let session = session.clone();
        confirm(
            &self.window,
            &format!("Tab „{}“ schließen?", session.title()),
            "Die Verbindung ist noch offen. Laufende Prozesse auf dem Server, \
             z. B. Updates, können dadurch abgebrochen werden.",
            "Tab schließen",
            move || app.close_tab(&session),
        );
    }

    fn confirm_quit(&self) -> glib::Propagation {
        let open: Vec<String> = self
            .sessions
            .borrow()
            .iter()
            .filter(|s| s.running.get())
            .map(|s| s.title())
            .collect();
        if open.is_empty() {
            return glib::Propagation::Proceed;
        }
        let window = self.window.clone();
        confirm(
            &self.window,
            "SSH-Manager beenden?",
            &format!(
                "Noch offene Verbindungen: {}. Laufende Prozesse auf den Servern, \
                 z. B. Updates, können dadurch abgebrochen werden.",
                open.join(", ")
            ),
            "Beenden",
            // `destroy` statt `close`, sonst käme die Rückfrage erneut.
            move || window.destroy(),
        );
        glib::Propagation::Stop
    }

    fn close_tab(&self, session: &Session) {
        self.sessions.borrow_mut().retain(|s| s.page != session.page);
        // Mit dem Terminal schließt sich das PTY, dadurch beendet sich ssh.
        self.tabs.remove_page(self.tabs.page_num(&session.page));
        self.update_icon(&session.alias.borrow());
        self.update_tab_bar();
    }

    fn update_tab_bar(&self) {
        let count = self.tabs.n_pages();
        self.tabs.set_show_tabs(count > 1);
        self.header_new_tab.set_visible(count <= 1);
        if count == 0 {
            if let Some(hint) = self.stack.first_child() {
                self.stack.set_visible_child(&hint);
            }
            self.window.set_title(Some("SSH-Manager"));
            self.list.unselect_all();
        } else {
            self.stack.set_visible_child(&self.tabs);
        }
    }

    /// Gleicht Titel, Auswahl und Fokus an den gerade gezeigten Tab an.
    fn tab_shown(&self, page: &gtk::Widget) {
        let Some(session) = self.session_for(page) else {
            return;
        };
        self.select_host(&session.alias.borrow());
        self.transfer_button.set_sensitive(session.running.get());
        self.window
            .set_title(Some(&format!("{} – SSH-Manager", session.title())));
        // Erst nach dem Umschalten ist das Terminal sichtbar und fokussierbar.
        let terminal = session.terminal.clone();
        glib::idle_add_local_once(move || {
            terminal.grab_focus();
        });
    }

    fn free_number(&self, alias: &str) -> usize {
        let sessions = self.sessions.borrow();
        let used = |n: usize| {
            sessions
                .iter()
                .any(|s| *s.alias.borrow() == alias && s.number == n)
        };
        (1..).find(|n| !used(*n)).unwrap_or(1)
    }

    fn rename_sessions(&self, old: &str, new: &str) {
        for session in self.sessions.borrow().iter() {
            if *session.alias.borrow() == old {
                session.alias.replace(new.to_string());
                session.label.set_label(&session.title());
            }
        }
        if let Some(session) = self.current() {
            self.window
                .set_title(Some(&format!("{} – SSH-Manager", session.title())));
        }
    }

    /// Strg+Tab und Strg+Umschalt+Tab wechseln, Strg+Umschalt+T öffnet einen
    /// weiteren Tab der aktuellen Verbindung, Strg+Umschalt+W schließt ihn.
    fn add_tab_shortcuts(self: &Rc<Self>) {
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let app = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, state| {
            if !state.contains(gdk::ModifierType::CONTROL_MASK) {
                return glib::Propagation::Proceed;
            }
            let Some(app) = app.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let Some(session) = app.current() else {
                return glib::Propagation::Proceed;
            };
            let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
            match key.to_lower() {
                gdk::Key::Tab | gdk::Key::ISO_Left_Tab => {
                    let count = app.tabs.n_pages();
                    let index = app.tabs.page_num(&session.page).unwrap_or(0);
                    let step = if shift { count - 1 } else { 1 };
                    app.tabs.set_current_page(Some((index + step) % count));
                }
                gdk::Key::t if shift => {
                    let alias = session.alias.borrow().clone();
                    app.open_tab(&alias);
                }
                gdk::Key::w if shift => app.request_close_tab(&session),
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        self.window.add_controller(keys);
    }

    fn create_session(self: &Rc<Self>, alias: &str) -> Rc<Session> {
        let terminal = vte::Terminal::builder()
            .scrollback_lines(10_000)
            .hexpand(true)
            .vexpand(true)
            .build();
        add_clipboard_shortcuts(&terminal);
        let page = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&terminal)
            .build();

        terminal.connect_child_exited({
            let app = Rc::downgrade(self);
            move |terminal, _| {
                terminal.feed(
                    "\r\n\x1b[33m[Verbindung beendet – links anklicken zum Neuverbinden]\x1b[0m\r\n"
                        .as_bytes(),
                );
                if let Some(app) = app.upgrade() {
                    app.set_stopped(terminal);
                }
            }
        });

        let label = gtk::Label::new(None);
        let close = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text("Tab schließen")
            .focusable(false)
            .css_classes(["flat"])
            .build();
        let tab = gtk::Box::builder().spacing(6).build();
        tab.append(&label);
        tab.append(&close);

        let session = Rc::new(Session {
            alias: RefCell::new(alias.to_string()),
            number: self.free_number(alias),
            control_path: self.new_control_path(),
            label,
            terminal,
            page,
            running: Cell::new(false),
        });
        session.label.set_label(&session.title());
        close.connect_clicked({
            let app = Rc::downgrade(self);
            let session = Rc::downgrade(&session);
            move |_| {
                if let (Some(app), Some(session)) = (app.upgrade(), session.upgrade()) {
                    app.request_close_tab(&session);
                }
            }
        });
        self.accept_drops(&session);
        // Erst eintragen: Das Anhängen des ersten Tabs löst `tab_shown` aus.
        self.sessions.borrow_mut().push(session.clone());
        self.tabs.append_page(&session.page, Some(&tab));
        self.tabs.set_tab_reorderable(&session.page, true);
        self.update_tab_bar();
        session
    }

    fn new_control_path(&self) -> PathBuf {
        let count = self.session_count.get() + 1;
        self.session_count.set(count);
        self.control_dir
            .join(format!("{}-{count}", std::process::id()))
    }

    fn set_stopped(&self, terminal: &vte::Terminal) {
        let session = self
            .sessions
            .borrow()
            .iter()
            .find(|s| s.terminal == *terminal)
            .cloned();
        // Fehlt die Sitzung, wurde ihr Tab bereits geschlossen.
        if let Some(session) = session {
            session.set_running(false);
            self.update_icon(&session.alias.borrow());
        }
    }

    fn connect(self: &Rc<Self>, session: &Session) {
        let alias = session.alias.borrow().clone();
        session.set_running(true);
        self.update_icon(&alias);
        session.terminal.reset(true, false);

        let mut command = vec!["ssh"];
        let control_path = transfer::control_path_option(&session.control_path);
        // Nur der eigene Benutzer darf an die Sockets. Klappt das Anlegen nicht,
        // funktioniert das Terminal trotzdem, nur das Hochladen nicht.
        let created = fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.control_dir);
        if created.is_ok() {
            // Rest einer abgestürzten Sitzung mit derselben Prozessnummer.
            let _ = fs::remove_file(&session.control_path);
            command.extend(["-o", "ControlMaster=yes", "-o", "ControlPersist=no"]);
            command.extend(["-o", &control_path]);
        }
        command.extend(["--", &alias]);

        let app = Rc::downgrade(self);
        let terminal = session.terminal.clone();
        session.terminal.spawn_async(
            vte::PtyFlags::DEFAULT,
            None,
            &command,
            &[],
            glib::SpawnFlags::SEARCH_PATH,
            || {},
            -1,
            gio::Cancellable::NONE,
            move |result| {
                if let Err(e) = result {
                    terminal.feed(format!("ssh konnte nicht gestartet werden: {e}\r\n").as_bytes());
                    if let Some(app) = app.upgrade() {
                        app.set_stopped(&terminal);
                    }
                }
            },
        );
    }

    /// Verbindung für eine Übertragung, oder ein Hinweis, falls noch keine
    /// Anmeldung stattgefunden hat.
    fn transfer_target(&self, session: &Session) -> Option<transfer::Target> {
        // Sonst bliebe der Fokus auf dem Menüknopf statt im Terminal.
        session.terminal.grab_focus();
        if session.running.get() && session.control_path.exists() {
            return Some(transfer::Target {
                alias: session.alias.borrow().clone(),
                control_path: session.control_path.clone(),
            });
        }
        gtk::AlertDialog::builder()
            .modal(true)
            .message("Nicht verbunden")
            .detail("Bitte zuerst im Terminal die Anmeldung abschließen.")
            .build()
            .show(Some(&self.window));
        None
    }

    fn choose_uploads(self: &Rc<Self>, folders: bool) {
        let Some(session) = self.current() else { return };
        if self.transfer_target(&session).is_none() {
            return;
        }
        let dialog = gtk::FileDialog::builder()
            .title(format!("Auswählen für „{}“", session.title()))
            .accept_label("Auswählen")
            .build();
        let app = self.clone();
        let chosen = move |result: Result<gio::ListModel, glib::Error>| {
            let Ok(list) = result else { return }; // abgebrochen
            let files = list
                .iter::<gio::File>()
                .filter_map(|file| file.ok()?.path())
                .collect();
            app.upload(&session, files);
        };
        if folders {
            dialog.select_multiple_folders(Some(&self.window), gio::Cancellable::NONE, chosen);
        } else {
            dialog.open_multiple(Some(&self.window), gio::Cancellable::NONE, chosen);
        }
    }

    fn upload(&self, session: &Session, files: Vec<PathBuf>) {
        if files.is_empty() {
            return;
        }
        if let Some(target) = self.transfer_target(session) {
            transfer_ui::upload(&self.window, &session.title(), target, files);
        }
    }

    fn show_download(self: &Rc<Self>) {
        let Some(session) = self.current() else { return };
        if let Some(target) = self.transfer_target(&session) {
            transfer_ui::download(&self.window, &session.title(), target);
        }
    }

    /// Dateien und Ordner aus dem Dateimanager auf ein Terminal ziehen.
    fn accept_drops(self: &Rc<Self>, session: &Rc<Session>) {
        let drop = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
        // Vor dem Terminal, das sonst nur die Pfade als Text einfügt.
        drop.set_propagation_phase(gtk::PropagationPhase::Capture);
        let app = Rc::downgrade(self);
        let weak = Rc::downgrade(session);
        drop.connect_drop(move |_, value, _, _| {
            let (Some(app), Some(session)) = (app.upgrade(), weak.upgrade()) else {
                return false;
            };
            let Ok(list) = value.get::<gdk::FileList>() else {
                return false;
            };
            let files = list.files().iter().filter_map(|f| f.path()).collect();
            // Erst den Ziehvorgang abschließen, dann das Fenster öffnen.
            glib::idle_add_local_once(move || app.upload(&session, files));
            true
        });
        session.page.add_controller(drop);
    }

    /// Dialog zum Anlegen oder, wenn `existing` gesetzt ist, zum Bearbeiten.
    fn show_host_dialog(self: &Rc<Self>, existing: Option<Host>) {
        let grid = gtk::Grid::builder()
            .row_spacing(10)
            .column_spacing(12)
            .margin_top(18)
            .margin_bottom(18)
            .margin_start(18)
            .margin_end(18)
            .build();
        let field = |row: i32, label: &str, hint: &str, value: Option<&str>| {
            let entry = gtk::Entry::builder()
                .placeholder_text(hint)
                .text(value.unwrap_or_default())
                .hexpand(true)
                .activates_default(true)
                .build();
            let label = gtk::Label::builder().label(label).xalign(1.0).build();
            grid.attach(&label, 0, row, 1, 1);
            grid.attach(&entry, 1, row, 1, 1);
            entry
        };
        let old = existing.clone().unwrap_or_default();
        let alias = field(0, "Name", "z. B. webserver", Some(&old.alias));
        let hostname = field(1, "Adresse", "Hostname oder IP", old.hostname.as_deref());
        let user = field(2, "Benutzer", "optional", old.user.as_deref());
        let port_text = old.port.map(|p| p.to_string());
        let port = field(3, "Port", "22", port_text.as_deref());
        let identity = field(4, "SSH-Key", "optional, privater Schlüssel", old.identity.as_deref());
        let browse = gtk::Button::builder()
            .icon_name("document-open-symbolic")
            .tooltip_text("SSH-Key auswählen")
            .build();
        grid.attach(&browse, 2, 4, 1, 1);

        let error = gtk::Label::builder()
            .wrap(true)
            .xalign(0.0)
            .css_classes(["error"])
            .visible(false)
            .build();
        grid.attach(&error, 0, 5, 3, 1);

        let cancel = gtk::Button::with_label("Abbrechen");
        let save = gtk::Button::builder()
            .label("Speichern")
            .css_classes(["suggested-action"])
            .build();
        let header = gtk::HeaderBar::builder().show_title_buttons(false).build();
        header.pack_start(&cancel);
        header.pack_end(&save);

        let dialog = gtk::Window::builder()
            .title(if existing.is_some() { "Verbindung bearbeiten" } else { "Neue Verbindung" })
            .transient_for(&self.window)
            .modal(true)
            .default_width(480)
            .titlebar(&header)
            .child(&grid)
            .default_widget(&save)
            .build();

        if let Some(host) = &existing {
            let delete = gtk::Button::builder()
                .label("Verbindung löschen")
                .halign(gtk::Align::Start)
                .css_classes(["destructive-action"])
                .build();
            grid.attach(&delete, 0, 6, 3, 1);
            let app = self.clone();
            let alias = host.alias.clone();
            let dialog = dialog.downgrade();
            let error = error.clone();
            delete.connect_clicked(move |_| {
                let Some(dialog) = dialog.upgrade() else { return };
                let (app, alias, error) = (app.clone(), alias.clone(), error.clone());
                confirm(
                    &dialog.clone(),
                    &format!("Verbindung „{alias}“ löschen?"),
                    "Der Eintrag wird aus ~/.ssh/config entfernt. SSH-Keys und \
                     bereits geöffnete Tabs bleiben bestehen.",
                    "Löschen",
                    move || match ssh_config::remove(&app.ssh_dir, &alias) {
                        Ok(()) => {
                            app.reload();
                            dialog.close();
                        }
                        Err(message) => {
                            error.set_label(&message);
                            error.set_visible(true);
                        }
                    },
                );
            });
        }
        browse.connect_clicked({
            let dialog = dialog.downgrade();
            let identity = identity.clone();
            let ssh_dir = gio::File::for_path(&self.ssh_dir);
            move |_| {
                let identity = identity.clone();
                gtk::FileDialog::builder()
                    .title("Privaten SSH-Key auswählen")
                    .initial_folder(&ssh_dir)
                    .build()
                    .open(dialog.upgrade().as_ref(), gio::Cancellable::NONE, move |result| {
                        // Abbrechen liefert ebenfalls einen Fehler, dann bleibt alles wie es ist.
                        if let Some(path) = result.ok().and_then(|file| file.path()) {
                            // `%` leitet in der Konfiguration Platzhalter ein.
                            identity.set_text(&path.to_string_lossy().replace('%', "%%"));
                        }
                    });
            }
        });
        cancel.connect_clicked({
            let dialog = dialog.downgrade();
            move |_| {
                if let Some(dialog) = dialog.upgrade() {
                    dialog.close();
                }
            }
        });
        save.connect_clicked({
            let app = self.clone();
            let dialog = dialog.downgrade();
            move |_| {
                let text = |entry: &gtk::Entry| entry.text().trim().to_string();
                let optional = |entry: &gtk::Entry| Some(text(entry)).filter(|t| !t.is_empty());
                let result = match optional(&port).map(|p| p.parse::<u16>()).transpose() {
                    Err(_) => Err("Der Port ist ungültig.".to_string()),
                    Ok(port) => app.save_host(
                        existing.as_ref(),
                        &Host {
                            alias: text(&alias),
                            hostname: optional(&hostname),
                            user: optional(&user),
                            port,
                            identity: optional(&identity),
                        },
                    ),
                };
                match (result, dialog.upgrade()) {
                    (Ok(()), Some(dialog)) => dialog.close(),
                    (Err(message), _) => {
                        error.set_label(&message);
                        error.set_visible(true);
                    }
                    _ => {}
                }
            }
        });
        dialog.present();
    }

    fn save_host(self: &Rc<Self>, old: Option<&Host>, host: &Host) -> Result<(), String> {
        host.validate()?;
        // Unveränderte Pfade nicht prüfen: Sie können ssh-Platzhalter enthalten.
        if let Some(identity) = &host.identity
            && old.and_then(|o| o.identity.as_ref()) != Some(identity)
        {
            ssh_config::check_identity(identity, &glib::home_dir())?;
        }
        let renamed = old.is_none_or(|o| o.alias != host.alias);
        let hosts = ssh_config::load(&self.ssh_dir).map_err(|e| e.to_string())?;
        if renamed && hosts.iter().any(|h| h.alias == host.alias) {
            return Err(format!("„{}“ gibt es bereits.", host.alias));
        }
        match old {
            Some(old) => {
                ssh_config::update(&self.ssh_dir, old, host)?;
                self.rename_sessions(&old.alias, &host.alias);
            }
            None => ssh_config::add(&self.ssh_dir, host)?,
        }
        self.reload();
        Ok(())
    }
}

/// Rückfrage vor einer Aktion. Enter und Escape brechen ab.
fn confirm(
    parent: &impl IsA<gtk::Window>,
    message: &str,
    detail: &str,
    action: &str,
    on_confirm: impl FnOnce() + 'static,
) {
    gtk::AlertDialog::builder()
        .modal(true)
        .message(message)
        .detail(detail)
        .buttons(["Abbrechen", action])
        .cancel_button(0)
        .default_button(0)
        .build()
        .choose(Some(parent), gio::Cancellable::NONE, move |answer| {
            if answer == Ok(1) {
                on_confirm();
            }
        });
}

fn new_tab_button(icon: &str, menu: &gio::Menu) -> gtk::MenuButton {
    gtk::MenuButton::builder()
        .icon_name(icon)
        .tooltip_text("Neuer Tab")
        .menu_model(menu)
        .css_classes(["flat"])
        .build()
}

fn host_row(host: &Host) -> (gtk::ListBoxRow, gtk::Image, gtk::Button) {
    let label = |text: &str, classes: &[&str]| {
        gtk::Label::builder()
            .label(text)
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::End)
            .css_classes(classes)
            .build()
    };
    let texts = gtk::Box::new(gtk::Orientation::Vertical, 2);
    texts.set_hexpand(true);
    texts.append(&label(&host.alias, &["heading"]));
    texts.append(&label(&host.address(), &["dim-label", "caption"]));

    let icon = gtk::Image::from_icon_name("utilities-terminal-symbolic");
    let content = gtk::Box::builder()
        .spacing(10)
        .margin_top(6)
        .margin_bottom(6)
        .build();
    content.append(&icon);
    content.append(&texts);
    let edit = gtk::Button::builder()
        .icon_name("document-edit-symbolic")
        .tooltip_text("Bearbeiten")
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    content.append(&edit);
    (gtk::ListBoxRow::builder().child(&content).build(), icon, edit)
}

/// Strg+Umschalt+C/V, da Strg+C im Terminal ein Abbruchsignal sendet.
fn add_clipboard_shortcuts(terminal: &vte::Terminal) {
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let target = terminal.downgrade();
    keys.connect_key_pressed(move |_, key, _, state| {
        let wanted = gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK;
        let Some(terminal) = target.upgrade().filter(|_| state.contains(wanted)) else {
            return glib::Propagation::Proceed;
        };
        match key.to_lower() {
            gdk::Key::c => terminal.copy_clipboard_format(vte::Format::Text),
            gdk::Key::v => terminal.paste_clipboard(),
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    });
    terminal.add_controller(keys);
}
