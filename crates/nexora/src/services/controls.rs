//! The Controls tab's service: reads and changes the machine's quick controls
//! — Wi-Fi (and connected SSID), Bluetooth, mobile hotspot (and client count),
//! power mode overlay scheme, display projection topology, display brightness
//! and default microphone mute — carrying out what the Controls page asks
//! (`Command::Controls`). Master volume and output mute reuse the already
//! running `services::audio::AudioService`.
//!
//! Idle cost: started lazily the first time the Controls page opens
//! (`services/mod.rs`), sleeps whenever the page is closed, the island is
//! collapsed, the session is locked or the display is off. While open on
//! screen it refreshes every 3 s (WinRT radios and tethering expose no public
//! push events to unpackaged desktop apps) and right after every command.
//!
//! The self-test's copy (`start_selftest`) never touches the OS: states are
//! canned and taps only flip the local model, so no automated test ever
//! changes a radio, display mode, hotspot or brightness level.

use crate::events::{AppEvent, EventSink};
use nexora_core::controls::{AirplaneSaved, ControlsCmd, ControlsState, PowerMode, ProjectMode, Radio};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How often the snapshot refreshes while the Controls page is open on screen.
const REFRESH: Duration = Duration::from_secs(3);

struct Queue {
    open: bool,
    on_battery: bool,
    cmds: Vec<ControlsCmd>,
    shutdown: bool,
}

struct Shared {
    q: Mutex<Queue>,
    cv: Condvar,
}

/// The Controls tab's service. `start` for the app, `start_selftest` for
/// scripted screenshots (same behavior, zero OS calls).
pub struct ControlsService {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl ControlsService {
    fn spawn(sink: EventSink, fake: bool) -> ControlsService {
        let shared = Arc::new(Shared {
            q: Mutex::new(Queue { open: false, on_battery: false, cmds: Vec::new(), shutdown: false }),
            cv: Condvar::new(),
        });
        let worker = shared.clone();
        let thread = std::thread::Builder::new()
            .name("nexora-controls".into())
            .spawn(move || run(&worker, &sink, fake))
            .ok();
        ControlsService { shared, thread }
    }

    pub fn start(sink: EventSink) -> ControlsService {
        ControlsService::spawn(sink, false)
    }

    #[allow(dead_code)]
    pub fn start_selftest(sink: EventSink) -> ControlsService {
        ControlsService::spawn(sink, true)
    }

    /// The page became visible (open && expanded && unlocked && display on) or hid.
    pub fn set_open(&self, open: bool) {
        let mut q = self.shared.q.lock().unwrap_or_else(|e| e.into_inner());
        if q.open != open {
            q.open = open;
            self.shared.cv.notify_all();
        }
    }

    /// Windows switched between AC power and battery: power mode reads the
    /// active overlay scheme for the current source.
    pub fn set_on_battery(&self, on_battery: bool) {
        let mut q = self.shared.q.lock().unwrap_or_else(|e| e.into_inner());
        if q.on_battery != on_battery {
            q.on_battery = on_battery;
            self.shared.cv.notify_all();
        }
    }

    /// Enqueue a tap or slider change from the Controls page.
    pub fn cmd(&self, c: ControlsCmd) {
        let mut q = self.shared.q.lock().unwrap_or_else(|e| e.into_inner());
        q.cmds.push(c);
        self.shared.cv.notify_all();
    }
}

impl Drop for ControlsService {
    fn drop(&mut self) {
        {
            let mut q = self.shared.q.lock().unwrap_or_else(|e| e.into_inner());
            q.shutdown = true;
        }
        self.shared.cv.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(shared: &Shared, sink: &EventSink, fake: bool) {
    #[cfg(windows)]
    let _com = (!fake).then(ComGuard::enter_mta);
    let mut os = OsCache::default();
    let mut model = ControlsState::default();
    let mut airplane_saved: Option<AirplaneSaved> = None;
    loop {
        let (cmds, open, on_battery) = {
            let mut g = shared.q.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if g.shutdown {
                    return;
                }
                if !g.cmds.is_empty() || g.open {
                    break;
                }
                g = shared.cv.wait(g).unwrap_or_else(|e| e.into_inner());
            }
            let cmds = std::mem::take(&mut g.cmds);
            (cmds, g.open, g.on_battery)
        };
        let cmds = coalesce_brightness(cmds);
        let had_cmds = !cmds.is_empty();
        for c in cmds {
            apply(&mut model, &mut airplane_saved, &mut os, c, sink, fake);
        }
        if open {
            // Keep any transient command error visible for the immediate snapshot.
            let prev_status = had_cmds.then(|| model.status.clone()).flatten();
            model = snapshot(model, on_battery, &mut os, fake);
            if prev_status.is_some() {
                model.status = prev_status;
            }
            sink.send(AppEvent::Controls(Box::new(model.clone())));
            let until = Instant::now() + REFRESH;
            let mut g = shared.q.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                let Some(wait) = until.checked_duration_since(Instant::now()) else { break };
                let (guard, _) = shared.cv.wait_timeout(g, wait).unwrap_or_else(|e| e.into_inner());
                g = guard;
                if g.shutdown || !g.open || !g.cmds.is_empty() {
                    break;
                }
            }
        }
    }
}

/// Collapse bursts of brightness slider drags down to the latest target value
/// while preserving the ordering of all other commands.
fn coalesce_brightness(cmds: Vec<ControlsCmd>) -> Vec<ControlsCmd> {
    let last_bright = cmds.iter().rposition(|c| matches!(c, ControlsCmd::SetBrightness(_)));
    cmds.into_iter()
        .enumerate()
        .filter(|(i, c)| !matches!(c, ControlsCmd::SetBrightness(_)) || Some(*i) == last_bright)
        .collect::<Vec<_>>()
        .into_iter()
        .map(|(_, c)| c)
        .collect()
}

fn apply(
    model: &mut ControlsState,
    airplane_saved: &mut Option<AirplaneSaved>,
    os: &mut OsCache,
    c: ControlsCmd,
    sink: &EventSink,
    fake: bool,
) {
    model.status = None;
    match c {
        ControlsCmd::ToggleRadio(radio) => {
            let current = match radio {
                Radio::Wifi => model.wifi,
                Radio::Bluetooth => model.bluetooth,
            };
            let now_on = !current.unwrap_or(true);
            if fake {
                model.set_radio(radio, now_on);
                if now_on {
                    *airplane_saved = None;
                } else if let Some(saved) = airplane_saved.as_mut() {
                    saved.clear_if_on(radio);
                }
            } else {
                match set_radio(radio, now_on) {
                    Ok(()) => {
                        model.set_radio(radio, now_on);
                        if now_on {
                            *airplane_saved = None;
                        } else if let Some(saved) = airplane_saved.as_mut() {
                            saved.clear_if_on(radio);
                        }
                    }
                    Err(msg) => model.status = Some(msg.into()),
                }
            }
        }
        ControlsCmd::SetAirplane(on) => {
            if fake {
                if on {
                    let saved = AirplaneSaved::capture(model);
                    *airplane_saved = Some(saved);
                    if model.wifi.is_some() {
                        model.wifi = Some(false);
                        model.wifi_ssid = None;
                    }
                    if model.bluetooth.is_some() {
                        model.bluetooth = Some(false);
                    }
                    model.airplane = Some(true);
                } else {
                    if let Some(saved) = airplane_saved.take() {
                        if let Some(w) = saved.wifi {
                            model.wifi = Some(w);
                        }
                        if let Some(b) = saved.bluetooth {
                            model.bluetooth = Some(b);
                        }
                    }
                    model.airplane = Some(false);
                }
            } else if on {
                let saved = AirplaneSaved::capture(model);
                let mut any_ok = false;
                let mut first_err: Option<&'static str> = None;
                if saved.wifi.is_some() {
                    match set_radio(Radio::Wifi, false) {
                        Ok(()) => {
                            model.wifi = Some(false);
                            model.wifi_ssid = None;
                            any_ok = true;
                        }
                        Err(e) => first_err = first_err.or(Some(e)),
                    }
                }
                if saved.bluetooth.is_some() {
                    match set_radio(Radio::Bluetooth, false) {
                        Ok(()) => {
                            model.bluetooth = Some(false);
                            any_ok = true;
                        }
                        Err(e) => first_err = first_err.or(Some(e)),
                    }
                }
                if any_ok {
                    *airplane_saved = Some(saved);
                    model.airplane = model.airplane_effective().or(Some(true));
                    model.status = first_err.map(Into::into);
                } else {
                    model.status = Some(first_err.unwrap_or("No radios available").into());
                }
            } else {
                let mut first_err: Option<&'static str> = None;
                if let Some(saved) = airplane_saved.take() {
                    if let Some(w) = saved.wifi {
                        match set_radio(Radio::Wifi, w) {
                            Ok(()) => model.wifi = Some(w),
                            Err(e) => first_err = first_err.or(Some(e)),
                        }
                    }
                    if let Some(b) = saved.bluetooth {
                        match set_radio(Radio::Bluetooth, b) {
                            Ok(()) => model.bluetooth = Some(b),
                            Err(e) => first_err = first_err.or(Some(e)),
                        }
                    }
                }
                model.airplane = Some(false);
                model.status = first_err.map(Into::into);
            }
        }
        ControlsCmd::SetHotspot(on) => {
            if fake {
                model.hotspot = Some(on);
                model.hotspot_busy = false;
                if !on {
                    model.hotspot_clients = 0;
                }
            } else {
                match set_hotspot(on) {
                    Ok(()) => {
                        model.hotspot = Some(on);
                        model.hotspot_busy = false;
                        if !on {
                            model.hotspot_clients = 0;
                        }
                    }
                    Err(msg) => model.status = Some(msg.into()),
                }
            }
        }
        ControlsCmd::SetPower(mode) => {
            if fake {
                model.power = mode;
            } else {
                match set_power_mode(mode) {
                    Ok(()) => model.power = mode,
                    Err(msg) => model.status = Some(msg.into()),
                }
            }
        }
        ControlsCmd::SetProject(mode) => {
            if fake {
                model.project = mode;
            } else {
                match set_project(mode) {
                    Ok(()) => model.project = mode,
                    Err(msg) => model.status = Some(msg.into()),
                }
            }
        }
        ControlsCmd::SetBrightness(level) => {
            let level = level.min(100);
            if fake {
                model.set_brightness(level);
            } else {
                match set_brightness(os, level) {
                    Ok(()) => model.set_brightness(level),
                    Err(msg) => model.status = Some(msg.into()),
                }
            }
        }
        ControlsCmd::ToggleMicMute => {
            if fake {
                model.mic_muted = Some(!model.mic_muted.unwrap_or(false));
            } else {
                match toggle_mic_mute() {
                    Ok(muted) => model.mic_muted = Some(muted),
                    Err(msg) => model.status = Some(msg.into()),
                }
            }
        }
        // Handled directly on the UI thread via AudioService / shell.rs.
        ControlsCmd::SetVolume(_) | ControlsCmd::ToggleMute | ControlsCmd::OpenSettings(_) => {}
    }
    sink.send(AppEvent::Controls(Box::new(model.clone())));
}

fn snapshot(mut model: ControlsState, on_battery: bool, os: &mut OsCache, fake: bool) -> ControlsState {
    if fake {
        if !model.ready {
            model.ready = true;
            model.wifi = Some(true);
            model.wifi_ssid = Some("Studio Wi-Fi".into());
            model.bluetooth = Some(true);
            model.hotspot = Some(false);
            model.hotspot_clients = 0;
            model.hotspot_busy = false;
            model.power = PowerMode::Balanced;
            model.project = ProjectMode::Extend;
            model.displays = 2;
            model.available_displays = 2;
            model.brightness = Some(72);
            model.mic_muted = Some(false);
            model.airplane = Some(false);
        }
        return model;
    }

    if let Some((wifi, bluetooth)) = read_radios() {
        model.wifi = wifi;
        model.bluetooth = bluetooth;
    }
    model.wifi_ssid = if model.wifi == Some(true) { read_wifi_ssid() } else { None };

    let (hs_on, clients, busy) = read_hotspot();
    if busy {
        model.hotspot_busy = true;
        model.hotspot_clients = clients;
    } else {
        model.hotspot = hs_on;
        model.hotspot_clients = if hs_on == Some(true) { clients } else { 0 };
        model.hotspot_busy = false;
    }

    model.power = read_power_mode(on_battery);
    let (project, displays, available) = read_project();
    model.project = project;
    model.displays = displays;
    model.available_displays = available;
    model.brightness = read_brightness(os);
    model.mic_muted = read_mic_muted();
    model.ready = true;
    model.airplane = model.airplane_effective();
    model
}

// ---------------------------------------------------------------- OS layer (Windows)

#[cfg(windows)]
struct ComGuard(bool);

#[cfg(windows)]
impl ComGuard {
    fn enter_mta() -> ComGuard {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        ComGuard(hr.is_ok())
    }
}

#[cfg(windows)]
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

#[cfg(windows)]
#[derive(Default)]
struct OsCache {
    /// Cached WMI session for laptop panel brightness (created lazily once).
    /// `Some(None)` means WMI isn't available on this machine (skip retrying).
    wmi: Option<Option<WmiBrightness>>,
}

#[cfg(not(windows))]
#[derive(Default)]
struct OsCache;

/// Returns `Some((wifi, bluetooth))` when WinRT enumerated radios, or `None`
/// if enumeration itself failed (so the caller preserves the last known state).
#[cfg(windows)]
fn read_radios() -> Option<(Option<bool>, Option<bool>)> {
    use windows::Devices::Radios::{Radio as WinRadio, RadioKind, RadioState};
    let mut wifi = None;
    let mut bt = None;
    let ok = (|| -> windows::core::Result<()> {
        let radios = WinRadio::GetRadiosAsync()?.get()?;
        for i in 0..radios.Size()? {
            let r = radios.GetAt(i)?;
            let on = r.State()? == RadioState::On;
            match r.Kind()? {
                RadioKind::WiFi => wifi = Some(on),
                RadioKind::Bluetooth => bt = Some(on),
                _ => {}
            }
        }
        Ok(())
    })();
    match ok {
        Ok(()) => Some((wifi, bt)),
        Err(e) => {
            crate::pwarn!("controls: reading radios failed ({e})");
            None
        }
    }
}

#[cfg(windows)]
fn set_radio(radio: Radio, on: bool) -> Result<(), &'static str> {
    use windows::Devices::Radios::{Radio as WinRadio, RadioAccessStatus, RadioKind, RadioState};
    let (kind, what) = match radio {
        Radio::Wifi => (RadioKind::WiFi, "Wi-Fi"),
        Radio::Bluetooth => (RadioKind::Bluetooth, "Bluetooth"),
    };
    let want = if on { RadioState::On } else { RadioState::Off };
    let res = (|| -> windows::core::Result<Option<RadioAccessStatus>> {
        let radios = WinRadio::GetRadiosAsync()?.get()?;
        for i in 0..radios.Size()? {
            let r = radios.GetAt(i)?;
            if r.Kind()? == kind {
                return Ok(Some(r.SetStateAsync(want)?.get()?));
            }
        }
        Ok(None)
    })();
    match res {
        Ok(Some(RadioAccessStatus::Allowed)) => {
            crate::pinfo!("controls: {what} {}", if on { "on" } else { "off" });
            Ok(())
        }
        Ok(Some(_)) => {
            crate::pwarn!("controls: {what} access denied");
            Err(match radio {
                Radio::Wifi => "Wi-Fi access denied",
                Radio::Bluetooth => "Bluetooth access denied",
            })
        }
        Ok(None) => Err(match radio {
            Radio::Wifi => "No Wi-Fi adapter",
            Radio::Bluetooth => "No Bluetooth adapter",
        }),
        Err(e) => {
            crate::pwarn!("controls: setting {what} failed ({e})");
            Err(match radio {
                Radio::Wifi => "Couldn't switch Wi-Fi",
                Radio::Bluetooth => "Couldn't switch Bluetooth",
            })
        }
    }
}

/// Connected Wi-Fi network name (SSID), if the internet connection is Wi-Fi.
#[cfg(windows)]
fn read_wifi_ssid() -> Option<String> {
    use windows::Networking::Connectivity::NetworkInformation;
    let profile = NetworkInformation::GetInternetConnectionProfile().ok()?;
    if !profile.IsWlanConnectionProfile().ok()? {
        return None;
    }
    let ssid = profile.WlanConnectionProfileDetails().ok()?.GetConnectedSsid().ok()?;
    let s = ssid.to_string();
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Hotspot state: `(on, client_count, in_transition)`.
#[cfg(windows)]
fn read_hotspot() -> (Option<bool>, u32, bool) {
    use windows::Networking::Connectivity::NetworkInformation;
    use windows::Networking::NetworkOperators::{NetworkOperatorTetheringManager, TetheringOperationalState};
    let Ok(profile) = NetworkInformation::GetInternetConnectionProfile() else {
        return (None, 0, false);
    };
    let Ok(mgr) = NetworkOperatorTetheringManager::CreateFromConnectionProfile(&profile) else {
        return (None, 0, false);
    };
    let Ok(state) = mgr.TetheringOperationalState() else {
        return (None, 0, false);
    };
    let clients = mgr.ClientCount().unwrap_or(0);
    match state {
        TetheringOperationalState::On => (Some(true), clients, false),
        TetheringOperationalState::Off => (Some(false), 0, false),
        TetheringOperationalState::InTransition => (None, clients, true),
        _ => (None, 0, false),
    }
}

#[cfg(windows)]
fn set_hotspot(on: bool) -> Result<(), &'static str> {
    use windows::Networking::Connectivity::NetworkInformation;
    use windows::Networking::NetworkOperators::{
        NetworkOperatorTetheringManager, TetheringCapability, TetheringOperationStatus, TetheringOperationalState,
    };
    let profile = NetworkInformation::GetInternetConnectionProfile().map_err(|_| "No internet for hotspot")?;
    if let Ok(cap) = NetworkOperatorTetheringManager::GetTetheringCapabilityFromConnectionProfile(&profile) {
        if on && cap != TetheringCapability::Enabled {
            return Err(match cap {
                TetheringCapability::DisabledByHardwareLimitation => "No hotspot hardware",
                TetheringCapability::DisabledByGroupPolicy => "Hotspot blocked by policy",
                _ => "Hotspot unavailable",
            });
        }
    }
    let mgr = NetworkOperatorTetheringManager::CreateFromConnectionProfile(&profile).map_err(|_| "Hotspot unavailable")?;
    let state = mgr.TetheringOperationalState().unwrap_or(TetheringOperationalState::Off);
    if (on && state == TetheringOperationalState::On) || (!on && state == TetheringOperationalState::Off) {
        return Ok(());
    }
    let op = if on { mgr.StartTetheringAsync() } else { mgr.StopTetheringAsync() }.map_err(|e| {
        crate::pwarn!("controls: hotspot command failed ({e})");
        if on { "Couldn't start hotspot" } else { "Couldn't stop hotspot" }
    })?;
    let res = op.get().map_err(|e| {
        crate::pwarn!("controls: hotspot operation failed ({e})");
        if on { "Couldn't start hotspot" } else { "Couldn't stop hotspot" }
    })?;
    match res.Status() {
        Ok(TetheringOperationStatus::Success) => {
            crate::pinfo!("controls: hotspot {}", if on { "started" } else { "stopped" });
            Ok(())
        }
        Ok(s) => {
            crate::pwarn!("controls: hotspot status {s:?}");
            Err(if on { "Couldn't start hotspot" } else { "Couldn't stop hotspot" })
        }
        Err(e) => {
            crate::pwarn!("controls: hotspot result status failed ({e})");
            Err(if on { "Couldn't start hotspot" } else { "Couldn't stop hotspot" })
        }
    }
}

/// Active Windows 10/11 power overlay scheme for the current power source.
#[cfg(windows)]
fn read_power_mode(on_battery: bool) -> PowerMode {
    let key = "SYSTEM\\CurrentControlSet\\Control\\Power\\User\\PowerSchemes";
    let value = if on_battery { "ActiveOverlayDcPowerScheme" } else { "ActiveOverlayAcPowerScheme" };
    let guid = read_reg_str(key, value).unwrap_or_default();
    PowerMode::from_guid_str(&guid)
}

#[cfg(windows)]
fn read_reg_str(key: &str, value: &str) -> Option<String> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, REG_VALUE_TYPE, RRF_RT_REG_SZ};
    let key_w: Vec<u16> = HSTRING::from(key).as_wide().iter().copied().chain([0]).collect();
    let value_w: Vec<u16> = HSTRING::from(value).as_wide().iter().copied().chain([0]).collect();
    let mut buf = [0u16; 160];
    let mut size = (buf.len() * 2) as u32;
    let mut kind = REG_VALUE_TYPE(0);
    let ok = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(key_w.as_ptr()),
            PCWSTR(value_w.as_ptr()),
            RRF_RT_REG_SZ,
            Some(&mut kind),
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            Some(&mut size),
        )
    };
    ok.ok().ok()?;
    let len = (size as usize / 2).min(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]).trim_end_matches('\0').trim().to_string())
}

/// Sets Windows 10/11's power mode overlay scheme via `powrprof.dll`
/// `PowerSetActiveOverlayScheme`, loaded lazily only when tapped.
#[cfg(windows)]
fn set_power_mode(mode: PowerMode) -> Result<(), &'static str> {
    use nexora_core::controls::power_guid;
    use windows::core::{s, w, GUID};
    use windows::Win32::Foundation::FreeLibrary;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    let guid = match mode {
        PowerMode::Saver => GUID::from_u128(power_guid::SAVER),
        PowerMode::Balanced => GUID::from_u128(power_guid::BALANCED),
        PowerMode::Performance => GUID::from_u128(power_guid::PERFORMANCE),
    };
    let module = unsafe { LoadLibraryW(w!("powrprof.dll")) }.map_err(|_| "Power mode unavailable")?;
    let proc = unsafe { GetProcAddress(module, s!("PowerSetActiveOverlayScheme")) };
    let res = match proc {
        Some(f) => {
            let f: unsafe extern "system" fn(*const GUID) -> u32 = unsafe { std::mem::transmute(f) };
            let code = unsafe { f(&guid) };
            if code == 0 {
                crate::pinfo!("controls: power mode {mode:?}");
                Ok(())
            } else {
                crate::pwarn!("controls: PowerSetActiveOverlayScheme failed (code {code})");
                Err("Couldn't change power mode")
            }
        }
        None => {
            crate::pwarn!("controls: PowerSetActiveOverlayScheme not found");
            Err("Power mode unavailable")
        }
    };
    let _ = unsafe { FreeLibrary(module) };
    res
}

/// Read the active display topology plus total available connected display
/// targets (`QDC_ALL_PATHS`), so "Second screen only" keeps switching enabled.
#[cfg(windows)]
fn read_project() -> (ProjectMode, u32, u32) {
    use windows::Win32::Devices::Display::{
        GetDisplayConfigBufferSizes, QueryDisplayConfig, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED,
        DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL, DISPLAYCONFIG_PATH_INFO, QDC_ALL_PATHS, QDC_DATABASE_CURRENT,
    };

    let active_paths = query_paths(QDC_DATABASE_CURRENT).unwrap_or_default();
    let all_paths = query_paths(QDC_ALL_PATHS).unwrap_or_default();
    let mut targets: Vec<(i32, u32, u32)> = Vec::new();
    for p in &all_paths {
        if !p.targetInfo.targetAvailable.as_bool() {
            continue;
        }
        let key = (p.targetInfo.adapterId.HighPart, p.targetInfo.adapterId.LowPart, p.targetInfo.id);
        if !targets.contains(&key) {
            targets.push(key);
        }
    }

    let active = active_paths.len() as u32;
    let available = (targets.len() as u32).max(active).max(1);
    let mode = match active_paths.len() {
        0 => ProjectMode::Internal,
        1 => {
            let tech = active_paths[0].targetInfo.outputTechnology;
            let is_internal = tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED;
            if !is_internal && available >= 2 {
                ProjectMode::External
            } else {
                ProjectMode::Internal
            }
        }
        _ => {
            let clone = active_paths[1..].iter().any(|p| {
                p.sourceInfo.adapterId == active_paths[0].sourceInfo.adapterId && p.sourceInfo.id == active_paths[0].sourceInfo.id
            });
            if clone { ProjectMode::Clone } else { ProjectMode::Extend }
        }
    };
    return (mode, active.max(1), available);

    fn query_paths(flags: windows::Win32::Devices::Display::QUERY_DISPLAY_CONFIG_FLAGS) -> Option<Vec<DISPLAYCONFIG_PATH_INFO>> {
        for _ in 0..3 {
            let mut n_paths = 0u32;
            let mut n_modes = 0u32;
            if unsafe { GetDisplayConfigBufferSizes(flags, &mut n_paths, &mut n_modes) }.is_err() {
                return None;
            }
            let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); n_paths as usize];
            let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); n_modes as usize];
            let r = unsafe {
                QueryDisplayConfig(flags, &mut n_paths, paths.as_mut_ptr(), &mut n_modes, modes.as_mut_ptr(), None)
            };
            if r == windows::Win32::Foundation::ERROR_SUCCESS {
                paths.truncate(n_paths as usize);
                return Some(paths);
            }
            // ERROR_INSUFFICIENT_BUFFER: retry with fresh sizes.
            if r != windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER {
                return None;
            }
        }
        None
    }
}

/// Applies one of Win+P's four saved display topologies using the standard
/// 5-argument `SetDisplayConfig` call (`SDC_APPLY | SDC_TOPOLOGY_*`).
#[cfg(windows)]
fn set_project(mode: ProjectMode) -> Result<(), &'static str> {
    use windows::Win32::Devices::Display::{
        SetDisplayConfig, SDC_APPLY, SDC_TOPOLOGY_CLONE, SDC_TOPOLOGY_EXTEND, SDC_TOPOLOGY_EXTERNAL, SDC_TOPOLOGY_INTERNAL,
    };
    let flag = match mode {
        ProjectMode::Internal => SDC_TOPOLOGY_INTERNAL,
        ProjectMode::Clone => SDC_TOPOLOGY_CLONE,
        ProjectMode::Extend => SDC_TOPOLOGY_EXTEND,
        ProjectMode::External => SDC_TOPOLOGY_EXTERNAL,
    };
    let code = unsafe { SetDisplayConfig(None, None, flag | SDC_APPLY) };
    if code == 0 {
        crate::pinfo!("controls: project {mode:?}");
        Ok(())
    } else {
        crate::pwarn!("controls: SetDisplayConfig failed (code {code})");
        Err("Couldn't change display mode")
    }
}

// ---------------------------------------------------------------- Brightness (WMI + dxva2 fallback)

#[cfg(windows)]
struct WmiBrightness {
    services: windows::Win32::System::Wmi::IWbemServices,
    instance_name: String,
}

#[cfg(windows)]
fn wmi_connect() -> Option<WmiBrightness> {
    use windows::core::BSTR;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoSetProxyBlanket, CLSCTX_INPROC_SERVER, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL, RPC_C_IMP_LEVEL_IMPERSONATE,
    };
    const RPC_C_AUTHN_WINNT: u32 = 10;
    const RPC_C_AUTHZ_NONE: u32 = 0;
    use windows::Win32::System::Wmi::{
        IWbemLocator, WbemLocator, WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_INFINITE,
    };
    let locator: IWbemLocator = unsafe { CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER) }.ok()?;
    let ns = BSTR::from("ROOT\\WMI");
    let services = unsafe { locator.ConnectServer(&ns, &BSTR::new(), &BSTR::new(), &BSTR::new(), 0, &BSTR::new(), None) }.ok()?;
    let _ = unsafe {
        CoSetProxyBlanket(
            &services,
            RPC_C_AUTHN_WINNT,
            RPC_C_AUTHZ_NONE,
            None,
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        )
    };
    // Verify at least one internal panel supports WmiMonitorBrightness.
    let lang = BSTR::from("WQL");
    let query = BSTR::from("SELECT InstanceName, CurrentBrightness FROM WmiMonitorBrightness");
    let enumr = unsafe { services.ExecQuery(&lang, &query, WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY, None) }.ok()?;
    let mut objs = [None];
    let mut got = 0u32;
    let hr = unsafe { enumr.Next(WBEM_INFINITE, &mut objs, &mut got) };
    if hr.is_err() || got == 0 {
        return None;
    }
    let obj = objs[0].as_ref()?;
    let instance_name = variant_to_string(obj, "InstanceName")?;
    Some(WmiBrightness { services, instance_name })
}

#[cfg(windows)]
fn variant_to_string(obj: &windows::Win32::System::Wmi::IWbemClassObject, name: &str) -> Option<String> {
    use windows::core::{BSTR, HSTRING, VARIANT};
    let mut v = VARIANT::default();
    let prop = HSTRING::from(name);
    unsafe { obj.Get(&prop, 0, &mut v, None, None) }.ok()?;
    let s = BSTR::try_from(&v).ok()?.to_string();
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

#[cfg(windows)]
fn variant_to_u8(obj: &windows::Win32::System::Wmi::IWbemClassObject, name: &str) -> Option<u8> {
    use windows::core::{HSTRING, VARIANT};
    let mut v = VARIANT::default();
    let prop = HSTRING::from(name);
    unsafe { obj.Get(&prop, 0, &mut v, None, None) }.ok()?;
    if let Ok(b) = u8::try_from(&v) {
        return Some(b.min(100));
    }
    if let Ok(n) = u32::try_from(&v) {
        return Some(n.min(100) as u8);
    }
    i32::try_from(&v).ok().map(|n| n.clamp(0, 100) as u8)
}

#[cfg(windows)]
fn read_brightness(os: &mut OsCache) -> Option<u8> {
    let wmi = os.wmi.get_or_insert_with(wmi_connect);
    if let Some(w) = wmi {
        use windows::core::BSTR;
        use windows::Win32::System::Wmi::{WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_INFINITE};
        let lang = BSTR::from("WQL");
        let query = BSTR::from("SELECT CurrentBrightness FROM WmiMonitorBrightness");
        if let Ok(enumr) = unsafe { w.services.ExecQuery(&lang, &query, WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY, None) } {
            let mut objs = [None];
            let mut got = 0u32;
            if unsafe { enumr.Next(WBEM_INFINITE, &mut objs, &mut got) }.is_ok() && got > 0 {
                if let Some(obj) = objs[0].as_ref() {
                    if let Some(val) = variant_to_u8(obj, "CurrentBrightness") {
                        return Some(val.min(100));
                    }
                }
            }
        }
    }
    dxva2_get_brightness()
}

#[cfg(windows)]
fn set_brightness(os: &mut OsCache, level: u8) -> Result<(), &'static str> {
    let wmi = os.wmi.get_or_insert_with(wmi_connect);
    if let Some(w) = wmi {
        use windows::core::{BSTR, HSTRING, VARIANT};
        let class_name = BSTR::from("WmiMonitorBrightnessMethods");
        let mut class_obj = None;
        if unsafe { w.services.GetObject(&class_name, Default::default(), None, Some(&mut class_obj), None) }.is_ok() {
            if let Some(class_obj) = class_obj {
                let method = HSTRING::from("WmiSetBrightness");
                let mut in_sig = None;
                if unsafe { class_obj.GetMethod(&method, 0, &mut in_sig, std::ptr::null_mut()) }.is_ok() {
                    if let Some(in_sig) = in_sig {
                        if let Ok(in_inst) = unsafe { in_sig.SpawnInstance(0) } {
                            let v_timeout = VARIANT::from(1u32);
                            let v_bright = VARIANT::from(level);
                            unsafe {
                                let _ = in_inst.Put(&HSTRING::from("Timeout"), 0, &v_timeout, 0);
                                let _ = in_inst.Put(&HSTRING::from("Brightness"), 0, &v_bright, 0);
                            }
                            let escaped = w.instance_name.replace('\\', "\\\\").replace('"', "\\\"");
                            let path = BSTR::from(format!("WmiMonitorBrightnessMethods.InstanceName=\"{escaped}\""));
                            let mut out_params = None;
                            if unsafe { w.services.ExecMethod(&path, &BSTR::from("WmiSetBrightness"), Default::default(), None, &in_inst, Some(&mut out_params), None) }.is_ok() {
                                return Ok(());
                            }
                        }
                    }
                }
            }
        }
    }
    if dxva2_set_brightness(level) {
        Ok(())
    } else {
        Err("Brightness unavailable")
    }
}

/// Physical monitor handle struct for `dxva2.dll` (DDC/CI external monitors).
#[cfg(windows)]
#[repr(C)]
struct PhysicalMonitor {
    handle: windows::Win32::Foundation::HANDLE,
    description: [u16; 128],
}

#[cfg(windows)]
fn dxva2_get_brightness() -> Option<u8> {
    use windows::core::{s, w};
    use windows::Win32::Foundation::{BOOL, FreeLibrary, LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    let module = unsafe { LoadLibraryW(w!("dxva2.dll")) }.ok()?;
    let result = (|| -> Option<u8> {
        let get_count: unsafe extern "system" fn(HMONITOR, *mut u32) -> BOOL =
            unsafe { std::mem::transmute(GetProcAddress(module, s!("GetNumberOfPhysicalMonitorsFromHMONITOR"))?) };
        let get_mons: unsafe extern "system" fn(HMONITOR, u32, *mut PhysicalMonitor) -> BOOL =
            unsafe { std::mem::transmute(GetProcAddress(module, s!("GetPhysicalMonitorsFromHMONITOR"))?) };
        let get_bright: unsafe extern "system" fn(windows::Win32::Foundation::HANDLE, *mut u32, *mut u32, *mut u32) -> BOOL =
            unsafe { std::mem::transmute(GetProcAddress(module, s!("GetMonitorBrightness"))?) };
        let destroy: unsafe extern "system" fn(u32, *mut PhysicalMonitor) -> BOOL =
            unsafe { std::mem::transmute(GetProcAddress(module, s!("DestroyPhysicalMonitors"))?) };

        struct Ctx {
            out: Vec<HMONITOR>,
        }
        unsafe extern "system" fn collect(hm: HMONITOR, _hdc: HDC, _r: *mut RECT, lp: LPARAM) -> BOOL {
            let ctx = &mut *(lp.0 as *mut Ctx);
            ctx.out.push(hm);
            BOOL(1)
        }
        let mut ctx = Ctx { out: Vec::new() };
        unsafe { let _ = EnumDisplayMonitors(HDC::default(), None, Some(collect), LPARAM(&mut ctx as *mut _ as isize)); };
        for hm in ctx.out {
            let mut n = 0u32;
            if unsafe { get_count(hm, &mut n) }.as_bool() && n > 0 {
                let mut mons: Vec<PhysicalMonitor> = (0..n)
                    .map(|_| PhysicalMonitor { handle: windows::Win32::Foundation::HANDLE::default(), description: [0; 128] })
                    .collect();
                if unsafe { get_mons(hm, n, mons.as_mut_ptr()) }.as_bool() {
                    let mut found = None;
                    for m in &mons {
                        let (mut min_b, mut cur_b, mut max_b) = (0u32, 0u32, 0u32);
                        if unsafe { get_bright(m.handle, &mut min_b, &mut cur_b, &mut max_b) }.as_bool() && max_b > min_b {
                            let pct = ((cur_b.saturating_sub(min_b) as f32 / (max_b - min_b) as f32) * 100.0).round();
                            found = Some(pct.clamp(0.0, 100.0) as u8);
                            break;
                        }
                    }
                    unsafe { let _ = destroy(n, mons.as_mut_ptr()); };
                    if found.is_some() {
                        return found;
                    }
                }
            }
        }
        None
    })();
    let _ = unsafe { FreeLibrary(module) };
    result
}

#[cfg(windows)]
fn dxva2_set_brightness(level: u8) -> bool {
    use windows::core::{s, w};
    use windows::Win32::Foundation::{BOOL, FreeLibrary, LPARAM, RECT};
    use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    let Ok(module) = (unsafe { LoadLibraryW(w!("dxva2.dll")) }) else { return false };
    let ok = (|| -> Option<bool> {
        let get_count: unsafe extern "system" fn(HMONITOR, *mut u32) -> BOOL =
            unsafe { std::mem::transmute(GetProcAddress(module, s!("GetNumberOfPhysicalMonitorsFromHMONITOR"))?) };
        let get_mons: unsafe extern "system" fn(HMONITOR, u32, *mut PhysicalMonitor) -> BOOL =
            unsafe { std::mem::transmute(GetProcAddress(module, s!("GetPhysicalMonitorsFromHMONITOR"))?) };
        let get_bright: unsafe extern "system" fn(windows::Win32::Foundation::HANDLE, *mut u32, *mut u32, *mut u32) -> BOOL =
            unsafe { std::mem::transmute(GetProcAddress(module, s!("GetMonitorBrightness"))?) };
        let set_bright: unsafe extern "system" fn(windows::Win32::Foundation::HANDLE, u32) -> BOOL =
            unsafe { std::mem::transmute(GetProcAddress(module, s!("SetMonitorBrightness"))?) };
        let destroy: unsafe extern "system" fn(u32, *mut PhysicalMonitor) -> BOOL =
            unsafe { std::mem::transmute(GetProcAddress(module, s!("DestroyPhysicalMonitors"))?) };

        struct Ctx {
            out: Vec<HMONITOR>,
        }
        unsafe extern "system" fn collect(hm: HMONITOR, _hdc: HDC, _r: *mut RECT, lp: LPARAM) -> BOOL {
            let ctx = &mut *(lp.0 as *mut Ctx);
            ctx.out.push(hm);
            BOOL(1)
        }
        let mut ctx = Ctx { out: Vec::new() };
        unsafe { let _ = EnumDisplayMonitors(HDC::default(), None, Some(collect), LPARAM(&mut ctx as *mut _ as isize)); };
        let mut any = false;
        for hm in ctx.out {
            let mut n = 0u32;
            if unsafe { get_count(hm, &mut n) }.as_bool() && n > 0 {
                let mut mons: Vec<PhysicalMonitor> = (0..n)
                    .map(|_| PhysicalMonitor { handle: windows::Win32::Foundation::HANDLE::default(), description: [0; 128] })
                    .collect();
                if unsafe { get_mons(hm, n, mons.as_mut_ptr()) }.as_bool() {
                    for m in &mons {
                        let (mut min_b, mut cur_b, mut max_b) = (0u32, 0u32, 0u32);
                        if unsafe { get_bright(m.handle, &mut min_b, &mut cur_b, &mut max_b) }.as_bool() && max_b > min_b {
                            let target = min_b + (((max_b - min_b) as f32 * (level as f32 / 100.0)).round() as u32);
                            if unsafe { set_bright(m.handle, target.clamp(min_b, max_b)) }.as_bool() {
                                any = true;
                            }
                        }
                    }
                    unsafe { let _ = destroy(n, mons.as_mut_ptr()); };
                }
            }
        }
        Some(any)
    })()
    .unwrap_or(false);
    let _ = unsafe { FreeLibrary(module) };
    ok
}

// ---------------------------------------------------------------- Microphone mute (Core Audio)

#[cfg(windows)]
fn default_mic_volume() -> Option<windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume> {
    use windows::Win32::Media::Audio::{eCapture, eConsole, IMMDeviceEnumerator, MMDeviceEnumerator};
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
    let enumerator: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok()?;
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) }.ok()?;
    unsafe { device.Activate(CLSCTX_ALL, None) }.ok()
}

#[cfg(windows)]
fn read_mic_muted() -> Option<bool> {
    let vol = default_mic_volume()?;
    unsafe { vol.GetMute() }.ok().map(|b| b.as_bool())
}

#[cfg(windows)]
fn toggle_mic_mute() -> Result<bool, &'static str> {
    let vol = default_mic_volume().ok_or("No microphone found")?;
    let cur = unsafe { vol.GetMute() }.map_err(|_| "Microphone unavailable")?.as_bool();
    let next = !cur;
    unsafe { vol.SetMute(next, std::ptr::null()) }.map_err(|_| "Couldn't toggle mic")?;
    crate::pinfo!("controls: mic {}", if next { "muted" } else { "unmuted" });
    Ok(next)
}

// ---------------------------------------------------------------- Non-Windows stubs

#[cfg(not(windows))]
fn read_radios() -> Option<(Option<bool>, Option<bool>)> {
    Some((None, None))
}

#[cfg(not(windows))]
fn set_radio(_radio: Radio, _on: bool) -> Result<(), &'static str> {
    Err("Unavailable")
}

#[cfg(not(windows))]
fn read_wifi_ssid() -> Option<String> {
    None
}

#[cfg(not(windows))]
fn read_hotspot() -> (Option<bool>, u32, bool) {
    (None, 0, false)
}

#[cfg(not(windows))]
fn set_hotspot(_on: bool) -> Result<(), &'static str> {
    Err("Unavailable")
}

#[cfg(not(windows))]
fn read_power_mode(_on_battery: bool) -> PowerMode {
    PowerMode::Balanced
}

#[cfg(not(windows))]
fn set_power_mode(_mode: PowerMode) -> Result<(), &'static str> {
    Err("Unavailable")
}

#[cfg(not(windows))]
fn read_project() -> (ProjectMode, u32, u32) {
    (ProjectMode::Internal, 1, 1)
}

#[cfg(not(windows))]
fn set_project(_mode: ProjectMode) -> Result<(), &'static str> {
    Err("Unavailable")
}

#[cfg(not(windows))]
fn read_brightness(_os: &mut OsCache) -> Option<u8> {
    None
}

#[cfg(not(windows))]
fn set_brightness(_os: &mut OsCache, _level: u8) -> Result<(), &'static str> {
    Err("Unavailable")
}

#[cfg(not(windows))]
fn read_mic_muted() -> Option<bool> {
    None
}

#[cfg(not(windows))]
fn toggle_mic_mute() -> Result<bool, &'static str> {
    Err("Unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brightness_coalescing_keeps_latest_drag_value() {
        let out = coalesce_brightness(vec![
            ControlsCmd::SetBrightness(20),
            ControlsCmd::ToggleMicMute,
            ControlsCmd::SetBrightness(45),
            ControlsCmd::SetBrightness(80),
        ]);
        assert_eq!(out, vec![ControlsCmd::ToggleMicMute, ControlsCmd::SetBrightness(80)]);
    }
}
