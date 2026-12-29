//! Command encoding tests. The expected bytes are derived by hand from the
//! RadioLib 7.7.1 command layouts cited in `radio_kind_params.rs`.

use std::collections::VecDeque;
use std::vec::Vec;

use embedded_hal::spi::Operation;
use embedded_hal_async::spi::SpiDevice;

use super::*;
use crate::test_fixtures::{Delayer, DummyVariant, SpiError};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Op {
    /// A transaction that only writes
    Write(Vec<u8>),
    /// A transaction that only reads this many bytes
    Read(usize),
    /// A write followed by a read in one transaction (the RX FIFO read)
    WriteRead(Vec<u8>, usize),
}

/// Records SPI transactions. Read transactions take their bytes from
/// `responses`; when it is empty they read as stat1 = CMD_OK (0x04) followed
/// by zeros.
#[derive(Default)]
struct Recorder {
    ops: Vec<Op>,
    responses: VecDeque<Vec<u8>>,
}

impl Recorder {
    fn respond(&mut self, bytes: &[u8]) {
        self.responses.push_back(bytes.to_vec());
    }
}

impl embedded_hal::spi::ErrorType for Recorder {
    type Error = SpiError;
}

impl SpiDevice<u8> for Recorder {
    async fn transaction(&mut self, operations: &mut [Operation<'_, u8>]) -> Result<(), SpiError> {
        let mut written = Vec::new();
        let mut read_len = 0;
        for op in operations.iter() {
            match op {
                Operation::Write(buf) => written.extend_from_slice(buf),
                Operation::Read(buf) => read_len += buf.len(),
                _ => unimplemented!(),
            }
        }
        if read_len == 0 {
            self.ops.push(Op::Write(written));
            return Ok(());
        }
        let mut response = self.responses.pop_front().unwrap_or_else(|| vec![0x04]).into_iter();
        for op in operations.iter_mut() {
            if let Operation::Read(buf) = op {
                buf.iter_mut().for_each(|b| *b = response.next().unwrap_or(0));
            }
        }
        self.ops.push(if written.is_empty() {
            Op::Read(read_len)
        } else {
            Op::WriteRead(written, read_len)
        });
        Ok(())
    }
}

fn radio(config: Config) -> Lr2021<Recorder, DummyVariant> {
    Lr2021::new(Recorder::default(), DummyVariant, config)
}

fn w(bytes: &[u8]) -> Op {
    Op::Write(bytes.to_vec())
}

fn run<F: core::future::Future>(f: F) -> F::Output {
    embassy_futures::block_on(f)
}

const STATUS_OK: [u8; 6] = [0x04, 0, 0, 0, 0, 0];

/// RadioLib 7.8.1 `setDCDCworkaround` with the ADC control register reading
/// 0 (the recorder's default), then SetRfFrequency when one was set
fn dcdc(frequency: Option<u32>) -> Vec<Op> {
    let mut ops = vec![
        // ReadRegMem32 0xF40200, one word
        w(&[0x01, 0x06, 0xF4, 0x02, 0x00, 0x01]),
        Op::Read(6),
    ];
    ops.extend(dcdc_writes((15, 15, 2_936_012), frequency));
    ops
}

/// The switcher fields, LF switching frequency and frequency writes
fn dcdc_writes((upper, lower, freq_lf): (u32, u32, u32), frequency: Option<u32>) -> Vec<Op> {
    let mut ops = vec![
        w(&[
            0x01,
            0x05,
            0xF2,
            0x00,
            0x24,
            0x00,
            0xF0,
            0x00,
            0x00,
            0x00,
            (upper << 4) as u8,
            0x00,
            0x00,
        ]),
        w(&[
            0x01,
            0x05,
            0xF2,
            0x00,
            0x24,
            0x00,
            0x0F,
            0x00,
            0x00,
            0x00,
            lower as u8,
            0x00,
            0x00,
        ]),
        Op::Write([&[0x01, 0x04, 0x80, 0x00, 0x4C][..], &freq_lf.to_be_bytes()].concat()),
    ];
    if let Some(hz) = frequency {
        ops.push(Op::Write([&[0x02, 0x00][..], &hz.to_be_bytes()].concat()));
    }
    ops
}

#[test]
fn dcdc_workaround_follows_radiolib() {
    // ana_dec (bits 10:8) 1 on the LF path: 11/13 and 4.3 MHz
    assert_eq!(dcdc_workaround(0x100, false), (11, 13, 4_508_876));
    // ana_dec 2: 11/13, 2.8 MHz
    assert_eq!(dcdc_workaround(0x200, false), (11, 13, 2_936_012));
    // HF path or another ana_dec: 15/15
    assert_eq!(dcdc_workaround(0x100, true), (15, 15, 4_508_876));
    assert_eq!(dcdc_workaround(0x300, false), (15, 15, 2_936_012));
    assert_eq!(DCDC_RESET, (15, 15, 2_936_012));

    let mut r = radio(Config::default());
    run(r.set_channel(MHZ_906_875)).unwrap();
    r.spi.ops.clear();
    r.spi.respond(&[0x04, 0x00, 0x00, 0x00, 0x01, 0x00]); // ana_dec 1
    run(r.dcdc_workaround()).unwrap();
    let mut expected = vec![w(&[0x01, 0x06, 0xF4, 0x02, 0x00, 0x01]), Op::Read(6)];
    expected.extend(dcdc_writes((11, 13, 4_508_876), Some(MHZ_906_875)));
    assert_eq!(r.spi.ops, expected);
}
const MHZ_906_875: u32 = 906_875_000;

fn mod_params(
    r: &Lr2021<Recorder, DummyVariant>,
    sf: SpreadingFactor,
    bw: Bandwidth,
    cr: CodingRate,
    hz: u32,
) -> ModulationParams {
    r.create_modulation_params(sf, bw, cr, hz).unwrap()
}

#[test]
fn sync_word_maps_to_the_single_byte_form() {
    let mut r = radio(Config::default());
    run(r.set_lora_sync_word(0x24B4)).unwrap(); // Meshtastic 0x2B
    run(r.set_lora_sync_word(0x14B4)).unwrap(); // hybrid 0x1B
    run(r.set_lora_sync_word(0x1424)).unwrap(); // LoRaWAN private 0x12
    assert_eq!(run(r.set_lora_sync_word(0x1234)), Err(RadioError::InvalidSyncWord));
    assert_eq!(
        r.spi.ops,
        [w(&[0x02, 0x23, 0x2B]), w(&[0x02, 0x23, 0x1B]), w(&[0x02, 0x23, 0x12])]
    );
}

#[test]
fn set_channel_calibrates_then_sets_frequency_in_hz() {
    let mut r = radio(Config::default());
    run(r.set_channel(MHZ_906_875)).unwrap();
    // within 20 MHz of the calibration: frequency only
    run(r.set_channel(915_000_000)).unwrap();
    // 37 MHz away: recalibrate at round(869.525 / 4) = 217
    run(r.set_channel(869_525_000)).unwrap();
    assert_eq!(
        r.spi.ops,
        [
            // CalibFrontEnd round(906.875 / 4) = 227, LF path
            w(&[0x01, 0x23, 0x00, 0xE3, 0, 0, 0, 0]),
            Op::Read(6),
            w(&[0x02, 0x00, 0x36, 0x0D, 0xD0, 0x78]),
            w(&[0x02, 0x00, 0x36, 0x89, 0xCA, 0xC0]),
            w(&[0x01, 0x23, 0x00, 0xD9, 0, 0, 0, 0]),
            Op::Read(6),
            w(&[0x02, 0x00, 0x33, 0xD3, 0xE6, 0x08]),
        ]
    );
    assert!(!r.high_freq);
}

/// Records the waits the driver asks its interface for.
#[derive(Default)]
struct TimedVariant {
    waits: Vec<u32>,
}

impl InterfaceVariant for TimedVariant {
    async fn reset(&mut self, _delay: &mut impl DelayNs) -> Result<(), RadioError> {
        Ok(())
    }
    async fn wait_on_busy(&mut self) -> Result<(), RadioError> {
        Ok(())
    }
    async fn await_irq(&mut self) -> Result<(), RadioError> {
        Ok(())
    }
    async fn enable_rf_switch_rx(&mut self) -> Result<(), RadioError> {
        Ok(())
    }
    async fn enable_rf_switch_tx(&mut self) -> Result<(), RadioError> {
        Ok(())
    }
    async fn disable_rf_switch(&mut self) -> Result<(), RadioError> {
        Ok(())
    }
    async fn delay_ms(&mut self, ms: u32) {
        self.waits.push(ms);
    }
}

/// OxiMesh (review M-17.7): a calibration that fails on RSSI saturation is
/// tried again 5 ms later, as RadioLib; another error ends it at once.
#[test]
fn front_end_calibration_waits_between_saturated_attempts() {
    let mut r = Lr2021::new(Recorder::default(), TimedVariant::default(), Config::default());
    // Attempt 1 fails (stat1 CMD_FAIL), GetErrors says saturation; attempt 2 passes.
    r.spi.respond(&[0x02, 0, 0, 0, 0, 0]);
    r.spi.respond(&[0x04, 0x00, 0x40, 0x00]);
    run(r.set_channel(MHZ_906_875)).unwrap();
    assert_eq!(r.iv.waits, [CAL_RETRY_DELAY_MS]);

    // Another error: no retry, no wait.
    let mut r = Lr2021::new(Recorder::default(), TimedVariant::default(), Config::default());
    r.spi.respond(&[0x02, 0, 0, 0, 0, 0]);
    r.spi.respond(&[0x04, 0x00, 0x00, 0x01]);
    assert!(run(r.set_channel(MHZ_906_875)).is_err());
    assert!(r.iv.waits.is_empty());
}

#[test]
fn front_end_calibration_word() {
    assert_eq!(front_end_cal_word(MHZ_906_875), 227);
    assert_eq!(front_end_cal_word(433_175_000), 108);
    // 2450 MHz: 613 with the HF path flag (bit 15)
    assert_eq!(front_end_cal_word(2_450_000_000), 0x8265);
}

#[test]
fn calibration_retries_only_on_rssi_saturation() {
    let mut r = radio(Config::default());
    r.spi.respond(&[0x00, 0, 0, 0, 0, 0]); // CMD_FAIL
    r.spi.respond(&[0x06, 0x00, 0x40, 0x00]); // GetErrors: SRC saturation
    r.spi.respond(&STATUS_OK);
    run(r.calibrate_image(MHZ_906_875)).unwrap();
    let cal = w(&[0x01, 0x23, 0x00, 0xE3, 0, 0, 0, 0]);
    assert_eq!(
        r.spi.ops,
        [
            cal.clone(),
            Op::Read(6),
            w(&[0x01, 0x10]),
            Op::Read(4),
            cal,
            Op::Read(6)
        ]
    );
    assert_eq!(r.calibrated_hz, Some(MHZ_906_875));

    // any other error gives up at once
    let mut r = radio(Config::default());
    r.spi.respond(&[0x00, 0, 0, 0, 0, 0]);
    r.spi.respond(&[0x06, 0x00, 0x00, 0x04]); // PLL lock error
    assert_eq!(run(r.calibrate_image(MHZ_906_875)), Err(RadioError::OpError(0x00)));
    assert_eq!(r.spi.ops.len(), 4);
}

#[test]
fn modulation_params() {
    let mut r = radio(Config::default());
    let cases = [
        // Meshtastic LongFast: SF11, BW250 (0x05), CR 4/5, symbol 8.2 ms -> no LDRO
        (
            SpreadingFactor::_11,
            Bandwidth::_250KHz,
            CodingRate::_4_5,
            MHZ_906_875,
            [0xB5, 0x10],
        ),
        // SF12/BW125: 32.8 ms symbol -> LDRO
        (
            SpreadingFactor::_12,
            Bandwidth::_125KHz,
            CodingRate::_4_8,
            MHZ_906_875,
            [0xC4, 0x41],
        ),
        // SF10/BW62.5: 16.4 ms -> LDRO
        (
            SpreadingFactor::_10,
            Bandwidth::_62KHz,
            CodingRate::_4_6,
            MHZ_906_875,
            [0xA3, 0x21],
        ),
        // SF9/BW41.67: 12.3 ms -> no LDRO (RadioLib's 16 ms rule)
        (
            SpreadingFactor::_9,
            Bandwidth::_41KHz,
            CodingRate::_4_7,
            MHZ_906_875,
            [0x9A, 0x30],
        ),
        (
            SpreadingFactor::_5,
            Bandwidth::_500KHz,
            CodingRate::_4_5,
            MHZ_906_875,
            [0x56, 0x10],
        ),
        (
            SpreadingFactor::_7,
            Bandwidth::_31KHz,
            CodingRate::_4_5,
            MHZ_906_875,
            [0x72, 0x10],
        ),
        // HF path: LDRO above SF10 regardless of symbol time
        (
            SpreadingFactor::_11,
            Bandwidth::_500KHz,
            CodingRate::_4_5,
            2_450_000_000,
            [0xB6, 0x11],
        ),
        // SETLORA 2482 200 7 8, which had no bandwidth code (Cherubi, 2026-12-28)
        (
            SpreadingFactor::_7,
            Bandwidth::_203KHz,
            CodingRate::_4_8,
            2_482_000_000,
            [0x7D, 0x40],
        ),
        // The 2.4 GHz presets MADRID24, SF24 and LF24
        (
            SpreadingFactor::_9,
            Bandwidth::_406KHz,
            CodingRate::_4_5,
            2_482_000_000,
            [0x9E, 0x10],
        ),
        (
            SpreadingFactor::_7,
            Bandwidth::_812KHz,
            CodingRate::_4_5,
            2_482_000_000,
            [0x7F, 0x10],
        ),
        (
            SpreadingFactor::_11,
            Bandwidth::_812KHz,
            CodingRate::_4_5,
            2_482_000_000,
            [0xBF, 0x11],
        ),
        // MAXISLOW: no LDRO below 1 GHz (2 ms symbols)
        (
            SpreadingFactor::_11,
            Bandwidth::_1000KHz,
            CodingRate::_4_5,
            865_000_000,
            [0xB7, 0x10],
        ),
    ];
    for (sf, bw, cr, hz, expected) in cases {
        r.spi.ops.clear();
        let params = mod_params(&r, sf, bw, cr, hz);
        run(r.set_modulation_params(&params)).unwrap();
        let mut ops = vec![w(&[0x02, 0x20, expected[0], expected[1]])];
        ops.extend(dcdc(None));
        assert_eq!(r.spi.ops, ops, "{sf:?} {bw:?}");
    }
    assert_eq!(
        r.create_modulation_params(SpreadingFactor::_7, Bandwidth::_7KHz, CodingRate::_4_5, MHZ_906_875)
            .err(),
        Some(RadioError::UnavailableBandwidth)
    );
}

#[test]
fn packet_params() {
    let mut r = radio(Config::default());
    let m = mod_params(
        &r,
        SpreadingFactor::_11,
        Bandwidth::_250KHz,
        CodingRate::_4_5,
        MHZ_906_875,
    );
    // Meshtastic: preamble 16, explicit header, CRC on, standard IQ
    let p = r.create_packet_params(16, false, 255, true, false, &m).unwrap();
    run(r.set_packet_params(&p)).unwrap();
    let p = r.create_packet_params(8, true, 10, false, true, &m).unwrap();
    run(r.set_packet_params(&p)).unwrap();
    assert_eq!(
        r.spi.ops,
        [
            w(&[0x02, 0x21, 0x00, 0x10, 0xFF, 0x02]),
            w(&[0x02, 0x21, 0x00, 0x08, 0x0A, 0x05])
        ]
    );
}

fn tx_power_ops(config: Config, power: i32, hz: u32) -> Vec<Op> {
    let mut r = radio(config);
    let m = mod_params(&r, SpreadingFactor::_11, Bandwidth::_250KHz, CodingRate::_4_5, hz);
    run(r.set_tx_power_and_ramp_time(power, Some(&m), true)).unwrap();
    r.spi.ops
}

#[test]
fn tx_power_lf_pa() {
    // 22 dBm: table entry 31 = duty 6, slices 7, 35 half-dB; HF duty unused
    // (0x10), 48 us ramp (0x05)
    let max = [w(&[0x02, 0x02, 0x00, 0x67, 0x10]), w(&[0x02, 0x03, 0x23, 0x05])];
    assert_eq!(tx_power_ops(Config::default(), 22, MHZ_906_875), max);
    assert_eq!(tx_power_ops(Config::default(), 30, MHZ_906_875), max);
    // -9 dBm: entry 0 = duty 1, slices 1, 8
    let min = [w(&[0x02, 0x02, 0x00, 0x11, 0x10]), w(&[0x02, 0x03, 0x08, 0x05])];
    assert_eq!(tx_power_ops(Config::default(), -9, MHZ_906_875), min);
    assert_eq!(tx_power_ops(Config::default(), -20, MHZ_906_875), min);
    // 14 dBm: entry 23 = duty 3, slices 2, 39
    assert_eq!(
        tx_power_ops(Config::default(), 14, MHZ_906_875),
        [w(&[0x02, 0x02, 0x00, 0x32, 0x10]), w(&[0x02, 0x03, 0x27, 0x05])]
    );
    // board table: 22 dBm = duty 7, slices 7, 44
    let board = Config {
        pa_table_lf: Some(&PA_TABLE_LF_DATASHEET_915),
        ..Default::default()
    };
    assert_eq!(
        tx_power_ops(board, 22, MHZ_906_875),
        [w(&[0x02, 0x02, 0x00, 0x77, 0x10]), w(&[0x02, 0x03, 0x2C, 0x05])]
    );
}

#[test]
fn tx_power_hf_pa() {
    const HZ: u32 = 2_450_000_000;
    // HF select bit 7, LF duty/slices unused (0x67), HF duty = entry + 0x10
    assert_eq!(
        tx_power_ops(Config::default(), 12, HZ),
        [w(&[0x02, 0x02, 0x80, 0x67, 0x10]), w(&[0x02, 0x03, 0x18, 0x05])]
    );
    assert_eq!(
        tx_power_ops(Config::default(), 0, HZ),
        [w(&[0x02, 0x02, 0x80, 0x67, 0x1E]), w(&[0x02, 0x03, 0x04, 0x05])]
    );
    // -19 dBm and below: -38 half-dB = 0xDA
    let min = [w(&[0x02, 0x02, 0x80, 0x67, 0x10]), w(&[0x02, 0x03, 0xDA, 0x05])];
    assert_eq!(tx_power_ops(Config::default(), -19, HZ), min);
    assert_eq!(tx_power_ops(Config::default(), -30, HZ), min);
    assert_eq!(tx_power_ops(Config::default(), 22, HZ)[1], w(&[0x02, 0x03, 0x18, 0x05]));
}

#[test]
fn init_lora_sequence() {
    let config = Config {
        tcxo: Some(TcxoVoltage::V1_8),
        irq_dio: 9,
        // Nexus nrf52_promicro_diy_tcxo/rfswitch.h
        rf_switch: &[
            RfSwitchDio {
                dio: 5,
                modes: rf_switch::RX | rf_switch::TX,
            },
            RfSwitchDio {
                dio: 6,
                modes: rf_switch::TX,
            },
            RfSwitchDio { dio: 7, modes: 0 },
            RfSwitchDio {
                dio: 8,
                modes: rf_switch::RX | rf_switch::TX,
            },
        ],
        ..Default::default()
    };
    let mut r = radio(config);
    r.spi.respond(&[0x06, 0x00, 0x00, 0x01]); // GetErrors: HF XOSC start error
    run(r.init_lora(0x24B4)).unwrap();
    assert_eq!(
        r.spi.ops,
        [
            // RadioLib setTCXO: standby RC first
            w(&[0x01, 0x28, 0x00]),
            w(&[0x01, 0x10]),
            Op::Read(4),
            w(&[0x01, 0x11]),
            // SetTcxoMode 1.8 V, 1 s = 32765 steps of 30.52 us
            w(&[0x01, 0x20, 0x02, 0x00, 0x00, 0x7F, 0xFD]),
            // With a TCXO, RX/TX fall back to standby XOSC (Nexus setStandbyXOSC)
            w(&[0x02, 0x06, 0x02]),
            w(&[0x01, 0x16, 0xFF, 0xFF, 0xFF, 0xFF]),
            // DIO9 as IRQ, pull-down in sleep
            w(&[0x01, 0x12, 0x09, 0x11]),
            w(&[0x01, 0x22, 0x6F]),
            Op::Read(6),
            w(&[0x02, 0x07, 0x00]),
            // RadioLib 7.8.1 resetDCDCworkaround after SetPacketType
        ]
        .into_iter()
        .chain(dcdc_writes(DCDC_RESET, None))
        .chain([
            // DIO5 RF switch with pull-up (the only pull DIO5 takes), on in RX and TX
            w(&[0x01, 0x12, 0x05, 0x22]),
            w(&[0x01, 0x13, 0x05, 0x06]),
            w(&[0x01, 0x12, 0x06, 0x23]),
            w(&[0x01, 0x13, 0x06, 0x04]),
            w(&[0x01, 0x12, 0x07, 0x23]),
            w(&[0x01, 0x13, 0x07, 0x00]),
            w(&[0x01, 0x12, 0x08, 0x23]),
            w(&[0x01, 0x13, 0x08, 0x06]),
            // Nexus applyRegulator: standby RC, then SetRegMode (LDO here)
            w(&[0x01, 0x28, 0x00]),
            w(&[0x01, 0x21, 0x00]),
            Op::Read(6),
            w(&[0x02, 0x23, 0x2B]),
        ])
        .collect::<Vec<_>>()
    );
    // Standby keeps the TCXO running once it is set up, and not after a reset.
    r.spi.ops.clear();
    run(r.set_standby()).unwrap();
    assert_eq!(r.spi.ops[0], w(&[0x01, 0x28, 0x01]));
}

#[test]
fn init_lora_nicerf_dcdc_and_dio7_high() {
    // The NiceRF LR2021 boards: DC-DC, and DIO7 (2.4 GHz PA enable) held high
    // after the RF switch, as Nexus LR2021_DIO7_PAEN_ALWAYS_HIGH.
    let config = Config {
        irq_dio: 9,
        rf_switch: &[RfSwitchDio {
            dio: 7,
            modes: rf_switch::RX_HF | rf_switch::TX_HF,
        }],
        dcdc: true,
        gpio_high: &[7],
        ..Default::default()
    };
    let mut r = radio(config);
    run(r.init_lora(0x24B4)).unwrap();
    let ops = &r.spi.ops;
    let at = |op: &Op| ops.iter().position(|o| o == op).unwrap();
    let switch = at(&w(&[0x01, 0x13, 0x07, 0x18]));
    // GPIO output high (0x60) with the sleep pull-up (0x02), after the switch
    let high = at(&w(&[0x01, 0x12, 0x07, 0x62]));
    let reg = at(&w(&[0x01, 0x21, 0x02]));
    assert!(switch < high && high < reg);
    // No TCXO: fallback and standby stay on the RC oscillator.
    assert_eq!(ops[0], w(&[0x02, 0x06, 0x01]));
    r.spi.ops.clear();
    run(r.set_standby()).unwrap();
    assert_eq!(r.spi.ops[0], w(&[0x01, 0x28, 0x00]));

    let mut r = radio(Config {
        gpio_high: &[4],
        ..Default::default()
    });
    assert_eq!(run(r.init_lora(0x24B4)), Err(RadioError::InvalidConfiguration));
}

#[test]
fn init_lora_defaults_and_errors() {
    let mut r = radio(Config::default());
    run(r.init_lora(0x24B4)).unwrap();
    // no TCXO; DIO5 IRQ takes the pull-up
    assert_eq!(r.spi.ops[0], w(&[0x02, 0x06, 0x01]));
    assert_eq!(r.spi.ops[2], w(&[0x01, 0x12, 0x05, 0x12]));

    let mut r = radio(Config {
        irq_dio: 4,
        ..Default::default()
    });
    assert_eq!(run(r.init_lora(0x24B4)), Err(RadioError::InvalidConfiguration));

    // a failed calibration is reported
    let mut r = radio(Config::default());
    r.spi.respond(&[0x02, 0, 0, 0, 0, 0]); // CMD_PERR
    assert_eq!(run(r.init_lora(0x24B4)), Err(RadioError::OpError(0x02)));
}

#[test]
fn irq_masks() {
    let mut r = radio(Config::default());
    run(r.set_irq_params(Some(RadioMode::Receive(RxMode::Continuous)))).unwrap();
    run(r.set_irq_params(Some(RadioMode::Transmit))).unwrap();
    run(r.set_irq_params(Some(RadioMode::ChannelActivityDetection))).unwrap();
    run(r.set_irq_params(Some(RadioMode::Standby))).unwrap();
    assert_eq!(
        r.spi.ops,
        [
            // RX_DONE 18, TIMEOUT 21, CRC 22, header valid 6, header CRC 9, preamble 5
            w(&[0x01, 0x15, 0x05, 0x00, 0x64, 0x02, 0x60]),
            // TX_DONE 19, TIMEOUT 21
            w(&[0x01, 0x15, 0x05, 0x00, 0x28, 0x00, 0x00]),
            // CAD_DONE 20, CAD_DETECTED 7
            w(&[0x01, 0x15, 0x05, 0x00, 0x10, 0x00, 0x80]),
            w(&[0x01, 0x15, 0x05, 0x00, 0x00, 0x00, 0x00]),
        ]
    );
}

/// IrqState has no Debug, so results are compared through this copy
#[derive(Debug, PartialEq)]
enum St {
    PreambleReceived,
    HeaderReceived,
    Done,
    CadDetected,
}

fn st(result: Result<Option<IrqState>, RadioError>) -> Result<Option<St>, RadioError> {
    result.map(|state| {
        state.map(|s| match s {
            IrqState::PreambleReceived => St::PreambleReceived,
            IrqState::HeaderReceived => St::HeaderReceived,
            IrqState::Done => St::Done,
            IrqState::CadDetected => St::CadDetected,
        })
    })
}

fn irq_result(mode: RadioMode, flags: u32) -> (Result<Option<St>, RadioError>, Vec<Op>) {
    let mut r = radio(Config::default());
    let [a, b, c, d] = flags.to_be_bytes();
    r.spi.respond(&[0x06, 0x00, a, b, c, d]);
    let result = st(run(r.process_irq_event(mode, true)));
    (result, r.spi.ops)
}

#[test]
fn irq_interpretation() {
    let rx = RadioMode::Receive(RxMode::Continuous);
    let (result, ops) = irq_result(rx, irq::RX_DONE);
    assert_eq!(result, Ok(Some(St::Done)));
    // GetAndClearIrqStatus, then its 2 status + 4 IRQ bytes
    assert_eq!(ops, [w(&[0x01, 0x17]), Op::Read(6)]);

    // a CRC error is reported and the bad frame dropped from the FIFO
    let (result, ops) = irq_result(rx, irq::RX_DONE | irq::CRC_ERROR);
    assert_eq!(result, Err(RadioError::CrcError));
    assert_eq!(ops[2], w(&[0x01, 0x1E]));
    assert_eq!(irq_result(rx, irq::LORA_HDR_CRC_ERROR).0, Err(RadioError::HeaderError));
    assert_eq!(irq_result(rx, irq::TIMEOUT).0, Err(RadioError::ReceiveTimeout));
    assert_eq!(irq_result(rx, irq::PREAMBLE_DETECTED).0, Ok(Some(St::PreambleReceived)));
    assert_eq!(
        irq_result(rx, irq::PREAMBLE_DETECTED | irq::LORA_HEADER_VALID).0,
        Ok(Some(St::HeaderReceived))
    );
    assert_eq!(irq_result(rx, 0).0, Ok(None));

    let tx = RadioMode::Transmit;
    assert_eq!(irq_result(tx, irq::TX_DONE).0, Ok(Some(St::Done)));
    assert_eq!(irq_result(tx, irq::TIMEOUT).0, Err(RadioError::TransmitTimeout));

    let cad = RadioMode::ChannelActivityDetection;
    assert_eq!(irq_result(cad, irq::CAD_DONE).0, Ok(Some(St::Done)));
    assert_eq!(
        irq_result(cad, irq::CAD_DONE | irq::CAD_DETECTED).0,
        Ok(Some(St::CadDetected))
    );
}

#[test]
fn irq_state_reads_without_clearing() {
    let mut r = radio(Config::default());
    r.spi.respond(&[0x04, 0x00, 0x00, 0x08, 0x00, 0x00]);
    assert_eq!(st(run(r.get_irq_state(RadioMode::Transmit))), Ok(Some(St::Done)));
    // a bare six-byte read: stat1, stat2, IRQ status
    assert_eq!(r.spi.ops, [Op::Read(6)]);
}

#[test]
fn tx_sequence() {
    let mut r = radio(Config::default());
    run(r.set_payload(&[0xAA, 0xBB])).unwrap();
    run(r.do_tx()).unwrap();
    assert_eq!(
        r.spi.ops,
        [
            w(&[0x01, 0x1F]),
            w(&[0x00, 0x02, 0xAA, 0xBB]),
            w(&[0x01, 0x16, 0xFF, 0xFF, 0xFF, 0xFF]),
            w(&[0x02, 0x0D, 0x00, 0x00, 0x00]),
        ]
    );
}

#[test]
fn rx_sequence() {
    let mut r = radio(Config {
        rx_boost_lf: 7,
        ..Default::default()
    });
    run(r.do_rx(RxMode::Continuous)).unwrap();
    let mut expected = vec![w(&[0x02, 0x01, 0x00, 0x07])];
    expected.extend(dcdc(None));
    expected.extend([
        w(&[0x01, 0x16, 0xFF, 0xFF, 0xFF, 0xFF]),
        w(&[0x01, 0x1E]),
        w(&[0x02, 0x0C, 0xFF, 0xFF, 0xFF]),
    ]);
    assert_eq!(r.spi.ops, expected);
    assert_eq!(run(r.do_rx(RxMode::Single(8))), Err(RadioError::InvalidRadioMode));
    assert_eq!(
        run(r.do_rx(RxMode::SingleMs(100))),
        Err(RadioError::TimedSingleRxUnsupported)
    );
}

#[test]
fn rx_path_follows_the_band() {
    let mut r = radio(Config::default());
    r.calibrated_hz = Some(2_450_000_000);
    run(r.set_channel(2_450_000_000)).unwrap();
    r.spi.ops.clear();
    run(r.do_rx(RxMode::Continuous)).unwrap();
    // HF path with RadioLib's default HF boost 4
    assert_eq!(r.spi.ops[0], w(&[0x02, 0x01, 0x01, 0x04]));
}

#[test]
fn rx_payload_and_status() {
    let mut r = radio(Config::default());
    r.spi.respond(&[0x06, 0x00, 0x00, 0x03]); // GetRxPktLength: 3
    r.spi.respond(&[0x11, 0x22, 0x33]); // FIFO data, no status bytes
    let m = mod_params(
        &r,
        SpreadingFactor::_11,
        Bandwidth::_250KHz,
        CodingRate::_4_5,
        MHZ_906_875,
    );
    let p = r.create_packet_params(16, false, 255, true, false, &m).unwrap();
    let mut buf = [0u8; 8];
    assert_eq!(run(r.get_rx_payload(&p, &mut buf)), Ok(3));
    assert_eq!(buf[..3], [0x11, 0x22, 0x33]);
    assert_eq!(
        r.spi.ops,
        [
            w(&[0x02, 0x12]),
            Op::Read(4),
            Op::WriteRead(vec![0x00, 0x01], 3),
            w(&[0x01, 0x1E]),
        ]
    );

    // too long for the buffer: dropped from the FIFO and reported
    let mut r = radio(Config::default());
    r.spi.respond(&[0x06, 0x00, 0x00, 0x09]);
    assert_eq!(
        run(r.get_rx_payload(&p, &mut buf)),
        Err(RadioError::PayloadSizeMismatch(9, 8))
    );
    assert_eq!(r.spi.ops[2], w(&[0x01, 0x1E]));

    // GetLoraPacketStatus: CR 4/5, CRC on, len 16, SNR -8/4 dB,
    // RSSI 0xC8 << 1 | bit 1 of byte 5 = 401 -> -200.5 dBm,
    // freq_offset 0x001388 = +5000 Hz
    let mut r = radio(Config::default());
    r.spi
        .respond(&[0x06, 0x00, 0x11, 0x10, 0xF8, 0xC8, 0x00, 0x02, 0x00, 0x13, 0x88]);
    let status = run(r.get_rx_packet_status()).unwrap();
    assert_eq!(status.rssi.quarter_dbm(), -802);
    assert_eq!(status.snr.quarter_db(), -8);
    assert_eq!(r.spi.ops, [w(&[0x02, 0x2A]), Op::Read(11)]);
    // the coding rate and frequency error come from that same read
    assert_eq!(run(r.get_rx_coding_rate()), Ok(Some(1)));
    assert!(!r.rx_no_crc());
    assert_eq!(run(r.get_frequency_error(125_000)), Ok(Some(5000)));
    assert_eq!(r.spi.ops.len(), 2);

    // The same frame with the header's CRC bit clear.
    r.spi
        .respond(&[0x06, 0x00, 0x01, 0x10, 0xF8, 0xC8, 0x00, 0x02, 0x00, 0x13, 0x88]);
    run(r.get_rx_packet_status()).unwrap();
    assert!(r.rx_no_crc());

    // A side detector's frame: the chip reads 15, which is no coding rate.
    r.spi
        .respond(&[0x06, 0x00, 0x1F, 0x10, 0xF8, 0xC8, 0x00, 0x08, 0x00, 0x13, 0x88]);
    run(r.get_rx_packet_status()).unwrap();
    assert_eq!(run(r.get_rx_coding_rate()), Ok(None));
}

#[test]
fn frequency_offset_is_signed_24_bit_hertz() {
    assert_eq!(packet_freq_offset([0x00, 0x13, 0x88]), 5000);
    assert_eq!(packet_freq_offset([0xFF, 0xEC, 0x78]), -5000);
    assert_eq!(packet_freq_offset([0x7F, 0xFF, 0xFF]), 8_388_607);
    assert_eq!(packet_freq_offset([0x80, 0x00, 0x00]), -8_388_608);
    assert_eq!(packet_freq_offset([0xFF, 0xFF, 0xFF]), -1);
}

#[test]
fn instant_rssi() {
    let mut r = radio(Config::default());
    // 0x50 << 1 | 1 = 161 -> -80.5 dBm, rounded down to -81
    r.spi.respond(&[0x06, 0x00, 0x50, 0x80]);
    assert_eq!(run(r.get_rssi()), Ok(-81));
    assert_eq!(r.spi.ops, [w(&[0x02, 0x0B]), Op::Read(4)]);
}

#[test]
fn cad_sequences() {
    let mut r = radio(Config::default());
    let m = mod_params(
        &r,
        SpreadingFactor::_11,
        Bandwidth::_250KHz,
        CodingRate::_4_5,
        MHZ_906_875,
    );
    run(r.do_cad(&m)).unwrap();
    assert_eq!(r.spi.ops[..1], [w(&[0x02, 0x01, 0x00, 0x00])]);
    assert_eq!(r.spi.ops[1..6], dcdc(None)[..]);
    assert_eq!(
        r.spi.ops[6..],
        [
            w(&[0x01, 0x16, 0xFF, 0xFF, 0xFF, 0xFF]),
            // 4 symbols, standard CAD, exit to fallback, no timeout, peak 60 (SF11, 4 symbols)
            w(&[0x02, 0x27, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3C]),
            w(&[0x02, 0x28]),
        ]
    );

    let mut r = radio(Config::default());
    run(r.do_cad_goto_rx(&m, 100)).unwrap();
    assert_eq!(r.spi.ops[..1], [w(&[0x02, 0x01, 0x00, 0x00])]);
    assert_eq!(
        r.spi.ops[6..],
        [
            // CAD_DONE, CAD_DETECTED, RX_DONE, TIMEOUT, CRC, header CRC
            w(&[0x01, 0x15, 0x05, 0x00, 0x74, 0x02, 0x80]),
            w(&[0x01, 0x16, 0xFF, 0xFF, 0xFF, 0xFF]),
            w(&[0x01, 0x1E]),
            // exit to RX, 100 ms = 3276 steps of 30.52 us
            w(&[0x02, 0x27, 0x04, 0x00, 0x01, 0x00, 0x0C, 0xCC, 0x3C]),
            w(&[0x02, 0x28]),
        ]
    );
}

#[test]
fn cad_detection_peaks() {
    // RadioLib's 2-symbol table (LR2021.cpp:857)
    let sfs = [
        SpreadingFactor::_5,
        SpreadingFactor::_6,
        SpreadingFactor::_7,
        SpreadingFactor::_8,
        SpreadingFactor::_9,
        SpreadingFactor::_10,
        SpreadingFactor::_11,
        SpreadingFactor::_12,
    ];
    let peaks: Vec<u8> = sfs.iter().map(|&sf| cad_det_peak(2, sf)).collect();
    assert_eq!(peaks, [56, 56, 56, 58, 58, 60, 64, 68]);
    // 8 symbols reuse the 4-symbol row
    assert_eq!(cad_det_peak(8, SpreadingFactor::_12), 64);
}

#[test]
fn standby_sleep_and_cw() {
    let mut r = radio(Config::default());
    run(r.set_standby()).unwrap();
    run(r.set_sleep(true, &mut Delayer)).unwrap();
    run(r.set_sleep(false, &mut Delayer)).unwrap();
    run(r.ensure_ready(RadioMode::Sleep)).unwrap();
    run(r.set_tx_continuous_wave_mode()).unwrap();
    assert_eq!(
        r.spi.ops,
        [
            w(&[0x01, 0x28, 0x00]),
            w(&[0x01, 0x27, 0x02, 0x00, 0x00, 0x00, 0x00]),
            w(&[0x01, 0x27, 0x00, 0x00, 0x00, 0x00, 0x00]),
            // NOP to wake
            w(&[0x00, 0x00]),
            w(&[0x02, 0x0E, 0x02]),
        ]
    );
}

#[test]
fn version_and_probe() {
    let mut r = radio(Config::default());
    r.spi.respond(&[0x06, 0x00, 0x01, 0x18]);
    assert_eq!(run(r.get_version()), Ok(EXPECTED_VERSION));
    assert_eq!(r.spi.ops, [w(&[0x01, 0x01]), Op::Read(4)]);

    let probe = |reply: &[u8]| {
        let mut spi = Recorder::default();
        spi.respond(reply);
        let result = run(lr2021_probe(&mut spi, &mut Delayer));
        assert_eq!(spi.ops, [w(&[0x01, 0x01]), Op::Read(4)]);
        result
    };
    assert_eq!(probe(&[0x06, 0x00, 0x01, 0x18]), Ok(Some(EXPECTED_VERSION)));
    // empty bus
    assert_eq!(probe(&[0xFF, 0xFF, 0xFF, 0xFF]), Ok(None));
    assert_eq!(probe(&[0x00, 0x00, 0x00, 0x00]), Ok(None));
    // an LR1110 answers stat1, hw, type, fw major
    assert_eq!(probe(&[0x06, 0x22, 0x01, 0x03]), Ok(None));
}

#[test]
fn timer_steps() {
    assert_eq!(us_to_timer_steps(1_000_000), 32765);
    assert_eq!(us_to_timer_steps(100_000), 3276);
    assert_eq!(us_to_timer_steps(u64::MAX / 200), 0xFF_FFFF);
}

#[test]
fn long_interleaver_coding_rates_follow_radiolib() {
    // RadioLib setCodingRate(cr, true): 4/5 -> 5, 4/6 -> 6, 4/8 -> 7;
    // Meshtastic keeps 4/7 short (it has no long form).
    assert_eq!(coding_rate_value(CodingRate::_4_5, true), 0x05);
    assert_eq!(coding_rate_value(CodingRate::_4_6, true), 0x06);
    assert_eq!(coding_rate_value(CodingRate::_4_7, true), 0x03);
    assert_eq!(coding_rate_value(CodingRate::_4_8, true), 0x07);
    assert_eq!(coding_rate_value(CodingRate::_4_5, false), 0x01);
    assert_eq!(coding_rate_value(CodingRate::_4_8, false), 0x04);
}

fn side(spreading_factor: u8, sync_word: u8) -> SideDetector {
    SideDetector {
        spreading_factor,
        sync_word,
    }
}

#[test]
fn side_table_follows_radiolib_checks() {
    // Madrid-like: main SF5 at 62.5 kHz, sides SF6/7/8
    let sides = [side(6, 0x2B), side(7, 0x2B), side(8, 0x12)];
    assert_eq!(
        side_table(&sides, 5, 62),
        Ok(SideTable::Write([0x60, 0x70, 0x80], [0x2B, 0x2B, 0x12]))
    );
    // at most 4 SFs between the main and a side detector
    assert_eq!(
        side_table(&[side(9, 0x2B)], 5, 125),
        Ok(SideTable::Write([0x90, 0, 0], [0x2B, 0, 0]))
    );
    assert_eq!(
        side_table(&[side(10, 0x2B)], 5, 125),
        Err(RadioError::InvalidConfiguration)
    );
    // main SF10 or more: two side detectors at most
    assert_eq!(
        side_table(&[side(11, 1), side(12, 1), side(13, 1)], 10, 125),
        Err(RadioError::InvalidConfiguration)
    );
    // detection factors times the bandwidth stay below 32000: SF11 and SF12
    // count 16 each, which only the wide 812/1000 kHz settings reach
    assert!(matches!(side_table(&sides, 5, 500), Ok(SideTable::Write(..))));
    let wide = [side(11, 1), side(12, 1)];
    assert!(matches!(side_table(&wide, 8, 812), Ok(SideTable::Write(..))));
    assert_eq!(side_table(&wide, 8, 1000), Err(RadioError::InvalidConfiguration));
    // above 500 kHz: two side detectors at most
    assert_eq!(
        side_table(&[side(6, 1), side(7, 1), side(8, 1)], 5, 812),
        Err(RadioError::InvalidConfiguration)
    );
    // every SF once
    assert_eq!(
        side_table(&[side(7, 1), side(7, 2)], 5, 125),
        Err(RadioError::InvalidConfiguration)
    );
    assert_eq!(
        side_table(&[side(6, 1); 4], 5, 125),
        Err(RadioError::InvalidConfiguration)
    );
    // a TX moved the main SF up to a side SF: parked, not rejected
    assert_eq!(side_table(&sides, 7, 62), Ok(SideTable::Park));
}

#[test]
fn side_detectors_are_written_after_every_set_rx() {
    let mut r = radio(Config::default());
    let m = mod_params(
        &r,
        SpreadingFactor::_5,
        Bandwidth::_62KHz,
        CodingRate::_4_5,
        869_618_000,
    );
    run(r.set_modulation_params(&m)).unwrap();
    assert_eq!(run(r.set_side_detectors(&[side(6, 0x2B), side(8, 0x12)], &m)), Ok(true));
    r.spi.ops.clear();
    run(r.set_lora_sync_word(0x1424)).unwrap(); // main detector 0x12
    for arm in 0..2 {
        r.spi.ops.clear();
        run(r.do_rx(RxMode::Continuous)).unwrap();
        // The RX path (and the DC-DC workaround after it) only the first
        // time: the chip keeps it
        let set_rx_path = |op: &Op| matches!(op, Op::Write(b) if b[..2] == [0x02, 0x01]);
        assert_eq!(r.spi.ops.iter().any(set_rx_path), arm == 0);
        // Nexus: the main sync word, then the side detectors, before SetRx;
        // the side detectors again after it
        assert_eq!(
            r.spi.ops[r.spi.ops.len() - 7..],
            [
                w(&[0x01, 0x1E]),
                w(&[0x02, 0x23, 0x12]),
                w(&[0x02, 0x24, 0x60, 0x80]),
                w(&[0x02, 0x25, 0x2B, 0x12]),
                w(&[0x02, 0x0C, 0xFF, 0xFF, 0xFF]),
                w(&[0x02, 0x24, 0x60, 0x80]),
                w(&[0x02, 0x25, 0x2B, 0x12]),
            ]
        );
    }

    // a TX at SF8 left the main SF at a side SF: RX arms without the table
    let m8 = mod_params(
        &r,
        SpreadingFactor::_8,
        Bandwidth::_62KHz,
        CodingRate::_4_5,
        869_618_000,
    );
    run(r.set_modulation_params(&m8)).unwrap();
    r.spi.ops.clear();
    run(r.do_rx(RxMode::Continuous)).unwrap();
    assert_eq!(r.spi.ops.last(), Some(&w(&[0x02, 0x0C, 0xFF, 0xFF, 0xFF])));

    // back on SF5 the table returns; cleared, it is gone
    run(r.set_modulation_params(&m)).unwrap();
    run(r.do_rx(RxMode::Continuous)).unwrap();
    assert_eq!(r.spi.ops.last(), Some(&w(&[0x02, 0x25, 0x2B, 0x12])));
    assert_eq!(run(r.set_side_detectors(&[], &m)), Ok(true));
    r.spi.ops.clear();
    run(r.do_rx(RxMode::Continuous)).unwrap();
    assert_eq!(r.spi.ops.last(), Some(&w(&[0x02, 0x0C, 0xFF, 0xFF, 0xFF])));

    // a table the chip cannot take is refused and the old one kept
    assert_eq!(
        run(r.set_side_detectors(&[side(10, 0x2B)], &m)),
        Err(RadioError::InvalidConfiguration)
    );
}

#[test]
fn packet_status_names_the_detector() {
    // GetLoraPacketStatus byte 5: the detector one-hot in bits 2..=5, RSSI
    // bits below it
    let cases = [
        (0x01 << 2, 0),
        (0x02 << 2, 1),
        (0x04 << 2 | 0x02, 2),
        (0x08 << 2 | 0x01, 3),
        // not one-hot: the main detector
        (0x00, 0),
        (0x03 << 2, 0),
    ];
    for (byte5, detector) in cases {
        let mut r = radio(Config::default());
        r.spi.respond(&[0x06, 0x00, 0x11, 0x10, 0xF8, 0xC8, 0x00, byte5]);
        run(r.get_rx_packet_status()).unwrap();
        assert_eq!(r.rx_detector(), detector, "byte5 0x{byte5:02X}");
    }
}

/// Nexus's FLRC profile: 650 kbps, CR 3/4, BT 0.5, 32-bit preamble, sync
/// word 2D 4B D4 93
fn flrc_650() -> FlrcParams {
    FlrcParams {
        bitrate_kbps: 650,
        coding_rate: FlrcCodingRate::ThreeQuarters,
        shaping: FlrcShaping::Bt0_5,
        preamble_bits: 32,
        sync_word: 0x2D4B_D493,
    }
}

#[test]
fn flrc_encodings_follow_radiolib() {
    for (kbps, code) in [
        (2600, 0),
        (2080, 1),
        (1300, 2),
        (1040, 3),
        (650, 4),
        (520, 5),
        (325, 6),
        (260, 7),
    ] {
        assert_eq!(flrc_bitrate_code(kbps), Ok(code));
    }
    assert_eq!(flrc_bitrate_code(1000), Err(RadioError::InvalidConfiguration));
    // 650 kbps (4), CR 3/4 (1) over BT 0.5 (5)
    assert_eq!(flrc_modulation_params(&flrc_650()), Ok([0x04, 0x15]));
    let uncoded = FlrcParams {
        bitrate_kbps: 2600,
        coding_rate: FlrcCodingRate::Uncoded,
        shaping: FlrcShaping::None,
        ..flrc_650()
    };
    assert_eq!(flrc_modulation_params(&uncoded), Ok([0x00, 0x20]));
    let half = FlrcParams {
        coding_rate: FlrcCodingRate::Half,
        shaping: FlrcShaping::Bt0_3,
        ..flrc_650()
    };
    assert_eq!(flrc_modulation_params(&half), Ok([0x04, 0x04]));
    // 32 bits -> 7, sync word 4 bytes -> 2; TX word 1, match word 1, variable
    // length, 2-byte CRC; 255-byte RX frames
    assert_eq!(flrc_packet_params(32, 255), Ok([0x1E, 0x49, 0x00, 0xFF]));
    // FLRC takes up to 511 bytes (FIFO streaming over 256)
    assert_eq!(flrc_packet_params(32, 511), Ok([0x1E, 0x49, 0x01, 0xFF]));
    assert_eq!(flrc_packet_params(32, 512), Err(RadioError::InvalidConfiguration));
    assert_eq!(flrc_packet_params(4, 10), Ok([0x02, 0x49, 0x00, 0x0A]));
    assert_eq!(flrc_packet_params(64, 10), Ok([0x3E, 0x49, 0x00, 0x0A]));
    assert_eq!(flrc_packet_params(30, 10), Err(RadioError::InvalidConfiguration));
    assert_eq!(flrc_packet_params(68, 10), Err(RadioError::InvalidConfiguration));
    assert_eq!(flrc_sync_word_params(0x2D4B_D493), [0x01, 0x2D, 0x4B, 0xD4, 0x93]);
    // RSSI 0xC8 << 1 | bit 2 of the flags byte: 401 half-dBm steps
    assert_eq!(flrc_rssi_raw(&[0, 10, 0xC8, 0, 0x04]), 401);
}

#[test]
fn flrc_switch_programs_the_modem_then_leaves_lora_alone() {
    let mut r = radio(Config::default());
    run(r.set_lora_sync_word(0x24B4)).unwrap();
    run(r.set_channel(869_525_000)).unwrap();
    r.spi.ops.clear();
    assert_eq!(run(r.set_flrc(Some(flrc_650()))), Ok(true));
    let mut expected = vec![w(&[0x02, 0x07, 0x05])];
    expected.extend(dcdc_writes(DCDC_RESET, Some(869_525_000)));
    expected.push(w(&[0x02, 0x48, 0x04, 0x15]));
    expected.extend(dcdc(Some(869_525_000)));
    expected.extend([
        w(&[0x02, 0x49, 0x1E, 0x49, 0x01, 0xFF]),
        w(&[0x02, 0x4C, 0x01, 0x2D, 0x4B, 0xD4, 0x93]),
    ]);
    assert_eq!(r.spi.ops, expected);

    // LoRa parameters now program FLRC: modulation, and the TX length
    let m = mod_params(
        &r,
        SpreadingFactor::_7,
        Bandwidth::_125KHz,
        CodingRate::_4_5,
        869_525_000,
    );
    let p = r.create_packet_params(16, false, 42, true, false, &m).unwrap();
    r.spi.ops.clear();
    run(r.set_modulation_params(&m)).unwrap();
    run(r.set_packet_params(&p)).unwrap();
    assert_eq!(r.spi.ops[0], w(&[0x02, 0x48, 0x04, 0x15]));
    assert_eq!(r.spi.ops.last(), Some(&w(&[0x02, 0x49, 0x1E, 0x49, 0x00, 0x2A])));

    // RX wakes the host for whole frames and the RX FIFO threshold (FIFO
    // streaming of frames over 256 bytes, FifoHigh at 32 bytes, set once):
    // no preamble or sync word interrupt (RX_FIFO 0, RX_DONE 18, TIMEOUT 21,
    // CRC 22)
    r.spi.ops.clear();
    run(r.set_irq_params(Some(RadioMode::Receive(RxMode::Continuous)))).unwrap();
    assert_eq!(
        r.spi.ops,
        [
            w(&[0x01, 0x1A, 0x04, 0x00, 0x00, 0x20]),
            w(&[0x01, 0x15, 0x05, 0x00, 0x64, 0x00, 0x01]),
        ]
    );
    r.spi.ops.clear();
    run(r.set_irq_params(Some(RadioMode::Receive(RxMode::Continuous)))).unwrap();
    assert!(r.spi.ops.is_empty());

    // RX arms without the LoRa sync word or side detectors
    assert_eq!(run(r.set_side_detectors(&[side(8, 0x12)], &m)), Ok(true));
    r.spi.ops.clear();
    run(r.do_rx(RxMode::Continuous)).unwrap();
    assert!(
        !r.spi
            .ops
            .iter()
            .any(|op| matches!(op, Op::Write(b) if b[..2] == [0x02, 0x23] || b[..2] == [0x02, 0x24]))
    );
    assert_eq!(r.spi.ops.last(), Some(&w(&[0x02, 0x0C, 0xFF, 0xFF, 0xFF])));

    // no LoRa-only commands meanwhile
    assert_eq!(run(r.set_lora_sync_word(0x1424)), Err(RadioError::InvalidRadioMode));
    assert_eq!(run(r.do_cad(&m)), Err(RadioError::InvalidRadioMode));

    // the packet status is FLRC's: RSSI only
    r.spi.ops.clear();
    r.spi.respond(&[0x04, 0x00, 0x00, 0x0A, 0xC8, 0x00, 0x04]);
    let status = run(r.get_rx_packet_status()).unwrap();
    assert_eq!(r.spi.ops[0], w(&[0x02, 0x4B]));
    assert_eq!(status.rssi.dbm(), -201);
    assert_eq!(run(r.get_rx_coding_rate()), Ok(None));
    assert_eq!(run(r.get_frequency_error(0)), Ok(None));

    // back to LoRa: packet type, then the main sync word again
    r.spi.ops.clear();
    assert_eq!(run(r.set_flrc(None)), Ok(true));
    assert_eq!(r.spi.ops[0], w(&[0x02, 0x07, 0x00]));
    assert_eq!(r.spi.ops.last(), Some(&w(&[0x02, 0x23, 0x2B])));
    r.spi.ops.clear();
    run(r.set_modulation_params(&m)).unwrap();
    assert_eq!(r.spi.ops[0], w(&[0x02, 0x20, 0x74, 0x10]));
}

#[test]
fn flrc_settings_the_chip_cannot_take_change_nothing() {
    let mut r = radio(Config::default());
    let bad = FlrcParams {
        bitrate_kbps: 1000,
        ..flrc_650()
    };
    assert_eq!(run(r.set_flrc(Some(bad))), Err(RadioError::InvalidConfiguration));
    let bad = FlrcParams {
        preamble_bits: 18,
        ..flrc_650()
    };
    assert_eq!(run(r.set_flrc(Some(bad))), Err(RadioError::InvalidConfiguration));
    assert!(r.spi.ops.is_empty());
}

#[test]
fn adsb_encodings_follow_radiolib() {
    // 2 Mbit/s, no shaping, 3076 kHz, full depth
    assert_eq!(ADSB_OOK_MODULATION, [0x00, 0x1E, 0x84, 0x80, 0, 0, 0]);
    assert_eq!(u32::from_be_bytes([0x00, 0x1E, 0x84, 0x80]), 2_000_000);
    // 16-bit preamble, fixed 11 bytes, CRC24 (3) over inverted Manchester (9)
    assert_eq!(ADSB_OOK_PACKET, [0x00, 0x10, 0x00, 0x00, 0x0B, 0x39]);
    // RadioLib `setOokDetectionThreshold`: 64 + level, 7 bits at 26:20
    assert_eq!(ook_detection_threshold(-85), 0x06B0_0000);
    assert_eq!(ook_detection_threshold(0), 0x0400_0000);
    // the RSSI plus 10 dB, truncated toward zero: -95.5 -> -85, -95 -> -85,
    // -100.5 -> -90
    assert_eq!(adsb_threshold_dbm(191), -85);
    assert_eq!(adsb_threshold_dbm(190), -85);
    assert_eq!(adsb_threshold_dbm(201), -90);
    // GetOokPacketStatus: the high level is byte 3 << 1 | bit 0 of byte 4
    assert_eq!(ook_rssi_high_raw(&[0, 11, 0xC8, 0x50, 0x05, 0]), 161);
}

#[test]
fn adsb_switch_programs_the_receiver_and_never_transmits() {
    const HZ: u32 = 1_090_000_000;
    let mut r = radio(Config::default());
    // calibration status, two DC-DC register reads, then the noise
    for _ in 0..3 {
        r.spi.respond(&STATUS_OK);
    }
    // 0x5F << 1 | 1 = 191: -95.5 dBm
    r.spi.respond(&[0x04, 0x00, 0x5F, 0x80]);
    assert_eq!(run(r.set_adsb(true)), Ok(true));

    let mut expected = vec![w(&[0x02, 0x07, 0x0A])];
    expected.extend(dcdc_writes(DCDC_RESET, None));
    expected.extend([
        // CalibFrontEnd (1090 + 2) / 4 = 273, LF path, then the carrier
        w(&[0x01, 0x23, 0x01, 0x11, 0, 0, 0, 0]),
        Op::Read(6),
        w(&[0x02, 0x00, 0x40, 0xF8, 0x14, 0x80]),
        w(&[0x02, 0x81, 0x00, 0x1E, 0x84, 0x80, 0x00, 0x00, 0x00]),
    ]);
    expected.extend(dcdc(Some(HZ)));
    expected.extend([
        w(&[0x02, 0x82, 0x00, 0x10, 0x00, 0x00, 0x0B, 0x39]),
        w(&[0x02, 0x83, 0x01, 0xFF, 0xF4, 0x09, 0x00, 0x00, 0x00, 0x00]),
        w(&[0x02, 0x84, 0x00, 0x00, 0x00, 0x00, 0x80]),
        w(&[0x02, 0x89, 0x00, 0x00, 0x00, 0x00]),
        w(&[0x02, 0x88, 0x02, 0x85, 0x0F, 0x00, 0x00]),
        // LF path, boost 7
        w(&[0x02, 0x01, 0x00, 0x07]),
    ]);
    expected.extend(dcdc(Some(HZ)));
    expected.extend([
        // manual gain 13
        w(&[0x02, 0x1A, 0x0D]),
        // RX, the noise, standby
        w(&[0x01, 0x16, 0xFF, 0xFF, 0xFF, 0xFF]),
        w(&[0x02, 0x0C, 0xFF, 0xFF, 0xFF]),
        w(&[0x02, 0x0B]),
        Op::Read(4),
        w(&[0x01, 0x28, 0x00]),
        // threshold -85 dBm: 64 - 85 = 0x6B at bits 26:20
        w(&[
            0x01, 0x05, 0xF3, 0x0E, 0x14, 0x07, 0xF0, 0x00, 0x00, 0x06, 0xB0, 0x00, 0x00,
        ]),
    ]);
    assert_eq!(r.spi.ops, expected);

    // LoRa parameters now program the same receiver
    let m = mod_params(&r, SpreadingFactor::_7, Bandwidth::_125KHz, CodingRate::_4_5, HZ);
    let p = r.create_packet_params(16, false, 255, true, false, &m).unwrap();
    r.spi.ops.clear();
    run(r.set_modulation_params(&m)).unwrap();
    run(r.set_packet_params(&p)).unwrap();
    assert_eq!(r.spi.ops[0], w(&[0x02, 0x81, 0x00, 0x1E, 0x84, 0x80, 0x00, 0x00, 0x00]));
    assert_eq!(
        r.spi.ops.last(),
        Some(&w(&[0x02, 0x82, 0x00, 0x10, 0x00, 0x00, 0x0B, 0x39]))
    );

    // only frames and failed CRCs wake the host
    r.spi.ops.clear();
    run(r.set_irq_params(Some(RadioMode::Receive(RxMode::Continuous)))).unwrap();
    // RX_DONE (18), TIMEOUT (21), CRC_ERROR (22): no preamble flag
    assert_eq!(r.spi.ops, [w(&[0x01, 0x15, r.config.irq_dio, 0x00, 0x64, 0x00, 0x00])]);

    // RX arms without LoRa sync words, on the boosted LF path set above,
    // which the chip keeps: not written again
    r.spi.ops.clear();
    run(r.do_rx(RxMode::Continuous)).unwrap();
    assert!(
        !r.spi
            .ops
            .iter()
            .any(|op| matches!(op, Op::Write(b) if b[..2] == [0x02, 0x01]))
    );
    assert!(
        !r.spi
            .ops
            .iter()
            .any(|op| matches!(op, Op::Write(b) if b[..2] == [0x02, 0x23]))
    );

    // the packet status is OOK's: the high level's RSSI
    r.spi.ops.clear();
    r.spi.respond(&[0x04, 0x00, 0x00, 0x0B, 0xC8, 0x50, 0x05, 0x00]);
    let status = run(r.get_rx_packet_status()).unwrap();
    assert_eq!(r.spi.ops[0], w(&[0x02, 0x87]));
    assert_eq!(status.rssi.dbm(), -81);
    assert_eq!(run(r.get_rx_coding_rate()), Ok(None));
    assert_eq!(run(r.get_frequency_error(0)), Ok(None));

    // never a transmission, nor another frequency, nor LoRa-only commands
    r.spi.ops.clear();
    assert_eq!(run(r.do_tx()), Err(RadioError::InvalidRadioMode));
    assert_eq!(run(r.set_tx_continuous_wave_mode()), Err(RadioError::InvalidRadioMode));
    assert_eq!(run(r.set_channel(869_525_000)), Err(RadioError::InvalidConfiguration));
    assert_eq!(run(r.set_lora_sync_word(0x24B4)), Err(RadioError::InvalidRadioMode));
    assert_eq!(run(r.do_cad(&m)), Err(RadioError::InvalidRadioMode));
    assert!(r.spi.ops.is_empty());
    // back to LoRa only through a reset
    assert_eq!(run(r.set_adsb(false)), Err(RadioError::InvalidRadioMode));
}

/// Review M-17.1 (Jenny, 2026-12-22): an ADS-B frame, good or with a bad
/// CRC, is read out and its interrupts cleared with the chip left in its
/// continuous receive, as RadioLib's `ADSB_Receive` (one `startReceive`,
/// then `readData` per frame): no SetRx, no standby.
#[test]
fn adsb_frames_are_read_while_rx_keeps_running() {
    const HZ: u32 = 1_090_000_000;
    let mut r = radio(Config::default());
    for _ in 0..3 {
        r.spi.respond(&STATUS_OK);
    }
    r.spi.respond(&[0x04, 0x00, 0x5F, 0x80]);
    run(r.set_adsb(true)).unwrap();
    let m = mod_params(&r, SpreadingFactor::_7, Bandwidth::_125KHz, CodingRate::_4_5, HZ);
    let p = r.create_packet_params(16, false, 255, true, false, &m).unwrap();
    let mode = RadioMode::Receive(RxMode::Continuous);
    run(r.do_rx(RxMode::Continuous)).unwrap();

    r.spi.ops.clear();
    // GetAndClearIrqStatus: RX_DONE; then the length (11) and the frame
    r.spi.respond(&[0x04, 0x00, 0x00, 0x04, 0x00, 0x00]);
    r.spi.respond(&[0x04, 0x00, 0x00, 0x0B]);
    r.spi.respond(&[0x8D; 11]);
    assert!(matches!(run(r.process_irq_event(mode, true)), Ok(Some(IrqState::Done))));
    let mut frame = [0u8; 255];
    assert_eq!(run(r.get_rx_payload(&p, &mut frame)), Ok(11));
    assert_eq!(frame[..11], [0x8D; 11]);
    // a bad CRC: the FIFO is dropped, nothing else
    r.spi.respond(&[0x04, 0x00, 0x00, 0x40, 0x00, 0x00]);
    assert!(matches!(
        run(r.process_irq_event(mode, true)),
        Err(RadioError::CrcError)
    ));

    let opcodes: Vec<[u8; 2]> = r
        .spi
        .ops
        .iter()
        .map(|op| match op {
            Op::Write(b) | Op::WriteRead(b, _) => [b[0], b[1]],
            Op::Read(_) => [0, 0],
        })
        .collect();
    assert!(opcodes.contains(&[0x01, 0x17]), "IRQs read and cleared");
    assert!(opcodes.contains(&[0x01, 0x1E]), "FIFO cleared");
    assert!(!opcodes.contains(&[0x02, 0x0C]), "no new SetRx");
    assert!(!opcodes.contains(&[0x01, 0x28]), "no standby");
}

#[test]
fn convolutional_coding_rate_replaces_the_configured_one() {
    let mut r = radio(Config {
        long_interleave: true,
        ..Default::default()
    });
    let m = mod_params(
        &r,
        SpreadingFactor::_7,
        Bandwidth::_125KHz,
        CodingRate::_4_5,
        869_525_000,
    );
    // C++ Nexus CONVOLUTIONAL: ON / 8 = 0x08, 9 = 0x09; nothing else
    assert!(!r.set_convolutional(0x07));
    assert!(!r.set_convolutional(10));
    for (raw, cr_byte) in [(0x08, 0x80), (0x09, 0x90), (0, 0x50)] {
        assert!(r.set_convolutional(raw));
        r.spi.ops.clear();
        run(r.set_modulation_params(&m)).unwrap();
        // SF7 BW125, then the coding rate over LDRO off; 0 is the configured
        // long-interleaved 4/5 again
        assert_eq!(r.spi.ops[0], w(&[0x02, 0x20, 0x74, cr_byte]));
    }
}

#[test]
fn a_raw_coding_rate_wins_over_the_configured_and_the_convolutional_one() {
    let mut r = radio(Config {
        long_interleave: true,
        ..Default::default()
    });
    let mut m = mod_params(
        &r,
        SpreadingFactor::_7,
        Bandwidth::_125KHz,
        CodingRate::_4_5,
        869_525_000,
    );
    assert!(r.set_convolutional(0x09));
    // 4 is 4/8 with the short interleaver, which `coding_rate` can't ask for
    // here; 0 leaves it to CONVOLUTIONAL
    for (raw, cr_byte) in [(4, 0x40), (7, 0x70), (8, 0x80), (0, 0x90)] {
        m.raw_coding_rate = raw;
        r.spi.ops.clear();
        run(r.set_modulation_params(&m)).unwrap();
        assert_eq!(r.spi.ops[0], w(&[0x02, 0x20, 0x74, cr_byte]));
    }
}

#[test]
fn settings_the_chip_holds_are_not_written_again() {
    let mut r = radio(Config::default());
    let m = mod_params(
        &r,
        SpreadingFactor::_5,
        Bandwidth::_62KHz,
        CodingRate::_4_5,
        869_618_000,
    );
    // (the first frequency calibrates, which forgets everything)
    run(r.set_channel(869_618_000)).unwrap();
    run(r.set_modulation_params(&m)).unwrap();
    run(r.set_irq_params(Some(RadioMode::Transmit))).unwrap();
    // the same again: nothing on the bus
    r.spi.ops.clear();
    run(r.set_modulation_params(&m)).unwrap();
    run(r.set_channel(869_618_000)).unwrap();
    run(r.set_irq_params(Some(RadioMode::Transmit))).unwrap();
    assert_eq!(r.spi.ops, []);
    // a change is written, with RadioLib's DC-DC workaround after it
    let m7 = mod_params(
        &r,
        SpreadingFactor::_7,
        Bandwidth::_62KHz,
        CodingRate::_4_5,
        869_618_000,
    );
    run(r.set_modulation_params(&m7)).unwrap();
    assert_eq!(r.spi.ops[0], w(&[0x02, 0x20, 0x73, 0x10]));
    assert!(r.spi.ops.len() > 1);
    // a packet type change forgets it all: written again
    run(r.set_flrc(Some(flrc_650()))).unwrap();
    run(r.set_flrc(None)).unwrap();
    r.spi.ops.clear();
    run(r.set_modulation_params(&m7)).unwrap();
    run(r.set_channel(869_618_000)).unwrap();
    assert_eq!(r.spi.ops[0], w(&[0x02, 0x20, 0x73, 0x10]));
    assert_eq!(r.spi.ops.last(), Some(&w(&[0x02, 0x00, 0x33, 0xD5, 0x51, 0x50])));
}

/// A frame over the FIFO's 256 bytes: the first 256 go in before SetTx, the
/// rest as the level shows room (at least a quarter FIFO, or what is left).
#[test]
fn a_long_frame_is_fed_into_the_tx_fifo_as_it_empties() {
    let mut r = radio(Config::default());
    let frame: Vec<u8> = (0..400u32).map(|i| i as u8).collect();
    run(r.set_payload(&frame)).unwrap();
    assert_eq!(r.spi.ops[0], w(&[0x01, 0x1F]));
    let mut first = vec![0x00, 0x02];
    first.extend_from_slice(&frame[..256]);
    assert_eq!(r.spi.ops[1], Op::Write(first));

    let mut r = radio(Config::default());
    r.spi.respond(&[0x04, 0x00, 0x00, 250]); // GetTxFifoLevel: 6 free, wait
    r.spi.respond(&[0x04, 0x00, 0x00, 100]); // 156 free: the last 144 fit
    run(r.feed_tx(&frame)).unwrap();
    let mut rest = vec![0x00, 0x02];
    rest.extend_from_slice(&frame[256..]);
    assert_eq!(
        r.spi.ops,
        [
            w(&[0x01, 0x1D]),
            Op::Read(4),
            w(&[0x01, 0x1D]),
            Op::Read(4),
            Op::Write(rest),
        ]
    );

    // a frame that fits needs nothing
    let mut r = radio(Config::default());
    run(r.feed_tx(&frame[..256])).unwrap();
    assert!(r.spi.ops.is_empty());
}

/// RxFifo fired: what has arrived is read while the frame comes in, then
/// get_rx_payload reads the rest after RxDone.
#[test]
fn a_long_frame_is_read_out_of_the_rx_fifo_as_it_arrives() {
    let mut r = radio(Config::default());
    let frame: Vec<u8> = (0..300u32).map(|i| (i * 7) as u8).collect();
    r.rx_streaming = true;
    r.spi.respond(&STATUS_OK); // no RxDone yet
    r.spi.respond(&[0x04, 0x00, 0x00, 200]); // GetRxFifoLevel: 200
    r.spi.respond(&frame[..200]);
    r.spi.respond(&[0x04, 0x00, 0x00, 0x04, 0x00, 0x00]); // RxDone
    r.spi.respond(&[0x04, 0x00, 0x00, 100]); // the rest: left for get_rx_payload
    let mut buf = [0u8; 511];
    run(r.drain_rx(&mut buf)).unwrap();
    assert_eq!(r.rx_have, 200);
    assert_eq!(
        r.spi.ops,
        [
            w(&[0x01, 0x14, 0xFF, 0x00]),
            Op::Read(6),
            w(&[0x01, 0x1C]),
            Op::Read(4),
            Op::WriteRead(vec![0x00, 0x01], 200),
            Op::Read(6),
            w(&[0x01, 0x1C]),
            Op::Read(4),
        ]
    );

    r.spi.ops.clear();
    r.spi.respond(&[0x04, 0x00, 0x01, 0x2C]); // GetRxPktLength: 300
    r.spi.respond(&frame[200..]);
    let p = PacketParams {
        preamble_length: 32,
        implicit_header: false,
        payload_length: 511,
        crc_on: true,
        iq_inverted: false,
    };
    assert_eq!(run(r.get_rx_payload(&p, &mut buf)), Ok(300));
    assert_eq!(buf[..300], frame[..]);
    assert_eq!(r.rx_have, 0);
    assert_eq!(
        r.spi.ops,
        [
            w(&[0x02, 0x12]),
            Op::Read(4),
            Op::WriteRead(vec![0x00, 0x01], 100),
            w(&[0x01, 0x1E]),
            w(&[0x01, 0x14, 0xFF, 0x00]),
        ]
    );

    // without the threshold firing, nothing is read early
    let mut r = radio(Config::default());
    run(r.drain_rx(&mut buf)).unwrap();
    assert!(r.spi.ops.is_empty());
}

#[cfg(feature = "gfsk")]
#[test]
fn gfsk_switch_programs_the_modem_then_leaves_lora_alone() {
    let mut r = radio(Config::default());
    run(r.set_lora_sync_word(0x24B4)).unwrap();
    run(r.set_channel(869_525_000)).unwrap();
    let gfsk = GfskParams {
        bitrate_bps: 50_000,
        deviation_hz: 25_000,
        rx_bandwidth_hz: 117_300,
        preamble_bits: 32,
        sync_word: 0x2D4B_D493,
    };

    // settings the chip can't take change nothing
    r.spi.ops.clear();
    let bad = GfskParams {
        bitrate_bps: 2_000_001,
        ..gfsk
    };
    assert_eq!(run(r.set_gfsk(Some(bad))), Err(RadioError::InvalidConfiguration));
    assert!(r.spi.ops.is_empty());

    assert_eq!(run(r.set_gfsk(Some(gfsk))), Ok(true));
    let mut expected = vec![w(&[0x02, 0x07, 0x02])];
    expected.extend(dcdc_writes(DCDC_RESET, Some(869_525_000)));
    // 50000 bit/s, no shaping, 119 kHz filter, 25000 Hz
    expected.push(w(&[0x02, 0x40, 0x00, 0x00, 0xC3, 0x50, 0x00, 83, 0x00, 0x61, 0xA8]));
    expected.extend(dcdc(Some(869_525_000)));
    expected.extend([
        w(&[0x02, 0x41, 0x00, 0x20, 0x10, 0x01, 0x00, 0xFF, 0xA0]),
        w(&[0x02, 0x43, 0x00, 0x00, 0x10, 0x21, 0x00, 0x00, 0x1D, 0x0F]),
        w(&[0x02, 0x44, 0x00, 0x00, 0x00, 0x00, 0x2D, 0x4B, 0xD4, 0x93, 0xA0]),
    ]);
    assert_eq!(r.spi.ops, expected);

    // LoRa parameters now only set the TX length
    let m = mod_params(
        &r,
        SpreadingFactor::_7,
        Bandwidth::_125KHz,
        CodingRate::_4_5,
        869_525_000,
    );
    let p = r.create_packet_params(16, false, 42, true, false, &m).unwrap();
    r.spi.ops.clear();
    run(r.set_modulation_params(&m)).unwrap();
    run(r.set_packet_params(&p)).unwrap();
    assert_eq!(r.spi.ops, [w(&[0x02, 0x41, 0x00, 0x20, 0x10, 0x01, 0x00, 0x2A, 0xA0])]);

    // whole frames only wake the host; no LoRa commands meanwhile
    r.spi.ops.clear();
    run(r.set_irq_params(Some(RadioMode::Receive(RxMode::Continuous)))).unwrap();
    assert_eq!(r.spi.ops, [w(&[0x01, 0x15, 0x05, 0x00, 0x64, 0x00, 0x00])]);
    assert_eq!(run(r.set_lora_sync_word(0x1424)), Err(RadioError::InvalidRadioMode));
    assert_eq!(run(r.do_cad(&m)), Err(RadioError::InvalidRadioMode));

    // the packet status is GFSK's: the average RSSI only
    r.spi.ops.clear();
    r.spi.respond(&[0x04, 0x00, 0x00, 0x0A, 0x50, 0x50, 0x04, 0x00]);
    let status = run(r.get_rx_packet_status()).unwrap();
    assert_eq!(r.spi.ops[0], w(&[0x02, 0x47]));
    assert_eq!(status.rssi.quarter_dbm(), -322);

    // back to LoRa: packet type, then the main sync word again
    r.spi.ops.clear();
    assert_eq!(run(r.set_gfsk(None)), Ok(true));
    assert_eq!(r.spi.ops[0], w(&[0x02, 0x07, 0x00]));
    assert_eq!(r.spi.ops.last(), Some(&w(&[0x02, 0x23, 0x2B])));
}

#[test]
fn gfsk_bit_rates_are_the_ones_an_sx126x_sends() {
    let bitrate = |bitrate_bps| {
        let params = gfsk_modulation_params(&GfskParams {
            bitrate_bps,
            deviation_hz: 25_000,
            rx_bandwidth_hz: 117_300,
            preamble_bits: 32,
            sync_word: 0,
        })
        .unwrap();
        u32::from_be_bytes([params[0], params[1], params[2], params[3]])
    };
    assert_eq!(bitrate(300_000), 300_029);
    assert_eq!(bitrate(260_000), 260_030);
    // these divide evenly
    assert_eq!(bitrate(250_000), 250_000);
    assert_eq!(bitrate(50_000), 50_000);
    assert_eq!(bitrate(4_800), 4_800);
    // past the SX126x's range as given
    assert_eq!(bitrate(300_001), 300_001);
    assert_eq!(bitrate(2_000_000), 2_000_000);
}
