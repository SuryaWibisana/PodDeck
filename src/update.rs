//! Self-update from GitHub Releases.
//! Each release holds PodDeck.exe and version.txt ("1.2.0 <sha256 of the exe>").
//! The new exe is accepted only if its hash matches, then swapped in and restarted.
#[cfg(windows)] use std::{path::PathBuf, sync::mpsc::{channel, Sender}, time::Duration};
#[cfg(windows)] use windows::{core::*, Win32::{Networking::WinHttp::*, Security::Cryptography::*}};

/// Set PODDECK_FEED while compiling to test against another server.
#[cfg(windows)]
const FEED: &str = match option_env!("PODDECK_FEED") { Some(u) => u, None => "https://github.com/SuryaWibisana/PodDeck/releases" };
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

pub fn version(s: &str) -> Option<(u32, u32, u32)> {
    let mut p = s.trim().trim_start_matches('v').split('.').map(|x| x.parse().ok());
    let v = (p.next()??, p.next()??, p.next()??);
    p.next().is_none().then_some(v)
}
/// Reads version.txt; only plain x.y.z and a 64-digit hash get through, so neither can alter a path or URL.
pub fn manifest(s: &str) -> Option<(String, String)> {
    let mut w = s.split_whitespace();
    let (v, h) = (w.next()?, w.next()?);
    let (a, b, c) = version(v)?;
    (h.len() == 64 && h.bytes().all(|x| x.is_ascii_hexdigit())).then(|| (format!("{a}.{b}.{c}"), h.to_lowercase()))
}
pub fn newer(v: &str) -> bool { version(v) > version(CURRENT) }

#[derive(Clone, Debug, PartialEq)]
pub enum State { Idle, Checking, Current, Available(String), Installing, Failed(String), Restart }

#[cfg(windows)] pub enum Ask { Check, Install }

#[cfg(windows)]
struct H(*mut core::ffi::c_void);
#[cfg(windows)]
impl Drop for H { fn drop(&mut self) { if !self.0.is_null() { unsafe { let _ = WinHttpCloseHandle(self.0); } } } }

#[cfg(windows)]
fn get(url: &str, max: usize) -> std::result::Result<Vec<u8>, String> {
    let offline = |e: Error| format!("No connection ({:#010x})", e.code().0);
    let (tls, rest) = match url.split_once("://") { Some(("https", r)) => (true, r), Some((_, r)) => (false, r), None => return Err("bad address".into()) };
    let (host, path) = rest.split_once('/').ok_or("bad address")?;
    let (host, port) = match host.split_once(':') { Some((h, p)) => (h, p.parse().unwrap_or(80)), None => (host, if tls { 443 } else { 80 }) };
    let mk = |p: *mut core::ffi::c_void| if p.is_null() { Err(offline(Error::from_thread())) } else { Ok(H(p)) };
    unsafe {
        let s = mk(WinHttpOpen(w!("PodDeck"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, None, None, 0))?;
        let _ = WinHttpSetTimeouts(s.0, 10_000, 10_000, 15_000, 30_000);
        let c = mk(WinHttpConnect(s.0, &HSTRING::from(host), port, 0))?;
        let r = mk(WinHttpOpenRequest(c.0, w!("GET"), &HSTRING::from(format!("/{path}")), None, None, std::ptr::null(),
            if tls { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) }))?;
        WinHttpSendRequest(r.0, None, None, 0, 0, 0).map_err(offline)?;
        WinHttpReceiveResponse(r.0, std::ptr::null_mut()).map_err(offline)?;
        let (mut code, mut n) = (0u32, 4u32);
        WinHttpQueryHeaders(r.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, None, Some(&mut code as *mut _ as _), &mut n, std::ptr::null_mut()).map_err(offline)?;
        if code == 404 { return Err("No release found".into()); }
        if code != 200 { return Err(format!("Server answered {code}")); }
        let mut out = vec![];
        let mut b = vec![0u8; 65536];
        loop {
            let mut got = 0;
            WinHttpReadData(r.0, b.as_mut_ptr() as _, b.len() as u32, &mut got).map_err(offline)?;
            if got == 0 { return Ok(out); }
            out.extend_from_slice(&b[..got as usize]);
            if out.len() > max { return Err("Download too large".into()); }
        }
    }
}

#[cfg(windows)]
fn sha256(d: &[u8]) -> Option<String> {
    let mut h = [0u8; 32];
    unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, d, &mut h) }.is_ok().then(|| h.iter().map(|b| format!("{b:02x}")).collect())
}
#[cfg(windows)]
fn latest() -> std::result::Result<(String, String), String> {
    let t = get(&format!("{FEED}/latest/download/version.txt"), 1024)?;
    manifest(&String::from_utf8_lossy(&t)).ok_or("Update info is damaged".into())
}
#[cfg(windows)]
fn paths() -> (PathBuf, PathBuf, PathBuf) {
    let me = std::env::current_exe().unwrap_or_default();
    (me.with_extension("new"), me.with_extension("old"), me)
}
#[cfg(windows)]
fn install() -> std::result::Result<(), String> {
    let (v, hash) = latest()?;
    if !newer(&v) { return Err("Already up to date".into()); }
    let exe = get(&format!("{FEED}/download/v{v}/PodDeck.exe"), 50 << 20)?;
    if !exe.starts_with(b"MZ") || sha256(&exe).as_deref() != Some(&hash) { return Err("Download damaged, not installed".into()); }
    let (new, old, me) = paths();
    let denied = |_| "Can't write to this folder. Move PodDeck elsewhere.".to_string();
    std::fs::write(&new, &exe).map_err(denied)?;
    let _ = std::fs::remove_file(&old);
    // Windows lets a running exe be renamed but not overwritten.
    std::fs::rename(&me, &old).map_err(denied)?;
    if std::fs::rename(&new, &me).is_err() { let _ = std::fs::rename(&old, &me); return Err("Could not replace the app".into()); }
    if std::process::Command::new(&me).arg("--updated").spawn().is_err() {
        let _ = std::fs::remove_file(&me); let _ = std::fs::rename(&old, &me);
        return Err("New version would not start; kept this one".into());
    }
    Ok(())
}
/// Deletes what the previous update left behind.
#[cfg(windows)]
pub fn cleanup() { let (new, old, _) = paths(); let _ = std::fs::remove_file(new); let _ = std::fs::remove_file(old); }

/// Checks shortly after start and every 12 hours; installs only when asked.
#[cfg(windows)]
pub fn thread(report: impl Fn(State, bool) + Send + 'static) -> Sender<Ask> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut wait = Duration::from_secs(5);
        loop {
            let r = rx.recv_timeout(wait);
            wait = Duration::from_secs(12 * 3600);
            match r {
                Ok(Ask::Install) => { report(State::Installing, true); match install() { Ok(()) => report(State::Restart, true), Err(e) => report(State::Failed(e), true) } }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                ask => {
                    let asked = ask.is_ok();
                    if asked { report(State::Checking, true); }
                    match latest() {
                        Ok((v, _)) if newer(&v) => report(State::Available(v), asked),
                        Ok(_) => report(State::Current, asked),
                        Err(e) => if asked { report(State::Failed(e), true) }, // stay quiet when offline
                    }
                }
            }
        }
    });
    tx
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn compares_versions() {
        assert!(newer("99.0.0") && !newer("0.9.9") && !newer(CURRENT) && !newer("junk"));
        assert!(version("1.10.0") > version("1.9.9") && version("1.2").is_none() && version("1.2.3.4").is_none());
    }
    #[test] fn reads_only_clean_manifests() {
        let h = "AB".repeat(32);
        assert_eq!(manifest(&format!("v1.3.0 {h}\r\n")), Some(("1.3.0".into(), h.to_lowercase())));
        assert!(manifest("").is_none() && manifest("1.3.0 abc").is_none() && manifest(&format!("../x {h}")).is_none());
    }
}
