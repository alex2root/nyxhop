//! Same-channel relay (`nyx-relay --same`): when this ground wants the relay's copies.
//!
//! The relay sends again every block it hears. Where the direct path is good that only costs:
//! its copies reach the ground ~20 dB above the aircraft's, the receiver's gain is set for one of
//! the two, and a copy on air when the aircraft sends its next block wipes that block out (bench
//! 29/10, aircraft -10 dB: NACKs x8, delay p50 40 -> 116 ms). So the ground says "!relay 0|1" up
//! to the aircraft, which says it on to the relay on the video channel (nyx-tx worker,
//! relay_wish_now).
//!
//! While the relay is quiet the ground sees the direct path as it is: nothing for SILENT, pictures
//! given up, or most blocks missing call the relay at once. A few blocks missing do not: the
//! transmitter's rate choice runs the link with 5-25 % of first copies lost on purpose (bench
//! 29/10), the retransmissions fill them. While the relay sends, the direct path cannot be seen,
//! so now and then the ground asks it to be quiet and watches; each try that fails doubles the
//! wait before the next. A failed try costs a short gap that the relay fills when it is back (it
//! sends again first what it heard while quiet).

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// no block at all for this long: the relay is wanted (SILENT_TRY on a try without it, which
/// the relay has just carried: a picture every 33 ms)
const SILENT: Duration = Duration::from_millis(300);
const SILENT_TRY: Duration = Duration::from_millis(150);
/// first copies missing over LOSS_WIN at or above this share: the relay is wanted
const HOLES_ON: f32 = 0.5;
const LOSS_WIN: Duration = Duration::from_millis(500);
/// ... counted over at least this many blocks (a picture or so)
const LOSS_MIN_BLOCKS: u64 = 10;
/// pictures given up over LOST_WIN at or above this: the relay is wanted
const LOST_ON: u64 = 2;
const LOST_WIN: Duration = Duration::from_secs(1);
/// time with the relay on before a try without it, doubled for each try in a row that failed
const TRY_FIRST: Duration = Duration::from_secs(5);
const TRY_MAX: Duration = Duration::from_secs(30);
/// a try without the relay that lasts this long held: the direct path is good again
const TRY_HOLDS: Duration = Duration::from_secs(3);

/// The counters the ground's receive loop keeps (cumulative).
#[derive(Clone, Copy, Default, Debug)]
pub struct Counts {
    /// blocks delivered (the first copy of each)
    pub ok: u64,
    /// copies of blocks already delivered (shown only: a relay's copy and the aircraft's seldom
    /// both decode, the receiver's gain suits one of them)
    pub dup: u64,
    /// sequence numbers skipped on the way (before any retransmission)
    pub holes: u64,
    /// pictures given up
    pub lost: u64,
}

pub struct RelayWish {
    on: bool,
    /// when `on` last changed
    since: Instant,
    /// a try without the relay still on trial (when it began)
    trial: Option<Instant>,
    /// tries in a row that failed
    fails: u32,
    last_ok: Instant,
    last: Counts,
    hist: VecDeque<(Instant, Counts)>,
}

impl RelayWish {
    /// The relay starts as wanted: that is what it does before it hears any wish.
    pub fn new(now: Instant) -> Self {
        RelayWish {
            on: true,
            since: now,
            trial: None,
            fails: 0,
            last_ok: now,
            last: Counts::default(),
            hist: VecDeque::new(),
        }
    }

    pub fn on(&self) -> bool {
        self.on
    }

    fn delta(&self, now: Instant, win: Duration) -> Counts {
        let old = self
            .hist
            .iter()
            .find(|(t, _)| now.duration_since(*t) <= win)
            .map_or(self.last, |(_, c)| *c);
        Counts {
            ok: self.last.ok - old.ok,
            dup: self.last.dup - old.dup,
            holes: self.last.holes - old.holes,
            lost: self.last.lost - old.lost,
        }
    }

    /// One look at the counters (every ~100 ms). Some(why) when the wish changed.
    pub fn tick(&mut self, now: Instant, c: Counts) -> Option<String> {
        if c.ok > self.last.ok {
            self.last_ok = now;
        }
        self.last = c;
        self.hist.push_back((now, c));
        while self.hist.front().is_some_and(|(t, _)| now.duration_since(*t) > LOST_WIN) {
            self.hist.pop_front();
        }
        if !self.on {
            let d = self.delta(now, LOSS_WIN);
            let seen = d.ok + d.holes;
            let holes = if seen >= LOSS_MIN_BLOCKS { d.holes as f32 / seen as f32 } else { 0.0 };
            let lost = self.delta(now, LOST_WIN).lost;
            let quiet_ms = now.duration_since(self.last_ok).as_millis();
            let silent = if self.trial.is_some() { SILENT_TRY } else { SILENT };
            let why = if quiet_ms >= silent.as_millis() {
                format!("no block for {quiet_ms} ms")
            } else if lost >= LOST_ON {
                format!("{lost} pictures given up in {} s", LOST_WIN.as_secs())
            } else if holes >= HOLES_ON {
                format!("{:.0} % of {seen} blocks missing", holes * 100.0)
            } else {
                if self.trial.is_some_and(|t| now.duration_since(t) >= TRY_HOLDS) {
                    self.trial = None;
                    self.fails = 0;
                }
                return None;
            };
            let failed = self.trial.take().is_some();
            if failed {
                self.fails = (self.fails + 1).min(5);
            }
            self.on = true;
            self.since = now;
            return Some(format!("on: {why}{}", if failed { " (the try without it failed)" } else { "" }));
        }
        let wait = (TRY_FIRST * (1u32 << self.fails)).min(TRY_MAX);
        if now.duration_since(self.since) >= wait {
            let d = self.delta(now, LOST_WIN);
            self.on = false;
            self.since = now;
            self.trial = Some(now);
            return Some(format!(
                "off: trying the direct path (try #{}; last second {} blocks, {} twice)",
                self.fails + 1, d.ok, d.dup
            ));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `secs` of ticks at 100 ms: `per` = (blocks, copies, holes, pictures lost) a tick
    fn run(w: &mut RelayWish, t: &mut Instant, c: &mut Counts, secs: f32, per: (u64, u64, u64, u64)) -> Vec<bool> {
        let mut out = Vec::new();
        for _ in 0..(secs * 10.0) as usize {
            *t += Duration::from_millis(100);
            c.ok += per.0;
            c.dup += per.1;
            c.holes += per.2;
            c.lost += per.3;
            w.tick(*t, *c);
            out.push(w.on());
        }
        out
    }

    #[test]
    fn good_direct_path_turns_the_relay_off_and_keeps_it_off() {
        let (mut t, mut c) = (Instant::now(), Counts::default());
        let mut w = RelayWish::new(t);
        let v = run(&mut w, &mut t, &mut c, 6.0, (24, 0, 0, 0));
        assert!(!v[v.len() - 1]);
        // direct only, a fifth of the first copies lost (the rate choice), none of the pictures
        let v = run(&mut w, &mut t, &mut c, 30.0, (20, 0, 5, 0));
        assert!(v.iter().all(|on| !on));
    }

    #[test]
    fn dead_direct_path_tries_ever_more_seldom() {
        let (mut t, mut c) = (Instant::now(), Counts::default());
        let mut w = RelayWish::new(t);
        let mut offs = Vec::new();
        let t0 = t;
        for _ in 0..1800 {
            t += Duration::from_millis(100);
            // with the relay: every block; without it: nothing
            if w.on() {
                c.ok += 24;
            }
            if w.tick(t, c).is_some() && !w.on() {
                offs.push(t.duration_since(t0).as_secs());
            }
        }
        // 5 s, then 10, 20, 30, 30 ... apart (plus the 0.3 s each try lasts): 5, 15, 35, 65, 95 ...
        assert_eq!(offs.len(), 7, "{offs:?}");
        assert!(offs[1] - offs[0] >= 10 && offs[2] - offs[1] >= 20 && offs[4] - offs[3] >= 30, "{offs:?}");
    }

    #[test]
    fn lost_pictures_or_most_blocks_missing_call_the_relay_at_once() {
        for per in [(20, 0, 0, 1), (8, 0, 16, 0)] {
            let (mut t, mut c) = (Instant::now(), Counts::default());
            let mut w = RelayWish::new(t);
            run(&mut w, &mut t, &mut c, 6.0, (24, 0, 0, 0));
            assert!(!w.on());
            let v = run(&mut w, &mut t, &mut c, 0.5, per);
            assert!(v[v.len() - 1], "{per:?}");
        }
    }
}
