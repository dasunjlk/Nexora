# Implementation guideline — Task 09: the Controls tab

**Branch:** `feature/07-controls-tab` (initial) → `feature/controls-quick-settings` (full Quick Settings build) → `dev`
**Updated:** 2026-12-27
**Status:** implemented

## Goal

A core tab, **Controls**, bringing Windows' taskbar Quick Settings / action bar
controls inside the island: **Wi-Fi (with connected SSID), Bluetooth, Airplane
mode, Mobile hotspot (with client count), Power mode, Microphone mute, Project
(Win+P display topology), Brightness and Master Volume sliders, Battery status,
and fixed shortcuts to Windows Settings** (Night light, Cast, Sound, Display,
Settings, plus split `>` buttons on Wi-Fi, Bluetooth and Hotspot).

## Design

- **The tab** — `PageKind::Controls`, a hideable core tab (Settings › Tabs),
  placed after Music. Fixed content height of 256 DIP (matches System and
  Caffeine so opening it never grows the island window).
  - Top: 3×2 quick-toggle tile grid (Wi-Fi, Bluetooth, Airplane, Hotspot, Power,
    Mic). Whole tile toggles with distinct ON/OFF/alert fills; split `>` chevron
    opens the corresponding `ms-settings:` page.
  - Middle: full-width Project segmented picker (`PC screen only`, `Duplicate`,
    `Extend`, `Second screen only`; compact labels below 520 DIP).
  - Sliders: Brightness (WMI `root\WMI` with lazy `dxva2.dll` DDC/CI fallback)
    and Master Volume (reusing `services::audio::AudioService`) with clickable
    Mute button.
  - Footer: Battery / AC status pill (opens Power & sleep) plus Night light,
    Cast, Sound, Display and Windows Settings shortcuts. Transient error
    feedback renders inline on the left without shifting height.
- **`nexora_core::controls` (pure)** — state machine (`ControlsState`),
  `PowerMode` overlay GUID constants and non-panicking `parse_guid_u128`,
  `ProjectMode`, `SettingsTarget` constant URI allowlist, `AirplaneSaved`
  save/restore helper (single-radio and manual-off semantics), and tile order.
  Zero OS calls; unit-tested on all platforms.
- **`services/controls.rs` (Windows)** — started lazily via `OnceCell` on
  first open and paused whenever the tab is hidden, the island is collapsed,
  the session is locked, or the display is off. Refreshes every 3 s only while
  visible on screen.
  - Fixed Windows 10/11 overlay power GUIDs (`961cc777-2547-4f9d-8174-7d86181b8a7a`
    Efficiency, `00000000-...` Balanced, `ded574b5-45a0-4f42-8737-46345c09c238`
    Performance), AC/DC registry values (`ActiveOverlayAcPowerScheme` /
    `ActiveOverlayDcPowerScheme`), and lazy `LoadLibraryW("powrprof.dll")`.
  - Fixed 5-argument `SetDisplayConfig(None, None, flag | SDC_APPLY)` and
    `QDC_ALL_PATHS` target counting so "Second screen only" stays switchable.
  - WinRT `Windows.Devices.Radios`, connected Wi-Fi SSID via
    `NetworkInformation`, `NetworkOperatorTetheringManager` (`InTransition` +
    capability/status checks), WMI/DXVA2 brightness with drag coalescing, and
    Core Audio capture endpoint mic mute.
- **`services/audio.rs`** — extended with `set_volume` and `toggle_mute` on the
  existing audio thread (zero new threads/DLLs).
- **`shell.rs`** — `open_windows_settings(SettingsTarget)` allowlists only
  constant `ms-settings:` URIs on the existing background STA thread.
- **Testing, the hard rule**: no automated test ever touches a radio, display
  topology, hotspot, brightness or volume. `start_selftest` and the
  `page-controls` scene use canned state only.
- **Costs** — zero new crates; zero threads at rest (lazy `OnceCell`); zero
  polling when collapsed, locked or display off; `Win32_System_Wmi` feature
  only loads WMI COM DLLs when the Controls tab is first opened.
