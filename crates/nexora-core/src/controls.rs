//! The Controls tab's state machine (`nexora_core::controls`): what the page
//! shows and what a tap means, with no OS calls — the Windows side
//! (`services/controls.rs`) reads and sets the real radios, hotspot, power
//! mode, displays, brightness and microphone mute, `services/audio.rs` handles
//! master volume and output mute, and the page draws whatever this module models.
//!
//! Everything the OS hasn't said yet is `None` (before `ready`, tiles show
//! "Checking…"; after `ready`, `None` means the hardware isn't present or is
//! unavailable). Airplane mode is the page's own concept: ON turns every
//! present radio off, remembering which were on; OFF restores exactly those.
//! A radio turned off by hand while the airplane is up stays off when it lifts.

/// The machine's power mode, Windows 10/11's "Power mode" overlay scheme.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PowerMode {
    /// Best power efficiency.
    Saver,
    /// Balanced.
    #[default]
    Balanced,
    /// Best performance.
    Performance,
}

/// Windows 10/11 overlay scheme GUIDs (`powrprof.dll` `PowerSetActiveOverlayScheme`,
/// stored under `ActiveOverlayAcPowerScheme` / `ActiveOverlayDcPowerScheme`).
pub mod power_guid {
    pub const SAVER: u128 = 0x961c_c777_2547_4f9d_8174_7d86_181b_8a7a;
    pub const BALANCED: u128 = 0;
    pub const PERFORMANCE: u128 = 0xded5_74b5_45a0_4f42_8737_4634_5c09_c238;
}

/// Parse a canonical GUID string (`xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`, with
/// optional surrounding `{...}`) into its 128-bit numeric value without ever
/// panicking on malformed input.
pub fn parse_guid_u128(s: &str) -> Option<u128> {
    let s = s.trim();
    let s = s.strip_prefix('{').and_then(|v| v.strip_suffix('}')).unwrap_or(s);
    let bytes = s.as_bytes();
    if bytes.len() != 36 {
        return None;
    }
    if bytes[8] != b'-' || bytes[13] != b'-' || bytes[18] != b'-' || bytes[23] != b'-' {
        return None;
    }
    let mut out = 0u128;
    for (i, &b) in bytes.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            continue;
        }
        let d = match b {
            b'0'..=b'9' => (b - b'0') as u128,
            b'a'..=b'f' => (b - b'a' + 10) as u128,
            b'A'..=b'F' => (b - b'A' + 10) as u128,
            _ => return None,
        };
        out = (out << 4) | d;
    }
    Some(out)
}

impl PowerMode {
    /// The next mode in the picker's order, wrapping.
    pub fn next(self) -> PowerMode {
        match self {
            PowerMode::Saver => PowerMode::Balanced,
            PowerMode::Balanced => PowerMode::Performance,
            PowerMode::Performance => PowerMode::Saver,
        }
    }

    /// The full Windows label.
    pub fn label(self) -> &'static str {
        match self {
            PowerMode::Saver => "Best power efficiency",
            PowerMode::Balanced => "Balanced",
            PowerMode::Performance => "Best performance",
        }
    }

    /// Compact label that fits a 3-column tile even at the narrowest island width.
    pub fn short_label(self) -> &'static str {
        match self {
            PowerMode::Saver => "Efficiency",
            PowerMode::Balanced => "Balanced",
            PowerMode::Performance => "Performance",
        }
    }

    /// Map a Windows overlay scheme GUID string to a [`PowerMode`].
    pub fn from_guid_str(s: &str) -> PowerMode {
        match parse_guid_u128(s) {
            Some(power_guid::SAVER) => PowerMode::Saver,
            Some(power_guid::PERFORMANCE) => PowerMode::Performance,
            _ => PowerMode::Balanced,
        }
    }
}

/// How the displays are arranged, Windows 11's Project picker (Win+P).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProjectMode {
    /// PC screen only.
    #[default]
    Internal,
    /// Duplicate.
    Clone,
    /// Extend.
    Extend,
    /// Second screen only.
    External,
}

impl ProjectMode {
    /// All four modes in Windows' Win+P order.
    pub const ALL: [ProjectMode; 4] = [
        ProjectMode::Internal,
        ProjectMode::Clone,
        ProjectMode::Extend,
        ProjectMode::External,
    ];

    /// The full line Windows' picker shows.
    pub fn label(self) -> &'static str {
        match self {
            ProjectMode::Internal => "PC screen only",
            ProjectMode::Clone => "Duplicate",
            ProjectMode::Extend => "Extend",
            ProjectMode::External => "Second screen only",
        }
    }

    /// Short label for narrow island widths (< 520 DIP).
    pub fn short_label(self) -> &'static str {
        match self {
            ProjectMode::Internal => "PC only",
            ProjectMode::Clone => "Duplicate",
            ProjectMode::Extend => "Extend",
            ProjectMode::External => "Second",
        }
    }
}

/// Fixed Windows Settings deep-links surfaced from the Controls tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsTarget {
    Wifi,
    Bluetooth,
    Hotspot,
    Airplane,
    Power,
    Display,
    Sound,
    NightLight,
    Cast,
    Windows,
}

impl SettingsTarget {
    /// Constant Windows Settings URI (never built from untrusted input).
    pub fn uri(self) -> &'static str {
        match self {
            SettingsTarget::Wifi => "ms-settings:network-wifi",
            SettingsTarget::Bluetooth => "ms-settings:bluetooth",
            SettingsTarget::Hotspot => "ms-settings:network-mobilehotspot",
            SettingsTarget::Airplane => "ms-settings:network-airplanemode",
            SettingsTarget::Power => "ms-settings:powersleep",
            SettingsTarget::Display => "ms-settings:display",
            SettingsTarget::Sound => "ms-settings:sound",
            SettingsTarget::NightLight => "ms-settings:nightlight",
            SettingsTarget::Cast => "ms-settings-connectabledevices:devicediscovery",
            SettingsTarget::Windows => "ms-settings:",
        }
    }
}

/// The Controls tab's 3×2 quick-toggle tiles, in page order.
/// Project has its own 4-way selector right below the grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tile {
    Wifi,
    Bluetooth,
    Airplane,
    Hotspot,
    Energy,
    Mic,
}

/// The tiles in their page order (top row, then bottom row).
pub const TILES: [Tile; 6] = [
    Tile::Wifi,
    Tile::Bluetooth,
    Tile::Airplane,
    Tile::Hotspot,
    Tile::Energy,
    Tile::Mic,
];

impl Tile {
    /// The tile's compact name shown inside the grid.
    pub fn label(self) -> &'static str {
        match self {
            Tile::Wifi => "Wi-Fi",
            Tile::Bluetooth => "Bluetooth",
            Tile::Airplane => "Airplane",
            Tile::Hotspot => "Hotspot",
            Tile::Energy => "Power",
            Tile::Mic => "Mic",
        }
    }

    /// Full descriptive name for hover tooltips.
    pub fn full_label(self) -> &'static str {
        match self {
            Tile::Wifi => "Wi-Fi",
            Tile::Bluetooth => "Bluetooth",
            Tile::Airplane => "Airplane mode",
            Tile::Hotspot => "Mobile hotspot",
            Tile::Energy => "Power mode",
            Tile::Mic => "Microphone",
        }
    }

    /// The Windows Settings page opened by the tile's split chevron button, if any.
    pub fn settings_target(self) -> Option<SettingsTarget> {
        match self {
            Tile::Wifi => Some(SettingsTarget::Wifi),
            Tile::Bluetooth => Some(SettingsTarget::Bluetooth),
            Tile::Hotspot => Some(SettingsTarget::Hotspot),
            _ => None,
        }
    }
}

/// What a tap or drag on the Controls page asks the OS to do (the page sends
/// it, `services/controls.rs` / `services/audio.rs` / `shell.rs` carry it out).
#[derive(Clone, Debug, PartialEq)]
pub enum ControlsCmd {
    ToggleRadio(Radio),
    SetHotspot(bool),
    SetPower(PowerMode),
    SetProject(ProjectMode),
    SetAirplane(bool),
    SetBrightness(u8),
    SetVolume(f32),
    ToggleMute,
    ToggleMicMute,
    OpenSettings(SettingsTarget),
}

/// Saved radio states from before Airplane mode was turned on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AirplaneSaved {
    pub wifi: Option<bool>,
    pub bluetooth: Option<bool>,
}

impl AirplaneSaved {
    /// Snapshot the currently present radios before airplane mode turns them off.
    pub fn capture(st: &ControlsState) -> AirplaneSaved {
        AirplaneSaved { wifi: st.wifi, bluetooth: st.bluetooth }
    }

    /// Remember that the user changed a radio by hand while in airplane mode.
    /// If the user switched it off manually, lifting airplane leaves it off.
    pub fn clear_if_on(&mut self, radio: Radio) {
        match radio {
            Radio::Wifi => self.wifi = None,
            Radio::Bluetooth => self.bluetooth = None,
        }
    }
}

/// The machine's controls, as the OS last reported them. The page holds one;
/// the service fills it and answers the taps.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ControlsState {
    /// True after the first OS snapshot completes (distinguishes "Checking…"
    /// from missing/unavailable hardware).
    pub ready: bool,
    /// Wi-Fi's radio (`None`: not known yet or no Wi-Fi adapter).
    pub wifi: Option<bool>,
    /// Connected Wi-Fi network name (SSID), when connected.
    pub wifi_ssid: Option<String>,
    /// Bluetooth's radio (`None`: not known yet or no Bluetooth adapter).
    pub bluetooth: Option<bool>,
    /// The mobile hotspot (`None`: no internet profile or hotspot hardware).
    pub hotspot: Option<bool>,
    /// Devices connected to the hotspot, while it's on.
    pub hotspot_clients: u32,
    /// True while Windows reports the hotspot in `InTransition` (starting/stopping).
    pub hotspot_busy: bool,
    /// The power mode overlay scheme.
    pub power: PowerMode,
    /// How the displays are currently arranged.
    pub project: ProjectMode,
    /// How many display paths are currently active.
    pub displays: u32,
    /// How many display targets are connected/available (stays ≥2 even in
    /// "Second screen only" or "PC screen only" so switching back stays enabled).
    pub available_displays: u32,
    /// Display brightness (0..=100), `None` when not controllable.
    pub brightness: Option<u8>,
    /// Default microphone mute state, `None` when no capture device exists.
    pub mic_muted: Option<bool>,
    /// The airplane state (`None`: not known yet or no radios present).
    pub airplane: Option<bool>,
    /// Short transient feedback message (permission denied, no internet, etc.).
    pub status: Option<String>,
}

impl ControlsState {
    /// Whether every known present radio is off. Before `ready`, returns `None`
    /// while either radio is still unknown; once `ready`, checks only the
    /// radios that actually exist on this machine.
    pub fn airplane_effective(&self) -> Option<bool> {
        if !self.ready {
            return match (self.wifi, self.bluetooth) {
                (Some(w), Some(b)) => Some(!w && !b),
                _ => None,
            };
        }
        let mut seen = false;
        let mut all_off = true;
        for state in [self.wifi, self.bluetooth].into_iter().flatten() {
            seen = true;
            if state {
                all_off = false;
            }
        }
        seen.then_some(all_off)
    }

    /// Number of connected displays for enabling the Project selector.
    /// Falls back to `displays` if `available_displays` hasn't been set.
    pub fn project_display_count(&self) -> u32 {
        self.available_displays.max(self.displays)
    }

    /// Apply a radio's new state (heard from the OS or toggled by a tap).
    /// Turning a radio on while the airplane is up ends the airplane, matching
    /// Windows' quick settings; turning one off leaves airplane as it is.
    pub fn set_radio(&mut self, radio: Radio, on: bool) {
        match radio {
            Radio::Wifi => {
                self.wifi = Some(on);
                if !on {
                    self.wifi_ssid = None;
                }
            }
            Radio::Bluetooth => self.bluetooth = Some(on),
        }
        if on && self.airplane == Some(true) {
            self.airplane = Some(false);
        }
    }

    /// Set a clamped brightness percentage (0..=100).
    pub fn set_brightness(&mut self, pct: u8) {
        self.brightness = Some(pct.min(100));
    }
}

/// A radio the Controls tab can switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Radio {
    Wifi,
    Bluetooth,
}

/// The radio a tile toggles, if it has one.
pub fn radio_of(tile: Tile) -> Option<Radio> {
    match tile {
        Tile::Wifi => Some(Radio::Wifi),
        Tile::Bluetooth => Some(Radio::Bluetooth),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_radio_turned_on_ends_the_airplane() {
        let mut st = ControlsState { wifi: Some(false), bluetooth: Some(false), airplane: Some(true), ..Default::default() };
        st.set_radio(Radio::Wifi, true);
        assert_eq!(st.airplane, Some(false), "a radio back on: the airplane lifts");
        st.airplane = Some(true);
        st.set_radio(Radio::Bluetooth, false);
        assert_eq!(st.airplane, Some(true), "turning a dark radio darker changes nothing");
    }

    #[test]
    fn airplane_is_none_while_a_radio_is_unknown() {
        let st = ControlsState { wifi: Some(false), bluetooth: None, ..Default::default() };
        assert_eq!(st.airplane_effective(), None);
    }

    #[test]
    fn airplane_handles_single_radio_and_no_radio_machines_once_ready() {
        let wifi_only_off = ControlsState { ready: true, wifi: Some(false), bluetooth: None, ..Default::default() };
        assert_eq!(wifi_only_off.airplane_effective(), Some(true));

        let wifi_only_on = ControlsState { ready: true, wifi: Some(true), bluetooth: None, ..Default::default() };
        assert_eq!(wifi_only_on.airplane_effective(), Some(false));

        let desktop_no_radios = ControlsState { ready: true, wifi: None, bluetooth: None, ..Default::default() };
        assert_eq!(desktop_no_radios.airplane_effective(), None);
    }

    #[test]
    fn a_radio_turned_off_by_hand_stays_off_when_airplane_lifts() {
        let mut st = ControlsState {
            ready: true,
            wifi: Some(true),
            bluetooth: Some(true),
            ..Default::default()
        };
        let mut saved = AirplaneSaved::capture(&st);
        st.set_radio(Radio::Wifi, false);
        st.set_radio(Radio::Bluetooth, false);
        st.airplane = Some(true);

        // User turns Bluetooth on then back off while airplane mode was up.
        st.set_radio(Radio::Bluetooth, true);
        saved.clear_if_on(Radio::Bluetooth);
        st.set_radio(Radio::Bluetooth, false);
        st.airplane = st.airplane_effective();

        assert_eq!(st.bluetooth, Some(false));
        assert_eq!(saved.wifi, Some(true));
        assert_eq!(saved.bluetooth, None, "manually toggled radio must not auto-restore");
        assert_eq!(st.airplane, Some(true));
    }

    #[test]
    fn turning_wifi_off_clears_ssid() {
        let mut st = ControlsState {
            ready: true,
            wifi: Some(true),
            wifi_ssid: Some("Studio Wi-Fi".into()),
            ..Default::default()
        };
        st.set_radio(Radio::Wifi, false);
        assert_eq!(st.wifi, Some(false));
        assert_eq!(st.wifi_ssid, None);
    }

    #[test]
    fn power_mode_cycles_and_parses_real_windows_guids() {
        assert_eq!(PowerMode::default(), PowerMode::Balanced);
        assert_eq!(PowerMode::Balanced.next(), PowerMode::Performance);
        assert_eq!(PowerMode::Performance.next(), PowerMode::Saver);
        assert_eq!(PowerMode::Saver.next(), PowerMode::Balanced);
        assert_eq!(PowerMode::Saver.label(), "Best power efficiency");
        assert_eq!(PowerMode::Saver.short_label(), "Efficiency");

        assert_eq!(PowerMode::from_guid_str("961cc777-2547-4f9d-8174-7d86181b8a7a"), PowerMode::Saver);
        assert_eq!(PowerMode::from_guid_str("{DED574B5-45A0-4F42-8737-46345C09C238}"), PowerMode::Performance);
        assert_eq!(PowerMode::from_guid_str("00000000-0000-0000-0000-000000000000"), PowerMode::Balanced);
        assert_eq!(PowerMode::from_guid_str("not-a-guid"), PowerMode::Balanced);
        assert_eq!(PowerMode::from_guid_str(""), PowerMode::Balanced);
    }

    #[test]
    fn project_labels_match_windows_pickers() {
        assert_eq!(ProjectMode::Internal.label(), "PC screen only");
        assert_eq!(ProjectMode::Clone.label(), "Duplicate");
        assert_eq!(ProjectMode::Extend.label(), "Extend");
        assert_eq!(ProjectMode::External.label(), "Second screen only");
        assert_eq!(ProjectMode::Internal.short_label(), "PC only");
        assert_eq!(ProjectMode::External.short_label(), "Second");
    }

    #[test]
    fn project_display_count_uses_available_displays() {
        let st = ControlsState { displays: 1, available_displays: 2, project: ProjectMode::External, ..Default::default() };
        assert_eq!(st.project_display_count(), 2);
        let fallback = ControlsState { displays: 2, available_displays: 0, ..Default::default() };
        assert_eq!(fallback.project_display_count(), 2);
    }

    #[test]
    fn brightness_clamps_to_100() {
        let mut st = ControlsState::default();
        st.set_brightness(142);
        assert_eq!(st.brightness, Some(100));
    }

    #[test]
    fn only_wifi_and_bluetooth_are_radios() {
        for tile in TILES {
            assert_eq!(radio_of(tile).is_some(), matches!(tile, Tile::Wifi | Tile::Bluetooth));
        }
    }

    #[test]
    fn settings_targets_map_to_ms_settings_uris() {
        let all = [
            SettingsTarget::Wifi,
            SettingsTarget::Bluetooth,
            SettingsTarget::Hotspot,
            SettingsTarget::Airplane,
            SettingsTarget::Power,
            SettingsTarget::Display,
            SettingsTarget::Sound,
            SettingsTarget::NightLight,
            SettingsTarget::Cast,
            SettingsTarget::Windows,
        ];
        for t in all {
            assert!(t.uri().starts_with("ms-settings"), "{t:?}: {}", t.uri());
        }
    }
}
