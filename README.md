# PodDeck

AirPods battery, connection and ear detection for Windows 10 and 11 (64-bit). No installer, no driver. It goes online only to look for updates on GitHub.

## Use
1. Pair the AirPods once in Windows Settings > Bluetooth (hold the case button until the light blinks white).
2. Run `PodDeck.exe`. Closing the window keeps it in the tray; right-click the tray icon to quit.
3. `PodDeck.exe --demo` shows the interface with made-up data.

## Updates
PodDeck checks GitHub Releases after starting and every 12 hours. Click **Update to x.y.z** at the bottom of the window to install.
To publish one, raise `version` in `Cargo.toml` and push to `main`.

## Limits
- Battery moves in 10% steps: that is all AirPods broadcast openly.
- The case only reports its battery while an earbud is inside and the lid is open. Older readings are greyed out with their age.
- Noise control (ANC, Transparency) needs a kernel driver on Windows and is not included.
- If someone next to you has the same model, their battery can be picked up by mistake. The strongest signal wins.

## Remove
Turn off "Start with Windows", quit, delete the exe. Settings are in `HKEY_CURRENT_USER\Software\PodDeck`.

## Build
On Windows, install Rust and run `cargo build --release`. `cargo test` checks the packet decoder and tracking rules.

- `src/proto.rs` advertisement decoder
- `src/tracker.rs` picks your AirPods, raises lid, ear and low-battery events
- `src/system.rs` Bluetooth, audio, media and registry calls
- `src/ui.rs`, `src/draw.rs`, `src/app.rs` interface

The advertisement layout was worked out from public reverse-engineering documentation (LibrePods). Not affiliated with Apple.
