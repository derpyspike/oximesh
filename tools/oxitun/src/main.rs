//! `oxitun`: a TUN interface over an OxiMesh node's IP modem.
//!
//! Connects to the node's TCP port 4430 and moves IP packets between it and
//! a TUN interface: each packet a 2-byte big-endian length, then the packet.
//! The node sends them on its radio as they are (one hop, no encryption:
//! put WireGuard on top for privacy). Packets over 249 bytes are dropped, so
//! give the interface MTU 249.
//!
//! Creating a TUN interface needs root once; after that a user can open it:
//!
//! ```text
//! ip tuntap add dev oxitun0 mode tun user $USER
//! ip addr add 10.44.0.1/24 dev oxitun0
//! ip link set oxitun0 mtu 249 up
//! oxitun 192.168.1.50          # or host:port
//! ```

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

/// The node's IP modem port.
const PORT: u16 = 4430;
/// Largest packet the node carries (`oximesh_node::ip_modem::MTU`).
const MTU: usize = 249;

const TUNSETIFF: libc::c_ulong = 0x4004_54CA;
const IFF_TUN: libc::c_short = 0x0001;
const IFF_NO_PI: libc::c_short = 0x1000;

#[repr(C)]
struct IfReq {
    name: [u8; libc::IFNAMSIZ],
    flags: libc::c_short,
    _pad: [u8; 22],
}

/// Opens the TUN interface `name` (it must exist and be ours, or we be root).
fn open_tun(name: &str) -> io::Result<File> {
    let file = OpenOptions::new().read(true).write(true).open("/dev/net/tun")?;
    let mut request = IfReq {
        name: [0; libc::IFNAMSIZ],
        flags: IFF_TUN | IFF_NO_PI,
        _pad: [0; 22],
    };
    if name.len() >= libc::IFNAMSIZ {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "interface name too long"));
    }
    request.name[..name.len()].copy_from_slice(name.as_bytes());
    // SAFETY: TUNSETIFF reads and writes one `ifreq` we own.
    if unsafe { libc::ioctl(file.as_raw_fd(), TUNSETIFF, &mut request) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(file)
}

/// One packet as the node takes it: length, then the packet.
fn encode(packet: &[u8]) -> Option<Vec<u8>> {
    if packet.is_empty() || packet.len() > MTU {
        return None;
    }
    let mut out = Vec::with_capacity(packet.len() + 2);
    out.extend_from_slice(&(packet.len() as u16).to_be_bytes());
    out.extend_from_slice(packet);
    Some(out)
}

/// Reads the next packet from the node.
fn read_packet(stream: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut length = [0u8; 2];
    stream.read_exact(&mut length)?;
    let mut packet = vec![0u8; usize::from(u16::from_be_bytes(length))];
    stream.read_exact(&mut packet)?;
    Ok(packet)
}

#[derive(Default)]
struct Counters {
    to_node: AtomicU64,
    from_node: AtomicU64,
    too_big: AtomicU64,
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut node = None;
    let mut tun_name = String::from("oxitun0");
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--tun" => tun_name = args.next().unwrap_or_else(|| usage()),
            "-h" | "--help" => usage(),
            _ if node.is_none() => node = Some(arg),
            _ => usage(),
        }
    }
    let node = node.unwrap_or_else(|| usage());
    let address = if node.contains(':') { node } else { format!("{node}:{PORT}") };

    let tun = match open_tun(&tun_name) {
        Ok(tun) => tun,
        Err(error) => {
            eprintln!("oxitun: cannot open {tun_name}: {error}");
            eprintln!("  create it once as root: ip tuntap add dev {tun_name} mode tun user $USER");
            std::process::exit(1);
        }
    };
    let counters = Arc::new(Counters::default());
    eprintln!("oxitun: {tun_name} <-> {address} (MTU {MTU})");
    loop {
        match TcpStream::connect(&address) {
            Ok(stream) => {
                let _ = stream.set_nodelay(true);
                eprintln!("oxitun: connected");
                if let Err(error) = run(&tun, stream, &counters) {
                    eprintln!("oxitun: connection lost: {error}");
                }
                eprintln!(
                    "oxitun: {} packets to the node, {} from it, {} too big for MTU {MTU}",
                    counters.to_node.load(Relaxed),
                    counters.from_node.load(Relaxed),
                    counters.too_big.load(Relaxed)
                );
            }
            Err(error) => eprintln!("oxitun: cannot connect to {address}: {error}"),
        }
        thread::sleep(Duration::from_secs(3));
    }
}

/// Moves packets both ways until the connection ends.
fn run(tun: &File, stream: TcpStream, counters: &Arc<Counters>) -> io::Result<()> {
    // TUN to node in its own thread; it ends when the socket is shut down.
    let mut to_node = stream.try_clone()?;
    let mut from_tun = tun.try_clone()?;
    let up = Arc::clone(counters);
    let uplink = thread::spawn(move || -> io::Result<()> {
        let mut buffer = [0u8; 2048];
        loop {
            let len = from_tun.read(&mut buffer)?;
            match encode(&buffer[..len]) {
                Some(frame) => {
                    to_node.write_all(&frame)?;
                    up.to_node.fetch_add(1, Relaxed);
                }
                None => {
                    up.too_big.fetch_add(1, Relaxed);
                }
            }
        }
    });
    let mut from_node = stream;
    let mut to_tun = tun.try_clone()?;
    let result = loop {
        match read_packet(&mut from_node) {
            Ok(packet) => {
                counters.from_node.fetch_add(1, Relaxed);
                if let Err(error) = to_tun.write_all(&packet) {
                    eprintln!("oxitun: TUN write: {error}");
                }
            }
            Err(error) => break Err(error),
        }
    };
    let _ = from_node.shutdown(std::net::Shutdown::Both);
    // The uplink thread notices on its next write; it holds no state.
    drop(uplink);
    result
}

fn usage() -> ! {
    eprintln!("usage: oxitun <node-address[:port]> [--tun oxitun0]");
    std::process::exit(2);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_go_as_length_then_bytes_up_to_the_mtu() {
        assert_eq!(encode(&[1, 2, 3]).unwrap(), [0, 3, 1, 2, 3]);
        assert_eq!(encode(&[7; MTU]).unwrap().len(), MTU + 2);
        assert!(encode(&[7; MTU + 1]).is_none());
        assert!(encode(&[]).is_none());
    }

    #[test]
    fn packets_from_the_node_are_read_whole() {
        let mut stream: &[u8] = &[0, 2, 9, 8, 0, 1, 7];
        assert_eq!(read_packet(&mut stream).unwrap(), [9, 8]);
        assert_eq!(read_packet(&mut stream).unwrap(), [7]);
        assert!(read_packet(&mut stream).is_err());
    }
}
