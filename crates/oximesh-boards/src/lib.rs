//! Board capability descriptions.
//!
//! This crate answers "what does this board have?" without importing a HAL or
//! a pin type. Pin numbers and peripheral setup live in the firmware crates;
//! the mesh, radio and UI layers only need capabilities.
//!
//! Keeping the board list here also gives the host simulator and `xtask` a
//! single source for supported target names.

#![forbid(unsafe_code)]
#![no_std]

/// MCU family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mcu {
    /// Espressif ESP32-S3 (Xtensa).
    Esp32S3,
    /// Nordic nRF52840 (Cortex-M4F).
    Nrf52840,
}

/// Radio chip family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadioKind {
    /// Semtech SX1262.
    Sx1262,
}

/// Display family.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayKind {
    /// 128x64 monochrome SSD1306 OLED.
    Ssd1306,
    /// 128x64 monochrome SH1106 OLED (132-column RAM).
    Sh1106,
    /// Colour TFT panel.
    Tft,
}

/// Board RF front-end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RfFrontend {
    /// The radio drives the antenna switch directly.
    Direct,
    /// Heltec V4's GC1109/KCT8103L front end.
    Gc1109Kct8103l,
}

/// BLE controller stack used by the board.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BleController {
    /// Espressif NimBLE host/controller.
    Nimble,
    /// Nordic S140 SoftDevice v7.
    SoftDeviceS140V7,
}

/// Static description of one supported board.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoardSpec {
    /// Stable lowercase name used by Cargo features and scripts.
    pub name: &'static str,
    /// Human-readable name for logs and the simulator.
    pub display_name: &'static str,
    /// MCU family.
    pub mcu: Mcu,
    /// Radio chip.
    pub radio: RadioKind,
    /// Display, if the board has one.
    pub display: Option<DisplayKind>,
    /// Whether the display may be absent and must be detected at runtime.
    pub display_detect: bool,
    /// RF front-end control.
    pub rf_frontend: RfFrontend,
    /// Whether the board has a GNSS receiver.
    pub has_gps: bool,
    /// Whether the board has PSRAM.
    pub has_psram: bool,
    /// Whether the board has external QSPI flash.
    pub has_external_flash: bool,
    /// BLE controller stack.
    pub ble: BleController,
}

/// Heltec V3: ESP32-S3, SX1262, SSD1306, no GPS.
pub const HELTEC_V3: BoardSpec = BoardSpec {
    name: "heltec-v3",
    display_name: "Heltec V3",
    mcu: Mcu::Esp32S3,
    radio: RadioKind::Sx1262,
    display: Some(DisplayKind::Ssd1306),
    display_detect: false,
    rf_frontend: RfFrontend::Direct,
    has_gps: false,
    has_psram: false,
    has_external_flash: false,
    ble: BleController::Nimble,
};

/// Heltec V4: ESP32-S3, SX1262 with GC1109/KCT8103L front end, TFT, PSRAM and
/// an L76K GPS.
pub const HELTEC_V4: BoardSpec = BoardSpec {
    name: "heltec-v4",
    display_name: "Heltec V4",
    mcu: Mcu::Esp32S3,
    radio: RadioKind::Sx1262,
    display: Some(DisplayKind::Tft),
    display_detect: false,
    rf_frontend: RfFrontend::Gc1109Kct8103l,
    has_gps: true,
    has_psram: true,
    has_external_flash: false,
    ble: BleController::Nimble,
};

/// Seeed Wio Tracker L1: nRF52840, SX1262, SH1106 (I2C 0x3D), L76K GPS, QSPI flash and
/// the S140 v7 SoftDevice.
pub const SEEED_WIO_TRACKER_L1: BoardSpec = BoardSpec {
    name: "seeed-wio-tracker-l1",
    display_name: "Seeed Wio Tracker L1",
    mcu: Mcu::Nrf52840,
    radio: RadioKind::Sx1262,
    display: Some(DisplayKind::Sh1106),
    display_detect: false,
    rf_frontend: RfFrontend::Direct,
    has_gps: true,
    has_psram: false,
    has_external_flash: true,
    ble: BleController::SoftDeviceS140V7,
};

/// Seeed XIAO ESP32S3 with the SX1262 expansion and optional OLED.
pub const SEEED_XIAO_S3: BoardSpec = BoardSpec {
    name: "seeed-xiao-s3",
    display_name: "Seeed XIAO ESP32S3",
    mcu: Mcu::Esp32S3,
    radio: RadioKind::Sx1262,
    display: Some(DisplayKind::Ssd1306),
    display_detect: true,
    rf_frontend: RfFrontend::Direct,
    has_gps: true,
    has_psram: false,
    has_external_flash: false,
    ble: BleController::Nimble,
};

/// DIY nRF52840 ProMicro with an SX1262 module and optional display.
pub const NRF52_PROMICRO_DIY_SX1262: BoardSpec = BoardSpec {
    name: "nrf52-promicro-diy-sx1262",
    display_name: "nRF52 ProMicro DIY SX1262",
    mcu: Mcu::Nrf52840,
    radio: RadioKind::Sx1262,
    display: Some(DisplayKind::Ssd1306),
    display_detect: true,
    rf_frontend: RfFrontend::Direct,
    has_gps: true,
    has_psram: false,
    has_external_flash: false,
    ble: BleController::SoftDeviceS140V7,
};

/// Boards supported by the first development milestone.
pub const SUPPORTED_BOARDS: &[BoardSpec] = &[
    HELTEC_V3,
    HELTEC_V4,
    NRF52_PROMICRO_DIY_SX1262,
    SEEED_WIO_TRACKER_L1,
    SEEED_XIAO_S3,
];

/// Looks up a board by its stable name.
pub fn by_name(name: &str) -> Option<&'static BoardSpec> {
    SUPPORTED_BOARDS.iter().find(|board| board.name == name)
}

#[cfg(test)]
mod tests {
    use super::{
        by_name, BleController, DisplayKind, RfFrontend, HELTEC_V3, HELTEC_V4, SUPPORTED_BOARDS,
    };

    #[test]
    fn all_supported_boards_have_unique_names() {
        for (index, board) in SUPPORTED_BOARDS.iter().enumerate() {
            assert!(
                !SUPPORTED_BOARDS[..index]
                    .iter()
                    .any(|other| other.name == board.name),
                "duplicate board name {}",
                board.name
            );
        }
    }

    #[test]
    fn heltec_v4_has_the_frontend_and_psram() {
        let board = by_name("heltec-v4").expect("heltec-v4 is supported");

        assert_eq!(board.rf_frontend, RfFrontend::Gc1109Kct8103l);
        assert!(board.has_psram);
        assert_eq!(board.display, Some(DisplayKind::Tft));
    }

    #[test]
    fn wio_l1_uses_the_softdevice() {
        let board = by_name("seeed-wio-tracker-l1").expect("wio l1 is supported");

        assert_eq!(board.ble, BleController::SoftDeviceS140V7);
        assert!(board.has_external_flash);
    }

    #[test]
    fn heltec_v3_is_the_simple_direct_board() {
        let board = by_name("heltec-v3").expect("heltec-v3 is supported");

        assert_eq!(board.rf_frontend, RfFrontend::Direct);
        assert!(!board.has_gps);
    }

    #[test]
    fn optional_displays_are_flagged() {
        assert!(by_name("seeed-xiao-s3").expect("xiao").display_detect);
        assert!(
            by_name("nrf52-promicro-diy-sx1262")
                .expect("promicro")
                .display_detect
        );
        assert!(!by_name("heltec-v3").expect("v3").display_detect);
    }

    #[test]
    fn by_name_is_exact() {
        assert_eq!(by_name("heltec-v3"), Some(&HELTEC_V3));
        assert_eq!(by_name("heltec-v4"), Some(&HELTEC_V4));
        assert!(by_name("heltec").is_none());
    }
}
