//! The Controls page: Windows quick settings inside the island — Wi-Fi (with
//! connected SSID), Bluetooth, Airplane mode, Mobile hotspot (with client
//! count), Power mode, Microphone mute, Project (Win+P display topology),
//! Brightness and Master Volume sliders, Battery readout, and fixed shortcuts
//! to Windows Settings (Night light, Cast, Sound, Display, Settings).
//!
//! State lives in `nexora_core::controls::ControlsState` (and `st.volume` /
//! `st.power`). The background worker (`services::controls`) starts lazily the
//! first time this page opens and sleeps whenever the page is hidden,
//! collapsed, locked or the display is off.

use crate::commands::Command;
use crate::gfx::{Align, TextStyle, Weight};
use crate::icons::Icon;
use crate::state::AppState;
use crate::ui::{wid, wid_n, Ui};
use nexora_core::controls::{
    ControlsCmd, PowerMode, ProjectMode, Radio, SettingsTarget, Tile, TILES,
};
use nexora_core::geom::{palette, Color, Point, Rect};
use std::cell::Cell;

/// Content height matches System and Caffeine (256 DIP) so opening Controls
/// never resizes the island taller than existing pages.
const HEIGHT: f32 = 256.0;
const TILE_H: f32 = 56.0;
const GAP: f32 = 8.0;
const TILE_RADIUS: f32 = 12.0;
const BADGE_D: f32 = 30.0;
const SPLIT_W: f32 = 22.0;

const PROJECT_Y: f32 = 2.0 * TILE_H + GAP + 10.0; // 130
const PROJECT_H: f32 = 28.0;
const PROJECT_LABEL_W: f32 = 48.0;

const SLIDERS_Y: f32 = PROJECT_Y + PROJECT_H + 10.0; // 168
const SLIDER_ROW_H: f32 = 22.0;
const SLIDER_GAP: f32 = 6.0;
const SLIDER_ICON_W: f32 = 26.0;
const SLIDER_VAL_W: f32 = 42.0;

const DIVIDER_Y: f32 = SLIDERS_Y + 2.0 * SLIDER_ROW_H + SLIDER_GAP + 6.0; // 224
const FOOTER_Y: f32 = DIVIDER_Y + 4.0; // 228
const FOOTER_H: f32 = 26.0;

/// Throttle drag updates sent to WMI / Core Audio while scrubbing sliders.
const DRAG_SEND_INTERVAL_S: f64 = 0.06;

thread_local! {
    static LAST_BRIGHT_SEND: Cell<f64> = const { Cell::new(0.0) };
    static LAST_BRIGHT_VAL: Cell<u8> = const { Cell::new(0) };
    static LAST_VOL_SEND: Cell<f64> = const { Cell::new(0.0) };
}

pub fn height(_st: &AppState) -> f32 {
    HEIGHT
}

pub fn draw(ui: &mut Ui, st: &mut AppState, area: Rect) {
    let card = super::card::pill_card(st, area);

    // ---- 3×2 quick-toggle tiles
    let cols = 3usize;
    let tile_w = (area.w - (cols as f32 - 1.0) * GAP) / cols as f32;
    for (i, &tile) in TILES.iter().enumerate() {
        let (col, row) = (i % cols, i / cols);
        let r = Rect::new(
            area.x + col as f32 * (tile_w + GAP),
            area.y + row as f32 * (TILE_H + GAP),
            tile_w,
            TILE_H,
        );
        draw_tile(ui, st, r, tile);
    }

    // ---- Project (Win+P) segmented selector
    draw_project_row(ui, st, Rect::new(area.x, area.y + PROJECT_Y, area.w, PROJECT_H));

    // ---- Brightness and Volume sliders
    let bright_r = Rect::new(area.x, area.y + SLIDERS_Y, area.w, SLIDER_ROW_H);
    let vol_r = Rect::new(area.x, area.y + SLIDERS_Y + SLIDER_ROW_H + SLIDER_GAP, area.w, SLIDER_ROW_H);
    draw_brightness_row(ui, st, bright_r);
    draw_volume_row(ui, st, vol_r);

    // ---- Footer rule + Battery / Status + Windows Settings shortcuts
    let div_y = area.y + DIVIDER_Y;
    ui.c.line(Point::new(area.x, div_y), Point::new(area.right(), div_y), palette::BORDER, 1.0);
    draw_footer(ui, st, Rect::new(area.x, area.y + FOOTER_Y, area.w, FOOTER_H), card);
}

fn draw_tile(ui: &mut Ui, st: &mut AppState, r: Rect, tile: Tile) {
    let accent = st.accent;
    let more_target = tile.settings_target();
    let (active, is_alert, available, line) = tile_state(st, tile);
    let tint = if is_alert { palette::RED } else { accent };

    let main_w = if more_target.is_some() { (r.w - SPLIT_W).max(20.0) } else { r.w };
    let main_r = Rect::new(r.x, r.y, main_w, r.h);
    let main_resp = ui.button(wid_n("controls.tile", tile as u64), main_r);

    let more_resp = more_target.map(|_| {
        let mr = Rect::new(r.right() - SPLIT_W, r.y, SPLIT_W, r.h);
        (mr, ui.button(wid_n("controls.more", tile as u64), mr))
    });

    // Tile background fill reflects ON / OFF / Alert / Hover / Press clearly.
    let any_hover = main_resp.hovered || more_resp.as_ref().is_some_and(|(_, resp)| resp.hovered);
    let bg = if active || is_alert {
        let a = if main_resp.pressed {
            0.30
        } else if main_resp.hovered {
            0.24
        } else {
            0.18
        };
        tint.with_alpha(a)
    } else if main_resp.pressed {
        palette::SURFACE_PRESSED
    } else if main_resp.hovered {
        palette::SURFACE_HOVER
    } else {
        palette::SURFACE
    };
    ui.c.fill_rrect(r, TILE_RADIUS, bg);
    if active || is_alert {
        ui.c.stroke_rrect(r, TILE_RADIUS, tint.with_alpha(0.28), 1.0);
    }

    // Split chevron button highlight (independent of main toggle hover).
    if let Some((mr, ref resp)) = more_resp {
        let sep_col = if active || is_alert { tint.with_alpha(0.26) } else { palette::BORDER };
        ui.c.line(Point::new(mr.x, r.y + 10.0), Point::new(mr.x, r.bottom() - 10.0), sep_col, 1.0);
        if resp.hovered || resp.pressed {
            let wash = if resp.pressed { Color::white(0.18) } else { Color::white(0.10) };
            let pill = Rect::new(mr.x + 2.0, mr.y + 4.0, (mr.w - 6.0).max(8.0), mr.h - 8.0);
            ui.c.fill_rrect(pill, 8.0, wash);
        }
        let icon_col = if resp.hovered {
            palette::TEXT
        } else if active || is_alert {
            tint
        } else {
            palette::TEXT_FAINT
        };
        ui.c.icon(Icon::ChevronRight, Rect::from_center(mr.center(), 12.0, 12.0), icon_col);
    }

    // Icon badge on left.
    let icon = match (tile, is_alert) {
        (Tile::Wifi, _) => Icon::Wifi,
        (Tile::Bluetooth, _) => Icon::Bluetooth,
        (Tile::Airplane, _) => Icon::Airplane,
        (Tile::Hotspot, _) => Icon::Hotspot,
        (Tile::Energy, _) => Icon::Leaf,
        (Tile::Mic, true) => Icon::MicOff,
        (Tile::Mic, false) => Icon::Mic,
    };
    let badge_center = Point::new(r.x + 10.0 + BADGE_D / 2.0, r.center().y);
    let badge_bg = if active || is_alert {
        tint
    } else if any_hover && available {
        Color::white(0.15)
    } else {
        Color::white(0.09)
    };
    let icon_fg = if active || is_alert {
        palette::ON_ACCENT
    } else if available {
        palette::TEXT_DIM
    } else {
        palette::DISABLED
    };
    ui.c.fill_circle(badge_center, BADGE_D / 2.0, badge_bg);
    ui.c.icon(icon, Rect::from_center(badge_center, 15.0, 15.0), icon_fg);

    // Title + live state stacked beside the badge.
    let tx = r.x + 10.0 + BADGE_D + 9.0;
    let right_limit = if more_target.is_some() { r.right() - SPLIT_W - 4.0 } else { r.right() - 10.0 };
    let tw = (right_limit - tx).max(0.0);
    let title_col = if available || active || is_alert { palette::TEXT } else { palette::TEXT_DIM };
    let sub_col = if active || is_alert {
        tint
    } else if available {
        palette::TEXT_DIM
    } else {
        palette::TEXT_FAINT
    };
    ui.c.text(tile.label(), Rect::new(tx, r.y + 11.0, tw, 18.0), &TextStyle::body().weight(Weight::Semibold).color(title_col));
    ui.c.text(&line, Rect::new(tx, r.y + 29.0, tw, 16.0), &TextStyle::footnote().color(sub_col));

    // Actions.
    if main_resp.clicked {
        if let Some(cmd) = tap(st, tile) {
            st.cmd(Command::Controls(cmd));
        }
    }
    if let (Some(target), Some((_, resp))) = (more_target, more_resp) {
        if resp.clicked {
            st.cmd(Command::Controls(ControlsCmd::OpenSettings(target)));
        }
    }
}

/// Returns `(active, is_alert, available, subtitle)`.
fn tile_state(st: &AppState, tile: Tile) -> (bool, bool, bool, String) {
    let c = &st.controls;
    match tile {
        Tile::Wifi => match c.wifi {
            Some(true) => {
                let sub = c.wifi_ssid.clone().unwrap_or_else(|| "On".into());
                (true, false, true, sub)
            }
            Some(false) => (false, false, true, "Off".into()),
            None => (false, false, false, if c.ready { "Unavailable" } else { "Checking…" }.into()),
        },
        Tile::Bluetooth => match c.bluetooth {
            Some(true) => (true, false, true, "On".into()),
            Some(false) => (false, false, true, "Off".into()),
            None => (false, false, false, if c.ready { "Unavailable" } else { "Checking…" }.into()),
        },
        Tile::Airplane => match c.airplane {
            Some(true) => (true, false, true, "On".into()),
            Some(false) => (false, false, true, "Off".into()),
            None => (false, false, false, if c.ready { "Unavailable" } else { "Checking…" }.into()),
        },
        Tile::Hotspot => {
            if c.hotspot_busy {
                let label = if c.hotspot == Some(true) { "Stopping…" } else { "Starting…" };
                (true, false, true, label.into())
            } else {
                match c.hotspot {
                    Some(true) => {
                        let sub = if c.hotspot_clients > 0 {
                            format!("{} joined", c.hotspot_clients)
                        } else {
                            "On".into()
                        };
                        (true, false, true, sub)
                    }
                    Some(false) => (false, false, true, "Off".into()),
                    None => (false, false, true, if c.ready { "Unavailable" } else { "Checking…" }.into()),
                }
            }
        }
        Tile::Energy => {
            let active = c.power != PowerMode::Balanced;
            (active, false, true, c.power.short_label().into())
        }
        Tile::Mic => match c.mic_muted {
            Some(false) => (true, false, true, "Live".into()),
            Some(true) => (false, true, true, "Muted".into()),
            None => (false, false, false, if c.ready { "Unavailable" } else { "Checking…" }.into()),
        },
    }
}

fn draw_project_row(ui: &mut Ui, st: &mut AppState, row: Rect) {
    let label_r = Rect::new(row.x, row.y, PROJECT_LABEL_W, row.h);
    ui.c.text("Project", label_r, &TextStyle::footnote().color(palette::TEXT_DIM));

    let track = Rect::new(row.x + PROJECT_LABEL_W, row.y, (row.w - PROJECT_LABEL_W).max(160.0), row.h);
    ui.c.fill_rrect(track, track.h / 2.0, palette::SURFACE);

    let inner = track.inset(2.0, 2.0);
    let seg_w = inner.w / 4.0;
    let one_display = st.controls.project_display_count() <= 1;
    let compact = track.w < 430.0;
    let accent = st.accent;

    for (i, &mode) in ProjectMode::ALL.iter().enumerate() {
        let seg = Rect::new(inner.x + i as f32 * seg_w, inner.y, seg_w, inner.h);
        let selected = st.controls.project == mode;
        let disabled = one_display && mode != ProjectMode::Internal;
        let resp = if disabled { Default::default() } else { ui.button(wid_n("controls.project", i as u64), seg) };

        if selected {
            ui.c.fill_rrect(seg, seg.h / 2.0, accent.with_alpha(0.22));
        } else if resp.pressed {
            ui.c.fill_rrect(seg, seg.h / 2.0, Color::white(0.16));
        } else if resp.hovered {
            ui.c.fill_rrect(seg, seg.h / 2.0, Color::white(0.09));
        }

        let fg = if selected {
            accent
        } else if disabled {
            palette::DISABLED
        } else if resp.hovered {
            palette::TEXT
        } else {
            palette::TEXT_DIM
        };
        let text = if compact { mode.short_label() } else { mode.label() };
        ui.c.text(text, seg, &TextStyle::footnote().weight(if selected { Weight::Semibold } else { Weight::Regular }).color(fg).center());

        if resp.clicked && !disabled && !selected {
            st.cmd(Command::Controls(ControlsCmd::SetProject(mode)));
        }
    }
}

fn draw_brightness_row(ui: &mut Ui, st: &mut AppState, row: Rect) {
    let available = st.controls.brightness.is_some();
    let frac = st.controls.brightness.map(|b| b as f32 / 100.0).unwrap_or(0.0);
    let icon_r = Rect::new(row.x, row.y, SLIDER_ICON_W, row.h);
    let icon_col = if available { palette::TEXT_DIM } else { palette::DISABLED };
    ui.c.icon(Icon::Sun, Rect::from_center(icon_r.center(), 15.0, 15.0), icon_col);

    let bar_x = row.x + SLIDER_ICON_W + 4.0;
    let bar_w = (row.w - SLIDER_ICON_W - SLIDER_VAL_W - 10.0).max(60.0);
    let bar_r = Rect::new(bar_x, row.center().y - 3.0, bar_w, 6.0);
    let scrub = draw_slider(ui, wid("controls.brightness"), bar_r, frac, st.accent, available);

    if let Some(p) = scrub.held.or(scrub.released) {
        let pct = (p * 100.0).round().clamp(0.0, 100.0) as u8;
        st.controls.set_brightness(pct);
        let now = ui.now;
        let last_t = LAST_BRIGHT_SEND.with(|c| c.get());
        let last_v = LAST_BRIGHT_VAL.with(|c| c.get());
        if scrub.released.is_some() || scrub.began || (pct != last_v && now - last_t >= DRAG_SEND_INTERVAL_S) {
            LAST_BRIGHT_SEND.with(|c| c.set(now));
            LAST_BRIGHT_VAL.with(|c| c.set(pct));
            st.cmd(Command::Controls(ControlsCmd::SetBrightness(pct)));
        }
    }

    let val_r = Rect::new(row.right() - SLIDER_VAL_W, row.y, SLIDER_VAL_W, row.h);
    let label = match st.controls.brightness {
        Some(b) => format!("{b}%"),
        None => "—".into(),
    };
    let fg = if available { palette::TEXT_DIM } else { palette::DISABLED };
    ui.c.text(&label, val_r, &TextStyle::footnote().tabular().align(Align::Right).color(fg));
}

fn draw_volume_row(ui: &mut Ui, st: &mut AppState, row: Rect) {
    let known = st.volume.known;
    let muted = st.volume.muted;
    let frac = if muted { 0.0 } else { st.volume.level.clamp(0.0, 1.0) };

    let icon = if !known || muted || st.volume.level <= 0.001 {
        Icon::VolumeMute
    } else if st.volume.level < 0.5 {
        Icon::VolumeLow
    } else {
        Icon::Volume
    };
    let icon_r = Rect::new(row.x, row.y, SLIDER_ICON_W, row.h);
    let icon_col = if !known {
        palette::DISABLED
    } else if muted {
        palette::RED
    } else {
        palette::TEXT_DIM
    };
    if ui.icon_button(wid("controls.mute"), icon_r, icon, icon_col, 15.0).clicked && known {
        st.cmd(Command::Controls(ControlsCmd::ToggleMute));
    }

    let bar_x = row.x + SLIDER_ICON_W + 4.0;
    let bar_w = (row.w - SLIDER_ICON_W - SLIDER_VAL_W - 10.0).max(60.0);
    let bar_r = Rect::new(bar_x, row.center().y - 3.0, bar_w, 6.0);
    let fill_col = if muted { palette::TEXT_FAINT } else { st.accent };
    let scrub = draw_slider(ui, wid("controls.volume"), bar_r, frac, fill_col, known);

    if let Some(p) = scrub.held.or(scrub.released) {
        let clamped = p.clamp(0.0, 1.0);
        st.volume.level = clamped;
        if clamped > 0.0 {
            st.volume.muted = false;
        }
        let now = ui.now;
        let last_t = LAST_VOL_SEND.with(|c| c.get());
        if scrub.released.is_some() || scrub.began || now - last_t >= DRAG_SEND_INTERVAL_S {
            LAST_VOL_SEND.with(|c| c.set(now));
            st.cmd(Command::Controls(ControlsCmd::SetVolume(clamped)));
        }
    }

    let val_r = Rect::new(row.right() - SLIDER_VAL_W, row.y, SLIDER_VAL_W, row.h);
    let label = if !known {
        "—".into()
    } else if muted {
        "Muted".into()
    } else {
        format!("{}%", (st.volume.level * 100.0).round().clamp(0.0, 100.0) as u32)
    };
    let fg = if !known {
        palette::DISABLED
    } else if muted {
        palette::RED
    } else {
        palette::TEXT_DIM
    };
    ui.c.text(&label, val_r, &TextStyle::footnote().tabular().align(Align::Right).color(fg));
}

/// Crisp capsule slider with a circular thumb knob on hover/active/drag.
fn draw_slider(ui: &mut Ui, id: u64, r: Rect, value: f32, fill: Color, enabled: bool) -> crate::ui::Scrub {
    let hit = Rect::new(r.x, r.y - 8.0, r.w, r.h + 16.0);
    let resp = if enabled { ui.button(id, hit) } else { Default::default() };
    let frac = |x: f32| if r.w > 0.0 { ((x - r.x) / r.w).clamp(0.0, 1.0) } else { 0.0 };
    let held = if enabled && resp.pressed { ui.input.mouse.map(|m| frac(m.x)) } else { None };
    let began = enabled && resp.pressed && ui.input.just_pressed;
    let released = if enabled {
        ui.input.released.filter(|(rid, _)| *rid == id).map(|(_, p)| frac(p.x))
    } else {
        None
    };

    let thick = if enabled && (resp.hovered || held.is_some()) { r.h + 1.0 } else { r.h };
    let track = Rect::new(r.x, r.center().y - thick / 2.0, r.w, thick);
    ui.c.fill_rrect(track, thick / 2.0, if enabled { palette::TRACK } else { palette::SURFACE });

    let p = held.or(released).unwrap_or(value).clamp(0.0, 1.0);
    if enabled && p > 0.0 {
        ui.c.fill_rrect(Rect::new(track.x, track.y, (track.w * p).max(thick), track.h), thick / 2.0, fill);
    }
    if enabled {
        let knob_r = if resp.hovered || held.is_some() { 6.5 } else { 5.5 };
        let kx = (track.x + track.w * p).clamp(track.x + knob_r, track.right() - knob_r);
        let center = Point::new(kx, track.center().y);
        ui.c.fill_circle(center, knob_r, palette::ON_ACCENT);
        ui.c.stroke_rrect(Rect::from_center(center, knob_r * 2.0, knob_r * 2.0), knob_r, fill.with_alpha(0.55), 1.0);
    }
    if released.is_some() {
        ui.request_repaint();
    }
    crate::ui::Scrub { held, released, began }
}

fn draw_footer(ui: &mut Ui, st: &mut AppState, row: Rect, card: Option<(Rect, f32)>) {
    // Right side: fixed Windows Settings shortcuts + gear button.
    let gear_d = FOOTER_H - 2.0;
    let gear_r = Rect::new(row.right() - gear_d, row.y + 1.0, gear_d, gear_d);
    let mut rx = gear_r.x - 5.0;

    let show_labels = row.w >= 490.0;
    let links: [(SettingsTarget, &str, Icon); 4] = [
        (SettingsTarget::Display, "Display", Icon::Screen),
        (SettingsTarget::Sound, "Sound", Icon::Volume),
        (SettingsTarget::Cast, "Cast", Icon::Cast),
        (SettingsTarget::NightLight, "Night light", Icon::Moon),
    ];

    for (i, (target, label, icon)) in links.iter().enumerate() {
        let w = if show_labels {
            let tw = ui.c.measure(label, &TextStyle::footnote().weight(Weight::Semibold), 120.0).0;
            (tw + 35.0).ceil()
        } else {
            FOOTER_H
        };
        let r = Rect::new(rx - w, row.y + 1.0, w, FOOTER_H - 2.0);
        let resp = ui.button(wid_n("controls.link", i as u64), r);
        let fill = if resp.pressed {
            Color::white(0.20)
        } else if resp.hovered {
            Color::white(0.14)
        } else {
            palette::SURFACE
        };
        super::card::fill_box(ui, card, r, r.h / 2.0, fill);
        let fg = if resp.hovered { palette::TEXT } else { palette::TEXT_DIM };
        if show_labels {
            ui.c.icon(*icon, Rect::new(r.x + 8.0, r.center().y - 6.0, 12.0, 12.0), fg);
            ui.c.text(label, Rect::new(r.x + 24.0, r.y, (r.w - 32.0).max(0.0), r.h), &TextStyle::footnote().weight(Weight::Semibold).color(fg));
        } else {
            ui.c.icon(*icon, Rect::from_center(r.center(), 13.0, 13.0), fg);
        }
        if resp.clicked {
            st.cmd(Command::Controls(ControlsCmd::OpenSettings(*target)));
        }
        rx = r.x - 5.0;
    }

    // Windows Settings gear button on far right.
    let gear_resp = ui.button(wid("controls.winsettings"), gear_r);
    let gear_fill = if gear_resp.pressed {
        Color::white(0.20)
    } else if gear_resp.hovered {
        Color::white(0.14)
    } else {
        palette::SURFACE
    };
    super::card::fill_box(ui, card, gear_r, gear_r.h / 2.0, gear_fill);
    ui.c.icon(Icon::Gear, Rect::from_center(gear_r.center(), 13.5, 13.5), if gear_resp.hovered { palette::TEXT } else { palette::TEXT_DIM });
    if gear_resp.clicked {
        st.cmd(Command::Controls(ControlsCmd::OpenSettings(SettingsTarget::Windows)));
    }

    // Left side: transient status message (if any), else Battery / AC readout.
    let left_max_w = (rx - row.x - 8.0).max(40.0);
    if let Some(msg) = st.controls.status.clone() {
        ui.c.text(&msg, Rect::new(row.x + 2.0, row.y, left_max_w, row.h), &TextStyle::footnote().color(palette::ORANGE));
        return;
    }

    let p = st.power;
    let (bat_icon, bat_text, bat_col) = if p.has_battery {
        let icon = if p.charging { Icon::Bolt } else { Icon::Battery };
        let col = if p.charging {
            palette::GREEN
        } else if p.percent <= 20 {
            palette::RED
        } else if p.saver {
            palette::ORANGE
        } else {
            palette::TEXT_DIM
        };
        let text = if p.saver {
            format!("{}% · Saver", p.percent)
        } else if p.charging {
            format!("{}% · Charging", p.percent)
        } else {
            format!("{}%", p.percent)
        };
        (icon, text, col)
    } else {
        (Icon::Bolt, "AC power".into(), palette::TEXT_DIM)
    };

    let tw = ui.c.measure(&bat_text, &TextStyle::footnote().tabular(), left_max_w).0;
    let pill_w = (tw + 30.0).min(left_max_w).max(40.0);
    let bat_r = Rect::new(row.x, row.y + 1.0, pill_w, FOOTER_H - 2.0);
    let bat_resp = ui.button(wid("controls.battery"), bat_r);
    let bat_fill = if bat_resp.pressed {
        Color::white(0.18)
    } else if bat_resp.hovered {
        Color::white(0.12)
    } else {
        Color::white(0.0)
    };
    if bat_fill.a > 0.0 {
        super::card::fill_box(ui, card, bat_r, bat_r.h / 2.0, bat_fill);
    }
    ui.c.icon(bat_icon, Rect::new(bat_r.x + 6.0, bat_r.center().y - 6.5, 13.0, 13.0), bat_col);
    ui.c.text(&bat_text, Rect::new(bat_r.x + 23.0, bat_r.y, (bat_r.w - 28.0).max(0.0), bat_r.h), &TextStyle::footnote().tabular().color(if bat_resp.hovered { palette::TEXT } else { palette::TEXT_DIM }));
    if bat_resp.clicked {
        st.cmd(Command::Controls(ControlsCmd::OpenSettings(SettingsTarget::Power)));
    }
}

/// What a tap on `tile` asks for, given the current state.
pub fn tap(st: &AppState, tile: Tile) -> Option<ControlsCmd> {
    match tile {
        Tile::Wifi => st.controls.wifi.map(|_| ControlsCmd::ToggleRadio(Radio::Wifi)),
        Tile::Bluetooth => st.controls.bluetooth.map(|_| ControlsCmd::ToggleRadio(Radio::Bluetooth)),
        Tile::Hotspot => (!st.controls.hotspot_busy)
            .then(|| ControlsCmd::SetHotspot(!st.controls.hotspot.unwrap_or(false))),
        Tile::Energy => Some(ControlsCmd::SetPower(st.controls.power.next())),
        Tile::Airplane => st.controls.airplane.map(|on| ControlsCmd::SetAirplane(!on)),
        Tile::Mic => st.controls.mic_muted.map(|_| ControlsCmd::ToggleMicMute),
    }
}
