//! Application state, top/status bars and the glue between panels and background work.

use std::collections::{HashMap, HashSet};

use egui::{Color32, RichText, Ui};

use crate::{
    bundle,
    cache::{self, Cache, Meta},
    canvas::{self, CanvasState, View},
    config::{self, TokenSource},
    figma_url, fonts, inspector,
    jobs::{JobEvent, Jobs, Source, Task},
    layers, mcp,
    menu::{MenuAction, MenuState, NativeMenu},
    model::{Document, NodeIdx},
    render::Renderer,
    translate::{self, Translator},
};

/// Something a panel asks the app to do after drawing.
pub enum Action {
    SetPage(NodeIdx),
    /// `reveal`: expand the layer tree to the node and scroll to it.
    Select {
        node: Option<NodeIdx>,
        reveal: bool,
    },
    ZoomTo(NodeIdx),
    RenderPage(NodeIdx),
    /// Large files: fetch the layers of one page.
    LoadPage(NodeIdx),
    /// ⇧T: show or hide translations.
    ToggleTranslate,
}

/// State of a per-page background task (previews or layers).
pub enum PageTask {
    Fetching,
    Failed(String),
}

/// Sizes shown in the export dialog.
struct ExportDialog {
    previews: bool,
    preview_count: usize,
    preview_bytes: u64,
    base_bytes: u64,
}

pub struct OpenFile {
    pub key: String,
    /// Shared with the MCP server thread.
    pub doc: std::sync::Arc<Document>,
    pub meta: Meta,
    pub page: NodeIdx,
    pub selected: Option<NodeIdx>,
    pub hovered: Option<NodeIdx>,
    /// The layer under the pointer on the canvas (outlined in the layer tree).
    pub canvas_hovered: Option<NodeIdx>,
    pub expanded: HashSet<NodeIdx>,
    /// Bumped on every change to `expanded` (the layer panel caches its rows).
    pub expanded_rev: u64,
    pub layers: layers::LayerPanel,
    pub scroll_to_selected: bool,
    pub views: HashMap<NodeIdx, View>,
    pub fit_request: Option<egui::Rect>,
    pub canvas: CanvasState,
    pub page_render: HashMap<NodeIdx, PageTask>,
    pub page_load: HashMap<NodeIdx, PageTask>,
}

impl OpenFile {
    fn new(doc: Document, meta: Meta, cache: &Cache) -> Self {
        let mut f = Self {
            key: meta.file_key.clone(),
            page: doc.pages[0],
            doc: std::sync::Arc::new(doc),
            meta,
            selected: None,
            hovered: None,
            canvas_hovered: None,
            expanded: HashSet::new(),
            expanded_rev: 0,
            layers: Default::default(),
            scroll_to_selected: false,
            views: HashMap::new(),
            fit_request: None,
            canvas: CanvasState::default(),
            page_render: HashMap::new(),
            page_load: HashMap::new(),
        };
        f.refresh_svg_ready(cache);
        f
    }

    /// Top-level frames of the current page that have a cached SVG.
    pub fn refresh_svg_ready(&mut self, cache: &Cache) {
        self.canvas.svg_ready = self.doc.nodes[self.page]
            .children
            .iter()
            .copied()
            .filter(|&f| cache.svg_path(&self.key, &self.doc.nodes[f].id).exists())
            .collect();
    }

    /// Visible top-level frames of `page` without a cached SVG.
    pub fn missing_frames(&self, page: NodeIdx) -> Vec<NodeIdx> {
        self.doc.nodes[page]
            .children
            .iter()
            .copied()
            .filter(|&f| {
                let n = &self.doc.nodes[f];
                n.visible
                    && n.bbox.is_some()
                    && (page != self.page || !self.canvas.svg_ready.contains(&f))
            })
            .collect()
    }
}

pub struct App {
    cache: Cache,
    jobs: Jobs,
    renderer: Renderer,
    token: Option<(String, TokenSource)>,
    token_input: String,
    show_token_window: bool,
    url_input: String,
    file: Option<OpenFile>,
    recent: Vec<Meta>,
    /// The macOS menu bar (File > Open Recent, …); a no-op elsewhere.
    menu: NativeMenu,
    /// Focus the URL field on the next frame (File > Open URL…).
    focus_url: bool,
    /// File > Open URL… dialog (macOS, where there is no toolbar).
    show_open_dialog: bool,
    settings: config::Settings,
    /// File > Export… dialog for the open file.
    export_dialog: Option<ExportDialog>,
    /// An import that would replace a newer cached copy: (bundle, cached, incoming).
    import_conflict: Option<(std::path::PathBuf, Meta, Box<bundle::Manifest>)>,
    /// What the MCP server sees; updated every frame.
    mcp_view: mcp::SharedView,
    mcp: Option<mcp::McpServer>,
    mcp_error: Option<String>,
    translator: Translator,
    /// Window title last set (the open file's name).
    title: String,
    /// What translations were last requested for: (file, page, language, node count).
    translations_for: Option<(String, NodeIdx, String, usize)>,
    error: Option<String>,
    notice: Option<String>,
    /// Dev aid: `FRAMELENS_SCREENSHOT=out.png` saves a screenshot once loading settles, then exits.
    screenshot_to: Option<std::path::PathBuf>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        fonts::install(&cc.egui_ctx);
        crate::style::install(&cc.egui_ctx);
        let cache = Cache::open().unwrap_or_else(|e| {
            eprintln!("framelens: {e:#}; falling back to a temporary cache");
            Cache::at(std::env::temp_dir().join("framelens-cache")).expect("temporary cache")
        });
        crate::progress::init_log(cache.root().join("framelens.log"));
        let token = config::load_token();
        let recent = cache.recent();
        let translator = Translator::new(cache.root(), cc.egui_ctx.clone());
        let menu = NativeMenu::new(&cc.egui_ctx);
        let settings = config::load_settings();
        apply_theme(&cc.egui_ctx, settings.theme);
        let mut app = Self {
            jobs: Jobs::new(cc.egui_ctx.clone()),
            renderer: Renderer::new(cc.egui_ctx.clone()),
            show_token_window: token.is_none(),
            token,
            token_input: String::new(),
            url_input: String::new(),
            file: None,
            recent,
            menu,
            focus_url: false,
            show_open_dialog: false,
            settings,
            export_dialog: None,
            import_conflict: None,
            mcp_view: Default::default(),
            mcp: None,
            mcp_error: None,
            translator,
            title: String::new(),
            translations_for: None,
            error: None,
            notice: None,
            screenshot_to: config::env_var("SCREENSHOT").map(Into::into),
            cache,
        };
        // `framelens <url-or-key>` opens a file; `framelens x.framelens` imports one.
        // Older macOS versions pass `-psn_…` to apps started from Finder.
        if let Some(arg) = std::env::args().nth(1).filter(|a| !a.starts_with("-psn_")) {
            app.show_token_window = false;
            if is_bundle(std::path::Path::new(&arg)) {
                app.import(arg.into(), false);
            } else {
                app.url_input = arg;
                app.open_input(false);
            }
        }
        app
    }

    fn token(&self) -> Option<String> {
        self.token.as_ref().map(|(t, _)| t.clone())
    }

    fn open_input(&mut self, refresh: bool) {
        match figma_url::parse(&self.url_input) {
            Some(r) => self.open(r.file_key, refresh, r.node_id),
            None => self.error = Some("Not a Figma file URL or file key.".into()),
        }
    }

    /// Opens a cached file from a Recent list (no API call).
    fn open_recent(&mut self, key: String) {
        self.url_input = key.clone();
        self.open(key, false, None);
    }

    /// Queues the names and text of the current page (and page names) for
    /// translation whenever the page, language or loaded layers change.
    fn request_translations(&mut self) {
        self.translator.poll();
        let Some(file) = &self.file else { return };
        if !self.translator.enabled() {
            self.translations_for = None;
            return;
        }
        let key = (
            file.key.clone(),
            file.page,
            self.translator.target().to_owned(),
            file.doc.nodes.len(),
        );
        if self.translations_for.as_ref() == Some(&key) {
            return;
        }
        let doc = &file.doc;
        let mut strings: Vec<&str> = doc
            .pages
            .iter()
            .map(|&p| doc.nodes[p].name.as_str())
            .collect();
        let mut stack = doc.nodes[file.page].children.clone();
        while let Some(i) = stack.pop() {
            let n = &doc.nodes[i];
            strings.push(&n.name);
            if let Some(t) = &n.text {
                strings.push(t);
            }
            stack.extend_from_slice(&n.children);
        }
        self.translator.request(strings);
        self.translations_for = Some(key);
    }

    /// Menu bar commands in, app state out (check marks, recent files, title).
    fn handle_menu(&mut self, ctx: &egui::Context) {
        for action in self.menu.poll() {
            match action {
                MenuAction::OpenUrl => {
                    self.show_open_dialog = true;
                    self.focus_url = true;
                }
                MenuAction::OpenRecent(key) => self.open_recent(key),
                MenuAction::Refresh => {
                    if let Some(key) = self.file.as_ref().map(|f| f.key.clone()) {
                        self.open(key, true, None);
                    }
                }
                MenuAction::Token => self.show_token_window = true,
                MenuAction::Export => self.start_export(),
                MenuAction::Import => self.pick_import(),
                MenuAction::ToggleTranslate => {
                    self.translator.set_enabled(!self.translator.enabled());
                }
                MenuAction::Language(code) => {
                    self.translator.set_target(code);
                    self.translator.set_enabled(true);
                }
                MenuAction::Theme(theme) => {
                    self.settings.theme = theme;
                    self.save_settings();
                    apply_theme(ctx, theme);
                }
                MenuAction::ToggleMcp => {
                    self.settings.mcp = !self.settings.mcp;
                    self.save_settings();
                }
            }
        }
        let state = MenuState {
            recent: self
                .recent
                .iter()
                .map(|m| {
                    (
                        m.file_key.clone(),
                        format!("{}  —  {}", m.name, cache::ago(m.fetched_at)),
                    )
                })
                .collect(),
            file_open: self.file.is_some(),
            translate: self.translator.enabled(),
            language: self.translator.target().to_owned(),
            theme: self.settings.theme,
            mcp: self.settings.mcp,
            mcp_label: format!("MCP Server (localhost:{})", self.settings.mcp_port),
        };
        self.menu.sync(&state);
        let title = self.file.as_ref().map_or_else(
            || "Framelens".to_owned(),
            |f| format!("{} — Framelens", f.meta.name),
        );
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }

    /// Starts or stops the MCP server to match the settings, and publishes
    /// the open file and selection to it.
    fn update_mcp(&mut self) {
        let want = self.settings.mcp;
        let running = self.mcp.as_ref().map(|s| s.port);
        if want && running != Some(self.settings.mcp_port) && self.mcp_error.is_none() {
            self.mcp = None;
            match mcp::McpServer::start(
                self.settings.mcp_port,
                self.mcp_view.clone(),
                self.cache.clone(),
            ) {
                Ok(s) => self.mcp = Some(s),
                Err(e) => self.mcp_error = Some(format!("{e:#}")),
            }
        } else if !want {
            self.mcp = None;
            self.mcp_error = None;
            *self.mcp_view.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        if self.mcp.is_some() {
            let view = self.file.as_ref().map(|f| mcp::View {
                key: f.key.clone(),
                meta: f.meta.clone(),
                doc: f.doc.clone(),
                page: f.page,
                selected: f.selected,
            });
            *self.mcp_view.lock().unwrap_or_else(|e| e.into_inner()) = view;
        }
    }

    fn import(&mut self, path: std::path::PathBuf, replace_newer: bool) {
        // A running page load or render would write the old version's files
        // into the freshly imported copy.
        if !self.jobs.active().is_empty() {
            self.error = Some("Wait for the current download to finish, then import again.".into());
            return;
        }
        self.error = None;
        self.jobs.import(self.cache.clone(), path, replace_newer);
    }

    /// File > Import…: pick a `.framelens` bundle.
    fn pick_import(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Import a Framelens bundle")
            .add_filter(
                "Framelens bundle",
                &[bundle::EXTENSION, bundle::LEGACY_EXTENSION],
            )
            .pick_file()
        {
            self.import(path, false);
        }
    }

    /// File > Export…: size the bundle and show the dialog.
    fn start_export(&mut self) {
        let Some(file) = &self.file else { return };
        let _ = self.cache.migrate(&file.key);
        let entries = self.cache.file_entries(&file.key, true);
        let (svg, base): (Vec<_>, Vec<_>) = entries
            .iter()
            .partition(|(name, ..)| name.starts_with("svg/"));
        self.export_dialog = Some(ExportDialog {
            previews: true,
            preview_count: svg.len(),
            preview_bytes: svg.iter().map(|(.., n)| n).sum(),
            base_bytes: base.iter().map(|(.., n)| n).sum(),
        });
    }

    fn export_dialog(&mut self, ctx: &egui::Context) {
        let (Some(dialog), Some(file)) = (&mut self.export_dialog, &self.file) else {
            self.export_dialog = None;
            return;
        };
        let mut action = None;
        let modal = egui::Modal::new(egui::Id::unique("export")).show(ctx, |ui| {
            ui.set_width(480.0);
            ui.heading(format!("Export \"{}\"", file.meta.name));
            ui.add_space(6.0);
            let doc = &file.doc;
            let loaded = doc.pages.iter().filter(|&&p| doc.page_loaded(p)).count();
            ui.label(if doc.partial {
                format!("Layers of {loaded} of {} page(s) (large file: pages load on demand).", doc.pages.len())
            } else {
                format!("Layers of all {} page(s).", doc.pages.len())
            });
            ui.checkbox(
                &mut dialog.previews,
                format!(
                    "Include previews ({} frame(s), {})",
                    dialog.preview_count,
                    human_bytes(dialog.preview_bytes)
                ),
            )
            .on_hover_text("Without previews the receiver must render pages again (1 API call per page, needs a token).");
            let size = dialog.base_bytes + if dialog.previews { dialog.preview_bytes } else { 0 };
            ui.weak(format!("Bundle size: about {}", human_bytes(size)));
            ui.add_space(6.0);
            ui.weak("The bundle never contains your Figma token. Anyone who gets it can view this design, even without access in Figma.");
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    action = Some(false);
                }
                if ui.button("Export…").clicked() {
                    action = Some(true);
                }
            });
        });
        match action {
            Some(true) => {
                let previews = dialog.previews;
                self.export_dialog = None;
                self.export_to_picked_file(previews);
            }
            Some(false) => self.export_dialog = None,
            None if modal.should_close() => self.export_dialog = None,
            None => {}
        }
    }

    fn export_to_picked_file(&mut self, previews: bool) {
        let Some(file) = &self.file else { return };
        let Some(mut dest) = rfd::FileDialog::new()
            .set_title("Export a Framelens bundle")
            .add_filter("Framelens bundle", &[bundle::EXTENSION])
            .set_file_name(bundle::default_file_name(&file.meta.name))
            .save_file()
        else {
            return;
        };
        if !is_bundle(&dest) {
            dest.as_mut_os_string()
                .push(format!(".{}", bundle::EXTENSION));
            // The save dialog only confirmed overwriting the name without it.
            if dest.exists() {
                self.error = Some(format!(
                    "{} already exists; export again with another name.",
                    dest.display()
                ));
                return;
            }
        }
        let doc = &file.doc;
        let pages_loaded = doc
            .pages
            .iter()
            .filter(|&&p| doc.page_loaded(p))
            .map(|&p| doc.nodes[p].id.clone())
            .collect();
        let mut strings = std::collections::HashSet::new();
        for n in &doc.nodes {
            strings.insert(n.name.clone());
            if let Some(t) = &n.text {
                strings.insert(t.to_string());
            }
        }
        let meta = self
            .cache
            .read_meta(&file.key)
            .unwrap_or_else(|| file.meta.clone());
        self.error = None;
        self.jobs.export(
            self.cache.clone(),
            bundle::ExportRequest {
                meta,
                pages_loaded,
                strings,
                previews,
                dest,
            },
        );
    }

    /// Asks before an import replaces a newer cached copy.
    fn import_conflict_dialog(&mut self, ctx: &egui::Context) {
        let Some((path, existing, incoming)) = &self.import_conflict else {
            return;
        };
        let mut action = None;
        let modal = egui::Modal::new(egui::Id::unique("import-conflict")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.heading(format!("Replace \"{}\"?", existing.name));
            ui.add_space(6.0);
            ui.label("This computer has a newer copy of this file than the bundle.");
            egui::Grid::new("import-conflict-grid")
                .num_columns(2)
                .show(ui, |ui| {
                    ui.weak("On this computer");
                    ui.label(format!("modified {}", existing.last_modified));
                    ui.end_row();
                    ui.weak("In the bundle");
                    ui.label(format!("modified {}", incoming.last_modified));
                    ui.end_row();
                });
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button("Keep mine").clicked() {
                    action = Some(false);
                }
                if ui.button("Replace with the bundle").clicked() {
                    action = Some(true);
                }
            });
        });
        match action {
            Some(true) => {
                let path = path.clone();
                self.import_conflict = None;
                self.import(path, true);
            }
            Some(false) => self.import_conflict = None,
            None if modal.should_close() => self.import_conflict = None,
            None => {}
        }
    }

    /// `.framelens` files dropped on the window are imported.
    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let (dropped, hovering) = ctx.input(|i| {
            (
                i.raw
                    .dropped_files
                    .iter()
                    .map(|f| f.path().to_path_buf())
                    .filter(|p| !p.as_os_str().is_empty())
                    .collect::<Vec<_>>(),
                !i.raw.hovered_files.is_empty(),
            )
        });
        for path in dropped {
            if is_bundle(&path) {
                self.import(path, false);
            } else {
                self.error = Some(format!(
                    "Not a .{} bundle: {}",
                    bundle::EXTENSION,
                    path.display()
                ));
            }
        }
        if hovering {
            let screen = ctx.content_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::unique("drop-overlay"),
            ));
            painter.rect_filled(screen, 0.0, Color32::from_black_alpha(150));
            painter.text(
                screen.center(),
                egui::Align2::CENTER_CENTER,
                format!("Drop a .{} bundle to import it", bundle::EXTENSION),
                egui::FontId::proportional(22.0),
                Color32::WHITE,
            );
        }
    }

    fn save_settings(&mut self) {
        if let Err(e) = config::save_settings(&self.settings) {
            self.error = Some(format!("{e:#}"));
        }
    }

    fn open(&mut self, key: String, refresh: bool, select: Option<String>) {
        self.error = None;
        self.notice = None;
        self.jobs
            .open(self.cache.clone(), self.token(), key, refresh, select);
    }

    fn handle_events(&mut self) {
        for ev in self.jobs.poll() {
            match ev {
                JobEvent::Opened {
                    doc,
                    meta,
                    source,
                    select,
                } => self.on_opened(*doc, meta, source, select),
                JobEvent::PageRendered {
                    file_key,
                    page_id,
                    failed,
                } => {
                    if let Some(f) = self.file.as_mut().filter(|f| f.key == file_key) {
                        if let Some(&p) = f.doc.by_id.get(&page_id) {
                            f.page_render.remove(&p);
                        }
                        f.refresh_svg_ready(&self.cache);
                    }
                    if failed.is_empty() {
                        self.notice = Some("Page previews downloaded.".into());
                    } else {
                        self.error = Some(format!(
                            "{} frame(s) could not be rendered. First: {}",
                            failed.len(),
                            failed[0]
                        ));
                    }
                }
                JobEvent::Exported {
                    path,
                    bytes,
                    previews,
                } => {
                    self.notice = Some(format!(
                        "Exported {} ({}, {previews} preview(s)).",
                        path.display(),
                        human_bytes(bytes)
                    ));
                }
                JobEvent::Imported { file_key, name } => {
                    self.recent = self.cache.recent();
                    self.translator.reload();
                    self.translations_for = None;
                    crate::progress::log(&format!("imported {name}"));
                    self.open_recent(file_key);
                }
                JobEvent::ImportConflict {
                    path,
                    existing,
                    incoming,
                } => self.import_conflict = Some((path, existing, incoming)),
                JobEvent::Failed {
                    file_key,
                    task,
                    error,
                } => {
                    if let Some(f) = self.file.as_mut().filter(|f| f.key == file_key) {
                        let (map, page_id) = match &task {
                            Task::Open | Task::Export | Task::Import => (None, None),
                            Task::Render { page_id } => (Some(&mut f.page_render), Some(page_id)),
                            Task::LoadPage { page_id } => (Some(&mut f.page_load), Some(page_id)),
                        };
                        if let (Some(map), Some(&p)) =
                            (map, page_id.and_then(|id| f.doc.by_id.get(id)))
                        {
                            map.insert(p, PageTask::Failed(error.clone()));
                        }
                    }
                    self.error = Some(error);
                }
            }
        }
        for r in self.renderer.poll() {
            if let Some(f) = &mut self.file {
                f.canvas.accept(r);
            }
            // Tile images are freed once uploaded; give that memory back.
            crate::mem::request_trim();
        }
    }

    fn on_opened(&mut self, doc: Document, meta: Meta, source: Source, select: Option<String>) {
        let previous = self.file.take().filter(|f| f.key == meta.file_key);
        self.renderer.clear();
        let mut file = OpenFile::new(doc, meta, &self.cache);

        // Keep the user's place across a refresh: page, selection and viewport.
        if let Some(prev) = &previous {
            let id_of = |i: NodeIdx| prev.doc.nodes[i].id.clone();
            if let Some(&p) = file.doc.by_id.get(&id_of(prev.page)) {
                file.page = p;
                if let Some(v) = prev.views.get(&prev.page) {
                    file.views.insert(p, *v);
                }
            }
            file.selected = prev
                .selected
                .and_then(|s| file.doc.by_id.get(&id_of(s)).copied());
            file.expanded = prev
                .expanded
                .iter()
                .filter_map(|&e| file.doc.by_id.get(&id_of(e)).copied())
                .collect();
            file.layers.carry_over(&prev.layers);
            // Other pages may still be fetching; keep their state.
            for (from, to) in [
                (&prev.page_render, &mut file.page_render),
                (&prev.page_load, &mut file.page_load),
            ] {
                for (&p, task) in from {
                    if let (PageTask::Fetching, Some(&np)) = (task, file.doc.by_id.get(&id_of(p))) {
                        to.insert(np, PageTask::Fetching);
                    }
                }
            }
            let loaded: Vec<NodeIdx> = file
                .page_load
                .keys()
                .copied()
                .filter(|&p| file.doc.page_loaded(p))
                .collect();
            for p in loaded {
                file.page_load.remove(&p);
            }
            file.refresh_svg_ready(&self.cache);
        }

        self.notice = Some(match source {
            Source::Cache => format!(
                "Opened from cache (fetched {}). No API call used.",
                cache::ago(file.meta.fetched_at)
            ),
            Source::Network { changed: true } => {
                "Fetched from Figma: file changed, previews need re-rendering.".into()
            }
            Source::Network { changed: false } => {
                "Fetched from Figma: no changes since last fetch.".into()
            }
            Source::PageLoaded => "Page layers loaded and cached.".into(),
        });

        if file.doc.partial
            && !matches!(source, Source::PageLoaded)
            && let Some(n) = &mut self.notice
        {
            n.push_str(" Large file: layers are loaded per page.");
        }
        self.file = Some(file);
        if let Some(idx) = select.and_then(|id| self.file.as_ref()?.doc.by_id.get(&id).copied()) {
            self.apply(Action::Select {
                node: Some(idx),
                reveal: true,
            });
            self.apply(Action::ZoomTo(idx));
        }
        self.recent = self.cache.recent();
    }

    fn apply(&mut self, action: Action) {
        if let Action::ToggleTranslate = action {
            self.translator.set_enabled(!self.translator.enabled());
            return;
        }
        let Some(file) = &mut self.file else { return };
        match action {
            Action::ToggleTranslate => {}
            Action::SetPage(p) => {
                if file.page != p {
                    file.page = p;
                    file.canvas.reset();
                    self.renderer.clear();
                    file.refresh_svg_ready(&self.cache);
                }
            }
            Action::Select { node, reveal } => {
                file.selected = node;
                if let (Some(n), true) = (node, reveal) {
                    let ancestors: Vec<_> = file.doc.ancestors(n).collect();
                    file.expanded.extend(ancestors);
                    file.expanded_rev += 1;
                    file.scroll_to_selected = true;
                    if let Some(p) = file.doc.page_of(n) {
                        self.apply(Action::SetPage(p));
                    }
                }
            }
            Action::ZoomTo(n) => {
                if let Some(p) = file.doc.page_of(n) {
                    let bbox = file.doc.nodes[n].bbox;
                    self.apply(Action::SetPage(p));
                    if let Some(f) = &mut self.file {
                        f.fit_request = bbox;
                    }
                }
            }
            Action::RenderPage(p) => {
                let ids: Vec<String> = file
                    .missing_frames(p)
                    .iter()
                    .map(|&f| file.doc.nodes[f].id.clone())
                    .collect();
                if ids.is_empty() {
                    return;
                }
                file.page_render.insert(p, PageTask::Fetching);
                let (key, page_id) = (file.key.clone(), file.doc.nodes[p].id.clone());
                self.error = None;
                self.jobs
                    .render_page(self.cache.clone(), self.token(), key, page_id, ids);
            }
            Action::LoadPage(p) => {
                if file.doc.page_loaded(p)
                    || matches!(file.page_load.get(&p), Some(PageTask::Fetching))
                {
                    return;
                }
                let ids: Vec<String> = file.doc.nodes[p]
                    .children
                    .iter()
                    .map(|&c| file.doc.nodes[c].id.clone())
                    .collect();
                if ids.is_empty() {
                    return;
                }
                file.page_load.insert(p, PageTask::Fetching);
                let (key, page_id) = (file.key.clone(), file.doc.nodes[p].id.clone());
                self.error = None;
                self.jobs
                    .load_page(self.cache.clone(), self.token(), key, page_id, ids);
            }
        }
    }

    fn top_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.strong("Framelens");
            ui.separator();
            let input = ui.add(
                egui::TextEdit::singleline(&mut self.url_input)
                    .hint_text("Paste a Figma file URL or key")
                    .desired_width(380.0),
            );
            if std::mem::take(&mut self.focus_url) {
                input.request_focus();
            }
            let enter = input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui
                .button("Open")
                .on_hover_text("Uses the cache when available (no API call)")
                .clicked()
                || enter
            {
                self.open_input(false);
            }
            let has_file = self.file.is_some();
            let refresh = ui
                .add_enabled(has_file, egui::Button::new("⟳ Refresh"))
                .on_hover_text("Re-fetch the file from Figma (1 API call)")
                .clicked();
            if refresh && let Some(key) = self.file.as_ref().map(|f| f.key.clone()) {
                self.open(key, true, None);
            }
            ui.menu_button("Recent", |ui| {
                if self.recent.is_empty() {
                    ui.label("Nothing cached yet");
                }
                let mut chosen = None;
                for m in &self.recent {
                    if ui
                        .button(format!("{}  ·  {}", m.name, cache::ago(m.fetched_at)))
                        .clicked()
                    {
                        chosen = Some(m.file_key.clone());
                    }
                }
                if let Some(key) = chosen {
                    self.open_recent(key);
                    ui.close();
                }
            });
            if ui.button("Token").clicked() {
                self.show_token_window = true;
            }
            if ui
                .add_enabled(has_file, egui::Button::new("Export…"))
                .clicked()
            {
                self.start_export();
            }
            if ui.button("Import…").clicked() {
                self.pick_import();
            }
            ui.separator();
            self.translate_controls(ui);
            ui.separator();
            self.settings_menu(ui);
        });
    }

    /// Theme and MCP server, for platforms without the native menu bar.
    fn settings_menu(&mut self, ui: &mut Ui) {
        ui.menu_button("⚙", |ui| {
            ui.label("Appearance");
            for theme in config::Theme::ALL {
                if ui
                    .radio(self.settings.theme == theme, theme.label())
                    .clicked()
                {
                    self.settings.theme = theme;
                    self.save_settings();
                    apply_theme(ui.ctx(), theme);
                }
            }
            ui.separator();
            let mut mcp = self.settings.mcp;
            if ui
                .checkbox(
                    &mut mcp,
                    format!("MCP server (localhost:{})", self.settings.mcp_port),
                )
                .changed()
            {
                self.settings.mcp = mcp;
                self.save_settings();
            }
        });
    }

    fn translate_controls(&mut self, ui: &mut Ui) {
        let on = self.translator.enabled();
        if ui
            .selectable_label(on, "文A Translate")
            .on_hover_text(
                "Show layer names and text in your language (⇧T).\n\
                 Text is sent to Google Translate once and cached locally.",
            )
            .clicked()
        {
            self.translator.set_enabled(!on);
        }
        let current = self.translator.target().to_owned();
        let mut chosen = None;
        egui::ComboBox::from_id_salt("translate-target")
            .selected_text(translate::language_name(&current))
            .show_ui(ui, |ui| {
                for &(code, name) in translate::LANGUAGES {
                    if ui.selectable_label(code == current, name).clicked() {
                        chosen = Some(code);
                    }
                }
            });
        if let Some(code) = chosen {
            self.translator.set_target(code);
            self.translator.set_enabled(true);
        }
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let active = self.jobs.active();
            if !active.is_empty() {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(250));
                ui.spinner();
                ui.label(active.join(" · "));
                ui.separator();
            }
            if let Some(f) = &self.file {
                ui.label(&f.meta.name);
                ui.weak(format!(
                    "v{} · fetched {}",
                    f.meta.version,
                    cache::ago(f.meta.fetched_at)
                ));
                ui.separator();
            }
            ui.weak(format!(
                "API calls this month: {}",
                self.cache.api_calls_this_month()
            ))
            .on_hover_text("Counted locally by this app. Image downloads are not API calls.");
            if let Some(server) = &self.mcp {
                ui.separator();
                let url = format!("http://127.0.0.1:{}/mcp", server.port);
                let resp = ui
                    .weak(format!("MCP · localhost:{}", server.port))
                    .on_hover_text(format!(
                        "AI agents can read the open file and selection.\n\
                         Claude Code: claude mcp add --transport http framelens {url}\n\
                         Click to copy the URL."
                    ));
                if resp.clicked() {
                    ui.ctx().copy_text(url);
                }
            } else if let Some(e) = &self.mcp_error {
                ui.separator();
                ui.colored_label(Color32::from_rgb(0xE5, 0x9E, 0x2D), e);
            }
            if self.translator.enabled() && self.translator.pending() > 0 {
                ui.separator();
                ui.spinner();
                ui.weak(format!(
                    "Translating {} text(s)…",
                    self.translator.pending()
                ));
            }
            if let Some(e) = self.translator.error.clone() {
                ui.separator();
                ui.colored_label(Color32::from_rgb(0xE5, 0x9E, 0x2D), &e);
                if ui.small_button("✕").clicked() {
                    self.translator.error = None;
                }
            }
            if let Some(e) = self.error.clone() {
                ui.separator();
                ui.colored_label(Color32::from_rgb(0xE5, 0x48, 0x4D), &e);
                if ui.small_button("✕").clicked() {
                    self.error = None;
                }
            } else if let Some(n) = &self.notice {
                ui.separator();
                ui.weak(n);
            }
        });
    }

    fn start_screen(&mut self, ui: &mut Ui) {
        const WIDTH: f32 = 560.0;
        let mut open = None;
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() * 0.14).max(24.0));
            ui.label(RichText::new("Framelens").size(30.0).strong());
            ui.weak("A fast, read-only viewer and inspector for Figma files.");
            ui.add_space(20.0);
            egui::Frame::group(ui.style())
                .fill(ui.visuals().faint_bg_color)
                .stroke(egui::Stroke::NONE)
                .corner_radius(10)
                .inner_margin(16)
                .show(ui, |ui| {
                    ui.set_width(WIDTH);
                    ui.horizontal(|ui| {
                        let input = ui.add(
                            egui::TextEdit::singleline(&mut self.url_input)
                                .hint_text("Paste a Figma file URL or key")
                                .desired_width(WIDTH - 90.0)
                                .margin(egui::vec2(8.0, 6.0)),
                        );
                        let enter =
                            input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        let button = egui::Button::new(
                            RichText::new("Open").color(Color32::WHITE).strong(),
                        )
                        .fill(crate::style::ACCENT)
                        .min_size(egui::vec2(72.0, 30.0));
                        if ui.add(button).clicked() || enter {
                            open = Some(None);
                        }
                    });
                    ui.add_space(4.0);
                    ui.weak("Opened files are cached on this computer: opening them again needs no API call.");
                    if self.token.is_none() {
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            ui.colored_label(
                                Color32::from_rgb(0xE5, 0x9E, 0x2D),
                                "No Figma token yet.",
                            );
                            if ui.button("Add token…").clicked() {
                                self.show_token_window = true;
                            }
                        });
                    }
                });
            if !self.recent.is_empty() {
                ui.add_space(22.0);
                ui.allocate_ui(egui::vec2(WIDTH + 32.0, 0.0), |ui| {
                    ui.label(RichText::new("RECENT").small().weak());
                    ui.add_space(2.0);
                    for m in &self.recent {
                        let row = egui::Button::new(RichText::new(&m.name))
                            .shortcut_text(RichText::new(cache::ago(m.fetched_at)).weak())
                            .frame_when_inactive(false)
                            .min_size(egui::vec2(WIDTH + 32.0, 32.0));
                        if ui.add(row).on_hover_text(&m.file_key).clicked() {
                            open = Some(Some(m.file_key.clone()));
                        }
                    }
                });
            }
        });
        match open {
            Some(Some(key)) => self.open_recent(key),
            Some(None) => self.open_input(false),
            None => {}
        }
    }

    /// File > Open URL…: a URL field and the cached files.
    fn open_dialog(&mut self, ctx: &egui::Context) {
        let mut open = None;
        let modal = egui::Modal::new(egui::Id::unique("open-url")).show(ctx, |ui| {
            ui.set_width(520.0);
            ui.heading("Open a Figma file");
            ui.add_space(6.0);
            let input = ui.add(
                egui::TextEdit::singleline(&mut self.url_input)
                    .hint_text("Paste a Figma file URL or key")
                    .desired_width(f32::INFINITY),
            );
            if std::mem::take(&mut self.focus_url) {
                input.request_focus();
            }
            let enter = input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.weak("Uses the cache when the file was opened before: no API call.");
            if !self.recent.is_empty() {
                ui.add_space(10.0);
                ui.strong("Recent");
                for m in &self.recent {
                    let text = format!("{}   ·   fetched {}", m.name, cache::ago(m.fetched_at));
                    if ui.link(text).clicked() {
                        open = Some(Ok(m.file_key.clone()));
                    }
                }
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    open = Some(Err(()));
                }
                let can_open = !self.url_input.trim().is_empty();
                if ui
                    .add_enabled(can_open, egui::Button::new("Open"))
                    .clicked()
                    || (enter && can_open)
                {
                    open = Some(Ok(String::new()));
                }
            });
        });
        match open {
            Some(Ok(key)) if !key.is_empty() => {
                self.show_open_dialog = false;
                self.open_recent(key);
            }
            Some(Ok(_)) => {
                self.show_open_dialog = false;
                self.open_input(false);
            }
            Some(Err(())) => self.show_open_dialog = false,
            None if modal.should_close() => self.show_open_dialog = false,
            None => {}
        }
    }

    fn token_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_token_window;
        egui::Window::new("Figma access token")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label("Create a personal access token in Figma → Settings → Security,");
                ui.label("with read access to file content.");
                match &self.token {
                    Some((_, TokenSource::Env)) => {
                        ui.weak(
                            "Currently using FIGMA_TOKEN from the environment (it takes priority).",
                        );
                    }
                    Some((_, TokenSource::File)) => {
                        ui.weak("A token is saved.");
                    }
                    None => {
                        ui.weak("No token configured.");
                    }
                }
                ui.add(
                    egui::TextEdit::singleline(&mut self.token_input)
                        .password(true)
                        .hint_text("figd_…"),
                );
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            !self.token_input.trim().is_empty(),
                            egui::Button::new("Save"),
                        )
                        .clicked()
                    {
                        match config::save_token(&self.token_input) {
                            Ok(path) => {
                                self.token = config::load_token();
                                self.token_input.clear();
                                self.notice = Some(format!("Token saved to {}", path.display()));
                                self.show_token_window = false;
                            }
                            Err(e) => self.error = Some(format!("{e:#}")),
                        }
                    }
                    if let Some(path) = config::token_path() {
                        ui.weak(RichText::new(path.display().to_string()).small());
                    }
                });
            });
        self.show_token_window &= open;
    }
}

fn is_bundle(path: &std::path::Path) -> bool {
    path.extension().is_some_and(|e| {
        e.eq_ignore_ascii_case(bundle::EXTENSION)
            || e.eq_ignore_ascii_case(bundle::LEGACY_EXTENSION)
    })
}

fn human_bytes(n: u64) -> String {
    match n {
        0..1_000 => format!("{n} B"),
        1_000..1_000_000 => format!("{:.0} KB", n as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", n as f64 / 1e6),
        _ => format!("{:.2} GB", n as f64 / 1e9),
    }
}

/// Applies a theme to egui and to the native window chrome.
fn apply_theme(ctx: &egui::Context, theme: config::Theme) {
    use config::Theme;
    let (pref, system) = match theme {
        Theme::System => (
            egui::ThemePreference::System,
            egui::SystemTheme::SystemDefault,
        ),
        Theme::Light => (egui::ThemePreference::Light, egui::SystemTheme::Light),
        Theme::Dark => (egui::ThemePreference::Dark, egui::SystemTheme::Dark),
    };
    ctx.set_theme(pref);
    ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(system));
}

fn take_debug_screenshot(slot: &mut Option<std::path::PathBuf>, ctx: &egui::Context, idle: bool) {
    if slot.is_none() {
        return;
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(200));
    if !idle || ctx.input(|i| i.time) < 3.0 {
        return;
    }
    let path = slot.take().expect("checked above");
    let callback = egui::ScreenshotCallback::new(move |image| {
        let [w, h] = image.resolution();
        let bytes: Vec<u8> = image.pixels().iter().flat_map(|c| c.to_array()).collect();
        let saved = resvg::tiny_skia::IntSize::from_wh(w as u32, h as u32)
            .and_then(|size| resvg::tiny_skia::Pixmap::from_vec(bytes, size))
            .map(|p| p.save_png(&path));
        match saved {
            Some(Ok(())) => eprintln!("framelens: screenshot saved to {}", path.display()),
            _ => eprintln!("framelens: could not save screenshot"),
        }
        std::process::exit(0);
    });
    ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(callback));
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.handle_events();
        self.request_translations();
        let ctx = ui.ctx().clone();
        self.handle_menu(&ctx);
        self.update_mcp();
        take_debug_screenshot(&mut self.screenshot_to, &ctx, self.jobs.active().is_empty());

        if !NativeMenu::IS_NATIVE {
            egui::Panel::top("top_bar").show(ui, |ui| {
                ui.add_space(4.0);
                self.top_bar(ui);
                ui.add_space(2.0);
            });
        }
        egui::Panel::bottom("status_bar").show(ui, |ui| self.status_bar(ui));

        let mut actions = Vec::new();
        if let Some(file) = &mut self.file {
            file.hovered = None;
            let canvas_hover = file.canvas_hovered;
            egui::Panel::left("layers")
                .resizable(true)
                .default_size(260.0)
                .size_range(200.0..=480.0)
                .frame(
                    egui::Frame::side_top_panel(ui.style())
                        .inner_margin(egui::Margin::symmetric(0, 4)),
                )
                .show(ui, |ui| {
                    layers::show(ui, file, canvas_hover, &self.translator, &mut actions)
                });
            egui::Panel::right("inspector")
                .resizable(true)
                .default_size(330.0)
                .size_range(260.0..=560.0)
                .frame(
                    egui::Frame::side_top_panel(ui.style())
                        .inner_margin(egui::Margin::symmetric(0, 4)),
                )
                .show(ui, |ui| inspector::show(ui, file, &self.translator));
            egui::CentralPanel::no_frame().show(ui, |ui| {
                canvas::show(
                    ui,
                    file,
                    &self.renderer,
                    &self.cache,
                    &self.translator,
                    &mut actions,
                );
            });
        } else {
            egui::CentralPanel::default().show(ui, |ui| self.start_screen(ui));
        }
        for a in actions {
            self.apply(a);
        }

        if self.show_open_dialog {
            self.open_dialog(&ctx);
        }
        if self.export_dialog.is_some() {
            self.export_dialog(&ctx);
        }
        if self.import_conflict.is_some() {
            self.import_conflict_dialog(&ctx);
        }
        self.handle_dropped_files(&ctx);
        if self.show_token_window {
            self.token_window(&ctx);
        }
    }
}
