// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! S140 SoftDevice BLE transport.
//!
//! This uses the stock Adafruit/S140 bootloader's SoftDevice. It exposes the
//! Meshtastic GATT service and reuses the shared `PhoneSession`.

use core::cell::RefCell;
use core::sync::atomic::{AtomicI8, AtomicU16, Ordering};

use embassy_executor::Spawner;
use nrf_softdevice::ble::advertisement_builder::{
    AdvertisementBuilder, AdvertisementDataType, Flag, ServiceList,
};
use nrf_softdevice::ble::gatt_server::builder::ServiceBuilder;
use nrf_softdevice::ble::gatt_server::characteristic::{Attribute, Metadata, Properties};
use nrf_softdevice::ble::gatt_server::{
    self, CharacteristicHandles, Server as GattServer, WriteOp,
};
use nrf_softdevice::ble::security::{IoCapabilities, SecurityHandler};
use nrf_softdevice::ble::{
    peripheral, Address, Connection, DeferredReadReply, DeferredWriteReply, EncryptionInfo,
    GattError, IdentityKey, MasterId, SecurityMode, TxPower, Uuid,
};
use nrf_softdevice::{raw, Softdevice};
use oximesh_node::phone_service::PhoneSession;
use static_cell::StaticCell;

use crate::state::{PhoneEvent, BLE_CONNECTED, BLE_EVENTS};

/// One bonded peer: the key the central presents when it re-encrypts
/// (`master_id` → `key`), plus its identity address so a re-bond from the same
/// phone replaces its old slot instead of evicting another phone.
#[derive(Clone, Copy)]
struct Peer {
    master_id: MasterId,
    key: EncryptionInfo,
    identity: Address,
}

/// Bonded peers, most recently bonded first.
///
/// Bonds must survive reboots and must not be limited to one phone: the
/// central keeps its LTK, and if we have forgotten it the link is dropped on
/// re-encryption ("key missing") before service discovery finishes. With a
/// single RAM slot, every reboot, flash or second phone broke the app until
/// the user manually forgot the device.
const MAX_PEERS: usize = 8;

/// `/prefs/ble_bonds.bin` layout for S140. The magic differs from the
/// trouble-host `OXB1` records so neither transport misreads the other's file.
const BOND_MAGIC: &[u8; 4] = b"OXS1";
/// ediv(2) rand(8) ltk(16) enc flags(1) addr flags(1) addr(6).
const BOND_RECORD: usize = 34;

static PEERS: critical_section::Mutex<RefCell<heapless::Vec<Peer, MAX_PEERS>>> =
    critical_section::Mutex::new(RefCell::new(heapless::Vec::new()));

fn encode_peers(peers: &[Peer]) -> heapless::Vec<u8, 512> {
    let mut out = heapless::Vec::new();
    let _ = out.extend_from_slice(BOND_MAGIC);
    for peer in peers {
        let mut record = [0u8; BOND_RECORD];
        record[0..2].copy_from_slice(&peer.master_id.ediv.to_le_bytes());
        record[2..10].copy_from_slice(&peer.master_id.rand);
        record[10..26].copy_from_slice(&peer.key.ltk);
        record[26] = peer.key.flags;
        record[27] = peer.identity.flags;
        record[28..34].copy_from_slice(&peer.identity.bytes);
        if out.extend_from_slice(&record).is_err() {
            break;
        }
    }
    out
}

fn decode_peers(bytes: &[u8]) -> heapless::Vec<Peer, MAX_PEERS> {
    let mut peers = heapless::Vec::new();
    let Some(body) = bytes.strip_prefix(BOND_MAGIC.as_slice()) else {
        return peers;
    };
    for record in body.chunks_exact(BOND_RECORD) {
        let mut rand = [0u8; 8];
        rand.copy_from_slice(&record[2..10]);
        let mut ltk = [0u8; 16];
        ltk.copy_from_slice(&record[10..26]);
        let mut addr = [0u8; 6];
        addr.copy_from_slice(&record[28..34]);
        let peer = Peer {
            master_id: MasterId {
                ediv: u16::from_le_bytes([record[0], record[1]]),
                rand,
            },
            key: EncryptionInfo {
                ltk,
                flags: record[26],
            },
            identity: Address {
                flags: record[27],
                bytes: addr,
            },
        };
        if peers.push(peer).is_err() {
            break;
        }
    }
    peers
}

/// Loads persisted bonds; call once after S140 is enabled.
fn restore_peers() -> usize {
    let peers = decode_peers(&crate::state::ble_bonds());
    let count = peers.len();
    for (slot, peer) in peers.iter().enumerate() {
        crate::logln!("ble: bond slot {slot}: {}", AddressText(peer.identity));
    }
    critical_section::with(|cs| *PEERS.borrow(cs).borrow_mut() = peers);
    count
}

/// Inserts or refreshes a bond at the front and persists the list.
fn remember_peer(peer: Peer) {
    let encoded = critical_section::with(|cs| {
        let mut peers = PEERS.borrow(cs).borrow_mut();
        peers.retain(|old| old.identity != peer.identity && old.master_id != peer.master_id);
        if peers.is_full() {
            peers.pop();
        }
        let _ = peers.insert(0, peer);
        encode_peers(&peers)
    });
    crate::state::stage_ble_bonds(&encoded);
}

/// PIN security handler for the phone API.
///
/// A fixed PIN is preprogrammed through `sd_ble_opt_set`; without one the
/// SoftDevice draws a new PIN for each pairing. This handler supplies the IO capabilities, MITM requirement and a RAM-only bond slot.
struct PinSecurity;

impl SecurityHandler for PinSecurity {
    fn io_capabilities(&self) -> IoCapabilities {
        IoCapabilities::DisplayOnly
    }

    fn request_mitm_protection(&self, _conn: &Connection) -> bool {
        true
    }

    fn can_bond(&self, _conn: &Connection) -> bool {
        true
    }

    fn display_passkey(&self, passkey: &[u8; 6]) {
        if random_pin() {
            let pin = passkey.iter().fold(0, |pin, digit| {
                pin * 10 + u32::from(digit.saturating_sub(b'0'))
            });
            crate::state::set_ble_pin(Some(pin));
            // Logged, as C++ and the ESP32 do: it serves this pairing only.
            crate::logln!("ble: pairing PIN {pin:06}");
        } else {
            // The fixed PIN stays out of the log (USB, the phone's debug log).
            crate::logln!("ble: pairing, fixed PIN");
        }
        crate::state::set_ble_pairing(true);
    }

    fn on_bonded(
        &self,
        conn: &Connection,
        master_id: MasterId,
        key: EncryptionInfo,
        peer_id: IdentityKey,
    ) {
        // Phones that do not distribute an identity key are recognised by
        // their connection address.
        let identity = if peer_id.addr.bytes == [0; 6] {
            conn.peer_address()
        } else {
            peer_id.addr
        };
        end_pairing();
        // A Just Works bond (a central with no keyboard or display) never
        // saw the PIN: every characteristic needs MITM, so it can do
        // nothing, but stored it would push real phones' bonds out of the
        // table (upstream RNode drops such bonds too; review BL-08).
        if key.as_raw().auth() == 0 {
            crate::logln!(
                "ble: {} paired without the PIN, bond not stored",
                AddressText(identity)
            );
            return;
        }
        remember_peer(Peer {
            master_id,
            key,
            identity,
        });
        crate::logln!("ble: bonded {}", AddressText(identity));
    }

    fn get_key(&self, conn: &Connection, master_id: MasterId) -> Option<EncryptionInfo> {
        let found = critical_section::with(|cs| {
            PEERS
                .borrow(cs)
                .borrow()
                .iter()
                .enumerate()
                .find(|(_, peer)| peer.master_id == master_id)
                .map(|(slot, peer)| (slot, peer.key, peer.identity))
        });
        let key = found.map(|(slot, key, identity)| {
            crate::logln!(
                "ble: re-encrypt from {} with bond slot {slot} (bonded as {})",
                AddressText(conn.peer_address()),
                AddressText(identity)
            );
            key
        });
        if key.is_none() {
            // The central will drop the link; it must forget the device and
            // pair again.
            crate::logln!("ble: unknown bond, peer must re-pair");
        }
        key
    }
}

static PIN_SECURITY: PinSecurity = PinSecurity;

/// Formats a BLE address as `AA:BB:CC:DD:EE:FF` (most significant first).
struct AddressText(Address);

impl core::fmt::Display for AddressText {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let bytes = self.0.bytes;
        write!(
            f,
            "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
            bytes[5], bytes[4], bytes[3], bytes[2], bytes[1], bytes[0]
        )
    }
}

/// Converts a canonical `8-4-4-4-12` UUID string into the little-endian byte
/// order the SoftDevice expects, at compile time.
///
/// Hand-reversed byte arrays are easy to get wrong: a swapped pair in the
/// FromRadio UUID once made the phone app find no FromRadio characteristic at
/// all, so it paired but never received data.
const fn uuid_le(text: &str) -> [u8; 16] {
    const fn nibble(c: u8) -> u8 {
        match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            b'A'..=b'F' => c - b'A' + 10,
            _ => panic!("invalid hex digit in UUID"),
        }
    }
    let bytes = text.as_bytes();
    assert!(bytes.len() == 36, "UUID must be 36 characters");
    let mut out = [0u8; 16];
    let mut i = 0;
    let mut n = 0;
    while i < bytes.len() {
        if bytes[i] == b'-' {
            assert!(
                i == 8 || i == 13 || i == 18 || i == 23,
                "misplaced dash in UUID"
            );
            i += 1;
            continue;
        }
        // Big-endian byte n lands at little-endian index 15 - n.
        out[15 - n] = (nibble(bytes[i]) << 4) | nibble(bytes[i + 1]);
        n += 1;
        i += 2;
    }
    assert!(n == 16, "UUID must have 32 hex digits");
    out
}

/// Meshtastic service and characteristic UUIDs (same strings as the ESP32-S3
/// trouble-host transport).
const MESH_SERVICE_UUID: [u8; 16] = uuid_le("6ba1b218-15a8-461f-9fa8-5dcae273eafd");
const TO_RADIO_UUID: [u8; 16] = uuid_le("f75c76d2-129e-4dad-a1dd-7866124401e7");
const FROM_RADIO_UUID: [u8; 16] = uuid_le("2c55e69e-4993-11ed-b878-0242ac120002");
const FROM_NUM_UUID: [u8; 16] = uuid_le("ed9da18c-a800-4f66-a670-aa7547e34453");

// The service and the unchanged characteristics must still produce the bytes
// that were verified against BlueZ; FromRadio must produce the corrected ones.
const _: () = {
    const fn eq(a: &[u8; 16], b: &[u8; 16]) -> bool {
        let mut i = 0;
        while i < 16 {
            if a[i] != b[i] {
                return false;
            }
            i += 1;
        }
        true
    }
    assert!(eq(
        &MESH_SERVICE_UUID,
        &[
            0xfd, 0xea, 0x73, 0xe2, 0xca, 0x5d, 0xa8, 0x9f, 0x1f, 0x46, 0xa8, 0x15, 0x18, 0xb2,
            0xa1, 0x6b
        ]
    ));
    assert!(eq(
        &FROM_RADIO_UUID,
        &[
            0x02, 0x00, 0x12, 0xac, 0x42, 0x02, 0x78, 0xb8, 0xed, 0x11, 0x93, 0x49, 0x9e, 0xe6,
            0x55, 0x2c
        ]
    ));
};

/// Nordic UART, shared by the MeshCore app (upstream MeshCore's companion
/// radio: one frame per RX write, one per TX notification, see
/// `docs/meshcore-app.md`) and RNode hosts (a KISS byte stream, see
/// `docs/rnode/`). The first write tells them apart: KISS starts with 0xC0.
#[cfg(feature = "nordic-uart")]
const UART_SERVICE_UUID: [u8; 16] = uuid_le("6e400001-b5a3-f393-e0a9-e50e24dcca9e");
#[cfg(feature = "nordic-uart")]
const UART_RX_UUID: [u8; 16] = uuid_le("6e400002-b5a3-f393-e0a9-e50e24dcca9e");
#[cfg(feature = "nordic-uart")]
const UART_TX_UUID: [u8; 16] = uuid_le("6e400003-b5a3-f393-e0a9-e50e24dcca9e");
#[cfg(feature = "meshcore-app")]
const _: () = {
    let mut i = 0;
    while i < 16 {
        assert!(
            UART_SERVICE_UUID[i]
                == oximesh_node::mc_companion::protocol::transport::NORDIC_UART_SERVICE[i]
        );
        i += 1;
    }
};

/// Largest Nordic UART value: one ATT payload at [`ATT_MTU`].
#[cfg(feature = "nordic-uart")]
const UART_MAX: usize = ATT_MTU as usize - 3;

#[cfg(feature = "nordic-uart")]
struct UartService {
    rx: CharacteristicHandles,
    tx: CharacteristicHandles,
}

struct MeshtasticService {
    to_radio: CharacteristicHandles,
    from_radio: CharacteristicHandles,
    from_num: CharacteristicHandles,
}

struct Session {
    phone: PhoneSession,
    last_notified: u32,
}

impl Session {
    fn new() -> Self {
        Self {
            phone: PhoneSession::new(),
            last_notified: 0,
        }
    }

    fn take_notify(&mut self) -> Option<u32> {
        let notify = self.phone.notify_value();
        if notify == self.last_notified {
            return None;
        }
        self.last_notified = notify;
        Some(notify)
    }
}

/// How many phones (or hosts) may be connected at once: the SoftDevice's
/// `periph_role_count`/`conn_count` in [`enable`].
const MAX_LINKS: usize = 2;

/// What a link is used for. Each has one owner at a time: the firmware keeps
/// one Meshtastic session, one MeshCore app link and one RNode host.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Meshtastic,
    #[cfg_attr(not(feature = "meshcore-app"), allow(dead_code))]
    MeshCore,
    #[cfg_attr(not(feature = "persona-rnode"), allow(dead_code))]
    RNode,
}

impl Role {
    const fn bit(self) -> u8 {
        1 << self as u8
    }

    const fn name(self) -> &'static str {
        match self {
            Role::Meshtastic => "Meshtastic",
            Role::MeshCore => "MeshCore",
            Role::RNode => "RNode",
        }
    }
}

/// No link: a role nobody holds, a free entry.
const NO_LINK: u16 = u16::MAX;

/// What a link's claim on a role did.
enum Claim {
    /// It had the role already.
    Held,
    /// It has it now, taken from the other link if `from` is set.
    Taken { from: Option<u16> },
    /// It lost the role to the other link and may not take it back.
    Refused,
}

/// Which link (connection handle) holds each role.
///
/// A link that uses a role the other link holds takes it over (Jenny,
/// 2026-12-03). The link it was taken from gets it back only by starting
/// a new session there (Meshtastic `want_config_id`, RNode detect, the
/// MeshCore app's DEVICE_QUERY or APP_START): its other writes are ignored,
/// or two apps would take it from each other on every write (the
/// Meshtastic app writes a heartbeat now and then). Waiting for a
/// reconnect was not enough: BlueZ and Android keep a link open after the
/// app is gone, and RNS's detects on such a link went unanswered (Wio,
/// 2026-12-03).
struct Roles {
    owner: [u16; 3],
    /// Links that lost roles to the other link, with those roles as bits.
    lost: [(u16, u8); MAX_LINKS],
}

impl Roles {
    const fn new() -> Self {
        Self {
            owner: [NO_LINK; 3],
            lost: [(NO_LINK, 0); MAX_LINKS],
        }
    }

    fn owner(&self, role: Role) -> Option<u16> {
        let link = self.owner[role as usize];
        (link != NO_LINK).then_some(link)
    }

    fn holds(&self, role: Role, link: u16) -> bool {
        self.owner[role as usize] == link
    }

    fn lost(&self, role: Role, link: u16) -> bool {
        self.lost
            .iter()
            .any(|&(lost, roles)| lost == link && roles & role.bit() != 0)
    }

    /// `link` uses `role`; `session_start` when the write starts a new
    /// session (see [`Roles`]).
    fn claim(&mut self, role: Role, link: u16, session_start: bool) -> Claim {
        if self.holds(role, link) {
            return Claim::Held;
        }
        if self.lost(role, link) {
            if !session_start {
                return Claim::Refused;
            }
            for entry in &mut self.lost {
                if entry.0 == link {
                    entry.1 &= !role.bit();
                }
            }
        }
        let from = self.owner(role);
        if let Some(from) = from {
            let entry = match self.lost.iter().position(|&(lost, _)| lost == from) {
                Some(entry) => Some(entry),
                None => self.lost.iter().position(|&(lost, _)| lost == NO_LINK),
            };
            if let Some(entry) = entry {
                self.lost[entry] = (from, self.lost[entry].1 | role.bit());
            }
        }
        self.owner[role as usize] = link;
        Claim::Taken { from }
    }

    /// `link` gives `role` up (it switched protocol); false if it did not
    /// hold it.
    #[cfg(all(feature = "persona-rnode", feature = "meshcore-app"))]
    fn leave(&mut self, role: Role, link: u16) -> bool {
        if !self.holds(role, link) {
            return false;
        }
        self.owner[role as usize] = NO_LINK;
        true
    }

    /// Forgets a link that disconnected; returns the roles it held as bits.
    fn release(&mut self, link: u16) -> u8 {
        let mut held = 0;
        for (index, owner) in self.owner.iter_mut().enumerate() {
            if *owner == link {
                *owner = NO_LINK;
                held |= 1 << index;
            }
        }
        for entry in &mut self.lost {
            if entry.0 == link {
                *entry = (NO_LINK, 0);
            }
        }
        held
    }
}

/// Logs a role changing hands.
fn log_claim(role: Role, link: u16, claim: &Claim) {
    match claim {
        Claim::Held => {}
        Claim::Taken { from: Some(from) } => {
            crate::logln!(
                "ble: link {link} takes {} over from link {from}",
                role.name()
            );
        }
        Claim::Taken { from: None } => crate::logln!("ble: link {link} is {}", role.name()),
        Claim::Refused => {
            crate::logln!(
                "ble: link {link} lost {} to the other link, ignored",
                role.name()
            );
        }
    }
}

struct Server {
    mesh: MeshtasticService,
    #[cfg(feature = "nordic-uart")]
    uart: UartService,
    /// The MeshCore app, if it is on this connection.
    #[cfg(feature = "meshcore-app")]
    meshcore: critical_section::Mutex<RefCell<oximesh_node::mc_companion::UartLink>>,
    /// An RNode host, if it is on this connection.
    #[cfg(feature = "persona-rnode")]
    rnode: critical_section::Mutex<RefCell<RNodeLink>>,
    session: critical_section::Mutex<RefCell<Session>>,
    /// Which link holds each role.
    roles: critical_section::Mutex<RefCell<Roles>>,
    /// ToRadio bytes gathered from Prepare Write fragments, delivered on
    /// Execute Write (C++/Bluefruit `_long_wr`).
    long_write: critical_section::Mutex<RefCell<LongWrite>>,
}

/// A long write in progress and the link it belongs to: with two phones,
/// one's fragments, Execute or Cancel must not touch the other's (review
/// M-19a).
struct LongWrite {
    link: Option<u16>,
    bytes: heapless::Vec<u8, MAX_TO_RADIO>,
}

/// Largest ToRadio accepted, the characteristic's maximum length.
const MAX_TO_RADIO: usize = 512;

impl Server {
    fn new(sd: &mut Softdevice) -> Result<Self, gatt_server::RegisterError> {
        let mut service = ServiceBuilder::new(sd, Uuid::new_128(&MESH_SERVICE_UUID))?;

        let to_radio = service
            .add_characteristic(
                Uuid::new_128(&TO_RADIO_UUID),
                Attribute::new(&[0u8; 0])
                    .variable_len(512)
                    .write_security(SecurityMode::Mitm),
                // Write-with-response only, like C++ (`CHR_PROPS_WRITE`). The
                // Android app picks write-without-response whenever it is
                // offered, and those writes are silently dropped if they race
                // link encryption; acknowledged writes surface the error.
                Metadata::new(Properties::new().write()),
            )?
            .build();

        // FromRadio is read on demand: an offset-0 read advances the phone
        // API; Read Blob continuations are served from the stored value. C++
        // does this with a read-authorize callback; nrf-softdevice exposes the
        // same behaviour through a deferred read.
        let from_radio = service
            .add_characteristic(
                Uuid::new_128(&FROM_RADIO_UUID),
                Attribute::new(&[0u8; 0])
                    .variable_len(512)
                    .read_security(SecurityMode::Mitm)
                    .deferred_read(),
                Metadata::new(Properties::new().read()),
            )?
            .build();

        static FROM_NUM_ZERO: [u8; 4] = [0; 4];
        let from_num = service
            .add_characteristic(
                Uuid::new_128(&FROM_NUM_UUID),
                Attribute::new(&FROM_NUM_ZERO).read_security(SecurityMode::Mitm),
                Metadata::new(Properties::new().read().notify()),
            )?
            .build();

        service.build();

        // After the Meshtastic service, so its handles stay where they were.
        #[cfg(feature = "nordic-uart")]
        let uart = {
            let mut service = ServiceBuilder::new(sd, Uuid::new_128(&UART_SERVICE_UUID))?;
            let rx = service
                .add_characteristic(
                    Uuid::new_128(&UART_RX_UUID),
                    Attribute::new(&[0u8; 0])
                        .variable_len(UART_MAX as u16)
                        .write_security(SecurityMode::Mitm),
                    Metadata::new(Properties::new().write().write_without_response()),
                )?
                .build();
            let tx = service
                .add_characteristic(
                    Uuid::new_128(&UART_TX_UUID),
                    Attribute::new(&[0u8; 0])
                        .variable_len(UART_MAX as u16)
                        .read_security(SecurityMode::Mitm),
                    // The CCCD needs the paired link too (nrf-softdevice's
                    // default is open), as upstream's Bluefruit BLEUart: an
                    // app's subscribe then starts pairing. Open, it
                    // subscribed unpaired and its write-without-response
                    // commands were dropped silently (no error to make the
                    // phone pair): the official app and KiekR hung.
                    Metadata::new(Properties::new().notify()).security(SecurityMode::Mitm),
                )?
                .build();
            service.build();
            UartService { rx, tx }
        };

        Ok(Self {
            mesh: MeshtasticService {
                to_radio,
                from_radio,
                from_num,
            },
            #[cfg(feature = "nordic-uart")]
            uart,
            #[cfg(feature = "meshcore-app")]
            meshcore: critical_section::Mutex::new(RefCell::new(
                oximesh_node::mc_companion::UartLink::default(),
            )),
            #[cfg(feature = "persona-rnode")]
            rnode: critical_section::Mutex::new(RefCell::new(RNodeLink::new())),
            session: critical_section::Mutex::new(RefCell::new(Session::new())),
            roles: critical_section::Mutex::new(RefCell::new(Roles::new())),
            long_write: critical_section::Mutex::new(RefCell::new(LongWrite {
                link: None,
                bytes: heapless::Vec::new(),
            })),
        })
    }
}

#[cfg(feature = "meshcore-app")]
impl Server {
    /// A Nordic UART write for the MeshCore app: taken over from the other
    /// link, the app's link there is closed first.
    fn meshcore_write(&self, conn: &Connection, data: &[u8]) {
        use oximesh_node::mc_companion::protocol::transport::{on_nordic_uart, Client};
        let Some(link) = conn.handle() else {
            return;
        };
        let held =
            critical_section::with(|cs| self.roles.borrow(cs).borrow().holds(Role::MeshCore, link));
        if !held {
            // Only the app's first frame takes MeshCore.
            let first = data.first().copied().unwrap_or(0);
            if on_nordic_uart(first) != Some(Client::MeshCore) {
                crate::logln!("ble: Nordic UART frame {first:#04x} ignored");
                return;
            }
            use oximesh_node::mc_companion::protocol::code;
            let session_start = first == code::CMD_DEVICE_QUERY || first == code::CMD_APP_START;
            match self.claim(Role::MeshCore, conn, session_start) {
                None => return,
                Some(Claim::Taken { from: Some(_) }) => {
                    critical_section::with(|cs| self.meshcore.borrow(cs).borrow_mut().close())
                }
                Some(_) => {}
            }
        }
        critical_section::with(|cs| self.meshcore.borrow(cs).borrow_mut().write(data));
        MESHCORE_WAKE.signal(());
    }

    fn meshcore_active(&self) -> bool {
        critical_section::with(|cs| self.meshcore.borrow(cs).borrow().is_active())
    }

    /// Answers the MeshCore app's frames and sends its pushes, to the link
    /// holding MeshCore. Stops when that link is gone or loses the role:
    /// the rest is not for the next app.
    async fn serve_meshcore(&self) {
        let Some(conn) = self.owner_conn(Role::MeshCore) else {
            return;
        };
        let conn = &conn;
        loop {
            let frame = critical_section::with(|cs| self.meshcore.borrow(cs).borrow_mut().take());
            let Some(frame) = frame else {
                break;
            };
            let mut answer = oximesh_node::mc_companion::Answer::to(&frame);
            while let Some(out) = answer.next() {
                if self.notify_uart(Role::MeshCore, conn, &out).await.is_err() {
                    return;
                }
            }
        }
        while let Some(push) = oximesh_node::mc_companion::take_push() {
            if self.notify_uart(Role::MeshCore, conn, &push).await.is_err() {
                return;
            }
        }
    }
}

#[cfg(feature = "nordic-uart")]
impl Server {
    /// A write to the Nordic UART. The link's role there decides who gets
    /// it; a link with none is told apart by its first byte (KISS starts
    /// with 0xC0) and takes that role, from the other link if it has it.
    /// The answers go out from the role's own task (notifications may have
    /// to wait for room in the SoftDevice's queue), woken now.
    fn uart_write(&self, conn: &Connection, data: &[u8]) {
        let Some(link) = conn.handle() else {
            return;
        };
        let (rnode, meshcore) = critical_section::with(|cs| {
            let roles = self.roles.borrow(cs).borrow();
            (
                roles.holds(Role::RNode, link),
                roles.holds(Role::MeshCore, link),
            )
        });
        #[cfg(all(feature = "persona-rnode", feature = "meshcore-app"))]
        let (rnode, meshcore) = self.switch_protocol(link, data, rnode, meshcore);
        #[cfg(feature = "persona-rnode")]
        if rnode
            || (!meshcore && data.first() == Some(&oximesh_rnode::kiss::FEND) && rnode_ble_on())
        {
            self.rnode_write(conn, data);
            return;
        }
        let _ = (rnode, meshcore);
        #[cfg(feature = "meshcore-app")]
        self.meshcore_write(conn, data);
    }

    /// One value as a TX notification to `role`'s link. With the
    /// SoftDevice's queue full (a contact listing is a burst) it waits for
    /// the TX-complete event and tries again, for as long as the link is up
    /// and still holds `role`, as upstream MeshCore and ZephCore keep
    /// retrying. Before, it polled every 10 ms and dropped the frame after
    /// 1 s, which left holes in a listing at the edge of range or cut an
    /// RNode frame in half (review BL-01).
    ///
    /// `Err` when the frame was not sent: the caller stops serving that
    /// link. A link that is gone is no fault (review BL-02); a role taken
    /// over meanwhile gets nothing meant for the old link (review BL-07).
    async fn notify_uart(
        &self,
        role: Role,
        conn: &Connection,
        frame: &[u8],
    ) -> Result<(), NotSent> {
        loop {
            let link = conn.handle().ok_or(NotSent)?;
            let held =
                critical_section::with(|cs| self.roles.borrow(cs).borrow().holds(role, link));
            if !held {
                return Err(NotSent);
            }
            match gatt_server::notify_value(conn, self.uart.tx.value_handle, frame) {
                Ok(()) => return Ok(()),
                Err(gatt_server::NotifyValueError::Raw(nrf_softdevice::RawError::Resources)) => {
                    notify_room(role).wait().await;
                }
                Err(gatt_server::NotifyValueError::Disconnected) => return Err(NotSent),
                Err(error) => {
                    // A fault, so `/nexus FAULTS` shows why the app got no
                    // answer (code and size: a frame over ATT MTU - 3 fails).
                    oximesh_node::faults::report(
                        oximesh_node::faults::Subsystem::Ble,
                        oximesh_node::faults::Health::Degraded,
                        format_args!(
                            "{} notify of 0x{:02x} ({} B) failed: {error:?}, MTU {}",
                            role.name(),
                            frame.first().copied().unwrap_or(0),
                            frame.len(),
                            conn.att_mtu()
                        ),
                    );
                    return Err(NotSent);
                }
            }
        }
    }
}

/// A Nordic UART notification that did not go out: the link is gone, lost
/// the role, or the SoftDevice refused the value.
#[cfg(feature = "nordic-uart")]
struct NotSent;

/// Raised when a link's notification queue has room again (TX complete)
/// or a link ends, one per role so the MeshCore app and an RNode host on
/// different links each wait on their own.
#[cfg(feature = "nordic-uart")]
static MESHCORE_ROOM: embassy_sync::signal::Signal<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    (),
> = embassy_sync::signal::Signal::new();
#[cfg(feature = "nordic-uart")]
static RNODE_ROOM: embassy_sync::signal::Signal<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    (),
> = embassy_sync::signal::Signal::new();

#[cfg(feature = "nordic-uart")]
fn notify_room(
    role: Role,
) -> &'static embassy_sync::signal::Signal<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    (),
> {
    match role {
        Role::RNode => &RNODE_ROOM,
        _ => &MESHCORE_ROOM,
    }
}

/// Wakes every notification waiting for room. A stale wake-up costs one
/// retry that finds the queue still full and waits again.
fn wake_notifiers() {
    #[cfg(feature = "nordic-uart")]
    {
        MESHCORE_ROOM.signal(());
        RNODE_ROOM.signal(());
    }
}

/// Raised by every write to the MeshCore app's RX characteristic.
#[cfg(feature = "meshcore-app")]
static MESHCORE_WAKE: embassy_sync::signal::Signal<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    (),
> = embassy_sync::signal::Signal::new();

/// Wakes the connection loop for the MeshCore app: at once on a write
/// from it, and while it is here when a push is queued (no polling).
/// Before, an inactive app's tick waited forever and its first write woke
/// nothing: the first answer waited for unrelated BLE traffic, so the
/// official app connected late and KiekR never.
#[cfg(feature = "meshcore-app")]
async fn meshcore_tick(server: &Server) {
    #[cfg(feature = "meshcore-app")]
    {
        if server.meshcore_active() {
            let _ = embassy_futures::select::select(
                oximesh_node::mc_companion::push_ready(oximesh_node::mc_companion::PushWaiter::Ble),
                MESHCORE_WAKE.wait(),
            )
            .await;
        } else {
            MESHCORE_WAKE.wait().await;
        }
        return;
    }
    #[cfg(not(feature = "meshcore-app"))]
    {
        let _ = server;
        core::future::pending::<()>().await
    }
}

/// An RNode host on the Nordic UART: KISS bytes in, answers waiting to be
/// notified.
#[cfg(feature = "persona-rnode")]
struct RNodeLink {
    active: bool,
    /// The host's last byte closed a KISS frame (or nothing came yet): a
    /// MeshCore app's session start now cannot be a frame's payload.
    idle: bool,
    /// RNS's largest burst of queries (detect) answers in 25 bytes.
    replies: heapless::Vec<u8, 256>,
}

#[cfg(feature = "persona-rnode")]
impl RNodeLink {
    const fn new() -> Self {
        Self {
            active: false,
            idle: true,
            replies: heapless::Vec::new(),
        }
    }
}

/// An RNode host starting a session: RNS's detect query.
#[cfg(feature = "persona-rnode")]
fn rnode_session_start(data: &[u8]) -> bool {
    use oximesh_rnode::kiss::{CMD_DETECT, DETECT_REQ, FEND};
    data.windows(3).any(|w| w == [FEND, CMD_DETECT, DETECT_REQ])
}

/// The MeshCore app starting a session (DEVICE_QUERY or APP_START), as a
/// whole write that cannot be KISS.
#[cfg(all(feature = "persona-rnode", feature = "meshcore-app"))]
fn meshcore_session_start(data: &[u8]) -> bool {
    use oximesh_node::mc_companion::protocol::code;
    matches!(
        data.first(),
        Some(&code::CMD_DEVICE_QUERY) | Some(&code::CMD_APP_START)
    ) && !data.contains(&oximesh_rnode::kiss::FEND)
}

#[cfg(all(feature = "persona-rnode", feature = "meshcore-app"))]
impl Server {
    /// Switches `link` between RNode and the MeshCore app on a session
    /// start of the other protocol, and returns whether it holds RNode and
    /// MeshCore afterwards. A link keeps its Nordic UART role until it
    /// ends, but phones keep a link open after the app is gone: closing
    /// Sideband and opening the MeshCore app (or the reverse) on the same
    /// phone sent the new app's frames to the old role's parser,
    /// unanswered (review BL-06).
    fn switch_protocol(&self, link: u16, data: &[u8], rnode: bool, meshcore: bool) -> (bool, bool) {
        if meshcore && rnode_session_start(data) && rnode_ble_on() {
            crate::logln!("ble: link {link} switches from MeshCore to RNode");
            self.leave(Role::MeshCore, link);
            return (rnode, false);
        }
        if rnode && meshcore_session_start(data) && self.rnode_idle() {
            crate::logln!("ble: link {link} switches from RNode to MeshCore");
            self.leave(Role::RNode, link);
            return (false, meshcore);
        }
        (rnode, meshcore)
    }

    /// `link` gives `role` up, which closes that role's session.
    fn leave(&self, role: Role, link: u16) {
        critical_section::with(|cs| {
            if !self.roles.borrow(cs).borrow_mut().leave(role, link) {
                return;
            }
            match role {
                Role::MeshCore => self.meshcore.borrow(cs).borrow_mut().close(),
                Role::RNode => {
                    let mut host = self.rnode.borrow(cs).borrow_mut();
                    if host.active {
                        oximesh_node::rnode::disconnect();
                    }
                    *host = RNodeLink::new();
                }
                Role::Meshtastic => {}
            }
        });
        // A send waiting on this link for the old role stops.
        wake_notifiers();
    }

    fn rnode_idle(&self) -> bool {
        critical_section::with(|cs| self.rnode.borrow(cs).borrow().idle)
    }
}

/// Raised when an RNode host's answers wait to be notified.
#[cfg(feature = "persona-rnode")]
static RNODE_WAKE: embassy_sync::signal::Signal<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    (),
> = embassy_sync::signal::Signal::new();

/// Whether RNode hosts may use BLE: `JRNODE` on, its BLE link on.
#[cfg(feature = "persona-rnode")]
fn rnode_ble_on() -> bool {
    let settings = crate::state::with_nexus_vault(|vault| oximesh_nexus::rnode::settings(vault));
    settings.mode != oximesh_nexus::rnode::Mode::Off && settings.ble
}

/// What an RNode host's connection loop has to do. The packet is moved in
/// once, straight from the channel, so its size costs no copy.
#[cfg(feature = "persona-rnode")]
#[allow(clippy::large_enum_variant)]
enum RNodeWork {
    /// Notify the waiting answers.
    Replies,
    /// Notify a received packet (or READY).
    Output(oximesh_node::rnode::Output),
}

#[cfg(feature = "persona-rnode")]
impl Server {
    /// A Nordic UART write from an RNode host: taken over from the other
    /// link, the host starts clean (as after a reconnect).
    fn rnode_write(&self, conn: &Connection, data: &[u8]) {
        let Some(claim) = self.claim(Role::RNode, conn, rnode_session_start(data)) else {
            return;
        };
        critical_section::with(|cs| {
            let mut link = self.rnode.borrow(cs).borrow_mut();
            if let Claim::Taken { from: Some(_) } = claim {
                if link.active {
                    oximesh_node::rnode::disconnect();
                }
                *link = RNodeLink::new();
            }
            if !link.active {
                link.active = true;
                oximesh_node::rnode::connect();
            }
            for chunk in data.chunks(128) {
                oximesh_node::rnode::input(chunk, &mut link.replies);
            }
            if let Some(&last) = data.last() {
                link.idle = last == oximesh_rnode::kiss::FEND;
            }
        });
        RNODE_WAKE.signal(());
    }

    fn rnode_active(&self) -> bool {
        critical_section::with(|cs| self.rnode.borrow(cs).borrow().active)
    }

    /// Notifies the waiting answers, or `output`, in values of at most
    /// ATT MTU - 3 bytes, filled as they go (no whole copy is kept), to the
    /// link holding RNode.
    async fn serve_rnode(&self, work: RNodeWork) {
        let Some(conn) = self.owner_conn(Role::RNode) else {
            return;
        };
        let conn = &conn;
        let size = usize::from(conn.att_mtu().saturating_sub(3)).clamp(20, UART_MAX);
        let mut chunk = heapless::Vec::<u8, UART_MAX>::new();
        match work {
            RNodeWork::Replies => loop {
                critical_section::with(|cs| {
                    let mut link = self.rnode.borrow(cs).borrow_mut();
                    let take = link.replies.len().min(size);
                    chunk.clear();
                    let _ = chunk.extend_from_slice(&link.replies[..take]);
                    link.replies.copy_within(take.., 0);
                    let left = link.replies.len() - take;
                    link.replies.truncate(left);
                });
                if chunk.is_empty() {
                    break;
                }
                if self.notify_uart(Role::RNode, conn, &chunk).await.is_err() {
                    return;
                }
            },
            RNodeWork::Output(output) => {
                // RSSI, SNR and the packet back to back.
                let mut bytes = oximesh_node::rnode::output_bytes(&output);
                loop {
                    chunk.clear();
                    for byte in bytes.by_ref().take(size) {
                        let _ = chunk.push(byte);
                    }
                    if chunk.is_empty() {
                        break;
                    }
                    if self.notify_uart(Role::RNode, conn, &chunk).await.is_err() {
                        return;
                    }
                }
            }
        }
    }
}

/// Waits for work for a connected RNode host.
#[cfg(feature = "persona-rnode")]
async fn rnode_tick(server: &Server) -> RNodeWork {
    if !server.rnode_active() {
        // The first write wakes the loop through RNODE_WAKE.
        RNODE_WAKE.wait().await;
        return RNodeWork::Replies;
    }
    match embassy_futures::select::select(RNODE_WAKE.wait(), oximesh_node::rnode::OUTPUT.receive())
        .await
    {
        embassy_futures::select::Either::First(()) => RNodeWork::Replies,
        embassy_futures::select::Either::Second(output) => RNodeWork::Output(output),
    }
}

impl Server {
    /// The connection holding `role`, if it is connected.
    fn owner_conn(&self, role: Role) -> Option<Connection> {
        let link = critical_section::with(|cs| self.roles.borrow(cs).borrow().owner(role))?;
        Connection::from_handle(link)
    }

    /// `conn` uses `role`: whether it may (it has it, or takes it now).
    fn claim(&self, role: Role, conn: &Connection, session_start: bool) -> Option<Claim> {
        let link = conn.handle()?;
        let claim = critical_section::with(|cs| {
            self.roles
                .borrow(cs)
                .borrow_mut()
                .claim(role, link, session_start)
        });
        log_claim(role, link, &claim);
        match claim {
            Claim::Refused => None,
            claim => Some(claim),
        }
    }

    /// `conn` writes a ToRadio: false if it lost Meshtastic to the other
    /// link. Taken over, the session starts clean for the new phone.
    fn claim_meshtastic(&self, conn: &Connection, frame: &[u8]) -> bool {
        // ToRadio field 3, want_config_id (varint): tag 0x18.
        let session_start = frame.first() == Some(&0x18);
        match self.claim(Role::Meshtastic, conn, session_start) {
            None => false,
            Some(Claim::Taken { from: Some(_) }) => {
                critical_section::with(|cs| {
                    let mut session = self.session.borrow(cs).borrow_mut();
                    session.phone.close();
                    *session = Session::new();
                });
                true
            }
            Some(_) => true,
        }
    }

    /// A ToRadio from `conn`.
    fn to_radio(&self, conn: &Connection, frame: &[u8]) {
        if !self.claim_meshtastic(conn, frame) {
            return;
        }
        let notify = critical_section::with(|cs| {
            let mut session = self.session.borrow(cs).borrow_mut();
            session.phone.handle_frame(frame);
            session.take_notify()
        });
        if let Some(notify) = notify {
            self.send_from_num(conn, notify);
        }
    }

    fn send_from_num(&self, conn: &Connection, notify: u32) {
        let value = notify.to_le_bytes();
        // SAFETY: this runs inside the GATT server, which exists only after
        // `Softdevice::enable` returned; `set_value` takes `&Softdevice` and no
        // `&mut` to it is alive here.
        let sd = unsafe { Softdevice::steal() };
        let _ = gatt_server::set_value(sd, self.mesh.from_num.value_handle, &value);
        if let Err(error) = gatt_server::notify_value(conn, self.mesh.from_num.value_handle, &value)
        {
            crate::logln!("ble: FromNum notify {notify} failed: {error:?}");
        }
    }
}

impl GattServer for Server {
    type Event = ();

    /// Room in a link's notification queue again: the waiting role tasks
    /// try once more (no polling, review IN-02).
    fn on_notify_tx_complete(&self, _conn: &Connection, _count: u8) -> Option<Self::Event> {
        wake_notifiers();
        None
    }

    fn on_write(
        &self,
        conn: &Connection,
        handle: u16,
        _op: WriteOp,
        _offset: usize,
        data: &[u8],
    ) -> Option<Self::Event> {
        if handle == self.mesh.to_radio.value_handle {
            crate::logln!("ble: ToRadio write {} bytes", data.len());
            self.to_radio(conn, data);
        } else if handle == self.mesh.from_num.cccd_handle {
            crate::logln!("ble: FromNum CCCD write");
        } else {
            #[cfg(feature = "nordic-uart")]
            if handle == self.uart.rx.value_handle {
                self.uart_write(conn, data);
            }
        }
        None
    }

    /// Reassembles long ToRadio writes, as Bluefruit does for C++.
    ///
    /// A ToRadio longer than ATT_MTU - 3 arrives as Prepare Write fragments
    /// followed by Execute Write. Because the SoftDevice is told to use no
    /// user memory (`sd_ble_user_mem_reply(NULL)`), it hands every fragment to
    /// the application as a write-authorize request.
    fn on_deferred_write(
        &self,
        handle: u16,
        op: WriteOp,
        offset: usize,
        data: &[u8],
        reply: DeferredWriteReply,
    ) -> Option<Self::Event> {
        match op {
            WriteOp::PrepareWriteRequest => {
                if handle != self.mesh.to_radio.value_handle {
                    let _ = reply.reply(Err(GattError::ATTERR_REQUEST_NOT_SUPPORTED));
                    return None;
                }
                // A link that lost Meshtastic must not fill the other
                // phone's buffer.
                let lost = reply.conn().handle().is_some_and(|link| {
                    critical_section::with(|cs| {
                        self.roles.borrow(cs).borrow().lost(Role::Meshtastic, link)
                    })
                });
                if lost {
                    let _ = reply.reply(Err(GattError::ATTERR_WRITE_NOT_PERMITTED));
                    return None;
                }
                let link = reply.conn().handle();
                let stored = critical_section::with(|cs| {
                    let mut long_write = self.long_write.borrow(cs).borrow_mut();
                    if offset == 0 {
                        long_write.link = link;
                        long_write.bytes.clear();
                    } else if long_write.link != link {
                        return false;
                    }
                    let buffer = &mut long_write.bytes;
                    let end = offset + data.len();
                    if end > MAX_TO_RADIO {
                        return false;
                    }
                    if buffer.len() < end && buffer.resize(end, 0).is_err() {
                        return false;
                    }
                    buffer[offset..end].copy_from_slice(data);
                    true
                });
                let result = if stored {
                    reply.reply_prepared(offset, data)
                } else {
                    crate::logln!("ble: ToRadio long write too big at @{offset}");
                    reply.reply(Err(GattError::ATTERR_PREPARE_QUEUE_FULL))
                };
                if let Err(error) = result {
                    crate::logln!("ble: prepare write reply failed: {error:?}");
                }
            }
            WriteOp::ExecutePreparedWrites => {
                let conn = reply.conn().clone();
                if let Err(error) = reply.reply_status(Ok(())) {
                    crate::logln!("ble: execute write reply failed: {error:?}");
                }
                let mut frame = heapless::Vec::<u8, MAX_TO_RADIO>::new();
                critical_section::with(|cs| {
                    let mut long_write = self.long_write.borrow(cs).borrow_mut();
                    if long_write.link == conn.handle() {
                        core::mem::swap(&mut frame, &mut long_write.bytes);
                        long_write.link = None;
                    }
                });
                if frame.is_empty() {
                    return None;
                }
                crate::logln!("ble: ToRadio long write {} bytes", frame.len());
                self.to_radio(&conn, &frame);
            }
            WriteOp::CancelPreparedWrites => {
                let link = reply.conn().handle();
                critical_section::with(|cs| {
                    let mut long_write = self.long_write.borrow(cs).borrow_mut();
                    if long_write.link == link {
                        long_write.bytes.clear();
                        long_write.link = None;
                    }
                });
                let _ = reply.reply_status(Ok(()));
            }
            _ => {
                let _ = reply.reply(Err(GattError::ATTERR_REQUEST_NOT_SUPPORTED));
            }
        }
        None
    }

    fn on_deferred_read(
        &self,
        handle: u16,
        offset: usize,
        reply: DeferredReadReply,
    ) -> Option<Self::Event> {
        if handle != self.mesh.from_radio.value_handle {
            return None;
        }

        // A FromRadio larger than ATT_MTU - 1 is fetched as a Read followed by
        // Read Blob requests at increasing offsets, and each of those raises a
        // new authorize event. Only the offset-0 read may advance the phone
        // API; continuations must return the value stored by the first reply,
        // or the phone receives the head of one message glued to the tail of
        // the next. `Ok(None)` makes the SoftDevice serve the stored value
        // from the requested offset (C++ `onFromRadioAuthorize` does the same).
        if offset != 0 {
            if let Err(error) = reply.reply(Ok(None)) {
                crate::logln!("ble: FromRadio blob reply failed: {error:?}");
            }
            return None;
        }

        // Only the phone holding Meshtastic reads the queue; any other link
        // sees it empty (a read must not take the holder's messages).
        let holder = reply.conn().handle().is_some_and(|link| {
            critical_section::with(|cs| {
                self.roles.borrow(cs).borrow().holds(Role::Meshtastic, link)
            })
        });
        let mut encoded = [0u8; 512];
        let result = critical_section::with(|cs| {
            let mut session = self.session.borrow(cs).borrow_mut();
            if !holder {
                return Ok(0);
            }
            match session.phone.next_raw(&mut encoded) {
                Some(Ok(len)) => Ok(len),
                Some(Err(_)) => Err(()),
                None => Ok(0),
            }
        });
        let Ok(len) = result else {
            crate::logln!("ble: FromRadio encode failed");
            if let Err(error) = reply.reply(Err(GattError::ATTERR_UNLIKELY_ERROR)) {
                crate::logln!("ble: FromRadio error reply failed: {error:?}");
            }
            return None;
        };

        // Same order as C++ `onFromRadioAuthorize`: store the whole message as
        // the attribute value (this also sets its length, 0 when the queue is
        // empty), then authorize without `update` so the SoftDevice serves the
        // stored value. Passing the bytes in the authorize reply instead
        // (`update = 1`) left the phone without usable data: a value longer
        // than ATT_MTU - 1 and an empty reply after a longer one both depend
        // on how the SoftDevice applies an update at offset 0, and a failed
        // reply was ignored, which stalls the read until the ATT timeout.
        // SAFETY: this runs inside the GATT server, which exists only after
        // `Softdevice::enable` returned; `set_value` takes `&Softdevice` and no
        // `&mut` to it is alive here.
        let sd = unsafe { Softdevice::steal() };
        if let Err(error) =
            gatt_server::set_value(sd, self.mesh.from_radio.value_handle, &encoded[..len])
        {
            crate::logln!("ble: FromRadio set_value({len}) failed: {error:?}");
            if let Err(error) = reply.reply(Err(GattError::ATTERR_UNLIKELY_ERROR)) {
                crate::logln!("ble: FromRadio error reply failed: {error:?}");
            }
            return None;
        }
        if let Err(error) = reply.reply(Ok(None)) {
            crate::logln!("ble: FromRadio reply({len}) failed: {error:?}");
        }
        None
    }
}

/// Version of the GATT attribute layout this firmware serves.
///
/// Phones cache a bonded device's services and handles and only refresh them
/// on a Service Changed indication, which this firmware cannot send to a phone
/// whose subscription it never stored. A phone that bonded while FromRadio
/// had a wrong UUID (before 0c79acd) kept that layout and never read
/// FromRadio again, even across "forget device" and re-pairing.
///
/// The BLE address is derived from this version, so a phone sees a changed
/// layout as a new device: no bond, no cache, a fresh pairing and discovery.
/// Bump it whenever a service, characteristic, UUID, property or attribute
/// order changes. Version 0 is the SoftDevice's factory address.
#[cfg(not(feature = "nordic-uart"))]
const GATT_LAYOUT_VERSION: u8 = 1;
/// 2: the Nordic UART service (MeshCore app, RNode hosts).
#[cfg(feature = "nordic-uart")]
const GATT_LAYOUT_VERSION: u8 = 2;

/// Moves the static random address to the one for `GATT_LAYOUT_VERSION`.
///
/// The factory address comes from FICR. Changing the second byte keeps it
/// unique per chip and stable across boots, leaves the two "static random"
/// type bits in the most significant byte untouched, and stays clear of the
/// Adafruit bootloader's BLE DFU address (factory address + 1 in the lowest
/// byte), so a phone never mistakes the app for the bootloader.
fn install_layout_address() {
    // SAFETY: a plain C struct of integers and bytes; all zeros is a valid value.
    let mut address: raw::ble_gap_addr_t = unsafe { core::mem::zeroed() };
    // SAFETY: SoftDevice calls (SVC) after enable, on a local struct; called
    // while not advertising or connected, as `sd_ble_gap_addr_set` requires.
    let result = unsafe { raw::sd_ble_gap_addr_get(&mut address) };
    if result != raw::NRF_SUCCESS {
        crate::logln!("ble: address get failed: {result}");
        return;
    }
    address.addr[1] ^= GATT_LAYOUT_VERSION.wrapping_mul(0x5B);
    address.set_addr_type(raw::BLE_GAP_ADDR_TYPE_RANDOM_STATIC as u8);
    // SAFETY: see `sd_ble_gap_addr_get` above.
    let result = unsafe { raw::sd_ble_gap_addr_set(&address) };
    if result != raw::NRF_SUCCESS {
        crate::logln!("ble: address set failed: {result}");
        return;
    }
    let a = address.addr;
    crate::logln!(
        "ble: address {:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X} (GATT layout {})",
        a[5],
        a[4],
        a[3],
        a[2],
        a[1],
        a[0],
        GATT_LAYOUT_VERSION
    );
}

/// Sets the GAP device name after S140 is enabled.
///
/// `ble_gap_cfg_device_name_t` requires the configured name buffer to live in
/// flash (or be NULL); our name is derived from the node number at runtime, so
/// set it through the GAP API instead of passing a RAM pointer to
/// `sd_ble_cfg_set`.
fn install_gap_name() {
    static GAP_NAME: StaticCell<[u8; 22]> = StaticCell::new();
    let ble_name = advertised_name();
    let gap_name = GAP_NAME.init([0u8; 22]);
    let len = ble_name.len().min(gap_name.len());
    gap_name[..len].copy_from_slice(&ble_name.as_bytes()[..len]);

    // SAFETY: a C bitfield struct; all zeros is a valid value (no access).
    let mut permissions: raw::ble_gap_conn_sec_mode_t = unsafe { core::mem::zeroed() };
    permissions.set_sm(1);
    permissions.set_lv(1);
    let result =
        // SAFETY: `gap_name` is a `'static` buffer of at least `len` bytes; the
        // SoftDevice copies the name.
        unsafe { raw::sd_ble_gap_device_name_set(&permissions, gap_name.as_ptr(), len as u16) };
    if result != raw::NRF_SUCCESS {
        crate::logln!("ble: GAP name set failed: {result}");
    }
}

/// Random-PIN mode: each pairing gets a new PIN, shown on the screen.
fn random_pin() -> bool {
    use oximesh_proto::meshtastic::Config_::BluetoothConfig_::PairingMode;
    crate::state::bluetooth_mode() == PairingMode::RandomPin
}

/// Takes a finished pairing's prompt, and its random PIN, off the screen.
fn end_pairing() {
    if random_pin() {
        crate::state::set_ble_pin(None);
    }
    crate::state::set_ble_pairing(false);
}

/// Installs the configured fixed PIN, unless the mode asks for random ones.
fn install_fixed_pin() {
    if random_pin() {
        return;
    }
    let pin = crate::state::bluetooth_fixed_pin() % 1_000_000;
    let mut digits = [b'0'; 6];
    let mut value = pin;
    for digit in digits.iter_mut().rev() {
        *digit = b'0' + (value % 10) as u8;
        value /= 10;
    }

    static PASSKEY: StaticCell<[u8; 6]> = StaticCell::new();
    let passkey = PASSKEY.init(digits);
    // SAFETY: `ble_opt_t` is a C union of plain structs (all zeros valid); the
    // SoftDevice keeps the passkey pointer, so it points at a `'static`
    // StaticCell.
    unsafe {
        let mut option: raw::ble_opt_t = core::mem::zeroed();
        option.gap_opt.passkey.p_passkey = passkey.as_ptr();
        let result = raw::sd_ble_opt_set(raw::BLE_GAP_OPTS_BLE_GAP_OPT_PASSKEY, &option);
        if result != raw::NRF_SUCCESS {
            crate::logln!("ble: fixed PIN option failed: {result}");
        }
    }
    crate::state::set_ble_pin(Some(pin));
}

/// No screen answered at boot: a random PIN becomes the fixed one, as
/// nobody could read it.
pub fn no_screen() {
    let was_random = random_pin();
    oximesh_node::defaults::set_screen_found(false);
    if was_random && crate::S140_ENABLED.load(Ordering::Relaxed) {
        install_fixed_pin();
    }
}

/// Enables the S140 SoftDevice with the board's LFXO.
///
/// S140 reserves the RNG, TEMP, NVMC and POWER peripherals. The application
/// must use SoftDevice APIs for those after this returns, and every enabled
/// application interrupt must have a priority above the SoftDevice's.
///
/// `None` when the configuration needs more RAM than the SoftDevice has
/// (below the app's RAM start in `memory.x`): BLE stays off and the node
/// runs on as with Bluetooth disabled, instead of panicking at every boot.
pub fn enable() -> Option<&'static mut Softdevice> {
    // The watchdog interrupt ran at P1 through early boot (start_watchdog);
    // S140 reserves P1, so it moves to P2 before the SoftDevice starts.
    {
        use embassy_nrf::interrupt::typelevel::{Interrupt as _, WDT};
        WDT::set_priority(embassy_nrf::interrupt::Priority::P2);
    }
    let clock = raw::nrf_clock_lf_cfg_t {
        source: raw::NRF_CLOCK_LF_SRC_XTAL as u8,
        rc_ctiv: 0,
        rc_temp_ctiv: 0,
        accuracy: raw::NRF_CLOCK_LF_ACCURACY_20_PPM as u8,
    };
    let config = nrf_softdevice::Config {
        clock: Some(clock),
        conn_gap: Some(raw::ble_gap_conn_cfg_t {
            conn_count: MAX_LINKS as u8,
            event_length: 6,
        }),
        // The event buffer (nrf-softdevice `evt-max-size-256`) must hold
        // BLE_EVT_LEN_MAX(att_mtu): a write event is ~20 bytes of header
        // plus up to att_mtu - 3 of data. At the default 128 a large
        // ToRadio (SetOwner with a key) panicked with DATA_SIZE.
        conn_gatt: Some(raw::ble_gatt_conn_cfg_t { att_mtu: ATT_MTU }),
        gatts_attr_tab_size: Some(raw::ble_gatts_cfg_attr_tab_size_t {
            attr_tab_size: ATTR_TAB_SIZE,
        }),
        gap_role_count: Some(raw::ble_gap_cfg_role_count_t {
            adv_set_count: 1,
            periph_role_count: MAX_LINKS as u8,
            central_role_count: 0,
            central_sec_count: 0,
            _bitfield_1: raw::ble_gap_cfg_role_count_t::new_bitfield_1(0),
        }),
        ..Default::default()
    };
    let sd = match Softdevice::try_enable(&config) {
        Ok(sd) => sd,
        Err(error) => {
            // `/nexus FAULTS` shows it, over USB or the mesh.
            oximesh_node::faults::report(
                oximesh_node::faults::Subsystem::Ble,
                oximesh_node::faults::Health::Failed,
                format_args!(
                    "SoftDevice needs RAM from 0x{:08X}, app starts 0x{:08X}",
                    error.wanted_app_ram_base, error.app_ram_base
                ),
            );
            crate::logln!(
                "ble: off, SoftDevice needs RAM from 0x{:08X} (app 0x{:08X})",
                error.wanted_app_ram_base,
                error.app_ram_base
            );
            return None;
        }
    };
    crate::logln!(
        "ble: SoftDevice RAM up to 0x{:08X} (app 0x{:08X})",
        Softdevice::wanted_app_ram_base(),
        app_ram_start()
    );
    install_layout_address();
    install_gap_name();
    install_fixed_pin();
    crate::logln!("ble: restored {} bond(s)", restore_peers());
    crate::S140_ENABLED.store(true, Ordering::Relaxed);
    crate::storage::enable_softdevice_flash();
    crate::install_software_rng();
    Some(sd)
}

/// Where the app's RAM starts (`memory.x`); below it is the SoftDevice's.
fn app_ram_start() -> u32 {
    // SAFETY: a linker-script symbol; only its address is taken.
    extern "C" {
        static __sdata: u8;
    }
    core::ptr::addr_of!(__sdata) as u32
}

/// The SoftDevice's attribute table, which holds the values too
/// (`BLE_GATTS_VLOC_STACK`): Meshtastic's 512 + 512 + 4 bytes and, with the
/// MeshCore app, the Nordic UART's 2 x 182, about 2.2 KB with declarations.
/// With `meshcore-app` the table gives back 1 KB: the larger ATT MTU made
/// the SoftDevice want RAM from 0x20004238, 0x238 bytes past the app's start
/// (X1, 2026-12-02), and moving the app's RAM start would take it from a
/// stack that is already 95% used.
#[cfg(not(feature = "nordic-uart"))]
const ATTR_TAB_SIZE: u32 = 0x1000;
#[cfg(feature = "nordic-uart")]
const ATTR_TAB_SIZE: u32 = 0xC00;

/// Largest ATT MTU. Every write event must fit the 256-byte event buffer
/// (see `enable`). The MeshCore app's frames are up to 176 bytes in one
/// notification, so with OxiCore it is 185, what meshcore-open asks for
/// (upstream nRF allows 247).
#[cfg(not(feature = "nordic-uart"))]
const ATT_MTU: u16 = 128;
#[cfg(feature = "nordic-uart")]
const ATT_MTU: u16 = 185;

/// `/nexus BLE`: TX power in dBm, the SoftDevice's 0 dBm until changed (not
/// saved, as C++ `Bluefruit.setTxPower`).
static TX_POWER_DBM: AtomicI8 = AtomicI8::new(0);

/// The levels the nRF52840 SoftDevice takes (C++ `bleSetPower`).
fn tx_power_level(dbm: i32) -> Option<TxPower> {
    Some(match dbm {
        -40 => TxPower::Minus40dBm,
        -20 => TxPower::Minus20dBm,
        -16 => TxPower::Minus16dBm,
        -12 => TxPower::Minus12dBm,
        -8 => TxPower::Minus8dBm,
        -4 => TxPower::Minus4dBm,
        0 => TxPower::ZerodBm,
        2 => TxPower::Plus2dBm,
        3 => TxPower::Plus3dBm,
        4 => TxPower::Plus4dBm,
        5 => TxPower::Plus5dBm,
        6 => TxPower::Plus6dBm,
        7 => TxPower::Plus7dBm,
        8 => TxPower::Plus8dBm,
        _ => return None,
    })
}

/// Applies the power to a connection (`BLE_GAP_TX_POWER_ROLE_CONN`).
fn apply_conn_power(handle: u16, dbm: i8) {
    // SAFETY: a plain SoftDevice call; an invalid handle only returns an error.
    let ret = unsafe {
        raw::sd_ble_gap_tx_power_set(
            raw::BLE_GAP_TX_POWER_ROLES_BLE_GAP_TX_POWER_ROLE_CONN as u8,
            handle,
            dbm,
        )
    };
    if ret != 0 {
        crate::logln!("ble: tx power {dbm} dBm on the connection failed: {ret}");
    }
}

/// `BLE <dBm>`: the open links now, advertising from its next start.
fn set_tx_power(dbm: i32) -> Option<i8> {
    tx_power_level(dbm)?;
    let dbm = dbm as i8;
    TX_POWER_DBM.store(dbm, Ordering::Relaxed);
    for handle in &LINK_HANDLES {
        let handle = handle.load(Ordering::Relaxed);
        if handle != u16::MAX {
            apply_conn_power(handle, dbm);
        }
    }
    Some(dbm)
}

static TX_POWER_HOOKS: oximesh_node::ble_power::Hooks = oximesh_node::ble_power::Hooks {
    get: || TX_POWER_DBM.load(Ordering::Relaxed),
    set: Some(set_tx_power),
    help: "-40|-20|-16|-12|-8|-4|0|2..8",
};

/// Registers the GATT service, starts the SoftDevice event loop and runs the
/// advertising/phone task.
pub fn start(spawner: Spawner, sd: &'static mut Softdevice) {
    let server = match Server::new(&mut *sd) {
        Ok(server) => server,
        Err(error) => {
            crate::logln!("ble: GATT server registration failed: {error:?}");
            oximesh_node::faults::report(
                oximesh_node::faults::Subsystem::Ble,
                oximesh_node::faults::Health::Failed,
                format_args!("GATT server registration failed: {error:?}"),
            );
            return;
        }
    };
    let sd: &'static Softdevice = sd;
    let event_task = match softdevice_task(sd) {
        Ok(task) => task,
        Err(error) => {
            crate::logln!("ble: SoftDevice task allocation failed: {error:?}");
            return;
        }
    };
    spawner.spawn(event_task);

    static SERVER: StaticCell<Server> = StaticCell::new();
    let server: &'static Server = SERVER.init(server);
    // One task per role, so a link whose notification queue stalls holds
    // up only its own role (review BL-01).
    match serve_meshtastic(server) {
        Ok(task) => spawner.spawn(task),
        Err(error) => {
            crate::logln!("ble: Meshtastic task allocation failed: {error:?}");
            return;
        }
    }
    #[cfg(feature = "meshcore-app")]
    match serve_meshcore_app(server) {
        Ok(task) => spawner.spawn(task),
        Err(error) => {
            crate::logln!("ble: MeshCore task allocation failed: {error:?}");
            return;
        }
    }
    #[cfg(feature = "persona-rnode")]
    match serve_rnode_host(server) {
        Ok(task) => spawner.spawn(task),
        Err(error) => {
            crate::logln!("ble: RNode task allocation failed: {error:?}");
            return;
        }
    }
    let peripheral_task = match run(sd, server, spawner) {
        Ok(task) => task,
        Err(error) => {
            crate::logln!("ble: peripheral task allocation failed: {error:?}");
            return;
        }
    };
    spawner.spawn(peripheral_task);
    oximesh_node::ble_power::install(&TX_POWER_HOOKS);
    crate::state::trace("ble: s140 tasks");
}

/// Drains SoftDevice events. Required for advertising, connections, GATT and
/// SoC/flash operation completions.
#[embassy_executor::task]
async fn softdevice_task(sd: &'static Softdevice) -> ! {
    sd.run().await
}

/// The scan response: the name, and with OxiCore the Nordic UART UUID in
/// front of it so MeshCore apps find the node too (the advertisement itself
/// stays the Meshtastic one; phones merge both). The name is shortened when
/// both do not fit.
fn scan_response(
    name: &str,
) -> nrf_softdevice::ble::advertisement_builder::AdvertisementPayload<31> {
    // MeshCore apps and RNode hosts look for the Nordic UART UUID.
    #[cfg(feature = "nordic-uart")]
    if cfg!(feature = "meshcore-app") || rnode_ble_name().is_some() {
        let builder = AdvertisementBuilder::<31>::new()
            .services_128(ServiceList::Complete, &[UART_SERVICE_UUID]);
        // 18 bytes for the UUID leave 11 for the name: shortened keeping
        // its "_XXXX" ("RNode _XXXX" fits as it is).
        #[cfg(feature = "meshcore-app")]
        let (name, whole) =
            oximesh_node::mc_companion::protocol::transport::scan_response_name(name);
        #[cfg(not(feature = "meshcore-app"))]
        let (name, whole) = (
            heapless::String::<22>::try_from(name).unwrap_or_default(),
            name.len() <= 11,
        );
        return if whole {
            builder.full_name(name.as_str())
        } else {
            builder.short_name(name.get(..11).unwrap_or(""))
        }
        .build();
    }
    AdvertisementBuilder::<31>::new().adapt_name(name).build()
}

/// `RNode _XXXX` while RNode hosts may use BLE (C++ `makeRNodeBleName`):
/// RNode clients list names starting "RNode ", the Meshtastic app names
/// ending "_XXXX".
fn rnode_ble_name() -> Option<heapless::String<22>> {
    #[cfg(feature = "persona-rnode")]
    if rnode_ble_on() {
        let name = crate::state::ble_name();
        let suffix = name.get(name.len().saturating_sub(4)..).unwrap_or("");
        let mut out = heapless::String::new();
        let _ = out.push_str("RNode _");
        let _ = out.push_str(suffix);
        return Some(out);
    }
    None
}

/// The name we advertise and report.
fn advertised_name() -> heapless::String<22> {
    rnode_ble_name().unwrap_or_else(crate::state::ble_name)
}

/// Raised when a link ends, so advertising starts again.
static LINK_FREED: embassy_sync::signal::Signal<
    embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex,
    (),
> = embassy_sync::signal::Signal::new();

/// The open links' connection handles (`u16::MAX`: free slot).
static LINK_HANDLES: [AtomicU16; MAX_LINKS] = [const { AtomicU16::new(u16::MAX) }; MAX_LINKS];

fn links_open() -> usize {
    LINK_HANDLES
        .iter()
        .filter(|handle| handle.load(Ordering::Relaxed) != u16::MAX)
        .count()
}

/// Advertises while fewer than [`MAX_LINKS`] links are open, and gives each
/// new connection its own task.
#[embassy_executor::task]
async fn run(sd: &'static Softdevice, server: &'static Server, spawner: Spawner) -> ! {
    crate::state::trace("ble: advertise");
    loop {
        while links_open() >= MAX_LINKS {
            LINK_FREED.wait().await;
        }
        oximesh_node::breadcrumb::mark(oximesh_node::breadcrumb::Spot::BleAdvertise);
        let name = advertised_name();
        let adv = AdvertisementBuilder::<31>::new()
            .flags(&[Flag::GeneralDiscovery, Flag::LE_Only])
            .services_128(ServiceList::Complete, &[MESH_SERVICE_UUID])
            // TX power level, like C++ (`Advertising.addTxPower()`): 0 dBm
            // unless `/nexus BLE` changed it.
            .raw(
                AdvertisementDataType::TXPOWER_LEVEL,
                &[TX_POWER_DBM.load(Ordering::Relaxed) as u8],
            )
            .build();
        let scan = scan_response(name.as_str());
        let advertisement = peripheral::ConnectableAdvertisement::ScannableUndirected {
            adv_data: adv.as_ref(),
            scan_data: scan.as_ref(),
        };

        let power = TX_POWER_DBM.load(Ordering::Relaxed);
        let config = peripheral::Config {
            tx_power: tx_power_level(i32::from(power)).unwrap_or(TxPower::ZerodBm),
            ..peripheral::Config::default()
        };
        let conn =
            match peripheral::advertise_pairable(sd, advertisement, &config, &PIN_SECURITY).await {
                Ok(conn) => conn,
                Err(error) => {
                    crate::logln!("ble: advertise failed: {error:?}");
                    embassy_time::Timer::after(embassy_time::Duration::from_secs(1)).await;
                    continue;
                }
            };
        let Some(handle) = conn.handle() else {
            continue;
        };
        let Some(slot) = LINK_HANDLES
            .iter()
            .position(|slot| slot.load(Ordering::Relaxed) == u16::MAX)
        else {
            // Cannot happen (advertising waits for a free slot); dropping
            // the connection disconnects it.
            crate::logln!("ble: no free link slot, dropping {handle}");
            continue;
        };
        LINK_HANDLES[slot].store(handle, Ordering::Relaxed);
        BLE_CONNECTED.store(true, Ordering::Relaxed);
        // The task gets its slot and handle from here: looked up again
        // later, a handle the SoftDevice already gave to a new link (or
        // none, if the link is gone by then) freed the wrong slot or none
        // (review BL-03, BL-04).
        match link(server, conn, slot, handle) {
            Ok(task) => spawner.spawn(task),
            Err(error) => {
                // The connection was dropped with the task: disconnected.
                crate::logln!("ble: link task allocation failed: {error:?}");
                LINK_HANDLES[slot].store(u16::MAX, Ordering::Relaxed);
                BLE_CONNECTED.store(links_open() > 0, Ordering::Relaxed);
            }
        }
    }
}

/// Serves one connection's GATT requests until it ends, then frees the
/// roles it held and its slot in [`LINK_HANDLES`].
#[embassy_executor::task(pool_size = MAX_LINKS)]
async fn link(server: &'static Server, conn: Connection, slot: usize, handle: u16) {
    // Ask for our ATT MTU, as upstream MeshCore's nRF firmware (Bluefruit)
    // does: a phone that never asks would stay at 23 and every MeshCore
    // frame over 20 bytes would fail. The SoftDevice applies the result
    // itself.
    #[cfg(feature = "nordic-uart")]
    {
        // SAFETY: a plain SoftDevice call on our live connection.
        let ret = unsafe { raw::sd_ble_gattc_exchange_mtu_request(handle, ATT_MTU) };
        if ret != raw::NRF_SUCCESS {
            crate::logln!("ble: MTU request failed: {ret}");
        }
    }
    // The latest value, even if it changed while advertising.
    let power = TX_POWER_DBM.load(Ordering::Relaxed);
    if power != 0 {
        apply_conn_power(handle, power);
    }
    let params = conn.conn_params();
    crate::logln!(
        "ble: link {handle} connected peer={} mtu={} interval={}..{} latency={} timeout={} ({} open)",
        AddressText(conn.peer_address()),
        conn.att_mtu(),
        params.min_conn_interval,
        params.max_conn_interval,
        params.slave_latency,
        params.conn_sup_timeout,
        links_open()
    );

    let _ = gatt_server::run(&conn, server, |_| {}).await;
    oximesh_node::breadcrumb::mark(oximesh_node::breadcrumb::Spot::BleEvent);

    let held = critical_section::with(|cs| {
        let held = server.roles.borrow(cs).borrow_mut().release(handle);
        if held & Role::Meshtastic.bit() != 0 {
            server.session.borrow(cs).borrow_mut().phone.close();
        }
        #[cfg(feature = "meshcore-app")]
        if held & Role::MeshCore.bit() != 0 {
            server.meshcore.borrow(cs).borrow_mut().close();
        }
        #[cfg(feature = "persona-rnode")]
        if held & Role::RNode.bit() != 0 {
            let mut link = server.rnode.borrow(cs).borrow_mut();
            if link.active {
                oximesh_node::rnode::disconnect();
            }
            *link = RNodeLink::new();
        }
        held
    });
    // A stale wake-up is dropped with try_take, not reset: the role tasks
    // outlive the link and may be waiting on the signal, and reset (in
    // embassy-sync 0.7) throws its waker away, so every later wake-up
    // would go unheard.
    #[cfg(feature = "meshcore-app")]
    if held & Role::MeshCore.bit() != 0 {
        let _ = MESHCORE_WAKE.try_take();
    }
    #[cfg(feature = "persona-rnode")]
    if held & Role::RNode.bit() != 0 {
        let _ = RNODE_WAKE.try_take();
    }
    let _ = held;
    // A role task waiting for room on this link finds it gone.
    wake_notifiers();
    LINK_HANDLES[slot].store(u16::MAX, Ordering::Relaxed);
    BLE_CONNECTED.store(links_open() > 0, Ordering::Relaxed);
    end_pairing();
    LINK_FREED.signal(());
    let params = conn.conn_params();
    crate::logln!(
        "ble: link {handle} disconnected reason={:?} mtu={} interval={} sec={:?}",
        conn.disconnect_reason(),
        conn.att_mtu(),
        params.max_conn_interval,
        conn.security_mode()
    );
}

/// Phone packets and logs to the link holding Meshtastic (FromNum).
#[embassy_executor::task]
async fn serve_meshtastic(server: &'static Server) -> ! {
    loop {
        let event = BLE_EVENTS.receive().await;
        oximesh_node::breadcrumb::mark(oximesh_node::breadcrumb::Spot::BleEvent);
        // Queued only while the session is open (the phone API checks),
        // whichever link reads it.
        let notify = critical_section::with(|cs| {
            let mut session = server.session.borrow(cs).borrow_mut();
            let queued = match event {
                PhoneEvent::Packet(packet) => {
                    session.phone.is_active() && session.phone.push_packet(packet)
                }
                PhoneEvent::Log(text) => session.phone.push_log(text.as_str()),
                PhoneEvent::Notice(notice) => session.phone.push_notification(notice),
                #[cfg(feature = "xmodem")]
                PhoneEvent::Xmodem(packet) => session.phone.push_xmodem(packet),
            };
            if queued {
                session.take_notify()
            } else {
                None
            }
        });
        if let (Some(notify), Some(conn)) = (notify, server.owner_conn(Role::Meshtastic)) {
            server.send_from_num(&conn, notify);
        }
    }
}

/// The MeshCore app's answers and pushes to the link holding MeshCore.
#[cfg(feature = "meshcore-app")]
#[embassy_executor::task]
async fn serve_meshcore_app(server: &'static Server) -> ! {
    loop {
        meshcore_tick(server).await;
        oximesh_node::breadcrumb::mark(oximesh_node::breadcrumb::Spot::BleEvent);
        server.serve_meshcore().await;
    }
}

/// An RNode host's answers and received packets to the link holding RNode.
#[cfg(feature = "persona-rnode")]
#[embassy_executor::task]
async fn serve_rnode_host(server: &'static Server) -> ! {
    loop {
        let work = rnode_tick(server).await;
        oximesh_node::breadcrumb::mark(oximesh_node::breadcrumb::Spot::BleEvent);
        server.serve_rnode(work).await;
    }
}
