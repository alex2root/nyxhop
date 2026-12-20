//! The relay's screen (nyxhop's third end beside the ground and the aircraft): a board set up as
//! the pair's same-channel relay (`role relay` on its console, which it keeps across starts). It
//! needs no PC once set up; this screen only shows whether it hears the aircraft, whether the
//! ground wants its copies, what it passes on both ways, and joins it to a ground's pair over the
//! network (the pair's key and both channel tables, read off the ground's console - never logged).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::i18n::t;
use crate::logging::log;
use crate::start::{console, console_addr};
use crate::theme as th;

/// The board's answers, polled once a second
#[derive(Default)]
struct Polled {
    /// the last poll got an answer
    up: bool,
    kv: HashMap<String, String>,
    /// the aircraft's video packets sent on per second, control copies sent to the aircraft per second
    /// (over the last few polls: a copy or two a second read once a second jumps between 0 and 3)
    sent_ps: f32,
    up_ps: f32,
    last: Option<(Instant, u64, u64)>,
    hist: std::collections::VecDeque<(Instant, u64, u64)>,
}

/// the polls the rates are taken over
const RATE_POLLS: usize = 6;

/// Joining a ground's pair: busy, the line to show, failed
#[derive(Default)]
struct Join {
    busy: bool,
    msg: String,
    failed: bool,
}

pub struct RelayView {
    board: String,
    /// the ground board to join the pair of (an address typed on this screen)
    pub ground: String,
    polled: Arc<Mutex<Polled>>,
    join: Arc<Mutex<Join>>,
    stop: Arc<AtomicBool>,
    back: bool,
    /// the licence pasted on this screen, and the last word about it
    lic_buf: String,
    lic_status: String,
}

/// `key=value` lines into a map (the value is the rest of the line after the first `=`)
fn kv_lines(lines: &[String], into: &mut HashMap<String, String>) {
    for l in lines {
        if let Some((k, v)) = l.split_once('=') {
            into.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
}

/// The first number of a value, or the one after `name=` in it (`12 sent=3 too_late=0`)
fn num(v: Option<&String>, name: Option<&str>) -> Option<u64> {
    let v = v?;
    match name {
        None => v.split_whitespace().next()?.parse().ok(),
        Some(n) => v.split_whitespace().find_map(|w| w.strip_prefix(n))?.parse().ok(),
    }
}

fn get_one(addr: &str, cmd: &str, key: &str) -> Result<String, String> {
    let lines = console(addr, cmd, Duration::from_secs(3))?;
    if let Some(e) = lines.iter().find(|l| l.starts_with("err")) {
        return Err(e.clone());
    }
    lines
        .iter()
        .find_map(|l| l.strip_prefix(&format!("{key}=")).map(str::to_string))
        .ok_or_else(|| format!("no {key}"))
}

impl RelayView {
    pub fn new(board: &str, ground: &str) -> Self {
        let v = RelayView {
            board: board.trim().to_string(),
            ground: ground.trim().to_string(),
            polled: Arc::new(Mutex::new(Polled::default())),
            join: Arc::new(Mutex::new(Join::default())),
            stop: Arc::new(AtomicBool::new(false)),
            back: false,
            lic_buf: String::new(),
            lic_status: String::new(),
        };
        v.spawn_poll();
        log(&format!("relay screen: board {}", v.board));
        v
    }

    /// The operator asked for the start screen (once: the host goes back to it)
    pub fn take_back(&mut self) -> bool {
        std::mem::take(&mut self.back)
    }

    fn spawn_poll(&self) {
        let (addr, polled, stop) = (console_addr(&self.board), self.polled.clone(), self.stop.clone());
        std::thread::Builder::new()
            .name("relay-poll".into())
            .spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let mut kv = HashMap::new();
                    let mut up = true;
                    for cmd in ["relay same", "relay", "relay up", "link", "license"] {
                        match console(&addr, cmd, Duration::from_secs(2)) {
                            Ok(lines) => kv_lines(&lines, &mut kv),
                            Err(_) => {
                                up = false;
                                break;
                            }
                        }
                    }
                    {
                        let mut p = polled.lock().unwrap();
                        p.up = up;
                        if up {
                            let now = Instant::now();
                            // the aircraft's video passed on (not the relay's own reports)
                            let sent = num(kv.get("relay_same_sent_by_kind"), Some("video:")).unwrap_or(0);
                            let up_sent = num(kv.get("relay_up_heard"), Some("sent=")).unwrap_or(0);
                            // (a daemon restarted counts from 0 again: the rates start over)
                            if p.last.is_some_and(|(_, s0, u0)| sent < s0 || up_sent < u0) {
                                p.hist.clear();
                            }
                            p.hist.push_back((now, sent, up_sent));
                            while p.hist.len() > RATE_POLLS {
                                p.hist.pop_front();
                            }
                            if let (Some(&(t0, s0, u0)), true) = (p.hist.front(), p.hist.len() >= 2) {
                                let dt = now.duration_since(t0).as_secs_f32().max(0.2);
                                p.sent_ps = sent.saturating_sub(s0) as f32 / dt;
                                p.up_ps = up_sent.saturating_sub(u0) as f32 / dt;
                            }
                            p.last = Some((now, sent, up_sent));
                            p.kv = kv;
                        }
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
            })
            .expect("spawn relay-poll");
    }

    /// Join the ground's pair: its key and both channel tables onto the relay board, those that
    /// differ. A table set in the board's first 30 s is refused there for the saved one: try
    /// again a few times.
    fn start_join(&self) {
        let mut j = self.join.lock().unwrap();
        if j.busy {
            return;
        }
        *j = Join { busy: true, msg: t("Asking the ground...", "Đang hỏi trạm mặt đất...").into(), failed: false };
        drop(j);
        let (relay, ground, join) = (console_addr(&self.board), console_addr(&self.ground), self.join.clone());
        std::thread::Builder::new()
            .name("relay-join".into())
            .spawn(move || {
                let r = (|| -> Result<String, String> {
                    let key = get_one(&ground, "link key", "link_key")
                        .map_err(|e| crate::tf!("the ground does not answer ({e})", "trạm mặt đất không trả lời ({e})"))?;
                    if u64::from_str_radix(&key, 16).unwrap_or(0) == 0 {
                        return Err(t("the ground is not in a pair yet: pair it with the aircraft first", "trạm mặt đất chưa ghép cặp: ghép với máy bay trước").into());
                    }
                    let mut changed = Vec::new();
                    if get_one(&relay, "link key", "link_key").ok().as_deref() != Some(key.as_str()) {
                        get_one(&relay, &format!("link key {key}"), "link_state").map_err(|e| crate::tf!("the relay board: {e}", "mạch relay: {e}"))?;
                        changed.push(t("the pair", "cặp"));
                    }
                    for (cmd, key, what) in [
                        ("hop chans", "hop_table", t("video channels", "kênh video")),
                        ("hop ctlchans", "hop_ctl_table", t("control channels", "kênh điều khiển")),
                    ] {
                        let want = get_one(&ground, cmd, key).map_err(|e| crate::tf!("the ground: {e}", "trạm mặt đất: {e}"))?;
                        let mut tries = 0;
                        loop {
                            let have = get_one(&relay, cmd, key).map_err(|e| crate::tf!("the relay board: {e}", "mạch relay: {e}"))?;
                            if have == want {
                                break;
                            }
                            if tries == 0 {
                                changed.push(what);
                            }
                            if tries >= 8 {
                                return Err(crate::tf!(
                                    "the relay board keeps its own {what}: try again in a minute",
                                    "mạch relay giữ {what} của nó: thử lại sau một phút"
                                ));
                            }
                            if tries > 0 {
                                std::thread::sleep(Duration::from_secs(5));
                            }
                            get_one(&relay, &format!("{cmd} {want}"), key).map_err(|e| crate::tf!("the relay board: {e}", "mạch relay: {e}"))?;
                            tries += 1;
                        }
                    }
                    Ok(if changed.is_empty() {
                        t("Already in this ground's pair", "Đã ở trong cặp của trạm mặt đất này").to_string()
                    } else {
                        crate::tf!("Joined: {} copied from the ground", "Đã vào cặp: chép {} từ trạm mặt đất", changed.join(", "))
                    })
                })();
                let mut j = join.lock().unwrap();
                j.busy = false;
                match r {
                    Ok(m) => {
                        log(&format!("relay screen: join - {m}"));
                        (j.msg, j.failed) = (m, false);
                    }
                    Err(e) => {
                        log(&format!("relay screen: join failed - {e}"));
                        (j.msg, j.failed) = (e, true);
                    }
                }
            })
            .expect("spawn relay-join");
    }

    pub fn ui(&mut self, root: &mut egui::Ui) {
        let (up, kv, sent_ps, up_ps) = {
            let p = self.polled.lock().unwrap();
            (p.up, p.kv.clone(), p.sent_ps, p.up_ps)
        };
        let g = |k: &str| kv.get(k).map(String::as_str).unwrap_or("");
        let relaying = g("relay_same") == "1";
        let bound = g("link_state").starts_with("bound");
        let heard_ms: i64 = g("relay_same_heard_ms").parse().unwrap_or(-1);
        let heard = (0..3000).contains(&heard_ms);
        let wish = g("relay_same_wish");
        let quiet = wish.starts_with("quiet");
        let deaf = g("relay_far_ctl_deaf") == "1";
        // the aircraft as the relay hears it: ok:<n> bad:<n> snr:<dB>
        let air = g("relay_same_air");
        let air_f = |name: &str| air.split_whitespace().find_map(|w| w.strip_prefix(name)).and_then(|v| v.parse::<f32>().ok());
        let (ok, bad, snr) = (air_f("ok:"), air_f("bad:"), air_f("snr:"));

        let (state, col) = if self.polled.lock().unwrap().last.is_none() && !up {
            (t("Asking the board...", "Đang hỏi mạch...").to_string(), th::DIM)
        } else if !up {
            (t("The board does not answer", "Mạch không trả lời").to_string(), th::BAD)
        } else if !relaying {
            (t("The board is not set up as the relay", "Mạch chưa được đặt làm trạm chuyển tiếp").to_string(), th::WARN)
        } else if g("lic_state") == "locked" {
            // (the board's gate drops the aircraft's video: the relay passes none on)
            (t("No licence: the relay passes no video - licence below", "Chưa có bản quyền: trạm chuyển tiếp không chuyển hình - bản quyền ở dưới").to_string(), th::BAD)
        } else if !bound {
            (t("Not in a pair: join the ground's pair below", "Chưa vào cặp: vào cặp của trạm mặt đất ở dưới").to_string(), th::WARN)
        } else if !heard {
            (t("Looking for the aircraft", "Đang tìm máy bay").to_string(), th::WARN)
        } else if quiet && !deaf {
            (t("Standing by: the ground hears the aircraft itself", "Đang chờ: trạm mặt đất tự nghe được máy bay").to_string(), th::GOOD)
        } else {
            (t("Passing the aircraft on", "Đang chuyển tiếp máy bay").to_string(), th::GOOD)
        };

        egui::ScrollArea::vertical().show(root, |ui| {
            ui.add_space(14.0);
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new(t("RELAY", "TRẠM CHUYỂN TIẾP")).size(26.0).color(th::CYAN).strong());
                ui.label(egui::RichText::new(&self.board).monospace().color(th::DIM));
                ui.add_space(6.0);
                th::pill(ui, &state, col);
            });
            ui.add_space(10.0);
            if up && !relaying {
                let busy = self.join.lock().unwrap().busy;
                if ui.add_enabled(!busy, egui::Button::new(t("Set the board up as the relay", "Đặt mạch làm trạm chuyển tiếp"))).clicked() {
                    let addr = console_addr(&self.board);
                    std::thread::spawn(move || {
                        let r = console(&addr, "role relay", Duration::from_secs(4));
                        log(&format!("relay screen: role relay -> {:?}", r.map(|l| l.join(" "))));
                    });
                }
                ui.add_space(6.0);
            }
            th::section(ui, t("Aircraft", "Máy bay"), true, |ui| {
                th::row(ui, t("Heard", "Nghe thấy"), |ui| {
                    let (s, c) = if heard {
                        (t("yes", "có").to_string(), th::GOOD)
                    } else if heard_ms >= 0 {
                        (crate::tf!("not for {} s", "{} s chưa nghe", heard_ms / 1000), th::WARN)
                    } else {
                        (t("not yet", "chưa").to_string(), th::DIM)
                    };
                    ui.label(egui::RichText::new(s).color(c));
                });
                th::row(ui, t("Signal", "Tín hiệu"), |ui| match snr.filter(|_| heard) {
                    Some(v) => {
                        ui.label(egui::RichText::new(format!("{v:.0} dB")).monospace().color(th::grade(v, 15.0, 8.0)));
                    }
                    None => {
                        ui.label(egui::RichText::new("-").color(th::DIM));
                    }
                });
                th::row(ui, t("Decoded", "Giải được"), |ui| match (ok, bad) {
                    (Some(o), Some(b)) if heard && o + b > 0.0 => {
                        let pc = 100.0 * o / (o + b);
                        ui.label(egui::RichText::new(format!("{pc:.0} %")).monospace().color(th::grade(pc, 90.0, 60.0)));
                    }
                    _ => {
                        ui.label(egui::RichText::new("-").color(th::DIM));
                    }
                });
            });
            th::section(ui, t("Ground station", "Trạm mặt đất"), true, |ui| {
                th::row(ui, t("Wants", "Cần"), |ui| {
                    let (s, c) = if wish.starts_with("copies") {
                        (t("the relay's video", "hình qua trạm chuyển tiếp"), th::GOOD)
                    } else if quiet {
                        (t("nothing: it hears the aircraft itself", "không: tự nghe được máy bay"), th::DIM)
                    } else {
                        (t("no word yet", "chưa có tin"), th::DIM)
                    };
                    ui.label(egui::RichText::new(s).color(c));
                });
                th::row(ui, t("Video passed on", "Hình chuyển đi"), |ui| {
                    ui.label(egui::RichText::new(format!("{sent_ps:.0} /s")).monospace());
                });
                th::row(ui, t("Control to aircraft", "Lệnh lên máy bay"), |ui| {
                    if deaf {
                        ui.label(egui::RichText::new(crate::tf!("{:.1} /s (it hears the ground only through the relay)", "{:.1} /s (máy bay chỉ nghe trạm mặt đất qua trạm chuyển tiếp)", up_ps)).color(th::WARN));
                    } else {
                        ui.label(egui::RichText::new(t("not needed: the aircraft hears the ground", "không cần: máy bay nghe được trạm mặt đất")).color(th::DIM));
                    }
                });
            });
            th::section(ui, t("Pair", "Ghép cặp"), !bound, |ui| {
                th::row(ui, t("Pair", "Cặp"), |ui| {
                    let (s, c) = if bound { (crate::tf!("in a pair ({})", "đã vào cặp ({})", g("link_tag")), th::GOOD) } else { (t("none", "chưa").to_string(), th::WARN) };
                    ui.label(egui::RichText::new(s).color(c));
                });
                th::row(ui, t("Ground board", "Mạch mặt đất"), |ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.ground).desired_width(180.0));
                });
                let busy = self.join.lock().unwrap().busy;
                let btn = ui
                    .add_enabled(!busy && !self.ground.trim().is_empty(), egui::Button::new(t("Join this ground's pair", "Vào cặp của trạm mặt đất này")))
                    .on_hover_text(t(
                        "Both boards on this network: the ground's pair and channel tables are copied to the relay board, which keeps them.",
                        "Hai mạch cùng mạng này: chép cặp và bảng kênh của trạm mặt đất sang mạch relay, mạch giữ lại.",
                    ));
                if btn.clicked() {
                    self.start_join();
                }
                let j = self.join.lock().unwrap();
                if busy {
                    ui.spinner();
                }
                if !j.msg.is_empty() {
                    ui.label(egui::RichText::new(&j.msg).color(if j.failed { th::BAD } else { th::DIM }));
                }
            });
            // the relay is a board of its own: its own licence (the DNA of its chip), its trial
            // as the ends' - open while it is not licensed
            if up {
                let addr = console_addr(&self.board);
                th::section(ui, t("Licence", "Bản quyền"), g("lic_state") != "licensed", |ui| {
                    crate::licpanel::lic_rows(ui, &kv, None, &mut self.lic_buf, &mut self.lic_status, &mut |cmd| {
                        let addr = addr.clone();
                        std::thread::spawn(move || {
                            let r = console(&addr, &cmd, Duration::from_secs(4));
                            // (the command carries the licence: only whether it went)
                            log(&format!("relay screen: licence sent to the relay board - {}", if r.is_ok() { "ok" } else { "no answer" }));
                        });
                    });
                });
            }
            ui.add_space(8.0);
            ui.vertical_centered(|ui| {
                if ui.button(t("Choose another end", "Chọn đầu khác")).clicked() {
                    self.back = true;
                }
            });
        });
        root.ctx().request_repaint_after(Duration::from_millis(500));
    }
}

impl Drop for RelayView {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}
