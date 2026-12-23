//! Window, tray icon, pop-up and the message loop that ties the parts together.
use crate::draw::{self, r, Canvas};
use crate::proto::{self, Advert, Bud};
use crate::system::{self as sys, Cmd, Hearing, Device, Media, Report, Scanner, Snapshot};
use crate::tracker::{Event, Tracker};
use crate::ui::{self, Hit, View};
use crate::update::{self, Ask, State};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::mpsc::Sender;
use std::time::Instant;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::{Dwm::*, Gdi::*};
use windows::Win32::System::{DataExchange::*, LibraryLoader::GetModuleHandleW, Memory::*, Threading::CreateMutexW};
use windows::Win32::UI::{Controls::WM_MOUSELEAVE, HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*};

const CLASS: PCWSTR = w!("PodDeckMain");
const POP_CLASS: PCWSTR = w!("PodDeckPopup");
const WM_TRAY: u32 = WM_APP + 1;
const WM_BLE: u32 = WM_APP + 2;
const WM_DEV: u32 = WM_APP + 3;
const WM_SHOW: u32 = WM_APP + 4;
const WM_UPD: u32 = WM_APP + 5;
const T_TICK: usize = 1;
const T_POP: usize = 2;
const M_OPEN: usize = 1;
const M_CONNECT: usize = 2;
const M_QUIT: usize = 3;

struct App {
    hwnd: HWND, pop: HWND, start: Instant,
    tracker: Tracker, snap: Snapshot, have_snap: bool,
    scanner: Option<Scanner>, adapter: String,
    dev: Sender<Cmd>, media: Sender<Media>,
    busy: Option<bool>, error: Option<String>,
    ear_pause: bool, fast_ear: bool, case_saved: Option<u8>, case_popup: bool, low_warn: bool, autostart: bool,
    hover: Option<Hit>, focus: Option<Hit>, copied_at: Option<u64>,
    log: VecDeque<String>, demo: bool, icon: HICON, tip: String,
    light: bool, taskbar_msg: u32, upd: State, upd_tx: Sender<Ask>, short_log: u32,
}

// Work that sends window messages is queued and run after the App borrow ends, so a message that
// arrives while we are inside Windows can never find the state locked.
enum Do { Popup(String, bool), Tray, Paint, OpenBluetoothSettings, Copy(String), Quit }

thread_local! { static APP: RefCell<Option<App>> = const { RefCell::new(None) }; }

fn with(f: impl FnOnce(&mut App) -> Vec<Do>) {
    let todo = APP.with(|a| a.try_borrow_mut().ok().and_then(|mut a| a.as_mut().map(f))).unwrap_or_default();
    for d in todo { run(d); }
}
fn peek<T>(f: impl FnOnce(&App) -> T) -> Option<T> { APP.with(|a| a.try_borrow().ok().and_then(|a| a.as_ref().map(f))) }

impl App {
    fn now(&self) -> u64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64) }
    fn say(&mut self, s: String) {
        if self.log.len() >= 60 { self.log.pop_front(); }
        self.log.push_back(format!("{:>7.1}s {s}", self.start.elapsed().as_secs_f32()));
    }
    /// The pair on show: connected first, then whichever paired model is nearby, then the first.
    fn device(&self) -> Option<&Device> {
        let d = &self.snap.devices;
        let near = self.tracker.advert.map(|a| a.model);
        d.iter().find(|d| d.connected).or_else(|| d.iter().find(|d| d.model.is_some() && d.model == near)).or(d.first())
    }
    fn accepts(&self, model: u16) -> bool {
        match self.device() {
            Some(d) if d.connected && d.model.is_some() => d.model == Some(model),
            Some(_) => proto::model_name(model).is_some()
                && (self.snap.devices.iter().any(|d| d.model.is_none()) || self.snap.devices.iter().any(|d| d.model == Some(model))),
            None => false,
        }
    }
    fn view(&self) -> View {
        let now = self.now();
        let (t, dev) = (&self.tracker, self.device());
        let connected = dev.is_some_and(|d| d.connected);
        let model = dev.and_then(|d| d.model).or(t.advert.map(|a| a.model)).unwrap_or(0);
        let name = proto::model_name(model).unwrap_or("AirPods");
        let ad = t.advert.unwrap_or_default();
        let fresh = t.fresh(now);
        let no_radio = self.have_snap && !self.snap.radio;
        let none = self.have_snap && self.snap.radio && dev.is_none();
        let (status, error) = if let Some(e) = &self.error { (e.clone(), true) }
            else if no_radio { ("Bluetooth is off or not available".into(), true) }
            else if none { ("Pair them once in Windows Bluetooth settings".into(), false) }
            else if !self.have_snap { ("Looking for your AirPods".into(), false) }
            else { (format!("{name}, {}", if connected { "connected" } else { "not connected" }), false) };
        let button = match self.busy { Some(true) => "Connecting...", Some(false) => "Disconnecting...",
            None if no_radio || none => "Open Bluetooth settings", None if connected => "Disconnect", None => "Connect" };
        let footer = if no_radio || none || !self.have_snap { String::new() }
            
            else if t.advert.is_none() { match self.scanner.as_ref().map(|s| s.hearing()) {
                Some(Hearing::Failed) => "Bluetooth scan won't start on this PC",
                Some(Hearing::Nothing) => "Scan is on but hears no devices",
                Some(Hearing::NoPods) => "No battery signal from AirPods yet",
                Some(Hearing::Pods) => "Hears AirPods, but can't match yours",
                _ => "Listening for your AirPods",
            }.into() }
            else { format!("Battery read {}", ui::ago(now.saturating_sub(t.seen))) };
        View {
            title: if none { "No AirPods paired".into() } else { dev.map(|d| d.name.clone()).filter(|n| !n.is_empty()).unwrap_or(name.into()) },
            status, connected, error, button: button.into(), button_on: self.busy.is_none() && self.have_snap,
            model, left: ad.left, right: ad.right, case_charging: ad.case_charging,
            rl: t.left, rr: t.right, rc: t.case, fresh, now, footer,
            toggles: [self.ear_pause, self.fast_ear, self.case_popup, self.low_warn, self.autostart],
            hover: self.hover, focus: self.focus, copied: self.copied_at.is_some_and(|c| now.saturating_sub(c) < 2500),
            version: format!("Version {}", update::CURRENT),
            update: match &self.upd {
                State::Idle => "Check for updates".into(), State::Checking => "Checking...".into(),
                State::Current => "Up to date. Check again".into(), State::Available(v) => format!("Update to {v}"),
                State::Installing | State::Restart => "Updating...".into(), State::Failed(e) => e.clone(),
            },
            update_link: !matches!(self.upd, State::Checking | State::Installing | State::Restart),
        }
    }
    fn lowest(&self) -> Option<u8> { [self.tracker.left.battery, self.tracker.right.battery].into_iter().flatten().min() }

    fn on_packet(&mut self, addr: u64, rssi: i16, raw: &[u8]) -> Vec<Do> {
        let Some(ad) = proto::parse(raw) else {
            self.short_log += 1;
            if self.short_log <= 15 { self.say(format!("no battery inside, rssi {rssi} {raw:02x?}")); }
            return vec![];
        };
        let ok = self.accepts(ad.model);
        // Bytes after the first nine are encrypted and identify the owner, so they are never logged.
        let line = format!("rssi {rssi} {:02x?} {}", &raw[..raw.len().min(9)], if ok { "used" } else { "other model" });
        if self.log.back().map_or(true, |l| l.split_once("s ").map(|x| x.1.split(' ').skip(2).collect::<Vec<_>>()) != Some(line.split(' ').skip(2).collect())) { self.say(line); }
        if !ok { return vec![]; }
        let connected = self.device().is_some_and(|d| d.connected);
        let now = self.now();
        let mut out = vec![Do::Tray, Do::Paint];
        for e in self.tracker.feed(now, addr, rssi, ad, connected) {
            self.say(format!("{e:?}"));
            match e {
                Event::LidOpened if self.case_popup => {
                    let n = self.view().title; out.push(Do::Popup(n, false));
                }
                Event::EarOut if self.ear_pause => { let _ = self.media.send(Media::Pause); }
                Event::EarIn if self.ear_pause => { let _ = self.media.send(Media::Resume); }
                Event::Low(side, p) if self.low_warn => {
                    out.push(Do::Popup(if proto::is_headset(ad.model) { format!("Headphones at {p}%") } else { format!("{side} earbud at {p}%") }, true));
                }
                _ => {}
            }
        }
        if let (Some(c), Some(d)) = (ad.case, self.device()) {
            if self.case_saved != Some(c) { sys::save_case(d.mac, c, now); self.case_saved = Some(c); }
        }
        out
    }
    fn on_report(&mut self, rep: Report) -> Vec<Do> {
        let mut out = vec![Do::Tray, Do::Paint];
        match rep {
            Report::Adapter(s) => self.adapter = s,
            Report::State(s) => {
                let was = self.device().cloned();
                if s != self.snap || !self.have_snap { self.say(format!("devices: radio {} {:?}", s.radio, s.devices.iter().map(|d| (d.model.map(|m| format!("{m:04x}")), d.connected)).collect::<Vec<_>>())); }
                let first = !self.have_snap;
                self.snap = s; self.have_snap = true;
                let is = self.device().cloned();
                if was.as_ref().map(|d| d.mac) != is.as_ref().map(|d| d.mac) && !first { self.tracker.reset(); }
                if was.as_ref().map(|d| d.mac) != is.as_ref().map(|d| d.mac) {
                    self.case_saved = None;
                    if let Some((p, at)) = is.as_ref().and_then(|d| sys::load_case(d.mac)) {
                        self.tracker.case = crate::tracker::Reading { battery: Some(p), at };
                    }
                }
                let (a, b) = (was.is_some_and(|d| d.connected), is.as_ref().is_some_and(|d| d.connected));
                if a != b {
                    self.error = None;
                    if !b { let _ = self.media.send(Media::Forget); }
                    if b && !first && self.case_popup { out.push(Do::Popup(format!("{} connected", is.unwrap().name), false)); }
                }
            }
            Report::Result(on, res) => {
                self.say(format!("{} -> {res:?}", if on { "connect" } else { "disconnect" }));
                self.busy = None; self.error = res.err();
            }
        }
        out
    }
    fn on_update(&mut self, s: State, asked: bool) -> Vec<Do> {
        self.say(format!("update: {s:?}"));
        self.upd = s;
        match &self.upd {
            State::Restart => vec![Do::Quit],
            State::Available(v) if !asked => vec![Do::Paint, Do::Popup(format!("PodDeck {v} is available"), false)],
            _ => vec![Do::Paint],
        }
    }
    fn act(&mut self, h: Hit) -> Vec<Do> {
        match h {
            Hit::Connect => {
                if self.busy.is_some() || !self.have_snap { return vec![]; }
                self.error = None;
                match self.device().cloned() {
                    Some(d) if self.snap.radio => {
                        self.busy = Some(!d.connected);
                        if self.demo { self.busy = None; self.snap.devices[0].connected = !d.connected; }
                        else { let _ = self.dev.send(Cmd::Set(d.mac, !d.connected)); }
                    }
                    _ => return vec![Do::OpenBluetoothSettings],
                }
            }
            Hit::EarPause => { self.ear_pause ^= true; sys::set_flag("EarPause", self.ear_pause); }
            Hit::FastEar => {
                self.fast_ear ^= true; sys::set_flag("FastEar", self.fast_ear);
                if let Some(s) = &mut self.scanner { s.set_fast(self.fast_ear); }
            }
            Hit::CasePopup => { self.case_popup ^= true; sys::set_flag("CasePopup", self.case_popup); }
            Hit::LowWarn => { self.low_warn ^= true; sys::set_flag("LowWarn", self.low_warn); }
            Hit::Autostart => { sys::set_autostart(!self.autostart); self.autostart = sys::autostart(); }
            Hit::Update => match self.upd {
                State::Checking | State::Installing | State::Restart => {}
                State::Available(_) => { let _ = self.upd_tx.send(Ask::Install); }
                _ => { let _ = self.upd_tx.send(Ask::Check); }
            },
            Hit::Diagnostics => { self.copied_at = Some(self.now()); return vec![Do::Copy(self.diagnostics()), Do::Paint]; }
        }
        vec![Do::Tray, Do::Paint]
    }
    fn diagnostics(&self) -> String {
        let mut s = format!("PodDeck {}, running {} s\r\n{}\r\n{}\r\nsignal in use: {:?}\r\n", env!("CARGO_PKG_VERSION"), self.start.elapsed().as_secs(), self.adapter,
            self.scanner.as_ref().map(|s| s.report()).unwrap_or_default(), self.tracker.advert);
        for l in &self.log { s.push_str(l); s.push_str("\r\n"); }
        s
    }
    fn tick(&mut self) -> Vec<Do> {
        if self.demo { self.demo_step(); return vec![Do::Tray, Do::Paint]; }
        if let Some(s) = &mut self.scanner { s.ensure_running(); }
        vec![Do::Tray, Do::Paint]
    }
    fn demo_step(&mut self) {
        let now = self.now();
        let ad = Advert { model: 0x2014,
            left: Bud { battery: Some(80), in_ear: true, ..Default::default() },
            right: Bud { battery: Some(20), in_ear: false, in_case: false, ..Default::default() },
            case: Some(60), case_charging: true, lid_open: None };
        self.tracker.feed(now, 1, -50, ad, false);
    }
}

fn scale(h: HWND) -> f32 { unsafe { GetDpiForWindow(h) }.max(96) as f32 / 96. }

fn run(d: Do) {
    unsafe {
        match d {
            Do::Paint => if let Some(h) = peek(|a| a.hwnd) { let _ = InvalidateRect(Some(h), None, false); },
            Do::Tray => update_tray(),
            Do::Popup(t, urgent) => show_popup(&t, urgent),
            Do::OpenBluetoothSettings => { ShellExecuteW(None, w!("open"), w!("ms-settings:bluetooth"), None, None, SW_SHOWNORMAL); }
            Do::Quit => if let Some(h) = peek(|a| a.hwnd) { let _ = DestroyWindow(h); },
            Do::Copy(s) => {
                let Some(h) = peek(|a| a.hwnd) else { return };
                let u: Vec<u16> = s.encode_utf16().chain([0]).collect();
                if OpenClipboard(Some(h)).is_err() { return; }
                let _ = EmptyClipboard();
                if let Ok(m) = GlobalAlloc(GMEM_MOVEABLE, u.len() * 2) {
                    let p = GlobalLock(m) as *mut u16;
                    std::ptr::copy_nonoverlapping(u.as_ptr(), p, u.len());
                    let _ = GlobalUnlock(m);
                    let _ = SetClipboardData(13, Some(HANDLE(m.0))); // CF_UNICODETEXT
                }
                let _ = CloseClipboard();
            }
        }
    }
}

fn tray_data(h: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: h, uID: 1, ..Default::default() }
}
fn update_tray() {
    let Some((h, low, conn, old_tip, old_icon, v)) = peek(|a| (a.hwnd, a.lowest(), a.device().is_some_and(|d| d.connected), a.tip.clone(), a.icon, a.view())) else { return };
    let p = |x: Option<u8>| x.map_or("--".into(), |v| format!("{v}%"));
    let light = sys::light_taskbar();
    let head = v.title.chars().take(60).collect::<String>();
    let tip = if v.rl.battery.is_none() && v.rr.battery.is_none() { format!("{head}\n{}", v.status.chars().take(60).collect::<String>()) }
        else if proto::is_headset(v.model) { format!("{head}\nBattery {}", p(low)) }
        else { format!("{head}\nLeft {}  Right {}  Case {}", p(v.rl.battery), p(v.rr.battery), p(v.rc.battery)) };
    let key = format!("{tip}|{conn}|{light}|{}", v.fresh);
    if key == old_tip { return; }
    let n = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForWindow(h).max(96)) }.max(16);
    let c = Canvas::new(n, n, n as f32 / 16.);
    c.clear(0);
    let t = ui::theme(light);
    let fg = if light { 0xFF14222A } else { 0xFFFFFFFF };
    c.arc(r(1.5, 1.5, 13., 13.), 2.6, 0., 360., if light { 0x55000000 } else { 0x55FFFFFF });
    if let Some(b) = low {
        c.arc(r(1.5, 1.5, 13., 13.), 2.6, -90., (b as f32 * 3.6).min(359.9), if b <= 20 { t.bad } else if conn { t.good } else { fg });
    }
    if conn { c.round(r(5.5, 5.5, 5., 5.), 2.5, fg); }
    let icon = c.icon();
    let mut d = tray_data(h);
    d.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE;
    d.uCallbackMessage = WM_TRAY;
    d.hIcon = icon;
    for (i, u) in tip.encode_utf16().take(127).enumerate() { d.szTip[i] = u; }
    unsafe {
        let done = Shell_NotifyIconW(NIM_MODIFY, &d).as_bool() || Shell_NotifyIconW(NIM_ADD, &d).as_bool();
        if !old_icon.is_invalid() { let _ = DestroyIcon(old_icon); }
        with(|a| { a.icon = icon; a.tip = if done { key } else { String::new() }; vec![] });
    }
}

fn show_popup(head: &str, urgent: bool) {
    let Some((p, main, v, light)) = peek(|a| (a.pop, a.hwnd, a.view(), a.light)) else { return };
    unsafe {
        // The main window already shows this if the user is looking at it.
        if !urgent && GetForegroundWindow() == main && IsWindowVisible(main).as_bool() { return; }
        // Stay out of the way of full-screen games, films and slide shows.
        if let Ok(s) = SHQueryUserNotificationState() {
            if s == QUNS_BUSY || s == QUNS_RUNNING_D3D_FULL_SCREEN || s == QUNS_PRESENTATION_MODE { return; }
        }
        let k = scale(p);
        let (w, h) = ((ui::POP_W * k) as i32, (ui::POP_H * k) as i32);
        let c = Canvas::new(w, h, k);
        ui::popup(&c, &ui::theme(light), &v, head, urgent);
        c.flush();
        let mut wa = RECT::default();
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut wa as *mut _ as _), Default::default());
        let m = (14. * k) as i32;
        let bf = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8, ..Default::default() };
        let _ = UpdateLayeredWindow(p, None, Some(&POINT { x: wa.right - w - m, y: wa.bottom - h - m }), Some(&SIZE { cx: w, cy: h }),
            Some(c.dc), Some(&POINT::default()), COLORREF(0), Some(&bf), ULW_ALPHA);
        let _ = ShowWindow(p, SW_SHOWNOACTIVATE);
        SetTimer(Some(p), T_POP, if urgent { 8000 } else { 5000 }, None);
    }
}

fn show_main(h: HWND) { unsafe { let _ = ShowWindow(h, SW_SHOW); let _ = ShowWindow(h, SW_RESTORE); let _ = SetForegroundWindow(h); } }

fn menu(h: HWND) {
    let Some(v) = peek(|a| a.view()) else { return };
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(m, MF_STRING, M_OPEN, w!("Open PodDeck"));
        let _ = AppendMenuW(m, if v.button_on { MF_STRING } else { MF_STRING | MF_GRAYED }, M_CONNECT, &HSTRING::from(v.button));
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(m, MF_STRING, M_QUIT, w!("Quit"));
        let _ = SetMenuDefaultItem(m, M_OPEN as u32, 0);
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let _ = SetForegroundWindow(h);
        let c = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, None, h, None);
        let _ = DestroyMenu(m);
        match c.0 as usize { M_OPEN => show_main(h), M_CONNECT => with(|a| a.act(Hit::Connect)), M_QUIT => { let _ = DestroyWindow(h); } _ => {} }
    }
}

fn style_titlebar(h: HWND, light: bool) {
    unsafe {
        let dark = BOOL::from(!light);
        let _ = DwmSetWindowAttribute(h, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);
        let c = ui::theme(light).bg;
        let bgr = COLORREF((c & 0xFF) << 16 | (c & 0xFF00) | (c >> 16 & 0xFF)); // Windows 11 only; ignored on 10
        let _ = DwmSetWindowAttribute(h, DWMWA_CAPTION_COLOR, &bgr as *const _ as _, 4);
    }
}

fn frame(k: f32) -> (i32, i32) {
    let mut q = RECT { left: 0, top: 0, right: (ui::W * k).round() as i32, bottom: (ui::H * k).round() as i32 };
    unsafe { let _ = AdjustWindowRectExForDpi(&mut q, STYLE, false, WINDOW_EX_STYLE(0), (k * 96.) as u32); }
    (q.right - q.left, q.bottom - q.top)
}
const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_OVERLAPPED.0 | WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0);

fn hit(h: HWND, l: LPARAM) -> Option<Hit> {
    let k = scale(h);
    let (x, y) = ((l.0 as i16) as f32 / k, ((l.0 >> 16) as i16) as f32 / k);
    ui::ORDER.into_iter().find(|i| ui::hit_rect(*i).has(x, y))
}

extern "system" fn main_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match m {
            WM_BLE => { let b = Box::from_raw(l.0 as *mut (u64, i16, Vec<u8>)); with(|a| a.on_packet(b.0, b.1, &b.2)); }
            WM_DEV => { let b = Box::from_raw(l.0 as *mut Report); with(|a| a.on_report(*b)); }
            WM_UPD => { let b = Box::from_raw(l.0 as *mut (State, bool)); with(|a| a.on_update(b.0, b.1)); }
            WM_SHOW => show_main(h),
            WM_TRAY => match l.0 as u32 { WM_LBUTTONUP => show_main(h), WM_RBUTTONUP => menu(h), _ => {} },
            WM_TIMER => with(|a| a.tick()),
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(h, &mut ps);
                if let Some((v, light)) = peek(|a| (a.view(), a.light)) {
                    let mut q = RECT::default();
                    let _ = GetClientRect(h, &mut q);
                    if q.right > 0 && q.bottom > 0 {
                        let c = Canvas::new(q.right, q.bottom, scale(h));
                        ui::window(&c, &ui::theme(light), &v);
                        c.flush();
                        let _ = BitBlt(dc, 0, 0, c.w, c.h, Some(c.dc), 0, 0, SRCCOPY);
                    }
                }
                let _ = EndPaint(h, &ps);
            }
            WM_MOUSEMOVE => {
                let i = hit(h, l);
                let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut t);
                with(|a| if a.hover != i { a.hover = i; vec![Do::Paint] } else { vec![] });
            }
            WM_MOUSELEAVE => with(|a| { a.hover = None; vec![Do::Paint] }),
            WM_SETCURSOR if l.0 as u16 as u32 == HTCLIENT => {
                let on = peek(|a| a.hover.is_some()).unwrap_or(false);
                SetCursor(LoadCursorW(None, if on { IDC_HAND } else { IDC_ARROW }).ok());
                return LRESULT(1);
            }
            WM_LBUTTONUP => { let i = hit(h, l); with(|a| { a.focus = None; i.map_or(vec![], |i| a.act(i)) }); }
            WM_KEYDOWN => match VIRTUAL_KEY(w.0 as u16) {
                VK_TAB => {
                    let back = GetKeyState(VK_SHIFT.0 as i32) < 0;
                    with(|a| {
                        let n = ui::ORDER.len();
                        let i = a.focus.and_then(|f| ui::ORDER.iter().position(|o| *o == f));
                        a.focus = Some(ui::ORDER[match (i, back) { (None, false) => 0, (None, true) => n - 1, (Some(i), false) => (i + 1) % n, (Some(i), true) => (i + n - 1) % n }]);
                        vec![Do::Paint]
                    });
                }
                VK_SPACE | VK_RETURN => with(|a| a.focus.map_or(vec![], |f| a.act(f))),
                VK_ESCAPE => { let _ = ShowWindow(h, SW_HIDE); }
                _ => {}
            },
            WM_CLOSE => { let _ = ShowWindow(h, SW_HIDE); } // keep running in the tray
            WM_DPICHANGED => {
                let q = &*(l.0 as *const RECT);
                let _ = SetWindowPos(h, None, q.left, q.top, q.right - q.left, q.bottom - q.top, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            WM_SETTINGCHANGE => {
                let light = sys::light_theme();
                style_titlebar(h, light);
                with(|a| { a.light = light; vec![Do::Tray, Do::Paint] });
            }
            WM_DESTROY => { let _ = Shell_NotifyIconW(NIM_DELETE, &tray_data(h)); PostQuitMessage(0); }
            // Explorer restarted: the tray is empty, so add the icon again.
            _ if peek(|a| a.taskbar_msg) == Some(m) && m != 0 => with(|a| { a.tip.clear(); vec![Do::Tray] }),
            _ => return DefWindowProcW(h, m, w, l),
        }
    }
    LRESULT(0)
}

extern "system" fn pop_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match m {
            WM_TIMER => { let _ = KillTimer(Some(h), T_POP); let _ = ShowWindow(h, SW_HIDE); }
            WM_LBUTTONUP => { let _ = ShowWindow(h, SW_HIDE); if let Some(m) = peek(|a| a.hwnd) { show_main(m); } }
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            _ => return DefWindowProcW(h, m, w, l),
        }
    }
    LRESULT(0)
}

pub fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |s: &str| args.iter().any(|a| a == s);
    let demo = has("--demo");
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        if !demo {
            let mut taken = true;
            // Right after an update the old version may need a moment to close.
            for _ in 0..if has("--updated") { 50 } else { 1 } {
                let one = CreateMutexW(None, false, w!("PodDeckSingleInstance"));
                taken = GetLastError() == ERROR_ALREADY_EXISTS;
                if !taken { std::mem::forget(one); break; }
                if let Ok(one) = one { let _ = CloseHandle(one); }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            if taken {
                if let Ok(h) = FindWindowW(CLASS, None) { let _ = PostMessageW(Some(h), WM_SHOW, WPARAM(0), LPARAM(0)); }
                return Ok(());
            }
            update::cleanup();
        }
        draw::startup();
        let inst: HINSTANCE = GetModuleHandleW(None)?.into();
        let icon = LoadIconW(Some(inst), PCWSTR(1 as _)).unwrap_or_default();
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(main_proc), hInstance: inst, lpszClassName: CLASS, hIcon: icon, ..Default::default() });
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(pop_proc), hInstance: inst, lpszClassName: POP_CLASS, hCursor: LoadCursorW(None, IDC_HAND)?, ..Default::default() });
        let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), CLASS, w!("PodDeck"), STYLE, CW_USEDEFAULT, CW_USEDEFAULT, 400, 560, None, None, Some(inst), None)?;
        let (fw, fh) = frame(scale(hwnd));
        let mut wa = RECT::default();
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut wa as *mut _ as _), Default::default());
        let _ = SetWindowPos(hwnd, None, (wa.right + wa.left - fw) / 2, ((wa.bottom + wa.top - fh) / 2).max(wa.top), fw, fh, SWP_NOZORDER);
        let pop = CreateWindowExW(WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, POP_CLASS, None, WS_POPUP, 0, 0, 10, 10, None, None, Some(inst), None)?;

        // Worker threads hand results to the window as boxed messages.
        let raw = hwnd.0 as isize;
        let post = move |msg: u32, p: *mut core::ffi::c_void| PostMessageW(Some(HWND(raw as _)), msg, WPARAM(0), LPARAM(p as isize)).is_ok();
        let scanner = (!demo).then(|| Scanner::new(sys::get_flag("FastEar", true), move |a, s, d| {
            let b = Box::into_raw(Box::new((a, s, d)));
            if !post(WM_BLE, b as _) { drop(Box::from_raw(b)); }
        }));
        let light = if has("--light") { true } else if has("--dark") { false } else { sys::light_theme() };
        APP.with(|a| *a.borrow_mut() = Some(App {
            hwnd, pop, start: Instant::now(), tracker: Tracker::default(), snap: Snapshot::default(), have_snap: false,
            scanner, adapter: String::new(), dev: std::sync::mpsc::channel().0, media: sys::media_thread(), busy: None, error: None,
            ear_pause: sys::get_flag("EarPause", true), fast_ear: sys::get_flag("FastEar", true), case_saved: None, case_popup: sys::get_flag("CasePopup", true), low_warn: sys::get_flag("LowWarn", true),
            autostart: sys::autostart(), hover: None, focus: None, copied_at: None, log: VecDeque::new(), demo,
            icon: HICON::default(), tip: String::new(), light, taskbar_msg: RegisterWindowMessageW(w!("TaskbarCreated")),
            upd: State::Idle, short_log: 0, upd_tx: std::sync::mpsc::channel().0,
        }));
        style_titlebar(hwnd, light);
        if demo {
            with(|a| {
                a.snap = Snapshot { radio: true, devices: vec![Device { mac: 1, name: "Demo AirPods Pro".into(), model: Some(0x2014), connected: true }] };
                a.have_snap = true; a.demo_step();
                vec![Do::Tray]
            });
        } else {
            sys::refresh_autostart();
            let tx = sys::device_thread(move |rep| {
                let b = Box::into_raw(Box::new(rep));
                if !post(WM_DEV, b as _) { drop(Box::from_raw(b)); }
            });
            let utx = update::thread(move |s, asked| {
                let b = Box::into_raw(Box::new((s, asked)));
                if !post(WM_UPD, b as _) { drop(Box::from_raw(b)); }
            });
            with(|a| { a.dev = tx; a.upd_tx = utx; a.tick() });
        }
        SetTimer(Some(hwnd), T_TICK, 2000, None);
        if !has("--tray") { show_main(hwnd); }
        if has("--popup") { show_popup("Demo AirPods Pro", false); }
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() { let _ = TranslateMessage(&m); DispatchMessageW(&m); }
    }
    Ok(())
}
