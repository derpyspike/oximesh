// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! SSD1306 status-screen rendering.
//!
//! The panel is 128x64 with a 6x10 monospace font. Each tab uses an inverted
//! 12-pixel header bar and five content lines below it.

#![forbid(unsafe_code)]
#![no_std]

pub mod epd290;
pub mod sh1106;

pub use sh1106::Sh1106;

use core::fmt::Write;

use embedded_graphics::image::{Image, ImageRaw};
use embedded_graphics::mono_font::ascii::{FONT_5X8, FONT_6X10};
use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{PrimitiveStyle, Rectangle};
use embedded_graphics::text::{Alignment, Baseline, Text, TextStyleBuilder};
use heapless::String;
use oximesh_ui::{NodeInfoView, Tab, UiView, TAB_COUNT};

/// Characters that fit on one line at [`FONT_6X10`].
pub const LINE_CHARS: usize = 21;

/// Height of the inverted header bar.
pub const HEADER_HEIGHT: u32 = 12;

/// First content baseline.
const CONTENT_TOP: i32 = 14;

/// OLED drive levels for a screen brightness, as C++ (ThingPulse)
/// `OLEDDisplay::setBrightness`: contrast, pre-charge period and VCOMH.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OledLevels {
    /// SSD1306/SH1106 contrast (0x81).
    pub contrast: u8,
    /// Pre-charge period (0xD9): 0xF1, or 0 when dark.
    pub precharge: u8,
    /// VCOMH deselect level (0xDB).
    pub comdetect: u8,
}

/// The OLED levels for `brightness` (1..=255; 0, unset, is C++'s OLED
/// default of 255).
pub fn oled_levels(brightness: u8) -> OledLevels {
    let brightness = if brightness == 0 { 255 } else { brightness };
    let scaled = u32::from(brightness) * 1171 / 1000;
    // C++: brightness * 1.171, minus 43 from 128 up, into a uint8_t.
    let contrast = if brightness < 128 {
        scaled
    } else {
        scaled - 43
    }
    .min(255) as u8;
    OledLevels {
        contrast,
        precharge: 0xF1,
        comdetect: brightness / 8,
    }
}

/// The C++ Nexus boot cat (`graphics/img/icon.xbm`), 50x28, rows padded to
/// whole bytes, most significant bit first (XBM is least significant first).
const CAT_WIDTH: u32 = 50;
const CAT: [u8; 196] = [
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10,
    0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x38, 0x0E, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3C, 0x1E, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x3F, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x00, 0x7F, 0xFF, 0x80, 0x00, 0x00,
    0x00, 0x00, 0x7B, 0xF7, 0x80, 0x00, 0x00, 0x00, 0x00, 0x7F, 0xFF, 0x80, 0x00, 0x00, 0x00, 0x00,
    0x7F, 0xBF, 0x80, 0x00, 0x00, 0x00, 0x00, 0x3F, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3F, 0xFF,
    0xE0, 0x00, 0x40, 0x00, 0x00, 0x3F, 0xFF, 0xFC, 0x00, 0x60, 0x00, 0x00, 0x3F, 0xFF, 0xFF, 0x80,
    0x30, 0x00, 0x00, 0x3F, 0xFF, 0xFF, 0xE0, 0x30, 0x00, 0x00, 0x3F, 0xFF, 0xFF, 0xF0, 0x60, 0x00,
    0x00, 0x3F, 0xFF, 0xFF, 0xF8, 0xC0, 0x00, 0x00, 0x3F, 0xFF, 0xFF, 0xF9, 0x80, 0x00, 0x00, 0x3F,
    0xFF, 0xFF, 0xFB, 0x00, 0x00, 0x00, 0x3F, 0xFF, 0xFF, 0xFE, 0x00, 0x00, 0x00, 0x1F, 0xFF, 0xFF,
    0xFC, 0x00, 0x00, 0x00, 0x06, 0x30, 0x06, 0x60, 0x00, 0x00, 0x00, 0x06, 0x30, 0x06, 0x60, 0x00,
    0x00, 0x00, 0x06, 0x30, 0x06, 0x60, 0x00, 0x00, 0x00, 0x0F, 0x78, 0x0F, 0xF0, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00,
];

/// A 7x6 heart for the credit line (the font has no emoji).
const HEART: [u8; 6] = [0x6C, 0xFE, 0xFE, 0x7C, 0x38, 0x10];

/// The boot splash, after C++ Nexus `drawIconScreen` on a 128x64 OLED:
/// version and short name in the upper right, the cat in the middle, the
/// title below it and the credit along the bottom.
pub fn render_splash<D>(display: &mut D, version: &str, short_name: &str) -> Result<(), D::Error>
where
    D: DrawTarget<Color = BinaryColor>,
{
    display.clear(BinaryColor::Off)?;
    let width = display.bounding_box().size.width as i32;
    let small = MonoTextStyle::new(&FONT_5X8, BinaryColor::On);
    let right = TextStyleBuilder::new()
        .alignment(Alignment::Right)
        .baseline(Baseline::Top)
        .build();
    let centre = TextStyleBuilder::new()
        .alignment(Alignment::Center)
        .baseline(Baseline::Top)
        .build();

    Text::with_text_style(version, Point::new(width - 1, 0), small, right).draw(display)?;
    Text::with_text_style(short_name, Point::new(width - 1, 9), small, right).draw(display)?;

    let cat = ImageRaw::<BinaryColor>::new(&CAT, CAT_WIDTH);
    Image::new(&cat, Point::new((width - CAT_WIDTH as i32) / 2, 5)).draw(display)?;

    let title = MonoTextStyle::new(&FONT_6X10, BinaryColor::On);
    Text::with_text_style(
        "OxiMesh/JenTastic-rs",
        Point::new(width / 2, 36),
        title,
        centre,
    )
    .draw(display)?;

    // "With <heart> by @derpyspike", centred as one line.
    const BEFORE: &str = "With ";
    const AFTER: &str = " by @derpyspike";
    let line = (BEFORE.len() + AFTER.len()) as i32 * 5 + 7;
    let left = (width - line) / 2;
    let y = 55;
    let start = Text::with_baseline(BEFORE, Point::new(left, y), small, Baseline::Top);
    let heart_x = start.draw(display)?.x;
    let heart = ImageRaw::<BinaryColor>::new(&HEART, 7);
    Image::new(&heart, Point::new(heart_x, y + 1)).draw(display)?;
    Text::with_baseline(AFTER, Point::new(heart_x + 7, y), small, Baseline::Top).draw(display)?;
    Ok(())
}

/// Renders one tab.
pub fn render_tab<D>(display: &mut D, tab: Tab, view: &UiView<'_>) -> Result<(), D::Error>
where
    D: DrawTarget<Color = BinaryColor>,
{
    display.clear(BinaryColor::Off)?;
    draw_header(display, tab, view)?;

    match tab {
        Tab::NodeInfo => render_node_info(display, view)?,
        Tab::NodeDb => render_nodes(display, view)?,
        Tab::ChannelMessages => render_chat(display, view.channel_messages)?,
        Tab::DirectMessages => render_chat(display, view.direct_messages)?,
        #[cfg(feature = "canned")]
        Tab::Canned => render_lines(display, view.canned)?,
        #[cfg(feature = "waypoints")]
        Tab::Waypoints if view.waypoints.is_empty() => {
            draw_line(display, CONTENT_TOP + 10, "No waypoints")?;
        }
        #[cfg(feature = "waypoints")]
        Tab::Waypoints => render_lines(display, view.waypoints)?,
        Tab::LoRa => render_lora(display, view)?,
        Tab::Gps => render_gps(display, view)?,
        Tab::Radio => render_radio(display, view)?,
        Tab::OxiCore => render_persona(display, view.core, "MeshCore")?,
        Tab::OxiRNode => render_persona(display, view.rnode, "Reticulum")?,
        Tab::System => render_system(display, view)?,
        Tab::Ram => render_ram(display, view)?,
        Tab::About => render_about(display, view)?,
    }

    Ok(())
}

fn draw_header<D>(display: &mut D, tab: Tab, view: &UiView<'_>) -> Result<(), D::Error>
where
    D: DrawTarget<Color = BinaryColor>,
{
    let width = display.bounding_box().size.width;
    Rectangle::new(Point::zero(), Size::new(width, HEADER_HEIGHT))
        .into_styled(PrimitiveStyle::with_fill(BinaryColor::On))
        .draw(display)?;

    let style = MonoTextStyle::new(&FONT_6X10, BinaryColor::Off);
    let title = header_title(tab, view.node.channel, header_middle_width(view), width);
    Text::with_baseline(title.as_str(), Point::new(2, 1), style, Baseline::Top).draw(display)?;

    if view.header_battery {
        if let Some(voltage_mv) = view.battery_voltage_mv {
            let mut battery = String::<8>::new();
            let _ = write!(
                battery,
                "{}.{:02}V",
                voltage_mv / 1_000,
                (voltage_mv % 1_000) / 10
            );
            let text_width = battery.len() as u32 * 6;
            let total_width = text_width + 11;
            let x = width.saturating_sub(total_width) / 2;
            Rectangle::new(Point::new(x as i32, 3), Size::new(8, 6))
                .into_styled(PrimitiveStyle::with_stroke(BinaryColor::Off, 1))
                .draw(display)?;
            Rectangle::new(Point::new(x as i32 + 8, 5), Size::new(2, 2))
                .into_styled(PrimitiveStyle::with_fill(BinaryColor::Off))
                .draw(display)?;
            Text::with_baseline(
                battery.as_str(),
                Point::new((x + 11) as i32, 1),
                style,
                Baseline::Top,
            )
            .draw(display)?;
        } else {
            let clock = view.clock.unwrap_or("--:--");
            let clock_x = (width.saturating_sub(clock.len() as u32 * 6)) / 2;
            Text::with_baseline(clock, Point::new(clock_x as i32, 1), style, Baseline::Top)
                .draw(display)?;
        }
    } else {
        let clock = view.clock.unwrap_or("--:--");
        let clock_x = (width.saturating_sub(clock.len() as u32 * 6)) / 2;
        Text::with_baseline(clock, Point::new(clock_x as i32, 1), style, Baseline::Top)
            .draw(display)?;
    }

    let status = header_status(tab, &view.node);
    let status_x = width.saturating_sub(2 + status.len() as u32 * 6);
    Text::with_baseline(
        status.as_str(),
        Point::new(status_x as i32, 1),
        style,
        Baseline::Top,
    )
    .draw(display)
    .map(|_| ())
}

/// The header's middle part as drawn: the battery (icon and `N.NNV`) or the
/// clock, centred. Returns its width in pixels.
fn header_middle_width(view: &UiView<'_>) -> u32 {
    match (view.header_battery, view.battery_voltage_mv) {
        // "N.NNV" plus the 11-pixel icon.
        (true, Some(_)) => 5 * 6 + 11,
        _ => view.clock.unwrap_or("--:--").len() as u32 * 6,
    }
}

/// The header's title: the channel's name on the channel tab (Jenny,
/// 2026-12-03), cut to end a few pixels before the middle part; `CHAN`
/// for a channel without one; the tab's own title elsewhere.
fn header_title(tab: Tab, channel: &str, middle_width: u32, width: u32) -> String<32> {
    let mut title = String::new();
    if tab != Tab::ChannelMessages || channel.is_empty() {
        let _ = title.push_str(tab.title());
        return title;
    }
    let middle_left = width.saturating_sub(middle_width) / 2;
    let room = middle_left.saturating_sub(2 + 4) / 6;
    for c in channel.chars().take(room as usize) {
        if title.push(c).is_err() {
            break;
        }
    }
    title
}

fn header_status(tab: Tab, node: &NodeInfoView<'_>) -> String<12> {
    let mut status = String::new();
    let _ = write!(status, "{}/{}", tab.number(), TAB_COUNT);

    let mut flags = false;
    if node.usb_connected {
        let _ = status.push(' ');
        let _ = status.push('U');
        flags = true;
    }
    if node.ble_connected {
        if !flags {
            let _ = status.push(' ');
        }
        let _ = status.push('B');
        flags = true;
    }
    if node.wifi_connected {
        if !flags {
            let _ = status.push(' ');
        }
        let _ = status.push('W');
    }
    status
}

fn draw_line<D>(display: &mut D, y: i32, text: &str) -> Result<(), D::Error>
where
    D: DrawTarget<Color = BinaryColor>,
{
    let style = MonoTextStyle::new(&FONT_6X10, BinaryColor::On);
    Text::with_baseline(truncate(text), Point::new(0, y), style, Baseline::Top)
        .draw(display)
        .map(|_| ())
}

fn render_node_info<D>(display: &mut D, view: &UiView<'_>) -> Result<(), D::Error>
where
    D: DrawTarget<Color = BinaryColor>,
{
    let node = view.node;
    draw_line(display, CONTENT_TOP, node.name)?;
    draw_line(display, CONTENT_TOP + 10, node.id)?;
    draw_line(display, CONTENT_TOP + 20, node.channel)?;

    let mut line = String::<32>::new();
    let _ = write!(
        line,
        "UP {:02}:{:02} RX{} TX{}",
        (node.uptime_s / 3600) % 100,
        (node.uptime_s / 60) % 60,
        node.packets_rx,
        node.packets_tx
    );
    draw_line(display, CONTENT_TOP + 30, &line)?;

    let mut line = String::<32>::new();
    if node.usb_connected {
        let _ = line.push_str("USB ");
    }
    if node.ble_connected {
        let _ = line.push_str("BLE ");
    }
    if node.wifi_connected {
        let _ = line.push_str("WiFi");
    }
    if line.is_empty() {
        let _ = line.push_str("standalone");
    }
    draw_line(display, CONTENT_TOP + 40, &line)
}

fn render_nodes<D>(display: &mut D, view: &UiView<'_>) -> Result<(), D::Error>
where
    D: DrawTarget<Color = BinaryColor>,
{
    if view.nodes.is_empty() {
        return draw_line(display, CONTENT_TOP + 10, "No nodes yet");
    }

    for (index, row) in view.nodes.iter().take(5).enumerate() {
        let mut line = String::<32>::new();
        let _ = write!(
            line,
            "{} !{:04X} {}",
            row.name.as_str(),
            row.num & 0xFFFF,
            snr_text(row.snr_q4)
        );
        if let Some(hops) = row.hops {
            if hops > 0 {
                let _ = write!(line, " h{hops}");
            }
        }
        draw_line(display, CONTENT_TOP + 10 * index as i32, &line)?;
    }
    Ok(())
}

fn render_chat<D>(display: &mut D, messages: &[oximesh_ui::ChatRow]) -> Result<(), D::Error>
where
    D: DrawTarget<Color = BinaryColor>,
{
    if messages.is_empty() {
        return draw_line(display, CONTENT_TOP + 10, "No messages yet");
    }

    for (index, message) in messages.iter().take(5).enumerate() {
        let mut line = String::<48>::new();
        let _ = write!(line, "{}: {}", message.from.as_str(), message.text.as_str());
        draw_line(display, CONTENT_TOP + 10 * index as i32, &line)?;
    }
    Ok(())
}

#[cfg(any(feature = "canned", feature = "waypoints"))]
fn render_lines<D>(display: &mut D, lines: &[String<40>]) -> Result<(), D::Error>
where
    D: DrawTarget<Color = BinaryColor>,
{
    for (index, line) in lines.iter().take(5).enumerate() {
        draw_line(display, CONTENT_TOP + 10 * index as i32, line)?;
    }
    Ok(())
}

fn render_lora<D>(display: &mut D, view: &UiView<'_>) -> Result<(), D::Error>
where
    D: DrawTarget<Color = BinaryColor>,
{
    let lora = view.lora;
    let mut line = String::<32>::new();
    let _ = write!(
        line,
        "{}.{:03} MHz",
        lora.frequency_hz / 1_000_000,
        (lora.frequency_hz % 1_000_000) / 1_000
    );
    draw_line(display, CONTENT_TOP, &line)?;

    let mut line = String::<32>::new();
    let _ = write!(
        line,
        "SF{} BW{}.{}",
        lora.spreading_factor,
        lora.bandwidth_hz / 1_000,
        (lora.bandwidth_hz % 1_000) / 100
    );
    draw_line(display, CONTENT_TOP + 10, &line)?;

    let mut line = String::<32>::new();
    let _ = write!(line, "CR{} TX {}dBm", lora.coding_rate, lora.tx_power_dbm);
    draw_line(display, CONTENT_TOP + 20, &line)?;

    let mut line = String::<32>::new();
    let _ = write!(line, "hop {} {}", lora.hop_limit, lora.region);
    draw_line(display, CONTENT_TOP + 30, &line)?;

    draw_line(
        display,
        CONTENT_TOP + 40,
        if lora.use_preset { "preset" } else { "custom" },
    )
}

fn render_gps<D>(display: &mut D, view: &UiView<'_>) -> Result<(), D::Error>
where
    D: DrawTarget<Color = BinaryColor>,
{
    let gps = view.gps;
    if gps.fix_type == 0
        && gps.total_used == 0
        && gps.total_visible == 0
        && gps.latitude_i == 0
        && gps.longitude_i == 0
    {
        return draw_line(display, CONTENT_TOP + 10, "No GPS data");
    }

    let fix = match gps.fix_type {
        1 => "NOFIX",
        2 => "2D",
        3 => "3D",
        _ => "--",
    };
    let mut line = String::<32>::new();
    let _ = write!(
        line,
        "Fix:{} Q:{} H:{}.{:02}",
        fix,
        gps.fix_quality,
        gps.hdop_centi / 100,
        gps.hdop_centi % 100
    );
    draw_line(display, CONTENT_TOP, &line)?;

    let mut line = String::<32>::new();
    let _ = write!(
        line,
        "G{}/{} E{}/{} R{}/{}",
        gps.gps_used,
        gps.gps_visible,
        gps.galileo_used,
        gps.galileo_visible,
        gps.glonass_used,
        gps.glonass_visible
    );
    draw_line(display, CONTENT_TOP + 10, &line)?;

    let mut line = String::<32>::new();
    let _ = write!(
        line,
        "C{}/{} T{}/{}",
        gps.beidou_used, gps.beidou_visible, gps.total_used, gps.total_visible
    );
    draw_line(display, CONTENT_TOP + 20, &line)?;

    let mut line = String::<24>::new();
    let _ = write!(line, "Lat:{}", coord_text(gps.latitude_i));
    draw_line(display, CONTENT_TOP + 30, &line)?;

    let mut line = String::<32>::new();
    let _ = write!(
        line,
        "Lon:{} Alt:{}m",
        coord_text(gps.longitude_i),
        gps.altitude_m
    );
    draw_line(display, CONTENT_TOP + 40, &line)
}

fn coord_text(value: i32) -> String<16> {
    let mut text = String::new();
    let sign = if value < 0 { "-" } else { "" };
    let absolute = value.unsigned_abs();
    let _ = write!(
        &mut text,
        "{sign}{}.{:04}",
        absolute / 10_000_000,
        (absolute % 10_000_000) / 1_000
    );
    text
}

fn render_radio<D>(display: &mut D, view: &UiView<'_>) -> Result<(), D::Error>
where
    D: DrawTarget<Color = BinaryColor>,
{
    let radio = view.radio;
    let mut line = String::<32>::new();
    let _ = write!(line, "BLE {}", radio.ble_name);
    draw_line(display, CONTENT_TOP, &line)?;

    let pin = radio.ble_pin.unwrap_or("none");
    let mut line = String::<32>::new();
    let _ = write!(line, "PIN {pin}");
    draw_line(display, CONTENT_TOP + 10, &line)?;

    draw_line(
        display,
        CONTENT_TOP + 20,
        if radio.ble_connected {
            "BLE connected"
        } else {
            "BLE disconnected"
        },
    )?;

    if radio.wifi_ssid.is_empty() {
        draw_line(display, CONTENT_TOP + 30, "WiFi off")?;
    } else {
        let mut line = String::<32>::new();
        let state = if radio.wifi_connected { "up" } else { "down" };
        let _ = write!(line, "WiFi {} {}", radio.wifi_ssid, state);
        draw_line(display, CONTENT_TOP + 30, &line)?;
    }

    if radio.wifi_ip.is_empty() {
        draw_line(
            display,
            CONTENT_TOP + 40,
            if radio.usb_connected {
                "USB connected"
            } else {
                "IP --"
            },
        )
    } else {
        let mut line = String::<32>::new();
        let _ = write!(line, "IP {}", radio.wifi_ip);
        draw_line(display, CONTENT_TOP + 40, &line)
    }
}

fn render_persona<D>(
    display: &mut D,
    persona: oximesh_ui::PersonaView<'_>,
    protocol: &str,
) -> Result<(), D::Error>
where
    D: DrawTarget<Color = BinaryColor>,
{
    let mut line = String::<32>::new();
    let _ = write!(line, "RX{} TX{}", persona.rx, persona.tx);
    draw_line(display, CONTENT_TOP, &line)?;

    let mut line = String::<32>::new();
    if persona.last_len == 0 {
        let _ = line.push_str("Last: --");
    } else {
        let _ = write!(line, "Last: {}B", persona.last_len);
    }
    draw_line(display, CONTENT_TOP + 10, &line)?;

    draw_line(display, CONTENT_TOP + 20, persona.state)?;
    draw_line(display, CONTENT_TOP + 30, protocol)?;
    draw_line(
        display,
        CONTENT_TOP + 40,
        if persona.host_connected {
            "Host up"
        } else {
            "Host off"
        },
    )
}

fn render_system<D>(display: &mut D, view: &UiView<'_>) -> Result<(), D::Error>
where
    D: DrawTarget<Color = BinaryColor>,
{
    let system = view.system;
    let mut line = String::<32>::new();
    let _ = write!(
        line,
        "HEAP {}K/{}K",
        system.heap_used / 1024,
        system.heap_total / 1024
    );
    draw_line(display, CONTENT_TOP, &line)?;

    let mut line = String::<32>::new();
    let _ = write!(line, "FREE {}K", system.heap_free / 1024);
    draw_line(display, CONTENT_TOP + 10, &line)?;

    let mut line = String::<32>::new();
    let _ = write!(line, "CPU {}", temp_text(system.cpu_temp_tenths));
    draw_line(display, CONTENT_TOP + 20, &line)?;

    let mut line = String::<32>::new();
    let _ = write!(
        line,
        "UP {:02}:{:02}",
        (view.node.uptime_s / 3600) % 100,
        (view.node.uptime_s / 60) % 60
    );
    draw_line(display, CONTENT_TOP + 30, &line)?;

    let percent = system
        .heap_used
        .saturating_mul(100)
        .checked_div(system.heap_total)
        .unwrap_or(0);
    let mut line = String::<16>::new();
    let _ = write!(line, "USED {percent}%");
    draw_line(display, CONTENT_TOP + 40, &line)
}

fn render_ram<D>(display: &mut D, view: &UiView<'_>) -> Result<(), D::Error>
where
    D: DrawTarget<Color = BinaryColor>,
{
    let ram = view.ram;
    let mut line = String::<32>::new();
    let _ = write!(line, "APP {}K", ram.app_total / 1024);
    draw_line(display, CONTENT_TOP, &line)?;

    let mut line = String::<32>::new();
    let _ = write!(line, "STATIC {}K", ram.static_used / 1024);
    draw_line(display, CONTENT_TOP + 10, &line)?;

    let mut line = String::<32>::new();
    let _ = write!(
        line,
        "STACK USE {}K/{}K",
        ram.stack_used / 1024,
        ram.stack_total / 1024
    );
    draw_line(display, CONTENT_TOP + 20, &line)?;

    let mut line = String::<32>::new();
    let _ = write!(
        line,
        "HEAP {}K/{}K",
        ram.heap_used / 1024,
        ram.heap_total / 1024
    );
    draw_line(display, CONTENT_TOP + 30, &line)?;

    let mut line = String::<32>::new();
    if ram.s140_reserved == 0 {
        let _ = write!(line, "HEAP PEAK {}K S140n/a", ram.heap_high_water / 1024);
    } else {
        let _ = write!(
            line,
            "HEAP PEAK {}K S140{}K",
            ram.heap_high_water / 1024,
            ram.s140_reserved / 1024
        );
    }
    draw_line(display, CONTENT_TOP + 40, &line)
}

fn temp_text(tenths: Option<i16>) -> String<10> {
    let mut text = String::new();
    match tenths {
        Some(value) => {
            let sign = if value < 0 { "-" } else { "" };
            let magnitude = value.unsigned_abs();
            let _ = write!(&mut text, "{sign}{}.{}C", magnitude / 10, magnitude % 10);
        }
        None => {
            let _ = text.push_str("--");
        }
    }
    text
}

fn render_about<D>(display: &mut D, view: &UiView<'_>) -> Result<(), D::Error>
where
    D: DrawTarget<Color = BinaryColor>,
{
    let about = view.about;
    draw_line(display, CONTENT_TOP, "OxiMesh")?;
    let mut line = String::<32>::new();
    let _ = write!(line, "Version: {}", about.version);
    draw_line(display, CONTENT_TOP + 10, &line)?;
    let mut line = String::<32>::new();
    let _ = write!(line, "Commit: {}", about.commit);
    draw_line(display, CONTENT_TOP + 20, &line)?;
    let mut line = String::<32>::new();
    let _ = write!(line, "by {}", about.author);
    draw_line(display, CONTENT_TOP + 30, &line)?;
    draw_line(display, CONTENT_TOP + 40, "LICENSE: AGPLv3")
}

fn snr_text(snr_q4: i16) -> String<8> {
    let mut line = String::new();
    let sign = if snr_q4 < 0 { '-' } else { '+' };
    let magnitude = snr_q4.unsigned_abs();
    let _ = write!(
        line,
        "{}{}.{}",
        sign,
        magnitude / 4,
        (magnitude % 4) * 25 / 10
    );
    line
}

/// Truncates to at most [`LINE_CHARS`] Unicode scalar values.
pub fn truncate(text: &str) -> &str {
    text.char_indices()
        .nth(LINE_CHARS)
        .map_or(text, |(index, _)| &text[..index])
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_channel_tab_shows_the_channel_name_cut_before_the_middle() {
        use super::header_title;
        use oximesh_ui::Tab;
        // 128 px OLED, clock "12:34" (30 px) from x 49: 7 characters fit.
        assert_eq!(
            header_title(Tab::ChannelMessages, "Jenny", 30, 128),
            "Jenny"
        );
        assert_eq!(
            header_title(Tab::ChannelMessages, "LongFastSpain", 30, 128),
            "LongFas"
        );
        // Battery (41 px) from x 43: 6.
        assert_eq!(
            header_title(Tab::ChannelMessages, "LongFastSpain", 41, 128),
            "LongFa"
        );
        // The 296 px E290 has room for all of it.
        assert_eq!(
            header_title(Tab::ChannelMessages, "LongFastSpain", 30, 296),
            "LongFastSpain"
        );
        // No name: CHAN; other tabs keep their title.
        assert_eq!(header_title(Tab::ChannelMessages, "", 30, 128), "CHAN");
        assert_eq!(header_title(Tab::NodeDb, "Jenny", 30, 128), "NODES");
    }

    #[test]
    fn oled_levels_follow_cpp_set_brightness() {
        use super::{oled_levels, OledLevels};
        // C++: 255 * 1.171 - 43 = 255.6 -> 255; 100 * 1.171 = 117.
        assert_eq!(
            oled_levels(255),
            OledLevels {
                contrast: 255,
                precharge: 0xF1,
                comdetect: 31
            }
        );
        assert_eq!(oled_levels(0), oled_levels(255));
        assert_eq!(oled_levels(100).contrast, 117);
        assert_eq!(oled_levels(128).contrast, 106);
        assert_eq!(oled_levels(1).contrast, 1);
    }

    use super::render_splash;
    use embedded_graphics::pixelcolor::BinaryColor;
    use embedded_graphics::prelude::*;

    /// A 128x64 host framebuffer for layout checks.
    struct Frame([[bool; 128]; 64]);

    impl OriginDimensions for Frame {
        fn size(&self) -> Size {
            Size::new(128, 64)
        }
    }

    impl DrawTarget for Frame {
        type Color = BinaryColor;
        type Error = core::convert::Infallible;

        fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
        where
            I: IntoIterator<Item = Pixel<BinaryColor>>,
        {
            for Pixel(point, color) in pixels {
                assert!(
                    (0..128).contains(&point.x) && (0..64).contains(&point.y),
                    "drew off screen at {point:?}"
                );
                self.0[point.y as usize][point.x as usize] = color.is_on();
            }
            Ok(())
        }
    }

    /// `cargo test -p oximesh-ui-ssd1306 splash -- --nocapture` prints it.
    #[test]
    fn splash_fits_the_screen() {
        extern crate std;
        let mut frame = Frame([[false; 128]; 64]);
        render_splash(&mut frame, "0.1.0", "Mach").unwrap();
        for row in &frame.0 {
            let line: std::string::String =
                row.iter().map(|&on| if on { '#' } else { '.' }).collect();
            std::println!("{line}");
        }
        // The cat's ears are where C++ draws them, relative to the icon.
        assert!(frame.0[5 + 2][39 + 11]);
    }

    use super::{coord_text, header_status, snr_text, temp_text, truncate, LINE_CHARS};

    #[test]
    fn truncate_respects_the_line_width() {
        let long = "abcdefghijklmnopqrstuvwxyz";
        assert_eq!(truncate(long), &long[..LINE_CHARS]);
        assert_eq!(truncate("short"), "short");
    }

    #[test]
    fn snr_is_formatted_without_floats() {
        assert_eq!(snr_text(39).as_str(), "+9.7");
        assert_eq!(snr_text(-17).as_str(), "-4.2");
        assert_eq!(snr_text(0).as_str(), "+0.0");
    }
    use oximesh_ui::{NodeInfoView, Tab};

    fn node(usb: bool, ble: bool, wifi: bool) -> NodeInfoView<'static> {
        NodeInfoView {
            name: "oximesh",
            id: "!1b2c3de4",
            channel: "NarrowPlus",
            uptime_s: 1,
            packets_rx: 2,
            packets_tx: 3,
            usb_connected: usb,
            ble_connected: ble,
            wifi_connected: wifi,
        }
    }

    #[test]
    fn header_shows_page_and_transport_flags() {
        let page = |tab: Tab, flags: &str| {
            let mut text = heapless::String::<16>::new();
            let _ = core::fmt::Write::write_fmt(
                &mut text,
                format_args!("{}/{}{flags}", tab.number(), oximesh_ui::TAB_COUNT),
            );
            text
        };
        assert_eq!(
            header_status(Tab::NodeInfo, &node(false, false, false)).as_str(),
            page(Tab::NodeInfo, "").as_str()
        );
        assert_eq!(
            header_status(Tab::NodeDb, &node(true, false, false)).as_str(),
            page(Tab::NodeDb, " U").as_str()
        );
        assert_eq!(
            header_status(Tab::Radio, &node(true, true, true)).as_str(),
            page(Tab::Radio, " UBW").as_str()
        );
        assert_eq!(
            header_status(Tab::System, &node(false, false, true)).as_str(),
            page(Tab::System, " W").as_str()
        );
        assert_eq!(
            header_status(Tab::Ram, &node(false, false, true)).as_str(),
            page(Tab::Ram, " W").as_str()
        );
        assert_eq!(
            header_status(Tab::About, &node(false, false, true)).as_str(),
            page(Tab::About, " W").as_str()
        );
    }

    #[test]
    fn coordinates_are_fixed_width() {
        assert_eq!(coord_text(0).as_str(), "0.0000");
        assert_eq!(coord_text(404_168_000).as_str(), "40.4168");
        assert_eq!(coord_text(-37_030_000).as_str(), "-3.7030");
    }

    #[test]
    fn temperature_is_formatted_with_one_decimal() {
        assert_eq!(temp_text(Some(425)).as_str(), "42.5C");
        assert_eq!(temp_text(Some(-25)).as_str(), "-2.5C");
        assert_eq!(temp_text(None).as_str(), "--");
    }
}
