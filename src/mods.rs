// Mods: per-project screens. A mod is a folder with mod.toml (which variables it needs, where it
// shows) and a Rhai script that turns the debugger's values into widgets: plots, gauges, tables...
// The script runs again whenever new values arrive; drawing then only replays its widget list.
// docs/MODS.md is the reference (also served to AI sessions through MCP).

use crate::egui::{self, Align2, Color32, Rect, RichText, Sense, Stroke, Ui, pos2, vec2};
use crate::theme;
use rhai::{Array, Dynamic, Engine, Map, AST};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

pub const GUIDE: &str = include_str!("../docs/MODS.md");
pub const MANIFEST: &str = "mod.toml";
// samples kept per value path
const HISTORY: usize = 5000;

#[derive(Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Manifest {
    pub name: String,
    pub description: String,
    // where it shows the first time: "tab" (bottom panel) or "window"; the user can move it
    pub place: String,
    // expressions read on every halt, like watches: globals, statics, fields, array elements
    pub watch: Vec<String>,
    // also read while the target runs (when Live sampling is on)
    pub live: bool,
    pub script: String,
}

impl Default for Manifest {
    fn default() -> Self {
        Manifest { name: String::new(), description: String::new(), place: "tab".into(), watch: Vec::new(), live: false, script: "view.rhai".into() }
    }
}

pub struct Mod {
    pub id: String,
    pub dir: PathBuf,
    pub manifest: Manifest,
    ast: Option<AST>,
    pub error: Option<String>,
    pub widgets: Vec<Widget>,
    // chosen in the Mods menu and the mod's header, remembered per project
    pub place: Place,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub struct Place {
    pub shown: bool,
    pub window: bool,
}

impl Mod {
    pub fn title(&self) -> &str {
        if self.manifest.name.is_empty() { &self.id } else { &self.manifest.name }
    }
    pub fn as_tab(&self) -> bool {
        self.place.shown && !self.place.window
    }
    pub fn as_window(&self) -> bool {
        self.place.shown && self.place.window
    }
}

#[derive(Clone, Debug)]
pub enum Widget {
    Heading(String),
    Label(String, Option<Color32>),
    Separator,
    Stat { title: String, value: String, unit: String, color: Option<Color32> },
    Gauge { title: String, value: f64, min: f64, max: f64, unit: String, color: Option<Color32> },
    Plot { title: String, series: Vec<Series>, opts: PlotOpts },
    Xy { title: String, points: Vec<(f64, f64)>, opts: PlotOpts, color: Color32 },
    Bits { title: String, value: u64, names: Vec<String> },
    Table { headers: Vec<String>, rows: Vec<Vec<String>> },
    Row(Vec<Widget>),
    Button { label: String, action: Action },
    Map(MapView),
}

// A position on a local map: north up, distance rings, the track so far, accuracy and heading.
#[derive(Clone, Debug, Default)]
pub struct MapView {
    pub title: String,
    pub lat: f64,
    pub lon: f64,
    pub track: Vec<(f64, f64)>,
    // degrees from north, clockwise; drawn as an arrow instead of a dot
    pub heading: Option<f64>,
    // horizontal accuracy in meters
    pub accuracy: Option<f64>,
    // view radius in meters; default: fit the track
    pub radius: Option<f64>,
    pub height: f32,
    pub color: Option<Color32>,
}

#[derive(Clone, Debug)]
pub struct Series {
    pub label: String,
    pub color: Color32,
    pub points: Vec<(f64, f64)>,
}

#[derive(Clone, Debug, Default)]
pub struct PlotOpts {
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub height: f32,
    // x axis in seconds instead of sample number
    pub time: bool,
    // how many samples (or seconds with time) to show
    pub last: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    // write a value to a variable (target halted)
    Write(String, String),
    // run, halt, step, step_over, reset, build, or an http(s) link to open
    Control(String),
}

// A value the scripts can read: the number when it is one, and the text as shown.
#[derive(Clone, Debug)]
pub struct Sample {
    pub num: Option<f64>,
    pub text: String,
}

// What the scripts see. App fills it; the engine's functions read it.
#[derive(Default)]
pub struct Shared {
    pub values: HashMap<String, Sample>,
    pub history: HashMap<String, VecDeque<(f64, f64)>>,
    pub target: String,
    out: Vec<Vec<Widget>>,
}

impl Shared {
    pub fn record(&mut self, path: &str, t: f64, v: f64) {
        let h = self.history.entry(path.to_string()).or_default();
        if h.len() >= HISTORY {
            h.pop_front();
        }
        h.push_back((t, v));
    }

    fn push(&mut self, w: Widget) {
        if let Some(top) = self.out.last_mut() {
            top.push(w);
        }
    }
}

pub struct Mods {
    pub dir: PathBuf,
    pub list: Vec<Mod>,
    pub shared: Rc<RefCell<Shared>>,
    engine: Engine,
    stamp: Vec<(PathBuf, Option<SystemTime>)>,
    checked: Instant,
    ran: Option<Instant>,
    pub dirty: bool,
    // where every project's mods show; None without a settings folder
    layout_file: Option<PathBuf>,
}

impl Mods {
    pub fn new(dir: PathBuf) -> Mods {
        let shared = Rc::new(RefCell::new(Shared::default()));
        let mut m = Mods { dir, list: Vec::new(), engine: engine(shared.clone()), shared, stamp: Vec::new(), checked: Instant::now(), ran: None, dirty: true, layout_file: layout_file() };
        m.reload();
        m
    }

    pub fn set_dir(&mut self, dir: PathBuf) {
        if dir != self.dir {
            self.dir = dir;
            self.reload();
        }
    }

    // Read every mod folder again. Mods stay where they were.
    pub fn reload(&mut self) {
        let mut places: HashMap<String, Place> = self.layout_file.as_deref().map(|f| load_layout(f).remove(&key(&self.dir)).unwrap_or_default()).unwrap_or_default().into_iter().collect();
        places.extend(self.list.iter().map(|m| (m.id.clone(), m.place)));
        self.list.clear();
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(&self.dir)
            .map(|r| r.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.join(MANIFEST).is_file()).collect())
            .unwrap_or_default();
        dirs.sort();
        for dir in dirs {
            let id = dir.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
            let mut m = Mod { id: id.clone(), dir: dir.clone(), manifest: Manifest::default(), ast: None, error: None, widgets: Vec::new(), place: Place { shown: true, window: false } };
            match std::fs::read_to_string(dir.join(MANIFEST)).map_err(|e| e.to_string()).and_then(|t| toml::from_str::<Manifest>(&t).map_err(|e| e.to_string())) {
                Ok(man) => m.manifest = man,
                Err(e) => m.error = Some(format!("{MANIFEST}: {e}")),
            }
            // a mod seen for the first time shows where its manifest asks
            m.place = places.get(&id).copied().unwrap_or(Place { shown: true, window: m.manifest.place == "window" });
            if m.error.is_none() {
                let script = dir.join(&m.manifest.script);
                match std::fs::read_to_string(&script) {
                    Ok(src) => match self.engine.compile(&src) {
                        Ok(ast) => m.ast = Some(ast),
                        Err(e) => m.error = Some(format!("{}: {e}", m.manifest.script)),
                    },
                    Err(e) => m.error = Some(format!("{}: {e}", m.manifest.script)),
                }
            }
            self.list.push(m);
        }
        self.stamp = self.stamps();
        self.dirty = true;
    }

    fn stamps(&self) -> Vec<(PathBuf, Option<SystemTime>)> {
        let mut out = vec![(self.dir.clone(), mtime(&self.dir))];
        if let Ok(r) = std::fs::read_dir(&self.dir) {
            for e in r.filter_map(|e| e.ok()) {
                let p = e.path();
                if p.is_dir() {
                    out.push((p.clone(), mtime(&p)));
                    if let Ok(files) = std::fs::read_dir(&p) {
                        for f in files.filter_map(|e| e.ok()) {
                            out.push((f.path(), mtime(&f.path())));
                        }
                    }
                }
            }
        }
        out.sort();
        out
    }

    // Reload when a file in the mods folder changed (edited by hand or by an AI session).
    pub fn check_reload(&mut self) -> bool {
        if self.checked.elapsed() < Duration::from_millis(500) {
            return false;
        }
        self.checked = Instant::now();
        if self.stamps() != self.stamp {
            self.reload();
            return true;
        }
        false
    }

    // Run the scripts when values changed, at most 10 times a second.
    pub fn run_if_needed(&mut self) {
        if !self.dirty || self.ran.is_some_and(|r| r.elapsed() < Duration::from_millis(100)) {
            return;
        }
        self.dirty = false;
        self.ran = Some(Instant::now());
        for m in &mut self.list {
            let Some(ast) = &m.ast else { continue };
            self.shared.borrow_mut().out = vec![Vec::new()];
            let result = self.engine.run_ast(ast);
            let mut sh = self.shared.borrow_mut();
            // a row() without end_row(): close it
            while sh.out.len() > 1 {
                let row = sh.out.pop().unwrap_or_default();
                sh.push(Widget::Row(row));
            }
            m.widgets = sh.out.pop().unwrap_or_default();
            m.error = result.err().map(|e| e.to_string());
        }
    }

    pub fn run_now(&mut self) {
        self.ran = None;
        self.dirty = true;
        self.run_if_needed();
    }

    pub fn find(&self, id: &str) -> Option<&Mod> {
        self.list.iter().find(|m| m.id == id)
    }

    pub fn set_place(&mut self, i: usize, place: Place) {
        let Some(m) = self.list.get_mut(i) else { return };
        m.place = place;
        let Some(f) = &self.layout_file else { return };
        let mut all = load_layout(f);
        let mine = all.entry(key(&self.dir)).or_default();
        for m in &self.list {
            mine.insert(m.id.clone(), m.place);
        }
        if let Ok(text) = toml::to_string(&all) {
            let _ = std::fs::create_dir_all(f.parent().unwrap_or(Path::new(".")));
            let _ = std::fs::write(f, text);
        }
    }
}

// mods folder -> mod id -> place, in mods.toml in settings::config_dir()
type Layout = BTreeMap<String, BTreeMap<String, Place>>;

fn layout_file() -> Option<PathBuf> {
    Some(crate::settings::config_dir()?.join("mods.toml"))
}

fn load_layout(f: &Path) -> Layout {
    std::fs::read_to_string(f).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default()
}

fn key(dir: &Path) -> String {
    dir.to_string_lossy().into_owned()
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

// A new mod from the template, for the Mods menu.
pub fn create(dir: &Path, id: &str) -> Result<PathBuf, String> {
    let folder = dir.join(id);
    if folder.exists() {
        return Err(format!("{} exists", folder.display()));
    }
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let manifest = format!(
        "name = \"{id}\"\ndescription = \"\"\nplace = \"tab\"          # where it shows first: tab or window (Pop out / Dock moves it)\nwatch = []             # variables to read, e.g. [\"uptime_ms\", \"motor\"]\nlive = false           # also read while running (Live on)\nscript = \"view.rhai\"\n"
    );
    std::fs::write(folder.join(MANIFEST), manifest).map_err(|e| e.to_string())?;
    std::fs::write(
        folder.join("view.rhai"),
        "// Runs whenever new values arrive. See docs/MODS.md for every function.\nheading(\"New mod\");\nlabel(\"Add variables to watch in mod.toml, then show them here, e.g.:\");\nlabel(\"stat(\\\"Uptime\\\", value(\\\"uptime_ms\\\") / 1000.0, \\\"s\\\");\");\n",
    )
    .map_err(|e| e.to_string())?;
    Ok(folder)
}

// A plain folder or file name: letters, digits, - _ . and no leading dot.
pub fn safe_name(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('.') && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

// ---- the script API

fn num(d: &Dynamic) -> Option<f64> {
    d.as_float().ok().or_else(|| d.as_int().ok().map(|i| i as f64)).or_else(|| d.as_bool().ok().map(|b| b as u8 as f64))
}

fn text(d: &Dynamic) -> String {
    match num(d) {
        Some(v) if !d.is_bool() => short(v),
        _ => d.to_string(),
    }
}

// a number as people read it: 101325, 22.15, 1.2e-5
pub fn short(v: f64) -> String {
    if v.is_nan() {
        return "nan".into();
    }
    if v == v.trunc() && v.abs() < 1e15 {
        return format!("{}", v as i64);
    }
    if v.abs() >= 1e6 || v.abs() < 1e-3 {
        return format!("{v:.3e}");
    }
    let s = format!("{v:.4}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

pub fn color(name: &str) -> Option<Color32> {
    let n = name.trim().to_lowercase();
    Some(match n.as_str() {
        "red" => theme::c().err,
        "green" => theme::c().run,
        "amber" | "orange" | "yellow" => theme::c().stop_shape,
        "blue" => theme::c().blue,
        "purple" => theme::c().syn_macro,
        "teal" | "cyan" => theme::c().file_cfg,
        "grey" | "gray" => theme::c().tx2,
        "white" => theme::c().tx,
        _ => {
            let h = n.strip_prefix('#')?;
            let v = u32::from_str_radix(h, 16).ok().filter(|_| h.len() == 6)?;
            Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
        }
    })
}

// the colors of series that name none
fn series_color(i: usize) -> Color32 {
    let c = theme::c();
    [c.blue, c.run, c.stop_shape, c.syn_macro, c.file_cfg, c.err][i % 6]
}

fn opt_color(m: &Map, key: &str) -> Option<Color32> {
    m.get(key).and_then(|d| color(&d.to_string()))
}

fn plot_opts(m: &Map) -> PlotOpts {
    let f = |k: &str| m.get(k).and_then(num);
    PlotOpts {
        min: f("min"),
        max: f("max"),
        height: f("height").unwrap_or(150.0).clamp(60.0, 800.0) as f32,
        time: m.get("x").is_some_and(|x| x.to_string() == "time"),
        last: f("last"),
    }
}

fn engine(sh: Rc<RefCell<Shared>>) -> Engine {
    let mut e = Engine::new();
    // a runaway loop must not freeze the debugger
    e.set_max_operations(2_000_000);
    e.set_max_call_levels(32);
    e.on_print(|_| {});

    let s = sh.clone();
    e.register_fn("value", move |p: &str| -> Dynamic {
        match s.borrow().values.get(p) {
            Some(Sample { num: Some(v), .. }) => Dynamic::from_float(*v),
            Some(Sample { text, .. }) => Dynamic::from(text.clone()),
            None => Dynamic::UNIT,
        }
    });
    let s = sh.clone();
    e.register_fn("text", move |p: &str| -> String { s.borrow().values.get(p).map_or(String::new(), |v| v.text.clone()) });
    let s = sh.clone();
    e.register_fn("has", move |p: &str| -> bool { s.borrow().values.contains_key(p) });
    let s = sh.clone();
    e.register_fn("history", move |p: &str| -> Array { s.borrow().history.get(p).map_or(Array::new(), |h| h.iter().map(|x| Dynamic::from_float(x.1)).collect()) });
    let s = sh.clone();
    e.register_fn("times", move |p: &str| -> Array { s.borrow().history.get(p).map_or(Array::new(), |h| h.iter().map(|x| Dynamic::from_float(x.0)).collect()) });
    let s = sh.clone();
    e.register_fn("target", move || -> String { s.borrow().target.clone() });
    e.register_fn("fmt", |v: Dynamic, decimals: i64| -> String {
        match num(&v) {
            Some(x) => format!("{x:.*}", decimals.clamp(0, 12) as usize),
            None => v.to_string(),
        }
    });

    let s = sh.clone();
    e.register_fn("heading", move |t: &str| s.borrow_mut().push(Widget::Heading(t.into())));
    let s = sh.clone();
    e.register_fn("label", move |t: Dynamic| s.borrow_mut().push(Widget::Label(text(&t), None)));
    let s = sh.clone();
    e.register_fn("label", move |t: Dynamic, c: &str| s.borrow_mut().push(Widget::Label(text(&t), color(c))));
    let s = sh.clone();
    e.register_fn("separator", move || s.borrow_mut().push(Widget::Separator));
    let s = sh.clone();
    e.register_fn("stat", move |title: &str, v: Dynamic, unit: &str| s.borrow_mut().push(Widget::Stat { title: title.into(), value: text(&v), unit: unit.into(), color: None }));
    let s = sh.clone();
    e.register_fn("stat", move |title: &str, v: Dynamic, unit: &str, c: &str| s.borrow_mut().push(Widget::Stat { title: title.into(), value: text(&v), unit: unit.into(), color: color(c) }));
    let s = sh.clone();
    e.register_fn("gauge", move |title: &str, v: Dynamic, min: Dynamic, max: Dynamic, unit: &str| {
        s.borrow_mut().push(Widget::Gauge { title: title.into(), value: num(&v).unwrap_or(f64::NAN), min: num(&min).unwrap_or(0.0), max: num(&max).unwrap_or(1.0), unit: unit.into(), color: None })
    });
    let s = sh.clone();
    e.register_fn("gauge", move |title: &str, v: Dynamic, min: Dynamic, max: Dynamic, unit: &str, c: &str| {
        s.borrow_mut().push(Widget::Gauge { title: title.into(), value: num(&v).unwrap_or(f64::NAN), min: num(&min).unwrap_or(0.0), max: num(&max).unwrap_or(1.0), unit: unit.into(), color: color(c) })
    });
    let s = sh.clone();
    e.register_fn("plot", move |title: &str, series: Array| {
        let w = plot(&s.borrow(), title, &series, &Map::new());
        s.borrow_mut().push(w);
    });
    let s = sh.clone();
    e.register_fn("plot", move |title: &str, series: Array, opts: Map| {
        let w = plot(&s.borrow(), title, &series, &opts);
        s.borrow_mut().push(w);
    });
    let s = sh.clone();
    e.register_fn("xy", move |title: &str, xs: Array, ys: Array| {
        let points = xs.iter().zip(&ys).filter_map(|(x, y)| Some((num(x)?, num(y)?))).collect();
        s.borrow_mut().push(Widget::Xy { title: title.into(), points, opts: plot_opts(&Map::new()), color: series_color(0) });
    });
    let s = sh.clone();
    e.register_fn("xy", move |title: &str, xs: Array, ys: Array, opts: Map| {
        let points = xs.iter().zip(&ys).filter_map(|(x, y)| Some((num(x)?, num(y)?))).collect();
        let color = opt_color(&opts, "color").unwrap_or(series_color(0));
        s.borrow_mut().push(Widget::Xy { title: title.into(), points, opts: plot_opts(&opts), color });
    });
    let s = sh.clone();
    e.register_fn("bits", move |title: &str, v: Dynamic, names: Array| {
        let value = num(&v).unwrap_or(0.0) as i64 as u64;
        s.borrow_mut().push(Widget::Bits { title: title.into(), value, names: names.iter().map(|n| n.to_string()).collect() })
    });
    let s = sh.clone();
    e.register_fn("table", move |headers: Array, rows: Array| {
        let rows = rows.iter().map(|r| r.clone().into_array().map(|a| a.iter().map(text).collect()).unwrap_or_else(|_| vec![text(r)])).collect();
        s.borrow_mut().push(Widget::Table { headers: headers.iter().map(text).collect(), rows })
    });
    let s = sh.clone();
    e.register_fn("row", move || s.borrow_mut().out.push(Vec::new()));
    let s = sh.clone();
    e.register_fn("end_row", move || {
        let mut sh = s.borrow_mut();
        if sh.out.len() > 1 {
            let row = sh.out.pop().unwrap_or_default();
            sh.push(Widget::Row(row));
        }
    });
    let s = sh.clone();
    e.register_fn("button", move |label: &str, action: &str| s.borrow_mut().push(Widget::Button { label: label.into(), action: Action::Control(action.into()) }));
    let s = sh.clone();
    e.register_fn("link", move |label: &str, url: &str| {
        // only web links: a mod must not start programs
        let action = if url.starts_with("https://") || url.starts_with("http://") { url } else { "" };
        s.borrow_mut().push(Widget::Button { label: label.into(), action: Action::Control(action.into()) })
    });
    let s = sh.clone();
    e.register_fn("map", move |title: &str, lat: Dynamic, lon: Dynamic| {
        s.borrow_mut().push(Widget::Map(map_view(title, &lat, &lon, &Map::new())));
    });
    let s = sh.clone();
    e.register_fn("map", move |title: &str, lat: Dynamic, lon: Dynamic, opts: Map| {
        s.borrow_mut().push(Widget::Map(map_view(title, &lat, &lon, &opts)));
    });
    let s = sh;
    e.register_fn("button", move |label: &str, path: &str, v: Dynamic| {
        s.borrow_mut().push(Widget::Button { label: label.into(), action: Action::Write(path.into(), text(&v)) })
    });
    e
}

fn map_view(title: &str, lat: &Dynamic, lon: &Dynamic, m: &Map) -> MapView {
    let f = |k: &str| m.get(k).and_then(num).filter(|v| v.is_finite());
    let arr = |k: &str| m.get(k).and_then(|a| a.clone().into_array().ok()).unwrap_or_default();
    let track = arr("track_lat").iter().zip(&arr("track_lon")).filter_map(|(a, b)| Some((num(a)?, num(b)?))).collect();
    MapView {
        title: title.into(),
        lat: num(lat).unwrap_or(f64::NAN),
        lon: num(lon).unwrap_or(f64::NAN),
        track,
        heading: f("heading"),
        accuracy: f("accuracy"),
        radius: f("radius").filter(|r| *r > 0.0),
        height: f("height").unwrap_or(320.0).clamp(120.0, 1200.0) as f32,
        color: opt_color(m, "color"),
    }
}

// plot("title", ["a.b", #{ path: "c", scale: 0.01, label: "hPa", color: "red" }, #{ values: [..] }])
fn plot(sh: &Shared, title: &str, series: &Array, opts: &Map) -> Widget {
    let mut out = Vec::new();
    for (i, s) in series.iter().enumerate() {
        let map = s.clone().try_cast::<Map>();
        let (path, m) = match &map {
            Some(m) => (m.get("path").map(|p| p.to_string()), m.clone()),
            None => (Some(s.to_string()), Map::new()),
        };
        let scale = m.get("scale").and_then(num).unwrap_or(1.0);
        let offset = m.get("offset").and_then(num).unwrap_or(0.0);
        let mut points: Vec<(f64, f64)> = match (&path, m.get("values")) {
            (_, Some(v)) => {
                let vals = v.clone().into_array().unwrap_or_default();
                let times = m.get("times").and_then(|t| t.clone().into_array().ok());
                vals.iter().enumerate().filter_map(|(k, y)| Some((times.as_ref().and_then(|t| t.get(k)).and_then(num).unwrap_or(k as f64), num(y)?))).collect()
            }
            (Some(p), None) => sh.history.get(p).map_or(Vec::new(), |h| h.iter().copied().collect()),
            _ => Vec::new(),
        };
        for p in &mut points {
            p.1 = p.1 * scale + offset;
        }
        let label = m.get("label").map(|l| l.to_string()).or(path).unwrap_or_else(|| format!("series {}", i + 1));
        out.push(Series { label, color: opt_color(&m, "color").unwrap_or(series_color(i)), points });
    }
    Widget::Plot { title: title.into(), series: out, opts: plot_opts(opts) }
}

// ---- drawing

pub fn draw(ui: &mut Ui, widgets: &[Widget], actions: &mut Vec<Action>) {
    for w in widgets {
        draw_one(ui, w, actions);
    }
}

fn draw_one(ui: &mut Ui, w: &Widget, actions: &mut Vec<Action>) {
    match w {
        Widget::Heading(t) => {
            ui.label(RichText::new(t).font(theme::semibold(14.0)).color(theme::c().tx));
        }
        Widget::Label(t, c) => {
            ui.label(RichText::new(t).color(c.unwrap_or(theme::c().tx)));
        }
        Widget::Separator => {
            ui.separator();
        }
        Widget::Stat { title, value, unit, color } => stat(ui, title, value, unit, *color),
        Widget::Gauge { title, value, min, max, unit, color } => gauge(ui, title, *value, *min, *max, unit, *color),
        Widget::Plot { title, series, opts } => plot_widget(ui, title, series, opts),
        Widget::Xy { title, points, opts, color } => xy_widget(ui, title, points, opts, *color),
        Widget::Bits { title, value, names } => bits(ui, title, *value, names),
        Widget::Table { headers, rows } => table(ui, headers, rows),
        Widget::Row(items) if !items.is_empty() => {
            ui.columns(items.len(), |cols| {
                for (c, w) in cols.iter_mut().zip(items) {
                    draw_one(c, w, actions);
                }
            });
        }
        Widget::Row(_) => {}
        Widget::Map(m) => map_widget(ui, m),
        Widget::Button { label, action } => {
            let tip = match action {
                Action::Write(p, v) => format!("Write {v} to {p} (target halted)"),
                Action::Control(c) if c.contains("://") => format!("Open {c}"),
                Action::Control(c) => c.replace('_', " "),
            };
            if crate::widgets::Btn::new(label).line().show(ui).on_hover_text(tip).clicked() {
                actions.push(action.clone());
            }
        }
    }
    ui.add_space(4.0);
}

fn caption(ui: &mut Ui, t: &str) {
    if !t.is_empty() {
        ui.label(RichText::new(t).font(theme::ui(12.0)).color(theme::c().tx2));
    }
}

fn card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    egui::Frame::new().inner_margin(egui::Margin { left: 0, right: 8, top: 2, bottom: 2 }).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 2.0;
        add(ui)
    });
}

fn stat(ui: &mut Ui, title: &str, value: &str, unit: &str, color: Option<Color32>) {
    card(ui, |ui| {
        caption(ui, title);
        ui.horizontal(|ui| {
            ui.label(RichText::new(value).font(theme::semibold(24.0)).color(color.unwrap_or(theme::c().tx)));
            if !unit.is_empty() {
                ui.label(RichText::new(unit).font(theme::ui(12.0)).color(theme::c().tx2));
            }
        });
    });
}

fn gauge(ui: &mut Ui, title: &str, value: f64, min: f64, max: f64, unit: &str, color: Option<Color32>) {
    card(ui, |ui| {
        two_ends(ui, 18.0, |ui| caption(ui, title), |ui| {
            ui.label(RichText::new(format!("{} {unit}", short(value))).font(theme::medium(12.0)).color(theme::c().tx));
        });
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 8.0), Sense::hover());
        let p = ui.painter();
        p.rect_filled(r, 2.0, theme::c().line);
        let f = if max > min { ((value - min) / (max - min)).clamp(0.0, 1.0) } else { 0.0 };
        if f.is_finite() && f > 0.0 {
            let fill = Rect::from_min_max(r.min, pos2(r.left() + r.width() * f as f32, r.bottom()));
            p.rect_filled(fill, 2.0, color.unwrap_or(theme::c().blue));
        }
        two_ends(
            ui,
            14.0,
            |ui| {
                ui.label(RichText::new(short(min)).font(theme::ui(11.0)).color(theme::c().tx3));
            },
            |ui| {
                ui.label(RichText::new(short(max)).font(theme::ui(11.0)).color(theme::c().tx3));
            },
        );
    });
}

// One row of fixed height with something at the left end and something at the right end.
fn two_ends(ui: &mut Ui, h: f32, left: impl FnOnce(&mut Ui), right: impl FnOnce(&mut Ui)) {
    ui.allocate_ui_with_layout(vec2(ui.available_width(), h), egui::Layout::left_to_right(egui::Align::Center), |ui| {
        left(ui);
        ui.allocate_ui_with_layout(vec2(ui.available_width(), h), egui::Layout::right_to_left(egui::Align::Center), right);
    });
}

fn bits(ui: &mut Ui, title: &str, value: u64, names: &[String]) {
    card(ui, |ui| {
        caption(ui, title);
        let count = if names.is_empty() { 16 } else { names.len() };
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
            for i in 0..count {
                let name = names.get(i).cloned().unwrap_or_else(|| i.to_string());
                if name.is_empty() {
                    continue;
                }
                let on = value >> i & 1 == 1;
                // filled when the bit is set, like a register's bits in the SFRs tab
                let c = theme::c();
                let font = theme::mono(11.0);
                let (r, _) = ui.allocate_exact_size(vec2(crate::widgets::text_w(ui, &name, &font) + 14.0, 20.0), Sense::hover());
                let p = ui.painter();
                if on {
                    p.rect_filled(r, 3.0, c.ink);
                } else {
                    p.rect_stroke(r, 3.0, Stroke::new(1.0, c.line2), egui::StrokeKind::Inside);
                }
                p.text(r.center(), Align2::CENTER_CENTER, name, font, if on { c.ink_tx } else { c.tx2 });
            }
        });
    });
}

fn table(ui: &mut Ui, headers: &[String], rows: &[Vec<String>]) {
    egui::Grid::new(ui.next_auto_id()).striped(true).spacing(vec2(16.0, 4.0)).show(ui, |ui| {
        for h in headers {
            ui.label(RichText::new(h).font(theme::ui(12.0)).color(theme::c().tx3));
        }
        ui.end_row();
        for r in rows {
            for c in r {
                ui.label(RichText::new(c).font(theme::mono(12.0)));
            }
            ui.end_row();
        }
    });
}

struct Axes {
    plot: Rect,
    x: (f64, f64),
    y: (f64, f64),
}

impl Axes {
    fn at(&self, x: f64, y: f64) -> egui::Pos2 {
        let fx = if self.x.1 > self.x.0 { (x - self.x.0) / (self.x.1 - self.x.0) } else { 1.0 };
        let fy = (y - self.y.0) / (self.y.1 - self.y.0);
        pos2(self.plot.left() + fx as f32 * self.plot.width(), self.plot.bottom() - fy as f32 * self.plot.height())
    }
}

// the frame, grid and y labels; None when there is nothing to draw
fn axes(ui: &mut Ui, points: impl Iterator<Item = (f64, f64)> + Clone, opts: &PlotOpts) -> (Rect, egui::Response, Option<Axes>) {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), opts.height), Sense::hover());
    let p = ui.painter_at(rect);
    let finite = points.filter(|(x, y)| x.is_finite() && y.is_finite());
    let (mut x0, mut x1, mut y0, mut y1) = (f64::MAX, f64::MIN, f64::MAX, f64::MIN);
    for (x, y) in finite {
        x0 = x0.min(x);
        x1 = x1.max(x);
        y0 = y0.min(y);
        y1 = y1.max(y);
    }
    if x0 > x1 {
        p.text(rect.center(), Align2::CENTER_CENTER, "no samples yet", theme::ui(11.0), theme::c().tx3);
        return (rect, resp, None);
    }
    y0 = opts.min.unwrap_or(y0);
    y1 = opts.max.unwrap_or(y1);
    if y1 <= y0 {
        let pad = if y0 == 0.0 { 1.0 } else { y0.abs() * 0.1 };
        y0 -= pad;
        y1 += pad;
    } else if opts.min.is_none() || opts.max.is_none() {
        let pad = (y1 - y0) * 0.08;
        y0 -= if opts.min.is_none() { pad } else { 0.0 };
        y1 += if opts.max.is_none() { pad } else { 0.0 };
    }
    let plot = Rect::from_min_max(rect.min + vec2(48.0, 8.0), rect.max - vec2(8.0, 8.0));
    let a = Axes { plot, x: (x0, x1), y: (y0, y1) };
    for k in 0..=4 {
        let y = y0 + (y1 - y0) * k as f64 / 4.0;
        let at = a.at(x0, y);
        p.hline(plot.x_range(), at.y, Stroke::new(1.0, theme::c().line));
        p.text(pos2(plot.left() - 6.0, at.y), Align2::RIGHT_CENTER, short(y), theme::ui(11.0), theme::c().tx3);
    }
    (rect, resp, Some(a))
}

fn window(points: &[(f64, f64)], opts: &PlotOpts) -> Vec<(f64, f64)> {
    // x is the sample number counted back from the newest (0), or seconds
    let n = points.len();
    let all: Vec<(f64, f64)> = if opts.time { points.to_vec() } else { points.iter().enumerate().map(|(i, p)| (i as f64 - (n as f64 - 1.0), p.1)).collect() };
    let last = opts.last.unwrap_or(if opts.time { 60.0 } else { 300.0 });
    let newest = all.last().map_or(0.0, |p| p.0);
    all.into_iter().filter(|p| p.0 >= newest - last).collect()
}

fn plot_widget(ui: &mut Ui, title: &str, series: &[Series], opts: &PlotOpts) {
    caption(ui, title);
    let shown: Vec<Vec<(f64, f64)>> = series.iter().map(|s| window(&s.points, opts)).collect();
    let (rect, resp, a) = axes(ui, shown.iter().flatten().copied(), opts);
    let p = ui.painter_at(rect);
    if let Some(a) = &a {
        for (s, pts) in series.iter().zip(&shown) {
            let line: Vec<egui::Pos2> = pts.iter().filter(|q| q.1.is_finite()).map(|q| a.at(q.0, q.1)).collect();
            if line.len() == 1 {
                p.circle_filled(line[0], 2.5, s.color);
            } else {
                p.add(egui::Shape::line(line, Stroke::new(2.0, s.color)));
            }
        }
        // the values under the mouse
        if let Some(h) = resp.hover_pos().filter(|h| a.plot.x_range().contains(h.x)) {
            p.vline(h.x, a.plot.y_range(), Stroke::new(1.0, theme::c().line2));
            let x = a.x.0 + (h.x - a.plot.left()) as f64 / a.plot.width() as f64 * (a.x.1 - a.x.0);
            let mut y = a.plot.top() + 4.0;
            for (s, pts) in series.iter().zip(&shown) {
                if let Some(q) = pts.iter().min_by(|m, n| (m.0 - x).abs().total_cmp(&(n.0 - x).abs())) {
                    p.circle_filled(a.at(q.0, q.1), 3.0, s.color);
                    p.text(pos2(h.x + 6.0, y), Align2::LEFT_TOP, format!("{} {}", s.label, short(q.1)), theme::ui(11.0), s.color);
                    y += 13.0;
                }
            }
        }
    }
    // legend with the newest value of each series
    ui.horizontal_wrapped(|ui| {
        for s in series {
            let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
            ui.painter().rect_filled(r.shrink(1.0), 2.0, s.color);
            let last = s.points.last().map_or("-".to_string(), |q| short(q.1));
            ui.label(RichText::new(format!("{}  {last}", s.label)).font(theme::ui(11.0)).color(theme::c().tx2));
            ui.add_space(8.0);
        }
    });
}

// meters per degree, near enough for a few kilometers around the point
const M_PER_DEG_LAT: f64 = 110_574.0;
fn m_per_deg_lon(lat: f64) -> f64 {
    111_320.0 * lat.to_radians().cos()
}

// 1, 2 or 5 times a power of ten, at least `v`
fn nice(v: f64) -> f64 {
    let p = 10f64.powf(v.max(1e-9).log10().floor());
    [1.0, 2.0, 5.0, 10.0].into_iter().map(|k| k * p).find(|x| *x >= v).unwrap_or(10.0 * p)
}

fn distance(m: f64) -> String {
    if m >= 1000.0 { format!("{} km", short(m / 1000.0)) } else { format!("{} m", short(m)) }
}

pub fn lat_lon_text(lat: f64, lon: f64) -> String {
    format!("{:.6}° {}  {:.6}° {}", lat.abs(), if lat < 0.0 { 'S' } else { 'N' }, lon.abs(), if lon < 0.0 { 'W' } else { 'E' })
}

fn map_widget(ui: &mut Ui, m: &MapView) {
    caption(ui, &m.title);
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), m.height), Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 4.0, theme::c().field);
    if !m.lat.is_finite() || !m.lon.is_finite() {
        p.text(rect.center(), Align2::CENTER_CENTER, "no position", theme::ui(12.0), theme::c().tx3);
        return;
    }
    // local flat view around the current position, north up
    let kx = m_per_deg_lon(m.lat);
    let to_m = |lat: f64, lon: f64| ((lon - m.lon) * kx, (lat - m.lat) * M_PER_DEG_LAT);
    let far = m.track.iter().map(|q| {
        let (x, y) = to_m(q.0, q.1);
        x.hypot(y)
    });
    let fit = far.fold(m.accuracy.unwrap_or(0.0), f64::max) * 1.15;
    let radius = m.radius.unwrap_or_else(|| nice(fit.max(20.0)));
    let center = rect.center();
    let px = (rect.width().min(rect.height()) / 2.0 - 14.0) as f64 / radius;
    let at = |lat: f64, lon: f64| {
        let (x, y) = to_m(lat, lon);
        pos2(center.x + (x * px) as f32, center.y - (y * px) as f32)
    };
    // rings at half and full radius, and the cross through the point
    p.hline(rect.x_range(), center.y, Stroke::new(1.0, theme::c().line));
    p.vline(center.x, rect.y_range(), Stroke::new(1.0, theme::c().line));
    for (k, r) in [(0.5, radius * 0.5), (1.0, radius)] {
        let rp = (r * px) as f32;
        p.circle_stroke(center, rp, Stroke::new(1.0, if k < 1.0 { theme::c().line } else { theme::c().line2 }));
        p.text(center + vec2(rp * 0.707 + 3.0, -rp * 0.707 - 3.0), Align2::LEFT_BOTTOM, distance(r), theme::ui(11.0), theme::c().tx3);
    }
    p.text(pos2(center.x, rect.top() + 4.0), Align2::CENTER_TOP, "N", theme::semibold(11.0), theme::c().tx2);
    // the track, older parts fainter
    let color = m.color.unwrap_or(theme::c().blue);
    let n = m.track.len();
    for (i, w) in m.track.windows(2).enumerate() {
        let a = 0.25 + 0.6 * (i as f32 / n.max(1) as f32);
        p.line_segment([at(w[0].0, w[0].1), at(w[1].0, w[1].1)], Stroke::new(1.5, color.gamma_multiply(a)));
    }
    if let Some(acc) = m.accuracy.filter(|a| *a > 0.0) {
        let r = (acc * px) as f32;
        p.circle(center, r, theme::c().blue.gamma_multiply(0.10), Stroke::new(1.0, theme::c().blue.gamma_multiply(0.45)));
    }
    let mark = theme::c().stop_shape;
    match m.heading {
        Some(h) => {
            // an arrow pointing where it moves
            let (s, c) = (h.to_radians().sin() as f32, h.to_radians().cos() as f32);
            let dir = vec2(s, -c);
            let side = vec2(c, s);
            let tip = center + dir * 13.0;
            let pts = [tip, center - dir * 7.0 + side * 7.0, center - dir * 3.0, center - dir * 7.0 - side * 7.0];
            p.add(egui::Shape::convex_polygon(vec![pts[0], pts[1], pts[2]], mark, Stroke::NONE));
            p.add(egui::Shape::convex_polygon(vec![pts[0], pts[2], pts[3]], mark, Stroke::NONE));
        }
        None => {
            p.circle_filled(center, 6.0, mark);
            p.circle_stroke(center, 9.5, Stroke::new(1.5, mark.gamma_multiply(0.6)));
        }
    }
    p.text(rect.left_top() + vec2(8.0, 6.0), Align2::LEFT_TOP, lat_lon_text(m.lat, m.lon), theme::mono(11.0), theme::c().tx);
    // where the mouse is, and how far from the point
    if let Some(h) = resp.hover_pos() {
        let (dx, dy) = (((h.x - center.x) as f64) / px, ((center.y - h.y) as f64) / px);
        let (lat, lon) = (m.lat + dy / M_PER_DEG_LAT, m.lon + dx / kx);
        let text = format!("{}  ({})", lat_lon_text(lat, lon), distance(dx.hypot(dy)));
        p.text(rect.left_bottom() + vec2(8.0, -6.0), Align2::LEFT_BOTTOM, text, theme::ui(11.0), theme::c().tx2);
    }
}

fn xy_widget(ui: &mut Ui, title: &str, points: &[(f64, f64)], opts: &PlotOpts, color: Color32) {
    caption(ui, title);
    let (rect, _, a) = axes(ui, points.iter().copied(), opts);
    let p = ui.painter_at(rect);
    if let Some(a) = &a {
        let pts: Vec<egui::Pos2> = points.iter().map(|q| a.at(q.0, q.1)).collect();
        if pts.len() > 1 {
            p.add(egui::Shape::line(pts.clone(), Stroke::new(1.0, color.gamma_multiply(0.5))));
        }
        for q in &pts {
            p.circle_filled(*q, 2.5, color);
        }
        p.text(pos2(a.plot.left(), rect.bottom() - 2.0), Align2::LEFT_BOTTOM, short(a.x.0), theme::ui(11.0), theme::c().tx3);
        p.text(pos2(a.plot.right(), rect.bottom() - 2.0), Align2::RIGHT_BOTTOM, short(a.x.1), theme::ui(11.0), theme::c().tx3);
    }
}
