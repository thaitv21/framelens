//! Application state, top/status bars and the glue between panels and background work.

use std::collections::{HashMap, HashSet};

use egui::{Color32, RichText, Ui};

use crate::{
    cache::{self, Cache, Meta},
    canvas::{self, CanvasState, View},
    config::{self, TokenSource},
    figma_url, fonts, inspector,
    jobs::{JobEvent, Jobs, Source, Task},
    layers,
    menu::{MenuAction, NativeMenu},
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

pub struct OpenFile {
    pub key: String,
    pub doc: Document,
    pub meta: Meta,
    pub page: NodeIdx,
    pub selected: Option<NodeIdx>,
    pub hovered: Option<NodeIdx>,
    pub expanded: HashSet<NodeIdx>,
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
            doc,
            meta,
            selected: None,
            hovered: None,
            expanded: HashSet::new(),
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
    translator: Translator,
    /// What translations were last requested for: (file, page, language, node count).
    translations_for: Option<(String, NodeIdx, String, usize)>,
    error: Option<String>,
    notice: Option<String>,
    /// Dev aid: `FIGMA_LITE_SCREENSHOT=out.png` saves a screenshot once loading settles, then exits.
    screenshot_to: Option<std::path::PathBuf>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        fonts::install(&cc.egui_ctx);
        let cache = Cache::open().unwrap_or_else(|e| {
            eprintln!("figma-lite: {e:#}; falling back to a temporary cache");
            Cache::at(std::env::temp_dir().join("figma-lite-cache")).expect("temporary cache")
        });
        crate::progress::init_log(cache.root().join("figma-lite.log"));
        let token = config::load_token();
        let recent = cache.recent();
        let translator = Translator::new(cache.root(), cc.egui_ctx.clone());
        let mut menu = NativeMenu::new(&cc.egui_ctx);
        menu.set_recent(&recent);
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
            translator,
            translations_for: None,
            error: None,
            notice: None,
            screenshot_to: std::env::var_os("FIGMA_LITE_SCREENSHOT").map(Into::into),
            cache,
        };
        // `figma-lite <url-or-key>` opens a file on start.
        if let Some(arg) = std::env::args().nth(1) {
            app.url_input = arg;
            app.show_token_window = false;
            app.open_input(false);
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

    fn handle_menu(&mut self) {
        for action in self.menu.poll() {
            match action {
                MenuAction::OpenUrl => self.focus_url = true,
                MenuAction::OpenRecent(key) => self.open_recent(key),
                MenuAction::Refresh => {
                    if let Some(key) = self.file.as_ref().map(|f| f.key.clone()) {
                        self.open(key, true, None);
                    }
                }
                MenuAction::Token => self.show_token_window = true,
            }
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
                JobEvent::Failed {
                    file_key,
                    task,
                    error,
                } => {
                    if let Some(f) = self.file.as_mut().filter(|f| f.key == file_key) {
                        let (map, page_id) = match &task {
                            Task::Open => (None, None),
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
        self.menu.set_recent(&self.recent);
        self.menu.set_file_open(true);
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
            ui.strong("Figma Lite");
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
            ui.separator();
            self.translate_controls(ui);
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
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.15);
            ui.heading("Figma Lite");
            ui.label("A read-only viewer and inspector. Paste a file URL above and press Open.");
            ui.weak("Files are cached locally: re-opening costs no API calls. Use Refresh when the design changes.");
            ui.add_space(16.0);
            if self.token.is_none() {
                ui.colored_label(Color32::from_rgb(0xE5, 0x9E, 0x2D), "No Figma token yet. Click Token to add one.");
                ui.add_space(8.0);
            }
            if !self.recent.is_empty() {
                ui.strong("Recent files");
                let mut chosen = None;
                for m in &self.recent {
                    let text = format!("{}   ·   fetched {}", m.name, cache::ago(m.fetched_at));
                    if ui.link(text).clicked() {
                        chosen = Some(m.file_key.clone());
                    }
                }
                if let Some(key) = chosen {
                    self.open_recent(key);
                }
            }
        });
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
            Some(Ok(())) => eprintln!("figma-lite: screenshot saved to {}", path.display()),
            _ => eprintln!("figma-lite: could not save screenshot"),
        }
        std::process::exit(0);
    });
    ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(callback));
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.handle_events();
        self.handle_menu();
        self.request_translations();
        let ctx = ui.ctx().clone();
        take_debug_screenshot(&mut self.screenshot_to, &ctx, self.jobs.active().is_empty());

        egui::Panel::top("top_bar").show(ui, |ui| {
            ui.add_space(4.0);
            self.top_bar(ui);
            ui.add_space(2.0);
        });
        egui::Panel::bottom("status_bar").show(ui, |ui| self.status_bar(ui));

        let mut actions = Vec::new();
        if let Some(file) = &mut self.file {
            file.hovered = None;
            egui::Panel::left("layers")
                .resizable(true)
                .default_size(260.0)
                .show(ui, |ui| {
                    layers::show(ui, file, &self.translator, &mut actions)
                });
            egui::Panel::right("inspector")
                .resizable(true)
                .default_size(330.0)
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

        if self.show_token_window {
            self.token_window(&ctx);
        }
    }
}
