// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Runtime radio detection, for boards whose module may carry different
//! chips (C++ `nrf52_promicro_diy_tcxo`, which probes RF95, SX1262, SX1268,
//! LLCC68, LR1121 and LR2021 in turn).
//!
//! [`probe`] resets the chip and asks each family who it is, in C++'s order;
//! [`AnyKind`] then drives whichever answered behind one `RadioKind`, so the
//! firmware keeps a single radio loop (one per chip would not fit the
//! nRF52840's flash). The SX127x (RF95) is not probed: OxiMesh does not
//! support it, by choice.

use embedded_hal::digital::{InputPin, OutputPin};
use embedded_hal_async::delay::DelayNs;
use embedded_hal_async::spi::SpiDevice;
use lora_phy::lr1110::Lr1110;
use lora_phy::lr2021::Lr2021;
use lora_phy::mod_params::{
    Bandwidth, CodingRate, ModulationParams, PacketParams, PacketStatus, RadioError, RadioMode,
    RxMode, SpreadingFactor,
};
use lora_phy::mod_traits::{InterfaceVariant, IrqState, RadioKind};
use lora_phy::sx126x::{Sx1262, Sx126x};

/// A chip [`probe`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chip {
    /// SX1261/SX1262/SX1268 or LLCC68: one command set.
    Sx126x,
    /// LR1121 (the LR11x0 C++ probes for on these boards).
    Lr1121,
    /// LR2021.
    Lr2021,
}

impl Chip {
    /// The name C++ logs.
    pub fn name(self) -> &'static str {
        match self {
            Chip::Sx126x => "SX126x",
            Chip::Lr1121 => "LR1121",
            Chip::Lr2021 => "LR2021",
        }
    }
}

/// Waits for BUSY low, up to `ms` milliseconds.
async fn wait_busy(busy: &mut impl InputPin, delay: &mut impl DelayNs, ms: u32) -> bool {
    for _ in 0..ms {
        if busy.is_low().unwrap_or(false) {
            return true;
        }
        delay.delay_ms(1).await;
    }
    false
}

/// Pulses NRESET and waits for the chip to come out of reset.
async fn reset(
    nreset: &mut impl OutputPin,
    busy: &mut impl InputPin,
    delay: &mut impl DelayNs,
) -> bool {
    let _ = nreset.set_low();
    delay.delay_ms(2).await;
    let _ = nreset.set_high();
    // RadioLib gives the LR2021 300 ms; the others are ready far sooner.
    delay.delay_ms(10).await;
    wait_busy(busy, delay, 300).await
}

/// SX126x: the version string at register 0x0320 (RadioLib
/// `SX126x::findChip`), "SX1261"/"SX1262"/"SX1268" or "LLCC68".
async fn is_sx126x(spi: &mut impl SpiDevice<u8>) -> bool {
    // ReadRegister 0x1D, address 0x0320, a status byte, then 16 bytes.
    let mut frame = [0u8; 20];
    frame[..3].copy_from_slice(&[0x1D, 0x03, 0x20]);
    if spi.transfer_in_place(&mut frame).await.is_err() {
        return false;
    }
    let text = &frame[4..];
    text.windows(5).any(|window| window == b"SX126") || text.windows(6).any(|w| w == b"LLCC68")
}

/// LR11x0: GetVersion (0x0101) answers `stat1, hw, type, fw major, minor`;
/// type 3 is an LR1121 (RadioLib `LR11x0::findChip`). An LR2021 answers the
/// same opcode with `stat1, stat2, 0x01, 0x18`, so byte 2 tells them apart.
async fn is_lr1121(
    spi: &mut impl SpiDevice<u8>,
    busy: &mut impl InputPin,
    delay: &mut impl DelayNs,
) -> bool {
    if spi.write(&[0x01, 0x01]).await.is_err() || !wait_busy(busy, delay, 10).await {
        return false;
    }
    let mut reply = [0u8; 5];
    spi.transfer_in_place(&mut reply).await.is_ok() && reply[2] == 0x03
}

/// Resets the chip and finds out which it is, in C++'s order. `None` when
/// nothing answered.
pub async fn probe<SPI, RST, BUSY, D>(
    spi: &mut SPI,
    nreset: &mut RST,
    busy: &mut BUSY,
    delay: &mut D,
) -> Option<Chip>
where
    SPI: SpiDevice<u8>,
    RST: OutputPin,
    BUSY: InputPin,
    D: DelayNs,
{
    // A fresh reset before each family, as RadioLib's begin() does: a
    // command the chip did not understand must not leave it confused.
    if reset(nreset, busy, delay).await && is_sx126x(spi).await {
        return Some(Chip::Sx126x);
    }
    if reset(nreset, busy, delay).await && is_lr1121(spi, busy, delay).await {
        return Some(Chip::Lr1121);
    }
    if reset(nreset, busy, delay).await
        && matches!(
            lora_phy::lr2021::lr2021_probe(spi, delay).await,
            Ok(Some(_))
        )
    {
        return Some(Chip::Lr2021);
    }
    None
}

/// The chip [`probe`] found, behind one `RadioKind`.
pub enum AnyKind<SPI, IV> {
    /// An SX126x.
    Sx126x(Sx126x<SPI, IV, Sx1262>),
    /// An LR1121 (the LR11x0 driver).
    Lr1121(Lr1110<SPI, IV>),
    /// An LR2021.
    Lr2021(Lr2021<SPI, IV>),
}

/// Forwards a method to the chip inside.
macro_rules! each {
    ($self:ident, $kind:ident => $call:expr) => {
        match $self {
            AnyKind::Sx126x($kind) => $call,
            AnyKind::Lr1121($kind) => $call,
            AnyKind::Lr2021($kind) => $call,
        }
    };
}

impl<SPI, IV> RadioKind for AnyKind<SPI, IV>
where
    SPI: SpiDevice<u8>,
    IV: InterfaceVariant,
{
    // The capabilities every one of the three chips has (the trait's
    // conservative defaults): no warm start, no timed single RX.

    async fn init_lora(&mut self, sync_word: u16) -> Result<(), RadioError> {
        each!(self, kind => kind.init_lora(sync_word).await)
    }

    async fn set_lora_sync_word(&mut self, sync_word: u16) -> Result<(), RadioError> {
        each!(self, kind => kind.set_lora_sync_word(sync_word).await)
    }

    fn create_modulation_params(
        &self,
        spreading_factor: SpreadingFactor,
        bandwidth: Bandwidth,
        coding_rate: CodingRate,
        frequency_in_hz: u32,
    ) -> Result<ModulationParams, RadioError> {
        each!(self, kind => kind.create_modulation_params(
            spreading_factor,
            bandwidth,
            coding_rate,
            frequency_in_hz,
        ))
    }

    fn create_packet_params(
        &self,
        preamble_length: u16,
        implicit_header: bool,
        payload_length: u16,
        crc_on: bool,
        iq_inverted: bool,
        modulation_params: &ModulationParams,
    ) -> Result<PacketParams, RadioError> {
        each!(self, kind => kind.create_packet_params(
            preamble_length,
            implicit_header,
            payload_length,
            crc_on,
            iq_inverted,
            modulation_params,
        ))
    }

    async fn reset(&mut self, delay: &mut impl DelayNs) -> Result<(), RadioError> {
        each!(self, kind => kind.reset(delay).await)
    }

    async fn ensure_ready(&mut self, mode: RadioMode) -> Result<(), RadioError> {
        each!(self, kind => kind.ensure_ready(mode).await)
    }

    async fn set_standby(&mut self) -> Result<(), RadioError> {
        each!(self, kind => kind.set_standby().await)
    }

    async fn set_sleep(
        &mut self,
        warm_start_if_possible: bool,
        delay: &mut impl DelayNs,
    ) -> Result<(), RadioError> {
        each!(self, kind => kind.set_sleep(warm_start_if_possible, delay).await)
    }

    async fn set_tx_rx_buffer_base_address(
        &mut self,
        tx_base_addr: usize,
        rx_base_addr: usize,
    ) -> Result<(), RadioError> {
        each!(self, kind => kind.set_tx_rx_buffer_base_address(tx_base_addr, rx_base_addr).await)
    }

    async fn set_tx_power_and_ramp_time(
        &mut self,
        output_power: i32,
        mdltn_params: Option<&ModulationParams>,
        is_tx_prep: bool,
    ) -> Result<(), RadioError> {
        each!(self, kind => kind
            .set_tx_power_and_ramp_time(output_power, mdltn_params, is_tx_prep)
            .await)
    }

    async fn set_modulation_params(
        &mut self,
        mdltn_params: &ModulationParams,
    ) -> Result<(), RadioError> {
        each!(self, kind => kind.set_modulation_params(mdltn_params).await)
    }

    async fn set_packet_params(&mut self, pkt_params: &PacketParams) -> Result<(), RadioError> {
        each!(self, kind => kind.set_packet_params(pkt_params).await)
    }

    async fn calibrate_image(&mut self, frequency_in_hz: u32) -> Result<(), RadioError> {
        each!(self, kind => kind.calibrate_image(frequency_in_hz).await)
    }

    async fn set_channel(&mut self, frequency_in_hz: u32) -> Result<(), RadioError> {
        each!(self, kind => kind.set_channel(frequency_in_hz).await)
    }

    async fn set_payload(&mut self, payload: &[u8]) -> Result<(), RadioError> {
        each!(self, kind => kind.set_payload(payload).await)
    }

    async fn do_tx(&mut self) -> Result<(), RadioError> {
        each!(self, kind => kind.do_tx().await)
    }

    async fn do_rx(&mut self, rx_mode: RxMode) -> Result<(), RadioError> {
        each!(self, kind => kind.do_rx(rx_mode).await)
    }

    async fn feed_tx(&mut self, payload: &[u8]) -> Result<(), RadioError> {
        each!(self, kind => kind.feed_tx(payload).await)
    }

    async fn drain_rx(&mut self, receiving_buffer: &mut [u8]) -> Result<(), RadioError> {
        each!(self, kind => kind.drain_rx(receiving_buffer).await)
    }

    async fn get_rx_payload(
        &mut self,
        rx_pkt_params: &PacketParams,
        receiving_buffer: &mut [u8],
    ) -> Result<u16, RadioError> {
        each!(self, kind => kind.get_rx_payload(rx_pkt_params, receiving_buffer).await)
    }

    async fn get_rx_packet_status(&mut self) -> Result<PacketStatus, RadioError> {
        each!(self, kind => kind.get_rx_packet_status().await)
    }

    async fn get_rssi(&mut self) -> Result<i16, RadioError> {
        each!(self, kind => kind.get_rssi().await)
    }

    async fn get_status(&mut self) -> Result<Option<u8>, RadioError> {
        each!(self, kind => RadioKind::get_status(kind).await)
    }

    async fn get_frequency_error(&mut self, bandwidth_hz: u32) -> Result<Option<i32>, RadioError> {
        each!(self, kind => kind.get_frequency_error(bandwidth_hz).await)
    }

    async fn get_rx_coding_rate(&mut self) -> Result<Option<u8>, RadioError> {
        each!(self, kind => kind.get_rx_coding_rate().await)
    }

    async fn set_side_detectors(
        &mut self,
        sides: &[lora_phy::mod_params::SideDetector],
        mdltn_params: &ModulationParams,
    ) -> Result<bool, RadioError> {
        each!(self, kind => kind.set_side_detectors(sides, mdltn_params).await)
    }

    fn rx_detector(&self) -> u8 {
        each!(self, kind => kind.rx_detector())
    }

    fn rx_no_crc(&self) -> bool {
        each!(self, kind => kind.rx_no_crc())
    }

    async fn set_flrc(
        &mut self,
        params: Option<lora_phy::mod_params::FlrcParams>,
    ) -> Result<bool, RadioError> {
        each!(self, kind => kind.set_flrc(params).await)
    }

    fn supports_flrc(&self) -> bool {
        each!(self, kind => kind.supports_flrc())
    }

    async fn set_gfsk(
        &mut self,
        params: Option<lora_phy::mod_params::GfskParams>,
    ) -> Result<bool, RadioError> {
        each!(self, kind => kind.set_gfsk(params).await)
    }

    fn supports_gfsk(&self) -> bool {
        each!(self, kind => kind.supports_gfsk())
    }

    fn set_convolutional(&mut self, raw: u8) -> bool {
        each!(self, kind => kind.set_convolutional(raw))
    }

    fn supports_convolutional(&self) -> bool {
        each!(self, kind => kind.supports_convolutional())
    }

    async fn set_adsb(&mut self, on: bool) -> Result<bool, RadioError> {
        each!(self, kind => kind.set_adsb(on).await)
    }

    fn supports_adsb(&self) -> bool {
        each!(self, kind => kind.supports_adsb())
    }

    async fn do_cad(&mut self, mdltn_params: &ModulationParams) -> Result<(), RadioError> {
        each!(self, kind => kind.do_cad(mdltn_params).await)
    }

    async fn do_cad_goto_rx(
        &mut self,
        mdltn_params: &ModulationParams,
        timeout_ms: u32,
    ) -> Result<(), RadioError> {
        each!(self, kind => kind.do_cad_goto_rx(mdltn_params, timeout_ms).await)
    }

    async fn set_irq_params(&mut self, radio_mode: Option<RadioMode>) -> Result<(), RadioError> {
        each!(self, kind => kind.set_irq_params(radio_mode).await)
    }

    async fn set_tx_continuous_wave_mode(&mut self) -> Result<(), RadioError> {
        each!(self, kind => kind.set_tx_continuous_wave_mode().await)
    }

    async fn await_irq(&mut self) -> Result<(), RadioError> {
        each!(self, kind => kind.await_irq().await)
    }

    async fn process_irq_event(
        &mut self,
        radio_mode: RadioMode,
        clear_interrupts: bool,
    ) -> Result<Option<IrqState>, RadioError> {
        each!(self, kind => kind.process_irq_event(radio_mode, clear_interrupts).await)
    }

    async fn get_irq_state(
        &mut self,
        radio_mode: RadioMode,
    ) -> Result<Option<IrqState>, RadioError> {
        each!(self, kind => kind.get_irq_state(radio_mode).await)
    }

    async fn clear_irq_status(&mut self) -> Result<(), RadioError> {
        each!(self, kind => kind.clear_irq_status().await)
    }
}

#[cfg(test)]
mod tests {
    use core::convert::Infallible;

    use embedded_hal::digital::{ErrorType as PinErrorType, InputPin, OutputPin};
    use embedded_hal_async::delay::DelayNs;
    use embedded_hal_async::spi::{ErrorType, Operation, SpiDevice};
    use futures::executor::block_on;

    use super::{probe, Chip};

    /// A scripted chip on the bus: answers the SX126x version-string read
    /// and the LR11x0/LR2021 GetVersion as the real one would.
    struct FakeChip {
        chip: Option<Chip>,
        version_asked: bool,
    }

    impl ErrorType for FakeChip {
        type Error = Infallible;
    }

    impl FakeChip {
        fn answer(&mut self, buffer: &mut [u8]) {
            if buffer.first() == Some(&0x1D) {
                buffer[4..].fill(0);
                if self.chip == Some(Chip::Sx126x) {
                    buffer[4..19].copy_from_slice(b"SX1262 V2D 2D02");
                }
                return;
            }
            if core::mem::take(&mut self.version_asked) {
                let reply: &[u8] = match self.chip {
                    Some(Chip::Lr1121) => &[0x04, 0x22, 0x03, 0x01, 0x01],
                    Some(Chip::Lr2021) => &[0x04, 0x00, 0x01, 0x18],
                    _ => &[0x00; 5],
                };
                let len = buffer.len().min(reply.len());
                buffer[..len].copy_from_slice(&reply[..len]);
            }
        }
    }

    impl SpiDevice<u8> for FakeChip {
        async fn transaction(
            &mut self,
            operations: &mut [Operation<'_, u8>],
        ) -> Result<(), Infallible> {
            for operation in operations {
                match operation {
                    Operation::Write(bytes) => self.version_asked = bytes == &[0x01, 0x01],
                    Operation::Read(buffer) => self.answer(buffer),
                    Operation::TransferInPlace(buffer) => self.answer(buffer),
                    Operation::Transfer(read, _) => self.answer(read),
                    Operation::DelayNs(_) => {}
                }
            }
            Ok(())
        }
    }

    struct Pin;

    impl PinErrorType for Pin {
        type Error = Infallible;
    }

    impl OutputPin for Pin {
        fn set_low(&mut self) -> Result<(), Infallible> {
            Ok(())
        }
        fn set_high(&mut self) -> Result<(), Infallible> {
            Ok(())
        }
    }

    /// BUSY: always ready.
    impl InputPin for Pin {
        fn is_high(&mut self) -> Result<bool, Infallible> {
            Ok(false)
        }
        fn is_low(&mut self) -> Result<bool, Infallible> {
            Ok(true)
        }
    }

    struct NoDelay;

    impl DelayNs for NoDelay {
        async fn delay_ns(&mut self, _ns: u32) {}
    }

    fn found(chip: Option<Chip>) -> Option<Chip> {
        let mut spi = FakeChip {
            chip,
            version_asked: false,
        };
        block_on(probe(&mut spi, &mut Pin, &mut Pin, &mut NoDelay))
    }

    #[test]
    fn each_chip_is_told_apart() {
        assert_eq!(found(Some(Chip::Sx126x)), Some(Chip::Sx126x));
        assert_eq!(found(Some(Chip::Lr1121)), Some(Chip::Lr1121));
        assert_eq!(found(Some(Chip::Lr2021)), Some(Chip::Lr2021));
        assert_eq!(found(None), None);
    }
}
