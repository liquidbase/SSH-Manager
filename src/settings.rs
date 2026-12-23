//! Darstellung des Terminals: Speichern, Anwenden und Dialog.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::rc::Rc;

use gtk::{gdk, pango, prelude::*};
use serde::{Deserialize, Serialize};
use vte::prelude::*;

use crate::ssh_config;

pub const DEFAULT_FONT_SIZE: u32 = 11;
const FONT_SIZES: std::ops::RangeInclusive<u32> = 6..=48;

/// Fertige Farbkombinationen: Name, Text, Hintergrund.
const SCHEMES: [(&str, &str, &str); 5] = [
    ("Dunkel", "#d0d0d0", "#000000"),
    ("Dunkelgrau", "#e0e0e0", "#1e1e1e"),
    ("Hell", "#202020", "#ffffff"),
    ("Blau", "#e6e6e6", "#0b1f3a"),
    ("Grün auf Schwarz", "#33ff66", "#000000"),
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub font_family: String,
    pub font_size: u32,
    /// Farben in der Form `#rrggbb`.
    pub foreground: String,
    pub background: String,
    /// Eingeklappte Gruppen, der leere Name steht für „Ohne Gruppe“.
    pub collapsed_groups: BTreeSet<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            font_family: "Monospace".into(),
            font_size: DEFAULT_FONT_SIZE,
            foreground: SCHEMES[0].1.into(),
            background: SCHEMES[0].2.into(),
            collapsed_groups: BTreeSet::new(),
        }
    }
}

impl Settings {
    /// Fehlt die Datei oder ist sie unbrauchbar, gelten die Standardwerte.
    pub fn load(path: &Path) -> Self {
        let mut settings: Settings = fs::read_to_string(path)
            .ok()
            .and_then(|text| toml::from_str(&text).ok())
            .unwrap_or_default();
        settings.set_font_size(settings.font_size);
        settings
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let text = toml::to_string(self).map_err(|e| e.to_string())?;
        ssh_config::rewrite(path, |_| Ok(text))
    }

    pub fn set_font_size(&mut self, size: u32) {
        self.font_size = size.clamp(*FONT_SIZES.start(), *FONT_SIZES.end());
    }

    pub fn apply(&self, terminal: &vte::Terminal) {
        let mut font = pango::FontDescription::new();
        font.set_family(&self.font_family);
        font.set_size(self.font_size as i32 * pango::SCALE);
        terminal.set_font(Some(&font));
        let color = |text: &str| gdk::RGBA::parse(text).ok();
        terminal.set_colors(
            color(&self.foreground).as_ref(),
            color(&self.background).as_ref(),
            &[],
        );
    }
}

fn to_hex(color: &gdk::RGBA) -> String {
    let part = |value: f32| (value * 255.0).round() as u8;
    format!(
        "#{:02x}{:02x}{:02x}",
        part(color.red()),
        part(color.green()),
        part(color.blue())
    )
}

/// Zeigt den Dialog. `changed` wird bei jeder Änderung sofort aufgerufen, die
/// offenen Terminals dienen so als Vorschau.
pub fn show(
    parent: &gtk::ApplicationWindow,
    current: &Settings,
    changed: impl Fn(&dyn Fn(&mut Settings)) + 'static,
) {
    let grid = gtk::Grid::builder()
        .row_spacing(12)
        .column_spacing(12)
        .margin_top(18)
        .margin_bottom(18)
        .margin_start(18)
        .margin_end(18)
        .build();
    let add = |row: i32, label: &str, widget: &gtk::Widget| {
        let label = gtk::Label::builder().label(label).xalign(1.0).build();
        widget.set_hexpand(true);
        grid.attach(&label, 0, row, 1, 1);
        grid.attach(widget, 1, row, 1, 1);
    };

    let size = gtk::SpinButton::with_range(
        f64::from(*FONT_SIZES.start()),
        f64::from(*FONT_SIZES.end()),
        1.0,
    );
    let monospace = gtk::CustomFilter::new(|item| {
        item.downcast_ref::<pango::FontFamily>()
            .is_some_and(|family| family.is_monospace())
    });
    let font = gtk::FontDialogButton::builder()
        .dialog(&gtk::FontDialog::builder().filter(&monospace).build())
        .level(gtk::FontLevel::Family)
        .build();
    let names: Vec<&str> = SCHEMES
        .iter()
        .map(|scheme| scheme.0)
        .chain(["Eigene Farben"])
        .collect();
    let scheme = gtk::DropDown::from_strings(&names);
    let color_button = || {
        gtk::ColorDialogButton::builder()
            .dialog(&gtk::ColorDialog::builder().with_alpha(false).build())
            .build()
    };
    let (foreground, background) = (color_button(), color_button());
    let reset = gtk::Button::with_label("Standard wiederherstellen");

    add(0, "Schriftgröße", size.upcast_ref());
    add(1, "Schriftart", font.upcast_ref());
    add(2, "Farbschema", scheme.upcast_ref());
    add(3, "Textfarbe", foreground.upcast_ref());
    add(4, "Hintergrund", background.upcast_ref());
    grid.attach(&reset, 0, 5, 2, 1);

    // Setzt alle Felder. Die dadurch ausgelösten Signale ändern nichts mehr.
    let show_values = {
        let (size, font, scheme) = (size.clone(), font.clone(), scheme.clone());
        let (foreground, background) = (foreground.clone(), background.clone());
        move |settings: &Settings| {
            size.set_value(f64::from(settings.font_size));
            font.set_font_desc(&pango::FontDescription::from_string(&settings.font_family));
            for (button, color) in [
                (&foreground, &settings.foreground),
                (&background, &settings.background),
            ] {
                if let Ok(color) = gdk::RGBA::parse(color.as_str()) {
                    button.set_rgba(&color);
                }
            }
            let index = SCHEMES
                .iter()
                .position(|s| s.1 == settings.foreground && s.2 == settings.background);
            scheme.set_selected(index.unwrap_or(SCHEMES.len()) as u32);
        }
    };
    show_values(current);

    // Arbeitskopie; erst nach dem Befüllen verbinden.
    let values = Rc::new(RefCell::new(current.clone()));
    let update = Rc::new({
        let values = values.clone();
        move |change: &dyn Fn(&mut Settings)| {
            let mut next = values.borrow().clone();
            change(&mut next);
            if next != *values.borrow() {
                values.replace(next);
                changed(change);
                let shown = values.borrow().clone();
                show_values(&shown);
            }
        }
    });

    size.connect_value_changed({
        let update = update.clone();
        move |size| {
            let value = size.value() as u32;
            update(&|s| s.set_font_size(value));
        }
    });
    font.connect_font_desc_notify({
        let update = update.clone();
        move |font| {
            let family = font.font_desc().and_then(|f| f.family());
            if let Some(family) = family {
                update(&|s| s.font_family = family.to_string());
            }
        }
    });
    scheme.connect_selected_notify({
        let update = update.clone();
        move |scheme| {
            if let Some((_, foreground, background)) = SCHEMES.get(scheme.selected() as usize) {
                update(&|s| {
                    s.foreground = foreground.to_string();
                    s.background = background.to_string();
                });
            }
        }
    });
    foreground.connect_rgba_notify({
        let update = update.clone();
        move |button| {
            let color = to_hex(&button.rgba());
            update(&|s| s.foreground = color.clone());
        }
    });
    background.connect_rgba_notify({
        let update = update.clone();
        move |button| {
            let color = to_hex(&button.rgba());
            update(&|s| s.background = color.clone());
        }
    });
    reset.connect_clicked(move |_| {
        update(&|s| {
            *s = Settings {
                collapsed_groups: std::mem::take(&mut s.collapsed_groups),
                ..Settings::default()
            }
        });
    });

    gtk::Window::builder()
        .title("Einstellungen")
        .transient_for(parent)
        .default_width(400)
        .child(&grid)
        .build()
        .present();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_and_tolerates_bad_files() {
        let dir = std::env::temp_dir().join(format!("ssh-manager-set-{}", std::process::id()));
        let path = dir.join("settings.toml");
        assert_eq!(Settings::load(&path), Settings::default());
        let mut settings = Settings::default();
        settings.set_font_size(500);
        settings.collapsed_groups.insert("Büro".into());
        settings.save(&path).unwrap();
        assert_eq!(settings.font_size, 48);
        assert_eq!(Settings::load(&path), settings);
        // Unbekanntes und Fehlendes stört nicht, Unsinn ergibt den Standard.
        fs::write(&path, "font_size = 14\nneu = 1\n").unwrap();
        assert_eq!(Settings::load(&path).font_size, 14);
        fs::write(&path, "kaputt [").unwrap();
        assert_eq!(Settings::load(&path), Settings::default());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn formats_colors() {
        for (_, foreground, background) in SCHEMES {
            for color in [foreground, background] {
                assert_eq!(to_hex(&gdk::RGBA::parse(color).unwrap()), color);
            }
        }
    }
}
