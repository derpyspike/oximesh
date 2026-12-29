// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Status-screen task for the board's 128x64 OLED (SSD1306, SH1106 or a
//! 128x64 SH1107, from the manifest).

use core::sync::atomic::Ordering;

use display_interface::DisplayError;
use embassy_time::{Duration, Timer};
use embedded_graphics::pixelcolor::BinaryColor;
use embedded_graphics::prelude::DrawTarget;
use embedded_hal_bus::i2c::CriticalSectionDevice;
use esp_hal::gpio::{Input, Output};
use heapless::{String, Vec};
use oximesh_proto::meshtastic::User;
use oximesh_ui::{
    AboutView, ChatRow, GpsView, LoRaView, NodeInfoView, NodeRow, PersonaView, RadioView, RamView,
    SystemView, Tab, UiView,
};
use oximesh_ui_ssd1306::{render_splash, render_tab, Sh1106};
use ssd1306::mode::BufferedGraphicsMode;
use ssd1306::prelude::*;
use ssd1306::{I2CDisplayInterface, Ssd1306};

use crate::state::{self, WifiStatus, BLE_CONNECTED, PACKETS_RX, PACKETS_TX, PHONE_ACTIVE};
use crate::SharedI2c;

/// Git revision captured by the build script.
const COMMIT: &str = env!("OT_GIT_COMMIT");
/// Firmware version from Cargo.
const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Author credit requested for the About screen.
const AUTHOR: &str = "@derpyspike";

/// The buffered panel operations the screen needs, whatever the chip.
trait Panel: DrawTarget<Color = BinaryColor, Error = DisplayError> {
    fn init(&mut self) -> Result<(), DisplayError>;
    fn flush(&mut self) -> Result<(), DisplayError>;
    /// Screen brightness 1..=255, as C++ `setBrightness`.
    fn set_brightness(&mut self, level: u8) -> Result<(), DisplayError>;
    fn set_display_on(&mut self, on: bool) -> Result<(), DisplayError>;
}

type Ssd1306Panel<DI> = Ssd1306<DI, DisplaySize128x64, BufferedGraphicsMode<DisplaySize128x64>>;

impl<DI: WriteOnlyDataCommand> Panel for Ssd1306Panel<DI> {
    fn init(&mut self) -> Result<(), DisplayError> {
        ssd1306::mode::DisplayConfig::init(self)
    }

    fn flush(&mut self) -> Result<(), DisplayError> {
        Ssd1306::flush(self)
    }

    fn set_brightness(&mut self, level: u8) -> Result<(), DisplayError> {
        // C++'s contrast and pre-charge; the crate keeps VCOMH at its own.
        let levels = oximesh_ui_ssd1306::oled_levels(level);
        Ssd1306::set_brightness(
            self,
            Brightness::custom(levels.precharge >> 4, levels.contrast),
        )
    }

    fn set_display_on(&mut self, on: bool) -> Result<(), DisplayError> {
        Ssd1306::set_display_on(self, on)
    }
}

impl<DI: WriteOnlyDataCommand> Panel for Sh1106<DI> {
    fn init(&mut self) -> Result<(), DisplayError> {
        Sh1106::init(self)
    }

    fn flush(&mut self) -> Result<(), DisplayError> {
        Sh1106::flush(self)
    }

    fn set_brightness(&mut self, level: u8) -> Result<(), DisplayError> {
        Sh1106::set_brightness(self, level)
    }

    fn set_display_on(&mut self, on: bool) -> Result<(), DisplayError> {
        Sh1106::set_display_on(self, on)
    }
}

/// Drives the board's 128x64 OLED.
#[embassy_executor::task]
pub async fn display_task(
    i2c: &'static SharedI2c,
    mut reset: Option<Output<'static>>,
    _vext: Option<Output<'static>>,
) {
    if let Some(reset) = reset.as_mut() {
        reset.set_high();
        Timer::after(Duration::from_millis(2)).await;
        reset.set_low();
        Timer::after(Duration::from_millis(10)).await;
        reset.set_high();
        Timer::after(Duration::from_millis(10)).await;
    }

    let interface = I2CDisplayInterface::new_custom_address(
        CriticalSectionDevice::new(i2c),
        crate::board::DISPLAY_I2C_ADDRESS,
    );
    #[cfg(oximesh_display = "sh1106")]
    let display = Sh1106::new(interface);
    #[cfg(oximesh_display = "sh1107")]
    let display = Sh1106::sh1107(interface);
    #[cfg(not(any(oximesh_display = "sh1106", oximesh_display = "sh1107")))]
    let display = Ssd1306::new(interface, DisplaySize128x64, DisplayRotation::Rotate0)
        .into_buffered_graphics_mode();
    run_panel(display).await
}

async fn run_panel<D: Panel>(mut display: D) -> ! {
    if let Err(error) = display.init() {
        crate::logln!("display: init failed: {error:?}");
        #[cfg(feature = "ble")]
        crate::ble_task::no_screen();
        loop {
            Timer::after(Duration::from_secs(60)).await;
        }
    }

    // Boot splash for 3 s, as C++ Nexus; redrawn each second so the short
    // name shows as soon as it is loaded.
    for _ in 0..3 {
        if render_splash(
            &mut display,
            env!("CARGO_PKG_VERSION"),
            state::owner_short_name().as_str(),
        )
        .is_ok()
        {
            let _ = display.flush();
        }
        Timer::after(Duration::from_secs(1)).await;
    }

    let mut brightness = state::screen_brightness();
    let _ = display.set_brightness(brightness);

    let mut tab = Tab::NodeInfo;
    let mut last_rotate = state::now_ms();
    let mut last_refresh = last_rotate.wrapping_sub(1_000);
    let mut screen = state::ScreenPower::new(last_rotate);
    let mut panel_lit = true;

    loop {
        // BRIGHTNESS (or the app's UI config) changed it.
        if state::screen_brightness() != brightness {
            brightness = state::screen_brightness();
            let _ = display.set_brightness(brightness);
        }
        let now = state::now_ms();
        let mut dirty = false;
        let mut activity = state::take_screen_wake_request();

        if state::take_previous_screen_request() {
            tab = step(tab, Tab::previous);
            crate::logln!("display: tab {}", tab.title());
            last_rotate = now;
            dirty = true;
            activity = true;
        }

        if state::take_screen_request() {
            tab = step(tab, Tab::next);
            crate::logln!("display: tab {}", tab.title());
            last_rotate = now;
            dirty = true;
            activity = true;
        }

        #[cfg(feature = "module-waypoint")]
        if state::take_waypoint_screen_request() {
            tab = Tab::Waypoints;
            last_rotate = now;
            dirty = true;
            activity = true;
        }

        if state::take_chat_screen_request() {
            tab = Tab::ChannelMessages;
            crate::logln!("display: tab {}", tab.title());
            last_rotate = now;
            dirty = true;
            activity = true;
        }

        // Keep the pairing PIN visible and stop the carousel while a phone is
        // actually pairing. A fixed PIN is published from boot, so its mere
        // presence must not lock the screen on the Radio tab.
        let pairing = state::ble_pairing();
        if pairing && tab != Tab::Radio {
            tab = Tab::Radio;
            last_rotate = now;
            dirty = true;
        }
        if activity {
            screen.activity(now);
        }
        // Dark for good before a deep sleep.
        let lit = screen.update(now, state::screen_timeout_ms())
            && !oximesh_node::deep_sleep::powering_down();
        if lit != panel_lit {
            panel_switched(lit, display.set_display_on(lit));
            panel_lit = lit;
            dirty = true;
            // Show the woken tab for a full carousel period before rotating.
            last_rotate = now;
        }
        if !lit {
            // Dark: no carousel, no redraws, until input or a message.
            state::wait_for_screen_event(60_000).await;
            continue;
        }

        let interval = state::auto_screen_carousel_secs();
        if !canned_holds(tab)
            && !pairing
            && interval > 0
            && now.wrapping_sub(last_rotate) >= interval.saturating_mul(1000)
        {
            tab = step(tab, Tab::next);
            crate::logln!("display: tab {}", tab.title());
            last_rotate = now;
            dirty = true;
        }

        if dirty || now.wrapping_sub(last_refresh) >= 1_000 {
            let data = ScreenData::gather();
            let view = data.view();
            if let Err(error) = render_tab(&mut display, tab, &view) {
                crate::logln!("display: render failed: {error:?}");
            } else if let Err(error) = display.flush() {
                crate::logln!("display: flush failed: {error:?}");
            }
            last_refresh = now;
        }

        // Sleep until the next 1 s redraw or an early screen request
        // (button, D-pad, pairing prompt), instead of waking every 100 ms.
        let sleep_ms = state::display_sleep_ms(state::now_ms(), last_refresh, 1_000);
        state::wait_for_screen_event(sleep_ms).await;
    }
}

/// The E290's e-ink panel on its own SPI bus.
#[cfg(oximesh_display = "epd290")]
pub type EinkPanel = oximesh_ui_ssd1306::epd290::Epd290<
    embedded_hal_bus::spi::ExclusiveDevice<
        esp_hal::spi::master::Spi<'static, esp_hal::Async>,
        Output<'static>,
        embassy_time::Delay,
    >,
    Output<'static>,
    Output<'static>,
    Input<'static>,
    embassy_time::Delay,
>;

/// Drives the e-ink status screen: the OLED tabs, doubled, refreshed by C++'s
/// dynamic policy (a fast refresh for the button or a new tab, a full one
/// for timed redraws at most every 30 s). The panel keeps its picture
/// unpowered, so there is no screen timeout.
#[cfg(oximesh_display = "epd290")]
#[embassy_executor::task]
pub async fn eink_task(mut panel: EinkPanel) {
    use oximesh_ui_ssd1306::epd290::{Canvas, Frame, RefreshPolicy};

    // 4.7 KB: kept out of the task's future.
    static CANVAS: static_cell::StaticCell<Canvas> = static_cell::StaticCell::new();
    let canvas = CANVAS.init(Canvas::new());
    let mut policy = RefreshPolicy::new();
    let mut show = async |canvas: &Canvas, policy: &mut RefreshPolicy, frame: Frame| {
        let refresh = policy.decide(frame, canvas.hash(), state::now_ms());
        if let Err(error) = panel.show(canvas, refresh).await {
            crate::logln!("display: e-ink {refresh:?} failed: {error:?}");
        }
    };

    // The boot screen, drawn clean (C++ COSMETIC), shown for 3 s.
    let _ = render_splash(
        canvas,
        env!("CARGO_PKG_VERSION"),
        state::owner_short_name().as_str(),
    );
    show(canvas, &mut policy, Frame::Cosmetic).await;
    Timer::after(Duration::from_secs(3)).await;

    let mut tab = Tab::NodeInfo;
    let mut last_rotate = state::now_ms();
    let mut first = true;
    loop {
        let now = state::now_ms();
        let mut user = core::mem::take(&mut first);
        state::take_screen_wake_request();
        if state::take_previous_screen_request() {
            tab = step(tab, Tab::previous);
            last_rotate = now;
            user = true;
        }
        if state::take_screen_request() {
            tab = step(tab, Tab::next);
            last_rotate = now;
            user = true;
        }
        #[cfg(feature = "module-waypoint")]
        if state::take_waypoint_screen_request() {
            tab = Tab::Waypoints;
            last_rotate = now;
            user = true;
        }
        if state::take_chat_screen_request() {
            tab = Tab::ChannelMessages;
            last_rotate = now;
            user = true;
        }
        let pairing = state::ble_pairing();
        if pairing && tab != Tab::Radio {
            tab = Tab::Radio;
            last_rotate = now;
            user = true;
        }
        let interval = state::auto_screen_carousel_secs();
        if !canned_holds(tab)
            && !pairing
            && interval > 0
            && now.wrapping_sub(last_rotate) >= interval.saturating_mul(1000)
        {
            tab = step(tab, Tab::next);
            last_rotate = now;
            user = true;
        }
        let data = ScreenData::gather();
        let _ = render_tab(canvas, tab, &data.view());
        let frame = if user {
            Frame::Responsive
        } else {
            Frame::Background
        };
        show(canvas, &mut policy, frame).await;
        state::wait_for_screen_event(1_000).await;
    }
}

/// The tab one step on, past the ones with nothing to show.
fn step(tab: Tab, step: fn(Tab) -> Tab) -> Tab {
    let mut tab = step(tab);
    while !has_page(tab) {
        tab = step(tab);
    }
    tab
}

fn has_page(tab: Tab) -> bool {
    match tab {
        #[cfg(feature = "module-canned-message")]
        Tab::Canned => oximesh_node::canned_message::any(),
        #[cfg(feature = "module-waypoint")]
        Tab::Waypoints => oximesh_node::waypoints::any(),
        _ => true,
    }
}

/// Tells the canned messages which tab is on the screen; true while their
/// list keeps it there.
fn canned_holds(tab: Tab) -> bool {
    #[cfg(feature = "module-canned-message")]
    {
        oximesh_node::canned_message::set_shown(tab == Tab::Canned);
        oximesh_node::canned_message::busy()
    }
    #[cfg(not(feature = "module-canned-message"))]
    {
        let _ = tab;
        false
    }
}

/// The canned messages take the button while their list is open.
fn canned_press(long: bool) -> bool {
    #[cfg(feature = "module-canned-message")]
    return oximesh_node::canned_message::on_press(long);
    #[cfg(not(feature = "module-canned-message"))]
    {
        let _ = long;
        false
    }
}

/// Logs and publishes a panel power change.
///
/// The panel is switched with its own display-off command (charge pump off,
/// RAM kept), not the V3 `Vext` rail: Heltec's `variant.h` notes Vext also
/// powers the LoRa antenna boost, and the C++ firmware only cuts it before
/// deep sleep.
fn panel_switched(on: bool, result: Result<(), impl core::fmt::Debug>) {
    if let Err(error) = result {
        crate::logln!("display: panel switch failed: {error:?}");
    }
    state::set_screen_dark(!on);
    crate::logln!(
        "display: {}",
        if on { "on" } else { "off (screen timeout)" }
    );
}

/// Rotates the screen when the user button is pressed.
#[embassy_executor::task]
pub async fn button_task(mut button: Input<'static>) {
    let mut was_pressed = false;
    let mut long_fired = false;
    let mut held_ms = 0u32;
    // A press that lands on a dark screen only wakes it, like upstream
    // EVENT_PRESS in PowerFSM; it must not also change tab or channel.
    let mut wake_only = false;
    loop {
        let pressed = button.is_low();
        if pressed {
            held_ms = held_ms.saturating_add(20);
            if !was_pressed {
                was_pressed = true;
                held_ms = 0;
                wake_only = state::screen_dark();
                if wake_only {
                    state::request_screen_wake();
                }
            }
            if held_ms >= 800 && !long_fired && !wake_only {
                if !canned_press(true) {
                    state::select_next_channel();
                    state::request_chat_screen();
                }
                long_fired = true;
            }
        } else if was_pressed {
            if !long_fired && !wake_only && !canned_press(false) {
                state::request_next_screen();
            }
            was_pressed = false;
            long_fired = false;
            wake_only = false;
            held_ms = 0;
        }
        if !was_pressed {
            // Idle: sleep on the pin interrupt instead of sampling 50 times
            // a second. The 20 ms sample after the edge still debounces it.
            button.wait_for_low().await;
        }
        Timer::after(Duration::from_millis(20)).await;
    }
}

/// The second button (C++ `ALT_BUTTON_PIN`, active low with a pull-up):
/// a press shorter than 500 ms shows the previous tab (`ALT_PRESS`,
/// `showFrame(PREVIOUS)`). Its long press (`ALT_LONG`) only closes C++'s
/// banners and menus, which OxiMesh does not have.
#[embassy_executor::task]
pub async fn alt_button_task(mut button: Input<'static>) {
    loop {
        button.wait_for_low().await;
        let pressed_at = state::now_ms();
        // Debounce, then wait for the release.
        Timer::after(Duration::from_millis(20)).await;
        if button.is_high() {
            continue;
        }
        button.wait_for_high().await;
        if state::now_ms().wrapping_sub(pressed_at) < 500 {
            if state::screen_dark() {
                state::request_screen_wake();
            } else {
                state::request_previous_screen();
            }
        }
        Timer::after(Duration::from_millis(20)).await;
    }
}

/// Strings and snapshots that must outlive the borrowed `UiView`.
struct ScreenData {
    owner: User,
    channel: String<16>,
    nodes: Vec<NodeRow, 5>,
    channel_messages: Vec<ChatRow, 5>,
    direct_messages: Vec<ChatRow, 5>,
    #[cfg(feature = "module-canned-message")]
    canned: oximesh_node::canned_message::Lines,
    #[cfg(feature = "module-waypoint")]
    waypoints: Vec<String<40>, 5>,
    system: SystemView,
    gps: GpsView,
    clock: String<6>,
    battery_voltage_mv: Option<u32>,
    header_battery: bool,
    wifi: WifiStatus,
    wifi_ip: String<16>,
    ble_pin: Option<String<6>>,
    frequency_hz: u32,
    bandwidth_hz: u32,
    spreading_factor: u8,
    coding_rate: u8,
    tx_power_dbm: i8,
    hop_limit: u8,
    use_preset: bool,
    usb_connected: bool,
    ble_connected: bool,
    persona: state::PersonaStatus,
}

impl ScreenData {
    fn gather() -> Self {
        let link = state::link_config();
        let lora = state::config().lora().cloned().unwrap_or_default();
        let wifi = state::wifi_status();
        let selected = state::selected_channel();
        let channel = state::channel_name_for(usize::from(selected));
        let memory = state::memory_stats();
        let system = SystemView {
            heap_used: memory.used.min(u32::MAX as usize) as u32,
            heap_total: memory.total.min(u32::MAX as usize) as u32,
            heap_free: memory.free.min(u32::MAX as usize) as u32,
            cpu_temp_tenths: state::cpu_temp_tenths(),
        };
        let gps_status = state::gps_status();
        let position = state::last_position().unwrap_or_default();
        let gps = GpsView {
            fix_type: gps_status.fix_type,
            fix_quality: gps_status.fix_quality,
            hdop_centi: gps_status.hdop_centi,
            gps_used: gps_status.gps.used,
            gps_visible: gps_status.gps.visible,
            galileo_used: gps_status.galileo.used,
            galileo_visible: gps_status.galileo.visible,
            glonass_used: gps_status.glonass.used,
            glonass_visible: gps_status.glonass.visible,
            beidou_used: gps_status.beidou.used,
            beidou_visible: gps_status.beidou.visible,
            total_used: gps_status.total_used,
            total_visible: gps_status.total_visible,
            latitude_i: position.latitude_i,
            longitude_i: position.longitude_i,
            altitude_m: position.altitude,
        };
        let epoch = state::epoch_now();
        let clock = oximesh_ui::clock_text(epoch);
        let battery = state::device_telemetry();
        let header_battery =
            battery.voltage_mv.is_some() && (epoch.is_none() || (state::now_ms() / 5_000) % 2 == 1);
        let mut wifi_ip = String::<16>::new();
        if wifi.ip != [0; 4] {
            let _ = core::fmt::Write::write_fmt(
                &mut wifi_ip,
                format_args!(
                    "{}.{}.{}.{}",
                    wifi.ip[0], wifi.ip[1], wifi.ip[2], wifi.ip[3]
                ),
            );
        }

        let persona = state::persona_status();
        Self {
            owner: state::our_user(),
            channel,
            nodes: build_nodes(),
            channel_messages: build_chat(state::channel_messages_for(selected)),
            direct_messages: build_chat(state::direct_messages()),
            #[cfg(feature = "module-canned-message")]
            canned: oximesh_node::canned_message::lines(),
            #[cfg(feature = "module-waypoint")]
            waypoints: oximesh_node::waypoints::lines(),
            system,
            gps,
            clock,
            battery_voltage_mv: battery.voltage_mv,
            header_battery,
            wifi,
            wifi_ip,
            ble_pin: state::ble_pin().map(|pin| {
                let mut text = String::<6>::new();
                let _ = core::fmt::Write::write_fmt(&mut text, format_args!("{pin:06}"));
                text
            }),
            frequency_hz: link.frequency_hz,
            bandwidth_hz: link.bandwidth_hz().unwrap_or(0),
            spreading_factor: link.spreading_factor().unwrap_or(0),
            coding_rate: link.coding_rate().unwrap_or(0),
            tx_power_dbm: state::tx_power_dbm(),
            hop_limit: lora.hop_limit.min(u8::MAX as u32) as u8,
            use_preset: lora.use_preset,
            usb_connected: PHONE_ACTIVE.load(Ordering::Relaxed),
            ble_connected: BLE_CONNECTED.load(Ordering::Relaxed),
            persona,
        }
    }

    fn view(&self) -> UiView<'_> {
        let ram_state = state::ram_stats();
        let memory = state::memory_stats();
        UiView {
            node: NodeInfoView {
                name: if self.owner.long_name.is_empty() {
                    "oximesh"
                } else {
                    self.owner.long_name.as_str()
                },
                id: if self.owner.id.is_empty() {
                    "!--------"
                } else {
                    self.owner.id.as_str()
                },
                channel: self.channel.as_str(),
                uptime_s: state::now_ms() / 1000,
                packets_rx: PACKETS_RX.load(Ordering::Relaxed),
                packets_tx: PACKETS_TX.load(Ordering::Relaxed),
                usb_connected: self.usb_connected,
                ble_connected: self.ble_connected,
                wifi_connected: self.wifi.connected,
            },
            nodes: &self.nodes,
            channel_messages: &self.channel_messages,
            direct_messages: &self.direct_messages,
            #[cfg(feature = "module-canned-message")]
            canned: &self.canned,
            #[cfg(feature = "module-waypoint")]
            waypoints: &self.waypoints,
            lora: LoRaView {
                frequency_hz: self.frequency_hz,
                bandwidth_hz: self.bandwidth_hz,
                spreading_factor: self.spreading_factor,
                coding_rate: self.coding_rate,
                tx_power_dbm: self.tx_power_dbm,
                hop_limit: self.hop_limit,
                region: state::region_name(),
                use_preset: self.use_preset,
            },
            radio: RadioView {
                ble_name: "oximesh",
                ble_pin: self.ble_pin.as_ref().map(|pin| pin.as_str()),
                ble_connected: self.ble_connected,
                wifi_ssid: self.wifi.ssid.as_str(),
                wifi_ip: self.wifi_ip.as_str(),
                wifi_connected: self.wifi.connected,
                usb_connected: self.usb_connected,
            },
            core: PersonaView {
                rx: self.persona.core_rx,
                tx: self.persona.core_tx,
                last_len: self.persona.core_last,
                host_connected: false,
                state: "MeshCore frames",
            },
            rnode: PersonaView {
                rx: self.persona.rnode_rx,
                tx: self.persona.rnode_tx,
                last_len: self.persona.rnode_last,
                host_connected: self.persona.host_connected,
                state: if self.persona.host_connected {
                    "KISS host up"
                } else {
                    "KISS host off"
                },
            },
            system: self.system,
            ram: RamView {
                static_used: ram_state.static_used.min(u32::MAX as usize) as u32,
                heap_used: self.system.heap_used,
                heap_total: self.system.heap_total,
                heap_high_water: memory.high_water.min(u32::MAX as usize) as u32,
                stack_used: ram_state.stack_used.min(u32::MAX as usize) as u32,
                stack_total: ram_state.stack_total.min(u32::MAX as usize) as u32,
                s140_reserved: 0,
                app_total: ram_state.app_total.min(u32::MAX as usize) as u32,
            },
            gps: self.gps,
            clock: Some(self.clock.as_str()),
            battery_voltage_mv: self.battery_voltage_mv,
            header_battery: self.header_battery,
            about: AboutView {
                version: VERSION,
                commit: COMMIT,
                author: AUTHOR,
            },
        }
    }
}

fn build_chat(entries: Vec<state::ChatEntry, { state::CHAT_HISTORY }>) -> Vec<ChatRow, 5> {
    let mut rows = Vec::new();
    for entry in entries.iter().take(5) {
        let _ = rows.push(ChatRow {
            from: entry.from.clone(),
            text: entry.text.clone(),
        });
    }
    rows
}

fn build_nodes() -> Vec<NodeRow, 5> {
    let mut rows: Vec<NodeRow, 5> = Vec::new();
    critical_section::with(|cs| {
        let nodes = state::NODES.borrow(cs).borrow();
        for record in nodes.iter() {
            let recency = record
                .last_heard_epoch
                .or_else(|| record.last_heard.map(|time| time.as_millis()))
                .unwrap_or(0);
            let mut name = String::<8>::new();
            let source = if record.user.short_name.is_empty() {
                record.user.long_name.as_str()
            } else {
                record.user.short_name.as_str()
            };
            for character in source.chars() {
                if name.push(character).is_err() {
                    break;
                }
            }
            let row = NodeRow {
                num: record.num.as_u32(),
                name,
                snr_q4: record.snr_q4,
                hops: record.hops_away,
                last_heard: recency,
            };

            let position = rows
                .iter()
                .position(|existing| existing.last_heard < row.last_heard)
                .unwrap_or(rows.len());
            if position < 5 {
                if rows.len() == 5 {
                    rows.pop();
                }
                let _ = rows.insert(position, row);
            }
        }
    });
    rows
}
