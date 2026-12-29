// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Board manifest loading and validation.
//!
//! Each `boards/<family>/<name>/board.toml` file is the equivalent of a PlatformIO `[env:...]`
//! section plus the parts of `variant.h` the firmware needs. `cargo xtask
//! boards` validates the whole set before a build or CI matrix uses it.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use serde::Deserialize;

/// A pin as written in a manifest.
///
/// ESP32-S3 boards use an integer GPIO number or, for radio reset, a supported
/// expander line. nRF52840 boards use a port name such as `P1_14`.
#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum PinRef {
    /// ESP32 GPIO number.
    Number(u8),
    /// nRF52 port/pin name or ESP32 radio reset expander line.
    Name(String),
}

impl PinRef {
    fn label(&self) -> String {
        match self {
            Self::Number(number) => number.to_string(),
            Self::Name(name) => name.clone(),
        }
    }

    fn is_empty(&self) -> bool {
        matches!(self, Self::Name(name) if name.trim().is_empty())
    }
}

/// A board manifest.
#[derive(Clone, Debug, Deserialize)]
pub struct BoardManifest {
    /// Stable board name, matching the file stem.
    pub name: String,
    /// Human-readable name.
    pub display_name: String,
    /// Other names for the board (a product name, say): accepted wherever
    /// a board name is, and release images are copied under each one, with
    /// the variant suffixes.
    #[serde(default)]
    pub aliases: Vec<String>,
    /// MCU family: `esp32s3` or `nrf52840`.
    pub mcu: String,
    /// Rust target triple.
    pub target: String,
    /// Firmware crate that owns this board.
    pub firmware_crate: String,
    /// Tool used by `xtask flash`.
    pub flash_tool: String,
    /// SPI flash size for ESP32 image generation.
    pub flash_size: Option<String>,
    /// ESP32 SPI flash mode written into the image (`qio` when absent).
    #[serde(default)]
    pub flash_mode: Option<String>,
    /// ESP32 SPI flash clock written into the image (`80mhz` when absent).
    #[serde(default)]
    pub flash_freq: Option<String>,
    /// BLE controller stack.
    pub ble: String,
    /// Display family, if any.
    pub display: Option<String>,
    /// Whether the display is optional and must be detected at runtime.
    #[serde(default)]
    pub display_detect: bool,
    /// Whether the board has a GNSS receiver.
    pub gps: bool,
    /// Whether the board has PSRAM.
    pub psram: bool,
    /// Whether the board has external QSPI/SPI flash.
    pub external_flash: bool,
    /// SoftDevice used by nRF52 boards.
    pub softdevice: Option<String>,
    /// Capability features passed to Cargo.
    #[serde(default)]
    pub features: Vec<String>,
    /// Radio pins and chip settings.
    pub radio: RadioManifest,
    /// Other board pins, keyed by role.
    #[serde(default)]
    pub pins: std::collections::BTreeMap<String, PinRef>,
    /// I2C buses and the devices attached to them.
    #[serde(default)]
    pub i2c: Vec<I2cBusManifest>,
    /// What release images are built for this board.
    #[serde(default)]
    pub release: ReleaseManifest,
}

/// A board's release images (`[release]`): the features of its main image
/// and its subvariants, as upstream Meshtastic's `-noscreen`-style envs.
/// `cargo xtask release` builds each one generic and with every defaults
/// file it is asked for (`-spain`).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseManifest {
    /// Leave the board out of releases.
    #[serde(default)]
    pub skip: bool,
    /// Features of the main image.
    #[serde(default)]
    pub features: Vec<String>,
    /// Subvariants (`[[release.variant]]`).
    #[serde(default, rename = "variant")]
    pub variants: Vec<ReleaseVariant>,
}

/// One subvariant: its name suffix and the features it adds.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseVariant {
    /// Appended to the image name (`oxicore` gives
    /// `oximesh-<board>-oxicore-…`).
    pub suffix: String,
    /// Features added to the main image's.
    #[serde(default)]
    pub features: Vec<String>,
    /// Features of the main image this one leaves out (to fit).
    #[serde(default)]
    pub without: Vec<String>,
}

/// One I2C bus in a board manifest.
#[derive(Clone, Debug, Deserialize)]
pub struct I2cBusManifest {
    /// Stable bus name used by driver setup.
    pub name: String,
    /// SDA pin.
    pub sda: PinRef,
    /// SCL pin.
    pub scl: PinRef,
    /// Bus clock in hertz.
    pub frequency_hz: u32,
    /// Devices on this bus.
    #[serde(default)]
    pub devices: Vec<I2cDeviceManifest>,
}

/// One I2C device in a board manifest.
#[derive(Clone, Debug, Deserialize)]
pub struct I2cDeviceManifest {
    /// Driver/device kind, for example `ssd1306`.
    pub kind: String,
    /// Human-readable label.
    pub name: Option<String>,
    /// 7-bit I2C address.
    pub address: u8,
}

/// Radio manifest.
#[derive(Clone, Debug, Deserialize)]
pub struct RadioManifest {
    /// Radio chip family.
    pub kind: String,
    /// SPI chip select.
    pub cs: PinRef,
    /// SPI clock.
    pub sck: PinRef,
    /// SPI MOSI.
    pub mosi: PinRef,
    /// SPI MISO.
    pub miso: PinRef,
    /// Radio reset.
    pub reset: PinRef,
    /// Radio BUSY.
    pub busy: PinRef,
    /// Radio DIO1 interrupt.
    pub dio1: PinRef,
    /// Whether DIO2 is wired as the RF switch (SX126x; LR11x0 boards use
    /// `rf_switch` instead).
    #[serde(default)]
    pub dio2_rf_switch: bool,
    /// TCXO control voltage in millivolts.
    pub tcxo_voltage_mv: u16,
    /// The module may have a crystal instead (C++ `TCXO_OPTIONAL`): found
    /// out at boot, SX126x only.
    #[serde(default)]
    pub tcxo_optional: bool,
    /// Whether the board uses the radio's DC-DC regulator.
    pub dcdc: bool,
    /// Whether to enable receive boost.
    pub rx_boost: bool,
    /// Optional RX-enable pin.
    pub rxen: Option<PinRef>,
    /// Optional TX-enable pin.
    pub txen: Option<PinRef>,
    /// Optional antenna-switch pin.
    pub ant_sw: Option<PinRef>,
    /// Optional front-end power-enable pin.
    pub power_en: Option<PinRef>,
    /// Optional external front end.
    pub frontend: Option<FrontendManifest>,
}

/// External RF front-end manifest.
#[derive(Clone, Debug, Deserialize)]
pub struct FrontendManifest {
    /// Front-end kind.
    pub kind: String,
    /// Front-end power-enable pin.
    pub pa_power: Option<PinRef>,
    /// Front-end chip enable.
    pub pa_enable: Option<PinRef>,
    // The GC1109/KCT8103L TX/RX select lines are driven by SX1262 DIO2. They
    // are deliberately not MCU outputs and so have no manifest pins.
}

/// Returns the workspace `boards/` directory.
pub fn boards_dir() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .map_or_else(|| PathBuf::from("boards"), |root| root.join("boards"))
}

/// Loads one board manifest by its stable name.
pub fn by_name(name: &str) -> Result<BoardManifest, String> {
    load_all()?
        .into_iter()
        .find(|board| board.name == name || board.aliases.iter().any(|alias| alias == name))
        .ok_or_else(|| format!("unknown board {name:?}; try `cargo xtask boards`"))
}

/// Board families: `boards/<family>/<name>/board.toml`, and the MCU each
/// family holds.
pub const FAMILIES: [(&str, &str); 2] = [("esp", "esp32s3"), ("nrf", "nrf52840")];

/// Loads and validates every board manifest.
pub fn load_all() -> Result<Vec<BoardManifest>, String> {
    let dir = boards_dir();
    let mut files = Vec::new();

    for (family, _) in FAMILIES {
        let family_dir = dir.join(family);
        let Ok(entries) = fs::read_dir(&family_dir) else {
            continue;
        };
        for entry in entries {
            let path = entry
                .map_err(|error| format!("{}: {error}", family_dir.display()))?
                .path()
                .join("board.toml");
            if path.is_file() {
                files.push(path);
            }
        }
    }

    files.sort();

    let mut boards = Vec::new();
    let mut names = BTreeSet::new();

    for path in files {
        let text =
            fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        let board: BoardManifest =
            toml::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))?;
        // The board's folder is its name; the folder above it, its family.
        let folder = |level: usize| {
            path.ancestors()
                .nth(level)
                .and_then(|dir| dir.file_name())
                .and_then(|name| name.to_str())
                .unwrap_or_default()
        };
        let stem = folder(1);
        let family = folder(2);
        if !FAMILIES
            .iter()
            .any(|(name, mcu)| *name == family && *mcu == board.mcu)
        {
            return Err(format!(
                "{}: mcu {:?} does not belong under boards/{family}/",
                path.display(),
                board.mcu
            ));
        }

        board
            .validate(stem)
            .map_err(|error| format!("{}: {error}", path.display()))?;

        // Names and aliases share one namespace: each resolves to one board.
        for name in core::iter::once(&board.name).chain(&board.aliases) {
            if !names.insert(name.clone()) {
                return Err(format!(
                    "{}: board name or alias {name:?} is taken",
                    path.display()
                ));
            }
        }

        boards.push(board);
    }

    Ok(boards)
}

impl BoardManifest {
    fn validate(&self, file_stem: &str) -> Result<(), String> {
        if self.name != file_stem {
            return Err(format!(
                "name {:?} does not match file stem {:?}",
                self.name, file_stem
            ));
        }
        for alias in &self.aliases {
            let valid = !alias.is_empty()
                && alias
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
            if !valid {
                return Err(format!(
                    "alias {alias:?}: lowercase letters, digits and '-' only"
                ));
            }
        }

        if self.display_name.trim().is_empty() {
            return Err("display_name is empty".to_owned());
        }

        // The Nexus TIER command exists on LR2021 radios only (C++ `#if
        // USE_LR2021`); a probing board may find one.
        let lr2021 = matches!(self.radio.kind.as_str(), "lr2021" | "auto");
        if lr2021 != self.features.iter().any(|feature| feature == "tier") {
            return Err(format!(
                "radio {:?}: the \"tier\" feature belongs exactly to lr2021 and auto radios",
                self.radio.kind
            ));
        }

        match self.mcu.as_str() {
            "esp32s3" => {
                if self.target != "xtensa-esp32s3-none-elf" {
                    return Err(format!("unexpected ESP32-S3 target {:?}", self.target));
                }
                if self.firmware_crate != "oximesh-fw-esp32s3" {
                    return Err(format!(
                        "ESP32-S3 board must use oximesh-fw-esp32s3, not {:?}",
                        self.firmware_crate
                    ));
                }
                if self.softdevice.is_some() {
                    return Err("ESP32-S3 board must not set softdevice".to_owned());
                }
                const FLASH_SIZES: &[&str] = &["4mb", "8mb", "16mb", "32mb"];
                match self.flash_size.as_deref() {
                    Some(size) if FLASH_SIZES.contains(&size) => {}
                    Some(size) => return Err(format!("unsupported flash_size {size:?}")),
                    None => return Err("ESP32-S3 board must set flash_size".to_owned()),
                }
            }
            "nrf52840" => {
                if self.target != "thumbv7em-none-eabihf" {
                    return Err(format!("unexpected nRF52840 target {:?}", self.target));
                }
                if self.firmware_crate != "oximesh-fw-nrf52" {
                    return Err(format!(
                        "nRF52840 board must use oximesh-fw-nrf52, not {:?}",
                        self.firmware_crate
                    ));
                }
                match self.softdevice.as_deref() {
                    Some("s140-v6" | "s140-v7") => {}
                    other => {
                        return Err(format!(
                            "nRF52840 board must set softdevice = \"s140-v6\" or \"s140-v7\", not {other:?}"
                        ))
                    }
                }
                if let Some(version) = self.ble.strip_prefix("softdevice-") {
                    if self.softdevice.as_deref() != Some(version) {
                        return Err(format!("{} requires softdevice = \"{version}\"", self.ble));
                    }
                }
            }
            other => return Err(format!("unknown mcu {other:?}")),
        }

        const FLASH_TOOLS: &[&str] = &["espflash", "nrfutil", "uf2", "probe-rs"];
        if !FLASH_TOOLS.contains(&self.flash_tool.as_str()) {
            return Err(format!("unknown flash_tool {:?}", self.flash_tool));
        }

        const BLE_STACKS: &[&str] = &["nimble", "softdevice-s140-v6", "softdevice-s140-v7"];
        if !BLE_STACKS.contains(&self.ble.as_str()) {
            return Err(format!("unknown ble stack {:?}", self.ble));
        }

        match self.display.as_deref() {
            None | Some("ssd1306" | "sh1106" | "sh1107" | "epd290" | "tft") => {}
            Some(other) => return Err(format!("unknown display {other:?}")),
        }
        if self.display_detect && self.display.is_none() {
            return Err("display_detect requires a display family".to_owned());
        }

        let mut suffixes = BTreeSet::new();
        for variant in &self.release.variants {
            let suffix = &variant.suffix;
            if suffix.is_empty()
                || !suffix
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            {
                return Err(format!(
                    "release variant suffix {suffix:?} must be lowercase letters, digits and '-'"
                ));
            }
            if !suffixes.insert(suffix.clone()) {
                return Err(format!("duplicate release variant {suffix:?}"));
            }
            for feature in &variant.without {
                if !self.release.features.contains(feature) {
                    return Err(format!(
                        "release variant {suffix:?} leaves out {feature:?}, which the main image does not have"
                    ));
                }
            }
        }

        let mut bus_names = BTreeSet::new();
        for bus in &self.i2c {
            if bus.name.trim().is_empty() {
                return Err("i2c bus name is empty".to_owned());
            }
            if !bus_names.insert(bus.name.clone()) {
                return Err(format!("duplicate i2c bus name {:?}", bus.name));
            }
            if bus.sda.is_empty() || bus.scl.is_empty() {
                return Err(format!("i2c bus {:?} has an empty pin", bus.name));
            }
            if !(100_000..=1_000_000).contains(&bus.frequency_hz) {
                return Err(format!(
                    "i2c bus {:?} has unsupported frequency {}",
                    bus.name, bus.frequency_hz
                ));
            }
            let mut addresses = BTreeSet::new();
            for device in &bus.devices {
                if device.kind.trim().is_empty() {
                    return Err(format!("i2c bus {:?} has a device with no kind", bus.name));
                }
                if !(0x08..=0x77).contains(&device.address) {
                    return Err(format!(
                        "i2c bus {:?} has invalid address 0x{:02X}",
                        bus.name, device.address
                    ));
                }
                if !addresses.insert(device.address) {
                    return Err(format!(
                        "i2c bus {:?} has duplicate address 0x{:02X}",
                        bus.name, device.address
                    ));
                }
            }
        }

        let mut feature_set = BTreeSet::new();
        for feature in &self.features {
            if feature.trim().is_empty() {
                return Err("empty feature name".to_owned());
            }
            if !feature_set.insert(feature) {
                return Err(format!("duplicate feature {feature:?}"));
            }
        }

        self.radio.validate()?;
        if let ("esp32s3", PinRef::Name(reset)) = (self.mcu.as_str(), &self.radio.reset) {
            if reset != "pca9535-p13" {
                return Err(format!(
                    "unsupported ESP32-S3 radio reset {reset:?}; expected a GPIO number or pca9535-p13"
                ));
            }
            if self.radio.rxen.is_some() || self.radio.frontend.is_some() {
                return Err(
                    "pca9535-p13 radio reset does not support rxen or a radio frontend".to_owned(),
                );
            }
            if !self.i2c.iter().any(|bus| {
                bus.name == "oled"
                    && matches!(bus.sda, PinRef::Number(_))
                    && matches!(bus.scl, PinRef::Number(_))
                    && bus
                        .devices
                        .iter()
                        .any(|device| device.kind == "pca9535" && device.address == 0x21)
            }) {
                return Err(
                    "pca9535-p13 radio reset requires a PCA9535 at 0x21 on the oled I2C bus"
                        .to_owned(),
                );
            }
        }

        for (role, pin) in &self.pins {
            if role.trim().is_empty() {
                return Err("empty pin role".to_owned());
            }
            if pin.is_empty() {
                return Err(format!("pin {role:?} is empty"));
            }
        }

        Ok(())
    }

    /// One-line summary used by `cargo xtask boards`.
    pub fn summary(&self) -> String {
        let display = self.display.as_deref().unwrap_or("-");
        let display = if self.display_detect {
            format!("{display}?")
        } else {
            display.to_owned()
        };
        format!(
            "{:<26} mcu={:<8} radio={:<7} display={:<8} gps={:<5} features={:?}",
            self.name, self.mcu, self.radio.kind, display, self.gps, self.features
        )
    }
}

impl RadioManifest {
    fn validate(&self) -> Result<(), String> {
        const RADIO_KINDS: &[&str] = &["sx1262", "sx1268", "lr1110", "lr2021", "auto"];
        if !RADIO_KINDS.contains(&self.kind.as_str()) {
            return Err(format!("unknown radio kind {:?}", self.kind));
        }

        const TCXO_MV: &[u16] = &[1600, 1700, 1800, 2200, 2400, 2700, 3000, 3300];
        if !TCXO_MV.contains(&self.tcxo_voltage_mv) {
            return Err(format!(
                "unsupported TCXO voltage {} mV",
                self.tcxo_voltage_mv
            ));
        }

        if self.tcxo_optional && !["sx1262", "sx1268", "auto"].contains(&self.kind.as_str()) {
            return Err(format!("tcxo_optional does not work on {}", self.kind));
        }

        for (name, pin) in [
            ("cs", &self.cs),
            ("sck", &self.sck),
            ("mosi", &self.mosi),
            ("miso", &self.miso),
            ("reset", &self.reset),
            ("busy", &self.busy),
            ("dio1", &self.dio1),
        ] {
            if pin.is_empty() {
                return Err(format!("radio pin {name:?} is empty"));
            }
        }

        for (name, pin) in [
            ("rxen", &self.rxen),
            ("txen", &self.txen),
            ("ant_sw", &self.ant_sw),
            ("power_en", &self.power_en),
        ] {
            if pin.as_ref().is_some_and(PinRef::is_empty) {
                return Err(format!("radio pin {name:?} is empty"));
            }
        }

        if let Some(frontend) = &self.frontend {
            if !matches!(frontend.kind.as_str(), "gc1109-kct8103l" | "station-g3") {
                return Err(format!("unknown frontend kind {:?}", frontend.kind));
            }

            for (name, pin) in [
                ("pa_power", &frontend.pa_power),
                ("pa_enable", &frontend.pa_enable),
            ] {
                if pin.as_ref().is_some_and(PinRef::is_empty) {
                    return Err(format!("frontend pin {name:?} is empty"));
                }
            }
        }

        Ok(())
    }
}

/// Debug helper used by the CLI and tests.
pub fn describe(manifest: &BoardManifest) -> String {
    let i2c = manifest
        .i2c
        .iter()
        .map(|bus| {
            let devices = bus
                .devices
                .iter()
                .map(|device| device.name.as_deref().unwrap_or(device.kind.as_str()))
                .collect::<Vec<_>>()
                .join(",");
            format!("{}[{}]", bus.name, devices)
        })
        .collect::<Vec<_>>()
        .join(" ");
    let aliases = if manifest.aliases.is_empty() {
        String::new()
    } else {
        format!(", also {}", manifest.aliases.join(", "))
    };
    format!(
        "{} ({}{aliases})\n  target: {}\n  firmware: {}\n  caps: gps={} psram={} external_flash={} ble={} display_detect={} flash_size={:?}\n  radio: {} cs={} sck={} mosi={} miso={} reset={} busy={} dio1={} dio2_rf_switch={} tcxo={}mV dcdc={} rx_boost={}\n  i2c: {}\n  flash: {}\n",
        manifest.display_name,
        manifest.name,
        manifest.target,
        manifest.firmware_crate,
        manifest.gps,
        manifest.psram,
        manifest.external_flash,
        manifest.ble,
        manifest.display_detect,
        manifest.flash_size,
        manifest.radio.kind,
        manifest.radio.cs.label(),
        manifest.radio.sck.label(),
        manifest.radio.mosi.label(),
        manifest.radio.miso.label(),
        manifest.radio.reset.label(),
        manifest.radio.busy.label(),
        manifest.radio.dio1.label(),
        manifest.radio.dio2_rf_switch,
        manifest.radio.tcxo_voltage_mv,
        manifest.radio.dcdc,
        manifest.radio.rx_boost,
        i2c,
        manifest.flash_tool,
    )
}

#[cfg(test)]
mod tests {
    use super::{by_name, load_all, PinRef};

    #[test]
    fn an_alias_finds_its_board() {
        let board = by_name("derpywatt-s3").unwrap();
        assert_eq!(board.name, "cutretech-esp32s3-lr2021");
        assert!(by_name("no-such-board").is_err());
    }

    #[test]
    fn an_alias_takes_lowercase_digits_and_dashes_only() {
        let mut board = by_name("heltec-v3").unwrap();
        board.aliases = vec!["Derpy Watt".to_owned()];
        assert!(board.validate("heltec-v3").is_err());
        board.aliases = vec!["derpywatt-s3".to_owned()];
        assert!(board.validate("heltec-v3").is_ok());
    }

    #[test]
    fn all_manifests_load_and_validate() {
        let boards = load_all().expect("board manifests must validate");

        let mut names: Vec<&str> = boards.iter().map(|board| board.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "cutretech-esp32s3",
                "cutretech-esp32s3-lr2021",
                "heltec-v3",
                "heltec-v4",
                "heltec-vision-master-e290",
                "nrf52-promicro-diy-nicerf-lr2021",
                "nrf52-promicro-diy-sx1262",
                "nrf52-promicro-diy-sx1262-noscreen",
                "nrf52-promicro-diy-tcxo",
                "rak-wismesh-tag",
                "rak3401-1watt",
                "seeed-mesh-tracker-x1",
                "seeed-tracker-t1000-e",
                "seeed-wio-tracker-l1",
                "seeed-xiao-nrf52840-kit",
                "seeed-xiao-nrf52840-nicerf-lr2021",
                "seeed-xiao-s3",
                "seeed-xiao-s3-nicerf-lr2021",
                "station-g2",
                "station-g3",
                "wio-lr2021-dev-kit",
            ]
        );
    }

    #[test]
    fn wio_radio_reset_requires_a_supported_line_and_expander() {
        let board = by_name("wio-lr2021").unwrap();

        let mut bad_line = board.clone();
        bad_line.radio.reset = PinRef::Name("pca9535-p12".to_owned());
        assert!(bad_line
            .validate(&board.name)
            .unwrap_err()
            .contains("unsupported ESP32-S3 radio reset"));

        let mut wrong_bus = board.clone();
        wrong_bus.i2c[0].name = "other".to_owned();
        assert!(wrong_bus.validate(&board.name).is_err());

        let mut missing_expander = board.clone();
        missing_expander.i2c[0]
            .devices
            .retain(|device| device.kind != "pca9535");
        assert!(missing_expander.validate(&board.name).is_err());

        let mut wrong_address = board.clone();
        let expander = wrong_address.i2c[0]
            .devices
            .iter_mut()
            .find(|device| device.kind == "pca9535")
            .unwrap();
        expander.address = 0x20;
        assert!(wrong_address.validate(&board.name).is_err());
    }

    #[test]
    fn every_board_targets_a_firmware_crate() {
        for board in load_all().expect("board manifests must validate") {
            assert!(board.firmware_crate.starts_with("oximesh-fw-"));
        }
    }
}
