// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! `oximesh-radio` adapter over `lora-phy`.
//!
//! The board constructs a `lora-phy` radio kind (SX126x, LR11x0, LR2021, or
//! the one a runtime probe found) with its SPI device and board
//! `InterfaceVariant`. This adapter owns the `LoRa` instance and translates
//! our `oximesh-radio` vocabulary into `lora-phy` calls.
//!
//! `lora-phy` fixes TCXO, DCDC and RX-boost at construction time, so
//! [`Radio::configure`] is a no-op here; board setup belongs in the
//! `sx126x::Config` passed to [`MeshtasticRadio::new`].
//!
//! An FLRC link (LR2021) runs the chip in FLRC, with C++ Nexus's framing
//! ([`crate::flrc_frames`]): every packet whole in one frame behind a
//! header byte, so callers see the same packets as on LoRa.
//!
//! An FSK link (SX126x and LR2021, feature `gfsk`) runs the chip in GFSK on
//! C++ Nexus's wire format, the same on every chip; a packet is the frame.
//!
//! An ADS-B link (LR2021, feature `adsb`) runs the chip as a 1090 MHz
//! receiver: it hands over aircraft frames and refuses to transmit.

use embassy_futures::select::{select, Either};
use embedded_hal_async::delay::DelayNs;
use embedded_hal_async::spi::SpiDevice;
use lora_phy::mod_params::{
    Bandwidth, CodingRate, FlrcCodingRate as ChipFlrcCodingRate, FlrcParams as ChipFlrc,
    FlrcShaping, GfskParams as ChipGfsk, ModulationParams, PacketStatus, RadioError as LoraError,
    RxMode, SpreadingFactor,
};
use lora_phy::mod_traits::{InterfaceVariant, RadioKind};
use lora_phy::sx126x::{Config, Sx126x, Sx126xVariant};
use lora_phy::LoRa;
use oximesh_radio::{
    ChipMode, FlrcBt, FlrcCodingRate, GfskPulseShape, LinkConfig, LoRaParams, Modulation, Preamble,
    Radio, RadioCaps, RadioConfig, RadioError, RxInfo, SideDetector, SyncWord, TxRequest,
};

use crate::board_io::{set_busy_timeout_ms, BUSY_TIMEOUT_INIT_MS, BUSY_TIMEOUT_RUN_MS};
use crate::flrc_frames;
use crate::lora_support::{HYBRID_SYNCWORD, MESHTASTIC_SYNCWORD_LEGACY};
use crate::SYNCWORD_MESHTASTIC;

/// A LoRa radio driven through `lora-phy`.
pub struct MeshtasticRadio<RK, D>
where
    RK: RadioKind,
    D: DelayNs,
{
    lora: LoRa<RK, D>,
    /// Our own timer for the bounded interrupt waits (`lora` owns its own).
    delay: D,
    link: Option<LinkConfig>,
    sync_word: u16,
    power_map: fn(i8) -> i8,
    /// The link of the armed continuous receive, if one is armed.
    rx: Option<LinkConfig>,
    /// LR2021 side detectors handed to the chip, to label what they catch.
    sides: [SideDetector; 3],
    side_count: usize,
    /// The modem the chip runs.
    modem: ChipModem,
    /// The chip was reset and set up for LoRa by `recover` and nothing has
    /// run since: a modem change needs no second reset (review M-18).
    fresh: bool,
}

/// Extra time a chip gets past an operation's own length before it counts as
/// stuck (no interrupt).
const STUCK_SLACK_MS: u32 = 2_000;
/// Interrupts one operation may take before it counts as stuck: a chip whose
/// IRQ line stays high without a flag to clear would otherwise spin us.
const MAX_WAKES: u32 = 32;

impl<SPI, IV, C, D> MeshtasticRadio<Sx126x<SPI, IV, C>, D>
where
    SPI: SpiDevice<u8>,
    IV: InterfaceVariant,
    C: Sx126xVariant,
    D: DelayNs + Clone,
{
    /// Initializes an SX126x for Meshtastic traffic.
    ///
    /// `power_map` turns the wanted antenna power into the SX1262's own
    /// output for a board whose PA adds gain (C++ `limitPower`; the node's
    /// `chip_power`); its result is held to the chip's -9..=22 dBm. It is
    /// taken here rather than set afterwards: mutating the radio before it
    /// moves into its task kept an 11 KiB copy on the V3's boot stack.
    pub async fn new(
        spi: SPI,
        interface: IV,
        config: Config<C>,
        delay: D,
        power_map: fn(i8) -> i8,
    ) -> Result<Self, RadioError> {
        Self::from_kind(Sx126x::new(spi, interface, config), delay, power_map).await
    }
}

impl<RK, D> MeshtasticRadio<RK, D>
where
    RK: RadioKind,
    D: DelayNs + Clone,
{
    /// Initializes any `lora-phy` radio kind for Meshtastic traffic;
    /// `power_map` as in [`MeshtasticRadio::new`].
    pub async fn from_kind(
        kind: RK,
        delay: D,
        power_map: fn(i8) -> i8,
    ) -> Result<Self, RadioError> {
        set_busy_timeout_ms(BUSY_TIMEOUT_INIT_MS);
        let lora = LoRa::with_syncword(kind, MESHTASTIC_SYNCWORD_LEGACY, delay.clone()).await;
        set_busy_timeout_ms(BUSY_TIMEOUT_RUN_MS);
        let lora = lora.map_err(map_lora_error)?;

        Ok(Self {
            lora,
            delay,
            link: None,
            sync_word: SYNCWORD_MESHTASTIC,
            power_map,
            rx: None,
            sides: [SideDetector::default(); 3],
            side_count: 0,
            modem: ChipModem::Lora,
            fresh: false,
        })
    }

    /// Switches the receiver to the SX126x hybrid Meshtastic/MeshCore
    /// correlator.
    ///
    /// On SX126x this writes `0x14B4`; on LR11x0 `lora-phy` converts it to the
    /// legacy hybrid byte.
    pub async fn set_hybrid_sync(&mut self) -> Result<(), RadioError> {
        self.set_sync_word(HYBRID_SYNCWORD).await
    }

    /// Applies a raw 16-bit syncword.
    pub async fn set_sync_word(&mut self, sync_word: u16) -> Result<(), RadioError> {
        self.lora
            .set_lora_sync_word(sync_word)
            .await
            .map_err(map_lora_error)?;
        self.sync_word = sync_word;
        Ok(())
    }

    async fn ensure_sync_word(&mut self, sync_word: u16) -> Result<(), RadioError> {
        if sync_word != self.sync_word {
            self.set_sync_word(sync_word).await?;
        }
        Ok(())
    }

    fn modulation(&mut self, link: &LinkConfig) -> Result<ModulationParams, RadioError> {
        let params = match link.modulation {
            Modulation::Lora(params) => params,
            // The chip ignores the LoRa fields while it runs FSK, FLRC or ADS-B;
            // only the frequency counts.
            Modulation::Gfsk(_) | Modulation::Flrc(_) | Modulation::Adsb => LoRaParams {
                spreading_factor: 7,
                bandwidth_hz: 125_000,
                coding_rate: 5,
            },
        };
        let mut modulation = self
            .lora
            .create_modulation_params(
                spreading_factor(params.spreading_factor)?,
                bandwidth(params.bandwidth_hz)?,
                coding_rate(params.coding_rate)?,
                link.frequency_hz,
            )
            .map_err(map_lora_error)?;
        // A peer with its own LDRO rule (RNode) gets that rule's choice.
        if let Some(ldro) = link.packet.ldro {
            modulation.low_data_rate_optimize = u8::from(ldro);
        }
        if let Some(coding) = link.packet.tx_coding {
            modulation.raw_coding_rate = coding.chip_value();
        }
        Ok(modulation)
    }

    fn preamble_len(link: &LinkConfig) -> Result<u16, RadioError> {
        match (link.preamble, link.modulation) {
            (Preamble::LoraSymbols(len), _) => Ok(len),
            (Preamble::Bits(_), Modulation::Lora(_)) => Err(RadioError::Unsupported),
            (Preamble::Bits(bits), _) => Ok(bits),
        }
    }

    /// Puts the chip on `link`'s modem. A change of modem resets the chip
    /// and sets it up from scratch first, as C++ does (`fullBegin` before
    /// `beginFLRC`, and on the way back to LoRa); ADS-B the same way.
    async fn ensure_modem(&mut self, link: &LinkConfig) -> Result<(), RadioError> {
        let fresh = core::mem::take(&mut self.fresh);
        let want = chip_modem(link)?;
        if want == self.modem {
            return Ok(());
        }
        let supported = match want {
            ChipModem::Lora => true,
            ChipModem::Gfsk(_) => self.lora.supports_gfsk(),
            ChipModem::Flrc(_) => self.lora.supports_flrc(),
            ChipModem::Adsb => self.lora.supports_adsb(),
        };
        if !supported {
            return Err(RadioError::Unsupported);
        }
        self.rx = None;
        self.modem = ChipModem::Lora;
        if !fresh {
            set_busy_timeout_ms(BUSY_TIMEOUT_INIT_MS);
            let reset = self.lora.init().await;
            set_busy_timeout_ms(BUSY_TIMEOUT_RUN_MS);
            reset.map_err(map_lora_error)?;
        }
        match want {
            ChipModem::Lora => {}
            #[cfg(not(feature = "gfsk"))]
            ChipModem::Gfsk(_) => return Err(RadioError::Unsupported),
            #[cfg(feature = "gfsk")]
            ChipModem::Gfsk(params) => {
                self.lora
                    .set_gfsk(Some(params))
                    .await
                    .map_err(map_lora_error)?;
            }
            ChipModem::Flrc(params) => {
                self.lora
                    .set_flrc(Some(params))
                    .await
                    .map_err(map_lora_error)?;
            }
            #[cfg(feature = "adsb")]
            ChipModem::Adsb => {
                self.lora.set_adsb(true).await.map_err(map_lora_error)?;
            }
            #[cfg(not(feature = "adsb"))]
            ChipModem::Adsb => return Err(RadioError::Unsupported),
        }
        self.modem = want;
        Ok(())
    }

    /// Sends one chip frame and waits for it to leave.
    async fn transmit_frame(
        &mut self,
        frame: &[u8],
        request: &TxRequest,
        timeout_ms: u32,
    ) -> Result<(), RadioError> {
        let modulation = self.modulation(&request.link)?;
        let mut packet = self
            .lora
            .create_tx_packet_params(
                Self::preamble_len(&request.link)?,
                !request.link.packet.explicit_header,
                request.link.packet.crc,
                request.link.packet.invert_iq,
                &modulation,
            )
            .map_err(map_lora_error)?;

        self.lora
            .prepare_for_tx(
                &modulation,
                &mut packet,
                i32::from((self.power_map)(request.power_dbm).clamp(-9, 22)),
                frame,
            )
            .await
            .map_err(map_lora_error)?;
        self.lora.start_tx().await.map_err(map_lora_error)?;
        // A frame over the chip's buffer streams in as it goes out.
        self.lora.feed_tx(frame).await.map_err(map_lora_error)?;
        for _ in 0..MAX_WAKES {
            self.wait_irq_for(timeout_ms).await?;
            if self.lora.service_tx().await.map_err(map_lora_error)? {
                return Ok(());
            }
        }
        Err(RadioError::Stuck)
    }

    /// An FLRC packet: whole, in one frame behind its header.
    async fn transmit_flrc(
        &mut self,
        packet: &[u8],
        request: &TxRequest,
        timeout_ms: u32,
    ) -> Result<(), RadioError> {
        let mut frame = [0u8; flrc_frames::MAX_FRAME];
        let len = flrc_frames::frame(packet, &mut frame).ok_or(RadioError::InvalidConfiguration)?;
        self.transmit_frame(&frame[..len], request, timeout_ms)
            .await
    }
}

/// The modem the chip runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChipModem {
    Lora,
    Gfsk(ChipGfsk),
    Flrc(ChipFlrc),
    /// ADS-B receive on 1090 MHz.
    Adsb,
}

/// Whether a continuous receive stays armed after a frame (`error` `None`)
/// or a failed one. ADS-B does, for good frames and bad CRCs alike: the
/// LR2021 stays in continuous RX once the frame is read out of the FIFO
/// and the interrupts are cleared, as RadioLib's `ADSB_Receive` arms once
/// and only calls `readData` per frame (review M-17.1, Jenny, 2026-12-22).
/// LoRa, FSK and FLRC re-arm after every frame, and every other failure
/// re-arms.
fn keeps_listening(modem: ChipModem, error: Option<&LoraError>) -> bool {
    modem == ChipModem::Adsb
        && matches!(
            error,
            None | Some(LoraError::CrcError | LoraError::HeaderError)
        )
}

/// The modem `link` needs, with the chip's FSK or FLRC settings.
fn chip_modem(link: &LinkConfig) -> Result<ChipModem, RadioError> {
    let params = match link.modulation {
        Modulation::Flrc(params) => params,
        Modulation::Adsb if cfg!(feature = "adsb") => return Ok(ChipModem::Adsb),
        Modulation::Gfsk(params) if cfg!(feature = "gfsk") => return chip_gfsk(link, params),
        Modulation::Gfsk(_) | Modulation::Adsb => return Err(RadioError::Unsupported),
        Modulation::Lora(_) => return Ok(ChipModem::Lora),
    };
    let (Preamble::Bits(preamble_bits), SyncWord::Flrc(sync_word)) =
        (link.preamble, link.sync_word)
    else {
        return Err(RadioError::InvalidConfiguration);
    };
    let bitrate_kbps =
        u16::try_from(params.bitrate_bps / 1000).map_err(|_| RadioError::InvalidConfiguration)?;
    Ok(ChipModem::Flrc(ChipFlrc {
        bitrate_kbps,
        coding_rate: match params.coding_rate {
            FlrcCodingRate::Half => ChipFlrcCodingRate::Half,
            FlrcCodingRate::ThreeQuarter => ChipFlrcCodingRate::ThreeQuarters,
            FlrcCodingRate::One => ChipFlrcCodingRate::Uncoded,
        },
        shaping: match params.bt {
            FlrcBt::Off => FlrcShaping::None,
            FlrcBt::Bt0_3 => FlrcShaping::Bt0_3,
            FlrcBt::Bt0_5 => FlrcShaping::Bt0_5,
        },
        preamble_bits,
        sync_word,
    }))
}

/// The chip's settings for an FSK link: no pulse shaping, Nexus's wire format.
fn chip_gfsk(
    link: &LinkConfig,
    params: oximesh_radio::GfskParams,
) -> Result<ChipModem, RadioError> {
    let (Preamble::Bits(preamble_bits), SyncWord::Gfsk(sync_word), GfskPulseShape::None) =
        (link.preamble, link.sync_word, params.pulse_shape)
    else {
        return Err(RadioError::InvalidConfiguration);
    };
    Ok(ChipModem::Gfsk(ChipGfsk {
        bitrate_bps: params.bitrate_bps,
        deviation_hz: params.frequency_deviation_hz,
        rx_bandwidth_hz: params.rx_bandwidth_hz,
        preamble_bits,
        sync_word,
    }))
}

/// ADS-B's bit rate (RadioLib's example: 2000 kbit/s).
const ADSB_BITRATE_BPS: u32 = 2_000_000;

impl<RK, D> MeshtasticRadio<RK, D>
where
    RK: RadioKind,
    D: DelayNs + Clone,
{
    async fn receive_info(
        &mut self,
        len: u16,
        status: PacketStatus,
        link: &LinkConfig,
    ) -> Result<RxInfo, RadioError> {
        let bitrate_bps = match link.modulation {
            Modulation::Flrc(params) => Some(params.bitrate_bps),
            Modulation::Adsb => Some(ADSB_BITRATE_BPS),
            Modulation::Gfsk(params) => Some(params.bitrate_bps),
            Modulation::Lora(_) => None,
        };
        if let Some(bitrate_bps) = bitrate_bps {
            // FSK, FLRC and ADS-B report RSSI only.
            return Ok(RxInfo {
                len: usize::from(len),
                rssi_dbm: status.rssi.dbm(),
                snr_q4: None,
                frequency_error_hz: None,
                coding_rate: None,
                bitrate_bps: Some(bitrate_bps),
                sync_word: link.sync_word,
                frequency_hz: link.frequency_hz,
                spreading_factor: None,
                detector: 0,
                no_crc: false,
            });
        }
        let bandwidth_hz = link.bandwidth_hz().unwrap_or(125_000);
        let frequency_error_hz = self
            .lora
            .get_frequency_error(bandwidth_hz)
            .await
            .ok()
            .flatten();
        let coding_rate = self.lora.get_rx_coding_rate().await.ok().flatten();
        // A side detector's frame came in at its SF and sync word.
        let detector = self.lora.rx_detector();
        let side = usize::from(detector)
            .checked_sub(1)
            .and_then(|index| self.sides[..self.side_count].get(index));

        Ok(RxInfo {
            len: usize::from(len),
            rssi_dbm: status.rssi.dbm(),
            snr_q4: Some(status.snr.quarter_db()),
            frequency_error_hz,
            coding_rate,
            bitrate_bps: None,
            sync_word: side.map_or(link.sync_word, |side| {
                SyncWord::Lora(oximesh_radio::lora_sync_register(side.sync_byte))
            }),
            frequency_hz: link.frequency_hz,
            spreading_factor: side
                .map(|side| side.spreading_factor)
                .or(link.spreading_factor()),
            detector,
            no_crc: self.lora.rx_no_crc(),
        })
    }

    /// Waits up to `ms` for the interrupt line; `Stuck` when it stays low.
    /// Only the pin wait and a timer are raced, so nothing is cut mid-SPI.
    async fn wait_irq_for(&mut self, ms: u32) -> Result<(), RadioError> {
        let Self { lora, delay, .. } = self;
        match select(lora.wait_for_irq(), delay.delay_ms(ms)).await {
            Either::First(result) => result.map_err(map_lora_error),
            Either::Second(()) => Err(RadioError::Stuck),
        }
    }

    fn rx_packet(
        &mut self,
        link: &LinkConfig,
        modulation: &ModulationParams,
    ) -> Result<lora_phy::mod_params::PacketParams, RadioError> {
        self.lora
            .create_rx_packet_params(
                Self::preamble_len(link)?,
                !link.packet.explicit_header,
                // FLRC: up to a long frame; every other modem: 255.
                match link.modulation {
                    Modulation::Flrc(_) => flrc_frames::MAX_FRAME as u16,
                    _ => u16::from(u8::MAX),
                },
                link.packet.crc,
                link.packet.invert_iq,
                modulation,
            )
            .map_err(map_lora_error)
    }
}

impl<RK, D> Radio for MeshtasticRadio<RK, D>
where
    RK: RadioKind,
    D: DelayNs + Clone,
{
    type Error = RadioError;

    fn capabilities(&self) -> RadioCaps {
        RadioCaps {
            lora: true,
            gfsk: self.lora.supports_gfsk(),
            flrc: self.lora.supports_flrc(),
            adsb: cfg!(feature = "adsb") && self.lora.supports_adsb(),
            convolutional: self.lora.supports_convolutional(),
            frequency_error: true,
            rx_coding_rate: true,
        }
    }

    async fn configure(&mut self, _config: &RadioConfig) -> Result<(), Self::Error> {
        // TCXO/DCDC/RX-boost are construction-time settings in lora-phy.
        Ok(())
    }

    async fn set_link(&mut self, link: &LinkConfig) -> Result<(), Self::Error> {
        // A link the chip cannot do is refused here, and the old one stays:
        // found only at the next arm, it left the node deaf.
        self.modulation(link)?;
        self.ensure_modem(link).await?;
        if self.link != Some(*link) {
            // A new link needs a new arm.
            self.rx = None;
        }
        if self.modem == ChipModem::Lora {
            let sync = link.lora_sync_word().ok_or(RadioError::Unsupported)?;
            if sync != self.sync_word {
                // A new word goes through standby.
                self.rx = None;
            }
            self.ensure_sync_word(sync).await?;
        }
        self.link = Some(*link);
        Ok(())
    }

    async fn transmit(
        &mut self,
        frame: &[u8],
        request: &TxRequest,
        timeout_ms: u32,
    ) -> Result<(), Self::Error> {
        self.rx = None;
        // ADS-B is receive only: nothing goes out on 1090 MHz.
        if request.link.modulation == Modulation::Adsb {
            return Err(RadioError::Unsupported);
        }
        self.ensure_modem(&request.link).await?;
        if self.modem == ChipModem::Lora {
            let sync = request
                .link
                .lora_sync_word()
                .ok_or(RadioError::Unsupported)?;
            self.ensure_sync_word(sync).await?;
        }
        self.link = Some(request.link);
        if matches!(self.modem, ChipModem::Flrc(_)) {
            return self.transmit_flrc(frame, request, timeout_ms).await;
        }
        self.transmit_frame(frame, request, timeout_ms).await
    }

    async fn set_convolutional(&mut self, raw: u8) -> Result<bool, Self::Error> {
        if !self.lora.set_convolutional(raw) {
            return Ok(false);
        }
        // The next arm or send programs it (C++ reconfigures and restarts RX).
        self.rx = None;
        Ok(true)
    }

    async fn set_side_detectors(&mut self, sides: &[SideDetector]) -> Result<bool, Self::Error> {
        let mut table = [lora_phy::mod_params::SideDetector::default(); 3];
        let Some(table) = table.get_mut(..sides.len()) else {
            return Err(RadioError::InvalidConfiguration);
        };
        for (slot, side) in table.iter_mut().zip(sides) {
            *slot = lora_phy::mod_params::SideDetector {
                spreading_factor: side.spreading_factor,
                sync_word: side.sync_byte,
            };
        }
        let link = self.link.ok_or(RadioError::InvalidConfiguration)?;
        let modulation = self.modulation(&link)?;
        let supported = self
            .lora
            .set_side_detectors(table, &modulation)
            .await
            .map_err(map_lora_error)?;
        self.side_count = 0;
        if supported {
            // At most 3: `table` held them.
            self.sides[..sides.len()].copy_from_slice(sides);
            self.side_count = sides.len();
        }
        Ok(supported)
    }

    async fn start_receive(&mut self) -> Result<(), Self::Error> {
        self.rx = None;
        let link = self.link.ok_or(RadioError::InvalidConfiguration)?;
        // A recovered chip is back on LoRa.
        self.ensure_modem(&link).await?;
        let modulation = self.modulation(&link)?;
        let packet = self.rx_packet(&link, &modulation)?;
        self.lora
            .start_receive(RxMode::Continuous, &modulation, &packet)
            .await
            .map_err(map_lora_error)?;
        self.rx = Some(link);
        Ok(())
    }

    fn receiving(&self) -> bool {
        self.rx.is_some()
    }

    fn header_seen(&self) -> bool {
        self.lora.header_seen()
    }

    async fn wait_irq(&mut self) -> Result<(), Self::Error> {
        self.lora.wait_for_irq().await.map_err(map_lora_error)
    }

    async fn service_receive(&mut self, buffer: &mut [u8]) -> Result<Option<RxInfo>, Self::Error> {
        let link = self.rx.ok_or(RadioError::InvalidConfiguration)?;
        let modulation = self.modulation(&link)?;
        let packet = self.rx_packet(&link, &modulation)?;
        match self.lora.service_rx(&packet, buffer).await {
            Ok(Some((len, status))) => {
                // LoRa, FSK and FLRC are re-armed fresh for the next frame: a
                // chip that left RX after this one must not stay deaf
                // unnoticed. ADS-B keeps listening.
                if !keeps_listening(self.modem, None) {
                    self.rx = None;
                }
                if !matches!(self.modem, ChipModem::Flrc(_)) {
                    return Ok(Some(self.receive_info(len, status, &link).await?));
                }
                let frame = buffer.get(..usize::from(len)).ok_or(RadioError::Corrupt)?;
                let whole = flrc_frames::packet_len(frame).ok_or(RadioError::Corrupt)?;
                buffer.copy_within(1..=whole, 0);
                let info = self.receive_info(len, status, &link).await?;
                Ok(Some(RxInfo { len: whole, ..info }))
            }
            Ok(None) => Ok(None),
            Err(error) => {
                if !keeps_listening(self.modem, Some(&error)) {
                    self.rx = None;
                }
                Err(map_lora_error(error))
            }
        }
    }

    async fn receive_after_cad(
        &mut self,
        buffer: &mut [u8],
        timeout_ms: u32,
    ) -> Result<Option<RxInfo>, Self::Error> {
        self.rx = None;
        let link = self.link.ok_or(RadioError::InvalidConfiguration)?;
        // CAD is LoRa only: on FSK and FLRC the caller checks the RSSI instead.
        if self.modem != ChipModem::Lora {
            return Err(RadioError::Unsupported);
        }
        let modulation = self.modulation(&link)?;
        let packet = self.rx_packet(&link, &modulation)?;
        let timeout_ms = timeout_ms.max(1);
        let listen = RxMode::SingleMs(timeout_ms);

        self.lora
            .start_cad_handoff(listen, &modulation, &packet, timeout_ms)
            .await
            .map_err(map_lora_error)?;
        // The CAD itself lasts a few symbols: 2.1 s for 4 at SF12/BW7.8,
        // past the plain slack (review M-17). Eight symbols plus the slack.
        let symbol_ms = link
            .spreading_factor()
            .zip(link.bandwidth_hz())
            .map_or(0, |(sf, hz)| (1u32 << sf) * 1000 / hz.max(1));
        let cad_ms = STUCK_SLACK_MS + 8 * symbol_ms;
        let mut detected = false;
        for _ in 0..MAX_WAKES {
            self.wait_irq_for(cad_ms).await?;
            match self
                .lora
                .service_cad(listen)
                .await
                .map_err(map_lora_error)?
            {
                Some(false) => return Ok(None),
                Some(true) => {
                    detected = true;
                    break;
                }
                None => {}
            }
        }
        if !detected {
            return Err(RadioError::Stuck);
        }
        for _ in 0..MAX_WAKES {
            self.wait_irq_for(timeout_ms + STUCK_SLACK_MS).await?;
            match self.lora.service_rx(&packet, buffer).await {
                Ok(Some((len, status))) => {
                    return Ok(Some(self.receive_info(len, status, &link).await?));
                }
                Ok(None) => {}
                Err(error) => return Err(map_lora_error(error)),
            }
        }
        Err(RadioError::Stuck)
    }

    async fn sleep(&mut self) -> Result<(), Self::Error> {
        self.rx = None;
        self.fresh = false;
        // Warm sleep keeps the channel configuration, matching the C++ path.
        self.lora.sleep(true).await.map_err(map_lora_error)
    }

    async fn recover(&mut self) -> Result<(), Self::Error> {
        self.rx = None;
        // Hardware reset, then the whole set-up again (TCXO, regulator, RF
        // switch, packet type, sync word, calibration), as C++ reinitChip.
        set_busy_timeout_ms(BUSY_TIMEOUT_INIT_MS);
        let result = self.lora.init().await;
        set_busy_timeout_ms(BUSY_TIMEOUT_RUN_MS);
        // The chip is on LoRa again; the next arm or send puts FSK, FLRC
        // or ADS-B back, without resetting it a second time.
        self.modem = ChipModem::Lora;
        self.fresh = result.is_ok();
        result.map_err(map_lora_error)
    }

    async fn instant_rssi(&mut self) -> Result<Option<i16>, Self::Error> {
        self.lora.get_rssi().await.map(Some).map_err(map_lora_error)
    }

    async fn chip_mode(&mut self) -> Result<Option<ChipMode>, Self::Error> {
        let Some(status) = self.lora.get_status().await.map_err(map_lora_error)? else {
            return Ok(None);
        };
        // Status bits 6:4 (SX126x datasheet 13.5.1).
        Ok(Some(match (status >> 4) & 0x07 {
            2 | 3 => ChipMode::Standby,
            4 => ChipMode::Synth,
            5 => ChipMode::Rx,
            6 => ChipMode::Tx,
            _ => ChipMode::Unknown,
        }))
    }
}

fn spreading_factor(value: u8) -> Result<SpreadingFactor, RadioError> {
    match value {
        5 => Ok(SpreadingFactor::_5),
        6 => Ok(SpreadingFactor::_6),
        7 => Ok(SpreadingFactor::_7),
        8 => Ok(SpreadingFactor::_8),
        9 => Ok(SpreadingFactor::_9),
        10 => Ok(SpreadingFactor::_10),
        11 => Ok(SpreadingFactor::_11),
        12 => Ok(SpreadingFactor::_12),
        _ => Err(RadioError::InvalidConfiguration),
    }
}

fn bandwidth(value: u32) -> Result<Bandwidth, RadioError> {
    match value {
        7810 => Ok(Bandwidth::_7KHz),
        10_420 => Ok(Bandwidth::_10KHz),
        15_630 => Ok(Bandwidth::_15KHz),
        20_830 => Ok(Bandwidth::_20KHz),
        31_250 => Ok(Bandwidth::_31KHz),
        41_670 => Ok(Bandwidth::_41KHz),
        62_500 => Ok(Bandwidth::_62KHz),
        125_000 => Ok(Bandwidth::_125KHz),
        250_000 => Ok(Bandwidth::_250KHz),
        500_000 => Ok(Bandwidth::_500KHz),
        203_125 => Ok(Bandwidth::_203KHz),
        406_250 => Ok(Bandwidth::_406KHz),
        812_500 => Ok(Bandwidth::_812KHz),
        1_000_000 => Ok(Bandwidth::_1000KHz),
        _ => Err(RadioError::InvalidConfiguration),
    }
}

fn coding_rate(value: u8) -> Result<CodingRate, RadioError> {
    match value {
        5 => Ok(CodingRate::_4_5),
        6 => Ok(CodingRate::_4_6),
        7 => Ok(CodingRate::_4_7),
        8 => Ok(CodingRate::_4_8),
        _ => Err(RadioError::InvalidConfiguration),
    }
}

/// lora-phy error names for the logs (`{:?}` prints no values on nRF).
static LORA_ERROR_NAMES: [&str; 13] = [
    "SPI",
    "Reset",
    "RF switch",
    "BUSY held",
    "IRQ",
    "DIO1",
    "invalid mode",
    "command failed, stat1",
    "invalid base address",
    "payload size",
    "invalid config",
    "sync word",
    "unsupported",
];

/// Notes a lora-phy failure (not an ordinary receive outcome) by name and
/// value for the logs.
fn note_lora_error(error: &LoraError) {
    let (index, detail) = match *error {
        LoraError::SPI => (0, 0),
        LoraError::Reset | LoraError::ResetNeeded => (1, 0),
        LoraError::RfSwitchRx | LoraError::RfSwitchTx => (2, 0),
        LoraError::Busy => (3, 0),
        LoraError::Irq => (4, 0),
        LoraError::DIO1 => (5, 0),
        LoraError::InvalidRadioMode => (6, 0),
        LoraError::OpError(stat1) => (7, u32::from(stat1)),
        LoraError::InvalidBaseAddress(a, b) => (8, ((a as u32) << 16) | (b as u32 & 0xFFFF)),
        LoraError::PayloadSizeUnexpected(n) => (9, n as u32),
        LoraError::PayloadSizeMismatch(a, b) => (9, ((a as u32) << 16) | (b as u32 & 0xFFFF)),
        LoraError::InvalidConfiguration
        | LoraError::UnavailableSpreadingFactor
        | LoraError::UnavailableBandwidth
        | LoraError::InvalidBandwidthForFrequency
        | LoraError::InvalidSF6ExplicitHeaderRequest
        | LoraError::InvalidOutputPowerForFrequency => (10, 0),
        LoraError::InvalidSyncWord => (11, 0),
        LoraError::DutyCycleUnsupported
        | LoraError::TimedSingleRxUnsupported
        | LoraError::RngUnsupported => (12, 0),
        LoraError::TransmitTimeout
        | LoraError::ReceiveTimeout
        | LoraError::CrcError
        | LoraError::HeaderError => return,
    };
    oximesh_radio::health::note_driver_error(&LORA_ERROR_NAMES[index], detail);
}

fn map_lora_error(error: LoraError) -> RadioError {
    note_lora_error(&error);
    match error {
        // lora-phy reports Busy only when a BUSY wait failed (BoundedBusy
        // gave up on a chip that holds it).
        LoraError::Busy => RadioError::Stuck,
        LoraError::TransmitTimeout | LoraError::ReceiveTimeout => RadioError::Timeout,
        LoraError::CrcError | LoraError::HeaderError => RadioError::Corrupt,
        LoraError::DutyCycleUnsupported
        | LoraError::TimedSingleRxUnsupported
        | LoraError::RngUnsupported => RadioError::Unsupported,
        LoraError::InvalidConfiguration
        | LoraError::InvalidRadioMode
        | LoraError::InvalidSyncWord
        | LoraError::UnavailableSpreadingFactor
        | LoraError::UnavailableBandwidth
        | LoraError::InvalidBandwidthForFrequency
        | LoraError::InvalidSF6ExplicitHeaderRequest
        | LoraError::InvalidOutputPowerForFrequency
        | LoraError::PayloadSizeUnexpected(_)
        | LoraError::PayloadSizeMismatch(_, _) => RadioError::InvalidConfiguration,
        LoraError::SPI
        | LoraError::Reset
        | LoraError::ResetNeeded
        | LoraError::RfSwitchRx
        | LoraError::RfSwitchTx
        | LoraError::Irq
        | LoraError::DIO1
        | LoraError::OpError(_)
        | LoraError::InvalidBaseAddress(_, _) => RadioError::Bus,
    }
}

#[cfg(test)]
mod tests {
    use lora_phy::mod_params::RadioError as LoraError;
    use oximesh_radio::RadioError;

    use super::{
        bandwidth, coding_rate, keeps_listening, map_lora_error, spreading_factor, ChipModem,
    };

    /// Review M-17.1: ADS-B keeps its continuous receive across frames.
    #[test]
    fn only_adsb_keeps_listening_after_a_frame() {
        assert!(keeps_listening(ChipModem::Adsb, None));
        assert!(keeps_listening(ChipModem::Adsb, Some(&LoraError::CrcError)));
        assert!(!keeps_listening(ChipModem::Adsb, Some(&LoraError::SPI)));
        assert!(!keeps_listening(ChipModem::Adsb, Some(&LoraError::Busy)));
        assert!(!keeps_listening(ChipModem::Lora, None));
        assert!(!keeps_listening(
            ChipModem::Lora,
            Some(&LoraError::CrcError)
        ));
    }

    #[test]
    fn spreading_factor_maps_the_meshtastic_range() {
        assert!(spreading_factor(6).is_ok());
        assert!(spreading_factor(7).is_ok());
        assert!(spreading_factor(12).is_ok());
        assert_eq!(spreading_factor(13), Err(RadioError::InvalidConfiguration));
    }

    #[test]
    fn bandwidth_maps_the_62k5_narrow_setting() {
        // Every bandwidth SETLORA and FREQSCAN take, in Hz.
        for hz in [
            31_250, 62_500, 125_000, 203_125, 250_000, 406_250, 500_000, 812_500, 1_000_000,
        ] {
            assert!(bandwidth(hz).is_ok(), "{hz}");
        }
        assert!(bandwidth(62_500).is_ok());
        assert!(bandwidth(125_000).is_ok());
        assert_eq!(bandwidth(100_000), Err(RadioError::InvalidConfiguration));
    }

    #[test]
    fn coding_rate_maps_the_four_denominators() {
        assert!(coding_rate(5).is_ok());
        assert!(coding_rate(8).is_ok());
        assert_eq!(coding_rate(9), Err(RadioError::InvalidConfiguration));
    }

    #[test]
    fn crc_errors_are_reported_as_corrupt_frames() {
        assert_eq!(map_lora_error(LoraError::CrcError), RadioError::Corrupt);
        assert_eq!(map_lora_error(LoraError::HeaderError), RadioError::Corrupt);
    }
}
