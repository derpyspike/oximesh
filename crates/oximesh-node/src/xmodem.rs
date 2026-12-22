// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! XModem file transfer with the phone app, as C++ `XModemAdapter`
//! (`xmodem.cpp`): the app reads a file from the node or writes one to it,
//! 128 bytes per `XModem` packet, each with its CRC-16. Packet 0 carries
//! the file name (`SOH`: write it, `STX`: read it); the node answers ACK,
//! NAK, CAN, EOT or the next packet of a file it sends.
//!
//! The storage task runs [`handle`] (it owns the filesystem); the answer
//! goes to the phone as `FromRadio.xmodemPacket`.

use core::cell::RefCell;

use crate::slot::Slot;

use critical_section::Mutex;
use oximesh_proto::meshtastic::{XModem, XModem_::Control};
use oximesh_store::lfs::Files;

/// Bytes per packet (C++ `meshtastic_XModem_buffer_t::bytes`).
const CHUNK: usize = 128;
/// C++ `MAXRETRANS`.
const MAX_RETRANS: i32 = 25;

#[derive(Default)]
struct Transfer {
    filename: heapless::String<CHUNK>,
    receiving: bool,
    transmitting: bool,
    eot: bool,
    packetno: u16,
    retrans: i32,
    accepted_wrapped_seq0: bool,
}

static TRANSFER: Mutex<RefCell<Slot<Transfer>>> = Mutex::new(RefCell::new(Slot::new()));

/// C++ `isValidFilename`: not empty, no drive letter, no `..` component.
fn valid_filename(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || (bytes.len() > 1 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':') {
        return false;
    }
    !name.split(['/', '\\']).any(|part| part == "..")
}

/// C++ `crc16_ccitt`.
pub fn crc16_ccitt(buffer: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &byte in buffer {
        crc = crc.rotate_left(8);
        crc ^= u16::from(byte);
        crc ^= (crc & 0xFF) >> 4;
        crc ^= (crc << 8) << 4;
        crc ^= ((crc & 0xFF) << 4) << 1;
    }
    crc
}

fn control(control: Control) -> XModem {
    XModem {
        control,
        ..XModem::default()
    }
}

/// The file name in packet 0 (C NUL-terminated, at most 127 bytes).
fn name_of(packet: &XModem) -> heapless::String<CHUNK> {
    let bytes = &packet.buffer[..packet.buffer.len().min(CHUNK - 1)];
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let text = core::str::from_utf8(&bytes[..end]).unwrap_or("");
    heapless::String::try_from(text).unwrap_or_default()
}

impl Transfer {
    /// The next packet of the file being sent (C++ reads 128 bytes at the
    /// packet's offset); EOT follows a short one.
    fn data_packet(&mut self, files: &mut dyn Files) -> XModem {
        let mut packet = control(Control::Soh);
        packet.seq = self.packetno;
        let mut chunk = [0u8; CHUNK];
        let offset = u32::from(self.packetno.saturating_sub(1)) * CHUNK as u32;
        let len = files
            .read_at(&self.filename, offset, &mut chunk)
            .unwrap_or(0);
        let _ = packet.buffer.extend_from_slice(&chunk[..len]);
        packet.crc16 = crc16_ccitt(&chunk[..len]);
        if len < CHUNK {
            self.eot = true;
        }
        packet
    }

    fn handle(&mut self, packet: &XModem, files: &mut dyn Files) -> Option<XModem> {
        match packet.control {
            Control::Soh | Control::Stx => self.data(packet, files),
            Control::Eot => {
                self.receiving = false;
                Some(control(Control::Ack))
            }
            // C++ removes the named file on any CAN, also one just read or
            // already complete; only an unfinished upload goes here.
            Control::Can => {
                if self.receiving {
                    files.remove(&self.filename);
                }
                self.receiving = false;
                self.transmitting = false;
                Some(control(Control::Ack))
            }
            Control::Ack if self.transmitting => {
                if self.eot {
                    self.transmitting = false;
                    self.eot = false;
                    return Some(control(Control::Eot));
                }
                self.retrans = MAX_RETRANS;
                self.packetno = self.packetno.wrapping_add(1);
                Some(self.data_packet(files))
            }
            Control::Ack => Some(control(Control::Can)),
            Control::Nak if self.transmitting => {
                self.retrans -= 1;
                if self.retrans <= 0 {
                    self.transmitting = false;
                    return Some(control(Control::Can));
                }
                Some(self.data_packet(files))
            }
            Control::Nak => Some(control(Control::Can)),
            _ => None,
        }
    }

    fn data(&mut self, packet: &XModem, files: &mut dyn Files) -> Option<XModem> {
        // A new seq-0 packet while receiving: the app gave up the last
        // transfer and starts another; the partial file goes.
        if packet.seq == 0 && self.receiving && self.packetno != 0 && !self.accepted_wrapped_seq0 {
            if !valid_filename(&name_of(packet)) {
                return Some(control(Control::Nak));
            }
            self.receiving = false;
            if !files.remove(&self.filename) {
                return Some(control(Control::Nak));
            }
        }
        if packet.seq == 0 && !self.receiving && !self.transmitting {
            self.filename = name_of(packet);
            if !valid_filename(&self.filename) {
                return Some(control(Control::Nak));
            }
            if packet.control == Control::Soh {
                // Receive this file into flash.
                if files.append(&self.filename, &[], true) {
                    self.receiving = true;
                    self.packetno = 1;
                    self.accepted_wrapped_seq0 = false;
                    return Some(control(Control::Ack));
                }
                self.receiving = false;
                return Some(control(Control::Nak));
            }
            // Send this file from flash.
            if files.size(&self.filename).is_none() {
                return Some(control(Control::Nak));
            }
            self.packetno = 1;
            self.transmitting = true;
            self.retrans = MAX_RETRANS;
            self.eot = false;
            return Some(self.data_packet(files));
        }
        if self.receiving {
            if packet.seq == self.packetno && crc16_ccitt(&packet.buffer) == packet.crc16 {
                // C++ ACKs a failed write and the file ends up cut short;
                // here the partial file goes and the app is told (CAN).
                if !files.append(&self.filename, &packet.buffer, false) {
                    files.remove(&self.filename);
                    self.receiving = false;
                    return Some(control(Control::Can));
                }
                self.accepted_wrapped_seq0 = packet.seq == 0;
                self.packetno = self.packetno.wrapping_add(1);
                return Some(control(Control::Ack));
            }
            return Some(control(Control::Nak));
        }
        if self.transmitting {
            self.transmitting = false;
            return Some(control(Control::Can));
        }
        None
    }
}

/// One packet from the app; the answer for it, if any.
pub fn handle(packet: &XModem, files: &mut dyn Files) -> Option<XModem> {
    critical_section::with(|cs| {
        TRANSFER
            .borrow(cs)
            .borrow_mut()
            .get_or_insert_with(Transfer::default)
            .handle(packet, files)
    })
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::collections::BTreeMap;
    use std::string::String;
    use std::vec::Vec;

    use super::*;

    #[derive(Default)]
    struct MemFiles(BTreeMap<String, Vec<u8>>, bool);

    impl Files for MemFiles {
        fn visit(&mut self, visit: &mut dyn FnMut(&str, u32)) {
            for (path, data) in &self.0 {
                visit(path, data.len() as u32);
            }
        }
        fn size(&mut self, path: &str) -> Option<u32> {
            self.0.get(path).map(|data| data.len() as u32)
        }
        fn read(&mut self, path: &str, buf: &mut [u8]) -> Option<usize> {
            let data = self.0.get(path)?;
            buf[..data.len()].copy_from_slice(data);
            Some(data.len())
        }
        fn remove(&mut self, path: &str) -> bool {
            self.0.remove(path).is_some()
        }
        fn write(&mut self, path: &str, data: &[u8]) -> bool {
            self.0.insert(path.into(), data.to_vec());
            true
        }
        fn usage(&mut self) -> (u32, u32) {
            (0, 0)
        }
        fn read_at(&mut self, path: &str, offset: u32, buf: &mut [u8]) -> Option<usize> {
            let data = self.0.get(path)?;
            let start = (offset as usize).min(data.len());
            let len = (data.len() - start).min(buf.len());
            buf[..len].copy_from_slice(&data[start..start + len]);
            Some(len)
        }
        fn append(&mut self, path: &str, data: &[u8], create: bool) -> bool {
            // `.1`: the flash is full.
            if self.1 && !data.is_empty() {
                return false;
            }
            let file = self.0.entry(path.into()).or_default();
            if create {
                file.clear();
            }
            file.extend_from_slice(data);
            true
        }
        fn is_nrf52(&self) -> bool {
            false
        }
    }

    fn packet(control: Control, seq: u16, data: &[u8]) -> XModem {
        XModem {
            control,
            seq,
            crc16: crc16_ccitt(data),
            buffer: heapless::Vec::from_slice(data).unwrap(),
        }
    }

    #[test]
    fn the_crc_is_cpps() {
        // CRC-16/XMODEM of "123456789".
        assert_eq!(crc16_ccitt(b"123456789"), 0x31C3);
    }

    #[test]
    fn a_file_goes_up_and_comes_back() {
        let mut files = MemFiles::default();
        let mut transfer = Transfer::default();
        let content: Vec<u8> = (0..200u8).collect();
        // Up: name, two chunks (one corrupt and resent), EOT.
        let ack = transfer.handle(&packet(Control::Soh, 0, b"/up.bin\0"), &mut files);
        assert_eq!(ack.unwrap().control, Control::Ack);
        let mut bad = packet(Control::Soh, 1, &content[..128]);
        bad.crc16 ^= 1;
        assert_eq!(
            transfer.handle(&bad, &mut files).unwrap().control,
            Control::Nak
        );
        for (seq, chunk) in [(1, &content[..128]), (2, &content[128..])] {
            let answer = transfer.handle(&packet(Control::Soh, seq, chunk), &mut files);
            assert_eq!(answer.unwrap().control, Control::Ack);
        }
        let done = transfer.handle(&packet(Control::Eot, 0, &[]), &mut files);
        assert_eq!(done.unwrap().control, Control::Ack);
        assert_eq!(files.0["/up.bin"], content);

        // Down: the first packet answers the request, then ACK by ACK.
        let first = transfer
            .handle(&packet(Control::Stx, 0, b"/up.bin"), &mut files)
            .unwrap();
        assert_eq!((first.seq, first.buffer.as_slice()), (1, &content[..128]));
        assert_eq!(first.crc16, crc16_ccitt(&content[..128]));
        let second = transfer
            .handle(&packet(Control::Ack, 0, &[]), &mut files)
            .unwrap();
        assert_eq!((second.seq, second.buffer.as_slice()), (2, &content[128..]));
        // A NAK sends the same packet again.
        let again = transfer
            .handle(&packet(Control::Nak, 0, &[]), &mut files)
            .unwrap();
        assert_eq!(again.seq, 2);
        let end = transfer
            .handle(&packet(Control::Ack, 0, &[]), &mut files)
            .unwrap();
        assert_eq!(end.control, Control::Eot);
    }

    #[test]
    fn unsafe_names_and_missing_files_are_refused() {
        let mut files = MemFiles::default();
        let mut transfer = Transfer::default();
        for name in [&b"../etc"[..], b"/prefs/../x", b"C:x", b""] {
            let answer = transfer.handle(&packet(Control::Soh, 0, name), &mut files);
            assert_eq!(answer.unwrap().control, Control::Nak, "{name:?}");
        }
        let missing = transfer.handle(&packet(Control::Stx, 0, b"/nope"), &mut files);
        assert_eq!(missing.unwrap().control, Control::Nak);
        // CAN while receiving removes the partial file.
        transfer.handle(&packet(Control::Soh, 0, b"/part"), &mut files);
        transfer.handle(&packet(Control::Can, 0, &[]), &mut files);
        assert!(!files.0.contains_key("/part"));
    }

    #[test]
    fn can_keeps_finished_and_read_files_and_a_failed_write_is_refused() {
        let mut files = MemFiles::default();
        files.0.insert("/keep".into(), b"precious".to_vec());
        let mut transfer = Transfer::default();
        // A CAN after reading a file, and a stray one, delete nothing.
        transfer.handle(&packet(Control::Stx, 0, b"/keep"), &mut files);
        transfer.handle(&packet(Control::Can, 0, &[]), &mut files);
        transfer.handle(&packet(Control::Can, 0, &[]), &mut files);
        assert_eq!(files.0["/keep"], b"precious");
        // A full flash: the block is refused with CAN, the stub goes.
        files.1 = true;
        let start = transfer.handle(&packet(Control::Soh, 0, b"/big"), &mut files);
        assert_eq!(start.unwrap().control, Control::Ack);
        let block = transfer.handle(&packet(Control::Soh, 1, &[7; 128]), &mut files);
        assert_eq!(block.unwrap().control, Control::Can);
        assert!(!files.0.contains_key("/big"));
    }
}
