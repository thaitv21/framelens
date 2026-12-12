//! Native application menu (macOS menu bar). Every app command lives here:
//! File (open, recent, refresh, token), View (translation, appearance) and
//! the MCP server switch in the app menu.
//!
//! The app pushes its state with [`NativeMenu::sync`] and receives commands
//! from [`NativeMenu::poll`]. Other platforms have no native menu and the app
//! draws an in-window toolbar instead ([`NativeMenu::IS_NATIVE`]).

use crate::config::Theme;

/// What a menu item asks the app to do.
#[derive(Debug, Clone, PartialEq)]
pub enum MenuAction {
    /// Show the Open URL dialog.
    OpenUrl,
    /// Open a cached file by key (no API call).
    OpenRecent(String),
    Refresh,
    Token,
    Export,
    Import,
    ToggleTranslate,
    Language(&'static str),
    Theme(Theme),
    ToggleMcp,
}

/// What the menu shows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MenuState {
    /// (file key, title), newest first.
    pub recent: Vec<(String, String)>,
    pub file_open: bool,
    pub translate: bool,
    pub language: String,
    pub theme: Theme,
    pub mcp: bool,
    /// e.g. "MCP Server (localhost:3850)".
    pub mcp_label: String,
}

#[cfg(target_os = "macos")]
pub use mac::NativeMenu;

#[cfg(not(target_os = "macos"))]
pub struct NativeMenu;

#[cfg(not(target_os = "macos"))]
impl NativeMenu {
    pub const IS_NATIVE: bool = false;
    pub fn new(_ctx: &egui::Context) -> Self {
        Self
    }
    pub fn sync(&mut self, _state: &MenuState) {}
    pub fn poll(&mut self) -> Vec<MenuAction> {
        Vec::new()
    }
}

const ID_OPEN: &str = "open-url";
const ID_REFRESH: &str = "refresh";
const ID_TOKEN: &str = "token";
const ID_EXPORT: &str = "export";
const ID_IMPORT: &str = "import";
const ID_TRANSLATE: &str = "translate";
const ID_MCP: &str = "mcp";
const RECENT_PREFIX: &str = "recent:";
const LANG_PREFIX: &str = "lang:";
const THEME_PREFIX: &str = "theme:";

fn action_for(id: &str) -> Option<MenuAction> {
    match id {
        ID_OPEN => return Some(MenuAction::OpenUrl),
        ID_REFRESH => return Some(MenuAction::Refresh),
        ID_TOKEN => return Some(MenuAction::Token),
        ID_EXPORT => return Some(MenuAction::Export),
        ID_IMPORT => return Some(MenuAction::Import),
        ID_TRANSLATE => return Some(MenuAction::ToggleTranslate),
        ID_MCP => return Some(MenuAction::ToggleMcp),
        _ => {}
    }
    if let Some(key) = id.strip_prefix(RECENT_PREFIX) {
        return Some(MenuAction::OpenRecent(key.to_owned()));
    }
    if let Some(code) = id.strip_prefix(LANG_PREFIX) {
        return crate::translate::LANGUAGES
            .iter()
            .find(|(c, _)| *c == code)
            .map(|(c, _)| MenuAction::Language(c));
    }
    let key = id.strip_prefix(THEME_PREFIX)?;
    Theme::ALL
        .into_iter()
        .find(|t| t.key() == key)
        .map(MenuAction::Theme)
}

#[cfg(target_os = "macos")]
mod mac {
    use std::sync::mpsc::{Receiver, channel};

    use muda::{
        AboutMetadata, CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu,
        accelerator::{Accelerator, Code, Modifiers},
    };

    use super::*;
    use crate::translate::LANGUAGES;

    pub struct NativeMenu {
        // Owns the native menu; dropping it would empty the menu bar.
        _menu: Menu,
        recent: Submenu,
        recent_items: Vec<MenuItem>,
        empty: MenuItem,
        refresh: MenuItem,
        export: MenuItem,
        translate: CheckMenuItem,
        languages: Vec<(&'static str, CheckMenuItem)>,
        themes: Vec<(Theme, CheckMenuItem)>,
        mcp: CheckMenuItem,
        rx: Receiver<String>,
        shown: Option<MenuState>,
    }

    impl NativeMenu {
        pub const IS_NATIVE: bool = true;

        /// Installs the menu bar. Call once the app has finished launching
        /// (e.g. from the eframe app constructor), or winit replaces it.
        pub fn new(ctx: &egui::Context) -> Self {
            let cmd = |code| Some(Accelerator::new(Modifiers::META, code));

            let mcp = CheckMenuItem::with_id(ID_MCP, "MCP Server", true, false, None);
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
                        icon: crate::icon::rgba(256)
                            .and_then(|px| muda::Icon::from_rgba(px, 256, 256).ok()),
                        ..Default::default()
                    }),
                ),
                &PredefinedMenuItem::separator(),
                &MenuItem::with_id(ID_TOKEN, "Figma Token…", true, None),
                &mcp,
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
            let export = MenuItem::with_id(ID_EXPORT, "Export…", false, cmd(Code::KeyE));
            let file = Submenu::new("File", true);
            let _ = file.append_items(&[
                &MenuItem::with_id(ID_OPEN, "Open URL…", true, cmd(Code::KeyO)),
                &recent,
                &PredefinedMenuItem::separator(),
                &refresh,
                &PredefinedMenuItem::separator(),
                &export,
                &MenuItem::with_id(ID_IMPORT, "Import…", true, cmd(Code::KeyI)),
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::close_window(None),
            ]);

            // No ⇧T accelerator here: the menu would swallow capital T typed
            // into text fields. The canvas handles ⇧T itself.
            let translate =
                CheckMenuItem::with_id(ID_TRANSLATE, "Translate Text  (⇧T)", true, false, None);
            let languages: Vec<_> = LANGUAGES
                .iter()
                .map(|&(code, name)| {
                    let item = CheckMenuItem::with_id(
                        format!("{LANG_PREFIX}{code}"),
                        name,
                        true,
                        false,
                        None,
                    );
                    (code, item)
                })
                .collect();
            let translate_to = Submenu::new("Translate To", true);
            for (_, item) in &languages {
                let _ = translate_to.append(item);
            }
            let themes: Vec<_> = Theme::ALL
                .into_iter()
                .map(|t| {
                    let id = format!("{THEME_PREFIX}{}", t.key());
                    (t, CheckMenuItem::with_id(id, t.label(), true, false, None))
                })
                .collect();
            let appearance = Submenu::new("Appearance", true);
            for (_, item) in &themes {
                let _ = appearance.append(item);
            }
            let view = Submenu::new("View", true);
            let _ = view.append_items(&[
                &translate,
                &translate_to,
                &PredefinedMenuItem::separator(),
                &appearance,
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::fullscreen(None),
            ]);

            let window = Submenu::new("Window", true);
            let _ = window.append_items(&[
                &PredefinedMenuItem::minimize(None),
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::bring_all_to_front(None),
            ]);

            // No "Show Tab Bar" in View and no window tabs: one window only.
            // SAFETY: a class property setter on NSWindow, called on the main thread.
            unsafe {
                let _: () = objc2::msg_send![
                    objc2::class!(NSWindow),
                    setAllowsAutomaticWindowTabbing: false
                ];
            }

            let menu = Menu::new();
            let _ = menu.append_items(&[&app, &file, &view, &window]);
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
                export,
                translate,
                languages,
                themes,
                mcp,
                rx,
                shown: None,
            }
        }

        /// Updates whatever differs from what is shown. Check marks are always
        /// re-applied: AppKit toggles them on click before the app decides.
        pub fn sync(&mut self, state: &MenuState) {
            let shown = self.shown.take();
            if shown.as_ref().is_none_or(|s| s.recent != state.recent) {
                self.set_recent(&state.recent);
            }
            if shown
                .as_ref()
                .is_none_or(|s| s.file_open != state.file_open)
            {
                self.refresh.set_enabled(state.file_open);
                self.export.set_enabled(state.file_open);
            }
            if shown
                .as_ref()
                .is_none_or(|s| s.mcp_label != state.mcp_label)
            {
                self.mcp.set_text(&state.mcp_label);
            }
            if shown.as_ref() != Some(state) {
                self.translate.set_checked(state.translate);
                for (code, item) in &self.languages {
                    item.set_checked(*code == state.language);
                }
                for (theme, item) in &self.themes {
                    item.set_checked(*theme == state.theme);
                }
                self.mcp.set_checked(state.mcp);
            }
            self.shown = Some(state.clone());
        }

        fn set_recent(&mut self, recent: &[(String, String)]) {
            for item in self.recent_items.drain(..) {
                let _ = self.recent.remove(&item);
            }
            let _ = self.recent.remove(&self.empty);
            if recent.is_empty() {
                let _ = self.recent.append(&self.empty);
                return;
            }
            for (key, title) in recent {
                let item = MenuItem::with_id(format!("{RECENT_PREFIX}{key}"), title, true, None);
                let _ = self.recent.append(&item);
                self.recent_items.push(item);
            }
        }

        pub fn poll(&mut self) -> Vec<MenuAction> {
            let actions: Vec<_> = self
                .rx
                .try_iter()
                .filter_map(|id| action_for(&id))
                .collect();
            if !actions.is_empty() {
                // Re-assert check marks after the app has handled the clicks.
                self.shown = None;
            }
            actions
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
        assert_eq!(action_for(ID_TRANSLATE), Some(MenuAction::ToggleTranslate));
        assert_eq!(
            action_for("recent:aBcDeFgHiJkLmNoPqRsTuV"),
            Some(MenuAction::OpenRecent("aBcDeFgHiJkLmNoPqRsTuV".into()))
        );
        assert_eq!(action_for("lang:vi"), Some(MenuAction::Language("vi")));
        assert_eq!(action_for("lang:xx"), None);
        assert_eq!(
            action_for("theme:dark"),
            Some(MenuAction::Theme(Theme::Dark))
        );
        assert_eq!(action_for("unknown"), None);
    }
}
