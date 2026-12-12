//! Native application menu (macOS menu bar): File > Open Recent and friends.
//!
//! Other platforms keep only the in-window toolbar, so [`NativeMenu`] is a
//! no-op there.

use crate::cache::Meta;

/// What a menu item asks the app to do.
#[derive(Debug, Clone, PartialEq)]
pub enum MenuAction {
    /// Focus the URL field.
    OpenUrl,
    /// Open a cached file by key (no API call).
    OpenRecent(String),
    Refresh,
    Token,
}

#[cfg(target_os = "macos")]
pub use mac::NativeMenu;

#[cfg(not(target_os = "macos"))]
pub struct NativeMenu;

#[cfg(not(target_os = "macos"))]
impl NativeMenu {
    pub fn new(_ctx: &egui::Context) -> Self {
        Self
    }
    pub fn set_recent(&mut self, _recent: &[Meta]) {}
    pub fn set_file_open(&self, _open: bool) {}
    pub fn poll(&self) -> Vec<MenuAction> {
        Vec::new()
    }
}

/// Menu item ids; recent files are `recent:<file key>`.
const ID_OPEN: &str = "open-url";
const ID_REFRESH: &str = "refresh";
const ID_TOKEN: &str = "token";
const RECENT_PREFIX: &str = "recent:";

fn action_for(id: &str) -> Option<MenuAction> {
    match id {
        ID_OPEN => Some(MenuAction::OpenUrl),
        ID_REFRESH => Some(MenuAction::Refresh),
        ID_TOKEN => Some(MenuAction::Token),
        _ => id
            .strip_prefix(RECENT_PREFIX)
            .map(|key| MenuAction::OpenRecent(key.to_owned())),
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::sync::mpsc::{Receiver, channel};

    use muda::{
        AboutMetadata, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu,
        accelerator::{Accelerator, Code, Modifiers},
    };

    use super::*;
    use crate::cache;

    pub struct NativeMenu {
        // Owns the native menu; dropping it would empty the menu bar.
        _menu: Menu,
        recent: Submenu,
        recent_items: Vec<MenuItem>,
        empty: MenuItem,
        refresh: MenuItem,
        rx: Receiver<String>,
    }

    impl NativeMenu {
        /// Installs the menu bar. Call once the app has finished launching
        /// (e.g. from the eframe app constructor), or winit replaces it.
        pub fn new(ctx: &egui::Context) -> Self {
            let cmd = |code| Some(Accelerator::new(Modifiers::META, code));
            let app = Submenu::new("Figma Lite", true);
            let _ = app.append_items(&[
                &PredefinedMenuItem::about(
                    None,
                    Some(AboutMetadata {
                        name: Some("Figma Lite".into()),
                        version: Some(env!("CARGO_PKG_VERSION").into()),
                        comments: Some(
                            "A lightweight, read-only Figma viewer and inspector.".into(),
                        ),
                        ..Default::default()
                    }),
                ),
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::hide(None),
                &PredefinedMenuItem::hide_others(None),
                &PredefinedMenuItem::show_all(None),
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::quit(None),
            ]);

            let recent = Submenu::new("Open Recent", true);
            let empty = MenuItem::new("No Cached Files", false, None);
            let refresh =
                MenuItem::with_id(ID_REFRESH, "Refresh from Figma", false, cmd(Code::KeyR));
            let file = Submenu::new("File", true);
            let _ = file.append_items(&[
                &MenuItem::with_id(ID_OPEN, "Open URL…", true, cmd(Code::KeyO)),
                &recent,
                &PredefinedMenuItem::separator(),
                &refresh,
                &MenuItem::with_id(ID_TOKEN, "Figma Token…", true, None),
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::close_window(None),
            ]);

            let window = Submenu::new("Window", true);
            let _ = window.append_items(&[
                &PredefinedMenuItem::minimize(None),
                &PredefinedMenuItem::fullscreen(None),
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::bring_all_to_front(None),
            ]);

            let menu = Menu::new();
            let _ = menu.append_items(&[&app, &file, &window]);
            menu.init_for_nsapp();
            window.set_as_windows_menu_for_nsapp();

            // Menu clicks do not wake egui on their own.
            let (tx, rx) = channel();
            let ctx = ctx.clone();
            MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: MenuEvent| {
                let _ = tx.send(e.id.0);
                ctx.request_repaint();
            })));

            Self {
                _menu: menu,
                recent,
                recent_items: Vec::new(),
                empty,
                refresh,
                rx,
            }
        }

        /// Rebuilds File > Open Recent from the cached files (newest first).
        pub fn set_recent(&mut self, recent: &[Meta]) {
            for item in self.recent_items.drain(..) {
                let _ = self.recent.remove(&item);
            }
            let _ = self.recent.remove(&self.empty);
            if recent.is_empty() {
                let _ = self.recent.append(&self.empty);
                return;
            }
            for m in recent {
                let item = MenuItem::with_id(
                    format!("{RECENT_PREFIX}{}", m.file_key),
                    format!("{}  —  {}", m.name, cache::ago(m.fetched_at)),
                    true,
                    None,
                );
                let _ = self.recent.append(&item);
                self.recent_items.push(item);
            }
        }

        /// Refresh needs an open file.
        pub fn set_file_open(&self, open: bool) {
            self.refresh.set_enabled(open);
        }

        pub fn poll(&self) -> Vec<MenuAction> {
            self.rx
                .try_iter()
                .filter_map(|id| action_for(&id))
                .collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_menu_ids_to_actions() {
        assert_eq!(action_for(ID_OPEN), Some(MenuAction::OpenUrl));
        assert_eq!(action_for(ID_REFRESH), Some(MenuAction::Refresh));
        assert_eq!(
            action_for("recent:aBcDeFgHiJkLmNoPqRsTuV"),
            Some(MenuAction::OpenRecent("aBcDeFgHiJkLmNoPqRsTuV".into()))
        );
        assert_eq!(action_for("unknown"), None);
    }
}
