// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Heltec V3 / V4 and Seeed XIAO S3 firmware.
//!
//! The board is selected at compile time by `OT_BOARD`; `build.rs` generates
//! its pins and wiring from `boards/esp/<board>/board.toml` (see
//! `boards/codegen.rs`), and one `run_board` brings up what it wires. The V4
//! adds the GC1109/KCT8103L front-end wrapper.
//!
//! This firmware owns one radio, one serial phone API, one status screen and
//! optional BLE/WiFi phone transports. It speaks NarrowPlus at 869.618 MHz,
//! exchanges NodeInfo and text, and loads/saves `/prefs` on LittleFS.

#![no_std]
#![no_main]

#[cfg(oximesh_pin = "i2c_oled_sda")]
use core::cell::RefCell;

use embassy_executor::Spawner;
use embassy_time::Delay;
use embedded_hal_bus::spi::ExclusiveDevice;
#[cfg(oximesh_pin = "button")]
use esp_hal::gpio::Pull;
use esp_hal::gpio::{Input, InputConfig, Level, Output, OutputConfig};
#[cfg(oximesh_pin = "i2c_oled_sda")]
use esp_hal::i2c::master::{Config as I2cConfig, I2c};
use esp_hal::peripherals::Peripherals;
use esp_hal::ram;
use esp_hal::spi::master::{Config as SpiConfig, Spi};
use esp_hal::spi::Mode;
use esp_hal::time::Rate;
use esp_hal::timer::timg::TimerGroup;
#[cfg(any(
    not(oximesh_console = "usb"),
    all(feature = "module-position-gps", oximesh_pin = "gps_rx")
))]
use esp_hal::uart::{Config as UartConfig, Uart};
use oximesh_radio_sx126x::lora_support::GenericSx126xInterfaceVariant;
#[cfg(not(oximesh_radio = "lr2021"))]
use oximesh_radio_sx126x::lora_support::{Config, Sx1262};
use oximesh_radio_sx126x::MeshtasticRadio;
#[cfg(oximesh_frontend = "gc1109-kct8103l")]
use oximesh_radio_sx126x::{FrontendKind, HeltecV4Frontend};
#[cfg(oximesh_pin = "i2c_oled_sda")]
use static_cell::StaticCell;

// The board's pins, radio settings and identity, generated from
// boards/esp/<board>/board.toml by boards/codegen.rs.
mod board {
    include!(concat!(env!("OUT_DIR"), "/board.rs"));
    pub(crate) use board_pin;
    pub(crate) use hold_pins;
}
use board::board_pin;

use esp_backtrace as _;
use esp_println as _;

// Our own build time and commit: the no-argument form takes the time the
// bootloader crate itself was built, which Cargo caches for weeks.
esp_bootloader_esp_idf::esp_app_desc!(
    concat!(env!("CARGO_PKG_VERSION"), "-", env!("OT_GIT_COMMIT")),
    env!("CARGO_PKG_NAME"),
    env!("OT_APP_TIME"),
    env!("OT_APP_DATE"),
    esp_bootloader_esp_idf::ESP_IDF_COMPATIBLE_VERSION,
    esp_bootloader_esp_idf::MMU_PAGE_SIZE,
    0,
    u16::MAX,
    esp_bootloader_esp_idf::SECURE_VERSION
);

const BUILD_VERSION: &str = concat!("OxiMesh ", env!("CARGO_PKG_VERSION"));
const BUILD_COMMIT: &str = concat!("commit ", env!("OT_GIT_COMMIT"));
const BUILD_TIME: &str = concat!("built ", env!("OT_BUILD_TIME"));
const BUILD_REPO: &str = concat!("repo ", env!("OT_GIT_REPO"));
const BUILD_BOARD: &str = concat!("board ", env!("OT_BOARD_NAME"));

/// Lets the UART TX FIFO drain before a reset.
///
/// The panic message has just been queued to the UART; resetting at once
/// wipes the FIFO, which left only the first byte of every defmt panic frame
/// on the wire and made crashes impossible to decode. 115200 baud drains the
/// 128-byte FIFO in about 11 ms; wait a generous margin.
fn drain_uart_then_reset() -> ! {
    esp_hal::delay::Delay::new().delay_millis(100);
    esp_hal::system::software_reset()
}

/// A panic resets the chip, like the C++ firmware.
#[defmt::panic_handler]
fn defmt_panic() -> ! {
    drain_uart_then_reset()
}

/// A panic (or an unhandled CPU exception, which esp-hal turns into one)
/// keeps its location and message across the reset (crash.rs), is printed,
/// and resets the chip like the C++ firmware.
#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    oximesh_fw_esp32s3::crash::record_panic(info);
    esp_println::println!("\n!! {info}");
    drain_uart_then_reset()
}

/// Called by `esp-backtrace` after it has printed a panic/backtrace.
#[no_mangle]
extern "Rust" fn custom_halt() -> ! {
    drain_uart_then_reset()
}

#[no_mangle]
extern "Rust" fn _esp_println_timestamp() -> u64 {
    esp_hal::time::Instant::now()
        .duration_since_epoch()
        .as_millis()
}

#[esp_hal::main]
async fn main(spawner: Spawner) {
    #[cfg(any(feature = "ble", feature = "storage", feature = "wifi"))]
    {
        const DRAM2_UNINIT_SIZE: usize = {
            let range: core::ops::Range<usize> =
                esp_metadata_generated::memory_range!("DRAM2_UNINIT");
            range.end - range.start
        };
        esp_alloc::heap_allocator!(#[ram(reclaimed)] size: DRAM2_UNINIT_SIZE);
        // The main stack gets the DRAM left after .bss and this heap; boot
        // uses about 31 KiB of it (key derivation). The Wi-Fi socket buffers
        // are in PSRAM where there is one and statics otherwise, never on
        // this heap: LittleFS saves briefly need up to 28 KiB of it.
        esp_alloc::heap_allocator!(size: 52 * 1024);
        // `RAM`'s MB: the largest block internal RAM can give.
        oximesh_fw_esp32s3::state::set_largest_block_probe(
            oximesh_fw_esp32s3::heap::largest_internal_block,
        );
    }

    #[cfg(any(feature = "ble", feature = "wifi"))]
    let hal_config = esp_hal::Config::default().with_cpu_clock(esp_hal::clock::CpuClock::max());
    #[cfg(not(any(feature = "ble", feature = "wifi")))]
    let hal_config = esp_hal::Config::default();

    let peripherals = esp_hal::init(hal_config);
    oximesh_fw_esp32s3::init_state_platform();
    // A panic that reset the previous run: logged and listed in FAULTS.
    oximesh_fw_esp32s3::crash::report_previous();
    oximesh_fw_esp32s3::init_stack_guard();
    spawner.spawn(oximesh_fw_esp32s3::stack_task().expect("stack task"));

    esp_println::println!("oximesh: main started");
    esp_println::println!("{}", BUILD_VERSION);
    esp_println::println!("{}", BUILD_COMMIT);
    esp_println::println!("{}", BUILD_TIME);
    esp_println::println!("{}", BUILD_REPO);
    esp_println::println!("{}", BUILD_BOARD);

    run_board(spawner, peripherals).await;
}

/// Brings up the board the manifest describes: every pin comes from
/// `board_pin!`, and each optional part is built only on boards that wire it.
async fn run_board(spawner: Spawner, peripherals: Peripherals) -> ! {
    // Lines the board drives from boot (the manifest's [hold]).
    board::hold_pins!(peripherals);
    esp_println::println!("oximesh: {} board setup", board::BOARD_NAME);
    // The board's PA gain and SX1262 ceiling (C++ TX_GAIN_LORA,
    // SX126X_MAX_POWER); a front end detected later may replace the gain.
    oximesh_fw_esp32s3::state::set_tx_gain(board::RADIO_TX_GAIN, board::RADIO_MAX_POWER);
    #[cfg(oximesh_psram)]
    bring_up_psram(peripherals.PSRAM);
    let timer_group = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timer_group.timer0, peripherals.FROM_CPU_INTR0);
    esp_println::println!("oximesh: scheduler started");
    spawner.spawn(
        oximesh_fw_esp32s3::watchdog::run(esp_hal::rtc_cntl::Rtc::new(peripherals.RTC_TIMER))
            .expect("watchdog task"),
    );
    oximesh_fw_esp32s3::sleep_task::restore();
    oximesh_fw_esp32s3::gpio::install();
    spawner.spawn(oximesh_fw_esp32s3::gpio::watch_task().expect("GPIO watch task"));
    spawner.spawn(
        oximesh_fw_esp32s3::sleep_task::run(esp_hal::rtc_cntl::sleep::LowPower::new(
            peripherals.LPWR,
        ))
        .expect("sleep task"),
    );

    #[cfg(feature = "storage")]
    // Before storage makes any default config (its gps_mode).
    oximesh_node::defaults::set_board_has_gps(
        board::HAS_GPS && cfg!(feature = "module-position-gps"),
    );
    oximesh_node::defaults::set_board_has_screen(board::HAS_SCREEN);
    oximesh_node::defaults::set_screen_found(cfg!(any(
        oximesh_pin = "i2c_oled_sda",
        oximesh_display = "epd290"
    )));
    // What OxiRNode answers about this device (RNode_Firmware values).
    #[cfg(feature = "persona-rnode")]
    oximesh_node::rnode::init(oximesh_rnode::host::Device {
        platform: oximesh_rnode::host::PLATFORM_ESP32,
        mcu: oximesh_rnode::host::MCU_ESP32,
        board: oximesh_rnode::host::BOARD_GENERIC_ESP32,
        max_tx_power: board::RADIO_MAX_POWER.max(0) as u8,
    });
    let config_invalid = boot_storage(peripherals.FLASH, spawner);
    // Station G3 PA/LNA: detected once the vault is loaded, as C++.
    #[cfg(oximesh_frontend = "station-g3")]
    oximesh_fw_esp32s3::g3::install(
        esp_hal::gpio::Flex::new(board_pin!(peripherals, frontend_pa)),
        esp_hal::gpio::Flex::new(board_pin!(peripherals, frontend_lna)),
    );

    // A restored private key keeps the node number stable across reboots.
    // Without one, the hardware RNG seeds a fresh PKI identity.
    let mut seed = [0u8; 32];
    esp_hal::rng::Rng::new().read(&mut seed);
    let identity_changed = oximesh_fw_esp32s3::state::ensure_identity(seed);
    #[cfg(feature = "storage")]
    if identity_changed {
        if config_invalid {
            esp_println::println!(
                "identity: config.proto is invalid; keeping it and not saving a new key"
            );
        } else {
            oximesh_fw_esp32s3::state::request_save(oximesh_fw_esp32s3::state::SaveRequest::Config);
            oximesh_fw_esp32s3::state::request_save(oximesh_fw_esp32s3::state::SaveRequest::Device);
        }
    }

    // VEXT (active low) powers the OLED and the radio front-end bias on the
    // Heltecs. Keep the guard alive for the lifetime of the task.
    #[cfg(oximesh_pin = "vext")]
    let vext = Some(Output::new(
        board_pin!(peripherals, vext),
        Level::Low,
        OutputConfig::default(),
    ));
    #[cfg(not(oximesh_pin = "vext"))]
    let vext: Option<Output<'static>> = None;
    #[cfg(oximesh_pin = "oled_reset")]
    let oled_reset = Some(Output::new(
        board_pin!(peripherals, oled_reset),
        Level::High,
        OutputConfig::default(),
    ));
    #[cfg(not(oximesh_pin = "oled_reset"))]
    let oled_reset: Option<Output<'static>> = None;

    #[cfg(oximesh_pin = "i2c_oled_sda")]
    let shared_i2c: Option<&'static oximesh_fw_esp32s3::SharedI2c> = {
        let i2c = I2c::new(
            peripherals.I2C0,
            I2cConfig::default().with_frequency(Rate::from_khz(400)),
        )
        .expect("I2C config")
        .with_sda(board_pin!(peripherals, i2c_oled_sda))
        .with_scl(board_pin!(peripherals, i2c_oled_scl));
        // The OLED needs a moment on VEXT before it answers the scan.
        if vext.is_some() {
            esp_hal::delay::Delay::new().delay_millis(50);
        }
        let mut i2c = i2c;
        // The Wio-LR2021 Dev Kit's OLED and radio resets sit behind its
        // PCA9535 expander on this same bus: bring them up before the
        // scan, so the panel answers and the radio stays in reset until
        // the driver releases it.
        #[cfg(oximesh_pin = "radio_reset_pca9535-p13")]
        if let Err(error) = oximesh_fw_esp32s3::pca9535::init(&mut i2c).await {
            esp_println::println!("pca9535: expander init failed: {error:?}");
        }
        oximesh_i2c::scan::scan(&mut i2c, oximesh_fw_esp32s3::state::add_i2c_device);
        static I2C_BUS: StaticCell<oximesh_fw_esp32s3::SharedI2c> = StaticCell::new();
        let i2c_bus = I2C_BUS.init(critical_section::Mutex::new(RefCell::new(i2c)));
        spawner.spawn(
            oximesh_fw_esp32s3::display_task::display_task(i2c_bus, oled_reset, vext)
                .expect("display task"),
        );
        #[cfg(all(
            any(feature = "sensor-bme280", feature = "sensor-ina"),
            not(oximesh_pin = "i2c_sensors_sda")
        ))]
        spawner.spawn(oximesh_fw_esp32s3::sensor_task::run(i2c_bus).expect("sensor task"));
        Some(i2c_bus)
    };
    #[cfg(not(oximesh_pin = "i2c_oled_sda"))]
    let shared_i2c: Option<&'static oximesh_fw_esp32s3::SharedI2c> = None;
    // The board's second bus (C++ `Wire1`), where its sensors are.
    #[cfg(all(
        any(feature = "sensor-bme280", feature = "sensor-ina"),
        oximesh_pin = "i2c_sensors_sda"
    ))]
    {
        let mut i2c = I2c::new(
            peripherals.I2C1,
            I2cConfig::default().with_frequency(Rate::from_khz(100)),
        )
        .expect("sensor I2C config")
        .with_sda(board_pin!(peripherals, i2c_sensors_sda))
        .with_scl(board_pin!(peripherals, i2c_sensors_scl));
        oximesh_i2c::scan::scan(&mut i2c, oximesh_fw_esp32s3::state::add_i2c_device);
        static SENSOR_BUS: StaticCell<oximesh_fw_esp32s3::SharedI2c> = StaticCell::new();
        let bus = SENSOR_BUS.init(critical_section::Mutex::new(RefCell::new(i2c)));
        spawner.spawn(oximesh_fw_esp32s3::sensor_task::run(bus).expect("sensor task"));
    }
    #[cfg(not(any(
        oximesh_pin = "radio_reset_pca9535-p13",
        oximesh_pin = "battery_ctrl_pca9535-p10"
    )))]
    let _ = shared_i2c;
    #[cfg(not(oximesh_pin = "i2c_oled_sda"))]
    let _ = (vext, oled_reset);

    // The E290's e-ink, on SPI3 (the radio has SPI2).
    #[cfg(oximesh_display = "epd290")]
    {
        let spi = Spi::new(
            peripherals.SPI3,
            SpiConfig::default()
                .with_frequency(Rate::from_khz(4_000))
                .with_mode(Mode::_0),
        )
        .expect("e-ink SPI config")
        .with_sck(board_pin!(peripherals, eink_sck))
        .with_mosi(board_pin!(peripherals, eink_mosi))
        .into_async();
        let cs = Output::new(
            board_pin!(peripherals, eink_cs),
            Level::High,
            OutputConfig::default(),
        );
        let panel = oximesh_ui_ssd1306::epd290::Epd290::new(
            ExclusiveDevice::new(spi, cs, Delay).expect("e-ink SPI device"),
            Output::new(
                board_pin!(peripherals, eink_dc),
                Level::High,
                OutputConfig::default(),
            ),
            Output::new(
                board_pin!(peripherals, eink_reset),
                Level::High,
                OutputConfig::default(),
            ),
            Input::new(board_pin!(peripherals, eink_busy), InputConfig::default()),
            Delay,
        );
        spawner.spawn(oximesh_fw_esp32s3::display_task::eink_task(panel).expect("e-ink task"));
    }

    #[cfg(all(oximesh_pin = "battery", oximesh_pin = "battery_ctrl"))]
    spawner.spawn(
        oximesh_fw_esp32s3::battery_task::run(
            peripherals.ADC1,
            board_pin!(peripherals, battery),
            board_pin!(peripherals, battery_ctrl),
        )
        .expect("battery task"),
    );
    #[cfg(all(oximesh_pin = "battery", oximesh_pin = "battery_ctrl_pca9535-p10"))]
    spawner.spawn(
        oximesh_fw_esp32s3::battery_task::run_expander(
            peripherals.ADC1,
            board_pin!(peripherals, battery),
            shared_i2c.expect("battery divider I2C bus"),
        )
        .expect("battery task"),
    );
    #[cfg(oximesh_pin = "button")]
    {
        let mut button = Input::new(
            board_pin!(peripherals, button),
            InputConfig::default().with_pull(Pull::Up),
        );
        // The button wakes a deep sleep through the RTC path, on boards
        // where it sits on an RTC pad (GPIO0-21 on the S3).
        let wakes = button
            .apply_wakeup_config(&esp_hal::gpio::WakeupConfig::default().with_low_power_path(true))
            .is_ok();
        oximesh_node::deep_sleep::set_button_wake(wakes);
        if !wakes {
            esp_println::println!("sleep: the button cannot wake a deep sleep on this board");
        }
        spawner.spawn(oximesh_fw_esp32s3::display_task::button_task(button).expect("button task"));
    }
    // The status LED (C++ `LED_POWER`), and a second one blinking with it
    // where the board has one; dark until the task's first step.
    #[cfg(oximesh_pin = "led_power")]
    {
        use oximesh_fw_esp32s3::status_led::Led;
        let led = Led::new(
            Output::new(
                board_pin!(peripherals, led_power),
                Level::from(board::LED_ACTIVE_LOW),
                OutputConfig::default(),
            ),
            board::LED_ACTIVE_LOW,
        );
        #[cfg(oximesh_pin = "led_power_2")]
        let second = Some(Led::new(
            Output::new(
                board_pin!(peripherals, led_power_2),
                Level::from(board::LED_POWER_2_ACTIVE_LOW),
                OutputConfig::default(),
            ),
            board::LED_POWER_2_ACTIVE_LOW,
        ));
        #[cfg(not(oximesh_pin = "led_power_2"))]
        let second = None;
        spawner.spawn(oximesh_fw_esp32s3::status_led::run(led, second).expect("status LED task"));
    }
    // The second button (C++ ALT_BUTTON_PIN): previous tab.
    #[cfg(oximesh_pin = "alt_button")]
    {
        let button = Input::new(
            board_pin!(peripherals, alt_button),
            InputConfig::default().with_pull(Pull::Up),
        );
        spawner.spawn(
            oximesh_fw_esp32s3::display_task::alt_button_task(button).expect("alt button task"),
        );
    }

    // The phone API on the serial console: the S3's own USB on boards with
    // only native USB, else UART0 behind the board's USB-UART chip.
    #[cfg(oximesh_console = "usb")]
    {
        let (rx, tx) = esp_hal::usb::usb_serial_jtag::UsbSerialJtag::new(peripherals.USB_DEVICE)
            .into_async()
            .split();
        spawner.spawn(oximesh_fw_esp32s3::phone_task::run_usb(tx, rx).expect("phone task"));
    }
    #[cfg(not(oximesh_console = "usb"))]
    {
        let uart = Uart::new(
            peripherals.UART0,
            // Half of the 128 bytes: time for the interrupt to come.
            UartConfig::default()
                .with_baudrate(115_200)
                .with_rx(esp_hal::uart::RxConfig::default().with_fifo_full_threshold(64)),
        )
        .expect("UART config")
        .with_rx(peripherals.GPIO44)
        .with_tx(peripherals.GPIO43);
        spawner.spawn(oximesh_fw_esp32s3::phone_task::run_uart(uart).expect("phone task"));
    }
    // The GPS on UART1: enable and standby lines owned by the GPS power
    // task, which follows gps_mode (enable at GPS_EN_ACTIVE, standby high to
    // wake); reset released and held.
    #[cfg(all(feature = "module-position-gps", oximesh_pin = "gps_rx"))]
    {
        #[cfg(any(oximesh_pin = "gps_enable", oximesh_pin = "gps_reset"))]
        let level = |high: bool| if high { Level::High } else { Level::Low };
        #[cfg(oximesh_pin = "gps_enable")]
        let gps_enable = Some(Output::new(
            board_pin!(peripherals, gps_enable),
            level(!board::GPS_ENABLE_ACTIVE_LOW),
            OutputConfig::default(),
        ));
        #[cfg(not(oximesh_pin = "gps_enable"))]
        let gps_enable = None;
        #[cfg(oximesh_pin = "gps_standby")]
        let gps_standby = Some(Output::new(
            board_pin!(peripherals, gps_standby),
            Level::High,
            OutputConfig::default(),
        ));
        #[cfg(not(oximesh_pin = "gps_standby"))]
        let gps_standby = None;
        spawner.spawn(
            oximesh_fw_esp32s3::gps_task::power(
                gps_enable,
                board::GPS_ENABLE_ACTIVE_LOW,
                gps_standby,
            )
            .expect("GPS power task"),
        );
        #[cfg(oximesh_pin = "gps_reset")]
        core::mem::forget(Output::new(
            board_pin!(peripherals, gps_reset),
            level(board::GPS_RESET_ACTIVE_LOW),
            OutputConfig::default(),
        ));
        let uart = Uart::new(
            peripherals.UART1,
            UartConfig::default().with_baudrate(board::GPS_BAUD),
        )
        .expect("GPS UART config")
        .with_rx(board_pin!(peripherals, gps_rx))
        .with_tx(board_pin!(peripherals, gps_tx))
        .into_async();
        let (rx, _tx) = uart.split();
        spawner.spawn(oximesh_fw_esp32s3::gps_task::run(rx).expect("GPS task"));
    }
    spawner.spawn(oximesh_fw_esp32s3::system_task::run().expect("system task"));
    spawner.spawn(oximesh_fw_esp32s3::radio_task::power_task().expect("power task"));
    spawner.spawn(oximesh_node::faults::report_task().expect("fault report task"));
    spawner.spawn(oximesh_fw_esp32s3::radio_task::nodeinfo_task().expect("NodeInfo task"));
    spawner.spawn(oximesh_fw_esp32s3::radio_task::position_task().expect("position task"));
    spawner.spawn(oximesh_fw_esp32s3::radio_task::telemetry_task().expect("telemetry task"));
    #[cfg(feature = "module-environment-telemetry")]
    spawner.spawn(
        oximesh_fw_esp32s3::radio_task::environment_telemetry_task()
            .expect("environment telemetry task"),
    );
    #[cfg(feature = "module-power-telemetry")]
    spawner.spawn(
        oximesh_fw_esp32s3::radio_task::power_telemetry_task().expect("power telemetry task"),
    );
    #[cfg(feature = "module-neighbor-info")]
    spawner.spawn(oximesh_fw_esp32s3::radio_task::neighbor_info_task().expect("NeighborInfo task"));
    #[cfg(feature = "module-status-message")]
    spawner
        .spawn(oximesh_fw_esp32s3::radio_task::status_message_task().expect("StatusMessage task"));
    #[cfg(feature = "module-remote-hardware")]
    spawner.spawn(oximesh_node::remote_hardware::watch_task().expect("GPIO report task"));
    #[cfg(feature = "module-detection-sensor")]
    spawner.spawn(oximesh_node::detection_sensor::task().expect("detection sensor task"));
    #[cfg(feature = "module-serial")]
    spawner.spawn(oximesh_fw_esp32s3::serial_task::run(peripherals.UART2).expect("serial task"));
    #[cfg(feature = "module-store-forward")]
    spawner.spawn(oximesh_node::store_forward::task().expect("Store & Forward task"));
    #[cfg(feature = "module-mesh-beacon")]
    spawner.spawn(oximesh_fw_esp32s3::radio_task::mesh_beacon_task().expect("MeshBeacon task"));
    #[cfg(feature = "radio-ota")]
    spawner.spawn(oximesh_node::ota_update::task().expect("OTA update task"));
    spawner.spawn(oximesh_fw_esp32s3::state::nodes_save_task().expect("NodeDB save task"));

    #[cfg(feature = "wifi")]
    let wifi = if let Some((station, ssid)) = oximesh_fw_esp32s3::wifi_task::station_config() {
        let interface = esp_radio::wifi::Interface::station();
        let config = esp_radio::wifi::ControllerConfig::default()
            .with_initial_config(esp_radio::wifi::Config::Station(station));
        match esp_radio::wifi::WifiController::new(peripherals.WIFI, config) {
            Ok(controller) => Some((controller, interface, ssid)),
            Err(error) => {
                esp_println::println!("wifi: init failed: {error:?}");
                None
            }
        }
    } else {
        esp_println::println!("wifi: no SSID configured, staying off");
        None
    };

    #[cfg(feature = "wifi")]
    let wifi_started = if let Some((controller, interface, ssid)) = wifi {
        spawner.spawn(
            oximesh_fw_esp32s3::wifi_task::run(controller, interface, ssid).expect("WiFi task"),
        );
        true
    } else {
        false
    };
    #[cfg(not(feature = "wifi"))]
    let wifi_started = false;
    oximesh_fw_esp32s3::state::WIFI_STARTED
        .store(wifi_started, core::sync::atomic::Ordering::Relaxed);
    oximesh_fw_esp32s3::cpu_clock::apply_saved();

    // Give WiFi a chance to finish authentication and DHCP before the BLE
    // controller starts. This order is more reliable with esp-radio's current
    // coexistence support.
    if wifi_started {
        let _ = embassy_time::with_timeout(
            embassy_time::Duration::from_secs(20),
            oximesh_fw_esp32s3::state::WIFI_READY.receive(),
        )
        .await;
    }

    #[cfg(feature = "ble")]
    if oximesh_fw_esp32s3::state::bluetooth_enabled() {
        let config = esp_radio::ble::Config::default()
            .with_default_tx_power(oximesh_fw_esp32s3::ble_task::TX_POWER);
        let connector = esp_radio::ble::controller::BleConnector::new(peripherals.BT, config)
            .expect("BLE controller");
        oximesh_node::ble_power::install(&oximesh_fw_esp32s3::ble_task::TX_POWER_HOOKS);
        let controller: oximesh_fw_esp32s3::ble_task::BleController =
            bt_hci::controller::ExternalController::new(connector);
        spawner.spawn(oximesh_fw_esp32s3::ble_task::run(controller).expect("BLE task"));
    } else {
        esp_println::println!("ble: disabled by configuration");
    }

    log_heap();

    // The Wio-LR2021 Dev Kit resets the radio via P13 on the shared I2C bus.
    #[cfg(oximesh_pin = "radio_reset_pca9535-p13")]
    let reset = oximesh_fw_esp32s3::pca9535::RadioReset::new(
        shared_i2c.expect("the expander sits on the board's OLED I2C bus"),
    );
    #[cfg(not(oximesh_pin = "radio_reset_pca9535-p13"))]
    let reset = Output::new(
        board_pin!(peripherals, radio_reset),
        Level::Low,
        OutputConfig::default(),
    );
    let busy = Input::new(board_pin!(peripherals, radio_busy), InputConfig::default());
    let dio1 = Input::new(board_pin!(peripherals, radio_dio1), InputConfig::default());
    #[cfg(oximesh_pin = "radio_rxen")]
    let rxen = Some(Output::new(
        board_pin!(peripherals, radio_rxen),
        Level::Low,
        OutputConfig::default(),
    ));
    #[cfg(all(
        not(oximesh_pin = "radio_rxen"),
        oximesh_pin = "radio_reset_pca9535-p13"
    ))]
    let rxen: Option<oximesh_fw_esp32s3::pca9535::RadioReset> = None;
    #[cfg(all(
        not(oximesh_pin = "radio_rxen"),
        not(oximesh_pin = "radio_reset_pca9535-p13")
    ))]
    let rxen: Option<Output<'static>> = None;
    let interface =
        GenericSx126xInterfaceVariant::new(reset, dio1, busy, rxen, None).expect("radio interface");
    // Heltec V4 front end, as C++ LoRaFEMInterface::init: with its LDO on,
    // the shared CSD line reads high on a KCT8103L and low on a GC1109. Then
    // CSD becomes the chip enable, and the chip's own mode line is driven
    // (GC1109 CPS, KCT8103L CTX); DIO2 still selects TX/RX inside it.
    #[cfg(oximesh_frontend = "gc1109-kct8103l")]
    let interface = {
        use esp_hal::gpio::{AnyPin, Flex, Pin as _};
        let pa_power = Output::new(
            board_pin!(peripherals, frontend_pa_power),
            Level::High,
            OutputConfig::default(),
        );
        esp_hal::delay::Delay::new().delay_millis(5);
        let mut csd = Flex::new(board_pin!(peripherals, frontend_pa_enable));
        csd.apply_input_config(&InputConfig::default());
        csd.set_input_enable(true);
        let kind = if csd.is_high() {
            FrontendKind::Kct8103l
        } else {
            FrontendKind::Gc1109
        };
        csd.set_level(Level::High);
        csd.apply_output_config(&OutputConfig::default());
        csd.set_output_enable(true);
        let mode_pin: AnyPin<'static> = match kind {
            FrontendKind::Gc1109 => board_pin!(peripherals, frontend_gc1109_cps).degrade(),
            FrontendKind::Kct8103l => board_pin!(peripherals, frontend_kct8103l_ctx).degrade(),
        };
        let mode = Output::new(mode_pin, Level::Low, OutputConfig::default());
        // The detected chip's gain curve replaces the manifest's.
        oximesh_fw_esp32s3::state::set_tx_gain(kind.tx_gain(), board::RADIO_MAX_POWER);
        // C++ isLnaCanControl: only the KCT8103L's LNA can be bypassed.
        oximesh_fw_esp32s3::state::set_front_end(kind == FrontendKind::Kct8103l);
        esp_println::println!("oximesh: front end {:?}", kind);
        oximesh_fw_esp32s3::state::log(format_args!("radio: front end {kind:?}"));
        HeltecV4Frontend::new(interface, kind, pa_power, csd, mode)
    };
    // BUSY waits give up (50 ms running, 1 s in init) instead of hanging on a
    // chip that holds BUSY, as RadioLib; the radio task then re-inits it.
    let interface = oximesh_radio_sx126x::BoundedBusy::new(interface, Delay);

    let nss = Output::new(
        board_pin!(peripherals, radio_cs),
        Level::High,
        OutputConfig::default(),
    );
    let spi = Spi::new(
        peripherals.SPI2,
        SpiConfig::default()
            .with_frequency(Rate::from_khz(8_000))
            .with_mode(Mode::_0)
            // Radio transfers (at most 511 bytes, ~0.5 ms) run in place: an
            // async transfer goes round the executor each time, too slow for
            // an LR2021 streaming a long FLRC frame (FIFO deadlines ~1.4 ms).
            .with_min_async_transfer_size(512),
    )
    .expect("SPI config")
    .with_sck(board_pin!(peripherals, radio_sck))
    .with_mosi(board_pin!(peripherals, radio_mosi))
    .with_miso(board_pin!(peripherals, radio_miso))
    .into_async();
    let spi = ExclusiveDevice::new(spi, nss, Delay).expect("SPI device");

    esp_println::println!("oximesh: radio init");
    // Every transmission's power goes through the board's PA gain and ceiling.
    // A dead or missing radio is reported and parked; Wi-Fi, BLE, USB and
    // Nexus keep running so the node can say what happened.
    #[cfg(not(oximesh_radio = "lr2021"))]
    let init = MeshtasticRadio::new(
        spi,
        interface,
        sx1262_config(),
        Delay,
        oximesh_fw_esp32s3::state::chip_power,
    );
    // An LR2021 (the CutreTech LR2021's NiceRF module): the board's IRQ DIO,
    // RF switch and PA table, as on the nRF boards with one.
    #[cfg(oximesh_radio = "lr2021")]
    let init = MeshtasticRadio::from_kind(
        oximesh_radio_sx126x::lora_support::Lr2021::new(
            spi,
            interface,
            oximesh_radio_sx126x::lora_support::lr2021_board_config(
                board::RADIO_TCXO_MV,
                board::RADIO_RX_BOOST,
                board::RADIO_IRQ_DIO,
                board::RADIO_LR2021_RF_SWITCH,
                board::RADIO_LR2021_PA_DATASHEET,
                board::RADIO_DCDC,
                board::RADIO_LR2021_GPIO_HIGH,
            ),
        ),
        Delay,
        oximesh_fw_esp32s3::state::chip_power,
    );
    let radio = match embassy_time::with_timeout(embassy_time::Duration::from_secs(10), init).await
    {
        Ok(Ok(radio)) => radio,
        Ok(Err(error)) => radio_down(format_args!("init failed: {error:?}")).await,
        Err(_) => radio_down(format_args!("init timed out")).await,
    };
    esp_println::println!("oximesh: radio ready");

    // The radio loop as its own task, as on nRF (b1b6421): run inside this
    // one, every received packet sat on main's boot frame (16 KB on the
    // CutreTech LR2021, ~61 KB worst chain); its own task starts it at the
    // bottom of the stack.
    spawner.spawn(radio_loop(radio).expect("radio task"));
    oximesh_fw_esp32s3::stack_boot_done();
    core::future::pending().await
}

/// The board's radio, one concrete type per board (an embassy task cannot
/// be generic).
type RadioSpi = ExclusiveDevice<Spi<'static, esp_hal::Async>, Output<'static>, Delay>;
// The Wio-LR2021 Dev Kit's reset is the expander's P13 line, driven over
// the shared I2C bus; every other board's is a GPIO.
#[cfg(all(
    not(oximesh_frontend = "gc1109-kct8103l"),
    oximesh_pin = "radio_reset_pca9535-p13"
))]
type RadioIv = oximesh_radio_sx126x::BoundedBusy<
    GenericSx126xInterfaceVariant<oximesh_fw_esp32s3::pca9535::RadioReset, Input<'static>>,
    Delay,
>;
#[cfg(all(
    not(oximesh_frontend = "gc1109-kct8103l"),
    not(oximesh_pin = "radio_reset_pca9535-p13")
))]
type RadioIv = oximesh_radio_sx126x::BoundedBusy<
    GenericSx126xInterfaceVariant<Output<'static>, Input<'static>>,
    Delay,
>;
#[cfg(oximesh_frontend = "gc1109-kct8103l")]
type RadioIv = oximesh_radio_sx126x::BoundedBusy<
    HeltecV4Frontend<
        GenericSx126xInterfaceVariant<Output<'static>, Input<'static>>,
        Output<'static>,
        esp_hal::gpio::Flex<'static>,
        Output<'static>,
    >,
    Delay,
>;
#[cfg(not(oximesh_radio = "lr2021"))]
type RadioKind = oximesh_radio_sx126x::lora_support::Sx126x<RadioSpi, RadioIv, Sx1262>;
#[cfg(oximesh_radio = "lr2021")]
type RadioKind = oximesh_radio_sx126x::lora_support::Lr2021<RadioSpi, RadioIv>;
type BoardRadio = MeshtasticRadio<RadioKind, Delay>;

/// The radio loop: received packets, TX queue, Nexus over the mesh.
#[embassy_executor::task]
async fn radio_loop(radio: BoardRadio) -> ! {
    oximesh_fw_esp32s3::radio_task::run(radio).await
}

/// Mounts the filesystem, loads the preferences into the node state and
/// starts the storage task. Returns true when `config.proto` is invalid.
///
/// A valid Oxi Backup goes over the settings files that are corrupt or
/// missing (fresh filesystem, factory reset), each on its own; over all
/// three on `OXIBACKUP RESTORE CONFIRM`; and, in RAM only, over the
/// defaults when the filesystem does not mount. As on nRF.
///
/// Out of line on purpose: the loaded settings are several kilobytes, and
/// inlined they stayed in the main task's frame for the whole of boot.
#[cfg(feature = "storage")]
#[inline(never)]
fn boot_storage(flash: esp_hal::peripherals::FLASH<'static>, spawner: Spawner) -> bool {
    use oximesh_fw_esp32s3::{oxi_backup, state, storage};
    use oximesh_node::faults::{self, Health, Subsystem};
    use oximesh_node::oxi_backup::Parts;

    // One copy of the settings: defaults, overwritten in place by the files.
    // Filled in place: building and returning them cost 18 KB of stack.
    let mut loaded = oximesh_node::Loaded::default();
    storage::fill_defaults(&mut loaded);
    let flash = esp_storage::FlashStorage::new(flash);
    let erase_first = storage::take_format_request();
    let restore_requested = oxi_backup::take_restore_request();
    let load = storage::Storage::load(flash, &mut loaded, erase_first);
    // After `load`: it records the flash size the backup's reads need.
    if oxi_backup::locate() {
        oximesh_node::oxi_backup::install(&oxi_backup::HOOKS);
    }
    let mut running_from_backup = false;
    let storage = match load {
        Ok(storage) => {
            let parts = if restore_requested {
                Parts::ALL
            } else {
                storage.broken_parts()
            };
            let damaged = storage.damaged_parts();
            let restored = if parts.any() {
                backup_parts_onto(&mut loaded, parts)
            } else {
                None
            };
            Some((storage, parts, damaged, restored))
        }
        Err(error) => {
            // RAM settings and no storage task: nothing is written over
            // what is in flash, and Wi-Fi/BLE/USB still come up. The
            // identity comes from the Oxi Backup when there is one.
            esp_println::println!("storage: load failed: {error:?}");
            storage::reset_loaded(&mut loaded);
            match backup_parts_onto(&mut loaded, Parts::ALL) {
                Some(sequence) => {
                    running_from_backup = true;
                    faults::report(
                        Subsystem::Storage,
                        Health::Failed,
                        format_args!("{error:?}; running from Oxi Backup #{sequence}"),
                    )
                }
                None => faults::report(
                    Subsystem::Storage,
                    Health::Failed,
                    format_args!("{error:?}; no backup, RAM defaults, flash untouched"),
                ),
            }
            state::set_storage_unreadable(storage::format_on_next_boot);
            None
        }
    };
    // The key first, at this depth: under `init`'s frames the derivation was
    // the deepest point of boot (2026-12-03).
    let identity = state::identity_for(&loaded.config);
    state::init_with_identity(&loaded, identity);
    let Some((mut storage, parts, damaged, restored)) = storage else {
        if running_from_backup {
            oxi_backup::apply_extras();
        }
        return loaded.config_invalid;
    };
    storage.load_nodes();
    oximesh_fw_esp32s3::ota::STORAGE_MOUNTED.store(true, core::sync::atomic::Ordering::Relaxed);
    apply_saved_files(&storage);
    if let Some(sequence) = restored {
        // FREEZE (any flag, in the stored vault or the backup's): the
        // restore stays in RAM and nothing is written, ever.
        let frozen_stored = state::freeze_flags() != 0;
        oxi_backup::apply_extras();
        if frozen_stored || state::freeze_flags() != 0 {
            faults::report(
                Subsystem::Storage,
                Health::Degraded,
                format_args!("Oxi Backup #{sequence} in RAM only (FREEZE); flash unchanged"),
            );
        } else {
            // The vaults are only ever saved by /nexus SAVE: the backup's
            // stay in RAM until then.
            request_parts_saved(parts);
            #[cfg(feature = "ble")]
            state::request_save(state::SaveRequest::BleBonds);
            if restore_requested {
                oximesh_fw_esp32s3::logln!("storage: Oxi Backup #{sequence} restored on request");
            }
        }
    } else if restore_requested {
        faults::report(
            Subsystem::Boot,
            Health::Degraded,
            format_args!("restore asked, but no valid Oxi Backup"),
        );
    }
    if !restore_requested {
        report_storage_repair(damaged, restored);
    }
    spawner.spawn(oximesh_fw_esp32s3::storage_task::run(storage).expect("storage task"));
    loaded.config_invalid
}

/// The backup's sections for `parts` over what was loaded; its sequence
/// when there is a valid backup. Out of line: the settings live on this
/// frame only. Only the settings are read: a whole `Backup` (bonds and
/// vaults too) made this the deepest point of boot (16 KB, 2026-12-08).
#[cfg(feature = "storage")]
#[inline(never)]
fn backup_parts_onto(
    loaded: &mut oximesh_node::Loaded,
    parts: oximesh_node::oxi_backup::Parts,
) -> Option<u32> {
    match oximesh_fw_esp32s3::oxi_backup::read_settings() {
        Ok(settings) => {
            oximesh_node::oxi_backup::apply_parts(&settings, loaded, parts);
            Some(settings.sequence)
        }
        Err(error) => {
            oximesh_fw_esp32s3::logln!("backup: none usable ({error:?})");
            None
        }
    }
}

/// Writes the settings files in `parts` (over broken ones too).
#[cfg(feature = "storage")]
fn request_parts_saved(parts: oximesh_node::oxi_backup::Parts) {
    use oximesh_fw_esp32s3::state::{request_save, SaveRequest};
    for (asked, request) in [
        (parts.config, SaveRequest::Config),
        (parts.channels, SaveRequest::Channels),
        (parts.device, SaveRequest::Device),
    ] {
        if asked {
            request_save(request);
        }
    }
}

/// The Storage fault for broken settings files, or the note that the
/// backup filled in missing ones.
#[cfg(feature = "storage")]
#[inline(never)]
fn report_storage_repair(damaged: oximesh_node::oxi_backup::Parts, restored: Option<u32>) {
    use core::fmt::Write as _;
    let mut note = heapless::String::<64>::new();
    if damaged.any() {
        for (broken, name) in [
            (damaged.config, "config "),
            (damaged.channels, "channels "),
            (damaged.device, "device "),
        ] {
            if broken {
                let _ = note.push_str(name);
            }
        }
        let _ = match restored {
            Some(sequence) => write!(note, "broken; backup #{sequence}"),
            None => write!(note, "broken; defaults in RAM, file kept"),
        };
    } else if let Some(sequence) = restored {
        let _ = write!(note, "settings restored from Oxi Backup #{sequence}");
    } else {
        return;
    }
    oximesh_node::faults::report(
        oximesh_node::faults::Subsystem::Storage,
        oximesh_node::faults::Health::Degraded,
        format_args!("{}", note.as_str()),
    );
}

fn log_heap() {
    let (used, size) = oximesh_fw_esp32s3::heap::internal();
    esp_println::println!(
        "heap: used {} of {} bytes ({} free)",
        used,
        size,
        size.saturating_sub(used)
    );
}

/// Brings up the board's PSRAM, tuned for the image's flash clock, checks
/// it with a write/read pattern and records it. Plain data is placed there
/// explicitly (atomics do not work on ESP32-S3 PSRAM, esp-alloc's warning);
/// the rest of the heap's PSRAM use is a spill region after internal RAM
/// (`oximesh_fw_esp32s3::heap`).
#[cfg(oximesh_psram)]
fn bring_up_psram(peripheral: esp_hal::peripherals::PSRAM<'static>) {
    use esp_hal::psram::{FlashFreq, Psram, PsramConfig, PsramMode};
    let config = PsramConfig {
        mode: if board::PSRAM_OCTAL {
            PsramMode::OctalSpi
        } else {
            PsramMode::QuadSpi
        },
        flash_frequency: match board::FLASH_FREQ_MHZ {
            20 => FlashFreq::FlashFreq20m,
            40 => FlashFreq::FlashFreq40m,
            _ => FlashFreq::FlashFreq80m,
        },
        ..PsramConfig::default()
    };
    static PSRAM: static_cell::StaticCell<Psram> = static_cell::StaticCell::new();
    let psram = PSRAM.init(Psram::new(peripheral, config));
    let (start, size) = psram.raw_parts();
    if size == 0 {
        oximesh_fw_esp32s3::state::log(format_args!("psram: none found"));
        return;
    }
    // A pattern across the first and last 4 KiB proves reads and writes.
    let words = size / 4;
    // SAFETY: PSRAM was just mapped at `start` for `size` bytes and nothing uses it
    // yet; the test touches only words inside it.
    let ok = unsafe {
        let base = start as *mut u32;
        let spots = (0..1024).chain(words - 1024..words);
        for index in spots.clone() {
            base.add(index).write_volatile(0xA5A5_0000 ^ index as u32);
        }
        spots
            .into_iter()
            .all(|index| base.add(index).read_volatile() == 0xA5A5_0000 ^ index as u32)
    };
    oximesh_fw_esp32s3::state::log(format_args!(
        "psram: {} KiB at 0x{:08X}, self-test {}",
        size / 1024,
        start as usize,
        if ok { "ok" } else { "FAILED" }
    ));
    if ok {
        oximesh_fw_esp32s3::state::set_psram(start as usize, size);
        // The larger node buffers too (`psram-buffers` boards; Jenny,
        // 2026-12-07): every byte out of `.bss` is main stack.
        oximesh_fw_esp32s3::state::place_psram_buffers();
        // The satellite NodeDBs in PSRAM (C++ MEM_CLASS_LARGE: 250 each);
        // without PSRAM they stay off.
        if !oximesh_fw_esp32s3::state::move_satellites_to_psram(
            board::SATELLITE_POSITIONS,
            board::SATELLITE_TELEMETRY,
            board::SATELLITE_ENVIRONMENT,
        ) {
            oximesh_fw_esp32s3::state::log(format_args!("psram: no room for the satellites"));
        }
        if board::PSRAM_NODES > 0 {
            match oximesh_fw_esp32s3::state::move_nodes_to_psram(board::PSRAM_NODES) {
                Some(peers) => oximesh_fw_esp32s3::state::log(format_args!(
                    "psram: node table, {} peers",
                    peers
                )),
                None => oximesh_fw_esp32s3::state::log(format_args!(
                    "psram: no room for the node table"
                )),
            }
        }
        // Last, so the explicit placements above keep their room: what the
        // internal heap cannot give (a fragmented heap during a LittleFS
        // save, Cherubi 2026-12-09) comes from here instead of panicking.
        let spill = oximesh_fw_esp32s3::heap::add_psram_spill();
        oximesh_fw_esp32s3::state::log(format_args!(
            "psram: heap spill region {} KiB",
            spill / 1024
        ));
    }
}

/// The SX1262 settings from the board manifest.
#[cfg(not(oximesh_radio = "lr2021"))]
fn sx1262_config() -> Config<Sx1262> {
    oximesh_radio_sx126x::lora_support::sx1262_config(
        board::RADIO_TCXO_MV,
        board::RADIO_DCDC,
        board::RADIO_RX_BOOST,
    )
}

/// The saved vaults and BLE bonds into the state, each read into a fixed
/// buffer on this frame (no heap); out of line so the buffers are gone once
/// boot moves on.
#[cfg(feature = "storage")]
#[inline(never)]
fn apply_saved_files(storage: &oximesh_fw_esp32s3::storage::Storage) {
    let mut vault = [0u8; oximesh_store::nexus_vault::FILE_LEN];
    oximesh_fw_esp32s3::state::apply_nexus_vault_file(storage.load_nexus_vault(&mut vault));
    let mut oxi = [0u8; oximesh_store::oxi_vault::LEN];
    oximesh_fw_esp32s3::state::apply_oxi_vault_file(storage.load_oxi_vault(&mut oxi));
    #[cfg(feature = "ble")]
    {
        let mut bonds = [0u8; 512];
        oximesh_fw_esp32s3::state::set_ble_bonds(storage.load_ble_bonds(&mut bonds));
    }
}

/// Reports the radio failed and waits forever, leaving every other task
/// running.
async fn radio_down(note: core::fmt::Arguments<'_>) -> ! {
    oximesh_node::faults::report(
        oximesh_node::faults::Subsystem::Radio,
        oximesh_node::faults::Health::Failed,
        note,
    );
    oximesh_fw_esp32s3::stack_boot_done();
    loop {
        embassy_time::Timer::after(embassy_time::Duration::from_secs(3600)).await;
    }
}
