//! Decides which broadcasts are *your* AirPods and turns them into events.
//! AirPods rotate their Bluetooth LE address, so there is no fixed ID to match on: we filter by
//! the model paired with this PC and by signal strength, then stay with one sender.
use crate::proto::{Advert, Bud};

#[derive(Clone, Debug, PartialEq)]
pub enum Event { LidOpened, EarOut, EarIn, Low(&'static str, u8) }

struct Sender { addr: u64, rssi: f32, last: u64 }

#[derive(Clone, Copy, Default, Debug)]
pub struct Reading { pub battery: Option<u8>, pub at: u64 }

#[derive(Default)]
pub struct Tracker {
    senders: Vec<Sender>,
    current: Option<u64>,
    pub advert: Option<Advert>,
    pub seen: u64,
    pub left: Reading,
    pub right: Reading,
    pub case: Reading,
    ears: Option<u8>,
    pending: Option<(u8, u64)>,
    lid: bool,
    lid_popup_at: Option<u64>,
    warned: [bool; 2],
}

const FORGET: u64 = 15_000;
const EAR_DEBOUNCE: u64 = 350;

impl Tracker {
    pub fn reset(&mut self) { *self = Self::default(); }
    pub fn fresh(&self, now: u64) -> bool { self.advert.is_some() && now.saturating_sub(self.seen) < 30_000 }

    fn similar(&self, a: &Advert) -> bool {
        let near = |x: Option<u8>, y: Option<u8>| match (x, y) { (Some(x), Some(y)) => x.abs_diff(y) <= 10, _ => true };
        self.advert.map_or(false, |c| near(c.left.battery, a.left.battery) && near(c.right.battery, a.right.battery))
    }

    pub fn feed(&mut self, now: u64, addr: u64, rssi: i16, a: Advert, connected: bool) -> Vec<Event> {
        // Bodies absorb Bluetooth, so allow a weaker signal once we know they are on this PC.
        if (rssi as i32) < if connected { -92 } else { -75 } { return vec![]; }
        self.senders.retain(|s| now.saturating_sub(s.last) < FORGET);
        let smoothed = match self.senders.iter_mut().find(|s| s.addr == addr) {
            Some(s) => { s.rssi = s.rssi * 0.7 + rssi as f32 * 0.3; s.last = now; s.rssi }
            None => { self.senders.push(Sender { addr, rssi: rssi as f32, last: now }); rssi as f32 }
        };
        let cur = self.senders.iter().find(|s| Some(s.addr) == self.current);
        let take = match cur {
            None => !self.senders.iter().any(|s| s.addr != addr && s.rssi > smoothed + 8.0),
            Some(c) if c.addr == addr => true,
            Some(c) => smoothed > c.rssi + 12.0 || (self.similar(&a) && smoothed > c.rssi - 12.0),
        };
        if !take { return vec![]; }
        self.current = Some(addr);

        let mut ev = vec![];
        let gap = now.saturating_sub(self.seen);
        let was_known = self.advert.is_some() && gap < 30_000;

        for (slot, v) in [(&mut self.left, a.left.battery), (&mut self.right, a.right.battery), (&mut self.case, a.case)] {
            if v.is_some() { *slot = Reading { battery: v, at: now }; }
        }

        let open = a.lid_open == Some(true);
        if open && (!self.lid || !was_known) && self.lid_popup_at.map_or(true, |t| now - t > 8_000) {
            self.lid_popup_at = Some(now);
            ev.push(Event::LidOpened);
        }
        if a.lid_open.is_some() || !was_known { self.lid = open; }

        let n = a.left.in_ear as u8 + a.right.in_ear as u8;
        if !connected || !was_known { self.ears = Some(n); self.pending = None; }
        else if Some(n) == self.ears { self.pending = None; }
        else {
            match self.pending {
                Some((p, t)) if p == n => if now - t >= EAR_DEBOUNCE {
                    ev.push(if n < self.ears.unwrap_or(0) { Event::EarOut } else { Event::EarIn });
                    self.ears = Some(n); self.pending = None;
                },
                _ => self.pending = Some((n, now)),
            }
        }

        for (i, (name, b)) in [("Left", a.left), ("Right", a.right)].into_iter().enumerate() {
            let Bud { battery: Some(p), charging, .. } = b else { continue };
            if p <= 20 && !charging {
                if connected && !self.warned[i] { self.warned[i] = true; ev.push(Event::Low(name, p)); }
            } else if p > 30 || charging { self.warned[i] = false; }
        }

        self.advert = Some(a);
        self.seen = now;
        ev
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ad(l: u8, r: u8, le: bool, re: bool) -> Advert {
        Advert { model: 0x2014, left: Bud { battery: Some(l), in_ear: le, ..Default::default() },
            right: Bud { battery: Some(r), in_ear: re, ..Default::default() }, ..Default::default() }
    }
    #[test] fn ear_out_then_in_is_debounced() {
        let mut t = Tracker::default();
        assert!(t.feed(1000, 1, -50, ad(80, 80, true, true), true).is_empty());
        assert!(t.feed(1200, 1, -50, ad(80, 80, true, false), true).is_empty());
        assert_eq!(t.feed(1600, 1, -50, ad(80, 80, true, false), true), vec![Event::EarOut]);
        assert!(t.feed(1800, 1, -50, ad(80, 80, true, true), true).is_empty());
        assert!(t.feed(1900, 1, -50, ad(80, 80, true, false), true).is_empty()); // blip ignored
        t.feed(2000, 1, -50, ad(80, 80, true, true), true);
        assert_eq!(t.feed(2400, 1, -50, ad(80, 80, true, true), true), vec![Event::EarIn]);
    }
    #[test] fn no_ear_events_when_not_on_this_pc() {
        let mut t = Tracker::default();
        t.feed(0, 1, -50, ad(80, 80, true, true), false);
        for i in 1..9 { assert!(t.feed(i * 300, 1, -50, ad(80, 80, false, false), false).is_empty()); }
    }
    #[test] fn ignores_a_strangers_pair() {
        let mut t = Tracker::default();
        t.feed(0, 1, -50, ad(80, 80, true, true), true);
        for i in 1..20 { t.feed(i * 200, 9, -58, ad(30, 40, false, false), true); t.feed(i * 200 + 50, 1, -52, ad(80, 80, true, true), true); }
        assert_eq!(t.left.battery, Some(80));
        assert!(t.feed(5000, 9, -80, ad(30, 40, false, false), false).is_empty());
    }
    #[test] fn follows_address_rotation() {
        let mut t = Tracker::default();
        t.feed(0, 1, -50, ad(80, 80, true, true), true);
        t.feed(500, 2, -53, ad(70, 80, true, true), true);
        assert_eq!(t.left.battery, Some(70));
    }
    #[test] fn low_warns_once() {
        let mut t = Tracker::default();
        assert_eq!(t.feed(0, 1, -50, ad(20, 80, true, true), true), vec![Event::Low("Left", 20)]);
        assert!(t.feed(500, 1, -50, ad(20, 80, true, true), true).is_empty());
        assert!(t.feed(900, 1, -50, ad(10, 80, true, true), true).is_empty());
    }
    #[test] fn lid_opens_once_per_opening() {
        let mut t = Tracker::default();
        let c = |o| Advert { lid_open: Some(o), ..ad(80, 80, false, false) };
        assert_eq!(t.feed(10, 1, -50, c(true), false), vec![Event::LidOpened]);
        assert!(t.feed(300, 1, -50, c(true), false).is_empty());
        t.feed(9000, 1, -50, c(false), false);
        assert_eq!(t.feed(9500, 1, -50, c(true), false), vec![Event::LidOpened]);
    }
    #[test] fn keeps_last_case_reading() {
        let mut t = Tracker::default();
        t.feed(0, 1, -50, Advert { case: Some(60), ..ad(80, 80, false, false) }, false);
        t.feed(500, 1, -50, ad(80, 80, true, true), false);
        assert_eq!(t.case.battery, Some(60));
    }
}
