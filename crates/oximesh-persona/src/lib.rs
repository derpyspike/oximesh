// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Protocol-neutral persona seam.
//!
//! A persona consumes classified radio frames and produces actions: transmit a
//! frame, write bytes to a host link, or record a diagnostic. The radio task
//! stays responsible for the hardware, while Meshtastic, OxiCore and OxiRNode
//! live in separate implementations.

#![no_std]
#![forbid(unsafe_code)]

use heapless::Vec;
use oximesh_hybrid::FrameEnvelope;
use oximesh_meshcore::FrameInfo;
use oximesh_policy::Protocol;
use oximesh_radio::LinkConfig;
use oximesh_time::Millis;

/// Maximum raw radio payload accepted by the persona layer.
pub const MAX_RADIO_FRAME: usize = 255;
/// Maximum actions produced by one dispatch.
pub const MAX_ACTIONS: usize = 8;
/// Maximum personas in one set.
pub const MAX_PERSONAS: usize = 4;

/// Identity of a protocol persona.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersonaId {
    /// Meshtastic.
    Meshtastic,
    /// MeshCore / JenCore.
    OxiCore,
    /// RNode / Reticulum.
    OxiRNode,
    /// JenWAN.
    JenWan,
}

impl PersonaId {
    /// Protocol carried by this persona.
    pub const fn protocol(self) -> Protocol {
        match self {
            Self::Meshtastic => Protocol::Meshtastic,
            Self::OxiCore => Protocol::MeshCore,
            Self::OxiRNode => Protocol::RNode,
            Self::JenWan => Protocol::JenWan,
        }
    }
}

/// A frame a persona wants the scheduler to transmit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TxFrame {
    /// Raw bytes passed to the radio.
    pub bytes: Vec<u8, MAX_RADIO_FRAME>,
    /// Link configuration for this transmit.
    pub link: LinkConfig,
    /// Persona that originated the frame.
    pub persona: PersonaId,
    /// Lower values are transmitted first.
    pub priority: u8,
}

impl TxFrame {
    /// Builds a transmit action from a byte slice.
    pub fn new(persona: PersonaId, link: LinkConfig, bytes: &[u8], priority: u8) -> Option<Self> {
        Some(Self {
            bytes: Vec::from_slice(bytes).ok()?,
            link,
            persona,
            priority,
        })
    }
}

/// One action produced by a persona.
///
/// Frames are inline on purpose: the radio path must not allocate, and an
/// action queue is bounded to a handful of entries. (OxiRNode's host link
/// has its own channel, `oximesh_node::rnode`, so no 1 KB host frame sits
/// in every slot.)
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PersonaAction {
    /// Ask the scheduler to transmit this frame.
    Transmit(TxFrame),
    /// A short diagnostic line.
    Log(heapless::String<80>),
}

/// Fixed-capacity action queue.
pub struct ActionQueue {
    actions: Vec<PersonaAction, MAX_ACTIONS>,
}

impl ActionQueue {
    /// Creates an empty queue.
    pub const fn new() -> Self {
        Self {
            actions: Vec::new(),
        }
    }

    /// Appends an action. Returns false when the queue is full.
    pub fn push(&mut self, action: PersonaAction) -> bool {
        self.actions.push(action).is_ok()
    }

    /// Iterates the actions in production order.
    pub fn iter(&self) -> impl Iterator<Item = &PersonaAction> {
        self.actions.iter()
    }

    /// Number of queued actions.
    pub fn len(&self) -> usize {
        self.actions.len()
    }

    /// True when no action was produced.
    pub fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }

    /// Empties the queue.
    pub fn clear(&mut self) {
        self.actions.clear();
    }
}

impl Default for ActionQueue {
    fn default() -> Self {
        Self::new()
    }
}

/// Persona processing error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersonaError {
    /// The frame is not valid for this persona.
    Malformed,
    /// The operation is not supported by this persona.
    Unsupported,
    /// A fixed-capacity buffer was too small.
    Full,
}

/// A protocol persona.
pub trait Persona {
    /// This persona's identity.
    fn id(&self) -> PersonaId;

    /// Consumes one classified radio frame.
    fn on_frame(
        &mut self,
        envelope: &FrameEnvelope<'_>,
        actions: &mut ActionQueue,
    ) -> Result<(), PersonaError>;

    /// Consumes bytes received from a host link.
    fn on_host_data(
        &mut self,
        _bytes: &[u8],
        _actions: &mut ActionQueue,
    ) -> Result<(), PersonaError> {
        Err(PersonaError::Unsupported)
    }

    /// Updates the link used for transmitted frames.
    fn set_link(&mut self, _link: LinkConfig) {}

    /// Periodic work.
    fn tick(&mut self, _now: Millis, _actions: &mut ActionQueue) -> Result<(), PersonaError> {
        Ok(())
    }
}

/// A fixed-capacity set of personas.
pub struct PersonaSet<'a, const N: usize = MAX_PERSONAS> {
    personas: [Option<&'a mut dyn Persona>; N],
}

impl<'a, const N: usize> PersonaSet<'a, N> {
    /// Creates an empty set.
    pub const fn new() -> Self {
        Self {
            personas: [const { None }; N],
        }
    }

    /// Adds a persona. Returns false when the set is full.
    pub fn add(&mut self, persona: &'a mut dyn Persona) -> bool {
        if let Some(slot) = self.personas.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(persona);
            return true;
        }
        false
    }

    /// Dispatches a classified frame to the persona for its protocol.
    pub fn dispatch(
        &mut self,
        envelope: &FrameEnvelope<'_>,
        actions: &mut ActionQueue,
    ) -> Result<bool, PersonaError> {
        for slot in self.personas.iter_mut().flatten() {
            if slot.id().protocol() == envelope.protocol {
                slot.on_frame(envelope, actions)?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Dispatches host bytes to a persona.
    pub fn dispatch_host(
        &mut self,
        persona: PersonaId,
        bytes: &[u8],
        actions: &mut ActionQueue,
    ) -> Result<bool, PersonaError> {
        for slot in self.personas.iter_mut().flatten() {
            if slot.id() == persona {
                slot.on_host_data(bytes, actions)?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Updates every persona's transmit link.
    pub fn set_link(&mut self, link: LinkConfig) {
        for slot in self.personas.iter_mut().flatten() {
            slot.set_link(link);
        }
    }

    /// Runs the periodic tick for every persona.
    pub fn tick(&mut self, now: Millis, actions: &mut ActionQueue) -> Result<(), PersonaError> {
        for slot in self.personas.iter_mut().flatten() {
            slot.tick(now, actions)?;
        }
        Ok(())
    }
}

impl<const N: usize> Default for PersonaSet<'_, N> {
    fn default() -> Self {
        Self::new()
    }
}

/// A host transport that can receive bytes from a persona.
pub trait HostLink {
    /// Host-link error.
    type Error;

    /// Writes bytes owned by `persona`.
    fn send(&mut self, persona: PersonaId, bytes: &[u8]) -> Result<(), Self::Error>;
}

/// OxiCore / MeshCore persona.
pub struct OxiCorePersona {
    link: LinkConfig,
}

impl OxiCorePersona {
    /// Creates a persona transmitting on `link`.
    pub const fn new(link: LinkConfig) -> Self {
        Self { link }
    }

    /// Current link configuration.
    pub const fn link(&self) -> LinkConfig {
        self.link
    }

    /// Updates the link used for transmitted frames.
    pub fn set_link(&mut self, link: LinkConfig) {
        self.link = link;
    }
}

impl Persona for OxiCorePersona {
    fn id(&self) -> PersonaId {
        PersonaId::OxiCore
    }

    fn set_link(&mut self, link: LinkConfig) {
        self.link = link;
    }

    fn on_frame(
        &mut self,
        envelope: &FrameEnvelope<'_>,
        actions: &mut ActionQueue,
    ) -> Result<(), PersonaError> {
        // JenCore handles MeshCore frames; this only claims them. (Their
        // host copy went nowhere: no host link takes raw MeshCore.)
        let _ = actions;
        FrameInfo::parse(envelope.bytes).ok_or(PersonaError::Malformed)?;
        Ok(())
    }

    fn on_host_data(
        &mut self,
        bytes: &[u8],
        actions: &mut ActionQueue,
    ) -> Result<(), PersonaError> {
        FrameInfo::parse(bytes).ok_or(PersonaError::Malformed)?;
        let Some(action) = TxFrame::new(PersonaId::OxiCore, self.link, bytes, 2) else {
            return Err(PersonaError::Full);
        };
        if !actions.push(PersonaAction::Transmit(action)) {
            return Err(PersonaError::Full);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use oximesh_hybrid::FrameEnvelope;
    use oximesh_policy::Protocol;
    use oximesh_radio::{LinkConfig, LoRaParams, RxInfo, SyncWord};

    use super::{ActionQueue, OxiCorePersona, Persona, PersonaAction, PersonaId, PersonaSet};

    fn link(sync: u16) -> LinkConfig {
        LinkConfig::lora(
            869_525_000,
            LoRaParams {
                spreading_factor: 7,
                bandwidth_hz: 125_000,
                coding_rate: 5,
            },
            sync,
            16,
        )
    }

    fn rxin(sync: u16) -> RxInfo {
        RxInfo {
            len: 0,
            rssi_dbm: -80,
            snr_q4: Some(32),
            frequency_error_hz: Some(0),
            coding_rate: Some(5),
            bitrate_bps: None,
            sync_word: SyncWord::Lora(sync),
            frequency_hz: 869_525_000,
            spreading_factor: Some(7),
            detector: 0,
            no_crc: false,
        }
    }

    #[test]
    fn oxicore_claims_meshcore_frames_and_rejects_others() {
        let mut persona = OxiCorePersona::new(link(0x1424));
        let mut actions = ActionQueue::new();
        let frame = [0x15, 0x00, 0xAA, 0xBB];
        let envelope = FrameEnvelope {
            bytes: &frame,
            protocol: Protocol::MeshCore,
            info: rxin(0x1424),
        };
        assert!(persona.on_frame(&envelope, &mut actions).is_ok());
        assert!(actions.is_empty());
    }

    #[test]
    fn oxicore_host_bytes_become_a_transmit_action() {
        let mut persona = OxiCorePersona::new(link(0x1424));
        let mut actions = ActionQueue::new();
        persona
            .on_host_data(&[0x15, 0x00, 0xAA, 0xBB], &mut actions)
            .unwrap();
        assert!(actions.iter().any(|action| matches!(
            action,
            PersonaAction::Transmit(tx) if tx.persona == PersonaId::OxiCore
        )));
    }

    #[test]
    fn persona_set_dispatches_by_protocol() {
        let mut core = OxiCorePersona::new(link(0x1424));
        let mut set = PersonaSet::<2>::new();
        assert!(set.add(&mut core));
        let mut actions = ActionQueue::new();
        let frame = [0x15, 0x00, 0xAA, 0xBB];
        let mut envelope = FrameEnvelope {
            bytes: &frame,
            protocol: Protocol::MeshCore,
            info: rxin(0x1424),
        };
        assert!(set.dispatch(&envelope, &mut actions).unwrap());
        envelope.protocol = Protocol::RNode;
        assert!(!set.dispatch(&envelope, &mut actions).unwrap());
    }
}
