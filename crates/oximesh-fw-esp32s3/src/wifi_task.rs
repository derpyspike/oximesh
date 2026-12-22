// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! WiFi station and TCP StreamAPI server.
//!
//! WiFi is enabled only when `/prefs/config.proto` has a non-empty SSID. The
//! task connects (and reconnects, as C++) with DHCP, then listens on TCP 4403
//! and speaks the same StreamAPI framing as the serial transport. In A/B update mode it also
//! takes firmware uploads on TCP 3232 (see [`crate::ota`]).

use embassy_futures::join::{join, join3};
use embassy_futures::select::{select, Either};
use embassy_net::tcp::TcpSocket;
use embassy_net::{Ipv4Address, Ipv4Cidr, Runner, Stack, StackResources, StaticConfigV4};
use embassy_time::{with_timeout, Duration, Timer};
use esp_radio::wifi::sta::StationConfig;
use esp_radio::wifi::{
    AuthenticationMethodConfig, Interface, Password, PowerSaveMode, Ssid, WifiController,
};
use oximesh_node::phone_service::PhoneSession;
use oximesh_phone::Decoder;
use oximesh_proto::meshtastic::Config_;
use static_cell::StaticCell;

use crate::state::{self, PhoneEvent, WIFI_EVENTS, WIFI_READY};

/// The phone API socket's buffers: 4 KiB each in PSRAM; 2 KiB as statics on
/// a board without it (as the earlier phone + RNode server had).
#[cfg(oximesh_psram)]
const PHONE_BUFFER: usize = 4096;
#[cfg(not(oximesh_psram))]
const PHONE_BUFFER: usize = 2048;

/// A socket buffer for the rest of the program, kept out of the internal RAM
/// the main stack gets where that is possible (it is what is left after the
/// statics; booting needs about 31 KB of it):
/// - with PSRAM, placed there once;
/// - without, a static as before: on the heap the buffers left the Heltec V3
///   too little for LittleFS, whose saves briefly need up to 28 KB, and it
///   panicked on a config save (2026-12-03).
/// Plain bytes only, which PSRAM takes (no atomics).
macro_rules! socket_buffer {
    ($len:expr) => {{
        #[cfg(oximesh_psram)]
        {
            state::place_for_good([0u8; $len])
        }
        #[cfg(not(oximesh_psram))]
        {
            static BUFFER: StaticCell<[u8; $len]> = StaticCell::new();
            BUFFER.init([0u8; $len])
        }
    }};
}

/// The size of a port's spare socket buffer (see [`TakeOver`]): as the
/// main one in PSRAM; 256 bytes as statics on a board without it, where
/// internal RAM is the main stack's (a client served on it is slower, not
/// refused).
const fn spare(len: usize) -> usize {
    if cfg!(oximesh_psram) {
        len
    } else {
        256
    }
}

/// Meshtastic TCP phone API port.
pub const PHONE_API_PORT: u16 = 4403;

/// Sockets: DHCP, DNS, NTP, phone API (two, see [`TakeOver`]), OTA, MQTT,
/// (with the RNode persona) two for KISS, (with OxiCore) two for the
/// MeshCore app and (with the IP modem) two for its client. A slot is
/// internal RAM, so a build has only its own.
const SOCKETS: usize =
    7 + if cfg!(feature = "persona-rnode") {
        2
    } else {
        0
    } + if cfg!(feature = "persona-oxicore") {
        2
    } else {
        0
    } + if cfg!(feature = "ip-modem") { 2 } else { 0 };
static RESOURCES: StaticCell<StackResources<SOCKETS>> = StaticCell::new();

/// Two sockets on one port, so a client that connects while another is
/// served takes its place, as upstream MeshCore's `SerialWifiInterface`
/// does. With one socket, a phone that left Wi-Fi without closing held the
/// port until the keep-alive gave up, minutes later, and its return was
/// refused all that time (review TC-01). The new client is served on
/// whichever socket accepted it.
struct TakeOver<'a> {
    port: u16,
    sockets: [TcpSocket<'a>; 2],
    current: usize,
}

impl<'a> TakeOver<'a> {
    /// `setup` sets the timeouts; they last across connections.
    fn new(
        stack: Stack<'a>,
        port: u16,
        main: (&'a mut [u8], &'a mut [u8]),
        spare: (&'a mut [u8], &'a mut [u8]),
        setup: fn(&mut TcpSocket<'_>),
    ) -> Self {
        let mut sockets = [
            TcpSocket::new(stack, main.0, main.1),
            TcpSocket::new(stack, spare.0, spare.1),
        ];
        for socket in &mut sockets {
            setup(socket);
        }
        Self {
            port,
            sockets,
            current: 0,
        }
    }

    /// Waits for a client on either socket; it becomes the current one.
    async fn first_client(&mut self) {
        loop {
            let [a, b] = &mut self.sockets;
            let won = match select(a.accept(self.port), b.accept(self.port)).await {
                Either::First(Ok(())) => Some(0),
                Either::Second(Ok(())) => Some(1),
                Either::First(Err(error)) | Either::Second(Err(error)) => {
                    crate::logln!("wifi: accept on {} failed: {error:?}", self.port);
                    None
                }
            };
            match won {
                Some(index) => {
                    // The other one is still listening: it is set up again
                    // as the spare.
                    self.sockets[1 - index].abort();
                    self.current = index;
                    return;
                }
                None => {
                    for socket in &mut self.sockets {
                        socket.abort();
                    }
                    Timer::after(Duration::from_secs(1)).await;
                }
            }
        }
    }

    /// The current client's socket and the spare one.
    fn pair(&mut self) -> (&mut TcpSocket<'a>, &mut TcpSocket<'a>) {
        let [a, b] = &mut self.sockets;
        if self.current == 0 {
            (a, b)
        } else {
            (b, a)
        }
    }

    /// Ends the current client's connection. After a takeover, or when a
    /// new client connected meanwhile, the new client becomes the current
    /// one and this returns true; otherwise both sockets are reset for
    /// [`Self::first_client`]. A client that left is closed properly (FIN),
    /// but not waited for long.
    async fn finish(&mut self, replaced: bool) -> bool {
        let port = self.port;
        let (current, spare) = self.pair();
        if replaced {
            crate::logln!("wifi: a new client on {port} replaces the old one");
            current.abort();
            let _ = with_timeout(Duration::from_secs(1), current.flush()).await;
            self.current = 1 - self.current;
            return true;
        }
        current.close();
        let _ = with_timeout(Duration::from_secs(2), current.flush()).await;
        current.abort();
        // The spare still listens from `until_replaced`: a client that
        // connected while the last one left is on it, perhaps still in its
        // handshake, and aborting it would reset that client (every other
        // quick reconnect, 2026-12-19). It becomes the current one instead.
        use embassy_net::tcp::State;
        for _ in 0..50 {
            if spare.state() != State::SynReceived {
                break;
            }
            Timer::after(Duration::from_millis(20)).await;
        }
        if spare.state() == State::Established {
            crate::logln!("wifi: a client on {port} came while the last one left");
            self.current = 1 - self.current;
            return true;
        }
        spare.abort();
        false
    }
}

/// Runs `session` for the current client until it ends, or until a new
/// client arrives on `spare` (then true). Dropping the session mid-way is
/// fine: its connection is being dropped too. The caller pins the session:
/// passed by value, it was stored twice in the task (7.5 KB more RAM).
async fn until_replaced<F: core::future::Future>(
    spare: &mut TcpSocket<'_>,
    port: u16,
    mut session: core::pin::Pin<&mut F>,
) -> bool {
    match select(session.as_mut(), spare.accept(port)).await {
        Either::First(_) => false,
        Either::Second(Ok(())) => true,
        Either::Second(Err(error)) => {
            crate::logln!("wifi: spare accept on {port} failed: {error:?}");
            session.await;
            false
        }
    }
}

/// Builds the station configuration from `/prefs/config.proto`.
pub fn station_config() -> Option<(StationConfig, heapless::String<33>)> {
    let network = state::config().network().cloned().unwrap_or_default();
    if !network.wifi_enabled || network.wifi_ssid.is_empty() {
        return None;
    }

    let ssid = match Ssid::try_from(network.wifi_ssid.as_str()) {
        Ok(ssid) => ssid,
        Err(error) => {
            crate::logln!("wifi: invalid SSID: {error:?}");
            return None;
        }
    };
    let auth = if network.wifi_psk.is_empty() {
        AuthenticationMethodConfig::Open
    } else {
        match Password::try_from(network.wifi_psk.as_str()) {
            Ok(password) => AuthenticationMethodConfig::Wpa2Personal(password),
            Err(error) => {
                crate::logln!("wifi: invalid PSK: {error:?}");
                return None;
            }
        }
    };

    Some((
        StationConfig::default()
            .with_ssid(ssid)
            .with_authentication(auth),
        network.wifi_ssid.clone(),
    ))
}

/// An address from the config: C++ hands the stored `uint32` to Arduino
/// `IPAddress`, which takes the first octet from the lowest byte.
fn config_ipv4(raw: u32) -> Ipv4Address {
    Ipv4Address::from(raw.to_le_bytes())
}

/// The static IPv4 setup (C++ `WiFi.config`), or `None` for DHCP: not
/// static, no address, or an address the stack cannot take as its own.
fn static_ipv4(network: &Config_::NetworkConfig) -> Option<StaticConfigV4> {
    if network.address_mode != Config_::NetworkConfig_::AddressMode::Static {
        return None;
    }
    let v4 = network.ipv4_config().filter(|v4| v4.ip != 0)?;
    let address = config_ipv4(v4.ip);
    if address.is_unspecified() || address.is_multicast() || address.is_broadcast() {
        crate::logln!("wifi: static address {address} unusable, using DHCP");
        return None;
    }
    let prefix = u32::from_be_bytes(v4.subnet.to_le_bytes()).leading_ones() as u8;
    let mut dns = heapless::Vec::new();
    if v4.dns != 0 {
        let _ = dns.push(config_ipv4(v4.dns));
    }
    Some(StaticConfigV4 {
        address: Ipv4Cidr::new(address, prefix),
        gateway: (v4.gateway != 0).then(|| config_ipv4(v4.gateway)),
        dns_servers: dns,
    })
}

/// Connects to the configured WiFi network and serves the TCP phone API.
#[embassy_executor::task]
pub async fn run(
    mut controller: WifiController<'static>,
    interface: Interface,
    ssid: heapless::String<33>,
) {
    let network = state::config().network().cloned().unwrap_or_default();
    let net_config = match static_ipv4(&network) {
        Some(static_config) => embassy_net::Config::ipv4_static(static_config),
        None => embassy_net::Config::dhcpv4(Default::default()),
    };

    // The seed picks TCP initial sequence numbers, ephemeral ports and the
    // DNS and DHCP IDs: from the hardware RNG (the radio is on by now, so it
    // is a true random source), or they repeat on every boot (review TC-05).
    let mut seed = [0u8; 8];
    esp_hal::rng::Rng::new().read(&mut seed);
    let (stack, runner) = embassy_net::new(
        interface,
        net_config,
        RESOURCES.init(StackResources::new()),
        u64::from_le_bytes(seed),
    );

    join(runner_task(runner), async move {
        controller
            .set_power_saving(PowerSaveMode::Minimum)
            .expect("WiFi power save");
        join(
            keep_connected(controller, stack, ssid.as_str()),
            server_after_dhcp(stack),
        )
        .await;
    })
    .await;
}

async fn runner_task(mut runner: Runner<'static, Interface>) -> ! {
    runner.run().await
}

/// Signal of the associated access point in dBm, `None` if it can't be read.
fn read_rssi(controller: &WifiController<'static>) -> Option<i8> {
    let rssi = controller.rssi().ok()?;
    i8::try_from(rssi).ok()
}

/// Keeps the station on the network, as C++ `reconnectWiFi`: a failed
/// attempt is retried (5 s later), and so is a dropped link (1 s later), for
/// as long as the node runs. A hidden network can be missed by one scan.
async fn keep_connected(
    mut controller: WifiController<'static>,
    stack: Stack<'static>,
    ssid: &str,
) -> ! {
    let mut failures = 0u32;
    loop {
        if failures == 0 {
            crate::logln!("wifi: connecting to {ssid}");
        }
        match controller.connect_async().await {
            Ok(info) => {
                failures = 0;
                state::set_wifi_status(false, ssid, [0; 4]);
                state::set_wifi_bssid(Some(info.bssid));
                crate::logln!(
                    "wifi: connected to {} ch{}",
                    info.ssid.as_str(),
                    info.channel
                );
                let dropped = match select(
                    stack.wait_config_up(),
                    controller.wait_for_disconnect_async(),
                )
                .await
                {
                    Either::First(()) => {
                        if let Some(config) = stack.config_v4() {
                            crate::logln!("wifi: IP {}", config.address.address());
                            state::set_wifi_status(true, ssid, config.address.address().octets());
                        }
                        // The Nexus WIFI command shows the AP signal like C++
                        // `WiFi.RSSI()`; commands cannot reach the controller,
                        // so keep a reading fresh while the link is up.
                        let refresh_rssi = async {
                            loop {
                                state::set_wifi_rssi(read_rssi(&controller));
                                Timer::after(Duration::from_secs(30)).await;
                            }
                        };
                        match select(controller.wait_for_disconnect_async(), refresh_rssi).await {
                            Either::First(dropped) => dropped,
                            Either::Second(never) => never,
                        }
                    }
                    Either::Second(dropped) => dropped,
                };
                state::set_wifi_status(false, ssid, [0; 4]);
                match dropped {
                    Ok(info) => crate::logln!("wifi: disconnected ({:?})", info.reason),
                    Err(error) => crate::logln!("wifi: disconnected ({error:?})"),
                }
                Timer::after(Duration::from_secs(1)).await;
            }
            Err(error) => {
                failures += 1;
                // Unblocks the boot wait for WiFi; later failures are quiet
                // but for every tenth, so a missing AP does not flood the log.
                if failures == 1 {
                    let _ = WIFI_READY.try_send(false);
                }
                if failures == 1 || failures % 10 == 0 {
                    crate::logln!("wifi: connect failed ({failures}x), retrying: {error:?}");
                }
                Timer::after(Duration::from_secs(5)).await;
            }
        }
    }
}

/// Starts the network services once the first DHCP lease (or static
/// address) is up; they then live across reconnects.
async fn server_after_dhcp(stack: Stack<'static>) {
    if with_timeout(Duration::from_secs(15), stack.wait_config_up())
        .await
        .is_err()
    {
        // Lets the boot go on (BLE waits for this); keep waiting.
        let _ = WIFI_READY.try_send(false);
        stack.wait_config_up().await;
    }
    let _ = WIFI_READY.try_send(true);
    crate::logln!("wifi: servers starting");

    #[cfg(feature = "persona-rnode")]
    let services = join3(
        join(phone_server(stack), rnode_server(stack)),
        ota_server(stack),
        mqtt_client(stack),
    );
    #[cfg(not(feature = "persona-rnode"))]
    let services = join3(phone_server(stack), ota_server(stack), mqtt_client(stack));
    #[cfg(feature = "ip-modem")]
    let services = join(services, ip_modem_server(stack));
    #[cfg(feature = "persona-oxicore")]
    let _ = join3(services, ntp_client(stack), meshcore_app_server(stack)).await;
    #[cfg(not(feature = "persona-oxicore"))]
    let _ = join(services, ntp_client(stack)).await;
}

/// C++ asks the NTP server again 12 hours after an answer.
const NTP_INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);

/// C++ looks every 5 minutes until it has an answer.
const NTP_RETRY: Duration = Duration::from_secs(5 * 60);

/// One try: the name lookup, the request and the wait for the answer.
const NTP_TIMEOUT: Duration = Duration::from_secs(15);

/// Sets the clock from the configured NTP server (C++ `reconnectWiFi`):
/// once the network is up, then every 12 hours. Without it a node that
/// reboots with only Wi-Fi has no time until a phone connects. No server
/// name in the config means no NTP.
async fn ntp_client(stack: Stack<'static>) -> ! {
    loop {
        let server = state::config()
            .network()
            .map(|network| network.ntp_server.clone())
            .unwrap_or_default();
        let answer = if server.is_empty() {
            None
        } else {
            with_timeout(NTP_TIMEOUT, ntp_time(stack, server.as_str()))
                .await
                .ok()
                .flatten()
        };
        let wait = match answer {
            Some(epoch) => {
                state::set_wall_clock(state::ClockQuality::Ntp, epoch, false);
                crate::logln!("ntp: clock set from {} ({epoch})", server.as_str());
                NTP_INTERVAL
            }
            None => {
                if !server.is_empty() {
                    crate::logln!("ntp: no answer from {}", server.as_str());
                }
                NTP_RETRY
            }
        };
        Timer::after(wait).await;
    }
}

/// Asks `server` once and waits for its answer. `None` when the name does
/// not resolve or the request cannot go out.
async fn ntp_time(stack: Stack<'static>, server: &str) -> Option<u32> {
    use embassy_net::udp::{PacketMetadata, UdpSocket};
    use oximesh_node::ntp;

    let address = *stack
        .dns_query(server, embassy_net::dns::DnsQueryType::A)
        .await
        .ok()?
        .first()?;
    let mut rx_meta = [PacketMetadata::EMPTY; 1];
    let mut tx_meta = [PacketMetadata::EMPTY; 1];
    // An answer with extension fields still fits; a longer one is dropped.
    let mut rx = [0u8; 2 * ntp::PACKET_LEN];
    let mut tx = [0u8; ntp::PACKET_LEN];
    let mut socket = UdpSocket::new(stack, &mut rx_meta, &mut rx, &mut tx_meta, &mut tx);
    socket.bind(0).ok()?;

    let mut nonce = [0u8; 8];
    state::random_bytes(&mut nonce);
    let nonce = u64::from_le_bytes(nonce);
    socket
        .send_to(&ntp::request(nonce), (address, ntp::PORT))
        .await
        .ok()?;
    loop {
        // Anything else that arrives on the port is not the answer: wait on.
        let epoch = socket
            .recv_from_with(|answer, _| ntp::epoch_seconds(answer, nonce))
            .await;
        if epoch.is_some() {
            return epoch;
        }
    }
}

/// The MeshCore companion port (upstream `TCP_PORT`).
#[cfg(feature = "persona-oxicore")]
const MESHCORE_APP_PORT: u16 = 5000;

/// The MeshCore app over TCP 5000, one at a time (upstream
/// `SerialWifiInterface`).
#[cfg(feature = "persona-oxicore")]
async fn meshcore_app_server(stack: Stack<'static>) -> ! {
    use oximesh_node::mc_companion;

    let mut port = TakeOver::new(
        stack,
        MESHCORE_APP_PORT,
        (socket_buffer!(512), socket_buffer!(1024)),
        (socket_buffer!(spare(512)), socket_buffer!(spare(1024))),
        // A phone that walked away is noticed by the keep-alive; one that
        // comes back takes over at once.
        |socket| {
            socket.set_keep_alive(Some(Duration::from_secs(60)));
            socket.set_timeout(Some(Duration::from_secs(180)));
        },
    );
    loop {
        port.first_client().await;
        loop {
            crate::logln!("meshcore app: client connected");
            mc_companion::session_started();
            let replaced = {
                let (current, spare) = port.pair();
                let session = core::pin::pin!(serve_meshcore_app(current));
                until_replaced(spare, MESHCORE_APP_PORT, session).await
            };
            mc_companion::session_ended();
            crate::logln!("meshcore app: client disconnected");
            if !port.finish(replaced).await {
                break;
            }
        }
    }
}

#[cfg(feature = "persona-oxicore")]
async fn serve_meshcore_app(socket: &mut TcpSocket<'_>) -> Result<(), ()> {
    use oximesh_node::mc_companion::{self, protocol};

    let mut decoder = protocol::transport::StreamDecoder::new();
    let mut buffer = [0u8; 256];
    loop {
        while let Some(push) = mc_companion::take_push() {
            write_meshcore_frame(socket, &push).await?;
        }
        // Reading is cancel-safe: unread bytes stay in the socket. A queued
        // push wakes it (no polling).
        let read = match select(
            socket.read(&mut buffer),
            mc_companion::push_ready(mc_companion::PushWaiter::Tcp),
        )
        .await
        {
            Either::First(read) => read.map_err(|_| ())?,
            Either::Second(()) => continue,
        };
        if read == 0 {
            return Ok(());
        }
        for &byte in &buffer[..read] {
            let Some(frame) = decoder.push(byte) else {
                continue;
            };
            let mut answer = mc_companion::Answer::to(&frame);
            while let Some(out) = answer.next() {
                write_meshcore_frame(socket, &out).await?;
            }
        }
    }
}

#[cfg(feature = "persona-oxicore")]
async fn write_meshcore_frame(socket: &mut TcpSocket<'_>, frame: &[u8]) -> Result<(), ()> {
    write_all(
        socket,
        &oximesh_node::mc_companion::protocol::transport::header(frame.len()),
    )
    .await?;
    write_all(socket, frame).await
}

/// MQTT keepalive, as PubSubClient (`MQTT_KEEPALIVE`).
const MQTT_KEEPALIVE_SECS: u16 = 15;

/// The direct broker connection (C++ PubSubClient): connect, subscribe to
/// the downlink topics, publish what `oximesh_node::mqtt` queues and hand
/// broker messages back to it. A failed connect waits 30 s, as C++.
async fn mqtt_client(stack: Stack<'static>) -> ! {
    use oximesh_node::mqtt;

    let rx = socket_buffer!(1024);
    let tx = socket_buffer!(1024);
    let incoming = socket_buffer!(1024);
    let out = socket_buffer!(512);
    loop {
        if !mqtt::wants_direct_link() {
            Timer::after(Duration::from_secs(5)).await;
            continue;
        }
        let broker = mqtt::broker();
        let address = match stack
            .dns_query(broker.host.as_str(), embassy_net::dns::DnsQueryType::A)
            .await
        {
            Ok(addresses) if !addresses.is_empty() => addresses[0],
            _ => {
                crate::logln!("mqtt: cannot resolve {}", broker.host.as_str());
                Timer::after(Duration::from_secs(30)).await;
                continue;
            }
        };
        let embassy_net::IpAddress::Ipv4(ip) = address;
        mqtt::PRIVATE_BROKER.store(
            mqtt::is_private(ip.octets()),
            core::sync::atomic::Ordering::Relaxed,
        );
        let mut socket = TcpSocket::new(stack, &mut *rx, &mut *tx);
        socket.set_timeout(Some(Duration::from_secs(
            3 * u64::from(MQTT_KEEPALIVE_SECS),
        )));
        if socket.connect((ip, broker.port)).await.is_err() {
            crate::logln!(
                "mqtt: cannot reach {}:{}",
                broker.host.as_str(),
                broker.port
            );
            Timer::after(Duration::from_secs(30)).await;
            continue;
        }
        let refused = mqtt_session(&mut socket, &broker, incoming, out).await;
        mqtt::CONNECTED.store(false, core::sync::atomic::Ordering::Relaxed);
        socket.abort();
        let _ = socket.flush().await;
        crate::logln!("mqtt: disconnected");
        let wait = if refused { 30 } else { 1 };
        Timer::after(Duration::from_secs(wait)).await;
    }
}

/// One connection. Returns true when the broker refused or never answered.
async fn mqtt_session(
    socket: &mut TcpSocket<'_>,
    broker: &oximesh_node::mqtt::Broker,
    incoming: &mut [u8; 1024],
    out: &mut [u8; 512],
) -> bool {
    use embassy_futures::select::{select3, Either3};
    use oximesh_mqtt::{decode, Incoming};
    use oximesh_node::mqtt;

    let client_id = mqtt::node_id(state::our_num());
    let login = oximesh_mqtt::Connect {
        client_id: client_id.as_str(),
        username: (!broker.username.is_empty()).then_some(broker.username.as_str()),
        password: Some(broker.password.as_str()),
        keepalive_secs: MQTT_KEEPALIVE_SECS,
    };
    let Ok(len) = oximesh_mqtt::connect(out, &login) else {
        return true;
    };
    if write_all(socket, &out[..len]).await.is_err() {
        return true;
    }
    let mut filled = 0;
    let accepted = with_timeout(Duration::from_secs(15), async {
        loop {
            match socket.read(&mut incoming[filled..]).await {
                Ok(0) | Err(_) => return None,
                Ok(read) => filled += read,
            }
            if let Ok((Incoming::ConnAck(code), used)) = decode(&incoming[..filled]) {
                incoming.copy_within(used..filled, 0);
                filled -= used;
                return Some(code);
            }
        }
    })
    .await;
    match accepted {
        Ok(Some(0)) => {}
        Ok(Some(code)) => {
            crate::logln!("mqtt: broker refused the login (code {code})");
            return true;
        }
        _ => {
            crate::logln!("mqtt: no CONNACK");
            return true;
        }
    }
    mqtt::CONNECTED.store(true, core::sync::atomic::Ordering::Relaxed);
    crate::logln!(
        "mqtt: connected to {}:{}",
        broker.host.as_str(),
        broker.port
    );

    for (index, topic) in mqtt::subscriptions().iter().enumerate() {
        let Ok(len) = oximesh_mqtt::subscribe(out, index as u16 + 1, topic, 1) else {
            continue;
        };
        if write_all(socket, &out[..len]).await.is_err() {
            return false;
        }
    }

    // PINGREQ goes out when we have sent nothing for a keep-alive period,
    // counted from the last write: a timer made anew each turn was reset by
    // every incoming message, so a busy downlink starved it and the broker
    // dropped us at 1.5 x keep-alive (review TC-03).
    let keepalive = Duration::from_secs(u64::from(MQTT_KEEPALIVE_SECS));
    let mut last_sent = embassy_time::Instant::now();
    let mut unanswered_pings = 0u8;
    // Bytes still to drop of a packet too large for `incoming`.
    let mut skip = 0usize;
    loop {
        if !mqtt::wants_direct_link() {
            if let Ok(len) = oximesh_mqtt::disconnect(out) {
                let _ = write_all(socket, &out[..len]).await;
            }
            return false;
        }
        while let Some(publish) = mqtt::take() {
            let Ok(len) = oximesh_mqtt::publish(out, &publish.topic, &publish.payload, false)
            else {
                continue;
            };
            if write_all(socket, &out[..len]).await.is_err() {
                mqtt::put_back(publish);
                return false;
            }
            last_sent = embassy_time::Instant::now();
        }
        match select3(
            socket.read(&mut incoming[filled..]),
            mqtt::QUEUED.wait(),
            Timer::at(last_sent + keepalive),
        )
        .await
        {
            Either3::First(Ok(0)) | Either3::First(Err(_)) => return false,
            Either3::First(Ok(read)) => {
                filled += read;
                if skip > 0 {
                    let dropped = skip.min(filled);
                    incoming.copy_within(dropped..filled, 0);
                    filled -= dropped;
                    skip -= dropped;
                }
                loop {
                    match decode(&incoming[..filled]) {
                        Ok((message, used)) => {
                            match message {
                                Incoming::Publish {
                                    payload, packet_id, ..
                                } => {
                                    if let Some(frame) = mqtt::downlink(payload) {
                                        let _ = state::RADIO_COMMANDS
                                            .try_send(state::RadioCommand::MqttDownlink(frame));
                                    }
                                    if let Some(id) = packet_id {
                                        if let Ok(len) = oximesh_mqtt::puback(out, id) {
                                            if write_all(socket, &out[..len]).await.is_ok() {
                                                last_sent = embassy_time::Instant::now();
                                            }
                                        }
                                    }
                                }
                                Incoming::PingResp => unanswered_pings = 0,
                                _ => {}
                            }
                            incoming.copy_within(used..filled, 0);
                            filled -= used;
                        }
                        Err(oximesh_mqtt::Error::Incomplete) if filled < incoming.len() => break,
                        // Larger than our buffer, or not understood: skip
                        // exactly that packet. Dropping only the buffered
                        // part read its tail as new packets (review TC-06).
                        Err(_) => match oximesh_mqtt::packet_len(&incoming[..filled]) {
                            Ok(total) if total <= filled => {
                                incoming.copy_within(total..filled, 0);
                                filled -= total;
                            }
                            Ok(total) => {
                                crate::logln!("mqtt: skipping a {total}-byte packet");
                                skip = total - filled;
                                filled = 0;
                                break;
                            }
                            // The header itself is broken: the stream is lost.
                            Err(_) => return false,
                        },
                    }
                }
            }
            Either3::Second(()) => {}
            Either3::Third(()) => {
                if unanswered_pings >= 2 {
                    crate::logln!("mqtt: broker stopped answering");
                    return false;
                }
                if let Ok(len) = oximesh_mqtt::pingreq(out) {
                    if write_all(socket, &out[..len]).await.is_err() {
                        return false;
                    }
                    unanswered_pings += 1;
                }
                last_sent = embassy_time::Instant::now();
            }
        }
    }
}

/// Unified OTA protocol port (the loader uses the same one).
const OTA_PORT: u16 = 3232;
/// The longest one client may hold the OTA port, upload included (review
/// M-07.3, Jenny 2026-12-22: a session deadline). Wi-Fi uploads took 59 s
/// and 79 s on Delcatty and Cherubi; the per-read timeout alone let a slow
/// client trickle bytes for ever.
const OTA_SESSION: Duration = Duration::from_secs(10 * 60);

/// Takes A/B firmware uploads, one client at a time.
async fn ota_server(stack: Stack<'static>) -> ! {
    let rx = socket_buffer!(2048);
    let tx = socket_buffer!(256);
    loop {
        let mut socket = TcpSocket::new(stack, &mut *rx, &mut *tx);
        socket.set_timeout(Some(Duration::from_secs(30)));
        if socket.accept(OTA_PORT).await.is_err() {
            Timer::after(Duration::from_secs(1)).await;
            continue;
        }
        crate::logln!("ota: client connected");
        // Flash is written between socket reads, never across an await, so
        // the deadline only ever drops a client, as a disconnect would.
        if with_timeout(OTA_SESSION, serve_ota(&mut socket))
            .await
            .is_err()
        {
            crate::logln!("ota: session deadline, client dropped");
        }
        socket.close();
        let _ = socket.flush().await;
        crate::logln!("ota: client disconnected");
    }
}

/// The loader's protocol: text commands (`VERSION`, `REBOOT`,
/// `OTA <size> <sha256>`), then the raw image, then `OK` or `ERR <reason>`.
async fn serve_ota(socket: &mut TcpSocket<'_>) -> Result<(), ()> {
    use crate::ota::{Finished, Upload};

    let mut buffer = [0u8; 512];
    let mut line = heapless::Vec::<u8, 128>::new();
    let mut upload: Option<Upload> = None;
    loop {
        let read = socket.read(&mut buffer).await.map_err(|_| ())?;
        if read == 0 {
            return Ok(());
        }
        let mut data = &buffer[..read];
        while !data.is_empty() {
            if let Some(current) = upload.as_mut() {
                let take = data.len().min(current.remaining());
                let pushed = current.push(&data[..take]);
                data = &data[take..];
                let reply = match pushed {
                    Err(error) => Some(Err(error)),
                    Ok(()) if current.remaining() == 0 => {
                        Some(upload.take().expect("upload in progress").finish())
                    }
                    Ok(()) => None,
                };
                match reply {
                    None => {}
                    Some(Ok(Finished::Switched)) => {
                        crate::logln!("ota: new firmware written, rebooting");
                        write_all(socket, b"OK\n").await?;
                        state::request_reset(2);
                    }
                    Some(Ok(Finished::LoaderStored)) => {
                        crate::logln!("ota: loader stored in app1, mode MT");
                        write_all(socket, b"OK\n").await?;
                    }
                    Some(Err(error)) => {
                        // The rest of the stream is image data: drop the client.
                        crate::logln!("ota: upload failed: {error}");
                        write_all(socket, error.as_bytes()).await?;
                        write_all(socket, b"\n").await?;
                        return Ok(());
                    }
                }
                continue;
            }
            let end = data.iter().position(|&b| b == b'\n');
            let (head, rest) = data.split_at(end.map_or(data.len(), |at| at + 1));
            data = rest;
            if line.extend_from_slice(head).is_err() {
                line.clear();
                write_all(socket, b"ERR Invalid Format\n").await?;
                continue;
            }
            if end.is_none() {
                continue;
            }
            let text = core::str::from_utf8(&line).unwrap_or("").trim();
            if text == "VERSION" {
                let mut reply = heapless::String::<96>::new();
                crate::ota::version_line(&mut reply);
                let _ = reply.push('\n');
                write_all(socket, reply.as_bytes()).await?;
            } else if text == "REBOOT" {
                write_all(socket, b"OK\n").await?;
                state::request_reset(2);
            } else if let Some(args) = text.strip_prefix("OTA ") {
                match Upload::begin(args) {
                    Ok(started) => {
                        crate::logln!("ota: receiving {} bytes", started.remaining());
                        upload = Some(started);
                        write_all(socket, b"ERASING\nOK\n").await?;
                    }
                    Err(error) => {
                        write_all(socket, error.as_bytes()).await?;
                        write_all(socket, b"\n").await?;
                    }
                }
            } else {
                write_all(socket, b"ERR Unknown Command\n").await?;
            }
            line.clear();
        }
    }
}

async fn phone_server(stack: Stack<'static>) -> ! {
    let mut port = TakeOver::new(
        stack,
        PHONE_API_PORT,
        (socket_buffer!(PHONE_BUFFER), socket_buffer!(PHONE_BUFFER)),
        (
            socket_buffer!(spare(PHONE_BUFFER)),
            socket_buffer!(spare(PHONE_BUFFER)),
        ),
        // As the MeshCore port: the keep-alive notices a phone that walked
        // away, instead of a 300 s timeout alone (review TC-02).
        |socket| {
            socket.set_keep_alive(Some(Duration::from_secs(60)));
            socket.set_timeout(Some(Duration::from_secs(180)));
        },
    );
    loop {
        port.first_client().await;
        loop {
            crate::logln!("wifi: phone client connected");
            let replaced = {
                let (current, spare) = port.pair();
                let session = core::pin::pin!(serve(current));
                until_replaced(spare, PHONE_API_PORT, session).await
            };
            // `serve` clears it itself, unless it was dropped by a takeover.
            state::set_wifi_app(None);
            crate::logln!("wifi: phone client disconnected");
            if !port.finish(replaced).await {
                break;
            }
        }
    }
}

/// The RNode host port (RNode_Firmware `Remote.h`, RNS `tcp://` default).
#[cfg(feature = "persona-rnode")]
const RNODE_PORT: u16 = 7633;

/// Serves one RNode host (RNS `RNodeInterface` over TCP) at a time, next to
/// the phone API, while OxiRNode is on and its TCP link enabled.
#[cfg(feature = "persona-rnode")]
async fn rnode_server(stack: Stack<'static>) -> ! {
    use oximesh_nexus::rnode::Mode;
    use oximesh_node::rnode;

    let mut port = TakeOver::new(
        stack,
        RNODE_PORT,
        (socket_buffer!(1024), socket_buffer!(2048)),
        (socket_buffer!(spare(1024)), socket_buffer!(spare(2048))),
        // The reference drops a host silent for 6.5 s; RNS sends a detect
        // after 3.5 s without traffic.
        |socket| socket.set_timeout(Some(Duration::from_millis(6_500))),
    );
    loop {
        port.first_client().await;
        loop {
            let settings = state::with_nexus_vault(|vault| oximesh_nexus::rnode::settings(vault));
            if settings.mode == Mode::Off || !settings.tcp {
                crate::logln!("rnode: host refused (JRNODE off or TCP off)");
                port.finish(false).await;
                break;
            }
            rnode::connect();
            let replaced = {
                let (current, spare) = port.pair();
                let session = core::pin::pin!(rnode_serve(current));
                until_replaced(spare, RNODE_PORT, session).await
            };
            rnode::disconnect();
            if !port.finish(replaced).await {
                break;
            }
        }
    }
}

#[cfg(feature = "persona-rnode")]
async fn rnode_serve(socket: &mut TcpSocket<'_>) -> Result<(), ()> {
    use oximesh_node::rnode;

    // Small reads keep each burst's answers within `replies`.
    let mut input = [0u8; 128];
    loop {
        match select(socket.read(&mut input), rnode::OUTPUT.receive()).await {
            Either::First(Ok(0)) => return Ok(()),
            Either::First(Ok(count)) => {
                let mut replies = heapless::Vec::<u8, 512>::new();
                rnode::input(&input[..count], &mut replies);
                write_all(socket, &replies).await?;
            }
            Either::First(Err(error)) => {
                crate::logln!("rnode: read error: {error:?}");
                return Err(());
            }
            Either::Second(output) => {
                // RSSI, SNR and the packet in one write (RNS drops a data
                // frame with a 100 ms gap inside on serial; keep it whole).
                let mut frame = heapless::Vec::<u8, 1040>::new();
                rnode::encode_output(&output, |byte| {
                    let _ = frame.push(byte);
                });
                write_all(socket, &frame).await?;
            }
        }
    }
}

/// Serves one IP modem client (`tools/oxitun`) at a time: each IP packet
/// is a 2-byte big-endian length, then the packet, both ways.
#[cfg(feature = "ip-modem")]
async fn ip_modem_server(stack: Stack<'static>) -> ! {
    use oximesh_node::ip_modem;

    let mut port = TakeOver::new(
        stack,
        ip_modem::TCP_PORT,
        (socket_buffer!(1024), socket_buffer!(1024)),
        (socket_buffer!(spare(1024)), socket_buffer!(spare(1024))),
        // A client that vanished frees the port within a minute.
        |socket| {
            socket.set_keep_alive(Some(Duration::from_secs(20)));
            socket.set_timeout(Some(Duration::from_secs(60)));
        },
    );
    loop {
        port.first_client().await;
        loop {
            ip_modem::set_client(true);
            crate::logln!("ip: client connected");
            let replaced = {
                let (current, spare) = port.pair();
                let session = core::pin::pin!(ip_modem_serve(current));
                until_replaced(spare, ip_modem::TCP_PORT, session).await
            };
            ip_modem::set_client(false);
            crate::logln!("ip: client left");
            if !port.finish(replaced).await {
                break;
            }
        }
    }
}

#[cfg(feature = "ip-modem")]
async fn ip_modem_serve(socket: &mut TcpSocket<'_>) -> Result<(), ()> {
    use oximesh_node::ip_modem;

    // The packet being read: 2 length bytes, then up to 65535 bytes, of
    // which only up to the MTU are kept (a longer one is skipped whole).
    let mut packet = [0u8; ip_modem::MTU];
    let mut length = [0u8; 2];
    let mut have_length = 0usize;
    let mut want = 0usize;
    let mut got = 0usize;
    let mut input = [0u8; 256];
    loop {
        match select(socket.read(&mut input), ip_modem::take()).await {
            Either::First(Ok(0)) => return Ok(()),
            Either::First(Ok(count)) => {
                for &byte in &input[..count] {
                    if have_length < 2 {
                        length[have_length] = byte;
                        have_length += 1;
                        if have_length == 2 {
                            want = usize::from(u16::from_be_bytes(length));
                            got = 0;
                        }
                        if have_length < 2 || want > 0 {
                            continue;
                        }
                    } else {
                        if got < packet.len() {
                            packet[got] = byte;
                        }
                        got += 1;
                        if got < want {
                            continue;
                        }
                        let frame = (want <= packet.len())
                            .then(|| ip_modem::frame_for(&packet[..want]))
                            .flatten();
                        if !ip_modem_queue(socket, frame).await? {
                            ip_modem::DROPPED.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                        }
                    }
                    have_length = 0;
                }
            }
            Either::First(Err(error)) => {
                crate::logln!("ip: read error: {error:?}");
                return Err(());
            }
            Either::Second(packet) => ip_modem_write(socket, &packet).await?,
        }
    }
}

/// Hands `frame` to the radio once fewer than `MAX_IN_FLIGHT` IP frames
/// wait there: meanwhile nothing more is read, so TCP's flow control slows
/// the client down, while heard packets still reach it. `Ok(false)` when it
/// was dropped (none, or a radio that took none for 2 s).
#[cfg(feature = "ip-modem")]
async fn ip_modem_queue(
    socket: &mut TcpSocket<'_>,
    frame: Option<oximesh_node::ip_modem::Frame>,
) -> Result<bool, ()> {
    use core::sync::atomic::Ordering::Relaxed;
    use oximesh_node::ip_modem::{try_take, IN_FLIGHT, MAX_IN_FLIGHT};

    let Some(frame) = frame else {
        return Ok(false);
    };
    for _ in 0..1000 {
        if IN_FLIGHT.load(Relaxed) < MAX_IN_FLIGHT {
            IN_FLIGHT.fetch_add(1, Relaxed);
            state::RADIO_COMMANDS
                .send(state::RadioCommand::IpTx(frame))
                .await;
            return Ok(true);
        }
        while let Some(packet) = try_take() {
            ip_modem_write(socket, &packet).await?;
        }
        Timer::after(Duration::from_millis(2)).await;
    }
    Ok(false)
}

/// Sends one heard packet to the client: length, then the packet.
#[cfg(feature = "ip-modem")]
async fn ip_modem_write(socket: &mut TcpSocket<'_>, packet: &[u8]) -> Result<(), ()> {
    write_all(socket, &(packet.len() as u16).to_be_bytes()).await?;
    write_all(socket, packet).await
}

/// Serves one phone app connection, published for `PHONE` while it lasts.
async fn serve(socket: &mut TcpSocket<'_>) -> Result<(), ()> {
    let app = socket
        .remote_endpoint()
        .and_then(|endpoint| match endpoint.addr {
            embassy_net::IpAddress::Ipv4(ip) => Some((ip.octets(), endpoint.port)),
            #[allow(unreachable_patterns)]
            _ => None,
        });
    state::set_wifi_app(app);
    let result = serve_session(socket).await;
    state::set_wifi_app(None);
    result
}

async fn serve_session(socket: &mut TcpSocket<'_>) -> Result<(), ()> {
    let mut session = PhoneSession::new();
    let mut decoder = Decoder::new();
    let mut buffer = [0u8; 256];

    loop {
        match select(socket.read(&mut buffer), WIFI_EVENTS.receive()).await {
            Either::First(Ok(0)) => return Ok(()),
            Either::First(Ok(count)) => {
                for &byte in &buffer[..count] {
                    match decoder.push(byte) {
                        Ok(Some(payload)) => session.handle_frame(payload),
                        Ok(None) => {}
                        Err(error) => {
                            crate::logln!("wifi: frame error: {error:?}");
                            decoder.reset();
                        }
                    }
                }
                drain(&mut session, socket).await?;
                if session.disconnect_requested() {
                    socket.close();
                    let _ = socket.flush().await;
                    return Ok(());
                }
            }
            Either::First(Err(error)) => {
                crate::logln!("wifi: read error: {error:?}");
                return Err(());
            }
            Either::Second(PhoneEvent::Packet(packet)) => {
                if session.is_active() && !session.push_packet(packet) {
                    crate::logln!("wifi: packet queue full");
                }
                drain(&mut session, socket).await?;
            }
            Either::Second(PhoneEvent::Log(text)) => {
                if session.push_log(text.as_str()) {
                    drain(&mut session, socket).await?;
                }
            }
            Either::Second(PhoneEvent::Notice(notice)) => {
                if session.push_notification(notice) {
                    drain(&mut session, socket).await?;
                }
            }
            #[cfg(feature = "xmodem")]
            Either::Second(PhoneEvent::Xmodem(packet)) => {
                if session.push_xmodem(packet) {
                    drain(&mut session, socket).await?;
                }
            }
        }
    }
}

async fn drain(session: &mut PhoneSession, socket: &mut TcpSocket<'_>) -> Result<(), ()> {
    let mut frame = [0u8; 520];
    while let Some(result) = session.next_frame(&mut frame) {
        match result {
            Ok(len) => write_all(socket, &frame[..len]).await?,
            Err(error) => crate::logln!("wifi: encode error: {error:?}"),
        }
    }
    Ok(())
}

async fn write_all(socket: &mut TcpSocket<'_>, mut data: &[u8]) -> Result<(), ()> {
    while !data.is_empty() {
        match socket.write(data).await {
            Ok(0) => return Err(()),
            Ok(written) => data = &data[written..],
            Err(error) => {
                crate::logln!("wifi: write error: {error:?}");
                return Err(());
            }
        }
    }
    Ok(())
}
