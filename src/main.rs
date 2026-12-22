// Shadow — un navigateur web minimaliste construit en Rust.
//
// Architecture :
//   - `tao` gère la fenêtre native et la boucle d'événements.
//   - `wry` fournit les WebView (WebView2 sous Windows) : une WebView « chrome »
//     pour l'interface (onglets, barre d'adresse, favoris) et une WebView par onglet
//     pour le contenu des pages.
//   - Toute la logique (onglets, navigation, favoris, historique, raccourcis) vit ici.
//
// Les assets de l'interface se trouvent dans `ui/` et sont embarqués dans le binaire.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop, EventLoopBuilder, EventLoopProxy};
use tao::window::{Icon, Window, WindowBuilder};
#[cfg(windows)]
use wry::WebViewBuilderExtWindows;
use wry::dpi::{LogicalPosition, LogicalSize};
use wry::{NewWindowResponse, PageLoadEvent, Rect, WebContext, WebView, WebViewBuilder};

// Mesures CSS de `ui/chrome.html` (dock de 56 px à 10 px du bas, étagère de favoris
// de 32 px juste au-dessus). La WebView de contenu s'arrête juste au-dessus du dock
// (et de l'étagère quand des favoris existent) pour laisser l'interface cliquable.
const DOCK_INSET: f64 = 78.0;
const SHELF_INSET: f64 = 40.0;
const CHROME_HTML: &str = include_str!("../ui/chrome.html");
const START_PAGE: &str = include_str!("../ui/start.html");
const SHORTCUTS_JS: &str = include_str!("../ui/shortcuts.js");

const START_TITLE: &str = "Nouvel onglet";
const SEARCH_ENDPOINT: &str = "https://duckduckgo.com/";
const MAX_HISTORY: usize = 400;
const MIN_ZOOM: f64 = 0.25;
const MAX_ZOOM: f64 = 3.0;

// ---------------------------------------------------------------------------
// Événements internes (les callbacks wry sont renvoyés vers la boucle principale)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Source {
    Chrome,
    Tab(u64),
}

#[derive(Debug, Clone)]
enum UserEvent {
    Ipc {
        source: Source,
        body: String,
    },
    TitleChanged {
        tab_id: u64,
        title: String,
    },
    Navigated {
        tab_id: u64,
        url: String,
    },
    PageLoad {
        tab_id: u64,
        finished: bool,
    },
    NewWindow {
        url: String,
    },
}

// ---------------------------------------------------------------------------
// Messages IPC
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ChromeCommand {
    Ready,
    NewTab {
        #[serde(default)]
        url: Option<String>,
    },
    CloseTab {
        id: u64,
    },
    ActivateTab {
        id: u64,
    },
    Navigate {
        input: String,
    },
    Back,
    Forward,
    Reload,
    Home,
    ToggleBookmark,
    RemoveBookmark {
        url: String,
    },
    OpenUrl {
        url: String,
        #[serde(default)]
        new_tab: bool,
    },
    ClearHistory,
    Zoom {
        delta: f64,
    },
    #[serde(rename = "devtools")]
    DevTools,
    Print,
    FocusContent,
    FocusAddress,
    OpenExtensionsFolder,
    ImportChromeExtension {
        id: String,
    },
    RefreshChromeExtensions,
    Overlay {
        open: bool,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ContentMessage {
    Shortcut { action: String },
    Url { url: String },
}

// ---------------------------------------------------------------------------
// Données persistantes
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Bookmark {
    title: String,
    url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HistoryEntry {
    title: String,
    url: String,
    time: u64,
}

/// Extension non empaquetée détectée dans `%APPDATA%\Shadow\extensions`.
#[derive(Debug, Clone, Serialize)]
struct ExtensionInfo {
    name: String,
    version: String,
    description: String,
}

/// Extension installée dans Chrome, prête à être copiée dans Shadow.
#[derive(Debug, Clone)]
struct ChromeExtension {
    id: String,
    name: String,
    version: String,
    description: String,
    profile: String,
    source: PathBuf,
}

// ---------------------------------------------------------------------------
// Onglet et navigateur
// ---------------------------------------------------------------------------

struct Tab {
    id: u64,
    webview: WebView,
    url: String,
    title: String,
    is_new_tab: bool,
    loading: bool,
    can_go_back: bool,
    can_go_forward: bool,
    zoom: f64,
}

struct Browser {
    // Les WebView sont déclarées avant `window` pour être détruites avant la fenêtre parente.
    chrome: WebView,
    tabs: Vec<Tab>,
    active: u64,
    next_id: u64,
    bookmarks: Vec<Bookmark>,
    history: Vec<HistoryEntry>,
    bookmarks_path: PathBuf,
    history_path: PathBuf,
    cache_dir: PathBuf,
    extensions_dir: PathBuf,
    extensions: Vec<ExtensionInfo>,
    chrome_extensions: Vec<ChromeExtension>,
    restart_needed: bool,
    overlay_open: bool,
    window: Window,
}

impl Browser {
    fn new(
        event_loop: &EventLoop<UserEvent>,
        proxy: EventLoopProxy<UserEvent>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let config_dir = config_dir();
        let cache_dir = cache_dir();
        let extensions_dir = config_dir.join("extensions");
        std::fs::create_dir_all(&config_dir)?;
        std::fs::create_dir_all(&cache_dir)?;
        std::fs::create_dir_all(&extensions_dir)?;
        let extensions = scan_extensions(&extensions_dir);
        let chrome_extensions = scan_chrome_extensions();

        let window = WindowBuilder::new()
            .with_title("Shadow")
            .with_inner_size(LogicalSize::new(1280.0, 800.0))
            .with_min_inner_size(LogicalSize::new(680.0, 440.0))
            .with_window_icon(app_icon())
            .build(event_loop)?;

        let bookmarks_path = config_dir.join("bookmarks.json");
        let history_path = config_dir.join("history.json");
        let bookmarks: Vec<Bookmark> = load_json(&bookmarks_path);
        let history: Vec<HistoryEntry> = load_json(&history_path);

        // WebView de l'interface (barre d'onglets, barre d'adresse, menus).
        let mut chrome_ctx = WebContext::new(Some(cache_dir.join("webview2")));
        let chrome_proxy = proxy.clone();
        let chrome_builder = WebViewBuilder::new_with_web_context(&mut chrome_ctx)
            .with_html(CHROME_HTML)
            .with_bounds(initial_chrome_bounds(&window))
            .with_ipc_handler(move |req: wry::http::Request<String>| {
                let _ = chrome_proxy.send_event(UserEvent::Ipc {
                    source: Source::Chrome,
                    body: req.body().clone(),
                });
            });
        #[cfg(windows)]
        let chrome_builder = chrome_builder
            .with_browser_extensions_enabled(true)
            .with_extensions_path(extensions_dir.clone())
            .with_browser_accelerator_keys(false);
        let chrome = chrome_builder.build_as_child(&window)?;

        let mut browser = Self {
            window,
            chrome,
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
            bookmarks,
            history,
            bookmarks_path,
            history_path,
            cache_dir,
            extensions_dir,
            extensions,
            chrome_extensions,
            restart_needed: false,
            overlay_open: false,
        };

        browser.spawn_tab(&proxy, None, true);
        Ok(browser)
    }

    // ----- Géométrie -----

    fn logical_size(&self) -> (f64, f64) {
        let size = self.window.inner_size();
        let scale = self.window.scale_factor();
        (
            size.width as f64 / scale,
            size.height as f64 / scale,
        )
    }

    /// Plein cadre en permanence : l'interface dessine le dock en bas et les
    /// surimpressions ; la WebView de contenu est posée par-dessus, au-dessus du dock.
    fn chrome_bounds(&self) -> Rect {
        let (width, height) = self.logical_size();
        Rect {
            position: LogicalPosition::new(0.0, 0.0).into(),
            size: LogicalSize::new(width, height).into(),
        }
    }

    fn content_bounds(&self) -> Rect {
        let (width, height) = self.logical_size();
        let inset = if self.bookmarks.is_empty() {
            DOCK_INSET
        } else {
            DOCK_INSET + SHELF_INSET
        };
        Rect {
            position: LogicalPosition::new(0.0, 0.0).into(),
            size: LogicalSize::new(width.max(0.0), (height - inset).max(0.0)).into(),
        }
    }

    fn relayout_content(&self) {
        let content = self.content_bounds();
        for tab in &self.tabs {
            let _ = tab.webview.set_bounds(content);
        }
    }

    fn relayout(&self) {
        let _ = self.chrome.set_bounds(self.chrome_bounds());
        self.relayout_content();
    }

    // ----- Onglets -----

    fn tab_index(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.id == id)
    }

    fn active_tab(&self) -> Option<&Tab> {
        self.tabs.iter().find(|tab| tab.id == self.active)
    }

    fn spawn_tab(
        &mut self,
        proxy: &EventLoopProxy<UserEvent>,
        url: Option<String>,
        focus_address: bool,
    ) -> Option<u64> {
        let id = self.next_id;
        self.next_id += 1;

        let target = url
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty() && !value.eq_ignore_ascii_case("about:blank"));
        let is_new_tab = target.is_none();
        let bounds = self.content_bounds();

        let webview = match create_webview(
            &self.window,
            proxy,
            id,
            target.as_deref(),
            bounds,
            &self.cache_dir,
        ) {
            Ok(webview) => webview,
            Err(err) => {
                eprintln!("Shadow : impossible de créer un onglet ({err})");
                return None;
            }
        };

        // Masquer l'onglet actif précédent.
        if let Some(old) = self.active_tab() {
            let _ = old.webview.set_visible(false);
        }

        let tab = Tab {
            id,
            webview,
            url: target.clone().unwrap_or_default(),
            title: if is_new_tab {
                START_TITLE.to_string()
            } else {
                host_or_url(target.as_deref().unwrap_or(""))
            },
            is_new_tab,
            loading: !is_new_tab,
            can_go_back: false,
            can_go_forward: false,
            zoom: 1.0,
        };
        let _ = tab.webview.set_visible(true);
        self.tabs.push(tab);
        self.active = id;

        if self.overlay_open {
            self.overlay_open = false;
        }

        self.refresh_window_title();

        if focus_address || is_new_tab {
            self.focus_chrome();
            let _ = self
                .chrome
                .evaluate_script("window.__shadow && window.__shadow.focusAddress();");
            self.push_state_ex(true);
        } else {
            if let Some(tab) = self.tabs.last() {
                let _ = tab.webview.focus();
            }
            self.push_state();
        }
        Some(id)
    }

    fn activate(&mut self, id: u64) {
        let Some(index) = self.tab_index(id) else {
            return;
        };
        if self.active == id && !self.overlay_open {
            return;
        }
        if let Some(old_index) = self.tab_index(self.active) {
            let _ = self.tabs[old_index].webview.set_visible(false);
        }
        self.active = id;
        if self.overlay_open {
            self.overlay_open = false;
        }
        let _ = self.tabs[index].webview.set_visible(true);
        self.focus_active();
        self.refresh_window_title();
        self.push_state();
    }

    fn close_tab(&mut self, proxy: &EventLoopProxy<UserEvent>, id: u64) {
        let Some(index) = self.tab_index(id) else {
            return;
        };
        let was_active = id == self.active;
        let removed = self.tabs.remove(index);
        let _ = removed.webview.set_visible(false);
        drop(removed);

        if self.tabs.is_empty() {
            self.active = 0;
            self.spawn_tab(proxy, None, true);
            return;
        }

        if was_active {
            let next_index = index.min(self.tabs.len() - 1);
            self.active = self.tabs[next_index].id;
            if !self.overlay_open {
                let _ = self.tabs[next_index].webview.set_visible(true);
            }
            self.refresh_window_title();
            if !self.overlay_open {
                self.focus_active();
            }
        }
        self.push_state();
    }

    fn cycle_tab(&mut self, delta: isize) {
        if self.tabs.is_empty() {
            return;
        }
        let Some(index) = self.tab_index(self.active) else {
            return;
        };
        let len = self.tabs.len() as isize;
        let next = (((index as isize + delta) % len) + len) % len;
        let id = self.tabs[next as usize].id;
        self.activate(id);
    }

    // ----- Navigation -----

    fn navigate_active(&mut self, url: &str) {
        if self.overlay_open {
            self.set_overlay(false);
        }
        let Some(index) = self.tab_index(self.active) else {
            return;
        };
        if !is_real_url(url) {
            return;
        }
        {
            let tab = &mut self.tabs[index];
            tab.url = url.to_string();
            tab.is_new_tab = false;
            tab.title = host_or_url(url);
            tab.loading = true;
        }
        let result = self.tabs[index].webview.load_url(url);
        if let Err(err) = result {
            eprintln!("Shadow : navigation impossible vers {url} ({err})");
            self.tabs[index].loading = false;
        }
        let _ = self.tabs[index].webview.set_visible(true);
        let _ = self.tabs[index].webview.focus();
        self.refresh_window_title();
        self.push_state();
    }

    fn go_back(&mut self) {
        if self.overlay_open {
            self.set_overlay(false);
        }
        let Some(index) = self.tab_index(self.active) else {
            return;
        };
        if !self.tabs[index].can_go_back {
            return;
        }
        let _ = self.tabs[index].webview.go_back();
        let _ = self.tabs[index].webview.focus();
        self.tabs[index].loading = true;
        self.push_state();
    }

    fn go_forward(&mut self) {
        if self.overlay_open {
            self.set_overlay(false);
        }
        let Some(index) = self.tab_index(self.active) else {
            return;
        };
        if !self.tabs[index].can_go_forward {
            return;
        }
        let _ = self.tabs[index].webview.go_forward();
        let _ = self.tabs[index].webview.focus();
        self.tabs[index].loading = true;
        self.push_state();
    }

    fn reload_active(&mut self) {
        if self.overlay_open {
            self.set_overlay(false);
        }
        let Some(index) = self.tab_index(self.active) else {
            return;
        };
        if self.tabs[index].is_new_tab {
            self.tabs[index].loading = true;
            let _ = self.tabs[index].webview.load_html(START_PAGE);
        } else {
            self.tabs[index].loading = true;
            let _ = self.tabs[index].webview.reload();
        }
        let _ = self.tabs[index].webview.focus();
        self.push_state();
    }

    fn home_active(&mut self) {
        if self.overlay_open {
            self.set_overlay(false);
        }
        let Some(index) = self.tab_index(self.active) else {
            return;
        };
        {
            let tab = &mut self.tabs[index];
            tab.is_new_tab = true;
            tab.url.clear();
            tab.title = START_TITLE.to_string();
            tab.loading = true;
            tab.zoom = 1.0;
            let _ = tab.webview.zoom(1.0);
            let _ = tab.webview.load_html(START_PAGE);
        }
        let _ = self.tabs[index].webview.set_visible(true);
        let _ = self.tabs[index].webview.focus();
        self.refresh_window_title();
        self.push_state();
    }

    // ----- Favoris / historique -----

    fn toggle_bookmark(&mut self) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        if tab.is_new_tab || tab.url.is_empty() {
            return;
        }
        let url = tab.url.clone();
        let title = if tab.title.trim().is_empty() || tab.title == START_TITLE {
            host_or_url(&url)
        } else {
            tab.title.clone()
        };

        if let Some(position) = self.bookmarks.iter().position(|bookmark| bookmark.url == url) {
            self.bookmarks.remove(position);
        } else {
            self.bookmarks.push(Bookmark { title, url });
        }
        self.save_bookmarks();
        self.relayout_content();
        self.push_state();
    }

    fn remove_bookmark(&mut self, url: &str) {
        let before = self.bookmarks.len();
        self.bookmarks.retain(|bookmark| bookmark.url != url);
        if self.bookmarks.len() != before {
            self.save_bookmarks();
            self.relayout_content();
            self.push_state();
        }
    }

    fn clear_history(&mut self) {
        if self.history.is_empty() {
            return;
        }
        self.history.clear();
        self.save_history();
        self.push_state();
    }

    fn record_history(&mut self, url: &str, title: &str) {
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return;
        }
        let title = if title.trim().is_empty() {
            host_or_url(url)
        } else {
            title.trim().to_string()
        };
        let now = now_secs();

        if let Some(last) = self.history.last_mut() {
            if last.url == url {
                if last.title != title || now.saturating_sub(last.time) > 30 {
                    last.title = title;
                    last.time = now;
                    self.save_history();
                }
                return;
            }
        }

        self.history.push(HistoryEntry {
            title,
            url: url.to_string(),
            time: now,
        });
        if self.history.len() > MAX_HISTORY {
            let excess = self.history.len() - MAX_HISTORY;
            self.history.drain(0..excess);
        }
        self.save_history();
    }

    fn save_bookmarks(&self) {
        save_json(&self.bookmarks_path, &self.bookmarks);
    }

    fn save_history(&self) {
        save_json(&self.history_path, &self.history);
    }

    // ----- Zoom / outils -----

    fn zoom_active(&mut self, delta: f64) {
        let Some(index) = self.tab_index(self.active) else {
            return;
        };
        let tab = &mut self.tabs[index];
        let zoom = if delta == 0.0 {
            1.0
        } else {
            (((tab.zoom + delta) * 100.0).round() / 100.0).clamp(MIN_ZOOM, MAX_ZOOM)
        };
        tab.zoom = zoom;
        let _ = tab.webview.zoom(zoom);
        self.push_state();
    }

    fn toggle_devtools(&mut self) {
        if let Some(tab) = self.active_tab() {
            if tab.webview.is_devtools_open() {
                tab.webview.close_devtools();
            } else {
                tab.webview.open_devtools();
            }
        }
    }

    fn print_active(&mut self) {
        if let Some(tab) = self.active_tab() {
            let _ = tab.webview.print();
        }
    }

    /// Ouvre le dossier des extensions dans l'explorateur de fichiers.
    fn open_extensions_folder(&self) {
        let _ = std::fs::create_dir_all(&self.extensions_dir);
        #[cfg(windows)]
        {
            let _ = std::process::Command::new("explorer.exe")
                .arg(&self.extensions_dir)
                .spawn();
        }
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("open")
                .arg(&self.extensions_dir)
                .spawn();
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let _ = std::process::Command::new("xdg-open")
                .arg(&self.extensions_dir)
                .spawn();
        }
    }

    /// Copie une extension détectée dans Chrome vers le dossier des extensions
    /// de Shadow. Le chargement effectif se fait au prochain démarrage.
    fn import_chrome_extension(&mut self, id: &str) {
        let Some(extension) = self
            .chrome_extensions
            .iter()
            .find(|extension| extension.id == id)
            .cloned()
        else {
            self.push_state();
            return;
        };
        let destination = self.extensions_dir.join(&extension.id);
        if destination.exists() {
            if let Err(err) = std::fs::remove_dir_all(&destination) {
                eprintln!(
                    "Shadow : impossible de remplacer l'extension {} ({err})",
                    extension.id
                );
                self.push_state();
                return;
            }
        }
        if let Err(err) = copy_dir_all(&extension.source, &destination) {
            eprintln!(
                "Shadow : import de l'extension {} impossible ({err})",
                extension.id
            );
            let _ = std::fs::remove_dir_all(&destination);
        } else {
            self.extensions = scan_extensions(&self.extensions_dir);
            self.restart_needed = true;
        }
        self.push_state();
    }

    /// Relit les extensions présentes dans Shadow et dans Chrome.
    fn refresh_chrome_extensions(&mut self) {
        self.extensions = scan_extensions(&self.extensions_dir);
        self.chrome_extensions = scan_chrome_extensions();
        self.push_state();
    }

    // ----- Superposition (menu, historique, favoris) -----

    fn set_overlay(&mut self, open: bool) {
        if self.overlay_open == open {
            return;
        }
        self.overlay_open = open;
        // La WebView chrome couvre déjà toute la fenêtre : on masque simplement
        // le contenu pour révéler la surimpression, puis on le réaffiche.
        if let Some(tab) = self.active_tab() {
            let _ = tab.webview.set_visible(!open);
        }
        if open {
            let _ = self.chrome.focus();
        } else {
            self.focus_active();
        }
    }

    /// Ouvre un panneau (menu, historique, favoris) depuis un raccourci clavier
    /// capté dans la page de contenu.
    fn open_overlay_panel(&mut self, panel: &str) {
        if !self.overlay_open {
            self.overlay_open = true;
            if let Some(tab) = self.active_tab() {
                let _ = tab.webview.set_visible(false);
            }
            let _ = self.chrome.focus();
        }
        let script = format!(
            "window.__shadow && window.__shadow.openPanel({});",
            serde_json::to_string(panel).unwrap_or_else(|_| "\"history\"".to_string())
        );
        let _ = self.chrome.evaluate_script(&script);
        self.push_state();
    }

    // ----- Focus / titre -----

    fn focus_chrome(&self) {
        let _ = self.chrome.focus();
    }

    fn focus_active(&self) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        if tab.is_new_tab {
            let _ = self.chrome.focus();
            let _ = self
                .chrome
                .evaluate_script("window.__shadow && window.__shadow.focusAddress();");
        } else {
            let _ = tab.webview.focus();
        }
    }

    fn refresh_window_title(&self) {
        let title = self
            .active_tab()
            .filter(|tab| !tab.is_new_tab)
            .map(|tab| tab.title.trim().to_string())
            .unwrap_or_default();
        if title.is_empty() {
            self.window.set_title("Shadow");
        } else {
            self.window.set_title(&format!("{title} — Shadow"));
        }
    }

    // ----- État envoyé à l'interface -----

    fn push_state(&self) {
        self.push_state_ex(false);
    }

    fn push_state_ex(&self, focus_address: bool) {
        let payload = self.state_json(focus_address).to_string();
        let Ok(quoted) = serde_json::to_string(&payload) else {
            return;
        };
        let script = format!(
            "window.__shadow && window.__shadow.setState(JSON.parse({quoted}));"
        );
        let _ = self.chrome.evaluate_script(&script);
    }

    fn state_json(&self, focus_address: bool) -> Value {
        let active = self.active_tab();

        let tabs: Vec<Value> = self
            .tabs
            .iter()
            .map(|tab| {
                json!({
                    "id": tab.id,
                    "title": tab.title,
                    "url": if tab.is_new_tab { "" } else { tab.url.as_str() },
                    "isNewTab": tab.is_new_tab,
                    "loading": tab.loading,
                    "active": tab.id == self.active,
                })
            })
            .collect();

        let url = active
            .map(|tab| if tab.is_new_tab { "" } else { tab.url.as_str() })
            .unwrap_or("");
        let is_bookmarked = !url.is_empty()
            && self
                .bookmarks
                .iter()
                .any(|bookmark| bookmark.url.as_str() == url);
        let history: Vec<&HistoryEntry> = self.history.iter().rev().take(150).collect();
        let chrome_extensions: Vec<Value> = self
            .chrome_extensions
            .iter()
            .map(|extension| {
                json!({
                    "id": extension.id,
                    "name": extension.name,
                    "version": extension.version,
                    "description": extension.description,
                    "profile": extension.profile,
                    "installed": self
                        .extensions_dir
                        .join(&extension.id)
                        .join("manifest.json")
                        .is_file(),
                })
            })
            .collect();

        json!({
            "tabs": tabs,
            "activeId": self.active,
            "url": url,
            "title": active.map(|tab| tab.title.as_str()).unwrap_or(""),
            "isNewTab": active.map(|tab| tab.is_new_tab).unwrap_or(true),
            "canGoBack": active.map(|tab| tab.can_go_back).unwrap_or(false),
            "canGoForward": active.map(|tab| tab.can_go_forward).unwrap_or(false),
            "loading": active.map(|tab| tab.loading).unwrap_or(false),
            "isBookmarked": is_bookmarked,
            "zoom": active.map(|tab| tab.zoom).unwrap_or(1.0),
            "bookmarks": &self.bookmarks,
            "history": history,
            "extensions": &self.extensions,
            "extensionsDir": self.extensions_dir.to_string_lossy().to_string(),
            "chromeExtensions": chrome_extensions,
            "restartNeeded": self.restart_needed,
            "overlay": self.overlay_open,
            "focusAddress": focus_address,
        })
    }

    // ----- Traitement des événements -----

    fn handle_event(&mut self, event: UserEvent, proxy: &EventLoopProxy<UserEvent>) {
        match event {
            UserEvent::Ipc { source, body } => match source {
                Source::Chrome => self.handle_chrome(&body, proxy),
                Source::Tab(tab_id) => self.handle_content(tab_id, &body, proxy),
            },
            UserEvent::TitleChanged { tab_id, title } => self.on_title_changed(tab_id, title),
            UserEvent::Navigated { tab_id, url } => self.on_navigated(tab_id, url),
            UserEvent::PageLoad { tab_id, finished } => self.on_page_load(tab_id, finished),
            UserEvent::NewWindow { url } => {
                let target = if url.trim().is_empty() || url.eq_ignore_ascii_case("about:blank") {
                    None
                } else {
                    Some(url)
                };
                self.spawn_tab(proxy, target, false);
            }
        }
    }

    fn handle_chrome(&mut self, body: &str, proxy: &EventLoopProxy<UserEvent>) {
        let command: ChromeCommand = match serde_json::from_str(body) {
            Ok(command) => command,
            Err(err) => {
                eprintln!("Shadow : commande d'interface invalide ({err})");
                return;
            }
        };

        match command {
            ChromeCommand::Ready => {
                self.focus_chrome();
                self.push_state_ex(true);
            }
            ChromeCommand::NewTab { url } => {
                let focus_address = match url.as_deref() {
                    Some(value) => value.trim().is_empty(),
                    None => true,
                };
                self.spawn_tab(proxy, url, focus_address);
            }
            ChromeCommand::CloseTab { id } => self.close_tab(proxy, id),
            ChromeCommand::ActivateTab { id } => self.activate(id),
            ChromeCommand::Navigate { input } => {
                if let Some(url) = resolve_input(&input) {
                    self.navigate_active(&url);
                }
            }
            ChromeCommand::Back => self.go_back(),
            ChromeCommand::Forward => self.go_forward(),
            ChromeCommand::Reload => self.reload_active(),
            ChromeCommand::Home => self.home_active(),
            ChromeCommand::ToggleBookmark => self.toggle_bookmark(),
            ChromeCommand::RemoveBookmark { url } => self.remove_bookmark(&url),
            ChromeCommand::OpenUrl { url, new_tab } => {
                if new_tab {
                    self.spawn_tab(proxy, Some(url), false);
                } else {
                    self.navigate_active(&url);
                }
            }
            ChromeCommand::ClearHistory => self.clear_history(),
            ChromeCommand::Zoom { delta } => self.zoom_active(delta),
            ChromeCommand::DevTools => self.toggle_devtools(),
            ChromeCommand::Print => self.print_active(),
            ChromeCommand::FocusContent => {
                if self.overlay_open {
                    self.overlay_open = false;
                    if let Some(tab) = self.active_tab() {
                        let _ = tab.webview.set_visible(true);
                    }
                }
                if let Some(index) = self.tab_index(self.active) {
                    let _ = self.tabs[index].webview.focus();
                }
                self.push_state();
            }
            ChromeCommand::FocusAddress => {
                // L'utilisateur a cliqué dans la barre d'adresse alors qu'un panneau
                // était ouvert : on referme la surimpression sans voler le focus à
                // la barre d'adresse.
                if self.overlay_open {
                    self.overlay_open = false;
                    if let Some(tab) = self.active_tab() {
                        let _ = tab.webview.set_visible(true);
                    }
                }
                let _ = self.chrome.focus();
                self.push_state();
            }
            ChromeCommand::OpenExtensionsFolder => self.open_extensions_folder(),
            ChromeCommand::ImportChromeExtension { id } => self.import_chrome_extension(&id),
            ChromeCommand::RefreshChromeExtensions => self.refresh_chrome_extensions(),
            ChromeCommand::Overlay { open } => {
                self.set_overlay(open);
                self.push_state();
            }
        }
    }

    fn handle_content(&mut self, tab_id: u64, body: &str, proxy: &EventLoopProxy<UserEvent>) {
        if self.tab_index(tab_id).is_none() {
            return;
        }
        let message: ContentMessage = match serde_json::from_str(body) {
            Ok(message) => message,
            Err(_) => return,
        };
        match message {
            ContentMessage::Shortcut { action } => self.handle_shortcut(tab_id, &action, proxy),
            ContentMessage::Url { url } => self.on_spa_url(tab_id, url),
        }
    }

    fn handle_shortcut(&mut self, tab_id: u64, action: &str, proxy: &EventLoopProxy<UserEvent>) {
        match action {
            "new_tab" => {
                self.spawn_tab(proxy, None, true);
            }
            "close_tab" => self.close_tab(proxy, tab_id),
            "focus_address" => {
                self.focus_chrome();
                let _ = self
                    .chrome
                    .evaluate_script("window.__shadow && window.__shadow.focusAddress();");
            }
            "reload" => self.reload_active(),
            "back" => self.go_back(),
            "forward" => self.go_forward(),
            "toggle_bookmark" => self.toggle_bookmark(),
            "print" => self.print_active(),
            "history" => self.open_overlay_panel("history"),
            "devtools" => self.toggle_devtools(),
            "zoom_in" => self.zoom_active(0.1),
            "zoom_out" => self.zoom_active(-0.1),
            "zoom_reset" => self.zoom_active(0.0),
            "next_tab" => self.cycle_tab(1),
            "prev_tab" => self.cycle_tab(-1),
            "last_tab" => {
                if let Some(id) = self.tabs.last().map(|tab| tab.id) {
                    self.activate(id);
                }
            }
            other => {
                if let Some(rest) = other.strip_prefix("tab_") {
                    if let Ok(number) = rest.parse::<usize>() {
                        if number >= 1 {
                            if let Some(id) = self.tabs.get(number - 1).map(|tab| tab.id) {
                                self.activate(id);
                            }
                        }
                    }
                }
            }
        }
    }

    fn on_spa_url(&mut self, tab_id: u64, url: String) {
        if !is_real_url(&url) {
            return;
        }
        let Some(index) = self.tab_index(tab_id) else {
            return;
        };
        if self.tabs[index].url == url && !self.tabs[index].is_new_tab {
            return;
        }
        self.tabs[index].is_new_tab = false;
        self.tabs[index].url = url.clone();
        let title = self.tabs[index].title.clone();
        self.record_history(&url, &title);
        self.refresh_window_title();
        self.push_state();
    }

    fn on_title_changed(&mut self, tab_id: u64, title: String) {
        let Some(index) = self.tab_index(tab_id) else {
            return;
        };
        if self.tabs[index].is_new_tab {
            return;
        }
        let title = title.trim().to_string();
        if title.is_empty() || self.tabs[index].title == title {
            return;
        }
        self.tabs[index].title = title.clone();
        let url = self.tabs[index].url.clone();

        let mut history_changed = false;
        if let Some(last) = self.history.last_mut() {
            if last.url == url {
                last.title = title;
                history_changed = true;
            }
        }
        if history_changed {
            self.save_history();
        }

        if tab_id == self.active {
            self.refresh_window_title();
        }
        self.push_state();
    }

    fn on_navigated(&mut self, tab_id: u64, url: String) {
        let Some(index) = self.tab_index(tab_id) else {
            return;
        };
        let real = is_real_url(&url);
        {
            let tab = &mut self.tabs[index];
            if tab.is_new_tab {
                if real {
                    tab.is_new_tab = false;
                    tab.url = url.clone();
                    tab.title = host_or_url(&url);
                }
            } else if real {
                tab.url = url.clone();
            }
            tab.loading = true;
        }
        self.refresh_window_title();
        self.push_state();
    }

    fn on_page_load(&mut self, tab_id: u64, finished: bool) {
        let Some(index) = self.tab_index(tab_id) else {
            return;
        };

        if !finished {
            if !self.tabs[index].loading {
                self.tabs[index].loading = true;
                self.push_state();
            }
            return;
        }

        let actual = self.tabs[index].webview.url().unwrap_or_default();
        let can_back = self.tabs[index].webview.can_go_back().unwrap_or(false);
        let can_forward = self.tabs[index].webview.can_go_forward().unwrap_or(false);
        let actual_real = is_real_url(&actual);

        {
            let tab = &mut self.tabs[index];
            tab.loading = false;
            tab.can_go_back = can_back;
            tab.can_go_forward = can_forward;
            if tab.is_new_tab {
                if actual_real {
                    tab.is_new_tab = false;
                    tab.url = actual.clone();
                    if tab.title == START_TITLE || tab.title.is_empty() {
                        tab.title = host_or_url(&actual);
                    }
                }
            } else if actual_real {
                tab.url = actual.clone();
            }
        }

        let (is_new, url, title) = {
            let tab = &self.tabs[index];
            (tab.is_new_tab, tab.url.clone(), tab.title.clone())
        };
        if !is_new && !url.is_empty() {
            self.record_history(&url, &title);
        }
        self.refresh_window_title();
        self.push_state();
    }
}

// ---------------------------------------------------------------------------
// Création d'une WebView de contenu
// ---------------------------------------------------------------------------

fn create_webview(
    window: &Window,
    proxy: &EventLoopProxy<UserEvent>,
    tab_id: u64,
    url: Option<&str>,
    bounds: Rect,
    cache_dir: &Path,
) -> wry::Result<WebView> {
    let mut ctx = WebContext::new(Some(cache_dir.join("webview2")));

    let ipc_proxy = proxy.clone();
    let nav_proxy = proxy.clone();
    let title_proxy = proxy.clone();
    let load_proxy = proxy.clone();
    let popup_proxy = proxy.clone();

    let builder = WebViewBuilder::new_with_web_context(&mut ctx)
        .with_bounds(bounds)
        .with_visible(false)
        .with_initialization_script(SHORTCUTS_JS)
        .with_devtools(true)
        .with_hotkeys_zoom(false)
        .with_ipc_handler(move |req: wry::http::Request<String>| {
            let _ = ipc_proxy.send_event(UserEvent::Ipc {
                source: Source::Tab(tab_id),
                body: req.body().clone(),
            });
        })
        .with_navigation_handler(move |url: String| {
            let _ = nav_proxy.send_event(UserEvent::Navigated {
                tab_id,
                url,
            });
            true
        })
        .with_document_title_changed_handler(move |title: String| {
            let _ = title_proxy.send_event(UserEvent::TitleChanged {
                tab_id,
                title,
            });
        })
        .with_on_page_load_handler(move |event: PageLoadEvent, _url: String| {
            let _ = load_proxy.send_event(UserEvent::PageLoad {
                tab_id,
                finished: matches!(event, PageLoadEvent::Finished),
            });
        })
        .with_new_window_req_handler(move |url: String, _features| {
            let _ = popup_proxy.send_event(UserEvent::NewWindow { url });
            NewWindowResponse::Deny
        });

    // Les WebView de contenu partagent le même dossier de données que l'interface :
    // elles doivent donc avoir le même réglage d'extensions. Les extensions sont
    // enregistrées une seule fois sur la WebView chrome (voir `load_extensions`).
    #[cfg(windows)]
    let builder = builder
        .with_browser_extensions_enabled(true)
        .with_browser_accelerator_keys(false);

    match url {
        Some(target) if !target.is_empty() => builder.with_url(target).build_as_child(window),
        _ => builder.with_html(START_PAGE).build_as_child(window),
    }
}

fn initial_chrome_bounds(window: &Window) -> Rect {
    let size = window.inner_size();
    let scale = window.scale_factor();
    Rect {
        position: LogicalPosition::new(0.0, 0.0).into(),
        size: LogicalSize::new(size.width as f64 / scale, size.height as f64 / scale).into(),
    }
}

// ---------------------------------------------------------------------------
// Résolution des saisies dans la barre d'adresse
// ---------------------------------------------------------------------------

fn resolve_input(input: &str) -> Option<String> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }

    // Schéma explicite.
    if let Some((scheme, _)) = input.split_once("://") {
        let scheme = scheme.to_ascii_lowercase();
        return match scheme.as_str() {
            "http" | "https" | "file" => normalize_url(input),
            // On refuse les pseudo-URLs qui exécutent du code ou injectent du contenu.
            "javascript" | "vbscript" | "data" | "blob" | "view-source" => None,
            _ => Some(search_url(input)),
        };
    }

    if input.eq_ignore_ascii_case("about:blank") {
        return Some("about:blank".to_string());
    }
    if input.to_ascii_lowercase().starts_with("about:") {
        return None;
    }

    let lower = input.to_ascii_lowercase();
    if lower.starts_with("localhost")
        || lower.starts_with("127.0.0.1")
        || lower.starts_with("[::1]")
    {
        return normalize_url(&format!("http://{input}"));
    }

    if !input.chars().any(char::is_whitespace) && looks_like_host(input) {
        return normalize_url(&format!("https://{input}"));
    }

    Some(search_url(input))
}

fn normalize_url(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw).ok()?;
    match parsed.scheme() {
        "http" | "https" | "file" => Some(parsed.to_string()),
        _ => None,
    }
}

fn search_url(query: &str) -> String {
    match url::Url::parse(SEARCH_ENDPOINT) {
        Ok(mut base) => {
            base.query_pairs_mut().append_pair("q", query);
            base.to_string()
        }
        Err(_) => format!("https://duckduckgo.com/?q={query}"),
    }
}

fn looks_like_host(input: &str) -> bool {
    let authority = input.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return false;
    }
    // Retire un éventuel port et hostname IPv6.
    let host = if authority.starts_with('[') {
        authority
            .split(']')
            .next()
            .map(|value| value.trim_start_matches('['))
            .unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    if host.is_empty() {
        return false;
    }
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if host.parse::<std::net::Ipv4Addr>().is_ok() {
        return true;
    }
    if !host.contains('.') {
        return false;
    }
    let labels_ok = host
        .split('.')
        .all(|label| !label.is_empty() && label.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_'));
    if !labels_ok {
        return false;
    }
    host.rsplit('.')
        .next()
        .map(|tld| tld.chars().count() >= 2 && tld.chars().all(|c| c.is_alphabetic()))
        .unwrap_or(false)
}

fn is_real_url(url: &str) -> bool {
    url::Url::parse(url)
        .map(|parsed| matches!(parsed.scheme(), "http" | "https" | "file"))
        .unwrap_or(false)
}

fn host_or_url(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|parsed| {
            parsed
                .host_str()
                .map(|host| host.trim_start_matches("www.").to_string())
        })
        .filter(|host| !host.is_empty())
        .unwrap_or_else(|| url.to_string())
}

// ---------------------------------------------------------------------------
// Extensions (dossiers non empaquetés déposés dans %APPDATA%\Shadow\extensions)
// ---------------------------------------------------------------------------

fn scan_extensions(dir: &Path) -> Vec<ExtensionInfo> {
    let mut list = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return list;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(path.join("manifest.json")) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_str::<Value>(&content) else {
            continue;
        };
        let folder_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("Extension")
            .to_string();
        let name = manifest
            .get("name")
            .and_then(Value::as_str)
            .map(|raw| extension_message(&path, &manifest, raw))
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(folder_name);
        let version = manifest
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let description = manifest
            .get("description")
            .and_then(Value::as_str)
            .map(|raw| extension_message(&path, &manifest, raw))
            .unwrap_or_default();
        list.push(ExtensionInfo {
            name: name.trim().to_string(),
            version,
            description: description.trim().to_string(),
        });
    }
    list.sort_by_key(|extension| extension.name.to_lowercase());
    list
}

/// Remplace une chaîne `__MSG_cle__` par sa traduction dans `_locales`.
fn extension_message(dir: &Path, manifest: &Value, raw: &str) -> String {
    let trimmed = raw.trim();
    let Some(key) = trimmed
        .strip_prefix("__MSG_")
        .and_then(|rest| rest.strip_suffix("__"))
    else {
        return trimmed.to_string();
    };

    let mut locales: Vec<String> = Vec::new();
    if let Some(default) = manifest.get("default_locale").and_then(Value::as_str) {
        if !default.is_empty() {
            locales.push(default.to_string());
        }
    }
    for fallback in ["fr", "en"] {
        if !locales.iter().any(|locale| locale.eq_ignore_ascii_case(fallback)) {
            locales.push(fallback.to_string());
        }
    }

    for locale in locales {
        let Ok(content) = std::fs::read_to_string(
            dir.join("_locales").join(&locale).join("messages.json"),
        ) else {
            continue;
        };
        let Ok(messages) = serde_json::from_str::<Value>(&content) else {
            continue;
        };
        let Some(object) = messages.as_object() else {
            continue;
        };
        for (name, entry) in object {
            if name.eq_ignore_ascii_case(key) {
                if let Some(message) = entry.get("message").and_then(Value::as_str) {
                    return message.trim().to_string();
                }
            }
        }
    }
    trimmed.to_string()
}

// ---------------------------------------------------------------------------
// Extensions installées dans Chrome (import vers %APPDATA%\Shadow\extensions)
// ---------------------------------------------------------------------------

/// Emplacement des données utilisateur de Chrome.
fn chrome_user_data_dir() -> Option<PathBuf> {
    let local = env_dir("LOCALAPPDATA")?;
    let dir = local.join("Google").join("Chrome").join("User Data");
    dir.is_dir().then_some(dir)
}

/// Profils Chrome (`Default`, `Profile *`) qui contiennent un dossier d'extensions.
fn chrome_profile_dirs(user_data: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(user_data) else {
        return Vec::new();
    };
    let mut profiles: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name == "Default" || name.starts_with("Profile ")
        })
        .filter(|entry| entry.path().join("Extensions").is_dir())
        .map(|entry| entry.path())
        .collect();
    profiles.sort();
    profiles
}

/// Identifiants d'extensions réellement installées par l'utilisateur dans un
/// profil Chrome. `None` si `Secure Preferences` est illisible : on retombe
/// alors sur tous les dossiers présents dans `Extensions`.
fn chrome_user_extension_ids(profile_dir: &Path) -> Option<HashSet<String>> {
    let content = std::fs::read_to_string(profile_dir.join("Secure Preferences")).ok()?;
    let prefs = serde_json::from_str::<Value>(&content).ok()?;
    let settings = prefs
        .get("extensions")
        .and_then(|extensions| extensions.get("settings"))
        .and_then(Value::as_object)?;
    let mut ids = HashSet::new();
    for (id, entry) in settings {
        let location = entry.get("location").and_then(Value::as_u64);
        // 5 = composant intégré, 10/11 = composant externe : on ne les importe pas.
        if matches!(location, Some(5) | Some(10) | Some(11)) {
            continue;
        }
        ids.insert(id.clone());
    }
    Some(ids)
}

/// Clé de tri numérique d'un nom de version de dossier Chrome (ex. `1.113.1_0`).
fn version_key(version: &str) -> Vec<u64> {
    let mut parts = Vec::new();
    let mut current = String::new();
    for ch in version.chars() {
        if ch.is_ascii_digit() {
            current.push(ch);
        } else if !current.is_empty() {
            if let Ok(number) = current.parse::<u64>() {
                parts.push(number);
            }
            current.clear();
        }
    }
    if !current.is_empty() {
        if let Ok(number) = current.parse::<u64>() {
            parts.push(number);
        }
    }
    parts
}

/// Détecte les extensions utilisateur installées dans les profils Chrome.
fn scan_chrome_extensions() -> Vec<ChromeExtension> {
    let Some(user_data) = chrome_user_data_dir() else {
        return Vec::new();
    };
    let mut found: Vec<ChromeExtension> = Vec::new();
    for profile_dir in chrome_profile_dirs(&user_data) {
        let profile_name = profile_dir
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("Chrome")
            .to_string();
        let allowed = chrome_user_extension_ids(&profile_dir);
        let Ok(ids) = std::fs::read_dir(profile_dir.join("Extensions")) else {
            continue;
        };
        for entry in ids.flatten() {
            let extension_dir = entry.path();
            if !extension_dir.is_dir() {
                continue;
            }
            let Some(id) = extension_dir
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_string)
            else {
                continue;
            };
            if let Some(allowed) = &allowed {
                if !allowed.contains(&id) {
                    continue;
                }
            }
            let Ok(versions) = std::fs::read_dir(&extension_dir) else {
                continue;
            };
            let mut best: Option<(Vec<u64>, String, PathBuf)> = None;
            for version_entry in versions.flatten() {
                let source = version_entry.path();
                if !source.join("manifest.json").is_file() {
                    continue;
                }
                let folder = version_entry.file_name().to_string_lossy().to_string();
                let key = version_key(&folder);
                let is_newer = match &best {
                    Some((best_key, _, _)) => key.as_slice() > best_key.as_slice(),
                    None => true,
                };
                if is_newer {
                    best = Some((key, folder, source));
                }
            }
            let Some((_, version_folder, source)) = best else {
                continue;
            };
            let Ok(content) = std::fs::read_to_string(source.join("manifest.json")) else {
                continue;
            };
            let Ok(manifest) = serde_json::from_str::<Value>(&content) else {
                continue;
            };
            let name = manifest
                .get("name")
                .and_then(Value::as_str)
                .map(|raw| extension_message(&source, &manifest, raw))
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| id.clone());
            let version = manifest
                .get("version")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    version_folder
                        .split('_')
                        .next()
                        .unwrap_or(&version_folder)
                        .to_string()
                });
            let description = manifest
                .get("description")
                .and_then(Value::as_str)
                .map(|raw| extension_message(&source, &manifest, raw))
                .unwrap_or_default();

            let newer = ChromeExtension {
                id,
                name: name.trim().to_string(),
                version,
                description: description.trim().to_string(),
                profile: profile_name.clone(),
                source,
            };
            if let Some(existing) = found
                .iter_mut()
                .find(|extension| extension.id == newer.id)
            {
                let existing_key = version_key(
                    existing
                        .source
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or(""),
                );
                let new_key = version_key(
                    newer
                        .source
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or(""),
                );
                if new_key > existing_key {
                    *existing = newer;
                }
            } else {
                found.push(newer);
            }
        }
    }
    found.sort_by_key(|extension| extension.name.to_lowercase());
    found
}

/// Copie récursive d'un dossier (les liens symboliques sont ignorés).
fn copy_dir_all(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        let target = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_all(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Persistance & utilitaires
// ---------------------------------------------------------------------------

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn env_dir(variable: &str) -> Option<PathBuf> {
    std::env::var_os(variable)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn config_dir() -> PathBuf {
    #[cfg(windows)]
    if let Some(dir) = env_dir("APPDATA") {
        return dir.join("Shadow");
    }
    if let Some(dir) = env_dir("XDG_CONFIG_HOME") {
        return dir.join("shadow");
    }
    if let Some(home) = env_dir("HOME") {
        return home.join(".config").join("shadow");
    }
    PathBuf::from(".shadow")
}

fn cache_dir() -> PathBuf {
    #[cfg(windows)]
    if let Some(dir) = env_dir("LOCALAPPDATA") {
        return dir.join("Shadow");
    }
    if let Some(dir) = env_dir("XDG_CACHE_HOME") {
        return dir.join("shadow");
    }
    config_dir().join("cache")
}

fn load_json<T: DeserializeOwned + Default>(path: &Path) -> T {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|content| serde_json::from_str(&content).ok())
        .unwrap_or_default()
}

fn save_json<T: Serialize>(path: &Path, value: &T) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match serde_json::to_string_pretty(value) {
        Ok(content) => {
            if let Err(err) = std::fs::write(path, content) {
                eprintln!(
                    "Shadow : impossible d'enregistrer {} ({err})",
                    path.display()
                );
            }
        }
        Err(err) => eprintln!("Shadow : sérialisation impossible ({err})"),
    }
}

// ---------------------------------------------------------------------------
// Icône de l'application (éclipse générée en code, 64x64, anticrénelée)
// ---------------------------------------------------------------------------

fn app_icon() -> Option<Icon> {
    const SIZE: u32 = 64;
    const SAMPLES: u32 = 2;
    let mut rgba = vec![0u8; (SIZE * SIZE * 4) as usize];

    for py in 0..SIZE {
        for px in 0..SIZE {
            let mut acc = [0.0f32; 4];
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let x = px as f32 + (sx as f32 + 0.5) / SAMPLES as f32;
                    let y = py as f32 + (sy as f32 + 0.5) / SAMPLES as f32;
                    let sample = icon_sample(x, y);
                    for (slot, value) in acc.iter_mut().zip(sample) {
                        *slot += value;
                    }
                }
            }
            let total = (SAMPLES * SAMPLES) as f32;
            let alpha = acc[3] / total;
            let index = ((py * SIZE + px) * 4) as usize;
            if alpha > 0.001 {
                for channel in 0..3 {
                    rgba[index + channel] =
                        (((acc[channel] / total) / alpha).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                }
                rgba[index + 3] = (alpha.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
        }
    }

    Icon::from_rgba(rgba, SIZE, SIZE).ok()
}

/// Échantillonne l'icône en un point (couleur prémultipliée par l'alpha).
fn icon_sample(x: f32, y: f32) -> [f32; 4] {
    // Carré arrondi (fond).
    let half = 30.0;
    let radius = 15.0;
    let qx = (x - 32.0).abs() - (half - radius);
    let qy = (y - 32.0).abs() - (half - radius);
    let distance = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius;
    let bg_alpha = (0.5 - distance).clamp(0.0, 1.0);
    if bg_alpha <= 0.0 {
        return [0.0; 4];
    }

    // Dégradé de fond.
    let t = ((y - 2.0) / 60.0).clamp(0.0, 1.0);
    let mut r = 0.14 + (0.07 - 0.14) * t;
    let mut g = 0.16 + (0.085 - 0.16) * t;
    let mut b = 0.24 + (0.13 - 0.24) * t;

    // Halo autour de l'éclipse.
    let d = (x - 31.0).hypot(y - 32.0);
    let glow = (1.0 - ((d - 10.0) / 20.0).clamp(0.0, 1.0)).powi(2) * 0.22;
    r = (r + 0.56 * glow).min(1.0);
    g = (g + 0.63 * glow).min(1.0);
    b = (b + 1.0 * glow).min(1.0);

    // Croissant : disque extérieur moins un disque décalé.
    let outer = (0.5 - ((x - 31.0).hypot(y - 32.0) - 17.5)).clamp(0.0, 1.0);
    let bite = (0.5 - ((x - 39.5).hypot(y - 26.5) - 16.5)).clamp(0.0, 1.0);
    let crescent = outer * (1.0 - bite);
    if crescent > 0.0 {
        let ct = (((x - 14.0) + (y - 14.0)) / 72.0).clamp(0.0, 1.0);
        let cr = 0.56 + (0.40 - 0.56) * ct;
        let cg = 0.63 + (0.91 - 0.63) * ct;
        let cb = 1.0 + (0.98 - 1.0) * ct;
        r = r * (1.0 - crescent) + cr * crescent;
        g = g * (1.0 - crescent) + cg * crescent;
        b = b * (1.0 - crescent) + cb * crescent;
    }

    [r * bg_alpha, g * bg_alpha, b * bg_alpha, bg_alpha]
}

// ---------------------------------------------------------------------------
// Point d'entrée
// ---------------------------------------------------------------------------

fn main() {
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let mut browser = match Browser::new(&event_loop, proxy.clone()) {
        Ok(browser) => browser,
        Err(err) => {
            eprintln!("Shadow : impossible de démarrer le navigateur ({err})");
            std::process::exit(1);
        }
    };

    event_loop.run(move |event, _target, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(user_event) => browser.handle_event(user_event, &proxy),
            Event::WindowEvent {
                event: WindowEvent::Resized(_),
                ..
            } => browser.relayout(),
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                *control_flow = ControlFlow::Exit;
            }
            _ => {}
        }
    });
}
