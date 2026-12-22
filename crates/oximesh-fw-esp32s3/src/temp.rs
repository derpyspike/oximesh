// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! ESP32-S3 internal temperature sensor.
//!
//! `esp-hal` gates its `tsens` driver on `soc_has_tsens`, which is not set for
//! the ESP32-S3 even though the chip has the sensor in the `SENS` block. This
//! module follows the ESP-IDF `temperature_sensor` low-level sequence and the
//! Arduino `temperatureRead()` path used by the C++ firmware:
//!
//! 1. enable the SAR I2C analog bus and the APB SARADC clock;
//! 2. enable/reset the `SENS` temperature sensor clock;
//! 3. power up the sensor and select one of the five hardware ranges;
//! 4. trigger a conversion and wait for `tsens_ready`.
//!
//! The conversion and the eFuse `TEMP_CALIB` adjustment mirror
//! `components/esp_driver_tsens/src/temperature_sensor.c` and
//! `components/soc/esp32s3/temperature_sensor_periph.c` in ESP-IDF.

use esp_hal::delay::Delay;
use esp_hal::efuse::{read_field_le, rtc_calib_version, TEMP_CALIB};
use esp_hal::peripherals::{I2C_ANA_MST, SENS, SYSTEM};

/// I2C_SAR_ADC REGI2C block and host id from the ESP32-S3 register map.
const I2C_SAR_ADC_BLOCK: u8 = 0x69;
const I2C_SAR_ADC_HOST_ID: u8 = 1;
/// `I2C_SAR_REG6`, which contains `I2C_SARADC_TSENS_DAC` in bits 3:0.
const I2C_SARADC_TSENS_DAC_REG: u8 = 6;

// SAFETY: functions in the ESP32-S3 mask ROM, with these C signatures (ESP-IDF
// `regi2c_ctrl.h`); they only access the analog I2C bus.
unsafe extern "C" {
    fn rom_i2c_readReg(block: u8, block_hostid: u8, reg_add: u8) -> u8;
    fn rom_i2c_writeReg(block: u8, block_hostid: u8, reg_add: u8, indata: u8);
}

/// One hardware measurement range from the ESP32-S3 attribute table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Range {
    offset: i8,
    reg_val: u8,
    min_c: i16,
    max_c: i16,
}

/// The five ranges from ESP-IDF `temperature_sensor_attributes` for the S3.
const RANGES: [Range; 5] = [
    Range {
        offset: -2,
        reg_val: 5,
        min_c: 50,
        max_c: 125,
    },
    Range {
        offset: -1,
        reg_val: 7,
        min_c: 20,
        max_c: 100,
    },
    Range {
        offset: 0,
        reg_val: 15,
        min_c: -10,
        max_c: 80,
    },
    Range {
        offset: 1,
        reg_val: 11,
        min_c: -30,
        max_c: 50,
    },
    Range {
        offset: 2,
        reg_val: 10,
        min_c: -40,
        max_c: 20,
    },
];

const DEFAULT_RANGE: usize = 2;
const ADC_FACTOR: i32 = 4_386;
const DAC_FACTOR: i32 = 278_800;
const OFFSET_FACTOR: i32 = 205_200;

/// Configured ESP32-S3 temperature sensor.
pub struct CpuTemperature {
    delay: Delay,
    range: usize,
    delta_tenths: i16,
}

impl CpuTemperature {
    /// Powers up and configures the internal temperature sensor.
    pub fn new() -> Self {
        enable_sar_analog_bus();
        enable_apb_saradc_clock();

        let sens = SENS::regs();
        sens.sar_peri_clk_gate_conf()
            .modify(|_, w| w.tsens_clk_en().set_bit());
        sens.sar_peri_reset_conf()
            .modify(|_, w| w.sar_tsens_reset().set_bit());
        sens.sar_peri_reset_conf()
            .modify(|_, w| w.sar_tsens_reset().clear_bit());

        sens.sar_tsens_ctrl().modify(|_, w| {
            w.sar_tsens_power_up_force()
                .set_bit()
                .sar_tsens_power_up()
                .set_bit()
        });
        sens.sar_tsens_ctrl2()
            // SAFETY: a 2-bit field; 1 (force power-up) is one of its documented values.
            .modify(|_, w| unsafe { w.sar_tsens_xpd_force().bits(1) });

        write_tsens_range(RANGES[DEFAULT_RANGE].reg_val);

        let delay = Delay::new();
        // The datasheet and ESP-IDF driver ask for at least 300 us after the
        // sensor is powered before the first trustworthy conversion.
        delay.delay_micros(500);

        let delta_tenths = read_calibration_delta();
        esp_println::println!(
            "temp: S3 sensor ready (range {}..{}C, cal={} tenths)",
            RANGES[DEFAULT_RANGE].min_c,
            RANGES[DEFAULT_RANGE].max_c,
            delta_tenths
        );

        Self {
            delay,
            range: DEFAULT_RANGE,
            delta_tenths,
        }
    }

    /// Reads the current die temperature in tenths of a degree Celsius.
    pub fn read_tenths(&mut self) -> Option<i16> {
        let (raw, degree) = self.read_degree()?;

        // If the reading drifted outside the current hardware range, switch to
        // the range ESP-IDF would choose and take one more sample.
        let next = choose_range(degree);
        if next == self.range {
            return self.finish(raw);
        }

        self.range = next;
        write_tsens_range(RANGES[self.range].reg_val);
        self.delay.delay_micros(300);

        let (raw, _) = self.read_degree()?;
        self.finish(raw)
    }

    fn read_degree(&mut self) -> Option<(u8, i16)> {
        let raw = read_raw()?;
        let scaled = i32::from(raw) * ADC_FACTOR
            - i32::from(RANGES[self.range].offset) * DAC_FACTOR
            - OFFSET_FACTOR;
        Some((raw, (scaled / 10_000) as i16))
    }

    fn finish(&self, raw: u8) -> Option<i16> {
        let scaled = i32::from(raw) * ADC_FACTOR
            - i32::from(RANGES[self.range].offset) * DAC_FACTOR
            - OFFSET_FACTOR;
        let tenths = scaled / 1_000 - i32::from(self.delta_tenths);
        let tenths = i16::try_from(tenths).ok()?;
        let range = RANGES[self.range];
        if tenths < range.min_c.saturating_mul(10) || tenths > range.max_c.saturating_mul(10) {
            return None;
        }
        Some(tenths)
    }
}

fn enable_sar_analog_bus() {
    let ana = I2C_ANA_MST::regs();
    ana.ana_config().modify(|_, w| w.sar().clear_bit());
    ana.ana_config2().modify(|_, w| w.sar_cfg2().set_bit());
}

fn enable_apb_saradc_clock() {
    let system = SYSTEM::regs();
    system
        .perip_clk_en0()
        .modify(|_, w| w.apb_saradc_clk_en().set_bit());
    system
        .perip_rst_en0()
        .modify(|_, w| w.apb_saradc_rst().set_bit());
    system
        .perip_rst_en0()
        .modify(|_, w| w.apb_saradc_rst().clear_bit());
}

fn write_tsens_range(reg_val: u8) {
    // SAFETY: the ROM routine on the SAR ADC block and the TSENS_DAC register
    // from the register map; used only by this driver.
    let current = unsafe {
        rom_i2c_readReg(
            I2C_SAR_ADC_BLOCK,
            I2C_SAR_ADC_HOST_ID,
            I2C_SARADC_TSENS_DAC_REG,
        )
    };
    let value = (current & 0xf0) | (reg_val & 0x0f);
    // SAFETY: as above; only the range bits (3:0) change.
    unsafe {
        rom_i2c_writeReg(
            I2C_SAR_ADC_BLOCK,
            I2C_SAR_ADC_HOST_ID,
            I2C_SARADC_TSENS_DAC_REG,
            value,
        );
    }
}

fn read_raw() -> Option<u8> {
    let sens = SENS::regs();
    sens.sar_tsens_ctrl()
        .modify(|_, w| w.sar_tsens_dump_out().set_bit());

    let mut ready = false;
    for _ in 0..100_000 {
        if sens.sar_tsens_ctrl().read().sar_tsens_ready().bit_is_set() {
            ready = true;
            break;
        }
    }

    sens.sar_tsens_ctrl()
        .modify(|_, w| w.sar_tsens_dump_out().clear_bit());
    ready.then(|| sens.sar_tsens_ctrl().read().sar_tsens_out().bits())
}

fn choose_range(degree: i16) -> usize {
    // Mirrors the range selection in ESP-IDF sar_periph_ctrl_common.c.
    if degree >= RANGES[1].max_c {
        0
    } else if degree >= RANGES[2].max_c && degree < RANGES[1].max_c {
        1
    } else if degree <= RANGES[2].min_c && degree > RANGES[3].min_c {
        3
    } else if degree <= RANGES[3].min_c {
        4
    } else {
        2
    }
}

fn read_calibration_delta() -> i16 {
    if rtc_calib_version() != 1 {
        return 0;
    }
    let value: u16 = read_field_le(TEMP_CALIB);
    let magnitude = (value & 0x00ff) as i16;
    if value & 0x0100 != 0 {
        -magnitude
    } else {
        magnitude
    }
}

#[cfg(test)]
mod tests {
    use super::{choose_range, RANGES};

    #[test]
    fn range_table_matches_esp_idf() {
        assert_eq!(RANGES[0].reg_val, 5);
        assert_eq!(RANGES[2].reg_val, 15);
        assert_eq!(RANGES[4].offset, 2);
    }

    #[test]
    fn range_selection_prefers_the_middle_band() {
        assert_eq!(choose_range(25), 2);
        assert_eq!(choose_range(-5), 2);
        assert_eq!(choose_range(90), 1);
        assert_eq!(choose_range(110), 0);
        assert_eq!(choose_range(-20), 3);
        assert_eq!(choose_range(-35), 4);
    }
}
