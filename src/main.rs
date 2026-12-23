mod keygen;
mod settings;
mod ssh_config;
mod store;
mod transfer;
mod transfer_ui;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::{gdk, gio, glib, pango, prelude::*};
use settings::Settings;
use ssh_config::Host;
use store::{Connection, Source, Store};
use vte::prelude::*;

const APP_ID: &str = "local.ssh_manager.SshManager";
const DEFAULT_WIDTH: i32 = 1200;
const DEFAULT_HEIGHT: i32 = 750;
/// Anteil der Verbindungsliste an der Fensterbreite, knapp 15 %.
const SIDEBAR_SHARE: f64 = 257.0 / 1739.0;

/// Eine SSH-Sitzung, dargestellt als ein Tab.
struct Session {
    /// Kennung der Verbindung.
    id: RefCell<String>,
    name: RefCell<String>,
    /// Unterscheidet mehrere Tabs mit demselben Namen.
    number: Cell<usize>,
    /// Optionen und Ziel, mit denen `ssh` zuletzt gestartet wurde.
    target: RefCell<Option<(Vec<String>, String)>>,
    label: gtk::Label,
    /// Socket, über den Uploads die angemeldete Verbindung mitbenutzen.
    control_path: PathBuf,
    terminal: vte::Terminal,
    page: gtk::ScrolledWindow,
    running: Cell<bool>,
}

/// Zeile der Verbindungsliste, gleiche Reihenfolge wie in der `ListBox`.
#[derive(Clone)]
enum Row {
    Group(String),
    /// Kennung der Verbindung.
    Connection(String),
}

/// Ziel beim Ziehen einer Verbindung.
#[derive(Clone)]
enum DropGoal {
    Group(String),
    NewGroup,
}

struct App {
    window: gtk::ApplicationWindow,
    list: gtk::ListBox,
    /// Text anstelle einer leeren Liste.
    placeholder: gtk::Label,
    search: gtk::SearchEntry,
    /// Zeigt den Hinweistext oder, sobald Tabs offen sind, das Notebook.
    stack: gtk::Stack,
    tabs: gtk::Notebook,
    /// Knopf in der Titelleiste, solange die Tab-Leiste ausgeblendet ist.
    header_new_tab: gtk::MenuButton,
    /// Auswahl der Verbindungen für einen neuen Tab.
    host_menu: gio::Menu,
    transfer_button: gtk::MenuButton,
    store: Store,
    settings: RefCell<Settings>,
    settings_path: PathBuf,
    control_dir: PathBuf,
    session_count: Cell<usize>,
    connections: RefCell<Vec<Connection>>,
    rows: RefCell<Vec<Row>>,
    /// Ablageflächen unter der Liste, nur während des Ziehens sichtbar.
    new_group_zone: gtk::Label,
    ungroup_zone: gtk::Label,
    /// Kennung der abgelegten Verbindung und ihr Ziel, bis das Ziehen endet.
    dropped: RefCell<Option<(String, DropGoal)>>,
    /// Statussymbole der Listeneinträge, je Kennung.
    icons: RefCell<HashMap<String, gtk::Image>>,
    /// Alle offenen Tabs in der Reihenfolge, in der sie geöffnet wurden.
    sessions: RefCell<Vec<Rc<Session>>>,
}

fn main() -> glib::ExitCode {
    // `ssh-keygen` ruft die App auf, um die Passphrase für einen neuen Key zu erfragen.
    if let Ok(passphrase) = std::env::var(keygen::ASKPASS_VAR) {
        println!("{passphrase}");
        return glib::ExitCode::SUCCESS;
    }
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
    css.load_from_string(
        ".navigation-sidebar row:selected button.flat { color: inherit; }
         .drop-zone { border: 1px dashed alpha(currentColor, 0.5); border-radius: 6px; padding: 10px; }
         .navigation-sidebar row:drop(active), .drop-zone:drop(active) {
             box-shadow: inset 0 0 0 2px @theme_selected_bg_color;
         }",
    );
    gtk::style_context_add_provider_for_display(
        &gdk::Display::default().expect("GTK läuft ohne Display"),
        &css,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );

    let list = gtk::ListBox::builder()
        .css_classes(["navigation-sidebar"])
        .build();
    let empty = gtk::Label::builder()
        .justify(gtk::Justification::Center)
        .wrap(true)
        .margin_top(24)
        .css_classes(["dim-label"])
        .build();
    list.set_placeholder(Some(&empty));
    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&list)
        .vexpand(true)
        .build();
    let search = gtk::SearchEntry::builder()
        .placeholder_text("Suchen")
        .margin_top(6)
        .margin_bottom(6)
        .margin_start(6)
        .margin_end(6)
        .build();
    let sidebar = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .width_request(150)
        .build();
    sidebar.append(&search);
    sidebar.append(&scroller);
    let new_group_zone = drop_zone("Neue Gruppe …");
    let ungroup_zone = drop_zone("Aus Gruppe entfernen");
    sidebar.append(&new_group_zone);
    sidebar.append(&ungroup_zone);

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

    // Beide Seiten wachsen mit, dadurch bleibt ihr Verhältnis beim Ändern der
    // Fenstergröße erhalten. Der Trenner ist verschiebbar.
    let paned = gtk::Paned::builder()
        .start_child(&sidebar)
        .end_child(&stack)
        .resize_start_child(true)
        .resize_end_child(true)
        .shrink_start_child(false)
        .shrink_end_child(false)
        .position((f64::from(DEFAULT_WIDTH) * SIDEBAR_SHARE).round() as i32)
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
    let settings_button = gtk::Button::builder()
        .icon_name("emblem-system-symbolic")
        .tooltip_text("Einstellungen")
        .focus_on_click(false)
        .build();
    header.pack_end(&settings_button);

    let window = gtk::ApplicationWindow::builder()
        .application(application)
        .title("SSH-Manager")
        .default_width(DEFAULT_WIDTH)
        .default_height(DEFAULT_HEIGHT)
        .titlebar(&header)
        .child(&paned)
        .build();

    let config_dir = glib::user_config_dir().join("ssh-manager");
    let settings_path = config_dir.join("settings.toml");
    let app = Rc::new(App {
        window,
        list,
        placeholder: empty,
        search,
        stack,
        tabs,
        header_new_tab,
        host_menu,
        transfer_button,
        store: Store {
            path: config_dir.join("connections.toml"),
            ssh_dir: glib::home_dir().join(".ssh"),
        },
        settings: RefCell::new(Settings::load(&settings_path)),
        settings_path,
        control_dir: glib::user_runtime_dir().join("ssh-manager"),
        session_count: Cell::new(0),
        connections: RefCell::default(),
        rows: RefCell::default(),
        new_group_zone,
        ungroup_zone,
        dropped: RefCell::default(),
        icons: RefCell::default(),
        sessions: RefCell::default(),
    });

    app.list.connect_row_activated({
        let app = app.clone();
        move |_, row| app.activate_row(row.index() as usize)
    });
    app.accept_connections(&app.new_group_zone, DropGoal::NewGroup);
    app.accept_connections(&app.ungroup_zone, DropGoal::Group(String::new()));
    app.search.connect_search_changed({
        let app = app.clone();
        move |_| app.rebuild_list()
    });
    app.search.connect_activate({
        let app = app.clone();
        move |_| app.open_first_match()
    });
    app.search.connect_stop_search({
        let app = app.clone();
        move |search| {
            search.set_text("");
            if let Some(session) = app.current() {
                session.terminal.grab_focus();
            }
        }
    });
    settings_button.connect_clicked({
        let app = app.clone();
        move |_| app.show_settings()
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
        move |_, id| {
            if let Some(id) = id.and_then(|id| id.str()) {
                app.open_tab(id);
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
        match self.number.get() {
            1 => self.name.borrow().clone(),
            n => format!("{} ({n})", self.name.borrow()),
        }
    }

    fn set_running(&self, running: bool) {
        self.running.set(running);
        let classes: &[&str] = if running { &[] } else { &["dim-label"] };
        self.label.set_css_classes(classes);
    }
}

impl App {
    /// Liest alle Verbindungen neu ein.
    fn reload(self: &Rc<Self>) {
        let (connections, error) = self.store.load();
        self.host_menu.remove_all();
        for (group, members) in store::grouped(&connections, "") {
            let section = gio::Menu::new();
            for connection in members {
                let name = &connection.host.alias;
                let label = match connections.iter().filter(|c| c.host.alias == *name).count() {
                    1 => name.clone(),
                    _ => format!("{name} – {}", connection.host.address()),
                };
                // Ein einzelner Unterstrich würde ein Tastenkürzel markieren.
                let item = gio::MenuItem::new(Some(&label.replace('_', "__")), None);
                let id = connection.id.to_variant();
                item.set_action_and_target_value(Some("win.new-tab"), Some(&id));
                section.append_item(&item);
            }
            let title = Some(group).filter(|g| !g.is_empty());
            self.host_menu.append_section(title, &section);
        }
        self.connections.replace(connections);
        self.rebuild_list();
        if let Some(error) = error {
            self.show_error("Verbindungen nicht vollständig lesbar", &error);
        }
    }

    fn show_error(&self, message: &str, detail: &str) {
        gtk::AlertDialog::builder()
            .modal(true)
            .message(message)
            .detail(detail)
            .build()
            .show(Some(&self.window));
    }

    /// Baut die Liste passend zu Suche und eingeklappten Gruppen auf.
    fn rebuild_list(self: &Rc<Self>) {
        // Nicht `remove_all`: Das würde auch den Platzhaltertext entfernen.
        while let Some(row) = self.list.row_at_index(0) {
            self.list.remove(&row);
        }
        self.icons.borrow_mut().clear();
        let query = self.search.text();
        let query = query.trim();
        self.placeholder.set_label(if query.is_empty() {
            "Keine Verbindungen vorhanden.\nMit „+“ eine neue anlegen."
        } else {
            "Nichts gefunden."
        });

        let connections = self.connections.borrow();
        let has_groups = connections.iter().any(|c| !c.group.is_empty());
        let mut rows = Vec::new();
        for (group, members) in store::grouped(&connections, query) {
            if has_groups {
                // Beim Suchen sind Treffer auch in eingeklappten Gruppen sichtbar.
                let open =
                    !query.is_empty() || !self.settings.borrow().collapsed_groups.contains(group);
                let row = self.group_row(group, members.len(), open);
                self.accept_connections(&row, DropGoal::Group(group.to_string()));
                self.list.append(&row);
                rows.push(Row::Group(group.to_string()));
                if !open {
                    continue;
                }
            }
            for connection in members {
                let (row, icon, edit) = host_row(&connection.host);
                edit.connect_clicked({
                    let app = Rc::downgrade(self);
                    let connection = connection.clone();
                    move |_| {
                        if let Some(app) = app.upgrade() {
                            app.show_host_dialog(Some(connection.clone()));
                        }
                    }
                });
                self.make_draggable(&row, connection);
                self.accept_connections(&row, DropGoal::Group(group.to_string()));
                self.list.append(&row);
                let id = &connection.id;
                rows.push(Row::Connection(id.clone()));
                self.icons.borrow_mut().insert(id.clone(), icon);
                self.update_icon(id);
            }
        }
        self.rows.replace(rows);
        if let Some(session) = self.current() {
            self.select_host(&session.id.borrow());
        }
    }

    fn group_row(self: &Rc<Self>, group: &str, count: usize, open: bool) -> gtk::ListBoxRow {
        let content = gtk::Box::builder().spacing(6).build();
        content.append(&gtk::Image::from_icon_name(if open {
            "pan-down-symbolic"
        } else {
            "pan-end-symbolic"
        }));
        let name = if group.is_empty() { "Ohne Gruppe" } else { group };
        content.append(
            &gtk::Label::builder()
                .label(name)
                .xalign(0.0)
                .ellipsize(pango::EllipsizeMode::End)
                .css_classes(["heading"])
                .build(),
        );
        content.append(
            &gtk::Label::builder()
                .label(count.to_string())
                .hexpand(true)
                .xalign(0.0)
                .css_classes(["dim-label"])
                .build(),
        );
        if !group.is_empty() {
            let edit = gtk::Button::builder()
                .icon_name("document-edit-symbolic")
                .tooltip_text("Gruppe umbenennen")
                .css_classes(["flat"])
                .build();
            edit.connect_clicked({
                let app = Rc::downgrade(self);
                let group = group.to_string();
                move |_| {
                    if let Some(app) = app.upgrade() {
                        app.show_group_dialog(&group);
                    }
                }
            });
            content.append(&edit);
        }
        gtk::ListBoxRow::builder()
            .child(&content)
            .selectable(false)
            .build()
    }

    fn make_draggable(self: &Rc<Self>, row: &gtk::ListBoxRow, connection: &Connection) {
        let source = gtk::DragSource::builder()
            .actions(gdk::DragAction::MOVE)
            .build();
        // Eigener Typ statt Text, sonst nähme das Terminal ihn als Eingabe an.
        let content = glib::BoxedAnyObject::new(connection.id.clone());
        source.set_content(Some(&gdk::ContentProvider::for_value(&content.to_value())));
        source.connect_drag_begin({
            let app = Rc::downgrade(self);
            let row = row.downgrade();
            let grouped = !connection.group.is_empty();
            move |source, _| {
                source.set_icon(Some(&gtk::WidgetPaintable::new(row.upgrade().as_ref())), 0, 0);
                if let Some(app) = app.upgrade() {
                    app.dropped.replace(None);
                    app.new_group_zone.set_visible(true);
                    app.ungroup_zone.set_visible(grouped);
                }
            }
        });
        // Erst jetzt verschieben: Der Neuaufbau der Liste entfernt die Zeile,
        // an der der Ziehvorgang hängt.
        source.connect_drag_end({
            let app = Rc::downgrade(self);
            move |_, _, _| {
                let Some(app) = app.upgrade() else { return };
                glib::idle_add_local_once(move || {
                    app.new_group_zone.set_visible(false);
                    app.ungroup_zone.set_visible(false);
                    let dropped = app.dropped.take();
                    match dropped {
                        Some((id, DropGoal::Group(group))) => {
                            if let Err(e) = app.move_to_group(&id, &group) {
                                app.show_error("Verschieben fehlgeschlagen", &e);
                            }
                        }
                        Some((id, DropGoal::NewGroup)) => app.show_new_group_dialog(&id),
                        None => {}
                    }
                });
            }
        });
        row.add_controller(source);
    }

    fn accept_connections(self: &Rc<Self>, widget: &impl IsA<gtk::Widget>, goal: DropGoal) {
        let target =
            gtk::DropTarget::new(glib::BoxedAnyObject::static_type(), gdk::DragAction::MOVE);
        let app = Rc::downgrade(self);
        target.connect_drop(move |_, value, _, _| {
            let (Some(app), Ok(content)) = (app.upgrade(), value.get::<glib::BoxedAnyObject>())
            else {
                return false;
            };
            let Ok(id) = content.try_borrow::<String>() else {
                return false;
            };
            app.dropped.replace(Some((id.clone(), goal.clone())));
            true
        });
        widget.add_controller(target);
    }

    /// Ordnet eine Verbindung einer Gruppe zu, leer entfernt sie aus ihrer.
    fn move_to_group(self: &Rc<Self>, id: &str, group: &str) -> Result<(), String> {
        check_group(group)?;
        let Some(old) = self.connection(id).filter(|c| c.group != group) else {
            return Ok(());
        };
        let new = Connection {
            group: group.to_string(),
            ..old.clone()
        };
        self.store.update(&old, &new)?;
        self.reload();
        Ok(())
    }

    fn activate_row(self: &Rc<Self>, index: usize) {
        let row = self.rows.borrow().get(index).cloned();
        match row {
            Some(Row::Connection(id)) => self.open(&id),
            // Während der Suche ist alles ausgeklappt.
            Some(Row::Group(group)) if self.search.text().trim().is_empty() => {
                self.change_settings(&|settings| {
                    if !settings.collapsed_groups.remove(&group) {
                        settings.collapsed_groups.insert(group.clone());
                    }
                });
                // Erst nach dem Signal, es betrifft noch die alte Zeile.
                let app = self.clone();
                glib::idle_add_local_once(move || {
                    app.rebuild_list();
                    if let Some(row) = app.list.row_at_index(index as i32) {
                        row.grab_focus();
                    }
                });
            }
            _ => {}
        }
    }

    fn open_first_match(self: &Rc<Self>) {
        // Die Liste folgt der Eingabe verzögert, ein schnelles Enter träfe sonst die alte.
        self.rebuild_list();
        let first = self.rows.borrow().iter().find_map(|row| match row {
            Row::Connection(id) => Some(id.clone()),
            Row::Group(_) => None,
        });
        if let Some(id) = first {
            self.search.set_text("");
            self.open(&id);
        }
    }

    /// Ändert die Einstellungen, speichert sie und passt offene Terminals an.
    fn change_settings(&self, change: &dyn Fn(&mut Settings)) {
        change(&mut self.settings.borrow_mut());
        let settings = self.settings.borrow().clone();
        for session in self.sessions.borrow().iter() {
            settings.apply(&session.terminal);
        }
        if let Err(e) = settings.save(&self.settings_path) {
            self.show_error("Einstellungen nicht gespeichert", &e);
        }
    }

    fn show_settings(self: &Rc<Self>) {
        let app = self.clone();
        let current = self.settings.borrow().clone();
        settings::show(&self.window, &current, move |change| app.change_settings(change));
    }

    fn connection(&self, id: &str) -> Option<Connection> {
        let connections = self.connections.borrow();
        connections.iter().find(|c| c.id == id).cloned()
    }

    fn select_host(&self, id: &str) {
        let index = self
            .rows
            .borrow()
            .iter()
            .position(|row| matches!(row, Row::Connection(a) if a == id));
        let row = index.and_then(|i| self.list.row_at_index(i as i32));
        self.list.select_row(row.as_ref());
    }

    /// Aktualisiert, was vom Zustand der Sitzungen abhängt.
    fn update_icon(&self, id: &str) {
        self.transfer_button
            .set_sensitive(self.current().is_some_and(|s| s.running.get()));
        let running = self
            .sessions
            .borrow()
            .iter()
            .any(|s| *s.id.borrow() == id && s.running.get());
        if let Some(icon) = self.icons.borrow().get(id) {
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
    fn open(self: &Rc<Self>, id: &str) {
        let matches = |s: &Rc<Session>| *s.id.borrow() == id;
        let existing = self
            .current()
            .filter(matches)
            .or_else(|| self.sessions.borrow().iter().find(|s| matches(s)).cloned());
        let Some(session) = existing else {
            self.open_tab(id);
            return;
        };
        if !session.running.get() {
            self.connect(&session);
        }
        self.tabs.set_current_page(self.tabs.page_num(&session.page));
        session.terminal.grab_focus();
    }

    /// Öffnet immer einen neuen Tab, auch wenn die Verbindung schon offen ist.
    fn open_tab(self: &Rc<Self>, id: &str) {
        // Fehlt sie, wurde die Verbindung gelöscht, während ihr Tab offen war.
        let Some(connection) = self.connection(id) else { return };
        let session = self.create_session(&connection);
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
        self.update_icon(&session.id.borrow());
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
        self.select_host(&session.id.borrow());
        self.transfer_button.set_sensitive(session.running.get());
        self.window
            .set_title(Some(&format!("{} – SSH-Manager", session.title())));
        // Erst nach dem Umschalten ist das Terminal sichtbar und fokussierbar.
        let terminal = session.terminal.clone();
        glib::idle_add_local_once(move || {
            terminal.grab_focus();
        });
    }

    fn free_number(&self, name: &str) -> usize {
        let sessions = self.sessions.borrow();
        let used = |n: usize| {
            sessions
                .iter()
                .any(|s| *s.name.borrow() == name && s.number.get() == n)
        };
        (1..).find(|n| !used(*n)).unwrap_or(1)
    }

    /// Ordnet offene Tabs der geänderten Verbindung zu.
    fn update_sessions(&self, old_id: &str, id: &str, name: &str) {
        for session in self.sessions.borrow().iter() {
            if *session.id.borrow() != old_id {
                continue;
            }
            session.id.replace(id.to_string());
            if *session.name.borrow() != name {
                session.number.set(self.free_number(name));
                session.name.replace(name.to_string());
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
    /// Strg+Umschalt+F sucht, Strg mit +, - und 0 ändert die Schriftgröße.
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
            let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
            let size = app.settings.borrow().font_size;
            let new_size = match key {
                gdk::Key::plus | gdk::Key::equal | gdk::Key::KP_Add => Some(size + 1),
                gdk::Key::minus | gdk::Key::KP_Subtract => Some(size - 1),
                gdk::Key::_0 | gdk::Key::KP_0 => Some(settings::DEFAULT_FONT_SIZE),
                _ => None,
            };
            if let Some(size) = new_size {
                app.change_settings(&|settings| settings.set_font_size(size));
                return glib::Propagation::Stop;
            }
            if shift && key.to_lower() == gdk::Key::f {
                app.search.grab_focus();
                return glib::Propagation::Stop;
            }
            let Some(session) = app.current() else {
                return glib::Propagation::Proceed;
            };
            match key.to_lower() {
                gdk::Key::Tab | gdk::Key::ISO_Left_Tab => {
                    let count = app.tabs.n_pages();
                    let index = app.tabs.page_num(&session.page).unwrap_or(0);
                    let step = if shift { count - 1 } else { 1 };
                    app.tabs.set_current_page(Some((index + step) % count));
                }
                gdk::Key::t if shift => {
                    let id = session.id.borrow().clone();
                    app.open_tab(&id);
                }
                gdk::Key::w if shift => app.request_close_tab(&session),
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        self.window.add_controller(keys);
    }

    fn create_session(self: &Rc<Self>, connection: &Connection) -> Rc<Session> {
        let terminal = vte::Terminal::builder()
            .scrollback_lines(10_000)
            .hexpand(true)
            .vexpand(true)
            .build();
        add_clipboard_shortcuts(&terminal);
        self.settings.borrow().apply(&terminal);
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
            id: RefCell::new(connection.id.clone()),
            name: RefCell::new(connection.host.alias.clone()),
            number: Cell::new(self.free_number(&connection.host.alias)),
            target: RefCell::default(),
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
            self.update_icon(&session.id.borrow());
        }
    }

    fn connect(self: &Rc<Self>, session: &Session) {
        let id = session.id.borrow().clone();
        if let Some(connection) = self.connection(&id) {
            let destination = connection.destination().to_string();
            session.target.replace(Some((connection.ssh_options(), destination)));
        }
        let Some((options, destination)) = session.target.borrow().clone() else { return };
        session.set_running(true);
        self.update_icon(&id);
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
        command.extend(options.iter().map(String::as_str));
        command.extend(["--", &destination]);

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
        let target = session.target.borrow().clone();
        if let Some((options, destination)) = target
            && session.running.get()
            && session.control_path.exists()
        {
            return Some(transfer::Target {
                destination,
                options,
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
    fn show_host_dialog(self: &Rc<Self>, existing: Option<Connection>) {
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
        let old = existing.as_ref().map(|c| c.host.clone()).unwrap_or_default();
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
        let generate = gtk::Button::builder()
            .label("Neuen SSH-Key erzeugen …")
            .halign(gtk::Align::Start)
            .build();
        grid.attach(&generate, 1, 5, 1, 1);

        let old_group = existing.as_ref().map(|c| c.group.as_str());
        let group = field(6, "Gruppe", "optional, neuer oder vorhandener Name", old_group);
        if let Some(choose) = self.group_chooser(&group) {
            grid.attach(&choose, 2, 6, 1, 1);
        }
        let own_file = "SSH-Manager";
        let ssh_file = "~/.ssh/config";
        // Bei neuen Verbindungen wählbar, sonst nur zur Information.
        let location = gtk::DropDown::from_strings(&[own_file, ssh_file]);
        if let Some(connection) = &existing {
            location.set_selected(u32::from(connection.source == Source::SshConfig));
            location.set_sensitive(false);
        }
        grid.attach(&gtk::Label::builder().label("Speicherort").xalign(1.0).build(), 0, 7, 1, 1);
        grid.attach(&location, 1, 7, 1, 1);

        let error = gtk::Label::builder()
            .wrap(true)
            .xalign(0.0)
            .css_classes(["error"])
            .visible(false)
            .build();
        grid.attach(&error, 0, 8, 3, 1);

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

        if let Some(connection) = &existing {
            let buttons = gtk::Box::builder().spacing(10).build();
            grid.attach(&buttons, 0, 9, 3, 1);
            self.add_delete_button(&buttons, connection, &dialog, &error);
            if connection.source == Source::SshConfig {
                self.add_adopt_button(&buttons, connection, &dialog, &error);
            }
        }
        browse.connect_clicked({
            let dialog = dialog.downgrade();
            let identity = identity.clone();
            let ssh_dir = gio::File::for_path(&self.store.ssh_dir);
            move |_| {
                let identity = identity.clone();
                gtk::FileDialog::builder()
                    .title("Privaten SSH-Key auswählen")
                    .initial_folder(&ssh_dir)
                    .build()
                    .open(dialog.upgrade().as_ref(), gio::Cancellable::NONE, move |result| {
                        // Abbrechen liefert ebenfalls einen Fehler, dann bleibt alles wie es ist.
                        if let Some(path) = result.ok().and_then(|file| file.path()) {
                            identity.set_text(&identity_text(&path));
                        }
                    });
            }
        });
        generate.connect_clicked({
            let dialog = dialog.downgrade();
            let (identity, alias) = (identity.clone(), alias.clone());
            let ssh_dir = self.store.ssh_dir.clone();
            move |_| {
                let Some(dialog) = dialog.upgrade() else { return };
                let identity = identity.clone();
                keygen::show(&dialog, &ssh_dir, alias.text().trim(), move |path| {
                    identity.set_text(&identity_text(path));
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
                        &Connection {
                            id: String::new(),
                            ssh_alias: existing.as_ref().and_then(|c| c.ssh_alias.clone()),
                            host: Host {
                                alias: text(&alias),
                                hostname: optional(&hostname),
                                user: optional(&user),
                                port,
                                identity: optional(&identity),
                            },
                            group: text(&group),
                            source: match location.selected() {
                                0 => Source::App,
                                _ => Source::SshConfig,
                            },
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

    /// Knopf mit den vorhandenen Gruppen, sofern es welche gibt.
    fn group_chooser(&self, entry: &gtk::Entry) -> Option<gtk::MenuButton> {
        let connections = self.connections.borrow();
        let groups: Vec<String> = store::grouped(&connections, "")
            .into_iter()
            .map(|(group, _)| group.to_string())
            .filter(|group| !group.is_empty())
            .collect();
        if groups.is_empty() {
            return None;
        }
        let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let popover = gtk::Popover::builder().child(&list).build();
        for group in groups {
            let button = gtk::Button::builder()
                .label(&group)
                .css_classes(["flat"])
                .build();
            let (entry, popover) = (entry.downgrade(), popover.downgrade());
            button.connect_clicked(move |_| {
                if let (Some(entry), Some(popover)) = (entry.upgrade(), popover.upgrade()) {
                    entry.set_text(&group);
                    popover.popdown();
                }
            });
            list.append(&button);
        }
        let button = gtk::MenuButton::builder()
            .icon_name("pan-down-symbolic")
            .tooltip_text("Vorhandene Gruppe wählen")
            .popover(&popover)
            .build();
        Some(button)
    }

    fn add_delete_button(
        self: &Rc<Self>,
        buttons: &gtk::Box,
        connection: &Connection,
        dialog: &gtk::Window,
        error: &gtk::Label,
    ) {
        let delete = gtk::Button::builder()
            .label("Verbindung löschen")
            .css_classes(["destructive-action"])
            .build();
        buttons.append(&delete);
        let alias = &connection.host.alias;
        let place = match connection.source {
            Source::App
                if connection.ssh_alias.as_ref().is_some_and(|a| self.store.in_ssh_config(a)) =>
            {
                "Der Eintrag wird aus dem SSH-Manager entfernt. Der ursprüngliche Eintrag in \
                 ~/.ssh/config bleibt und erscheint danach wieder in der Liste."
            }
            Source::App => "Der Eintrag wird aus dem SSH-Manager entfernt.",
            Source::SshConfig => "Der Eintrag wird aus ~/.ssh/config entfernt.",
        };
        let address = connection.host.address();
        let detail = format!("{address}\n\n{place} SSH-Keys und bereits geöffnete Tabs bleiben bestehen.");
        let message = format!("Verbindung „{alias}“ löschen?");
        let app = self.clone();
        let connection = connection.clone();
        let dialog = dialog.downgrade();
        let error = error.clone();
        delete.connect_clicked(move |_| {
            let Some(dialog) = dialog.upgrade() else { return };
            let (app, connection, error) = (app.clone(), connection.clone(), error.clone());
            confirm(&dialog.clone(), &message, &detail, "Löschen", move || {
                app.finish_dialog(app.store.remove(&connection), &dialog, &error);
            });
        });
    }

    /// Kopiert einen Eintrag aus `~/.ssh/config` in den eigenen Speicher.
    fn add_adopt_button(
        self: &Rc<Self>,
        buttons: &gtk::Box,
        connection: &Connection,
        dialog: &gtk::Window,
        error: &gtk::Label,
    ) {
        let adopt = gtk::Button::builder()
            .label("In SSH-Manager übernehmen")
            .tooltip_text("Kopiert die Verbindung, ~/.ssh/config bleibt unverändert")
            .build();
        buttons.append(&adopt);
        let app = self.clone();
        let mut own = connection.clone();
        own.source = Source::App;
        own.ssh_alias = Some(own.host.alias.clone());
        let old_id = connection.id.clone();
        own.host.hostname.get_or_insert(own.host.alias.clone());
        let dialog = dialog.downgrade();
        let error = error.clone();
        adopt.connect_clicked(move |_| {
            if let Some(dialog) = dialog.upgrade() {
                let result = app.store.add(&own);
                if let Ok(id) = &result {
                    app.update_sessions(&old_id, id, &own.host.alias);
                }
                app.finish_dialog(result.map(drop), &dialog, &error);
            }
        });
    }

    fn finish_dialog(
        self: &Rc<Self>,
        result: Result<(), String>,
        dialog: &gtk::Window,
        error: &gtk::Label,
    ) {
        match result {
            Ok(()) => {
                self.reload();
                dialog.close();
            }
            Err(message) => {
                error.set_label(&message);
                error.set_visible(true);
            }
        }
    }

    fn save_host(
        self: &Rc<Self>,
        old: Option<&Connection>,
        new: &Connection,
    ) -> Result<(), String> {
        let host = &new.host;
        let old_host = old.map(|o| &o.host);
        // Unverändertes nicht prüfen: Einträge aus `~/.ssh/config` dürfen mehr,
        // etwa Platzhalter im Schlüsselpfad oder eine fehlende Adresse.
        if old_host != Some(host) {
            host.validate()?;
            if let Some(identity) = &host.identity
                && old_host.and_then(|o| o.identity.as_ref()) != Some(identity)
            {
                ssh_config::check_identity(identity, &glib::home_dir())?;
            }
        }
        check_group(&new.group)?;
        if new.source == Source::SshConfig && old_host.is_none_or(|o| o.alias != host.alias) {
            if !ssh_config::is_alias(&host.alias) {
                return Err("In ~/.ssh/config darf der Name keine Leer- oder Sonderzeichen \
                            enthalten. Mit Speicherort „SSH-Manager“ ist das möglich."
                    .into());
            }
            if self.store.in_ssh_config(&host.alias) {
                return Err(format!("„{}“ gibt es in ~/.ssh/config bereits.", host.alias));
            }
        }
        match old {
            Some(old) => {
                let id = self.store.update(old, new)?;
                self.update_sessions(&old.id, &id, &host.alias);
            }
            None => drop(self.store.add(new)?),
        }
        self.reload();
        Ok(())
    }

    fn show_new_group_dialog(self: &Rc<Self>, id: &str) {
        let parts = NameDialog::new(&self.window, "Neue Gruppe", "");
        let app = self.clone();
        let id = id.to_string();
        let (dialog, entry, error) = (parts.dialog.downgrade(), parts.entry, parts.error);
        parts.save.connect_clicked(move |_| {
            let name = entry.text().trim().to_string();
            if let Some(dialog) = dialog.upgrade().filter(|_| !name.is_empty()) {
                app.finish_dialog(app.move_to_group(&id, &name), &dialog, &error);
            }
        });
        parts.dialog.present();
    }

    fn show_group_dialog(self: &Rc<Self>, group: &str) {
        let NameDialog {
            dialog,
            content,
            entry,
            error,
            save,
        } = NameDialog::new(&self.window, "Gruppe umbenennen", group);
        let dissolve = gtk::Button::builder()
            .label("Gruppe auflösen")
            .tooltip_text("Die Verbindungen bleiben erhalten")
            .halign(gtk::Align::Start)
            .build();
        content.append(&dissolve);

        let rename = {
            let app = self.clone();
            let old = group.to_string();
            let dialog = dialog.downgrade();
            move |new: &str| {
                let Some(dialog) = dialog.upgrade() else { return };
                let result = check_group(new).and_then(|()| app.store.rename_group(&old, new));
                if result.is_ok() {
                    app.change_settings(&|settings| {
                        let collapsed = settings.collapsed_groups.remove(&old);
                        if collapsed && !new.is_empty() {
                            settings.collapsed_groups.insert(new.to_string());
                        }
                    });
                }
                app.finish_dialog(result, &dialog, &error);
            }
        };
        save.connect_clicked({
            let rename = rename.clone();
            move |_| {
                let new = entry.text().trim().to_string();
                if !new.is_empty() {
                    rename(&new);
                }
            }
        });
        dissolve.connect_clicked(move |_| rename(""));
        dialog.present();
    }
}

/// Kleiner Dialog mit einem Namensfeld.
struct NameDialog {
    dialog: gtk::Window,
    content: gtk::Box,
    entry: gtk::Entry,
    error: gtk::Label,
    save: gtk::Button,
}

impl NameDialog {
    fn new(parent: &gtk::ApplicationWindow, title: &str, name: &str) -> Self {
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(10)
            .margin_top(18)
            .margin_bottom(18)
            .margin_start(18)
            .margin_end(18)
            .build();
        let entry = gtk::Entry::builder()
            .text(name)
            .placeholder_text("Name der Gruppe")
            .activates_default(true)
            .build();
        let error = gtk::Label::builder()
            .wrap(true)
            .xalign(0.0)
            .css_classes(["error"])
            .visible(false)
            .build();
        content.append(&entry);
        content.append(&error);
        let save = gtk::Button::builder()
            .label("Speichern")
            .css_classes(["suggested-action"])
            .build();
        let header = gtk::HeaderBar::new();
        header.pack_end(&save);
        let dialog = gtk::Window::builder()
            .title(title)
            .transient_for(parent)
            .modal(true)
            .default_width(380)
            .titlebar(&header)
            .child(&content)
            .default_widget(&save)
            .build();
        close_on_escape(&dialog);
        NameDialog {
            dialog,
            content,
            entry,
            error,
            save,
        }
    }
}

fn close_on_escape(dialog: &gtk::Window) {
    let keys = gtk::EventControllerKey::new();
    let weak = dialog.downgrade();
    keys.connect_key_pressed(move |_, key, _, _| {
        if key != gdk::Key::Escape {
            return glib::Propagation::Proceed;
        }
        if let Some(dialog) = weak.upgrade() {
            dialog.close();
        }
        glib::Propagation::Stop
    });
    dialog.add_controller(keys);
}

fn drop_zone(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        // Umbrechen, sonst drückt der Text eine schmale Liste breiter.
        .wrap(true)
        .justify(gtk::Justification::Center)
        .margin_top(3)
        .margin_bottom(6)
        .margin_start(6)
        .margin_end(6)
        .css_classes(["drop-zone"])
        .visible(false)
        .build()
}

/// Schlüsselpfad für die Konfiguration, dort leitet `%` Platzhalter ein.
fn identity_text(path: &Path) -> String {
    path.to_string_lossy().replace('%', "%%")
}

fn check_group(name: &str) -> Result<(), String> {
    if name.contains(char::is_control) {
        return Err("Der Gruppenname enthält nicht erlaubte Zeichen.".into());
    }
    Ok(())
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
    // Eine schmale Liste kürzt beides ab.
    let row = gtk::ListBoxRow::builder()
        .child(&content)
        .tooltip_text(format!("{}\n{}", host.alias, host.address()))
        .build();
    (row, icon, edit)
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
