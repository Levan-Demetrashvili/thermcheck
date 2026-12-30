//! Main window (egui): Check-up, Live view, History and Settings, plus the
//! system-tray icon and the single-instance "show yourself" listener.

use std::cell::RefCell;
use std::net::TcpListener;
use std::sync::atomic::{AtomicIsize, AtomicU8, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::TimeZone;
use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Frame,
    Layout, Margin, RichText, Sense, Shape, Stroke, TextureHandle, Theme, Ui,
};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::engine::{self, Cmd, Shared, SharedRef};
use crate::names::friendly;
use crate::rules::{self, Finding, Fix, OK, RED, YELLOW};
use crate::sampler::{now_secs, SortBy};
use crate::storage::{self, data_dir};
use crate::tune::{self, Profile};
use crate::tune_win::{Report, State as TuneState, Tuner};
use crate::{fixes, icon, win};

pub const APP_NAME: &str = "ThermCheck";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

thread_local! {
    static TRAY: RefCell<Option<TrayIcon>> = const { RefCell::new(None) };
}

// ---------------------------------------------------------------- palette
#[derive(Clone, Copy)]
struct Pal {
    bg: Color32,
    surface: Color32,
    surface2: Color32,
    border: Color32,
    text: Color32,
    muted: Color32,
    accent: Color32,
    on_accent: Color32,
    sev: [Color32; 4],
    tint: [Color32; 4],
    cpu: Color32,
    ram: Color32,
    dgpu: Color32,
}

fn hex(h: u32) -> Color32 {
    Color32::from_rgb((h >> 16) as u8, (h >> 8) as u8, h as u8)
}

fn pal(dark: bool) -> Pal {
    if dark {
        Pal {
            bg: hex(0x16181c),
            surface: hex(0x1f2227),
            surface2: hex(0x272b31),
            border: hex(0x30353c),
            text: hex(0xeceef1),
            muted: hex(0x9aa3ad),
            accent: hex(0x2cc4ad),
            on_accent: hex(0x0b1a17),
            sev: [hex(0x3ccf7f), hex(0x5ea8ff), hex(0xf5b23d), hex(0xff6b6f)],
            tint: [hex(0x1d3326), hex(0x1f2a3a), hex(0x3a3020), hex(0x3a2224)],
            cpu: hex(0x2cc4ad),
            ram: hex(0xa38bff),
            dgpu: hex(0xff8a57),
        }
    } else {
        Pal {
            bg: hex(0xf4f6f8),
            surface: hex(0xffffff),
            surface2: hex(0xeef1f4),
            border: hex(0xdfe3e8),
            text: hex(0x15181c),
            muted: hex(0x5d6670),
            accent: hex(0x0f9483),
            on_accent: Color32::WHITE,
            sev: [hex(0x1f9d55), hex(0x2f7fd8), hex(0xc98000), hex(0xd93b40)],
            tint: [hex(0xe7f6ee), hex(0xeaf2fd), hex(0xfdf4e3), hex(0xfdecec)],
            cpu: hex(0x0f9483),
            ram: hex(0x7a5af5),
            dgpu: hex(0xe0602b),
        }
    }
}

const SEV_WORD: [&str; 4] = ["All good", "Tip", "Worth a look", "Needs attention"];

fn bold(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).family(FontFamily::Name("bold".into())).size(size)
}

fn txt(text: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(text).size(size).color(color)
}

fn card(p: &Pal) -> Frame {
    Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(16))
}

fn sev_for(v: f32, warn: f32, bad: f32) -> u8 {
    if v >= bad {
        RED
    } else if v >= warn {
        YELLOW
    } else {
        OK
    }
}

fn fmt_time(t: f64, fmt: &str) -> String {
    chrono::Local.timestamp_opt(t as i64, 0).single().map(|d| d.format(fmt).to_string()).unwrap_or_default()
}

// ---------------------------------------------------------------- widgets
fn primary_button(ui: &mut Ui, p: &Pal, label: &str, enabled: bool, min: egui::Vec2, size: f32) -> egui::Response {
    ui.add_enabled(
        enabled,
        egui::Button::new(bold(label, size).color(p.on_accent))
            .fill(p.accent)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(10))
            .min_size(min),
    )
}

fn secondary_button(ui: &mut Ui, p: &Pal, label: &str, color: Color32) -> egui::Response {
    ui.add(
        egui::Button::new(txt(label, 15.0, color))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0_f32, p.border))
            .corner_radius(CornerRadius::same(8))
            .min_size(vec2(0.0, 32.0)),
    )
}

fn toggle(ui: &mut Ui, p: &Pal, on: &mut bool) -> egui::Response {
    let size = vec2(44.0, 24.0);
    let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let t = ui.ctx().animate_bool(resp.id, *on);
    let r = rect.height() / 2.0;
    let bg = if *on { p.accent } else { p.border };
    ui.painter().rect_filled(rect, CornerRadius::same(12), bg);
    let x = egui::lerp((rect.left() + r)..=(rect.right() - r), t);
    ui.painter().circle_filled(pos2(x, rect.center().y), r * 0.72, Color32::WHITE);
    resp
}

fn progress(ui: &mut Ui, p: &Pal, fraction: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(3), p.surface2);
    let mut fill = rect;
    fill.set_width(rect.width() * fraction.clamp(0.0, 1.0));
    if fill.width() > 0.5 {
        ui.painter().rect_filled(fill, CornerRadius::same(3), color);
    }
}

fn legend(ui: &mut Ui, p: &Pal) {
    for (c, label) in [(p.dgpu, "Gaming GPU"), (p.ram, "Memory"), (p.cpu, "Processor")] {
        ui.label(txt(label, 14.0, p.muted));
        ui.label(txt("●", 15.0, c));
        ui.add_space(8.0);
    }
}

/// Multi-series line chart on a 0-100 % scale.
fn line_chart(
    ui: &mut Ui,
    p: &Pal,
    series: &[(Color32, Vec<(f64, f32)>)],
    x_range: (f64, f64),
    height: f32,
    time_axis: bool,
) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let painter = ui.painter_at(rect);
    let (left, right, top, bottom) = (48.0, 8.0, 10.0, if time_axis { 28.0 } else { 8.0 });
    let plot = egui::Rect::from_min_max(
        pos2(rect.left() + left, rect.top() + top),
        pos2(rect.right() - right, rect.bottom() - bottom),
    );
    let font = FontId::proportional(13.0);
    for i in 0..5 {
        let y = plot.top() + plot.height() * i as f32 / 4.0;
        painter.line_segment([pos2(plot.left(), y), pos2(plot.right(), y)], Stroke::new(1.0_f32, p.border));
        painter.text(
            pos2(plot.left() - 6.0, y),
            Align2::RIGHT_CENTER,
            format!("{}%", 100 - i * 25),
            font.clone(),
            p.muted,
        );
    }
    let (x0, x1) = x_range;
    let span = (x1 - x0).max(1.0);
    if time_axis {
        let fmt = if span <= 2.0 * 86400.0 { "%H:%M" } else { "%a %d" };
        for i in 0..5 {
            let t = x0 + span * i as f64 / 4.0;
            let x = plot.left() + plot.width() * i as f32 / 4.0;
            let align = match i {
                0 => Align2::LEFT_TOP,
                4 => Align2::RIGHT_TOP,
                _ => Align2::CENTER_TOP,
            };
            painter.text(pos2(x, plot.bottom() + 6.0), align, fmt_time(t, fmt), font.clone(), p.muted);
        }
    }
    if series.iter().all(|(_, pts)| pts.len() < 2) {
        painter.text(plot.center(), Align2::CENTER_CENTER, "No data yet", FontId::proportional(14.0), p.muted);
        return;
    }
    for (color, pts) in series {
        let mut line: Vec<egui::Pos2> = vec![];
        let mut prev: Option<f64> = None;
        for &(t, v) in pts {
            if t < x0 {
                continue;
            }
            // break the line across gaps (laptop asleep / app closed)
            if time_axis && prev.is_some_and(|pt| t - pt > 600.0) && line.len() >= 2 {
                painter.add(Shape::line(std::mem::take(&mut line), Stroke::new(2.0_f32, *color)));
            }
            let x = plot.left() + plot.width() * ((t - x0) / span) as f32;
            let y = plot.bottom() - plot.height() * (v.clamp(0.0, 100.0) / 100.0);
            line.push(pos2(x, y));
            prev = Some(t);
        }
        if line.len() >= 2 {
            painter.add(Shape::line(line, Stroke::new(2.0_f32, *color)));
        }
    }
}

// ---------------------------------------------------------------- app
#[derive(Clone, Copy, PartialEq)]
enum Page {
    Checkup,
    Live,
    Tuning,
    History,
    Settings,
}

const PAGE_CHECKUP: u8 = 1;

pub struct App {
    ctx: egui::Context,
    shared: SharedRef,
    tx: Sender<Cmd>,
    hwnd: Arc<AtomicIsize>,
    /// Page requested from the tray / another thread (0 = none)
    page_request: Arc<AtomicU8>,
    page: Page,
    icon_tex: TextureHandle,
    confirm: Option<Fix>,
    confirm_clear: bool,
    tuner: Tuner,
    confirm_tune: Option<Profile>,
    toast: Arc<Mutex<Option<(String, Instant)>>>,
    /// Becomes a toast once the window is on screen (we may start in the tray)
    pending_toast: RefCell<Option<String>>,
    hist_range: usize,
    start_hidden: bool,
    frame_no: u64,
    told_about_tray: bool,
    autostart: bool,
    last_tooltip: Instant,
    /// Live view: what the app list is sorted by
    live_sort: SortBy,
    /// Live view: per-app numbers smoothed over a few samples, so rows don't jump
    smooth: Smoothing,
}

/// Exponentially smoothed per-app usage for the Live view list.
#[derive(Default)]
struct Smoothing {
    time: f64,
    apps: std::collections::HashMap<String, SmoothApp>,
}

#[derive(Clone, Default)]
struct SmoothApp {
    cpu: f32,
    ram_mb: f32,
    gpu: f32,
    dgpu: f32,
    disk_mbps: f32,
}

impl Smoothing {
    const ALPHA: f32 = 0.35;

    fn update(&mut self, s: &crate::sampler::Snapshot) {
        if s.time == self.time {
            return;
        }
        let first = self.time == 0.0;
        self.time = s.time;
        let a = if first { 1.0 } else { Self::ALPHA };
        let mix = |old: f32, new: f32| old + (new - old) * a;
        for (name, e) in self.apps.iter_mut() {
            if !s.apps.contains_key(name) {
                *e = SmoothApp {
                    cpu: mix(e.cpu, 0.0),
                    ram_mb: 0.0,
                    gpu: mix(e.gpu, 0.0),
                    dgpu: mix(e.dgpu, 0.0),
                    disk_mbps: mix(e.disk_mbps, 0.0),
                };
            }
        }
        for (name, app) in &s.apps {
            let e =
                self.apps.entry(name.clone()).or_insert_with(|| SmoothApp { ram_mb: app.ram_mb, ..Default::default() });
            e.cpu = mix(e.cpu, app.cpu);
            e.ram_mb = mix(e.ram_mb, app.ram_mb);
            e.gpu = mix(e.gpu, app.gpu);
            e.dgpu = mix(e.dgpu, app.dgpu);
            e.disk_mbps = mix(e.disk_mbps, app.disk_mbps);
        }
        // forget apps that closed and have faded out
        self.apps.retain(|name, e| s.apps.contains_key(name) || e.cpu > 0.05 || e.gpu > 0.05);
    }
}

fn setup_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let dir = std::path::Path::new(&std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into())).join("Fonts");
    let regular = std::fs::read(dir.join("segoeui.ttf")).ok();
    let semibold = std::fs::read(dir.join("seguisb.ttf")).or_else(|_| std::fs::read(dir.join("segoeuib.ttf"))).ok();
    let fallbacks = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    if let Some(r) = regular {
        fonts.font_data.insert("segoe".into(), Arc::new(FontData::from_owned(r)));
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "segoe".into());
    }
    let mut bold_family = fallbacks;
    if let Some(b) = semibold {
        fonts.font_data.insert("segoe_bold".into(), Arc::new(FontData::from_owned(b)));
        bold_family.insert(0, "segoe_bold".into());
    }
    fonts.families.insert(FontFamily::Name("bold".into()), bold_family);
    ctx.set_fonts(fonts);
}

fn setup_style(ctx: &egui::Context) {
    for theme in [Theme::Dark, Theme::Light] {
        let p = pal(theme == Theme::Dark);
        ctx.style_mut_of(theme, |s| {
            s.visuals.panel_fill = p.bg;
            s.visuals.window_fill = p.surface;
            s.visuals.window_stroke = Stroke::new(1.0_f32, p.border);
            s.visuals.override_text_color = Some(p.text);
            s.visuals.selection.bg_fill = p.accent;
            s.visuals.widgets.inactive.weak_bg_fill = p.surface2;
            s.visuals.widgets.inactive.bg_fill = p.surface2;
            s.visuals.widgets.hovered.weak_bg_fill = p.border;
            s.visuals.widgets.active.weak_bg_fill = p.border;
            s.visuals.extreme_bg_color = p.surface2;
            s.interaction.selectable_labels = false;
            s.spacing.item_spacing = vec2(8.0, 6.0);
            s.spacing.button_padding = vec2(12.0, 6.0);
            s.text_styles.insert(egui::TextStyle::Body, FontId::proportional(16.0));
            s.text_styles.insert(egui::TextStyle::Button, FontId::proportional(16.0));
        });
    }
}

fn apply_theme(ctx: &egui::Context, appearance: &str) {
    ctx.set_theme(match appearance {
        "light" => egui::ThemePreference::Light,
        "dark" => egui::ThemePreference::Dark,
        _ => egui::ThemePreference::System,
    });
}

/// Show the main window from any thread and tell the engine.
fn reveal(hwnd: &AtomicIsize, tx: &Sender<Cmd>, ctx: &egui::Context) {
    win::show_window(hwnd.load(Ordering::Relaxed));
    let _ = tx.send(Cmd::Visible(true));
    ctx.request_repaint();
}

/// The trial ended normally: forget the "crashed during a trial" marker.
fn end_gpu_trial(sh: &mut Shared) {
    if sh.settings.gpu_trial.take().is_some() {
        sh.settings.save();
    }
}

/// Tuning ended. Called from the tuner's thread, because no frames are drawn
/// while the window is hidden in the tray.
fn record_tuning_end(shared: &SharedRef, r: &Report, settings: &std::path::Path) {
    crate::engine::lock(shared).settings.end_gpu_tuning(r.block.map(Profile::id), settings);
}

fn request_check(shared: &SharedRef, tx: &Sender<Cmd>) {
    let mut sh = crate::engine::lock(shared);
    if !sh.checking {
        sh.checking = true;
        let _ = tx.send(Cmd::Check);
    }
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        listener: Option<TcpListener>,
        start_hidden: bool,
        start_page: &str,
    ) -> Self {
        let ctx = cc.egui_ctx.clone();
        setup_fonts(&ctx);
        setup_style(&ctx);
        let shared = engine::new_shared();
        apply_theme(&ctx, &crate::engine::lock(&shared).settings.appearance);

        let repaint_ctx = ctx.clone();
        let tx = engine::spawn(shared.clone(), move || repaint_ctx.request_repaint());

        let hwnd = {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            let h = match cc.window_handle().map(|h| h.as_raw()) {
                Ok(RawWindowHandle::Win32(w)) => w.hwnd.get(),
                _ => win::find_window(APP_NAME),
            };
            Arc::new(AtomicIsize::new(h))
        };
        let page_request = Arc::new(AtomicU8::new(0));

        let icon_tex = ctx.load_texture(
            "app-icon",
            egui::ColorImage::from_rgba_unmultiplied([64, 64], &icon::rgba(64)),
            egui::TextureOptions::LINEAR,
        );

        Self::create_tray(&ctx, &shared, &tx, &hwnd, &page_request);
        if let Some(listener) = listener {
            Self::start_listener(listener, &ctx, &tx, &hwnd);
        }

        if !start_hidden {
            request_check(&shared, &tx);
        }
        let pending_toast = {
            let mut sh = crate::engine::lock(&shared);
            sh.settings.block_crashed_gpu_trial().then(|| {
                sh.settings.save();
                "Your computer or ThermCheck stopped while trying a graphics card option, so that option is now off."
                    .to_string()
            })
        };
        App {
            ctx,
            shared,
            tx,
            hwnd,
            page_request,
            page: match start_page {
                "live" => Page::Live,
                "tuning" => Page::Tuning,
                "history" => Page::History,
                "settings" => Page::Settings,
                _ => Page::Checkup,
            },
            icon_tex,
            confirm: None,
            confirm_clear: false,
            tuner: Tuner::default(),
            confirm_tune: None,
            toast: Arc::default(),
            pending_toast: RefCell::new(pending_toast),
            hist_range: 1,
            start_hidden,
            frame_no: 0,
            told_about_tray: false,
            autostart: storage::get_autostart(),
            last_tooltip: Instant::now(),
            live_sort: SortBy::Cpu,
            smooth: Smoothing::default(),
        }
    }

    fn create_tray(
        ctx: &egui::Context,
        shared: &SharedRef,
        tx: &Sender<Cmd>,
        hwnd: &Arc<AtomicIsize>,
        page_req: &Arc<AtomicU8>,
    ) {
        let open = MenuItem::new("Open ThermCheck", true, None);
        let check = MenuItem::new("Check my computer now", true, None);
        let quit = MenuItem::new("Quit", true, None);
        let menu = Menu::new();
        let _ = menu.append_items(&[&open, &check, &PredefinedMenuItem::separator(), &quit]);
        let (open_id, check_id, quit_id) = (open.id().clone(), check.id().clone(), quit.id().clone());

        let Ok(icon) = tray_icon::Icon::from_rgba(icon::rgba(32), 32, 32) else { return };
        let tray = TrayIconBuilder::new()
            .with_icon(icon)
            .with_tooltip(APP_NAME)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build();
        let Ok(tray) = tray else { return };
        TRAY.with(|t| *t.borrow_mut() = Some(tray));

        {
            let (ctx, tx, hwnd) = (ctx.clone(), tx.clone(), hwnd.clone());
            TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
                let show = matches!(
                    e,
                    TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. }
                        | TrayIconEvent::DoubleClick { .. }
                );
                if show {
                    reveal(&hwnd, &tx, &ctx);
                }
            }));
        }
        let (ctx, tx, hwnd, shared, page_req) =
            (ctx.clone(), tx.clone(), hwnd.clone(), shared.clone(), page_req.clone());
        MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
            if e.id == open_id {
                reveal(&hwnd, &tx, &ctx);
            } else if e.id == check_id {
                page_req.store(PAGE_CHECKUP, Ordering::Relaxed);
                request_check(&shared, &tx);
                reveal(&hwnd, &tx, &ctx);
            } else if e.id == quit_id {
                let _ = tx.send(Cmd::Stop);
                end_gpu_trial(&mut crate::engine::lock(&shared)); // the guard undoes it when we exit
                TRAY.with(|t| t.borrow_mut().take()); // removes the icon right away
                std::process::exit(0);
            }
        }));
    }

    /// A second launch connects here and asks us to show the window.
    fn start_listener(listener: TcpListener, ctx: &egui::Context, tx: &Sender<Cmd>, hwnd: &Arc<AtomicIsize>) {
        let (ctx, tx, hwnd) = (ctx.clone(), tx.clone(), hwnd.clone());
        std::thread::spawn(move || {
            use std::io::Read;
            for mut conn in listener.incoming().flatten() {
                let mut buf = [0u8; 8];
                if conn.read(&mut buf).is_ok_and(|n| &buf[..n] == b"show") {
                    reveal(&hwnd, &tx, &ctx);
                }
            }
        });
    }

    /// False while starting hidden: the first two frames are drawn before the window goes away.
    fn on_screen(&self) -> bool {
        !self.start_hidden || (self.frame_no > 2 && win::window_visible(self.hwnd.load(Ordering::Relaxed)))
    }

    /// Result of the last fix, shown for 7 seconds.
    fn show_toast(&self, ui: &mut Ui, p: &Pal) {
        if self.on_screen() {
            if let Some(msg) = self.pending_toast.take() {
                self.set_toast(msg);
            }
        }
        let Some((msg, at)) = crate::engine::lock(&self.toast).clone() else { return };
        if at.elapsed() >= Duration::from_secs(7) {
            return;
        }
        ui.add_space(12.0);
        Frame::new().fill(p.tint[0]).corner_radius(CornerRadius::same(8)).inner_margin(Margin::symmetric(14, 9)).show(
            ui,
            |ui| {
                ui.set_width(ui.available_width());
                ui.label(txt(msg, 15.0, p.sev[0]));
            },
        );
        ui.ctx().request_repaint_after(Duration::from_millis(500));
    }

    fn set_toast(&self, msg: String) {
        *crate::engine::lock(&self.toast) = Some((msg, Instant::now()));
    }

    fn run_fix(&self, fix: Fix) {
        self.set_toast("Working on it…".into());
        let (toast, shared, tx, ctx) = (self.toast.clone(), self.shared.clone(), self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let msg = fixes::run(&fix.action);
            *crate::engine::lock(&toast) = Some((msg, Instant::now()));
            ctx.request_repaint();
            std::thread::sleep(Duration::from_millis(2500));
            request_check(&shared, &tx);
        });
    }

    fn hide_to_tray(&mut self) {
        win::hide_window(self.hwnd.load(Ordering::Relaxed));
        let _ = self.tx.send(Cmd::Visible(false));
        if !self.told_about_tray {
            self.told_about_tray = true;
            std::thread::spawn(|| {
                let _ = notify_rust::Notification::new()
                    .appname(APP_NAME)
                    .summary("ThermCheck is still running")
                    .body("It keeps watching in the background. Right-click the tray icon to quit.")
                    .show();
            });
        }
    }

    // ------------------------------------------------------------ sidebar
    fn sidebar(&mut self, ui: &mut Ui, p: &Pal, sh: &Shared) {
        ui.add_space(22.0);
        ui.horizontal(|ui| {
            ui.add_space(6.0);
            ui.add(egui::Image::new(&self.icon_tex).fit_to_exact_size(vec2(30.0, 30.0)));
            ui.add_space(4.0);
            ui.label(bold(APP_NAME, 19.0).color(p.text));
        });
        ui.add_space(24.0);
        for (page, label) in [
            (Page::Checkup, "Check-up"),
            (Page::Live, "Live view"),
            (Page::Tuning, "GPU Tuning"),
            (Page::History, "History"),
            (Page::Settings, "Settings"),
        ] {
            let selected = self.page == page;
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
            if selected || resp.hovered() {
                ui.painter().rect_filled(rect, CornerRadius::same(8), p.surface2);
            }
            let font =
                if selected { FontId::new(16.0, FontFamily::Name("bold".into())) } else { FontId::proportional(16.0) };
            ui.painter().text(pos2(rect.left() + 12.0, rect.center().y), Align2::LEFT_CENTER, label, font, p.text);
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                self.page = page;
            }
            ui.add_space(2.0);
        }
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            ui.add_space(14.0);
            let (t, c) = if sh.settings.monitor {
                (format!("● Watching in the background\n   every {} min", sh.settings.check_minutes), p.accent)
            } else {
                ("○ Background watching is off".to_string(), p.muted)
            };
            ui.label(txt(t, 14.0, c));
        });
    }

    fn header(ui: &mut Ui, p: &Pal, title: &str, sub: &str) {
        ui.add_space(6.0);
        ui.label(bold(title, 28.0).color(p.text));
        ui.label(txt(sub, 15.0, p.muted));
        ui.add_space(16.0);
    }

    // ------------------------------------------------------------ check-up
    fn page_checkup(&mut self, ui: &mut Ui, p: &Pal, sh: &mut Shared) {
        Self::header(ui, p, "Check-up", "Finds out why your computer is slow, hot or loud, and how to fix it.");
        let (sev, head, sub) = if sh.checking {
            (
                None,
                "Checking your computer…".to_string(),
                "Looking at apps, memory, graphics, heat, disk and battery.".to_string(),
            )
        } else if let Some(c) = &sh.check {
            let (s, h, sub) = rules::verdict(&c.findings);
            (Some(s), h, format!("{sub}\nChecked at {}", c.at.format("%H:%M:%S")))
        } else {
            (None, "Ready when you are".into(), "Click the button to check what your computer is doing.".into())
        };
        let mut clicked = false;
        card(p).inner_margin(Margin::symmetric(20, 20)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
                let dot = match sev {
                    Some(s) => p.sev[s as usize],
                    None if sh.checking => p.accent,
                    None => p.muted,
                };
                ui.painter().circle_filled(r.center(), 9.0, dot);
                ui.add_space(8.0);
                ui.vertical(|ui| {
                    ui.set_max_width((ui.available_width() - 230.0).max(200.0));
                    ui.label(bold(&head, 22.0).color(p.text));
                    ui.add(egui::Label::new(txt(&sub, 15.0, p.muted)).wrap());
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let label = if sh.checking {
                        "Checking…"
                    } else if sh.check.is_some() {
                        "Check again"
                    } else {
                        "Check my computer"
                    };
                    clicked = primary_button(ui, p, label, !sh.checking, vec2(190.0, 44.0), 17.0).clicked();
                });
            });
        });
        if clicked && !sh.checking {
            sh.checking = true;
            let _ = self.tx.send(Cmd::Check);
        }

        self.show_toast(ui, p);

        let Some(c) = &sh.check else { return };
        ui.add_space(14.0);
        let s = &c.snap;
        let mut chips = vec![format!("Processor {:.0}%", s.cpu_total), format!("Memory {:.0}%", s.ram_percent)];
        if s.dgpu_name.is_some() {
            chips.push(if s.dgpu_awake {
                format!("Gaming GPU {:.0}%", s.dgpu_util.unwrap_or(0.0))
            } else {
                "Gaming GPU asleep".into()
            });
        }
        if let Some(b) = s.battery_pct {
            chips.push(format!("Battery {b:.0}% {}", if s.on_battery { "on battery" } else { "plugged in" }));
        }
        chips.push(format!("Power mode: {}", win::power_mode_name(s.power_mode.as_deref())));
        ui.horizontal_wrapped(|ui| {
            for chip in chips {
                // a button that does nothing: unlike a frame, it moves to the next line when it doesn't fit
                ui.add(
                    egui::Button::new(txt(chip, 14.0, p.muted))
                        .fill(p.surface2)
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(8))
                        .wrap_mode(egui::TextWrapMode::Extend)
                        .sense(Sense::hover()),
                );
            }
        });
        ui.add_space(10.0);
        if c.findings.is_empty() {
            ui.add_space(10.0);
            ui.label(txt(
                "Your computer is healthy right now.\nIf it feels slow later, click Check again while it's happening.",
                16.0,
                p.muted,
            ));
            return;
        }
        let mut chosen: Option<Fix> = None;
        for f in &c.findings {
            if let Some(fix) = finding_card(ui, p, f) {
                chosen = Some(fix);
            }
            ui.add_space(10.0);
        }
        if let Some(fix) = chosen {
            if fix.confirm.is_some() {
                self.confirm = Some(fix);
            } else {
                self.run_fix(fix);
            }
        }
    }

    // ------------------------------------------------------------ live
    fn page_live(&mut self, ui: &mut Ui, p: &Pal, sh: &Shared) {
        Self::header(ui, p, "Live view", "What your computer is doing right now, updated every 2 seconds.");
        self.show_toast(ui, p);
        ui.add_space(4.0);
        let Some(s) = &sh.latest else {
            ui.label(txt("Collecting the first numbers…", 16.0, p.muted));
            return;
        };
        ui.columns(4, |cols| {
            let perf = s.cpu_perf.map(|v| format!(" · {v:.0}% speed")).unwrap_or_default();
            tile(
                &mut cols[0],
                p,
                "Processor",
                &format!("{:.0}%", s.cpu_total),
                Some(s.cpu_total / 100.0),
                &format!("{} threads{perf}", s.cpu_threads),
                sev_for(s.cpu_total, 70.0, 90.0),
            );
            tile(
                &mut cols[1],
                p,
                "Memory",
                &format!("{:.0}%", s.ram_percent),
                Some(s.ram_percent / 100.0),
                &format!("{:.1} of {:.0} GB used", s.ram_used_gb, s.ram_total_gb),
                sev_for(s.ram_percent, 80.0, 90.0),
            );
            match (&s.dgpu_name, s.dgpu_awake) {
                (Some(name), true) => {
                    let short = name.replace("NVIDIA GeForce ", "").replace(" Laptop GPU", "");
                    let temp = s.dgpu_temp.map(|t| format!(" · {t:.0}°C")).unwrap_or_default();
                    let u = s.dgpu_util.unwrap_or(0.0);
                    tile(
                        &mut cols[2],
                        p,
                        "Graphics",
                        &format!("{u:.0}%"),
                        Some(u / 100.0),
                        &format!("{short}{temp}"),
                        if s.on_battery && u > 15.0 { YELLOW } else { OK },
                    );
                }
                (Some(_), false) => {
                    let ig = s.igpu_util.map(|v| format!("\nIntegrated GPU {v:.0}%")).unwrap_or_default();
                    tile(&mut cols[2], p, "Graphics", "Asleep", Some(0.0), &format!("Gaming GPU saving power{ig}"), OK);
                }
                _ => {
                    let u = s.igpu_util.unwrap_or(0.0);
                    tile(
                        &mut cols[2],
                        p,
                        "Graphics",
                        &format!("{u:.0}%"),
                        Some(u / 100.0),
                        s.igpu_name.as_deref().unwrap_or(""),
                        OK,
                    );
                }
            }
            let mode = win::power_mode_name(s.power_mode.as_deref());
            match s.battery_pct {
                Some(b) if s.on_battery => {
                    let drain = s.drain_w.map(|w| format!("{w:.0} W drain")).unwrap_or_else(|| "On battery".into());
                    let left = s.battery_mins_left.map(|m| format!(" · {:.1} h left", m / 60.0)).unwrap_or_default();
                    tile(
                        &mut cols[3],
                        p,
                        "Power",
                        &format!("{b:.0}%"),
                        Some(b / 100.0),
                        &format!("{drain}{left}\n{mode}"),
                        if b <= 15.0 { RED } else { OK },
                    );
                }
                Some(b) => tile(
                    &mut cols[3],
                    p,
                    "Power",
                    &format!("{b:.0}%"),
                    Some(b / 100.0),
                    &format!("Plugged in\n{mode}"),
                    OK,
                ),
                None => tile(&mut cols[3], p, "Power", "Plugged in", None, mode, OK),
            }
        });
        ui.add_space(14.0);
        card(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(bold("Last 5 minutes", 16.0).color(p.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| legend(ui, p));
            });
            let pts: Vec<_> = sh.live.iter().copied().collect();
            let series = [
                (p.cpu, pts.iter().map(|x| (x.0, x.1)).collect()),
                (p.ram, pts.iter().map(|x| (x.0, x.2)).collect()),
                (p.dgpu, pts.iter().map(|x| (x.0, x.3)).collect()),
            ];
            line_chart(ui, p, &series, (s.time - 300.0, s.time), 170.0, false);
        });
        ui.add_space(14.0);
        self.smooth.update(s);
        let mut close: Option<Fix> = None;
        card(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(bold("What's using your computer", 16.0).color(p.text));
                    let hint = match self.live_sort {
                        SortBy::Ram => "Apps holding the most memory",
                        SortBy::Gpu => "Apps using the graphics card",
                        _ => "Apps working the processor hardest",
                    };
                    ui.label(txt(hint, 14.0, p.muted));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    for (sort, label) in
                        [(SortBy::Gpu, "Graphics"), (SortBy::Ram, "Memory"), (SortBy::Cpu, "Processor")]
                    {
                        let sel = self.live_sort == sort;
                        let b = egui::Button::new(txt(label, 14.0, if sel { p.on_accent } else { p.text }))
                            .fill(if sel { p.accent } else { p.surface2 })
                            .stroke(Stroke::NONE)
                            .corner_radius(CornerRadius::same(8))
                            .min_size(vec2(0.0, 28.0));
                        if ui.add(b).clicked() {
                            self.live_sort = sort;
                        }
                    }
                    ui.label(txt("Sort by", 14.0, p.muted));
                });
            });
            ui.add_space(8.0);

            let metric = |a: &SmoothApp| match self.live_sort {
                SortBy::Ram => a.ram_mb,
                SortBy::Gpu => a.gpu,
                _ => a.cpu,
            };
            // only apps that are actually doing something in the chosen metric
            let min = match self.live_sort {
                SortBy::Ram => 100.0,
                SortBy::Gpu => 0.5,
                _ => 0.3,
            };
            let mut rows: Vec<(&String, &SmoothApp)> = self
                .smooth
                .apps
                .iter()
                .filter(|(name, a)| !crate::names::is_idle(name) && metric(a) >= min && s.apps.contains_key(*name))
                .collect();
            rows.sort_by(|a, b| metric(b.1).total_cmp(&metric(a.1)).then_with(|| a.0.cmp(b.0)));
            rows.truncate(8);
            if rows.is_empty() {
                ui.add_space(6.0);
                ui.label(txt("Nothing is busy right now. 👍", 15.0, p.muted));
            }
            for (i, (exe, sm)) in rows.iter().enumerate() {
                let Some(app) = s.apps.get(*exe) else { continue };
                if i > 0 {
                    let y = ui.cursor().top() - 3.0;
                    let x = ui.max_rect().x_range();
                    ui.painter().hline(x, y, Stroke::new(1.0_f32, p.border));
                }
                if let Some(fix) = app_row(ui, p, self.live_sort, app, sm, s.ram_total_gb) {
                    close = Some(fix);
                }
                ui.add_space(6.0);
            }
            ui.add_space(2.0);
            ui.label(txt(
                "Numbers are averaged over a few seconds so the list stays calm. \
                 \"Part of Windows\" apps can't be closed from here.",
                13.5,
                p.muted,
            ));
        });
        if let Some(fix) = close {
            self.confirm = Some(fix);
        }
    }

    // ------------------------------------------------------------ history
    fn page_history(&mut self, ui: &mut Ui, p: &Pal, sh: &Shared) {
        Self::header(ui, p, "History", "What happened while you weren't looking. Saved once a minute.");
        const RANGES: [(&str, f64); 3] =
            [("Last 3 hours", 3.0 * 3600.0), ("Last 24 hours", 86400.0), ("Last 7 days", 7.0 * 86400.0)];
        ui.horizontal(|ui| {
            for (i, (label, _)) in RANGES.iter().enumerate() {
                let sel = self.hist_range == i;
                let b = egui::Button::new(txt(*label, 15.0, if sel { p.on_accent } else { p.text }))
                    .fill(if sel { p.accent } else { p.surface2 })
                    .stroke(Stroke::NONE)
                    .corner_radius(CornerRadius::same(8))
                    .min_size(vec2(0.0, 30.0));
                if ui.add(b).clicked() {
                    self.hist_range = i;
                }
            }
        });
        ui.add_space(14.0);
        let span = RANGES[self.hist_range].1;
        let now = now_secs();
        let samples: Vec<_> = sh.history.samples.iter().filter(|s| s.t >= now - span).collect();
        card(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let summary = if samples.is_empty() {
                    "No history yet. Leave ThermCheck running and check back later.".to_string()
                } else {
                    let avg = samples.iter().map(|s| s.cpu).sum::<f32>() / samples.len() as f32;
                    format!("Average processor use: {avg:.0}%")
                };
                ui.label(bold(summary, 16.0).color(p.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| legend(ui, p));
            });
            if !samples.is_empty() {
                // Ranked by total work over the whole period, ties by name: stable between redraws
                let busy = storage::busiest_apps(samples.iter().copied(), 3);
                let line = if busy.is_empty() {
                    "Nothing kept your computer busy in this period.".to_string()
                } else {
                    let parts: Vec<String> = busy
                        .iter()
                        .map(|b| {
                            let time = if b.minutes >= 60 {
                                format!("{:.1} h", b.minutes as f32 / 60.0)
                            } else {
                                format!("{} min", b.minutes)
                            };
                            format!("{} ({time}, ~{:.0}% processor)", b.name, b.avg_cpu)
                        })
                        .collect();
                    format!("Kept it busiest: {}", parts.join("  ·  "))
                };
                ui.add(egui::Label::new(txt(line, 14.0, p.muted)).wrap());
            }
            let series = [
                (p.cpu, samples.iter().map(|s| (s.t, s.cpu)).collect()),
                (p.ram, samples.iter().map(|s| (s.t, s.ram)).collect()),
                (p.dgpu, samples.iter().map(|s| (s.t, s.dgpu)).collect()),
            ];
            line_chart(ui, p, &series, (now - span, now), 200.0, true);
        });
        ui.add_space(16.0);
        ui.label(bold("Problems found", 18.0).color(p.text));
        ui.add_space(6.0);
        let events: Vec<_> =
            sh.history.events.iter().rev().filter(|e| e.t >= now - span && e.severity >= YELLOW).take(200).collect();
        if events.is_empty() {
            ui.label(txt("No problems recorded in this period. 👍", 15.0, p.muted));
        }
        for e in events {
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(vec2(96.0, 22.0), Layout::left_to_right(Align::Min), |ui| {
                    ui.label(txt(fmt_time(e.t, "%a %H:%M"), 14.0, p.muted));
                });
                ui.vertical(|ui| {
                    ui.add(
                        egui::Label::new(bold(format!("● {}", e.title), 15.0).color(p.sev[e.severity.min(3) as usize]))
                            .wrap(),
                    );
                    ui.add(egui::Label::new(txt(&e.why, 14.0, p.muted)).wrap());
                });
            });
            ui.add_space(8.0);
        }
    }

    // ------------------------------------------------------------ settings
    fn page_settings(&mut self, ui: &mut Ui, p: &Pal, sh: &mut Shared) {
        Self::header(ui, p, "Settings", &format!("Saved automatically to {}", data_dir().display()));
        let before = sh.settings.clone();
        let mut autostart = self.autostart;
        card(p).inner_margin(Margin::symmetric(20, 8)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let s = &mut sh.settings;
            setting_row(
                ui,
                p,
                "Watch in the background",
                "Checks your computer every few minutes and records problems in History.",
                |ui| {
                    toggle(ui, p, &mut s.monitor);
                },
            );
            setting_row(ui, p, "Check every", "How often the background check runs.", |ui| {
                combo(
                    ui,
                    "interval",
                    &mut s.check_minutes,
                    &[
                        (1, "1 min"),
                        (3, "3 min"),
                        (5, "5 min"),
                        (10, "10 min"),
                        (15, "15 min"),
                        (30, "30 min"),
                        (60, "1 hour"),
                    ],
                );
            });
            setting_row(
                ui,
                p,
                "Show notifications",
                "Pops up a Windows notification when a problem is found and the window is closed.",
                |ui| {
                    toggle(ui, p, &mut s.notify);
                },
            );
            setting_row(ui, p, "Notify me about", "", |ui| {
                combo(
                    ui,
                    "level",
                    &mut s.notify_level,
                    &[(3, "Only serious problems"), (2, "Serious and minor problems")],
                );
            });
            setting_row(ui, p, "Sensitivity", "Strict reports smaller problems; relaxed only big ones.", |ui| {
                combo(
                    ui,
                    "sens",
                    &mut s.sensitivity,
                    &[
                        ("relaxed".to_string(), "Relaxed"),
                        ("normal".to_string(), "Normal"),
                        ("strict".to_string(), "Strict"),
                    ],
                );
            });
            setting_row(
                ui,
                p,
                "Keep running when the window is closed",
                "Closing the window hides it to the system tray.",
                |ui| {
                    toggle(ui, p, &mut s.close_to_tray);
                },
            );
            setting_row(ui, p, "Start with Windows", "Starts quietly in the tray when you sign in.", |ui| {
                toggle(ui, p, &mut autostart);
            });
            setting_row(ui, p, "Appearance", "", |ui| {
                combo(
                    ui,
                    "theme",
                    &mut s.appearance,
                    &[
                        ("system".to_string(), "Match Windows"),
                        ("light".to_string(), "Light"),
                        ("dark".to_string(), "Dark"),
                    ],
                );
            });
            setting_row(ui, p, "Keep history for", "", |ui| {
                combo(ui, "keep", &mut s.keep_days, &[(3, "3 days"), (7, "7 days"), (14, "14 days"), (30, "30 days")]);
            });
            ui.add_space(10.0);
            if secondary_button(ui, p, "Clear history", p.sev[3]).clicked() {
                self.confirm_clear = true;
            }
            ui.add_space(10.0);
        });
        if sh.settings != before {
            if sh.settings.appearance != before.appearance {
                apply_theme(ui.ctx(), &sh.settings.appearance);
            }
            sh.settings.save();
        }
        if autostart != self.autostart {
            match storage::set_autostart(autostart) {
                Ok(()) => self.autostart = autostart,
                Err(e) => self.set_toast(format!("Couldn't change the startup setting: {e}")),
            }
        }
        ui.add_space(16.0);
        ui.label(txt(format!("{APP_NAME} {VERSION} · data in {}", data_dir().display()), 13.5, p.muted));
    }

    // ------------------------------------------------------------ GPU tuning
    /// Every frame: pick up what happened in the guard process.
    fn follow_tuning(&mut self, sh: &mut Shared) {
        if let Some(r) = self.tuner.take_report() {
            self.set_toast(r.message);
        }
        if matches!(self.tuner.state(), TuneState::Off | TuneState::On { .. }) {
            end_gpu_trial(sh);
        }
    }

    fn start_tuning(&self, profile: Profile, sh: &mut Shared, path: std::path::PathBuf) {
        // Saved before anything changes, so even a sudden power-off is noticed next time
        if let Err(e) = sh.settings.begin_gpu_trial(profile.id(), &path) {
            crate::log::error(&format!("tuning not started, couldn't save settings: {e}"));
            self.set_toast("ThermCheck couldn't save its settings, so nothing was changed. Please try again.".into());
            return;
        }
        let shared = self.shared.clone();
        let ctx = self.ctx.clone();
        let notify = sh.settings.notify;
        self.tuner.start(
            profile,
            move || ctx.request_repaint(),
            move |r| {
                record_tuning_end(&shared, r, &path);
                if r.failed && notify {
                    let _ = notify_rust::Notification::new()
                        .appname(APP_NAME)
                        .summary("Your graphics card settings changed")
                        .body(&r.message)
                        .show();
                }
            },
        );
    }

    fn page_tuning(&mut self, ui: &mut Ui, p: &Pal, sh: &mut Shared) {
        Self::header(ui, p, "GPU Tuning", "Make your graphics card cooler and quieter, or steadier in games.");
        self.show_toast(ui, p);
        ui.add_space(4.0);
        let state = self.tuner.state();
        let off = matches!(state, TuneState::Off);
        let gpu = sh.latest.as_ref().and_then(|s| s.dgpu_name.clone());
        let nvidia = gpu.as_deref().is_some_and(|n| n.to_uppercase().contains("NVIDIA"));
        if off && !nvidia {
            let why = match (&sh.latest, gpu) {
                (None, _) => "Looking for your graphics card…".to_string(),
                (_, Some(name)) => format!("This works with NVIDIA graphics cards only. Yours is: {name}."),
                _ => "This needs an NVIDIA graphics card, and your computer doesn't seem to have one.".to_string(),
            };
            ui.label(txt(why, 16.0, p.muted));
            return;
        }
        let on_battery = sh.latest.as_ref().is_some_and(|s| s.on_battery);

        card(p).inner_margin(Margin::symmetric(20, 16)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            match &state {
                TuneState::Off => {
                    ui.label(bold("Your graphics card is running normally", 19.0).color(p.text));
                    let sub = if on_battery {
                        "Plug in the charger to use the options below."
                    } else {
                        "Pick an option below and try it for one minute. If you don't choose to keep it, it undoes itself."
                    };
                    ui.add(egui::Label::new(txt(sub, 15.0, p.muted)).wrap());
                }
                TuneState::Busy(what) => {
                    ui.label(bold(*what, 19.0).color(p.text));
                }
                TuneState::Trial { profile, since } => {
                    let left = (tune::TRIAL_MS / 1000).saturating_sub(since.elapsed().as_secs());
                    ui.label(bold(format!("Trying {}: {left} seconds left", profile.name().to_lowercase()), 19.0).color(p.text));
                    let text = "Open a game or a video and see if everything looks right. If the screen flickers or \
                                freezes, just wait: it undoes itself.";
                    ui.add(egui::Label::new(txt(text, 15.0, p.muted)).wrap());
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if primary_button(ui, p, "Keep it", true, vec2(0.0, 32.0), 15.0).clicked() {
                            self.tuner.keep();
                        }
                        if secondary_button(ui, p, "Undo now", p.text).clicked() {
                            self.tuner.stop();
                        }
                    });
                    ui.ctx().request_repaint_after(Duration::from_millis(500));
                }
                TuneState::On { profile } => {
                    ui.label(bold(format!("{} is on", profile.name()), 19.0).color(p.sev[OK as usize]));
                    let text = "Keep ThermCheck running to keep this on. It turns itself off when you unplug the \
                                charger, or when your computer sleeps or restarts.";
                    ui.add(egui::Label::new(txt(text, 15.0, p.muted)).wrap());
                    ui.add_space(8.0);
                    if secondary_button(ui, p, "Turn off", p.text).clicked() {
                        self.tuner.stop();
                    }
                }
            }
            if let Some(s) = sh.latest.as_ref().filter(|s| s.dgpu_awake) {
                let temp = s.dgpu_temp.map(|t| format!("{t:.0}°C")).unwrap_or_else(|| "–".into());
                let watts = s.dgpu_power_w.map(|w| format!("using {w:.0} watts")).unwrap_or_else(|| "–".into());
                ui.add_space(6.0);
                let load = s.dgpu_util.unwrap_or(0.0);
                ui.label(txt(format!("Right now: {temp} · {watts} · {load:.0}% busy"), 15.0, p.text));
            }
        });

        for (title, undervolt) in [("Cooler and quieter (undervolt)", true), ("Steadier in games (overvolt)", false)] {
            ui.add_space(14.0);
            card(p).inner_margin(Margin::symmetric(20, 12)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(bold(title, 17.0).color(p.text));
                for profile in Profile::ALL.into_iter().filter(|x| x.is_undervolt() == undervolt) {
                    let blocked = tune::is_blocked(profile, &sh.settings.gpu_failed);
                    let about =
                        if blocked { "Turned off: it caused a problem on your computer." } else { profile.about() };
                    setting_row(ui, p, profile.level(), about, |ui| {
                        let enabled = off && !blocked && !on_battery;
                        ui.push_id(profile.id(), |ui| {
                            let button = primary_button(ui, p, "Try it", enabled, vec2(110.0, 32.0), 15.0);
                            if button.on_hover_text(profile.expert_note()).clicked() {
                                self.confirm_tune = Some(profile);
                            }
                        });
                    });
                }
            });
        }

        if off {
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                if secondary_button(ui, p, "Set back to normal", p.text)
                    .on_hover_text("Also undoes changes made by other apps")
                    .clicked()
                {
                    let ctx = self.ctx.clone();
                    self.tuner.reset(move || ctx.request_repaint());
                }
                if !sh.settings.gpu_failed.is_empty()
                    && secondary_button(ui, p, "Allow turned-off options again", p.text).clicked()
                {
                    sh.settings.gpu_failed.clear();
                    sh.settings.save();
                }
            });
        }
    }

    // ------------------------------------------------------------ dialogs
    fn dialogs(&mut self, ctx: &egui::Context, p: &Pal, sh: &mut Shared) {
        if let Some(profile) = self.confirm_tune {
            let mut decision: Option<bool> = None;
            let modal = egui::Modal::new(egui::Id::new("confirm-tune"))
                .frame(card(p).inner_margin(Margin::same(22)))
                .show(ctx, |ui| {
                    ui.set_width(460.0);
                    ui.label(
                        bold(format!("Try {} for one minute?", profile.name().to_lowercase()), 19.0).color(p.text),
                    );
                    ui.add_space(8.0);
                    let text =
                        "Save your work first. Every graphics card is a little different, so a game could close or, \
                                rarely, your computer could freeze. If that happens, restart it and everything is \
                                back to normal.\n\nWindows will ask for permission: click Yes. Changing how your \
                                graphics card runs may affect its warranty.";
                    ui.add(egui::Label::new(txt(text, 15.0, p.muted)).wrap());
                    if !profile.is_undervolt() {
                        let text = "This gives your graphics card some extra power, so it may run a little warmer. It \
                                    never goes above the limit set by the card's maker.";
                        ui.add_space(8.0);
                        ui.add(egui::Label::new(txt(text, 15.0, p.muted)).wrap());
                    }
                    ui.add_space(16.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if primary_button(ui, p, "Try it", true, vec2(0.0, 34.0), 15.0).clicked() {
                            decision = Some(true);
                        }
                        if secondary_button(ui, p, "Cancel", p.text).clicked() {
                            decision = Some(false);
                        }
                    });
                });
            if modal.should_close() && decision.is_none() {
                decision = Some(false);
            }
            if let Some(yes) = decision {
                self.confirm_tune = None;
                if yes {
                    self.start_tuning(profile, sh, storage::settings_path());
                }
            }
        }
        if let Some(fix) = self.confirm.clone() {
            let mut decision: Option<bool> = None;
            let modal = egui::Modal::new(egui::Id::new("confirm-fix"))
                .frame(card(p).inner_margin(Margin::same(22)))
                .show(ctx, |ui| {
                    ui.set_width(440.0);
                    ui.label(bold(&fix.label, 19.0).color(p.text));
                    ui.add_space(8.0);
                    ui.add(egui::Label::new(txt(fix.confirm.as_deref().unwrap_or(""), 15.0, p.muted)).wrap());
                    ui.add_space(16.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if primary_button(ui, p, &fix.label, true, vec2(0.0, 34.0), 15.0).clicked() {
                            decision = Some(true);
                        }
                        if secondary_button(ui, p, "Cancel", p.text).clicked() {
                            decision = Some(false);
                        }
                    });
                });
            if modal.should_close() && decision.is_none() {
                decision = Some(false);
            }
            if let Some(yes) = decision {
                self.confirm = None;
                if yes {
                    self.run_fix(fix);
                }
            }
        }
        if self.confirm_clear {
            let mut decision: Option<bool> = None;
            let modal = egui::Modal::new(egui::Id::new("confirm-clear"))
                .frame(card(p).inner_margin(Margin::same(22)))
                .show(ctx, |ui| {
                    ui.set_width(340.0);
                    ui.label(bold("Delete all saved history?", 19.0).color(p.text));
                    ui.add_space(6.0);
                    ui.label(txt("This can't be undone.", 15.0, p.muted));
                    ui.add_space(16.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if primary_button(ui, p, "Delete history", true, vec2(0.0, 34.0), 15.0).clicked() {
                            decision = Some(true);
                        }
                        if secondary_button(ui, p, "Cancel", p.text).clicked() {
                            decision = Some(false);
                        }
                    });
                });
            if modal.should_close() && decision.is_none() {
                decision = Some(false);
            }
            if let Some(yes) = decision {
                self.confirm_clear = false;
                if yes {
                    sh.history.clear();
                }
            }
        }
    }
}

fn tile(ui: &mut Ui, p: &Pal, label: &str, value: &str, fraction: Option<f32>, detail: &str, sev: u8) {
    card(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.set_min_height(136.0);
        ui.label(bold(label.to_uppercase(), 13.5).color(p.muted));
        ui.label(bold(value, 28.0).color(p.text));
        if let Some(f) = fraction {
            progress(ui, p, f, if sev >= YELLOW { p.sev[sev as usize] } else { p.accent });
        }
        ui.add(egui::Label::new(txt(detail, 14.0, p.muted)).wrap());
    });
}

/// Returns the fix the user clicked, if any.
fn finding_card(ui: &mut Ui, p: &Pal, f: &Finding) -> Option<Fix> {
    let sev = f.severity.min(3) as usize;
    let mut clicked = None;
    let resp = card(p)
        .inner_margin(Margin { left: 30, right: 16, top: 14, bottom: 14 })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            Frame::new()
                .fill(p.tint[sev])
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(8, 3))
                .show(ui, |ui| {
                    ui.label(bold(SEV_WORD[sev], 13.5).color(p.sev[sev]));
                });
            ui.add_space(4.0);
            ui.add(egui::Label::new(bold(&f.title, 17.0).color(p.text)).wrap());
            ui.add(egui::Label::new(txt(&f.why, 15.0, p.muted)).wrap());
            if !f.fixes.is_empty() {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    for (i, fx) in f.fixes.iter().enumerate() {
                        let r = if i == 0 {
                            primary_button(ui, p, &fx.label, true, vec2(0.0, 32.0), 15.0)
                        } else {
                            secondary_button(ui, p, &fx.label, p.text)
                        };
                        if r.clicked() {
                            clicked = Some(fx.clone());
                        }
                    }
                });
            }
        })
        .response;
    let r = resp.rect;
    let stripe =
        egui::Rect::from_min_max(pos2(r.left() + 12.0, r.top() + 14.0), pos2(r.left() + 17.0, r.bottom() - 14.0));
    ui.painter().rect_filled(stripe, CornerRadius::same(3), p.sev[sev]);
    clicked
}

/// One app in the Live view list. Returns a Close fix if the user clicked Close.
fn app_row(
    ui: &mut Ui,
    p: &Pal,
    sort: SortBy,
    app: &crate::sampler::AppUsage,
    sm: &SmoothApp,
    ram_total_gb: f32,
) -> Option<Fix> {
    let mut clicked = None;
    // how heavy is it, in words and colour
    let (load_sev, load_word) = if sm.cpu >= 25.0 || sm.gpu >= 40.0 {
        (RED, "Heavy")
    } else if sm.cpu >= 8.0 || sm.gpu >= 10.0 || sm.ram_mb >= 3072.0 {
        (YELLOW, "Moderate")
    } else {
        (OK, "Light")
    };
    let (value, fraction, unit) = match sort {
        SortBy::Ram => {
            let gb = sm.ram_mb / 1024.0;
            let text = if gb >= 1.0 { format!("{gb:.1} GB") } else { format!("{:.0} MB", sm.ram_mb) };
            (text, gb / ram_total_gb.max(1.0), "of memory")
        }
        SortBy::Gpu => (format!("{:.0}%", sm.gpu), sm.gpu / 100.0, "of graphics"),
        _ => {
            let text = if sm.cpu < 0.5 { "<1%".to_string() } else { format!("{:.0}%", sm.cpu) };
            (text, sm.cpu / 100.0, "of processor")
        }
    };

    ui.horizontal(|ui| {
        // load dot
        let (r, resp) = ui.allocate_exact_size(vec2(14.0, 46.0), Sense::hover());
        ui.painter().circle_filled(r.center(), 5.0, p.sev[load_sev as usize]);
        resp.on_hover_text(format!("{load_word} load"));
        ui.add_space(4.0);

        let right_w = 350.0;
        let name_w = (ui.available_width() - right_w).max(140.0);
        ui.allocate_ui_with_layout(vec2(name_w, 46.0), Layout::top_down(Align::Min), |ui| {
            ui.add(egui::Label::new(bold(friendly(&app.name), 16.0).color(p.text)).truncate());
            // plain-language details
            let mut bits = vec![];
            if sort != SortBy::Ram {
                let gb = sm.ram_mb / 1024.0;
                bits.push(if gb >= 1.0 { format!("{gb:.1} GB memory") } else { format!("{:.0} MB memory", sm.ram_mb) });
            } else {
                bits.push(format!("{:.0}% processor", sm.cpu));
            }
            if app.count > 1 {
                bits.push(format!("{} processes", app.count));
            }
            if sm.dgpu > 0.5 {
                bits.push("⚡ using the gaming GPU".into());
            }
            if sm.disk_mbps >= 5.0 {
                bits.push(format!("busy disk ({:.0} MB/s)", sm.disk_mbps));
            }
            ui.add(egui::Label::new(txt(bits.join("  ·  "), 14.0, p.muted)).truncate());
        });

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if crate::names::is_protected(&app.name) {
                ui.add_sized(vec2(130.0, 32.0), egui::Label::new(txt("Part of Windows", 13.5, p.muted)));
            } else {
                let b = egui::Button::new(txt("Close", 14.0, p.text))
                    .fill(Color32::TRANSPARENT)
                    .stroke(Stroke::new(1.0_f32, p.border))
                    .corner_radius(CornerRadius::same(8))
                    .min_size(vec2(130.0, 32.0));
                if ui.add(b).on_hover_text(format!("Close {} (asks first)", friendly(&app.name))).clicked() {
                    clicked = rules::kill_fix(app);
                }
            }
            ui.add_space(10.0);
            // value + bar
            ui.allocate_ui_with_layout(vec2(190.0, 38.0), Layout::top_down(Align::Max), |ui| {
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(txt(unit, 13.5, p.muted));
                        ui.label(bold(&value, 16.0).color(p.text));
                    });
                });
                let (bar, _) = ui.allocate_exact_size(vec2(190.0, 6.0), Sense::hover());
                ui.painter().rect_filled(bar, CornerRadius::same(3), p.surface2);
                let mut fill = bar;
                fill.set_width(bar.width() * fraction.clamp(0.0, 1.0).max(0.02));
                let color = if load_sev >= YELLOW { p.sev[load_sev as usize] } else { p.accent };
                ui.painter().rect_filled(fill, CornerRadius::same(3), color);
            });
        });
    });
    clicked
}

fn setting_row(ui: &mut Ui, p: &Pal, title: &str, sub: &str, add: impl FnOnce(&mut Ui)) {
    ui.add_space(12.0);
    ui.horizontal(|ui| {
        let w = (ui.available_width() - 280.0).max(200.0);
        ui.vertical(|ui| {
            ui.set_width(w);
            ui.label(bold(title, 16.0).color(p.text));
            if !sub.is_empty() {
                ui.add(egui::Label::new(txt(sub, 14.0, p.muted)).wrap());
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), add);
    });
    ui.add_space(4.0);
}

fn combo<T: PartialEq + Clone>(ui: &mut Ui, id: &str, value: &mut T, options: &[(T, &str)]) {
    let current = options.iter().find(|(v, _)| v == value).map(|(_, l)| *l).unwrap_or("–");
    egui::ComboBox::from_id_salt(id).selected_text(current).width(240.0).show_ui(ui, |ui| {
        for (v, label) in options {
            ui.selectable_value(value, v.clone(), *label);
        }
    });
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.draw(ctx);
    }
}

impl App {
    /// One frame of UI. Separate from `update` so tests can render headless.
    fn draw(&mut self, ctx: &egui::Context) {
        self.frame_no += 1;
        if self.frame_no == 2 && self.start_hidden {
            self.hide_to_tray_silently();
        }
        if self.page_request.swap(0, Ordering::Relaxed) == PAGE_CHECKUP {
            self.page = Page::Checkup;
        }

        let close = ctx.input(|i| i.viewport().close_requested());
        let shared = self.shared.clone();
        let mut sh = crate::engine::lock(&shared);
        if close {
            if sh.settings.close_to_tray {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                drop(sh);
                self.hide_to_tray();
                return;
            }
            let _ = self.tx.send(Cmd::Stop);
            end_gpu_trial(&mut sh);
            TRAY.with(|t| t.borrow_mut().take());
        }

        self.follow_tuning(&mut sh);

        if self.last_tooltip.elapsed() > Duration::from_secs(2) {
            self.last_tooltip = Instant::now();
            if let Some(s) = &sh.latest {
                let tip = format!("{APP_NAME}: CPU {:.0}%  RAM {:.0}%", s.cpu_total, s.ram_percent);
                TRAY.with(|t| {
                    if let Some(t) = t.borrow().as_ref() {
                        let _ = t.set_tooltip(Some(tip));
                    }
                });
            }
        }

        let p = pal(ctx.style().visuals.dark_mode);
        egui::SidePanel::left("nav")
            .exact_width(240.0)
            .resizable(false)
            .frame(Frame::new().fill(p.surface).inner_margin(Margin::symmetric(12, 0)))
            .show(ctx, |ui| self.sidebar(ui, &p, &sh));
        egui::CentralPanel::default()
            .frame(Frame::new().fill(p.bg).inner_margin(Margin { left: 32, right: 20, top: 22, bottom: 0 }))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    ui.set_max_width(ui.available_width() - 12.0);
                    match self.page {
                        Page::Checkup => self.page_checkup(ui, &p, &mut sh),
                        Page::Live => self.page_live(ui, &p, &sh),
                        Page::Tuning => self.page_tuning(ui, &p, &mut sh),
                        Page::History => self.page_history(ui, &p, &sh),
                        Page::Settings => self.page_settings(ui, &p, &mut sh),
                    }
                    ui.add_space(30.0);
                });
            });
        self.dialogs(ctx, &p, &mut sh);
        if let Some(err) = sh.error.take() {
            self.set_toast(err);
        }
    }

    fn hide_to_tray_silently(&mut self) {
        self.told_about_tray = true;
        self.hide_to_tray();
    }
}

/// Is another copy already running? Decided with a named mutex (reliable even
/// if some other program happens to use our port). The first copy also opens
/// a localhost port that later launches use to say "show yourself".
pub enum Instance {
    First(Option<TcpListener>),
    AlreadyRunning,
}

const INSTANCE_PORT: u16 = 48613;
const INSTANCE_MUTEX: &str = r"Local\ThermCheck.SingleInstance";

pub fn claim_single_instance() -> Instance {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    let name = win::wide(INSTANCE_MUTEX);
    // The handle is intentionally never closed: it lives as long as the process.
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    let already = !handle.is_null() && unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if already {
        use std::io::Write;
        if let Ok(mut c) =
            std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], INSTANCE_PORT).into(), Duration::from_secs(2))
        {
            let _ = c.write_all(b"show");
        }
        return Instance::AlreadyRunning;
    }
    let listener = TcpListener::bind(("127.0.0.1", INSTANCE_PORT)).ok();
    if listener.is_none() {
        crate::log::info("instance port is busy; a second launch won't be able to bring this window forward");
    }
    Instance::First(listener)
}

#[cfg(test)]
pub(crate) mod tests_support {
    use super::*;
    use crate::sampler::{AppUsage, Snapshot};
    use std::collections::HashMap;

    pub fn demo_snapshot() -> Snapshot {
        let mut apps = HashMap::new();
        for (name, cpu, ram, dgpu) in
            [("brave.exe", 48.0, 4200.0, 30.0), ("Discord.exe", 3.0, 600.0, 0.0), ("svchost.exe", 1.0, 1700.0, 0.0)]
        {
            apps.insert(
                name.to_string(),
                AppUsage {
                    name: name.into(),
                    cpu,
                    ram_mb: ram,
                    count: 12,
                    pids: vec![99999],
                    gpu: dgpu,
                    dgpu,
                    disk_mbps: 2.5,
                },
            );
        }
        Snapshot {
            time: now_secs(),
            cpu_total: 72.0,
            cpu_perf: Some(48.0),
            cpu_threads: 16,
            ram_percent: 88.0,
            ram_used_gb: 27.5,
            ram_total_gb: 31.3,
            swap_percent: 30.0,
            disk_busy: Some(90.0),
            disk_free_pct: 8.0,
            disk_free_gb: 22.0,
            apps,
            igpu_name: Some("AMD Radeon 780M Graphics".into()),
            igpu_util: Some(3.0),
            dgpu_name: Some("NVIDIA GeForce RTX 5060 Laptop GPU".into()),
            dgpu_util: Some(35.0),
            dgpu_awake: true,
            display_on_dgpu: false,
            dgpu_temp: Some(71.0),
            dgpu_power_w: Some(28.0),
            board_temp_c: Some(55.0),
            on_battery: true,
            battery_pct: Some(41.0),
            battery_mins_left: Some(70.0),
            drain_w: Some(52.0),
            power_mode: Some(win::PERFORMANCE.into()),
            uptime_days: 9.0,
            startup_apps: 11,
        }
    }
}

#[cfg(test)]
mod tests {
    //! Renders every page and dialog in memory (no window is opened) to catch
    //! layout panics and make sure fixes/findings show up.
    use super::tests_support::demo_snapshot;
    use super::*;
    use crate::engine::CheckResult;
    use crate::storage::{History, Settings};
    use std::collections::VecDeque;

    #[test]
    fn live_list_smoothing_ignores_one_off_spikes() {
        let mut snap = demo_snapshot();
        let mut sm = Smoothing::default();
        // Brave steady at 20%, Discord quiet
        for i in 0..10 {
            snap.time = 1000.0 + i as f64 * 2.0;
            snap.apps.get_mut("brave.exe").unwrap().cpu = 20.0;
            snap.apps.get_mut("Discord.exe").unwrap().cpu = 1.0;
            sm.update(&snap);
        }
        // one 2-second spike from Discord doesn't push it above Brave
        snap.time += 2.0;
        snap.apps.get_mut("Discord.exe").unwrap().cpu = 40.0;
        sm.update(&snap);
        assert!(sm.apps["brave.exe"].cpu > sm.apps["Discord.exe"].cpu);
        // the same snapshot twice doesn't count twice
        let before = sm.apps["Discord.exe"].cpu;
        sm.update(&snap);
        assert_eq!(sm.apps["Discord.exe"].cpu, before);
        // closed apps fade out and are forgotten
        snap.apps.remove("Discord.exe");
        for i in 0..40 {
            snap.time += 2.0 + i as f64;
            sm.update(&snap);
        }
        assert!(!sm.apps.contains_key("Discord.exe"));
    }

    fn render(app: &mut App, frames: usize) {
        let input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1080.0, 720.0))),
            ..Default::default()
        };
        for _ in 0..frames {
            let _ = app.ctx.clone().run(input(), |ctx| app.draw(ctx));
        }
    }

    /// Everything written on a tall screen, in lower case.
    fn visible_text(app: &mut App) -> String {
        fn collect(shape: &Shape, out: &mut String) {
            match shape {
                Shape::Text(t) => {
                    out.push_str(&t.galley.job.text.to_lowercase());
                    out.push('\n');
                }
                Shape::Vec(v) => v.iter().for_each(|s| collect(s, out)),
                _ => {}
            }
        }
        let mut out = String::new();
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1080.0, 1600.0))),
                ..Default::default()
            };
            let frame = app.ctx.clone().run(input, |ctx| app.draw(ctx));
            out.clear();
            frame.shapes.iter().for_each(|s| collect(&s.shape, &mut out));
        }
        out
    }

    #[test]
    fn all_pages_and_dialogs_render_headless() {
        let dir = std::env::temp_dir().join(format!("ld-ui-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let ctx = egui::Context::default();
        setup_fonts(&ctx);
        setup_style(&ctx);
        let snap = demo_snapshot();
        let findings = rules::check(&snap, "normal");
        assert!(findings.len() >= 6, "demo snapshot should trigger many findings, got {}", findings.len());

        let mut history = History::load_from(dir.clone());
        for i in 0..120 {
            let mut s = snap.clone();
            s.time -= (i * 60) as f64;
            s.cpu_total = (i % 50) as f32;
            let (app, cpu) = if i % 3 == 0 { ("Discord", 4.0) } else { ("Brave", 20.0) };
            history.add_sample(&s, app.into(), cpu);
        }
        history.record(&findings, snap.time, 1800.0);

        let shared: SharedRef = Arc::new(Mutex::new(Shared {
            latest: Some(snap.clone()),
            live: (0..150)
                .map(|i| (snap.time - 300.0 + i as f64 * 2.0, (i % 90) as f32, 60.0, 20.0))
                .collect::<VecDeque<_>>(),
            check: Some(CheckResult { snap: snap.clone(), findings: findings.clone(), at: chrono::Local::now() }),
            checking: false,
            settings: Settings::default(),
            history,
            error: None,
        }));
        let (tx, _rx) = std::sync::mpsc::channel();
        let icon_tex = ctx.load_texture(
            "icon",
            egui::ColorImage::from_rgba_unmultiplied([64, 64], &icon::rgba(64)),
            egui::TextureOptions::LINEAR,
        );
        let mut app = App {
            ctx: ctx.clone(),
            shared: shared.clone(),
            tx,
            hwnd: Arc::new(AtomicIsize::new(0)),
            page_request: Arc::new(AtomicU8::new(0)),
            page: Page::Checkup,
            icon_tex,
            confirm: None,
            confirm_clear: false,
            tuner: Tuner::default(),
            confirm_tune: None,
            toast: Arc::new(Mutex::new(Some(("Closed Brave.".into(), Instant::now())))),
            pending_toast: RefCell::default(),
            hist_range: 1,
            start_hidden: false,
            frame_no: 0,
            told_about_tray: true,
            autostart: false,
            last_tooltip: Instant::now(),
            live_sort: SortBy::Cpu,
            smooth: Smoothing::default(),
        };

        for theme in ["dark", "light"] {
            apply_theme(&ctx, theme);
            for page in [Page::Checkup, Page::Live, Page::Tuning, Page::History, Page::Settings] {
                app.page = page;
                render(&mut app, 3);
            }
            for sort in [SortBy::Cpu, SortBy::Ram, SortBy::Gpu] {
                app.page = Page::Live;
                app.live_sort = sort;
                render(&mut app, 2);
            }
            for r in 0..3 {
                app.page = Page::History;
                app.hist_range = r;
                render(&mut app, 2);
            }
        }
        // GPU tuning in every state, on battery and plugged in
        let profile = Profile::UndervoltMedium;
        app.page = Page::Tuning;
        for on_battery in [true, false] {
            crate::engine::lock(&shared).latest.as_mut().unwrap().on_battery = on_battery;
            for state in [
                TuneState::Off,
                TuneState::Busy("Working…"),
                TuneState::Trial { profile, since: Instant::now() },
                TuneState::On { profile },
            ] {
                app.tuner = Tuner::in_state(state);
                render(&mut app, 2);
            }
        }
        app.tuner = Tuner::default();
        app.confirm_tune = Some(profile);
        // No technical words on the page or in the dialog, in any state
        for state in [TuneState::Off, TuneState::Trial { profile, since: Instant::now() }, TuneState::On { profile }] {
            app.tuner = Tuner::in_state(state);
            let words = visible_text(&mut app);
            assert!(
                words.contains("steadier in games (overvolt)") && words.contains("try it"),
                "page not drawn: {words}"
            );
            for jargon in tune::JARGON {
                assert!(!words.contains(jargon), "'{jargon}' in: {words}");
            }
        }
        app.tuner = Tuner::default();
        render(&mut app, 3);
        assert_eq!(app.confirm_tune, Some(profile), "tuning must wait for the user");
        assert!(matches!(app.tuner.state(), TuneState::Off));
        app.confirm_tune = None;
        // While off, don't offer tuning or a reset on an unsupported card.
        crate::engine::lock(&shared).latest.as_mut().unwrap().dgpu_name = Some("AMD Radeon RX 7800 XT".into());
        let words = visible_text(&mut app);
        assert!(words.contains("nvidia graphics cards only"));
        assert!(words.contains("amd radeon rx 7800 xt"));
        assert!(!words.contains("try it"));
        assert!(!words.contains("set back to normal"));

        // empty states
        {
            let mut sh = crate::engine::lock(&shared);
            sh.check = Some(CheckResult { snap: snap.clone(), findings: vec![], at: chrono::Local::now() });
            sh.history.samples.clear();
            sh.history.events.clear();
            sh.latest = None;
        }
        for page in [Page::Checkup, Page::Live, Page::Tuning, Page::History] {
            app.page = page;
            render(&mut app, 2);
        }
        // confirmation dialogs
        app.page = Page::Checkup;
        app.confirm = findings.iter().flat_map(|f| f.fixes.iter()).find(|f| f.confirm.is_some()).cloned();
        assert!(app.confirm.is_some());
        render(&mut app, 3);
        assert!(app.confirm.is_some(), "dialog must wait for the user");
        app.confirm = None;
        app.confirm_clear = true;
        render(&mut app, 3);
        assert!(app.confirm_clear);
        // settings were not changed just by rendering
        assert_eq!(crate::engine::lock(&shared).settings, Settings::default());

        // a message from startup waits while the window is hidden in the tray ...
        app.confirm_clear = false;
        app.page = Page::Tuning;
        app.start_hidden = true;
        *app.pending_toast.borrow_mut() = Some("Stopped last time.".into());
        assert!(!visible_text(&mut app).contains("stopped last time"));
        assert!(app.pending_toast.borrow().is_some(), "used up while nobody could see it");
        // ... and shows once it is on screen
        app.start_hidden = false;
        assert!(visible_text(&mut app).contains("stopped last time"));

        // a trial that can't be remembered doesn't start (the folder doesn't exist)
        {
            let mut sh = crate::engine::lock(&shared);
            app.start_tuning(profile, &mut sh, dir.join("missing").join("settings.json"));
            assert_eq!(sh.settings.gpu_trial, None);
        }
        assert!(matches!(app.tuner.state(), TuneState::Off), "started without a saved marker");

        // how tuning ended is saved without drawing a frame
        let path = dir.join("settings.json");
        for block in [None, Some(profile)] {
            crate::engine::lock(&shared).settings.begin_gpu_trial(profile.id(), &path).unwrap();
            assert_eq!(Settings::load_from(&path).gpu_trial.as_deref(), Some(profile.id()));
            record_tuning_end(&shared, &Report { message: String::new(), failed: true, block }, &path);
            let saved = Settings::load_from(&path);
            assert_eq!(saved.gpu_trial, None);
            assert_eq!(tune::is_blocked(profile, &saved.gpu_failed), block.is_some());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn small_helpers() {
        assert_eq!(sev_for(10.0, 70.0, 90.0), OK);
        assert_eq!(sev_for(75.0, 70.0, 90.0), YELLOW);
        assert_eq!(sev_for(95.0, 70.0, 90.0), RED);
        assert_eq!(fmt_time(0.0, "%Y").len(), 4);
        assert_eq!(hex(0x0f9483), Color32::from_rgb(0x0f, 0x94, 0x83));
        let (d, l) = (pal(true), pal(false));
        assert_ne!(d.bg, l.bg);
        assert_ne!(d.text, l.text);
    }

    #[test]
    fn smoothing_starts_at_the_real_values() {
        let snap = demo_snapshot();
        let mut sm = Smoothing::default();
        sm.update(&snap);
        assert_eq!(sm.apps["brave.exe"].cpu, snap.apps["brave.exe"].cpu);
        assert_eq!(sm.apps["brave.exe"].ram_mb, snap.apps["brave.exe"].ram_mb);
    }
}
