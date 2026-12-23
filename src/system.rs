//! Everything that talks to Windows: Bluetooth, audio endpoints, media keys, registry.
use crate::proto;
use std::sync::mpsc::{channel, Sender};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::*;
use windows::Devices::Bluetooth::Advertisement::*;
use windows::Foundation::TypedEventHandler;
use windows::Media::Control::*;
use windows::Win32::Devices::Bluetooth::*;
use windows::Win32::Foundation::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Registry::*;

// ---------- Bluetooth LE scanning ----------

#[derive(Default)]
struct Stats { all: AtomicU64, apple: AtomicU64, pods: AtomicU64, short: AtomicU64, last_error: Mutex<String> }

pub struct Scanner {
    w: Option<BluetoothLEAdvertisementWatcher>, on: Arc<dyn Fn(u64, i16, Vec<u8>) + Send + Sync>,
    stats: Arc<Stats>, active: bool, fast: bool, since: Instant, seen_at_start: u64, restarts: u32,
}

/// What the scanner is able to hear, so the window can name the actual problem.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Hearing { Starting, Failed, Nothing, NoPods, Pods }

impl Scanner {
    pub fn new(fast: bool, on: impl Fn(u64, i16, Vec<u8>) + Send + Sync + 'static) -> Scanner {
        let mut s = Scanner { w: None, on: Arc::new(on), stats: Arc::default(), active: get_flag("ActiveScan", true), fast, since: Instant::now(), seen_at_start: 0, restarts: 0 };
        s.restart();
        s
    }
    fn note(&self, what: &str, e: Error) { *self.stats.last_error.lock().unwrap() = format!("{what}: {} {:#010x}", e.message(), e.code().0); }

    fn build(&self) -> Result<BluetoothLEAdvertisementWatcher> {
        let w = BluetoothLEAdvertisementWatcher::new()?;
        w.SetScanningMode(if self.active { BluetoothLEScanningMode::Active } else { BluetoothLEScanningMode::Passive })?;
        // Listen almost constantly instead of in short slices. Newer Windows 11 only; ignored elsewhere.
        if self.fast { let _ = BluetoothLEAdvertisementScanParameters::LowLatency().and_then(|p| w.SetScanParameters(&p)); }
        let (on, st) = (self.on.clone(), self.stats.clone());
        w.Received(&TypedEventHandler::new(move |_, a: Ref<BluetoothLEAdvertisementReceivedEventArgs>| {
            let a = a.ok()?;
            st.all.fetch_add(1, Relaxed);
            for m in a.Advertisement()?.ManufacturerData()? {
                if m.CompanyId()? != 0x004C { continue; }
                st.apple.fetch_add(1, Relaxed);
                let buf = m.Data()?;
                let rd = windows::Storage::Streams::DataReader::FromBuffer(&buf)?;
                let mut v = vec![0u8; buf.Length()? as usize];
                rd.ReadBytes(&mut v)?;
                if let Some(p) = proto::find(&v) {
                    if !proto::has_battery(p) { st.short.fetch_add(1, Relaxed); on(0, a.RawSignalStrengthInDBm()?, p[..p.len().min(3)].to_vec()); continue; }
                    st.pods.fetch_add(1, Relaxed);
                    on(a.BluetoothAddress()?, a.RawSignalStrengthInDBm()?, p.to_vec());
                }
            }
            Ok(())
        }))?;
        let st = self.stats.clone();
        w.Stopped(&TypedEventHandler::new(move |_, a: Ref<BluetoothLEAdvertisementWatcherStoppedEventArgs>| {
            if let Ok(e) = a.ok()?.Error() { if e.0 != 0 { *st.last_error.lock().unwrap() = format!("scan stopped, BluetoothError {}", e.0); } }
            Ok(())
        }))?;
        Ok(w)
    }
    fn restart(&mut self) {
        if let Some(w) = self.w.take() { let _ = w.Stop(); }
        match self.build() {
            Ok(w) => { if let Err(e) = w.Start() { self.note("start", e); } self.w = Some(w); }
            Err(e) => self.note("create", e),
        }
        self.since = Instant::now();
        self.seen_at_start = self.stats.pods.load(Relaxed);
    }
    /// Call every couple of seconds. Revives a stopped scan, and if no AirPods broadcast has arrived
    /// for a while starts over in the other scan mode: some adapters only deliver one of the two.
    pub fn ensure_running(&mut self) {
        let quiet = self.stats.pods.load(Relaxed) == self.seen_at_start;
        if !self.running() && self.since.elapsed() > Duration::from_secs(4) { self.restarts += 1; self.restart(); }
        else if self.since.elapsed() > Duration::from_secs(25) {
            if quiet { self.active = !self.active; self.restarts += 1; self.restart(); }
            else {
                if get_flag("ActiveScan", true) != self.active { set_flag("ActiveScan", self.active); } // start with what works next time
                self.since = Instant::now(); self.seen_at_start = self.stats.pods.load(Relaxed); }
        }
    }
    pub fn set_fast(&mut self, on: bool) { self.fast = on; self.restart(); }
    pub fn running(&self) -> bool { self.w.as_ref().is_some_and(|w| w.Status() == Ok(BluetoothLEAdvertisementWatcherStatus::Started)) }
    pub fn hearing(&self) -> Hearing {
        if self.stats.pods.load(Relaxed) > 0 { Hearing::Pods }
        else if self.restarts == 0 && self.since.elapsed() < Duration::from_secs(8) { Hearing::Starting }
        else if self.stats.all.load(Relaxed) > 0 { Hearing::NoPods }
        else if self.running() { Hearing::Nothing } else { Hearing::Failed }
    }
    pub fn report(&self) -> String {
        format!("scan running {}, {} mode, fast {} (window/interval {}), {} restarts, last error: {:?}\r\nheard: {} broadcasts, {} from Apple devices, {} with AirPods battery, {} encrypted AirPods type",
            self.running(), if self.active { "active" } else { "passive" }, self.fast,
            self.w.as_ref().and_then(|w| w.ScanParameters().ok()).map_or("n/a".into(), |p| format!("{}/{}", p.ScanWindow().unwrap_or(0), p.ScanInterval().unwrap_or(0))), self.restarts, self.stats.last_error.lock().unwrap(),
            self.stats.all.load(Relaxed), self.stats.apple.load(Relaxed), self.stats.pods.load(Relaxed), self.stats.short.load(Relaxed))
    }
}

/// Bluetooth LE ability of this PC's adapter, for diagnostics.
pub fn adapter_report() -> String {
    (|| -> Result<String> {
        let a = windows::Devices::Bluetooth::BluetoothAdapter::GetDefaultAsync()?.join()?;
        Ok(format!("adapter: low energy {}, classic {}", a.IsLowEnergySupported()?, a.IsClassicSupported()?))
    })().unwrap_or_else(|e| format!("adapter: {} {:#010x}", e.message(), e.code().0))
}

// ---------- Paired devices ----------

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Device { pub mac: u64, pub name: String, pub model: Option<u16>, pub connected: bool }

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Snapshot { pub radio: bool, pub devices: Vec<Device> }

pub fn radio_on() -> bool {
    unsafe {
        let p = BLUETOOTH_FIND_RADIO_PARAMS { dwSize: size_of::<BLUETOOTH_FIND_RADIO_PARAMS>() as u32 };
        let mut h = HANDLE::default();
        match BluetoothFindFirstRadio(&p, &mut h) {
            Ok(f) => { let _ = CloseHandle(h); let _ = BluetoothFindRadioClose(f); true }
            Err(_) => false,
        }
    }
}

pub fn paired() -> Vec<Device> {
    let mut out = vec![];
    unsafe {
        let p = BLUETOOTH_DEVICE_SEARCH_PARAMS {
            dwSize: size_of::<BLUETOOTH_DEVICE_SEARCH_PARAMS>() as u32,
            fReturnAuthenticated: true.into(), fReturnRemembered: true.into(), fReturnConnected: true.into(),
            ..Default::default()
        };
        let mut i = BLUETOOTH_DEVICE_INFO { dwSize: size_of::<BLUETOOTH_DEVICE_INFO>() as u32, ..Default::default() };
        let Ok(f) = BluetoothFindFirstDevice(&p, &mut i) else { return out };
        let models = apple_product_ids();
        loop {
            let mac = i.Address.Anonymous.ullLong & 0xFFFF_FFFF_FFFF;
            let len = i.szName.iter().position(|c| *c == 0).unwrap_or(i.szName.len());
            let name = String::from_utf16_lossy(&i.szName[..len]);
            let model = models.iter().find(|m| m.0 == mac).map(|m| m.1);
            let known = model.is_some_and(|m| proto::model_name(m).is_some());
            if known || name.to_lowercase().contains("airpods") {
                out.push(Device { mac, name, model: model.filter(|_| known), connected: i.fConnected.as_bool() });
            }
            if BluetoothFindNextDevice(f, &mut i).is_err() { break; }
        }
        let _ = BluetoothFindDeviceClose(f);
    }
    out
}

fn subkeys(root: HKEY, path: &str) -> Vec<String> {
    let mut v = vec![];
    unsafe {
        let mut k = HKEY::default();
        if RegOpenKeyExW(root, &HSTRING::from(path), None, KEY_READ, &mut k).is_err() { return v; }
        for n in 0.. {
            let mut b = [0u16; 256];
            let mut len = 256u32;
            if RegEnumKeyExW(k, n, Some(PWSTR(b.as_mut_ptr())), &mut len, None, None, None, None).is_err() { break; }
            v.push(String::from_utf16_lossy(&b[..len as usize]));
        }
        let _ = RegCloseKey(k);
    }
    v
}

/// (device address, product id) from keys like `{service}_VID&0001004c_PID&2014\...&AABBCCDDEEFF_C00000000`.
fn apple_product_ids() -> Vec<(u64, u16)> {
    const ROOT: &str = r"SYSTEM\CurrentControlSet\Enum\BTHENUM";
    let mut v = vec![];
    for k in subkeys(HKEY_LOCAL_MACHINE, ROOT) {
        let u = k.to_uppercase();
        if !u.contains("VID&0001004C") { continue; }
        let Some(pid) = u.split("PID&").nth(1).and_then(|s| u16::from_str_radix(s.get(..4)?, 16).ok()) else { continue };
        for inst in subkeys(HKEY_LOCAL_MACHINE, &format!(r"{ROOT}\{k}")) {
            if let Some(mac) = inst.split(['&', '_']).find(|s| s.len() == 12).and_then(|s| u64::from_str_radix(s, 16).ok()) {
                if mac != 0 && !v.contains(&(mac, pid)) { v.push((mac, pid)); }
            }
        }
    }
    v
}

// ---------- Connect / disconnect ----------

/// Asks the Bluetooth audio driver to connect or drop the headphones, as the Windows sound panel does.
fn set_connected(mac: u64, on: bool) -> std::result::Result<(), String> {
    let hex = format!("{mac:012x}");
    let e = |s: &'static str| move |x: Error| format!("{s}: {} ({:#010x})", x.message(), x.code().0);
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(e("audio service"))?;
        let list = en.EnumAudioEndpoints(eAll, DEVICE_STATE(DEVICE_STATEMASK_ALL)).map_err(e("audio devices"))?;
        let (mut found, mut done, mut last) = (false, false, String::new());
        for i in 0..list.GetCount().unwrap_or(0) {
            let r = (|| -> Result<Option<()>> {
                let topo: IDeviceTopology = list.Item(i)?.Activate(CLSCTX_ALL, None)?;
                let p = topo.GetConnector(0)?.GetDeviceIdConnectedTo()?;
                let id = p.to_string().unwrap_or_default();
                CoTaskMemFree(Some(p.0 as _));
                if !id.to_lowercase().contains(&hex) { return Ok(None); }
                found = true;
                let ks: IKsControl = en.GetDevice(&HSTRING::from(id))?.Activate(CLSCTX_ALL, None)?;
                let prop = KSIDENTIFIER { Anonymous: KSIDENTIFIER_0 { Anonymous: KSIDENTIFIER_0_0 {
                    Set: KSPROPSETID_BtAudio,
                    Id: if on { KSPROPERTY_ONESHOT_RECONNECT.0 } else { KSPROPERTY_ONESHOT_DISCONNECT.0 } as u32,
                    Flags: KSPROPERTY_TYPE_GET,
                } } };
                let mut n = 0;
                ks.KsProperty(&prop, size_of::<KSIDENTIFIER>() as u32, std::ptr::null_mut(), 0, &mut n)?;
                Ok(Some(()))
            })();
            match r { Ok(Some(())) => done = true, Err(x) if found => last = e("driver")(x), _ => {} }
        }
        if done { Ok(()) } else if !found { Err("Windows has no audio device for these AirPods. Pair them again.".into()) } else { Err(last) }
    }
}

pub enum Cmd { Set(u64, bool) }
pub enum Report { Adapter(String), State(Snapshot), Result(bool, std::result::Result<(), String>) }

/// Background thread: polls paired devices and carries out connect requests, so the window never freezes.
pub fn device_thread(report: impl Fn(Report) + Send + 'static) -> Sender<Cmd> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
        report(Report::Adapter(adapter_report()));
        let snap = || { let radio = radio_on(); Snapshot { radio, devices: if radio { paired() } else { vec![] } } };
        loop {
            report(Report::State(snap()));
            match rx.recv_timeout(Duration::from_secs(3)) {
                Ok(Cmd::Set(mac, on)) => {
                    let mut res = set_connected(mac, on);
                    if res.is_ok() {
                        let t = Instant::now();
                        loop {
                            let s = snap();
                            let now = s.devices.iter().any(|d| d.mac == mac && d.connected);
                            if now == on { report(Report::State(s)); break; }
                            if t.elapsed() > Duration::from_secs(12) {
                                res = Err(if on { "They didn't answer. Open the case or put them in, then try again." }
                                    else { "Windows kept the connection open. Try again." }.into());
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(400));
                        }
                    }
                    report(Report::Result(on, res));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => break,
            }
        }
    });
    tx
}

// ---------- Media ----------

pub enum Media { Pause, Resume, Forget }

/// Pauses whatever is playing and later resumes only that, and only if it is still paused.
pub fn media_thread() -> Sender<Media> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
        let mut paused: Vec<(GlobalSystemMediaTransportControlsSession, Instant)> = vec![];
        let status = |s: &GlobalSystemMediaTransportControlsSession| s.GetPlaybackInfo().and_then(|i| i.PlaybackStatus());
        for m in rx {
            match m {
                Media::Pause => {
                    let _ = (|| -> Result<()> {
                        for s in GlobalSystemMediaTransportControlsSessionManager::RequestAsync()?.join()?.GetSessions()? {
                            if status(&s) == Ok(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing) && s.TryPauseAsync()?.join()? {
                                paused.push((s, Instant::now()));
                            }
                        }
                        Ok(())
                    })();
                }
                Media::Resume => for (s, t) in paused.drain(..) {
                    if t.elapsed() < Duration::from_secs(300) && status(&s) == Ok(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused) {
                        let _ = s.TryPlayAsync().and_then(|o| o.join());
                    }
                },
                Media::Forget => paused.clear(),
            }
        }
    });
    tx
}

// ---------- Registry: settings, autostart, theme ----------

const KEY: &str = r"Software\PodDeck";
const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

fn read_dword(path: &str, name: &str) -> Option<u32> {
    let (mut v, mut n) = (0u32, 4u32);
    unsafe { RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(path), &HSTRING::from(name), RRF_RT_REG_DWORD, None, Some(&mut v as *mut _ as _), Some(&mut n)) }.is_ok().then_some(v)
}
pub fn get_flag(name: &str, default: bool) -> bool { read_dword(KEY, name).map_or(default, |v| v != 0) }
pub fn set_flag(name: &str, on: bool) {
    let v = on as u32;
    unsafe { let _ = RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(KEY), &HSTRING::from(name), REG_DWORD.0, Some(&v as *const _ as _), 4); }
}
/// Last known case battery, kept so it is still shown after a restart.
pub fn load_case(mac: u64) -> Option<(u8, u64)> {
    let v = read_dword(KEY, &format!("Case{mac:012x}"))?;
    let t = read_dword(KEY, &format!("CaseTime{mac:012x}"))?;
    (v <= 100).then_some((v as u8, t as u64 * 1000))
}
pub fn save_case(mac: u64, percent: u8, at_ms: u64) {
    for (n, v) in [(format!("Case{mac:012x}"), percent as u32), (format!("CaseTime{mac:012x}"), (at_ms / 1000) as u32)] {
        unsafe { let _ = RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(KEY), &HSTRING::from(n), REG_DWORD.0, Some(&v as *const _ as _), 4); }
    }
}
pub fn light_theme() -> bool { read_dword(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "AppsUseLightTheme") == Some(1) }
pub fn light_taskbar() -> bool { read_dword(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize", "SystemUsesLightTheme") == Some(1) }

fn run_command() -> String { format!("\"{}\" --tray", std::env::current_exe().unwrap_or_default().display()) }
pub fn autostart() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(RUN), w!("PodDeck"), RRF_RT_REG_SZ, None, None, None) }.is_ok()
}
pub fn set_autostart(on: bool) {
    unsafe {
        if on {
            let c = HSTRING::from(run_command());
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(RUN), w!("PodDeck"), REG_SZ.0, Some(c.as_ptr() as _), (c.len() as u32 + 1) * 2);
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, &HSTRING::from(RUN), w!("PodDeck"));
        }
    }
}
/// Keeps the startup entry pointing at the exe if the user moved it.
pub fn refresh_autostart() { if autostart() { set_autostart(true); } }
