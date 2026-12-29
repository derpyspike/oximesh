// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! BLE bring-up and the Meshtastic GATT bridge.
//!
//! This is feature-gated (`ble`) so the serial firmware stays small and stable
//! until the BLE path has been verified on hardware. It advertises the
//! Meshtastic service and maps the ToRadio/FromRadio/FromNum characteristics
//! onto the same `PhoneApi` and radio command queue as the serial transport.

use bt_hci::controller::ExternalController;
use bt_hci::param::{AddrKind, BdAddr};
use embassy_futures::join::join;
use embassy_futures::select::{select3, Either3};
use esp_radio::ble::controller::BleConnector;
use static_cell::StaticCell;
use trouble_host::att::{AttClient, AttReq};
use trouble_host::prelude::*;

use oximesh_node::phone_service::PhoneSession;

use crate::state::{PhoneEvent, BLE_CONNECTED, BLE_EVENTS};

/// The controller's TX power, set once at start-up. The ESP32-S3 BLE
/// controller has no call to change it while running (no
/// `esp_ble_tx_power_set` in the blob or ROM), so `/nexus BLE` only shows it.
pub const TX_POWER: esp_radio::ble::TxPower = esp_radio::ble::TxPower::P9;
const TX_POWER_DBM: i8 = 9;

/// `/nexus BLE` status.
pub static TX_POWER_HOOKS: oximesh_node::ble_power::Hooks = oximesh_node::ble_power::Hooks {
    get: || TX_POWER_DBM,
    set: None,
    help: "",
};

/// Number of simultaneous BLE connections supported by the host.
const CONNECTIONS_MAX: usize = 1;

/// L2CAP channels: ATT plus the signalling channel.
const L2CAP_CHANNELS_MAX: usize = 2;

/// Maximum number of persisted BLE bonds.
const BONDS_MAX: usize = 10;

/// Magic and version for the Rust-only bond cache.
const BOND_FILE_MAGIC: [u8; 4] = *b"OXB1";

/// One encoded bond: LTK, address, IRK, bonded flag and security level.
const BOND_RECORD_LEN: usize = 42;

/// The Meshtastic GATT service UUID, in BLE little-endian byte order.
const MESH_SERVICE_UUID: [u8; 16] = [
    0xfd, 0xea, 0x73, 0xe2, 0xca, 0x5d, 0xa8, 0x9f, 0x1f, 0x46, 0xa8, 0x15, 0x18, 0xb2, 0xa1, 0x6b,
];

/// Concrete controller type used by the ESP32-S3 radio driver.
pub type BleController = ExternalController<BleConnector<'static>, 20>;

#[cfg(not(feature = "persona-oxicore"))]
#[gatt_server]
struct Server {
    mesh: MeshtasticService,
}

/// With OxiCore the MeshCore app talks over the Nordic UART service, next to
/// the Meshtastic one (see `docs/meshcore-app.md`).
#[cfg(feature = "persona-oxicore")]
#[gatt_server]
struct Server {
    mesh: MeshtasticService,
    uart: NordicUartService,
}

/// Nordic UART, as upstream MeshCore's companion radio: the app writes one
/// frame per write to RX and gets one frame per notification on TX.
#[cfg(feature = "persona-oxicore")]
#[gatt_service(uuid = "6e400001-b5a3-f393-e0a9-e50e24dcca9e")]
struct NordicUartService {
    #[characteristic(
        uuid = "6e400002-b5a3-f393-e0a9-e50e24dcca9e",
        write,
        write_without_response,
        permissions(encrypted),
        value = heapless::Vec::new()
    )]
    rx: heapless::Vec<u8, 256>,
    #[characteristic(
        uuid = "6e400003-b5a3-f393-e0a9-e50e24dcca9e",
        read,
        notify,
        permissions(encrypted),
        value = heapless::Vec::new()
    )]
    tx: heapless::Vec<u8, 256>,
}

#[gatt_service(uuid = "6ba1b218-15a8-461f-9fa8-5dcae273eafd")]
struct MeshtasticService {
    #[characteristic(
        uuid = "f75c76d2-129e-4dad-a1dd-7866124401e7",
        write,
        write_without_response,
        permissions(encrypted),
        value = heapless::Vec::new()
    )]
    to_radio: heapless::Vec<u8, 512>,
    #[characteristic(
        uuid = "2c55e69e-4993-11ed-b878-0242ac120002",
        read,
        notify,
        permissions(encrypted),
        value = heapless::Vec::new()
    )]
    from_radio: heapless::Vec<u8, 512>,
    #[characteristic(
        uuid = "ed9da18c-a800-4f66-a670-aa7547e34453",
        read,
        notify,
        permissions(encrypted),
        value = 0u32
    )]
    from_num: u32,
}

struct Session {
    phone: PhoneSession,
    last_notified: u32,
    frame: heapless::Vec<u8, 512>,
    /// The MeshCore app, if it is on this connection.
    #[cfg(feature = "persona-oxicore")]
    meshcore: oximesh_node::mc_companion::UartLink,
}

impl Session {
    fn new() -> Self {
        Self {
            phone: PhoneSession::new(),
            last_notified: 0,
            frame: heapless::Vec::new(),
            #[cfg(feature = "persona-oxicore")]
            meshcore: oximesh_node::mc_companion::UartLink::default(),
        }
    }

    fn feed(&mut self, data: &[u8]) {
        crate::logln!("ble: ToRadio write {} bytes", data.len());
        self.phone.handle_frame(data);
    }

    fn read_from_radio(&mut self) -> usize {
        self.frame.clear();

        let mut encoded = [0u8; 512];
        let Some(result) = self.phone.next_raw(&mut encoded) else {
            crate::logln!("ble: FromRadio empty (active={})", self.phone.is_active());
            return 0;
        };

        match result {
            Ok(len) => {
                self.frame
                    .extend_from_slice(&encoded[..len])
                    .expect("encoded frame fits the BLE characteristic");
                crate::logln!("ble: FromRadio read {len} bytes");
                len
            }
            Err(error) => {
                crate::logln!("ble: FromRadio encode error: {error:?}");
                0
            }
        }
    }
}

/// Starts the BLE stack and advertises forever.
#[embassy_executor::task]
pub async fn run(controller: BleController) {
    static RESOURCES: StaticCell<
        HostResources<
            BleController,
            DefaultPacketPool,
            CONNECTIONS_MAX,
            L2CAP_CHANNELS_MAX,
            1,
            BONDS_MAX,
        >,
    > = StaticCell::new();
    let resources = RESOURCES.init(HostResources::new());

    let mut address_bytes = [0u8; 6];
    let mac = esp_hal::efuse::base_mac_address();
    address_bytes.copy_from_slice(mac.as_bytes());
    // A static random address has the top two bits of the most significant byte
    // set. Deriving it from the MAC keeps it stable across boots.
    address_bytes[5] |= 0xc0;

    let pairing_mode = crate::state::bluetooth_mode();
    let io_capabilities = match pairing_mode {
        oximesh_proto::meshtastic::Config_::BluetoothConfig_::PairingMode::NoPin => {
            IoCapabilities::NoInputNoOutput
        }
        _ => IoCapabilities::DisplayOnly,
    };
    let fixed_pin = configured_fixed_pin();
    trouble_host::set_fixed_passkey(fixed_pin);
    // The fixed PIN is not logged: logs reach the phone, USB and TCP, and
    // C++ does not log it either (review M-05).
    crate::state::set_ble_pin(fixed_pin);
    let stack = trouble_host::new(controller, resources)
        .set_random_address(Address::random(address_bytes))
        .set_io_capabilities(io_capabilities)
        .build();

    let stored_bonds = restore_bonds(&stack);
    if stored_bonds > 0 {
        crate::logln!("ble: restored {stored_bonds} bond(s)");
    }

    let runner = stack.runner();
    let mut peripheral = stack.peripheral();
    static NAME: StaticCell<heapless::String<22>> = StaticCell::new();
    let name = NAME.init(crate::state::ble_name());

    let server = Server::new_with_config(GapConfig::default(name.as_str()))
        .expect("BLE GATT server fits the attribute table");

    crate::logln!("ble: advertising as {}", name.as_str());
    let _ = join(
        runner_task(runner),
        advertise_loop(
            &mut peripheral,
            &server,
            &stack,
            name.as_str(),
            BdAddr::new(address_bytes),
        ),
    )
    .await;
}

/// Delay before retrying a failed host or advertising start.
///
/// Some controller HCI operations complete without ever suspending. A retry
/// loop with no delay would starve the single-threaded executor, freezing USB,
/// the display and the radio instead of leaving a usable node.
const RETRY_DELAY: embassy_time::Duration = embassy_time::Duration::from_secs(1);

/// Logs a BLE failure and also queues it for a connected phone client, so the
/// reason is visible over USB without a debug probe.
fn report(arguments: core::fmt::Arguments<'_>) {
    crate::state::log(arguments);
    let mut line = heapless::String::<64>::new();
    let _ = core::fmt::write(&mut line, arguments);
    crate::state::queue_log(line.as_str());
}

async fn runner_task<'d, C: Controller, P: PacketPool>(mut runner: Runner<'d, C, P>) {
    loop {
        if let Err(error) = runner.run().await {
            report(core::format_args!("ble: runner error: {error:?}"));
        }
        embassy_time::Timer::after(RETRY_DELAY).await;
    }
}

async fn advertise_loop<'values, C: Controller>(
    peripheral: &mut Peripheral<'values, C, DefaultPacketPool>,
    server: &Server<'values>,
    stack: &Stack<'_, C, DefaultPacketPool>,
    name: &str,
    address: BdAddr,
) {
    loop {
        match advertise(&mut *peripheral, server, name).await {
            Ok(Some(conn)) => {
                let _ = gatt_session(server, &conn, stack).await;
            }
            Ok(None) => {
                #[cfg(feature = "jentag")]
                be_a_tag(&mut *peripheral, stack, address).await;
            }
            Err(error) => {
                report(core::format_args!("ble: advertise error: {error:?}"));
                embassy_time::Timer::after(RETRY_DELAY).await;
            }
        }
    }
}

/// How long the node advertises itself before the tag has its turn (C++).
#[cfg(feature = "jentag")]
const NODE_TURN: embassy_time::Duration = embassy_time::Duration::from_secs(30);
#[cfg(feature = "jentag")]
const TAG_TURN: embassy_time::Duration = embassy_time::Duration::from_secs(10);

/// The key of the tag while it is on.
#[cfg(feature = "jentag")]
fn tag_key() -> Option<[u8; oximesh_nexus::commands::jentag::KEY_LEN]> {
    crate::state::with_nexus_vault(|vault| oximesh_nexus::commands::jentag::active_key(vault))
}

/// Advertises the owner's tag for its turn, then takes our `home` address
/// back: a phone would see another node without it.
#[cfg(feature = "jentag")]
async fn be_a_tag<C: Controller>(
    peripheral: &mut Peripheral<'_, C, DefaultPacketPool>,
    stack: &Stack<'_, C, DefaultPacketPool>,
    home: BdAddr,
) {
    use oximesh_nexus::commands::jentag;
    let Some(key) = tag_key() else { return };
    let mut address = jentag::address(&key);
    // The controller wants the last byte first.
    address.reverse();
    if set_address(stack, BdAddr::new(address)).await {
        let interval = embassy_time::Duration::from_secs(1);
        let parameters = AdvertisementParameters {
            interval_min: interval,
            interval_max: interval,
            ..Default::default()
        };
        let advert = jentag::advertisement(&key);
        let data = Advertisement::NonconnectableNonscannableUndirected { adv_data: &advert };
        match peripheral.advertise(&parameters, data).await {
            Ok(_advertiser) => embassy_time::Timer::after(TAG_TURN).await,
            Err(error) => report(core::format_args!("ble: tag not advertised: {error:?}")),
        }
    }
    while !set_address(stack, home).await {
        report(core::format_args!("ble: our address is not back yet"));
        embassy_time::Timer::after(RETRY_DELAY).await;
    }
}

/// Changes our address. The controller refuses that while it advertises, and
/// the host stops an advertiser a moment after it is dropped.
#[cfg(feature = "jentag")]
async fn set_address<C: Controller>(
    stack: &Stack<'_, C, DefaultPacketPool>,
    address: BdAddr,
) -> bool {
    for _ in 0..10 {
        let command = bt_hci::cmd::le::LeSetRandomAddr::new(address);
        if stack.command(command).await.is_ok() {
            return true;
        }
        embassy_time::Timer::after_millis(20).await;
    }
    false
}

/// Advertises the node until a phone connects; `None` when the tag is due.
async fn advertise<'values, 'server, C: Controller>(
    peripheral: &mut Peripheral<'values, C, DefaultPacketPool>,
    server: &'server Server<'values>,
    name: &str,
) -> Result<Option<GattConnection<'values, 'server, DefaultPacketPool>>, BleHostError<C::Error>> {
    let mut adv_data = [0u8; 31];
    let mut scan_data = [0u8; 31];

    let adv_len = AdStructure::encode_slice(
        &[
            AdStructure::Flags(LE_GENERAL_DISCOVERABLE | BR_EDR_NOT_SUPPORTED),
            AdStructure::CompleteServiceUuids128(&[MESH_SERVICE_UUID]),
        ],
        &mut adv_data,
    )
    .expect("advertisement data fits");

    let scan_len = encode_scan_response(name, &mut scan_data);

    let advertiser = peripheral
        .advertise(
            &Default::default(),
            Advertisement::ConnectableScannableUndirected {
                adv_data: &adv_data[..adv_len],
                scan_data: &scan_data[..scan_len],
            },
        )
        .await?;

    #[cfg(feature = "jentag")]
    let accepted = {
        use embassy_futures::select::{select, Either};
        let tag_due = async {
            loop {
                embassy_time::Timer::after(NODE_TURN).await;
                if tag_key().is_some() {
                    return;
                }
            }
        };
        match select(advertiser.accept(), tag_due).await {
            Either::First(accepted) => accepted,
            Either::Second(()) => return Ok(None),
        }
    };
    #[cfg(not(feature = "jentag"))]
    let accepted = advertiser.accept().await;
    let conn = accepted?.with_attribute_server(server)?;
    BLE_CONNECTED.store(true, core::sync::atomic::Ordering::Relaxed);
    crate::logln!("ble: connected");
    // Bonds are only produced when both sides request bonding. The phone app
    // does, and this flag is what makes the pairing persist across reboots.
    if let Err(error) = conn.raw().set_bondable(true) {
        crate::logln!("ble: set bondable failed: {error:?}");
    }
    if let Err(error) = conn.raw().request_security() {
        crate::logln!("ble: security request failed: {error:?}");
    }
    Ok(Some(conn))
}

/// The scan response: the name, and with OxiCore the Nordic UART UUID in
/// front of it so MeshCore apps find the node too (the advertisement itself
/// stays the Meshtastic one; phones merge both). The name is shortened when
/// both do not fit.
fn encode_scan_response(name: &str, out: &mut [u8; 31]) -> usize {
    #[cfg(feature = "persona-oxicore")]
    {
        use oximesh_node::mc_companion::protocol::transport;
        let uuids = [transport::NORDIC_UART_SERVICE];
        let (name, complete) = transport::scan_response_name(name);
        let name = if complete {
            AdStructure::CompleteLocalName(name.as_bytes())
        } else {
            AdStructure::ShortenedLocalName(name.as_bytes())
        };
        AdStructure::encode_slice(&[AdStructure::CompleteServiceUuids128(&uuids), name], out)
            .expect("scan response fits")
    }
    #[cfg(not(feature = "persona-oxicore"))]
    AdStructure::encode_slice(&[AdStructure::CompleteLocalName(name.as_bytes())], out)
        .expect("advertisement data fits")
}

async fn gatt_session<C: Controller, P: PacketPool>(
    server: &Server<'_>,
    conn: &GattConnection<'_, '_, P>,
    stack: &Stack<'_, C, P>,
) -> Result<(), Error> {
    let mut session = Session::new();

    loop {
        match select3(conn.next(), BLE_EVENTS.receive(), meshcore_tick(&session)).await {
            Either3::First(GattConnectionEvent::Disconnected { reason }) => {
                end_pairing();
                BLE_CONNECTED.store(false, core::sync::atomic::Ordering::Relaxed);
                crate::logln!("ble: disconnected: {reason:?}");
                break;
            }
            Either3::First(GattConnectionEvent::PassKeyDisplay(passkey)) => {
                let value = passkey.value();
                crate::state::set_ble_pin(Some(value));
                crate::state::set_ble_pairing(true);
                // A random PIN is shown on screen and logged, as C++; the
                // fixed one stays out of the log (review M-05).
                if configured_fixed_pin().is_none() {
                    crate::logln!("ble: pairing PIN {:06}", value);
                } else {
                    crate::logln!("ble: pairing, fixed PIN");
                }
            }
            Either3::First(GattConnectionEvent::PairingComplete {
                security_level,
                bond,
            }) => {
                end_pairing();
                crate::logln!(
                    "ble: pairing complete ({security_level:?}, bonded={})",
                    bond.is_some()
                );
                if !trusted(security_level) {
                    refuse(conn, stack, bond.as_ref());
                } else if bond.is_some() {
                    save_bonds(stack);
                }
            }
            // A resumed bond only shows up here: one made without the PIN
            // (Just Works, or while the mode was "no PIN") is refused too.
            Either3::First(GattConnectionEvent::Encrypted {
                security_level,
                bond,
            }) => {
                if !trusted(security_level) {
                    refuse(conn, stack, bond.as_ref());
                }
            }
            // As upstream: a central that failed pairing does not get to hold
            // the only connection.
            Either3::First(GattConnectionEvent::PairingFailed(reason)) => {
                end_pairing();
                crate::logln!("ble: pairing failed: {reason:?}, disconnecting");
                conn.raw().disconnect();
            }
            Either3::First(GattConnectionEvent::Gatt { event }) => {
                let reply = handle_gatt_event(server, conn, &mut session, event);
                match reply {
                    Ok(reply) => {
                        reply.send().await;
                        crate::logln!("ble: reply sent");
                    }
                    Err(error) => crate::logln!("ble: gatt error: {error:?}"),
                }
                serve_meshcore(server, conn, &mut session).await;
                notify_if_changed(server, conn, &mut session).await;
            }
            Either3::Third(()) => serve_meshcore(server, conn, &mut session).await,
            Either3::First(_) => {}
            Either3::Second(PhoneEvent::Packet(packet)) => {
                if session.phone.is_active() && !session.phone.push_packet(packet) {
                    crate::logln!("ble: packet queue full");
                }
                notify_if_changed(server, conn, &mut session).await;
            }
            Either3::Second(PhoneEvent::Log(text)) => {
                session.phone.push_log(text.as_str());
                notify_if_changed(server, conn, &mut session).await;
            }
            Either3::Second(PhoneEvent::Notice(notice)) => {
                session.phone.push_notification(notice);
                notify_if_changed(server, conn, &mut session).await;
            }
            #[cfg(feature = "xmodem")]
            Either3::Second(PhoneEvent::Xmodem(packet)) => {
                session.phone.push_xmodem(packet);
                notify_if_changed(server, conn, &mut session).await;
            }
        }
    }

    end_pairing();
    BLE_CONNECTED.store(false, core::sync::atomic::Ordering::Relaxed);
    session.phone.close();
    #[cfg(feature = "persona-oxicore")]
    session.meshcore.close();
    Ok(())
}

/// Wakes the session when a MeshCore push is queued while the app is here
/// (no polling).
async fn meshcore_tick(session: &Session) {
    #[cfg(feature = "persona-oxicore")]
    if session.meshcore.is_active() {
        oximesh_node::mc_companion::push_ready(oximesh_node::mc_companion::PushWaiter::Ble).await;
        return;
    }
    let _ = session;
    core::future::pending::<()>().await
}

/// Answers the MeshCore app's frames and sends its pushes, one notification
/// per frame.
#[cfg(feature = "persona-oxicore")]
async fn serve_meshcore<P: PacketPool>(
    server: &Server<'_>,
    conn: &GattConnection<'_, '_, P>,
    session: &mut Session,
) {
    if !session.meshcore.is_active() {
        return;
    }
    while let Some(frame) = session.meshcore.take() {
        let mut answer = oximesh_node::mc_companion::Answer::to(&frame);
        while let Some(out) = answer.next() {
            notify_meshcore(server, conn, &out).await;
        }
    }
    while let Some(push) = oximesh_node::mc_companion::take_push() {
        notify_meshcore(server, conn, &push).await;
    }
}

#[cfg(not(feature = "persona-oxicore"))]
async fn serve_meshcore<P: PacketPool>(
    _server: &Server<'_>,
    _conn: &GattConnection<'_, '_, P>,
    _session: &mut Session,
) {
}

#[cfg(feature = "persona-oxicore")]
async fn notify_meshcore<P: PacketPool>(
    server: &Server<'_>,
    conn: &GattConnection<'_, '_, P>,
    frame: &[u8],
) {
    if let Err(error) = server.uart.tx.notify_raw(conn, frame, false).await {
        crate::logln!("ble: MeshCore notify error: {error:?}");
    }
}

/// The configured fixed pairing PIN, or `None` in random-PIN/no-PIN modes.
fn configured_fixed_pin() -> Option<u32> {
    (crate::state::bluetooth_mode()
        == oximesh_proto::meshtastic::Config_::BluetoothConfig_::PairingMode::FixedPin)
        .then(|| crate::state::bluetooth_fixed_pin() % 1_000_000)
}

/// No screen answered at boot: a random PIN becomes the fixed one, as
/// nobody could read it.
pub fn no_screen() {
    oximesh_node::defaults::set_screen_found(false);
    let pin = configured_fixed_pin();
    trouble_host::set_fixed_passkey(pin);
    crate::state::set_ble_pin(pin);
}

/// Ends any pairing prompt: unlocks the screen and goes back to showing the
/// fixed PIN (or none), instead of blanking a fixed PIN after the first
/// connection.
fn end_pairing() {
    crate::state::set_ble_pairing(false);
    crate::state::set_ble_pin(configured_fixed_pin());
}

/// True when the pairing mode asks for a PIN, so only a pairing that used it
/// (MITM-protected, "authenticated") may use the services. Just Works only
/// encrypts, and any central can choose it (review EB-01; upstream MeshCore
/// and the nRF build require MITM too).
fn pin_required() -> bool {
    crate::state::bluetooth_mode()
        != oximesh_proto::meshtastic::Config_::BluetoothConfig_::PairingMode::NoPin
}

/// A link at `level` may use the services.
fn trusted(level: SecurityLevel) -> bool {
    !pin_required() || level == SecurityLevel::EncryptedAuthenticated
}

/// Drops a link that is encrypted without the PIN, and forgets its bond so
/// it cannot come back on it.
fn refuse<C: Controller, P: PacketPool>(
    conn: &GattConnection<'_, '_, P>,
    stack: &Stack<'_, C, P>,
    bond: Option<&BondInformation>,
) {
    crate::logln!("ble: link not paired with the PIN, disconnecting");
    if let Some(bond) = bond {
        if let Err(error) = stack.remove_bond_information(bond.identity) {
            crate::logln!("ble: remove bond failed: {error:?}");
        }
        save_bonds(stack);
    }
    conn.raw().disconnect();
}

fn handle_gatt_event<'stack, P: PacketPool>(
    server: &Server<'_>,
    conn: &GattConnection<'_, '_, P>,
    session: &mut Session,
    event: GattEvent<'stack, '_, P>,
) -> Result<Reply<'stack, P>, Error> {
    // The characteristics ask for encryption; with a PIN mode, encryption
    // from a Just Works pairing is not enough. Reject before anything is
    // read, written or subscribed.
    let level = conn
        .raw()
        .security_level()
        .unwrap_or(SecurityLevel::NoEncryption);
    if level == SecurityLevel::Encrypted && !trusted(level) {
        return event.reject(AttErrorCode::INSUFFICIENT_AUTHENTICATION);
    }
    match event {
        GattEvent::Read(event) => {
            let handle = event.handle();
            if handle == server.mesh.from_num.handle {
                let value = session.phone.notify_value();
                if let Err(error) = conn.set(&server.mesh.from_num, &value) {
                    crate::logln!("ble: FromNum set error: {error:?}");
                }
                event.accept()
            } else if handle == server.mesh.from_radio.handle {
                let offset = match event.payload().incoming() {
                    AttClient::Request(AttReq::Read { .. }) => 0,
                    AttClient::Request(AttReq::ReadBlob { offset, .. }) => usize::from(offset),
                    _ => 0,
                };
                if offset == 0 {
                    session.read_from_radio();
                }
                if let Err(error) = conn.set(&server.mesh.from_radio, &session.frame) {
                    crate::logln!("ble: FromRadio set error: {error:?}");
                }
                event.accept()
            } else {
                event.accept()
            }
        }
        GattEvent::Write(event) => {
            let handle = event.handle();
            if handle == server.mesh.to_radio.handle {
                event.with_data(|_offset, data| session.feed(data));
            } else if meshcore_write(server, handle) {
                #[cfg(feature = "persona-oxicore")]
                event.with_data(|_offset, data| session.meshcore.write(data));
            } else {
                crate::logln!("ble: unknown write handle {}", handle);
            }
            event.accept()
        }
        _ => {
            crate::logln!("ble: other GATT event");
            event.accept()
        }
    }
}

/// A write to the Nordic UART RX characteristic.
fn meshcore_write(server: &Server<'_>, handle: u16) -> bool {
    #[cfg(feature = "persona-oxicore")]
    return handle == server.uart.rx.handle;
    #[cfg(not(feature = "persona-oxicore"))]
    {
        let _ = (server, handle);
        false
    }
}

async fn notify_if_changed<P: PacketPool>(
    server: &Server<'_>,
    conn: &GattConnection<'_, '_, P>,
    session: &mut Session,
) {
    // Notify only when new data was produced. Notifying after a FromRadio read
    // would create a read -> notify -> read feedback loop.
    let value = session.phone.notify_value();
    if value == session.last_notified {
        return;
    }
    session.last_notified = value;

    if let Err(error) = server.mesh.from_num.notify(conn, &value, true).await {
        crate::logln!("ble: FromNum notify error: {error:?}");
    }
}

fn security_byte(level: SecurityLevel) -> u8 {
    match level {
        SecurityLevel::NoEncryption => 0,
        SecurityLevel::Encrypted => 1,
        SecurityLevel::EncryptedAuthenticated => 2,
    }
}

fn security_from_byte(value: u8) -> Option<SecurityLevel> {
    match value {
        0 => Some(SecurityLevel::NoEncryption),
        1 => Some(SecurityLevel::Encrypted),
        2 => Some(SecurityLevel::EncryptedAuthenticated),
        _ => None,
    }
}

fn encode_bonds(bonds: &[BondInformation]) -> heapless::Vec<u8, 512> {
    let mut out = heapless::Vec::new();
    if out.extend_from_slice(&BOND_FILE_MAGIC).is_err() {
        return out;
    }

    for bond in bonds.iter().take(BONDS_MAX) {
        let mut record = [0u8; BOND_RECORD_LEN];
        record[..16].copy_from_slice(&bond.ltk.to_le_bytes());
        record[16..23].copy_from_slice(&bond.identity.addr.to_bytes());
        if let Some(irk) = bond.identity.irk {
            record[23] = 1;
            record[24..40].copy_from_slice(&irk.0.get().to_le_bytes());
        }
        record[40] = u8::from(bond.is_bonded);
        record[41] = security_byte(bond.security_level);

        if out.extend_from_slice(&record).is_err() {
            break;
        }
    }

    out
}

fn decode_bond(record: &[u8]) -> Option<BondInformation> {
    if record.len() != BOND_RECORD_LEN {
        return None;
    }

    let mut ltk = [0u8; 16];
    ltk.copy_from_slice(&record[..16]);

    let mut address = [0u8; 6];
    address.copy_from_slice(&record[17..23]);
    address.reverse();
    let identity = Identity {
        addr: Address {
            kind: AddrKind::new(record[16]),
            addr: BdAddr::new(address),
        },
        irk: if record[23] == 0 {
            None
        } else {
            let mut key = [0u8; 16];
            key.copy_from_slice(&record[24..40]);
            Some(IdentityResolvingKey::from_le_bytes(key)?)
        },
    };

    Some(BondInformation::new(
        identity,
        LongTermKey::from_le_bytes(ltk),
        security_from_byte(record[41])?,
        record[40] != 0,
    ))
}

fn decode_bonds(bytes: &[u8]) -> heapless::Vec<BondInformation, BONDS_MAX> {
    let mut bonds = heapless::Vec::new();
    if bytes.is_empty() {
        return bonds;
    }

    if bytes.len() < BOND_FILE_MAGIC.len() || bytes[..4] != BOND_FILE_MAGIC {
        crate::logln!("ble: ignoring bond cache with a bad header");
        return bonds;
    }

    let body = &bytes[BOND_FILE_MAGIC.len()..];
    if !body.len().is_multiple_of(BOND_RECORD_LEN) {
        crate::logln!("ble: ignoring bond cache with a partial record");
        return bonds;
    }

    for record in body.chunks_exact(BOND_RECORD_LEN) {
        let Some(bond) = decode_bond(record) else {
            crate::logln!("ble: ignoring invalid bond record");
            continue;
        };
        if bonds.push(bond).is_err() {
            crate::logln!("ble: bond cache is full");
            break;
        }
    }

    bonds
}

fn restore_bonds<C: Controller, P: PacketPool>(stack: &Stack<'_, C, P>) -> usize {
    let mut restored = 0;
    for bond in decode_bonds(&crate::state::ble_bonds()) {
        match stack.add_bond_information(bond) {
            Ok(()) => restored += 1,
            Err(error) => crate::logln!("ble: restore bond failed: {error:?}"),
        }
    }
    restored
}

fn save_bonds<C: Controller, P: PacketPool>(stack: &Stack<'_, C, P>) {
    let bytes = stack.with_bond_information(encode_bonds);
    if bytes == crate::state::ble_bonds() {
        return;
    }
    crate::state::stage_ble_bonds(&bytes);
    crate::logln!("ble: persisted {} bond byte(s)", bytes.len());
}

/// A small helper used by the firmware to see whether BLE is compiled in.
pub fn enabled() -> bool {
    true
}
