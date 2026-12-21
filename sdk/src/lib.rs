//! Shared public-widget lifecycle. Each guest owns one file format, its
//! presentation and its commands. The only service used here is folders.read.
mod ui;
pub use ui::{Grid, Source, Table, Ui, clipped, event_key, option};
pub use serde_json::{json, Value};

use std::collections::HashMap;
use std::sync::Mutex;

#[doc(hidden)]
pub mod bindings {
    wit_bindgen::generate!({
        path: ["../wit/public-services-v1.wit", "../wit/public-widget-v1.wit"],
        world: "nucleus:public-widget/public-widget-world@1.0.0",
        generate_all,
        pub_export_macro: true,
    });
}

/// A viewer is local to one widget instance. Only navigation preferences
/// belong in save(), never a document, search term, handle or subscription.
pub trait Viewer: Default + Send {
    /// Zero delegates file decoding to a granted host control such as image.
    const MAX_TEXT_BYTES: usize = 1024 * 1024;
    fn load(&mut self, path: &str, text: String) -> Result<(), String>;
    fn draw(&mut self, ui: &mut Ui);
    fn event(&mut self, event: &Value) -> bool;
    /// Initial choices for a newly selected file. The host may deliver the
    /// first settings event immediately after opening a bound document.
    fn defaults(&mut self, _settings: &Value) {}
    fn save(&self) -> Value { Value::Null }
    fn restore(&mut self, _state: &Value) {}
}

#[macro_export]
macro_rules! export_viewer {
    ($viewer:ty) => {
        use $crate::bindings as viewer_bindings;
        struct Component;
        fn instances() -> &'static $crate::Instances<$viewer> {
            static HOST: std::sync::OnceLock<$crate::Instances<$viewer>> = std::sync::OnceLock::new();
            HOST.get_or_init(Default::default)
        }
        impl viewer_bindings::exports::nucleus::public_widget::widget::Guest for Component {
            fn init(version: String) -> Result<(), String> {
                if version == "1.0.0" { Ok(()) } else { Err("Unsupported Tenko widget API".into()) }
            }
            fn render(id: String, props: String) -> Result<String, String> {
                instances().render(&id, &props, include_str!("../viewer.json"))
            }
            fn on_event(id: String, event: String) -> Result<Option<String>, String> {
                instances().event(&id, &event)
            }
        }
        viewer_bindings::export!(Component with_types_in viewer_bindings);
    };
}

fn call(operation: &str, args: Value) -> Result<Value, String> {
    let response = bindings::nucleus::public_services::services::call(operation, &args.to_string())?;
    serde_json::from_str(&response).map_err(|_| "Invalid file service response.".into())
}

fn read_text(handle: &str, path: &str, limit: usize) -> Result<String, String> {
    if limit == 0 { return Ok(String::new()); }
    let mut text = String::new();
    let mut stamp = None;
    // Native snaps UTF-8 ranges to a character boundary. The one extra
    // chunk covers those few bytes even at the maximum supported length.
    const CHUNK: usize = 60 * 1024;
    for _ in 0..=limit.div_ceil(CHUNK) {
        let reply = call("folders.read", json!({
            "handle":handle, "path":path, "offset":text.len(), "length":CHUNK
        }))?;
        let data = reply["data"].as_str().ok_or("Missing file data.")?;
        let size = reply["size"].as_u64().ok_or("Missing file size.")?;
        if size > limit as u64 {
            return Err(format!("This file exceeds the {} KiB viewer limit. Open it in the editor.", limit / 1024));
        }
        let current = (size, reply["mtime"].clone());
        if stamp.get_or_insert(current.clone()) != &current || reply["offset"] != text.len()
            || reply["length"] != data.len() || text.len() + data.len() > size as usize
        {
            return Err("File changed while reading. Reload to try again.".into());
        }
        text.push_str(data);
        if reply["eof"] == true && text.len() as u64 == size { return Ok(text); }
        if data.is_empty() { break; }
    }
    Err("Incomplete read. Reload to try again.".into())
}

#[derive(Default)]
struct View<F: Viewer> {
    extensions: Vec<String>,
    handle: Option<String>,
    subscription: Option<String>,
    revision: u32,
    path: String,
    embedded: bool,
    settings: Option<Value>,
    keep_choices: bool,
    addressed: bool,
    awaiting_binding: bool,
    loaded: Option<Result<(), String>>,
    viewer: F,
}

impl<F: Viewer> View<F> {
    fn fresh_view(&mut self) {
        self.viewer = F::default();
        self.keep_choices = false;
        if let Some(settings) = &self.settings { self.viewer.defaults(settings); }
    }

    fn preferences(&mut self, settings: &Value) -> bool {
        if !settings.is_object() { return false; }
        let first = self.settings.is_none();
        self.settings = Some(settings.clone());
        if !first || self.keep_choices { return false; }
        self.viewer.defaults(settings);
        matches!(self.loaded, Some(Ok(())))
    }

    fn select(&mut self, path: &str) {
        self.addressed = true;
        self.awaiting_binding = false;
        self.fresh_view();
        self.loaded = None;
        self.path.clear();
        if path.is_empty() { return; }
        if path.len() > 1024 || path.contains(['\\', ':', '\0'])
            || path.split('/').any(|part| matches!(part, "" | "." | ".."))
            || !path.rsplit_once('.').is_some_and(|(_, ext)| self.extensions.iter().any(|e| ext.eq_ignore_ascii_case(e)))
        {
            self.loaded = Some(Err("Choose a supported file in the granted folder.".into()));
            return;
        }
        self.path.push_str(path);
    }

    fn unwatch(&mut self) {
        if let Some(subscription) = self.subscription.take() {
            let _ = call("folders.unwatch", json!({"subscription": subscription}));
        }
    }

    fn load(&mut self) {
        let Some(handle) = self.handle.as_deref() else { return };
        if self.path.is_empty() || self.awaiting_binding { return; }
        if self.subscription.is_none() {
            self.subscription = call("folders.watch", json!({"handle": handle, "push": true}))
                .ok().and_then(|r| r["subscription"].as_str().map(str::to_owned));
        }
        self.revision = self.revision.wrapping_add(1);
        let result = read_text(handle, &self.path, F::MAX_TEXT_BYTES)
            .and_then(|text| self.viewer.load(&self.path, text));
        if result.is_err() {
            // Drop failed document contents, retaining only the view's
            // ordinary saved choices for a retry of this same file.
            let choices = self.viewer.save();
            self.viewer = F::default();
            self.viewer.restore(&choices);
        }
        self.loaded = Some(result);
    }

    fn update(&mut self, event: &Value) -> bool {
        match event_key(event) {
            ("host-context", _) if event["resource"] == "settings" => {
                return self.preferences(&event["values"]);
            }
            ("host-context", _) if event["resource"] == "folders" => {
                let handle = event["grants"].as_array().and_then(|rows| rows.iter().find(|g| g["id"] == "source"))
                    .and_then(|g| g["handle"].as_str()).map(str::to_owned);
                if handle != self.handle {
                    self.unwatch();
                    if self.handle.is_some() { self.fresh_view(); }
                    self.loaded = None;
                    self.handle = handle;
                }
                if self.loaded.is_none() { self.load(); }
            }
            ("open-files", _) if event["files"][0]["grant"] == "source" && event["files"][0]["kind"] == "file" => {
                self.embedded = event["params"] == "tenko-document";
                let path = event["files"][0]["path"].as_str().unwrap_or_default();
                if self.awaiting_binding && self.embedded && !path.is_empty() && path == self.path {
                    self.awaiting_binding = false;
                } else {
                    self.select(path);
                }
                self.load();
            }
            ("open", "choose") if !self.embedded => {
                self.select(event["path"].as_str().unwrap_or_default());
                self.load();
            }
            ("fs-change", _) if self.subscription.is_some() && event["subscription"].as_str() == self.subscription.as_deref() => {
                if event["overflow"] != true && !event["changes"].as_array().is_some_and(|changes| {
                    changes.iter().any(|change| change["path"].as_str().is_some_and(|p| {
                        p.is_empty() || p.eq_ignore_ascii_case(&self.path)
                            || self.path.get(..p.len()).is_some_and(|prefix| prefix.eq_ignore_ascii_case(p))
                                && self.path.as_bytes().get(p.len()) == Some(&b'/')
                    }))
                }) { return false; }
                self.load();
            }
            ("refresh", _) | ("activate", "reload") => self.load(),
            ("activate", "browse") if !self.embedded => {
                self.unwatch();
                self.select("");
            }
            _ if matches!(self.loaded, Some(Ok(()))) => {
                let handled = self.viewer.event(event);
                self.keep_choices |= handled;
                return handled;
            }
            _ => return false,
        }
        true
    }

    fn reply(&mut self) -> String {
        let mut reply = if let Some(result) = &self.loaded {
            let mut ui = Ui::new(&self.path, self.revision, self.embedded);
            if self.subscription.is_none() && !self.path.is_empty() {
                ui.caption("watch", "Live updates are unavailable. Use Reload to read the latest version.");
            }
            match result {
                Ok(()) => self.viewer.draw(&mut ui),
                Err(message) => ui.caption("status", clipped(message, 1024)),
            }
            ui.finish()
        } else if self.handle.is_none() || !self.path.is_empty() {
            json!({"version":4,"nodes":[{"id":"status","parent":null,"kind":"text",
                "props":{"text":if self.handle.is_none() {"Choose a source folder in plugin settings to browse files."} else {"Opening…"}}}]})
        } else {
            let mut props = json!({"grant":"source","path":"","action":"choose","view":"list",
                "label":"Choose a file","multiSelect":false,"revision":self.revision});
            if self.extensions.len() <= 32 { props["accept"] = json!(self.extensions); }
            json!({"version":4,"nodes":[{"id":"browser","parent":null,"kind":"files","props":props}]})
        };
        reply["restoreState"] = json!(json!({"path":self.path,"embedded":self.embedded,"view":self.viewer.save()}).to_string());
        if self.handle.is_some() && !self.path.is_empty() && self.loaded.is_none() && !self.awaiting_binding {
            reply["refreshAfterMs"] = json!(0);
        }
        reply.to_string()
    }
}

#[doc(hidden)]
#[derive(Default)]
pub struct Instances<F: Viewer>(Mutex<HashMap<String, View<F>>>);

impl<F: Viewer> Instances<F> {
    pub fn render(&self, id: &str, raw: &str, config: &str) -> Result<String, String> {
        let config: Value = serde_json::from_str(config).map_err(|e| e.to_string())?;
        let props: Value = serde_json::from_str(raw).map_err(|e| e.to_string())?;
        let mut views = self.0.lock().map_err(|_| "Viewer unavailable.")?;
        let view = views.entry(id.into()).or_default();
        if view.extensions.is_empty() {
            view.extensions = serde_json::from_value(config["extensions"].clone()).map_err(|e| e.to_string())?;
        }
        view.preferences(&props["settings"]);
        // Native may render once before the desktop supplies restoreState.
        // Never replace a live selection or read a saved embedded path until
        // the host has reconfirmed the binding for this exact document.
        if !view.addressed {
            if let Some(saved) = props["restoreState"].as_str().and_then(|s| serde_json::from_str::<Value>(s).ok()) {
                view.embedded = saved["embedded"] == true;
                view.select(saved["path"].as_str().unwrap_or_default());
                view.awaiting_binding = view.embedded && !view.path.is_empty();
                view.keep_choices = true;
                // Accept the old flat page and column preferences.
                view.viewer.restore(saved.get("view").unwrap_or(&saved));
            }
        }
        // A first render may be speculative. Wait for the live folder grant.
        Ok(view.reply())
    }

    pub fn event(&self, id: &str, raw: &str) -> Result<Option<String>, String> {
        let event: Value = serde_json::from_str(raw).map_err(|e| e.to_string())?;
        let mut views = self.0.lock().map_err(|_| "Viewer unavailable.")?;
        let Some(view) = views.get_mut(id) else { return Ok(None) };
        Ok(view.update(&event).then(|| view.reply()))
    }
}
