//! nyxhop: one app for either end of the link.
//!
//! The start screen (`nyx_common::start`, shared with the Android app) asks which end this
//! computer is and which board it talks to. The board is put into the matching role
//! (console `role tx|rx`, the daemon restarts on its own), then the ground app (nyx-rx) or
//! the aircraft app (nyx-tx) runs inside this window. Both remain available as their own
//! binaries; this is the same code hosted.
//!
//!   nyxhop                       the start screen (remembers the last choice in nyxhop.cfg)
//!   nyxhop --mode rx|tx --board 192.168.0.12 [--no-role]   straight in
//!   nyxhop --mode relay --board <ip>   a board as the pair's same-channel relay (`role relay`),
//!                                       on the relay's screen (nyx_common::relayview)
//!   ... --samp 30720000           the 20 MHz mode (both ends, and the boards' `fs`)

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nyx_common::logging::{self, log};
use nyx_common::start::{Chooser, Event, Role};
use nyx_common::Opts;

enum Mode {
    Choose,
    Rx(nyx_rx::RxApp, Arc<nyx_rx::Shared>),
    Tx(nyx_tx::TxApp, Arc<nyx_tx::Shared>),
    Relay(nyx_common::relayview::RelayView),
}

struct App {
    mode: Mode,
    chooser: Chooser,
    cfg_path: std::path::PathBuf,
    /// `--samp <Hz>` handed to the hosted app (empty = its default, 15.36 Msps)
    samp: String,
    /// the ground board the relay's screen joins the pair of (the last ground chosen here)
    ground: String,
}

impl App {
    fn new(cfg_path: std::path::PathBuf, opts: &Opts) -> Self {
        let mut board = opts.arg("--board", "");
        let mut set_role = !opts.flag("--no-role");
        let (mut ground, mut cfg_board, mut cfg_mode) = (String::new(), String::new(), String::new());
        if let Ok(text) = std::fs::read_to_string(&cfg_path) {
            for line in text.lines() {
                let mut it = line.split_whitespace();
                match (it.next(), it.next()) {
                    (Some("board"), Some(v)) => cfg_board = v.to_string(),
                    (Some("mode"), Some(v)) => cfg_mode = v.to_string(),
                    (Some("ground"), Some(v)) => ground = v.to_string(),
                    (Some("set_role"), Some(v)) => set_role = v != "0",
                    _ => {}
                }
            }
        }
        if board.is_empty() {
            board = cfg_board.clone();
        }
        if ground.is_empty() && cfg_mode == "rx" {
            ground = cfg_board;
        }
        if board.is_empty() {
            board = "192.168.0.12".into();
        }
        let samp = opts.arg("--samp", "");
        let device = nyx_common::i18n::t("this computer", "máy tính này");
        let mut app = App { mode: Mode::Choose, chooser: Chooser::new(board, set_role, device), cfg_path, samp, ground };
        app.chooser.relay_option = true;
        let mode = opts.arg("--mode", "");
        if mode.eq_ignore_ascii_case("relay") {
            app.chooser.relay = true;
            app.chooser.start(Role::Ground);
        } else if let Some(role) = Role::from_word(&mode) {
            app.chooser.start(role);
        }
        app
    }

    /// The word of the end chosen, as `--mode` takes it
    fn mode_word(&self, role: Role) -> &'static str {
        if self.chooser.relay { "relay" } else { role.board_role() }
    }

    fn save_choice(&mut self, role: Role) {
        if let Mode::Relay(v) = &self.mode {
            self.ground = v.ground.trim().to_string();
        } else if role == Role::Ground && !self.chooser.relay {
            self.ground = self.chooser.board.trim().to_string();
        }
        let text = format!(
            "# nyxhop start screen: the last choice\nboard {}\nmode {}\nset_role {}\n{}",
            self.chooser.board.trim(),
            self.mode_word(role),
            u8::from(self.chooser.set_role),
            if self.ground.is_empty() { String::new() } else { format!("ground {}\n", self.ground) }
        );
        if let Err(e) = std::fs::write(&self.cfg_path, text) {
            log(&format!("nyxhop.cfg not saved: {e}"));
        }
    }

    /// The preparation finished: build the chosen app in this window.
    fn take_over(&mut self, role: Role) {
        if self.chooser.relay {
            log(&format!("Relay: board {}", self.chooser.board.trim()));
            self.mode = Mode::Relay(nyx_common::relayview::RelayView::new(&self.chooser.board, &self.ground));
            self.chooser.take_over(role);
            return;
        }
        let channel = format!("{}:{}", self.chooser.board.trim(), role.port());
        log(&format!("{}: channel {channel}", role.label()));
        let mut args = vec!["--channel".to_string(), channel];
        if !self.samp.is_empty() {
            args.extend(["--samp".to_string(), self.samp.clone()]);
        }
        // the screens' own ports, from this app's command line (the UDP pipe and the console)
        let own = Opts::from_env();
        for k in ["--tlm-in", "--tlm-out", "--ctl"] {
            let v = own.arg(k, "");
            if !v.is_empty() {
                args.extend([k.to_string(), v]);
            }
        }
        self.mode = match role {
            Role::Ground => {
                let shared = nyx_rx::setup(&Opts::from_list(args));
                Mode::Rx(nyx_rx::RxApp::new(shared.clone()), shared)
            }
            Role::Aircraft => {
                let shared = nyx_tx::setup(&Opts::from_list(args));
                Mode::Tx(nyx_tx::TxApp::new(shared.clone()), shared)
            }
        };
        self.chooser.take_over(role);
    }

    /// The window opens again on a new GPU device: the video texture went with the old one.
    fn gpu_reset(&mut self) {
        match &mut self.mode {
            Mode::Rx(app, _) => app.gpu_reset(),
            Mode::Tx(app, _) => app.gpu_reset(),
            Mode::Relay(_) | Mode::Choose => {}
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, root: &mut egui::Ui, frame: &mut eframe::Frame) {
        // The board changed ends (the switch in the drawer, the other computer, a
        // console): this window follows by starting over as the other end. A fresh
        // process, so every thread and port of the old screen is gone for certain.
        let follow = match self.chooser.follow() {
            Some(other) => Some((other, false)),
            None => self.chooser.follow_relay().then_some((Role::Ground, true)),
        };
        if let Some((other, relay)) = follow {
            let board = self.chooser.board.trim().to_string();
            let word = if relay { "relay" } else { other.board_role() };
            log(&format!("board {board} is now the {word} end: starting over as {}", if relay { "Relay" } else { other.label() }));
            self.chooser.relay = relay;
            self.save_choice(other);
            if let Ok(exe) = std::env::current_exe() {
                let mut cmd = std::process::Command::new(exe);
                cmd.args(["--mode", word, "--board", &board]);
                if !self.samp.is_empty() {
                    cmd.args(["--samp", &self.samp]);
                }
                let r = cmd.spawn();
                if let Err(e) = r {
                    log(&format!("could not start over: {e}"));
                }
            }
            self.chooser.leave();
            root.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        match &mut self.mode {
            Mode::Rx(app, _) => app.ui(root, frame),
            Mode::Tx(app, _) => app.ui(root, frame),
            Mode::Relay(v) => {
                v.ui(root);
                if v.take_back() {
                    self.save_choice(Role::Ground);
                    self.mode = Mode::Choose;
                    self.chooser.leave();
                }
            }
            Mode::Choose => match self.chooser.ui(root) {
                Some(Event::Chosen(role)) => self.save_choice(role),
                Some(Event::Ready(role)) => self.take_over(role),
                None => {}
            },
        }
    }
}

// ---------------------------------------------------------------- the window and its GPU
//
// The ground screen died on 29/10 (01:29:39, the relay bench, picture poor) with the wgpu panic
// "Texture with 'egui_texid_Managed(1)' label is invalid" in create_view. That is how a LOST GPU
// DEVICE shows: after the loss wgpu makes every new resource an invalid one and says nothing (a
// lost device is not reported as an error), so the next video frame's new texture is invalid and
// the first use of it panics. egui-wgpu cannot go on either: forced with NYX_GPU_TEST_LOSE, it
// panics on its own one frame later (an empty staging buffer). nyx-rx died with the same panic on
// 4/9; the guard on its frames (0x0 frames, a new handle on a size change) did not reach it. Nothing in eframe
// brings a device back, so the window is what restarts: the device-lost callback or a panic from
// the GPU layer (wgpu, egui-wgpu) closes it, and a new window with a new device opens on the same
// app. The link, the decoder and the board threads never stop; any other panic stays fatal.

thread_local! {
    /// The file of this thread's last panic, to tell a GPU-layer panic from the rest.
    static PANIC_FILE: RefCell<String> = const { RefCell::new(String::new()) };
}

fn note_panic_file() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Some(l) = info.location() {
            let _ = PANIC_FILE.try_with(|f| *f.borrow_mut() = l.file().to_string());
        }
        prev(info);
    }));
}

/// wgpu's own warnings and errors (the `log` crate) into nyxhop.log, 20 a minute at most: the
/// device went on 29/10 with nothing in the log about why.
struct GpuLog;

impl ::log::Log for GpuLog {
    fn enabled(&self, m: &::log::Metadata<'_>) -> bool {
        m.level() <= ::log::Level::Warn
            && ["wgpu", "naga", "egui_wgpu", "eframe"].iter().any(|t| m.target().starts_with(t))
    }

    fn log(&self, r: &::log::Record<'_>) {
        static MINUTE: Mutex<Option<(Instant, u32)>> = Mutex::new(None);
        if !self.enabled(r.metadata()) {
            return;
        }
        let Ok(mut m) = MINUTE.lock() else { return };
        let (since, n) = m.get_or_insert((Instant::now(), 0));
        if since.elapsed() > Duration::from_secs(60) {
            (*since, *n) = (Instant::now(), 0);
        }
        *n += 1;
        if *n <= 20 {
            log(&format!("{} {}: {}", r.level(), r.target(), r.args()));
        }
    }

    fn flush(&self) {}
}

/// Where the window was, to open the next one in its place.
#[derive(Clone, Copy, Default)]
struct Place {
    inner: Option<egui::Rect>,
    outer: Option<egui::Rect>,
    maximized: bool,
    fullscreen: bool,
}

impl Place {
    fn viewport(&self) -> egui::ViewportBuilder {
        let mut b = egui::ViewportBuilder::default().with_inner_size([560.0, 900.0]).with_title("NyxHop")
            .with_icon(nyx_common::icon::window_icon());
        if let Some(r) = self.inner {
            b = b.with_inner_size(r.size());
        }
        if let Some(r) = self.outer {
            b = b.with_position(r.min);
        }
        if self.maximized {
            b = b.with_maximized(true);
        }
        if self.fullscreen {
            b = b.with_fullscreen(true);
        }
        b
    }
}

/// Which GPU draws the window into the log, and its loss into `lost`.
fn watch_gpu(cc: &eframe::CreationContext<'_>, lost: &Arc<AtomicBool>) {
    let Some(rs) = &cc.wgpu_render_state else { return };
    let i = rs.adapter.get_info();
    log(&format!("gpu: {} ({:?}, {} {})", i.name, i.backend, i.driver, i.driver_info));
    let lost = lost.clone();
    rs.device.set_device_lost_callback(move |reason, msg| {
        log(&format!("gpu: device lost ({reason:?}) {msg}"));
        lost.store(true, Ordering::Relaxed);
    });
}

/// One window over the app, which outlives it.
struct Window<'a> {
    app: &'a mut App,
    place: &'a mut Place,
    lost: Arc<AtomicBool>,
    /// this window closed itself for a new device
    reopen: &'a mut bool,
    /// NYX_GPU_TEST_LOSE: when to destroy the device
    test_lose: Option<Instant>,
}

impl eframe::App for Window<'_> {
    fn ui(&mut self, root: &mut egui::Ui, frame: &mut eframe::Frame) {
        root.ctx().input(|i| {
            let v = i.viewport();
            // a minimized window sits at -32000 on Windows
            if v.minimized != Some(true) {
                *self.place = Place {
                    inner: v.inner_rect,
                    outer: v.outer_rect,
                    maximized: v.maximized == Some(true),
                    fullscreen: v.fullscreen == Some(true),
                };
            }
        });
        if self.lost.load(Ordering::Relaxed) {
            if !*self.reopen {
                *self.reopen = true;
                root.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
            return;
        }
        if self.test_lose.is_some_and(|t| Instant::now() >= t) {
            self.test_lose = None;
            if let Some(rs) = frame.wgpu_render_state() {
                log("NYX_GPU_TEST_LOSE: destroying the GPU device");
                rs.device.destroy();
                // and a new video texture on the dead device, as on 29/10 (create_view panics)
                self.app.gpu_reset();
            }
        }
        self.app.ui(root, frame);
    }
}

// Not the Windows heap: its lock, with the network thread, the demodulators, the video decoder and
// the GUI all allocating, has a pipeline waiting on it with the CPU idle (on feature/dvbs2 a
// receiver kept up at 0.5x on 15.6 cores "busy", and on 7.5 with this).
#[cfg(windows)]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> eframe::Result {
    logging::init("nyxhop");
    note_panic_file();
    if ::log::set_logger(&GpuLog).is_ok() {
        ::log::set_max_level(::log::LevelFilter::Warn);
    }
    // foreground work whatever window is in front (nyx_common::sys)
    nyx_common::sys::keep_up();
    let opts = Opts::from_env();
    // the choice file sits next to the exe, or in the cwd when the exe dir is not writable
    let cfg_path = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join("nyxhop.cfg")))
        .unwrap_or_else(|| "nyxhop.cfg".into());
    // the language (start screen, drawers) is kept beside nyxhop.cfg
    let lang_dir = cfg_path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    nyx_common::i18n::init(lang_dir);
    let mut app = App::new(cfg_path, &opts);
    let mut place = Place::default();
    // NYX_GPU_TEST_LOSE=<s>: <s> seconds after each window opens, its GPU device is destroyed
    // (the 29/10 loss on demand, to see the window come back)
    let test_lose = std::env::var("NYX_GPU_TEST_LOSE")
        .ok()
        .and_then(|v| v.trim().parse::<f32>().ok())
        .map(Duration::from_secs_f32);
    // windows in a row that did not open (or died at once) since the GPU was lost; None until
    // the first loss
    let mut failed: Option<u32> = None;
    loop {
        let lost = Arc::new(AtomicBool::new(false));
        let mut reopen = false;
        let opened = Instant::now();
        let viewport = place.viewport();
        let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (app, place, reopen, lost) = (&mut app, &mut place, &mut reopen, lost.clone());
            eframe::run_native(
                "NyxHop",
                eframe::NativeOptions { viewport, ..Default::default() },
                Box::new(move |cc| {
                    nyx_common::ui::touch_style(&cc.egui_ctx);
                    watch_gpu(cc, &lost);
                    let test_lose = test_lose.map(|d| Instant::now() + d);
                    Ok(Box::new(Window { app, place, lost, reopen, test_lose }))
                }),
            )
        }));
        let panic = match run {
            Ok(Ok(())) if !reopen => return Ok(()),
            Ok(Ok(())) => {
                log("gpu: the device was lost: a new window on a new device");
                None
            }
            Ok(Err(e)) => {
                // the first window as before; after a loss the GPU may need a moment (a driver
                // reset), so try for a minute
                let Some(n) = failed.filter(|&n| n < 30) else { return Err(e) };
                log(&format!("gpu: no window yet ({e}), trying again"));
                failed = Some(n + 1);
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
            Err(panic) => {
                let file = PANIC_FILE.with_borrow(|f| f.clone());
                if !file.contains("wgpu") {
                    std::panic::resume_unwind(panic);
                }
                log(&format!("gpu: the GPU layer panicked ({file}): a new window on a new device"));
                Some(panic)
            }
        };
        // a window that dies at once counts as one that did not open
        let n = if opened.elapsed() < Duration::from_secs(5) { failed.unwrap_or(0) + 1 } else { 0 };
        if n > 30 {
            log("gpu: no window lasted for a minute: giving up");
            match panic {
                Some(p) => std::panic::resume_unwind(p),
                None => return Ok(()),
            }
        }
        failed = Some(n);
        app.gpu_reset();
        if n > 0 {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        match &self.mode {
            Mode::Rx(_, shared) => nyx_rx::shutdown(shared),
            Mode::Tx(_, shared) => nyx_tx::shutdown(shared),
            Mode::Relay(v) => {
                // the ground box as typed, for the next start
                let ground = v.ground.trim().to_string();
                if !ground.is_empty() && ground != self.ground {
                    self.ground = ground;
                    if let Ok(text) = std::fs::read_to_string(&self.cfg_path) {
                        let mut t: String = text.lines().filter(|l| !l.starts_with("ground ")).map(|l| format!("{l}\n")).collect();
                        t.push_str(&format!("ground {}\n", self.ground));
                        let _ = std::fs::write(&self.cfg_path, t);
                    }
                }
            }
            Mode::Choose => {}
        }
    }
}
