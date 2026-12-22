// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! TNC2 text to AX.25 UI frames and back, for the KISS link.
//!
//! An APRS app speaks AX.25 over KISS: destination, source and up to eight
//! digipeater addresses of seven bytes each, control `0x03` (UI), PID `0xF0`
//! (no layer 3), then the information field. No flags, no checksum.
//!
//! An address is six characters shifted left one bit, padded with spaces,
//! and an SSID byte `0b HRRSSSS E`: `H` says a digipeater has repeated the
//! frame (the `*` of TNC2), `RR` are reserved and sent as ones, `E` ends the
//! address field (AX.25 2.2, section 3.12). CA2RXU builds the same bytes in
//! `kiss_utils.cpp` (`encodeAddressAX25`, `decodeAddressAX25`).
//!
//! # The `*` marks
//!
//! In TNC2 a `*` is often written only behind the last digipeater that
//! repeated the frame, standing for all before it. [`encode_ui`] therefore
//! sets `H` on every path entry up to the last marked one. [`decode_ui`]
//! marks each entry that has `H` set. `A,B*,C` becomes `A*,B*,C` on the way
//! back: the same path. (CA2RXU sets `H` only on the entries that carry the
//! `*` themselves.)

use crate::frame::{Address, Frame, Path, PathEntry};
use crate::text::{is_info_byte, Writer};
use crate::Error;

/// Control field of a UI frame.
pub const CONTROL_UI: u8 = 0x03;
/// PID "no layer 3 protocol".
pub const PID_NO_LAYER_3: u8 = 0xF0;

/// Destination, source, eight digipeaters, control and PID.
pub const MAX_HEADER_LEN: usize = 7 * 10 + 2;

const SSID_HAS_BEEN_REPEATED: u8 = 0x80;
const SSID_RESERVED: u8 = 0x60;
const SSID_LAST_ADDRESS: u8 = 0x01;

/// Writes `frame` as an AX.25 UI frame into `out`; returns the length.
pub fn encode_ui(frame: &Frame<'_>, out: &mut [u8]) -> Result<usize, Error> {
    let mut writer = Writer::new(out);
    let hops = frame.path.len();
    let last_used = frame.path.iter().rposition(|entry| entry.used);
    write_address(&mut writer, &frame.destination, false, false)?;
    write_address(&mut writer, &frame.source, false, hops == 0)?;
    for (index, entry) in frame.path.iter().enumerate() {
        let repeated = last_used.is_some_and(|last| index <= last);
        write_address(&mut writer, &entry.address, repeated, index + 1 == hops)?;
    }
    writer.push(CONTROL_UI)?;
    writer.push(PID_NO_LAYER_3)?;
    writer.extend(frame.info)?;
    Ok(writer.len())
}

fn write_address(
    writer: &mut Writer<'_>,
    address: &Address,
    repeated: bool,
    last: bool,
) -> Result<(), Error> {
    let call = address.call();
    for index in 0..6 {
        writer.push(call.get(index).copied().unwrap_or(b' ') << 1)?;
    }
    let mut ssid = SSID_RESERVED | address.ssid() << 1;
    if repeated {
        ssid |= SSID_HAS_BEEN_REPEATED;
    }
    if last {
        ssid |= SSID_LAST_ADDRESS;
    }
    writer.push(ssid)
}

/// Reads an AX.25 UI frame as an APRS frame; the information field is
/// borrowed from `ax25`.
///
/// Refused with [`Error::Ax25`]: a short or unterminated address field, one
/// that ends at the destination, more than eight digipeaters, anything but a
/// UI frame with PID `0xF0`, and address bytes that are not a shifted
/// callsign. The addresses and the
/// information field then go through the same checks as a frame from the
/// air.
pub fn decode_ui(ax25: &[u8]) -> Result<Frame<'_>, Error> {
    let (destination, _, destination_last, rest) = read_address(ax25)?;
    // The address field cannot end before the source.
    if destination_last {
        return Err(Error::Ax25);
    }
    let (source, _, mut last, mut rest) = read_address(rest)?;
    let mut path = Path::new();
    while !last {
        let (address, used, is_last, after) = read_address(rest)?;
        path.push(PathEntry { address, used })
            .map_err(|_| Error::Ax25)?;
        last = is_last;
        rest = after;
    }
    let [CONTROL_UI, PID_NO_LAYER_3, info @ ..] = rest else {
        return Err(Error::Ax25);
    };
    // An empty or binary information field is not APRS.
    if info.is_empty() || !info.iter().copied().all(is_info_byte) {
        return Err(Error::Info);
    }
    Ok(Frame {
        source,
        destination,
        path,
        info,
    })
}

/// One address: the callsign, the `H` bit, the end bit and what follows.
fn read_address(bytes: &[u8]) -> Result<(Address, bool, bool, &[u8]), Error> {
    let (field, rest) = bytes.split_at_checked(7).ok_or(Error::Ax25)?;
    let (&ssid, shifted) = field.split_last().ok_or(Error::Ax25)?;
    let mut call = [0u8; 6];
    for (slot, &byte) in call.iter_mut().zip(shifted) {
        if byte & 1 != 0 {
            return Err(Error::Ax25);
        }
        *slot = byte >> 1;
    }
    let len = call.iter().position(|&byte| byte == b' ').unwrap_or(6);
    let (name, padding) = call.split_at_checked(len).ok_or(Error::Ax25)?;
    if !padding.iter().all(|&byte| byte == b' ') {
        return Err(Error::Ax25);
    }
    let address = Address::new(name, (ssid >> 1) & 0x0F).map_err(|_| Error::Ax25)?;
    let repeated = ssid & SSID_HAS_BEEN_REPEATED != 0;
    let last = ssid & SSID_LAST_ADDRESS != 0;
    Ok((address, repeated, last, rest))
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::vec::Vec;

    use super::*;
    use crate::kiss;

    /// An address field as AX.25 puts it on the wire.
    fn address(call: &str, ssid_byte: u8) -> Vec<u8> {
        let mut bytes: Vec<u8> = std::format!("{call:<6}").bytes().map(|b| b << 1).collect();
        bytes.push(ssid_byte);
        bytes
    }

    fn encode(tnc2: &[u8]) -> Vec<u8> {
        let frame = Frame::parse_tnc2(tnc2).unwrap();
        let mut out = [0u8; 400];
        let len = encode_ui(&frame, &mut out).unwrap();
        out[..len].to_vec()
    }

    fn decode(ax25: &[u8]) -> Vec<u8> {
        let frame = decode_ui(ax25).unwrap();
        let mut out = [0u8; 400];
        let len = frame.write_tnc2(&mut out).unwrap();
        out[..len].to_vec()
    }

    #[test]
    fn ui_frame_bytes() {
        let expected = [
            address("APLRT1", 0x60),
            address("ED4OXI", 0x60 | 7 << 1),
            address("EA4BBB", 0x80 | 0x60 | 10 << 1),
            address("WIDE2", 0x60 | 1 << 1 | 0x01),
            [CONTROL_UI, PID_NO_LAYER_3].to_vec(),
            b">hola".to_vec(),
        ]
        .concat();
        assert_eq!(
            encode(b"ED4OXI-7>APLRT1,EA4BBB-10*,WIDE2-1:>hola"),
            expected
        );
        // Spelled out once: "APLRT1" shifted left, SSID byte 0x60.
        assert_eq!(&expected[..7], &[0x82, 0xA0, 0x98, 0xA4, 0xA8, 0x62, 0x60]);
        assert_eq!(
            decode(&expected),
            b"ED4OXI-7>APLRT1,EA4BBB-10*,WIDE2-1:>hola"
        );
    }

    #[test]
    fn no_path_ends_the_address_field_at_the_source() {
        let expected = [
            address("APRS", 0x60),
            address("N0CALL", 0x61),
            [0x03, 0xF0].to_vec(),
            b"!4903.50N/07201.75W-".to_vec(),
        ]
        .concat();
        assert_eq!(encode(b"N0CALL>APRS:!4903.50N/07201.75W-"), expected);
        assert_eq!(decode(&expected), b"N0CALL>APRS:!4903.50N/07201.75W-");
    }

    #[test]
    fn tnc2_to_ax25_and_back() {
        for tnc2 in [
            &b"ED4OXI>APLRG1:>x"[..],
            b"ED4OXI-15>APLRG1-1,WIDE1-1,WIDE2-2:=/6/Y`QG2.[ !G",
            b"A>B,C*,D-12*,E,F,G,H,I,J:x",
            b"EA4AAA-7>APLRT1,ED4OXI-10*,WIDE2-1::EA4BBB   :hola{12",
            "EA4AAA>APLRT1:>a\u{f1}o \u{c0}\u{db}".as_bytes(),
        ] {
            assert_eq!(decode(&encode(tnc2)), tnc2);
        }
    }

    #[test]
    fn a_star_stands_for_the_hops_before_it() {
        let ax25 = encode(b"EA4AAA>APLRT1,EA4BBB,EA4CCC*,WIDE2-1:>x");
        assert_eq!(ax25[14 + 6] & 0x80, 0x80);
        assert_eq!(ax25[21 + 6] & 0x80, 0x80);
        assert_eq!(ax25[28 + 6] & 0x80, 0x00);
        assert_eq!(decode(&ax25), b"EA4AAA>APLRT1,EA4BBB*,EA4CCC*,WIDE2-1:>x");
    }

    #[test]
    fn reserved_bits_and_h_on_end_addresses_are_ignored() {
        // Some TNCs clear the reserved bits or set the command/response bit
        // (the top bit of the destination and source SSID bytes).
        let ax25 = [
            address("APRS", 0x80),
            address("EA4AAA", 0x02),
            address("WIDE1", 0x03),
            [0x03, 0xF0].to_vec(),
            b">x".to_vec(),
        ]
        .concat();
        assert_eq!(decode(&ax25), b"EA4AAA-1>APRS,WIDE1-1:>x");
    }

    #[test]
    fn malformed_ax25_is_refused() {
        let good = encode(b"ED4OXI-7>APLRT1,WIDE1-1:>hola");
        assert!(decode_ui(&good).is_ok());
        for cut in 0..23 {
            assert_eq!(decode_ui(&good[..cut]), Err(Error::Ax25), "cut at {cut}");
        }
        // Control and PID present, nothing after them.
        assert_eq!(decode_ui(&good[..23]), Err(Error::Info));

        let mutate = |index: usize, value: u8| {
            let mut bytes = good.clone();
            bytes[index] = value;
            decode_ui(&bytes).map(|_| ())
        };
        assert_eq!(mutate(21, 0x13), Err(Error::Ax25)); // not a UI frame
        assert_eq!(mutate(22, 0xCF), Err(Error::Ax25)); // NET/ROM PID
        assert_eq!(mutate(0, b'A' << 1 | 1), Err(Error::Ax25)); // low bit set
        assert_eq!(mutate(0, b'a' << 1), Err(Error::Ax25)); // lower case
        assert_eq!(mutate(0, b' ' << 1), Err(Error::Ax25)); // space, then letters
        assert_eq!(mutate(20, 0x62), Err(Error::Ax25)); // address field never ends
        assert_eq!(mutate(6, good[6] | 1), Err(Error::Ax25)); // ends at the destination
        assert_eq!(mutate(24, 0x0A), Err(Error::Info)); // control byte in the text

        // Nine digipeaters.
        let mut long = [address("APRS", 0x60), address("EA4AAA", 0x60)].concat();
        for _ in 0..8 {
            long.extend(address("WIDE1", 0x62));
        }
        long.extend(address("WIDE1", 0x63));
        long.extend([0x03, 0xF0, b'>']);
        assert_eq!(decode_ui(&long).map(|_| ()), Err(Error::Ax25));
    }

    #[test]
    fn buffer_too_small() {
        let frame = Frame::parse_tnc2(b"ED4OXI>APLRG1:>hola").unwrap();
        assert_eq!(encode_ui(&frame, &mut [0u8; 20]), Err(Error::NoSpace));
        assert_eq!(encode_ui(&frame, &mut [0u8; 21]), Ok(21));
    }

    #[test]
    fn lora_to_kiss_and_back_as_an_app_sees_it() {
        // Radio to phone: LoRa payload -> AX.25 -> KISS.
        let lora = [&crate::frame::PREFIX[..], b"ED4OXI-7>APLRT1,WIDE1-1:>hola"].concat();
        let frame = Frame::parse(&lora).unwrap();
        let mut ax25 = [0u8; 330];
        let ax25_len = encode_ui(&frame, &mut ax25).unwrap();
        let mut stream = [0u8; 700];
        let stream_len = kiss::encode(0, kiss::CMD_DATA, &ax25[..ax25_len], &mut stream).unwrap();

        // Phone to radio: KISS -> AX.25 -> LoRa payload.
        let mut decoder: kiss::Decoder<330> = kiss::Decoder::new();
        let mut back = [0u8; 255];
        let mut back_len = 0;
        for &byte in &stream[..stream_len] {
            if let Some(received) = decoder.push(byte) {
                assert_eq!((received.port, received.command), (0, kiss::CMD_DATA));
                back_len = decode_ui(received.data)
                    .unwrap()
                    .write_lora(&mut back)
                    .unwrap();
            }
        }
        assert_eq!(&back[..back_len], &lora[..]);
    }
}
