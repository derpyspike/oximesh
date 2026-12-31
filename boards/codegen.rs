// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Board code generation, shared by the firmware build scripts.
//!
//! `boards/<family>/<name>/board.toml` is the single source for a board's
//! pins and wiring. From it the firmware's `build.rs` writes:
//!
//! - `board.rs`: the board name, the radio settings and the `board_pin!`
//!   macro, which turns a pin's manifest key into the HAL field
//!   (`board_pin!(p, radio_cs)` is `p.P1_14` on the Wio, `p.GPIO8` on the
//!   V3);
//! - `board_pins.rs`: every pin the manifest assigns, which Nexus `GPIO`
//!   refuses to touch;
//! - cfgs: `oximesh_pin = "<key>"` for every pin the board has, and
//!   `oximesh_display` / `oximesh_radio` / `oximesh_frontend` naming its
//!   display, radio and RF front end, so
//!   optional parts are compiled only on boards that wire them.
//!
//! Included by `crates/oximesh-fw-*/build.rs` with `#[path]`.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use toml::{Table, Value};

/// The chip family folder under `boards/`.
#[derive(Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // each build script uses one family
pub enum Family {
    /// `boards/esp`: GPIO numbers, HAL fields `GPIO<n>`.
    Esp,
    /// `boards/nrf`: `P<port>_<pin>` names, HAL fields of the same name.
    Nrf,
}

impl Family {
    fn folder(self) -> &'static str {
        match self {
            Family::Esp => "esp",
            Family::Nrf => "nrf",
        }
    }
}

/// `[radio]` keys that are settings, not pins.
const RADIO_SETTINGS: [&str; 13] = [
    "kind",
    "rf_switch",
    "irq_dio",
    "lr2021_rf_switch",
    "lr2021_pa_table",
    "lr2021_gpio_high",
    "dio2_rf_switch",
    "tcxo_voltage_mv",
    "tcxo_optional",
    "dcdc",
    "rx_boost",
    "tx_gain",
    "max_power",
];

/// One assigned pin: its manifest key and the HAL field. `number` is `None`
/// for a line behind an I/O expander, which has no HAL field and no GPIO
/// number; the firmware builds its own driver around its cfg.
struct Pin {
    key: String,
    field: String,
    number: Option<u8>,
}

/// Declares the board cfgs (`oximesh_pin`, `oximesh_display`,
/// `oximesh_radio`) with every value any board of the family uses, so a
/// misspelt pin key in the firmware is a warning rather than dead code. Call
/// it on every build, host builds included.
pub fn declare_cfgs(boards_dir: &Path, family: Family) {
    let family_dir = boards_dir.join(family.folder());
    let mut keys = BTreeSet::new();
    // Every panel the drivers know, so a firmware may name one before a
    // board of its family uses it.
    let mut displays: BTreeSet<String> = ["ssd1306", "sh1106", "sh1107", "epd290"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut radios = BTreeSet::new();
    let mut frontends = BTreeSet::new();
    let mut consoles = BTreeSet::new();
    for path in manifests(&family_dir) {
        println!("cargo:rerun-if-changed={}", path.display());
        let manifest = read(&path);
        keys.extend(
            pins_of(&manifest, family, &path)
                .into_iter()
                .map(|pin| pin.key),
        );
        if let Some(display) = manifest.get("display").and_then(Value::as_str) {
            displays.insert(display.to_owned());
        }
        if let Some(kind) = manifest
            .get("radio")
            .and_then(Value::as_table)
            .and_then(|radio| radio.get("kind"))
            .and_then(Value::as_str)
        {
            radios.insert(kind.to_owned());
        }
        if let Some(kind) = frontend_of(&manifest) {
            frontends.insert(kind.to_owned());
        }
        if let Some(console) = manifest.get("console").and_then(Value::as_str) {
            consoles.insert(console.to_owned());
        }
    }
    let values = |set: &BTreeSet<String>| {
        set.iter()
            .map(|value| format!("{value:?}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    println!(
        "cargo:rustc-check-cfg=cfg(oximesh_pin, values({}))",
        values(&keys)
    );
    println!(
        "cargo:rustc-check-cfg=cfg(oximesh_display, values({}))",
        values(&displays)
    );
    println!(
        "cargo:rustc-check-cfg=cfg(oximesh_radio, values({}))",
        values(&radios)
    );
    println!(
        "cargo:rustc-check-cfg=cfg(oximesh_frontend, values({}))",
        values(&frontends)
    );
    // `console = "usb"`: the phone API on native USB rather than a UART.
    consoles.insert("usb".to_owned());
    println!(
        "cargo:rustc-check-cfg=cfg(oximesh_console, values({}))",
        values(&consoles)
    );
    // `psram = true`: the board has external PSRAM to bring up.
    println!("cargo:rustc-check-cfg=cfg(oximesh_psram)");
}

/// Generates everything for `board` and emits its cfgs.
pub fn generate(boards_dir: &Path, family: Family, board: &str, out: &Path) {
    let family_dir = boards_dir.join(family.folder());
    let manifest_path = family_dir.join(board).join("board.toml");
    println!("cargo:rerun-if-changed={}", manifest_path.display());
    let manifest = read(&manifest_path);

    let pins = pins_of(&manifest, family, &manifest_path);
    let radio = manifest.get("radio").and_then(Value::as_table);
    let setting = |key: &str| radio.and_then(|radio| radio.get(key));
    let flag = |key: &str| setting(key).and_then(Value::as_bool).unwrap_or(false);

    for pin in &pins {
        println!("cargo:rustc-cfg=oximesh_pin=\"{}\"", pin.key);
    }
    if let Some(display) = manifest.get("display").and_then(Value::as_str) {
        println!("cargo:rustc-cfg=oximesh_display=\"{display}\"");
    }
    if let Some(kind) = setting("kind").and_then(Value::as_str) {
        println!("cargo:rustc-cfg=oximesh_radio=\"{kind}\"");
    }
    if let Some(kind) = frontend_of(&manifest) {
        println!("cargo:rustc-cfg=oximesh_frontend=\"{kind}\"");
    }
    if let Some(console) = manifest.get("console").and_then(Value::as_str) {
        println!("cargo:rustc-cfg=oximesh_console=\"{console}\"");
    }
    if manifest.get("psram").and_then(Value::as_bool) == Some(true) {
        println!("cargo:rustc-cfg=oximesh_psram");
    }

    let text = |key: &str| {
        manifest
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("{}: missing {key}", manifest_path.display()))
    };
    // The display's I2C address: the [[i2c.devices]] entry of its kind.
    let display_address = manifest
        .get("display")
        .and_then(Value::as_str)
        .and_then(|kind| {
            manifest.get("i2c")?.as_array()?.iter().find_map(|bus| {
                bus.get("devices")?.as_array()?.iter().find_map(|device| {
                    (device.get("kind")?.as_str()? == kind)
                        .then(|| device.get("address")?.as_integer())
                        .flatten()
                })
            })
        })
        .unwrap_or(0);
    let has_screen = manifest
        .get("display")
        .and_then(Value::as_str)
        .is_some_and(|display| !display.is_empty());
    // C++ digital pin numbers for Nexus GPIO, when the variant has a map.
    let digital_map = manifest
        .get("gpio")
        .and_then(Value::as_table)
        .and_then(|gpio| gpio.get("digital_map"))
        .and_then(Value::as_array)
        .map(|map| {
            let numbers: Vec<String> = map
                .iter()
                .map(|value| {
                    value
                        .as_integer()
                        .expect("digital_map holds numbers")
                        .to_string()
                })
                .collect();
            format!("Some(&[{}])", numbers.join(", "))
        })
        .unwrap_or_else(|| "None".to_owned());

    let mut code = format!(
        "// Generated by boards/codegen.rs from boards/{}/{board}/board.toml.\n\n\
         /// The Meshtastic hardware model.\n\
         #[allow(dead_code)]\n\
         pub const HW_MODEL: oximesh_proto::meshtastic::HardwareModel =\n    \
         oximesh_proto::meshtastic::HardwareModel::{};\n\
         /// The C++ PlatformIO env, as `HW` and `COMPILATION` print it.\n\
         #[allow(dead_code)]\n\
         pub const CPP_ENV: &str = {:?};\n\
         /// The board has a screen (C++ `hasScreen`: a random BLE PIN by default).\n\
         #[allow(dead_code)]\n\
         pub const HAS_SCREEN: bool = {has_screen};\n\
         /// The display's I2C address (0 without an I2C display).\n\
         #[allow(dead_code)]\n\
         pub const DISPLAY_I2C_ADDRESS: u8 = 0x{display_address:02X};\n\
         /// C++ digital pin -> port * 32 + pin, for Nexus `GPIO`.\n\
         #[allow(dead_code)]\n\
         pub const DIGITAL_PINS: Option<&[u8]> = {digital_map};\n\
         /// The board's stable name.\n\
         #[allow(dead_code)]\n\
         pub const BOARD_NAME: &str = {board:?};\n\
         /// Radio TCXO supply in millivolts; 0 when the radio uses a crystal.\n\
         #[allow(dead_code)]\n\
         pub const RADIO_TCXO_MV: u16 = {};\n\
         /// The radio may have a crystal instead of the TCXO (SX126x).\n\
         #[allow(dead_code)]\n\
         pub const RADIO_TCXO_OPTIONAL: bool = {};\n\
         /// The radio drives its RF switch from DIO2.\n\
         #[allow(dead_code)]\n\
         pub const RADIO_DIO2_RF_SWITCH: bool = {};\n\
         /// The radio uses its DC-DC regulator.\n\
         #[allow(dead_code)]\n\
         pub const RADIO_DCDC: bool = {};\n\
         /// The radio boosts RX gain.\n\
         #[allow(dead_code)]\n\
         pub const RADIO_RX_BOOST: bool = {};\n\n",
        family.folder(),
        text("hw_model"),
        text("cpp_env"),
        setting("tcxo_voltage_mv")
            .and_then(Value::as_integer)
            .unwrap_or(0),
        flag("tcxo_optional"),
        flag("dio2_rf_switch"),
        flag("dcdc"),
        flag("rx_boost"),
    );
    // C++ TX_GAIN_LORA (one value, or a curve per SX1262 level from 0 dBm)
    // and SX126X_MAX_POWER (the chip's ceiling).
    let tx_gain: Vec<String> = setting("tx_gain")
        .and_then(Value::as_array)
        .map(|gain| {
            gain.iter()
                .map(|step| {
                    let step = step.as_integer().expect("tx_gain holds dB values");
                    assert!(
                        (0..=60).contains(&step),
                        "tx_gain step {step} dB is out of range"
                    );
                    step.to_string()
                })
                .collect()
        })
        .unwrap_or_default();
    let max_power = setting("max_power")
        .and_then(Value::as_integer)
        .unwrap_or(22);
    // The chip name Nexus `HW` shows (C++ prints the radio it found).
    let radio_chip = match setting("kind").and_then(Value::as_str).unwrap_or("sx1262") {
        "lr1110" => "LR1110",
        "lr2021" => "LR2021",
        "auto" => "auto-detect",
        _ => "SX1262",
    };
    code.push_str(&format!(
        "/// The radio chip's name for Nexus `HW`.\n\
         #[allow(dead_code)]\n\
         pub const RADIO_CHIP: &str = {radio_chip:?};\n\n"
    ));
    code.push_str(&format!(
        "/// PA gain in dB: one value, or one per SX1262 output level from 0 dBm\n\
         /// (C++ `TX_GAIN_LORA`). Empty: no PA.\n\
         #[allow(dead_code)]\n\
         pub const RADIO_TX_GAIN: &[u8] = &[{}];\n\
         /// The SX1262's output ceiling in dBm (C++ `SX126X_MAX_POWER`).\n\
         #[allow(dead_code)]\n\
         pub const RADIO_MAX_POWER: i8 = {max_power};\n\n",
        tx_gain.join(", ")
    ));
    // The flash clock the image runs at (`flash_freq`, 80 MHz by default):
    // PSRAM bring-up retunes the SPI timing for it.
    let flash_mhz: u32 = manifest
        .get("flash_freq")
        .and_then(Value::as_str)
        .and_then(|freq| freq.trim_end_matches("mhz").parse().ok())
        .unwrap_or(80);
    code.push_str(&format!(
        "/// The flash clock in MHz (manifest `flash_freq`).\n\
         #[allow(dead_code)]\n\
         pub const FLASH_FREQ_MHZ: u32 = {flash_mhz};\n\n"
    ));
    let flag = |key: &str| manifest.get(key).and_then(Value::as_bool).unwrap_or(false);
    let battery_multiplier = manifest
        .get("battery_multiplier")
        .and_then(|value| value.as_float().or(value.as_integer().map(|v| v as f64)))
        .unwrap_or(2.0);
    code.push_str(&format!(
        "/// The status LED lights on a low level (C++ `LED_STATE_ON 0`).\n\
         #[allow(dead_code)]\n\
         pub const LED_ACTIVE_LOW: bool = {};\n\n\
         /// The second status LED (`led_power_2`) lights on a low level.\n\
         #[allow(dead_code)]\n\
         pub const LED_POWER_2_ACTIVE_LOW: bool = {};\n\n\
         /// Battery divider (C++ `ADC_MULTIPLIER`), in thousandths.\n\
         #[allow(dead_code)]\n\
         pub const BATTERY_MULTIPLIER_MILLI: u32 = {};\n\n\
         /// Battery divider (C++ `ADC_MULTIPLIER`).\n\
         #[allow(dead_code)]\n\
         pub const BATTERY_MULTIPLIER: f32 = {:?};\n\n\
         /// The battery divider is switched on by a low level (C++\n\
         /// `ADC_CTRL_ENABLED LOW`).\n\
         #[allow(dead_code)]\n\
         pub const BATTERY_CTRL_ACTIVE_LOW: bool = {};\n\n\
         /// The GPS power enable is active low (C++ `GPS_EN_ACTIVE LOW`).\n\
         #[allow(dead_code)]\n\
         pub const GPS_ENABLE_ACTIVE_LOW: bool = {};\n\n\
         /// The GPS reset is asserted low (C++ `GPS_RESET_MODE LOW`).\n\
         #[allow(dead_code)]\n\
         pub const GPS_RESET_ACTIVE_LOW: bool = {};\n\n\
         /// The user button reads high when pressed, with a pull-down (C++\n\
         /// `BUTTON_ACTIVE_LOW false`).\n\
         #[allow(dead_code)]\n\
         pub const BUTTON_ACTIVE_HIGH: bool = {};\n\n\
         /// A serial GPS is fitted (C++ `HAS_GPS` with `GPS_RX_PIN`): the\n\
         /// default `gps_mode` is ENABLED, else NOT_PRESENT.\n\
         #[allow(dead_code)]\n\
         pub const HAS_GPS: bool = {};\n\n",
        flag("led_active_low"),
        flag("led_power_2_active_low"),
        (battery_multiplier * 1000.0).round() as u32,
        battery_multiplier,
        flag("battery_ctrl_active_low"),
        flag("gps_enable_active_low"),
        flag("gps_reset_active_low"),
        flag("button_active_high"),
        flag("gps")
            && manifest
                .get("pins")
                .and_then(Value::as_table)
                .is_some_and(|pins| pins.contains_key("gps_rx")),
    ));
    let octal = manifest.get("psram_mode").and_then(Value::as_str) == Some("octal");
    code.push_str(&format!(
        "/// The PSRAM is octal (OPI), not quad.\n\
         #[allow(dead_code)]\n\
         pub const PSRAM_OCTAL: bool = {octal};\n\n"
    ));
    let psram_nodes = manifest
        .get("psram_nodes")
        .and_then(Value::as_integer)
        .unwrap_or(0);
    code.push_str(&format!(
        "/// Nodes the table holds in PSRAM (C++ `MAX_NUM_NODES`); 0: none.\n\
         #[allow(dead_code)]\n\
         pub const PSRAM_NODES: usize = {psram_nodes};\n\n"
    ));
    // The satellite NodeDBs (C++ `MAX_SATELLITE_NODES` and
    // `MESHTASTIC_EXCLUDE_*DB` for the board's env): required, so every board
    // states them; 0 keeps a list off.
    let satellites = manifest
        .get("satellites")
        .and_then(Value::as_table)
        .unwrap_or_else(|| panic!("{board}: board.toml needs a [satellites] table"));
    let cap = |key: &str| {
        satellites
            .get(key)
            .and_then(Value::as_integer)
            .unwrap_or_else(|| panic!("{board}: [satellites] needs `{key}`"))
    };
    code.push_str(&format!(
        "/// Positions kept (C++ `MAX_SATELLITE_NODES`); 0: off (`EXCLUDE_POSITIONDB`).\n\
         #[allow(dead_code)]\n\
         pub const SATELLITE_POSITIONS: usize = {};\n\n\
         /// Device metrics kept; 0: off (`EXCLUDE_TELEMETRYDB`).\n\
         #[allow(dead_code)]\n\
         pub const SATELLITE_TELEMETRY: usize = {};\n\n\
         /// Environment metrics kept; 0: off (`EXCLUDE_ENVIRONMENTDB`).\n\
         #[allow(dead_code)]\n\
         pub const SATELLITE_ENVIRONMENT: usize = {};\n\n",
        cap("positions"),
        cap("telemetry"),
        cap("environment"),
    ));
    // The LR11x0 DIO RF-switch table (C++ rfswitch.h): enable, standby, rx,
    // tx_lp, tx_hp, tx_hf, gnss, wifi; bit 0 is DIO5.
    let rf_switch = setting("rf_switch").and_then(Value::as_table).map(|table| {
        let byte = |key: &str| {
            table
                .get(key)
                .and_then(Value::as_integer)
                .map_or(0, |value| value as u8)
        };
        format!(
            "Some([{}])",
            ["enable", "standby", "rx", "tx_lp", "tx_hp", "tx_hf", "gnss", "wifi"]
                .map(byte)
                .map(|value| format!("0x{value:02X}"))
                .join(", ")
        )
    });
    let gps_baud = manifest
        .get("gps_baud")
        .and_then(Value::as_integer)
        .unwrap_or(9600);
    code.push_str(&format!(
        "/// LR11x0 DIO RF switch: enable, standby, rx, tx_lp, tx_hp, tx_hf,\n\
         /// gnss, wifi (bit 0 = DIO5).\n\
         #[allow(dead_code)]\n\
         pub const RADIO_RF_SWITCH: Option<[u8; 8]> = {};\n\n\
         /// LR2021 DIO wired to the host IRQ pin (C++ `IRQ_DIO_NUM`); 0: the\n\
         /// driver's default.\n\
         #[allow(dead_code)]\n\
         pub const RADIO_IRQ_DIO: u8 = {};\n\n\
         /// GPS UART baud rate (C++ `GPS_BAUDRATE`).\n\
         #[allow(dead_code)]\n\
         pub const GPS_BAUD: u32 = {gps_baud};\n\n",
        rf_switch.unwrap_or_else(|| "None".to_owned()),
        setting("irq_dio").and_then(Value::as_integer).unwrap_or(0),
    ));
    // The LR2021 DIO RF switch: per DIO, the modes it is high in.
    let lr2021_switch: Vec<String> = setting("lr2021_rf_switch")
        .and_then(Value::as_table)
        .into_iter()
        .flatten()
        .map(|(key, modes)| {
            let dio: u8 = key
                .strip_prefix("dio")
                .and_then(|number| number.parse().ok())
                .unwrap_or_else(|| panic!("lr2021_rf_switch: {key} is not dio<N>"));
            let bits: u8 = modes
                .as_array()
                .into_iter()
                .flatten()
                .map(|mode| match mode.as_str() {
                    Some("standby") => 1,
                    Some("rx") => 2,
                    Some("tx") => 4,
                    Some("rx_hf") => 8,
                    Some("tx_hf") => 16,
                    other => panic!("lr2021_rf_switch: unknown mode {other:?}"),
                })
                .sum();
            format!(
                "oximesh_radio_sx126x::lora_support::RfSwitchDio {{ dio: {dio}, modes: {bits} }}"
            )
        })
        .collect();
    code.push_str(&format!(
        "/// LR2021 DIO RF switch (C++ `rfswitch.h`).\n\
         #[allow(dead_code)]\n\
         pub const RADIO_LR2021_RF_SWITCH: &[oximesh_radio_sx126x::lora_support::RfSwitchDio] = \
         &[{}];\n\n\
         /// The LR2021 uses the datasheet LF PA table (C++ `LR2021_CUSTOM_PA_TABLE`).\n\
         #[allow(dead_code)]\n\
         pub const RADIO_LR2021_PA_DATASHEET: bool = {};\n\n\
         /// LR2021 DIOs held high as GPIO (C++ `LR2021_DIO7_PAEN_ALWAYS_HIGH`).\n\
         #[allow(dead_code)]\n\
         pub const RADIO_LR2021_GPIO_HIGH: &[u8] = &[{}];\n\n",
        lr2021_switch.join(", "),
        setting("lr2021_pa_table").and_then(Value::as_str) == Some("datasheet-915"),
        setting("lr2021_gpio_high")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|dio| dio
                .as_integer()
                .unwrap_or_else(|| panic!("lr2021_gpio_high: {dio} is not a DIO number"))
                .to_string())
            .collect::<Vec<_>>()
            .join(", "),
    ));
    // Drives the [hold] lines and keeps them for good.
    let (output, high, low, drive) = match family {
        Family::Nrf => (
            "embassy_nrf::gpio::Output",
            "embassy_nrf::gpio::Level::High",
            "embassy_nrf::gpio::Level::Low",
            "embassy_nrf::gpio::OutputDrive::Standard",
        ),
        Family::Esp => (
            "esp_hal::gpio::Output",
            "esp_hal::gpio::Level::High",
            "esp_hal::gpio::Level::Low",
            "esp_hal::gpio::OutputConfig::default()",
        ),
    };
    code.push_str(
        "/// Drives the manifest's `[hold]` lines and keeps them (forgotten, so\n\
         /// never dropped back to inputs).\n\
         #[allow(unused_macros)]\n\
         macro_rules! hold_pins {\n    ($p:ident) => {{\n",
    );
    for pin in pins.iter().filter(|pin| pin.key.starts_with("hold_")) {
        let level = if pin.key.starts_with("hold_high") {
            high
        } else {
            low
        };
        code.push_str(&format!(
            "        core::mem::forget({output}::new($p.{}, {level}, {drive}));\n",
            pin.field
        ));
    }
    code.push_str("    }};\n}\n\n");
    code.push_str(
        "/// A pin by its manifest key: `board_pin!(p, radio_cs)`.\n\
         #[allow(unused_macros)]\n\
         macro_rules! board_pin {\n",
    );
    for pin in &pins {
        // Expander lines have no HAL field: the firmware drives them
        // itself, through its own cfg.
        if pin.number.is_none() {
            continue;
        }
        code.push_str(&format!(
            "    ($p:ident, {}) => {{ $p.{} }};\n",
            pin.key, pin.field
        ));
    }
    code.push_str("}\n");
    // Pin numbers the sleep code needs without owning the pin: the radio
    // chip select it holds high, the button that wakes deep sleep.
    for key in ["radio_cs", "button"] {
        let number = pins
            .iter()
            .find(|pin| pin.key == key)
            .and_then(|pin| pin.number);
        code.push_str(&format!(
            "\n/// GPIO number of the manifest's `{key}`, if it has one.\n\
             #[allow(dead_code)]\n\
             pub const PIN_{}: Option<u8> = {number:?};\n",
            key.to_uppercase()
        ));
    }
    fs::write(out.join("board.rs"), code).expect("write board.rs");

    let mut numbers: Vec<u8> = pins.iter().filter_map(|pin| pin.number).collect();
    // Octal PSRAM also takes GPIO 33-37 on the ESP32-S3 (review H-25):
    // driving one from Nexus GPIO would break the PSRAM the node table
    // lives in.
    if manifest.get("psram_mode").and_then(Value::as_str) == Some("octal") {
        numbers.extend(33..=37);
    }
    numbers.sort_unstable();
    numbers.dedup();
    fs::write(
        out.join("board_pins.rs"),
        format!(
            "/// Pins the board manifest assigns.\npub const BOARD_PINS: &[u8] = &{numbers:?};\n"
        ),
    )
    .expect("write board_pins.rs");
}

fn read(path: &Path) -> Table {
    let text = fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("board manifest {}: {error}", path.display()));
    text.parse::<Table>()
        .unwrap_or_else(|error| panic!("board manifest {}: {error}", path.display()))
}

/// `[radio.frontend] kind`, when the board has an RF front end to drive.
fn frontend_of(manifest: &Table) -> Option<&str> {
    manifest
        .get("radio")?
        .get("frontend")?
        .get("kind")?
        .as_str()
}

/// `boards/<family>/*/board.toml`, sorted.
fn manifests(family_dir: &Path) -> Vec<PathBuf> {
    println!("cargo:rerun-if-changed={}", family_dir.display());
    let mut paths: Vec<PathBuf> = fs::read_dir(family_dir)
        .unwrap_or_else(|error| panic!("{}: {error}", family_dir.display()))
        .filter_map(|entry| entry.ok().map(|entry| entry.path().join("board.toml")))
        .filter(|path| path.is_file())
        .collect();
    paths.sort();
    paths
}

/// Every pin in `[radio]` (minus its settings), `[pins]` and each `[[i2c]]`
/// bus (`i2c_<name>_sda` / `_scl`).
fn pins_of(manifest: &Table, family: Family, path: &Path) -> Vec<Pin> {
    let mut pins = Vec::new();
    let mut add = |key: String, value: &Value| {
        let (key, field, number) = match (family, value) {
            (Family::Esp, Value::Integer(gpio)) => (key, format!("GPIO{gpio}"), Some(*gpio as u8)),
            (Family::Nrf, Value::String(name)) => {
                let (port, pin) = name
                    .strip_prefix('P')
                    .and_then(|rest| rest.split_once('_'))
                    .and_then(|(port, pin)| {
                        Some((port.parse::<u8>().ok()?, pin.parse::<u8>().ok()?))
                    })
                    .unwrap_or_else(|| {
                        panic!("{}: {key} = {name:?} is not P<port>_<pin>", path.display())
                    });
                (key, name.clone(), Some(port * 32 + pin))
            }
            // Expander lines have no HAL field. The cfg selects their driver.
            (Family::Esp, Value::String(name))
                if matches!(
                    (key.as_str(), name.as_str()),
                    ("radio_reset", "pca9535-p13") | ("battery_ctrl", "pca9535-p10")
                ) =>
            {
                (format!("{key}_{name}"), String::new(), None)
            }
            _ => panic!(
                "{}: {key} = {value} is not a pin for this family",
                path.display()
            ),
        };
        pins.push(Pin { key, field, number });
    };
    if let Some(radio) = manifest.get("radio").and_then(Value::as_table) {
        for (key, value) in radio {
            if key == "frontend" {
                // [radio.frontend]: its kind, then the pins that drive it.
                for (key, value) in value.as_table().into_iter().flatten() {
                    if key != "kind" {
                        add(format!("frontend_{key}"), value);
                    }
                }
            } else if !RADIO_SETTINGS.contains(&key.as_str()) {
                add(format!("radio_{key}"), value);
            }
        }
    }
    if let Some(table) = manifest.get("pins").and_then(Value::as_table) {
        for (key, value) in table {
            add(key.clone(), value);
        }
    }
    // [hold] high / low: lines driven from boot and kept (C++ initVariant).
    if let Some(hold) = manifest.get("hold").and_then(Value::as_table) {
        for level in ["high", "low"] {
            for (index, value) in hold
                .get(level)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .enumerate()
            {
                add(format!("hold_{level}_{index}"), value);
            }
        }
    }
    if let Some(buses) = manifest.get("i2c").and_then(Value::as_array) {
        for bus in buses.iter().filter_map(Value::as_table) {
            let name = bus.get("name").and_then(Value::as_str).unwrap_or("bus");
            for side in ["sda", "scl"] {
                if let Some(value) = bus.get(side) {
                    add(format!("i2c_{name}_{side}"), value);
                }
            }
        }
    }
    pins
}
