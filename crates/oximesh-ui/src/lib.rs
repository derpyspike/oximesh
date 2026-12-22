// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Status-screen model and tab definitions.
//!
//! The C++ UI is not being ported. This crate owns the small view model the
//! display drivers render, so the firmware does not grow a second copy of mesh
//! state. The SSD1306 renderer is in `oximesh-ui-ssd1306`.

#![forbid(unsafe_code)]
#![no_std]

use heapless::String;

/// Number of tabs in the carousel.
pub const TAB_COUNT: usize = 12;

/// One screen in the status carousel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    /// Identity, uptime and transport status for this node.
    NodeInfo,
    /// Recently heard peers, newest first.
    NodeDb,
    /// Received broadcast channel messages.
    ChannelMessages,
    /// Received direct messages.
    DirectMessages,
    /// LoRa modem configuration.
    LoRa,
    /// GNSS fix and per-constellation satellite counts.
    Gps,
    /// BLE and WiFi status.
    Radio,
    /// OxiCore / MeshCore persona.
    OxiCore,
    /// OxiRNode / Reticulum persona.
    OxiRNode,
    /// Heap usage and chip temperature.
    System,
    /// RAM partitions and stack high-water mark.
    Ram,
    /// Firmware version and authorship.
    About,
}

impl Tab {
    /// Tabs in rotation order.
    pub const ALL: [Self; TAB_COUNT] = [
        Self::NodeInfo,
        Self::NodeDb,
        Self::ChannelMessages,
        Self::DirectMessages,
        Self::LoRa,
        Self::Gps,
        Self::Radio,
        Self::OxiCore,
        Self::OxiRNode,
        Self::System,
        Self::Ram,
        Self::About,
    ];

    /// Zero-based position in the carousel.
    pub const fn index(self) -> usize {
        match self {
            Self::NodeInfo => 0,
            Self::NodeDb => 1,
            Self::ChannelMessages => 2,
            Self::DirectMessages => 3,
            Self::LoRa => 4,
            Self::Gps => 5,
            Self::Radio => 6,
            Self::OxiCore => 7,
            Self::OxiRNode => 8,
            Self::System => 9,
            Self::Ram => 10,
            Self::About => 11,
        }
    }

    /// One-based number shown in the header bar.
    pub const fn number(self) -> usize {
        self.index() + 1
    }

    /// The tab before this one.
    pub const fn previous(self) -> Self {
        match self {
            Self::NodeInfo => Self::About,
            Self::NodeDb => Self::NodeInfo,
            Self::ChannelMessages => Self::NodeDb,
            Self::DirectMessages => Self::ChannelMessages,
            Self::LoRa => Self::DirectMessages,
            Self::Gps => Self::LoRa,
            Self::Radio => Self::Gps,
            Self::OxiCore => Self::Radio,
            Self::OxiRNode => Self::OxiCore,
            Self::System => Self::OxiRNode,
            Self::Ram => Self::System,
            Self::About => Self::Ram,
        }
    }

    /// The tab after this one.
    pub const fn next(self) -> Self {
        match self {
            Self::NodeInfo => Self::NodeDb,
            Self::NodeDb => Self::ChannelMessages,
            Self::ChannelMessages => Self::DirectMessages,
            Self::DirectMessages => Self::LoRa,
            Self::LoRa => Self::Gps,
            Self::Gps => Self::Radio,
            Self::Radio => Self::OxiCore,
            Self::OxiCore => Self::OxiRNode,
            Self::OxiRNode => Self::System,
            Self::System => Self::Ram,
            Self::Ram => Self::About,
            Self::About => Self::NodeInfo,
        }
    }

    /// Short title shown in the inverted header bar.
    pub const fn title(self) -> &'static str {
        match self {
            Self::NodeInfo => "NODE",
            Self::NodeDb => "NODES",
            Self::ChannelMessages => "CHAN",
            Self::DirectMessages => "DMS",
            Self::LoRa => "LORA",
            Self::Gps => "GPS",
            Self::Radio => "RADIO",
            Self::OxiCore => "CORE",
            Self::OxiRNode => "RNODE",
            Self::System => "SYS",
            Self::Ram => "RAM",
            Self::About => "ABOUT",
        }
    }
}

/// Formats an epoch timestamp as a five-character UTC `HH:MM` label.
pub fn clock_text(epoch_seconds: Option<u32>) -> String<6> {
    let mut text = String::new();
    match epoch_seconds {
        Some(seconds) => {
            let day = seconds % 86_400;
            let _ = core::fmt::Write::write_fmt(
                &mut text,
                format_args!("{:02}:{:02}", day / 3_600, (day / 60) % 60),
            );
        }
        None => {
            let _ = text.push_str("--:--");
        }
    }
    text
}

/// One row in the NodeDB screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeRow {
    /// Node number.
    pub num: u32,
    /// Short name, truncated to the screen budget.
    pub name: String<8>,
    /// Last SNR in quarter-decibels.
    pub snr_q4: i16,
    /// Hops away, if known.
    pub hops: Option<u8>,
    /// Recency key, already normalised by the firmware.
    pub last_heard: u32,
}

/// One received message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatRow {
    /// Short sender name or id.
    pub from: String<8>,
    /// Message text, truncated by the renderer.
    pub text: String<40>,
}

/// Identity and counters for this node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeInfoView<'a> {
    /// Owner long name.
    pub name: &'a str,
    /// Owner id in `!xxxxxxxx` form.
    pub id: &'a str,
    /// Primary channel name.
    pub channel: &'a str,
    /// Seconds since boot.
    pub uptime_s: u32,
    /// Packets received since boot.
    pub packets_rx: u32,
    /// Packets transmitted since boot.
    pub packets_tx: u32,
    /// A serial phone client is streaming.
    pub usb_connected: bool,
    /// A BLE phone client is connected.
    pub ble_connected: bool,
    /// WiFi is associated.
    pub wifi_connected: bool,
}

/// LoRa modem configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoRaView {
    /// Frequency in hertz.
    pub frequency_hz: u32,
    /// Bandwidth in hertz.
    pub bandwidth_hz: u32,
    /// Spreading factor.
    pub spreading_factor: u8,
    /// Coding rate denominator.
    pub coding_rate: u8,
    /// Configured transmit power.
    pub tx_power_dbm: i8,
    /// Hop limit.
    pub hop_limit: u8,
    /// Region name.
    pub region: &'static str,
    /// True when the preset table chose the modem settings.
    pub use_preset: bool,
}

/// GNSS fix and per-constellation satellite counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpsView {
    /// GSA fix type: 1 none, 2 2D, 3 3D.
    pub fix_type: u8,
    /// GGA fix quality.
    pub fix_quality: u8,
    /// HDOP in hundredths.
    pub hdop_centi: u16,
    /// GPS satellites used/visible.
    pub gps_used: u8,
    /// GPS satellites visible.
    pub gps_visible: u8,
    /// Galileo satellites used.
    pub galileo_used: u8,
    /// Galileo satellites visible.
    pub galileo_visible: u8,
    /// GLONASS satellites used.
    pub glonass_used: u8,
    /// GLONASS satellites visible.
    pub glonass_visible: u8,
    /// BeiDou satellites used.
    pub beidou_used: u8,
    /// BeiDou satellites visible.
    pub beidou_visible: u8,
    /// Total satellites used.
    pub total_used: u8,
    /// Total satellites visible.
    pub total_visible: u8,
    /// Latest latitude in 1e-7 degrees.
    pub latitude_i: i32,
    /// Latest longitude in 1e-7 degrees.
    pub longitude_i: i32,
    /// Latest altitude in metres.
    pub altitude_m: i32,
}

/// Radio transport status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RadioView<'a> {
    /// BLE advertised name.
    pub ble_name: &'a str,
    /// BLE pairing PIN, when one exists.
    pub ble_pin: Option<&'a str>,
    /// A BLE client is connected.
    pub ble_connected: bool,
    /// WiFi SSID, empty when disabled.
    pub wifi_ssid: &'a str,
    /// IPv4 address, empty when unavailable.
    pub wifi_ip: &'a str,
    /// WiFi is associated and configured.
    pub wifi_connected: bool,
    /// Serial phone client is streaming.
    pub usb_connected: bool,
}

/// One alternate persona's status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PersonaView<'a> {
    /// Frames received from the radio.
    pub rx: u32,
    /// Frames queued for transmission.
    pub tx: u32,
    /// Length of the last received frame.
    pub last_len: u32,
    /// Host transport is connected, when the persona has one.
    pub host_connected: bool,
    /// Short state label.
    pub state: &'a str,
}

/// Heap and chip-temperature screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SystemView {
    /// Heap bytes in use.
    pub heap_used: u32,
    /// Heap capacity.
    pub heap_total: u32,
    /// Heap bytes free.
    pub heap_free: u32,
    /// Chip temperature in tenths of a degree Celsius.
    pub cpu_temp_tenths: Option<i16>,
}

/// RAM partitions and stack high-water mark.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RamView {
    /// Static/.data/.bss bytes, excluding the heap array.
    pub static_used: u32,
    /// Heap bytes currently allocated.
    pub heap_used: u32,
    /// Heap capacity.
    pub heap_total: u32,
    /// Largest heap usage observed.
    pub heap_high_water: u32,
    /// Stack high-water bytes.
    pub stack_used: u32,
    /// Maximum stack gap.
    pub stack_total: u32,
    /// RAM reserved below the app for the SoftDevice.
    pub s140_reserved: u32,
    /// Total application RAM region.
    pub app_total: u32,
}

/// About screen values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AboutView<'a> {
    /// Firmware version.
    pub version: &'a str,
    /// Git revision.
    pub commit: &'a str,
    /// Author credit.
    pub author: &'a str,
}

/// Everything the renderer needs for one frame.
#[derive(Clone, Debug, PartialEq)]
pub struct UiView<'a> {
    /// Node identity screen.
    pub node: NodeInfoView<'a>,
    /// NodeDB rows, already sorted newest first.
    pub nodes: &'a [NodeRow],
    /// Received channel messages, newest first.
    pub channel_messages: &'a [ChatRow],
    /// Received direct messages, newest first.
    pub direct_messages: &'a [ChatRow],
    /// LoRa screen.
    pub lora: LoRaView,
    /// GNSS screen.
    pub gps: GpsView,
    /// BLE/WiFi screen.
    pub radio: RadioView<'a>,
    /// OxiCore persona screen.
    pub core: PersonaView<'a>,
    /// OxiRNode persona screen.
    pub rnode: PersonaView<'a>,
    /// Heap and chip temperature screen.
    pub system: SystemView,
    /// RAM partitions and stack high-water mark.
    pub ram: RamView,
    /// Clock shown in the header, when wall time is known.
    pub clock: Option<&'a str>,
    /// Battery voltage shown when the header is in battery mode.
    pub battery_voltage_mv: Option<u32>,
    /// True while the header should show battery voltage instead of the clock.
    pub header_battery: bool,
    /// About screen.
    pub about: AboutView<'a>,
}

#[cfg(test)]
mod tests {
    use super::{clock_text, Tab};

    #[test]
    fn tabs_rotate_in_order() {
        assert_eq!(Tab::NodeInfo.next(), Tab::NodeDb);
        assert_eq!(Tab::NodeDb.next(), Tab::ChannelMessages);
        assert_eq!(Tab::ChannelMessages.next(), Tab::DirectMessages);
        assert_eq!(Tab::DirectMessages.next(), Tab::LoRa);
        assert_eq!(Tab::LoRa.next(), Tab::Gps);
        assert_eq!(Tab::Gps.next(), Tab::Radio);
        assert_eq!(Tab::Radio.next(), Tab::OxiCore);
        assert_eq!(Tab::OxiCore.next(), Tab::OxiRNode);
        assert_eq!(Tab::OxiRNode.next(), Tab::System);
        assert_eq!(Tab::System.next(), Tab::Ram);
        assert_eq!(Tab::Ram.next(), Tab::About);
        assert_eq!(Tab::About.next(), Tab::NodeInfo);
        assert_eq!(Tab::NodeInfo.previous(), Tab::About);
        for tab in Tab::ALL {
            assert_eq!(tab.next().previous(), tab);
        }
    }

    #[test]
    fn every_tab_has_a_short_title() {
        for tab in Tab::ALL {
            assert!(!tab.title().is_empty());
            assert!(tab.title().len() <= 6);
        }
    }

    #[test]
    fn clock_text_is_utc_and_fixed_width() {
        assert_eq!(clock_text(Some(0)).as_str(), "00:00");
        assert_eq!(clock_text(Some(3_661)).as_str(), "01:01");
        assert_eq!(clock_text(Some(86_399)).as_str(), "23:59");
        assert_eq!(clock_text(None).as_str(), "--:--");
    }

    #[test]
    fn tab_numbers_are_one_based_and_stable() {
        for (index, tab) in Tab::ALL.iter().copied().enumerate() {
            assert_eq!(tab.index(), index);
            assert_eq!(tab.number(), index + 1);
        }
        assert_eq!(Tab::About.number(), super::TAB_COUNT);
        assert_eq!(Tab::Ram.number(), 11);
    }
}
