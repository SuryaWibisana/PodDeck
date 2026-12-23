//! What the window and the pop-up look like. Pure drawing: no state is changed here.
use crate::draw::{r, Align, Canvas, Rect};
use crate::proto::{self, Bud};
use crate::tracker::Reading;

pub const W: f32 = 400.;
pub const H: f32 = 616.;
pub const POP_W: f32 = 356.;
pub const POP_H: f32 = 172.;

pub struct Theme { pub bg: u32, pub card: u32, pub line: u32, pub text: u32, pub dim: u32, pub accent: u32, pub on_accent: u32, pub track: u32, pub good: u32, pub warn: u32, pub bad: u32 }
pub fn theme(light: bool) -> Theme {
    if light { Theme { bg: 0xFFF2F5F6, card: 0xFFFFFFFF, line: 0xFFDCE3E6, text: 0xFF14222A, dim: 0xFF566872, accent: 0xFF0B6E5B, on_accent: 0xFFFFFFFF, track: 0xFFDDE5E8, good: 0xFF13876F, warn: 0xFFB86E00, bad: 0xFFC8372D } }
    else { Theme { bg: 0xFF11191F, card: 0xFF1A252D, line: 0xFF2A3841, text: 0xFFEEF4F6, dim: 0xFF9AACB6, accent: 0xFF4FD9A6, on_accent: 0xFF07231A, track: 0xFF2D3C46, good: 0xFF4FD9A6, warn: 0xFFF2B04B, bad: 0xFFFF7A6B } }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Hit { Connect, EarPause, FastEar, CasePopup, LowWarn, Autostart, Diagnostics, Update }
pub const ORDER: [Hit; 8] = [Hit::Connect, Hit::EarPause, Hit::FastEar, Hit::CasePopup, Hit::LowWarn, Hit::Autostart, Hit::Diagnostics, Hit::Update];

const BUTTON: Rect = r(20., 262., 360., 42.);
const ROW_Y: f32 = 322.;
const ROW_H: f32 = 44.;
pub fn hit_rect(h: Hit) -> Rect {
    match h {
        Hit::Connect => BUTTON,
        Hit::EarPause => r(20., ROW_Y, 360., ROW_H),
        Hit::FastEar => r(20., ROW_Y + ROW_H, 360., ROW_H),
        Hit::CasePopup => r(20., ROW_Y + 2. * ROW_H, 360., ROW_H),
        Hit::LowWarn => r(20., ROW_Y + 3. * ROW_H, 360., ROW_H),
        Hit::Autostart => r(20., ROW_Y + 4. * ROW_H, 360., ROW_H),
        Hit::Diagnostics => r(262., 550., 118., 26.),
        Hit::Update => r(120., 578., 260., 26.),
    }
}

/// Everything needed to draw one frame.
#[derive(Clone, Default)]
pub struct View {
    pub title: String, pub status: String, pub connected: bool, pub error: bool,
    pub button: String, pub button_on: bool,
    pub model: u16, pub left: Bud, pub right: Bud, pub case_charging: bool,
    pub rl: Reading, pub rr: Reading, pub rc: Reading,
    pub fresh: bool, pub now: u64, pub footer: String,
    pub toggles: [bool; 5],
    pub hover: Option<Hit>, pub focus: Option<Hit>, pub copied: bool, pub version: String, pub update: String, pub update_link: bool,
}

pub fn ago(ms: u64) -> String {
    let s = ms / 1000;
    if s < 60 { "just now".into() } else if s < 3600 { format!("{} min ago", s / 60) } else if s < 172_800 { format!("{} h ago", s / 3600) } else { format!("{} days ago", s / 86400) }
}

fn gauge(c: &Canvas, t: &Theme, x: f32, y: f32, d: f32, val: Option<u8>, charging: bool, live: bool) {
    let w = d * 0.085;
    let q = r(x + w / 2., y + w / 2., d - w, d - w);
    c.arc(q, w, 0., 360., t.track);
    let col = match val { Some(v) if v <= 20 && !charging => t.bad, Some(v) if v <= 30 && !charging => t.warn, _ => t.good };
    let col = if live { col } else { t.dim };
    if let Some(v) = val {
        if v > 0 { c.arc(q, w, -90., (v as f32 * 3.6).min(359.9), col); }
        c.text(&format!("{v}%"), r(x, y - if charging { d * 0.05 } else { 0. }, d, d), d * 0.235, true, Align::Center, if live { t.text } else { t.dim });
    } else {
        c.text("--", r(x, y, d, d), d * 0.235, true, Align::Center, t.dim);
    }
    if charging && live { c.bolt(x + d / 2., y + d * 0.71, d / 100., col); }
}

fn bud_status(b: &Bud, fresh: bool, rd: &Reading, now: u64) -> String {
    if rd.battery.is_none() { return "No reading yet".into(); }
    if !fresh { return ago(now.saturating_sub(rd.at)); }
    if b.in_ear { "In ear" } else if b.charging { "Charging" } else if b.in_case { "In case" } else { "Out" }.into()
}
fn case_status(v: &View) -> String {
    if v.rc.battery.is_none() { return "Needs a bud in it".into(); }
    let age = v.now.saturating_sub(v.rc.at);
    if age > 60_000 { ago(age) } else if v.case_charging { "Charging".into() } else { "Not charging".into() }
}

fn gauges(c: &Canvas, t: &Theme, v: &View, x0: f32, y: f32, width: f32, d: f32, captions: bool) {
    let items: Vec<(&str, Reading, bool, bool, String)> = if proto::is_headset(v.model) {
        let rd = if v.rl.battery.is_some() { v.rl } else { v.rr };
        let b = if v.rl.battery.is_some() { &v.left } else { &v.right };
        vec![("Headphones", rd, b.charging, v.fresh,
            if v.fresh && rd.battery.is_some() && !b.charging { if v.left.in_ear || v.right.in_ear { "On head" } else { "Off head" }.into() } else { bud_status(b, v.fresh, &rd, v.now) })]
    } else {
        vec![("Left", v.rl, v.left.charging, v.fresh, bud_status(&v.left, v.fresh, &v.rl, v.now)),
             ("Right", v.rr, v.right.charging, v.fresh, bud_status(&v.right, v.fresh, &v.rr, v.now)),
             ("Case", v.rc, v.case_charging, v.now.saturating_sub(v.rc.at) < 60_000, case_status(v))]
    };
    let cell = width / items.len() as f32;
    for (i, (name, rd, ch, live, st)) in items.into_iter().enumerate() {
        let cx = x0 + cell * i as f32;
        gauge(c, t, cx + (cell - d) / 2., y, d, rd.battery, ch, live);
        c.text(name, r(cx, y + d + 6., cell, 22.), 14., true, Align::Center, t.text);
        if captions { c.text(&st, r(cx, y + d + 26., cell, 20.), 12.5, false, Align::Center, t.dim); }
    }
}

pub fn window(c: &Canvas, t: &Theme, v: &View) {
    c.clear(t.bg);
    c.text(&v.title, r(20., 16., 360., 32.), 21., true, Align::Left, t.text);
    c.round(r(24., 58., 8., 8.), 4., if v.error { t.bad } else if v.connected { t.good } else { t.dim });
    c.text(&v.status, r(36., 50., 346., 24.), 13., false, Align::Left, if v.error { t.bad } else { t.dim });

    c.round(r(20., 86., 360., 162.), 12., t.card);
    gauges(c, t, v, 26., 102., 348., 84., true);

    let hov = |h| v.hover == Some(h);
    let filled = !v.connected && v.button_on;
    let (bg, fg) = if filled { (t.accent, t.on_accent) } else { (t.card, if v.button_on { t.text } else { t.dim }) };
    c.round(BUTTON, 8., bg);
    if !filled { c.outline(BUTTON, 8., 1., t.line); }
    if hov(Hit::Connect) && v.button_on { c.round(BUTTON, 8., if filled { 0x22FFFFFF } else { t.line }); }
    c.text(&v.button, BUTTON, 14.5, true, Align::Center, fg);

    let labels = ["Pause when I take an earbud out", "Faster detection (listens constantly)", "Show pop-up when the case opens", "Warn me at 20% battery", "Start with Windows"];
    for (i, l) in labels.iter().enumerate() {
        let h = ORDER[i + 1];
        let q = hit_rect(h);
        if i > 0 { c.round(r(q.x + 4., q.y, q.w - 8., 1.), 0., t.line); }
        c.text(l, r(q.x, q.y, 290., q.h), 14., false, Align::Left, t.text);
        let on = v.toggles[i];
        let s = r(q.x + q.w - 46., q.y + 11., 42., 22.);
        c.round(s, 11., if on { t.accent } else { t.track });
        if hov(h) { c.outline(s, 11., 1.5, t.dim); }
        c.round(r(if on { s.x + 23. } else { s.x + 3. }, s.y + 3., 16., 16.), 8., if on { t.on_accent } else { t.dim });
    }

    c.text(&v.footer, r(20., 550., 240., 26.), 12., false, Align::Left, t.dim);
    let d = hit_rect(Hit::Diagnostics);
    c.text(if v.copied { "Copied" } else { "Copy diagnostics" }, d, 12., false, Align::Right, if hov(Hit::Diagnostics) { t.text } else { t.accent });

    c.text(&v.version, r(20., 578., 100., 26.), 12., false, Align::Left, t.dim);
    c.text(&v.update, hit_rect(Hit::Update), 12., false, Align::Right, if !v.update_link { t.dim } else if hov(Hit::Update) { t.text } else { t.accent });

    if let Some(f) = v.focus {
        let q = hit_rect(f);
        c.outline(if f == Hit::Connect { q.grow(3.) } else { r(q.x - 7., q.y + 2., q.w + 14., q.h - 4.) }, 8., 2., t.text);
    }
}

pub fn popup(c: &Canvas, t: &Theme, v: &View, headline: &str, urgent: bool) {
    c.clear(0);
    c.round(r(0.5, 0.5, POP_W - 1., POP_H - 1.), 14., t.card);
    c.outline(r(0.5, 0.5, POP_W - 1., POP_H - 1.), 14., 1., t.line);
    c.text(headline, r(18., 12., POP_W - 36., 26.), 15., true, Align::Left, if urgent { t.bad } else { t.text });
    gauges(c, t, v, 14., 48., POP_W - 28., 76., false);
}
