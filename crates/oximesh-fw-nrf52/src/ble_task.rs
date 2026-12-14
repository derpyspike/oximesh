//! nRF52 SoftDevice Controller BLE transport.

use nrf_sdc::SoftdeviceController;
use static_cell::StaticCell;
use trouble_host::att::{AttClient, AttReq};
use trouble_host::prelude::*;

use oximesh_node::phone_service::PhoneSession;

use crate::state::{PhoneEvent, BLE_CONNECTED, BLE_EVENTS};

const CONNECTIONS_MAX: usize = 1;
const L2CAP_CHANNELS_MAX: usize = 2;
const BONDS_MAX: usize = 10;
const BOND_FILE_MAGIC: [u8; 4] = *b"OXB1";
const BOND_RECORD_LEN: usize = 42;

const MESH_SERVICE_UUID: [u8; 16] = [
    0xfd, 0xea, 0x73, 0xe2, 0xca, 0x5d, 0xa8, 0x9f, 0x1f, 0x46, 0xa8, 0x15, 0x18, 0xb2, 0xa1, 0x6b,
];

/// Concrete nRF SoftDevice Controller type.
pub type BleController = SoftdeviceController<'static>;

#[gatt_server]
struct Server {
    mesh: MeshtasticService,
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
}

impl Session {
    fn new() -> Self {
        Self {
            phone: PhoneSession::new(),
            last_notified: 0,
            frame: heapless::Vec::new(),
        }
    }

    fn feed(&mut self, data: &[u8]) {
        self.phone.handle_frame(data);
    }

    fn read_from_radio(&mut self) -> usize {
        self.frame.clear();
        let mut encoded = [0u8; 512];
        let Some(result) = self.phone.next_raw(&mut encoded) else {
            return 0;
        };
        match result {
            Ok(len) => {
                self.frame
                    .extend_from_slice(&encoded[..len])
                    .expect("encoded frame fits");
                len
            }
            Err(error) => {
                crate::logln!("ble: FromRadio encode error: {error:?}");
                0
            }
        }
    }
}

/// `/nexus BLE` status: the SoftDevice Controller's default 0 dBm. This
/// stack (no release board uses it; they run S140) has no live power
/// setting wired up.
pub static TX_POWER_HOOKS: oximesh_node::ble_power::Hooks = oximesh_node::ble_power::Hooks {
    get: || 0,
    set: None,
    help: "",
};

/// Starts the BLE stack and advertises forever.
#[embassy_executor::task]
pub async fn run(controller: BleController) {
    static RESOURCES: StaticCell<
        HostResources<DefaultPacketPool, CONNECTIONS_MAX, L2CAP_CHANNELS_MAX, 1, BONDS_MAX>,
    > = StaticCell::new();
    let resources = RESOURCES.init(HostResources::new());

    let mut address_bytes = [0u8; 6];
    let device_id = crate::state::device_id();
    for (target, source) in address_bytes.iter_mut().zip(device_id.iter()) {
        *target = *source;
    }
    address_bytes[5] |= 0xc0;

    let configured_mode = crate::state::bluetooth_mode();
    // Temporary nRF policy: always use the fixed PIN. The no-PIN path still
    // triggers a passkey prompt on some phones, and a headless board cannot
    // show a random PIN. Revisit when the random-PIN popup is implemented.
    let pairing_mode = oximesh_proto::meshtastic::Config_::BluetoothConfig_::PairingMode::FixedPin;
    if configured_mode != pairing_mode {
        crate::logln!("ble: pairing mode overridden to fixed PIN");
    }
    let io_capabilities = match pairing_mode {
        oximesh_proto::meshtastic::Config_::BluetoothConfig_::PairingMode::NoPin => {
            IoCapabilities::NoInputNoOutput
        }
        _ => IoCapabilities::DisplayOnly,
    };
    let fixed_pin = (pairing_mode
        == oximesh_proto::meshtastic::Config_::BluetoothConfig_::PairingMode::FixedPin)
        .then(|| crate::state::bluetooth_fixed_pin() % 1_000_000);
    crate::state::set_ble_pin(fixed_pin);

    let stack = trouble_host::new(controller, resources)
        .set_random_address(Address::random(address_bytes))
        .set_io_capabilities(io_capabilities)
        .set_passkey(fixed_pin)
        .build();
    let restored = restore_bonds(&stack);
    if restored > 0 {
        crate::logln!("ble: restored {} bond(s)", restored);
    }

    let runner = stack.runner();
    let mut peripheral = stack.peripheral();
    static NAME: StaticCell<heapless::String<22>> = StaticCell::new();
    let name = NAME.init(crate::state::ble_name());
    let server =
        Server::new_with_config(GapConfig::default(name.as_str())).expect("BLE GATT server fits");

    crate::logln!("ble: advertising as {}", name.as_str());
    let _ = embassy_futures::join::join(
        runner_task(runner),
        advertise_loop(&mut peripheral, &server, &stack, name.as_bytes()),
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

async fn runner_task<C: Controller, P: PacketPool>(mut runner: Runner<'_, C, P>) {
    loop {
        if let Err(error) = runner.run().await {
            report(core::format_args!("ble: runner error: {error:?}"));
        }
        embassy_time::Timer::after(RETRY_DELAY).await;
    }
}

async fn advertise_loop<'a, C: Controller>(
    peripheral: &mut Peripheral<'a, C, DefaultPacketPool>,
    server: &Server<'a>,
    stack: &Stack<'_, C, DefaultPacketPool>,
    name: &[u8],
) {
    loop {
        match advertise(peripheral, server, name).await {
            Ok(conn) => {
                let _ = gatt_session(server, &conn, stack).await;
            }
            Err(error) => {
                report(core::format_args!("ble: advertise error: {error:?}"));
                embassy_time::Timer::after(RETRY_DELAY).await;
            }
        }
    }
}

async fn advertise<'values, 'server, C: Controller>(
    peripheral: &mut Peripheral<'values, C, DefaultPacketPool>,
    server: &'server Server<'values>,
    name: &[u8],
) -> Result<GattConnection<'values, 'server, DefaultPacketPool>, BleHostError<C::Error>> {
    let mut adv_data = [0u8; 31];
    let mut scan_data = [0u8; 31];
    let adv_len = AdStructure::encode_slice(
        &[
            AdStructure::Flags(LE_GENERAL_DISCOVERABLE | BR_EDR_NOT_SUPPORTED),
            AdStructure::CompleteServiceUuids128(&[MESH_SERVICE_UUID]),
        ],
        &mut adv_data,
    )
    .expect("advertisement fits");
    let scan_len =
        AdStructure::encode_slice(&[AdStructure::CompleteLocalName(name)], &mut scan_data)
            .expect("scan data fits");
    let advertiser = peripheral
        .advertise(
            &Default::default(),
            Advertisement::ConnectableScannableUndirected {
                adv_data: &adv_data[..adv_len],
                scan_data: &scan_data[..scan_len],
            },
        )
        .await?;
    let conn = advertiser
        .accept()
        .await?
        .with_attribute_server(&server.server)?;
    BLE_CONNECTED.store(true, core::sync::atomic::Ordering::Relaxed);
    if let Err(error) = conn.raw().set_bondable(true) {
        crate::logln!("ble: set bondable failed: {error:?}");
    }
    if let Err(error) = conn.raw().request_security() {
        crate::logln!("ble: security request failed: {error:?}");
    }
    Ok(conn)
}

async fn gatt_session<C: Controller, P: PacketPool>(
    server: &Server<'_>,
    conn: &GattConnection<'_, '_, P>,
    stack: &Stack<'_, C, P>,
) -> Result<(), Error> {
    let mut session = Session::new();
    loop {
        match embassy_futures::select::select(conn.next(), BLE_EVENTS.receive()).await {
            embassy_futures::select::Either::First(GattConnectionEvent::Disconnected {
                reason,
            }) => {
                crate::logln!("ble: disconnected: {reason:?}");
                break;
            }
            embassy_futures::select::Either::First(GattConnectionEvent::PassKeyDisplay(
                passkey,
            )) => {
                crate::state::set_ble_pin(Some(passkey.value()));
                // Only an active prompt wakes and locks the screen (see
                // `state::set_ble_pairing`).
                crate::state::set_ble_pairing(true);
            }
            embassy_futures::select::Either::First(GattConnectionEvent::PairingComplete {
                security_level,
                bond,
            }) => {
                crate::state::set_ble_pin(None);
                crate::state::set_ble_pairing(false);
                crate::logln!(
                    "ble: paired ({security_level:?}, bonded={})",
                    bond.is_some()
                );
                if bond.is_some() {
                    save_bonds(stack);
                }
            }
            embassy_futures::select::Either::First(GattConnectionEvent::PairingFailed(reason)) => {
                crate::state::set_ble_pin(None);
                crate::state::set_ble_pairing(false);
                crate::logln!("ble: pairing failed: {reason:?}");
            }
            embassy_futures::select::Either::First(GattConnectionEvent::Gatt { event }) => {
                match handle_gatt_event(server, conn, &mut session, event) {
                    Ok(reply) => reply.send().await,
                    Err(error) => crate::logln!("ble: gatt error: {error:?}"),
                }
                notify_if_changed(server, conn, &mut session).await;
            }
            embassy_futures::select::Either::First(_) => {}
            embassy_futures::select::Either::Second(PhoneEvent::Packet(packet)) => {
                if session.phone.is_active() && !session.phone.push_packet(packet) {
                    crate::logln!("ble: packet queue full");
                }
                notify_if_changed(server, conn, &mut session).await;
            }
            embassy_futures::select::Either::Second(PhoneEvent::Log(text)) => {
                session.phone.push_log(text.as_str());
                notify_if_changed(server, conn, &mut session).await;
            }
            embassy_futures::select::Either::Second(PhoneEvent::Notice(notice)) => {
                session.phone.push_notification(notice);
                notify_if_changed(server, conn, &mut session).await;
            }
            #[cfg(feature = "xmodem")]
            embassy_futures::select::Either::Second(PhoneEvent::Xmodem(packet)) => {
                session.phone.push_xmodem(packet);
                notify_if_changed(server, conn, &mut session).await;
            }
        }
    }
    crate::state::set_ble_pin(None);
    crate::state::set_ble_pairing(false);
    BLE_CONNECTED.store(false, core::sync::atomic::Ordering::Relaxed);
    session.phone.close();
    Ok(())
}

fn handle_gatt_event<'stack, P: PacketPool>(
    server: &Server<'_>,
    conn: &GattConnection<'_, '_, P>,
    session: &mut Session,
    event: GattEvent<'stack, '_, P>,
) -> Result<Reply<'stack, P>, Error> {
    match event {
        GattEvent::Read(event) => {
            let handle = event.handle();
            if handle == server.mesh.from_num.handle {
                let value = session.phone.notify_value();
                let _ = conn.set(&server.mesh.from_num, &value);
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
                let _ = conn.set(&server.mesh.from_radio, &session.frame);
                event.accept()
            } else {
                event.accept()
            }
        }
        GattEvent::Write(event) => {
            if event.handle() == server.mesh.to_radio.handle {
                event.with_data(|_offset, data| session.feed(data));
            }
            event.accept()
        }
        _ => event.accept(),
    }
}

async fn notify_if_changed<P: PacketPool>(
    server: &Server<'_>,
    conn: &GattConnection<'_, '_, P>,
    session: &mut Session,
) {
    let value = session.phone.notify_value();
    if value == session.last_notified {
        return;
    }
    session.last_notified = value;
    let _ = server.mesh.from_num.notify(conn, &value, true).await;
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
    let _ = out.extend_from_slice(&BOND_FILE_MAGIC);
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

fn decode_bonds(bytes: &[u8]) -> heapless::Vec<BondInformation, BONDS_MAX> {
    let mut bonds = heapless::Vec::new();
    if bytes.len() < 4 || bytes[..4] != BOND_FILE_MAGIC {
        return bonds;
    }
    for record in bytes[4..].chunks_exact(BOND_RECORD_LEN) {
        let mut ltk = [0u8; 16];
        ltk.copy_from_slice(&record[..16]);
        let mut address = [0u8; 6];
        address.copy_from_slice(&record[17..23]);
        address.reverse();
        let identity = Identity {
            addr: Address {
                kind: bt_hci::param::AddrKind::new(record[16]),
                addr: bt_hci::param::BdAddr::new(address),
            },
            irk: if record[23] == 0 {
                None
            } else {
                let mut key = [0u8; 16];
                key.copy_from_slice(&record[24..40]);
                IdentityResolvingKey::from_le_bytes(key)
            },
        };
        let Some(level) = security_from_byte(record[41]) else {
            continue;
        };
        let _ = bonds.push(BondInformation::new(
            identity,
            LongTermKey::from_le_bytes(ltk),
            level,
            record[40] != 0,
        ));
    }
    bonds
}

fn restore_bonds<C: Controller, P: PacketPool>(stack: &Stack<'_, C, P>) -> usize {
    let mut restored = 0;
    for bond in decode_bonds(&crate::state::ble_bonds()) {
        if stack.add_bond_information(bond).is_ok() {
            restored += 1;
        }
    }
    restored
}

fn save_bonds<C: Controller, P: PacketPool>(stack: &Stack<'_, C, P>) {
    let bytes = stack.with_bond_information(encode_bonds);
    crate::state::stage_ble_bonds(&bytes);
}
