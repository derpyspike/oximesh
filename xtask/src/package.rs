// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! nRF52 UF2 and legacy DFU packaging.
//!
//! C++ Nexus produces an app-only UF2 with the nRF52840 family id and an
//! Adafruit/S140 DFU zip. Both contain only the application; the bootloader,
//! SoftDevice and filesystem are left untouched.

use std::fs;
use std::path::Path;

use crate::board::BoardManifest;
use crate::build::{artifact_dir, artifact_path};

const UF2_FAMILY_NRF52840: u32 = 0xADA5_2840;
const DFU_DEVICE_TYPE_NRF52840: u16 = 0x0052;
const DFU_DEVICE_REVISION: u16 = u16::MAX;
const DFU_APPLICATION_VERSION: u32 = u32::MAX;

/// Generates UF2, Intel HEX, BIN and DFU ZIP artifacts next to the ELF.
pub fn package(board: &BoardManifest, release: bool) -> Result<(), String> {
    if board.mcu != "nrf52840" {
        return Err(format!("{} is not an nRF52 board", board.name));
    }
    let sd_req = softdevice_fwid(board)?;
    let elf = artifact_path(board, release);
    if !elf.exists() {
        return Err(format!(
            "{} does not exist; run `cargo xtask build --board {}` first",
            elf.display(),
            board.name
        ));
    }
    let out_dir = artifact_dir(board, release);
    package_elf(&elf, &out_dir, sd_req)
}

fn package_elf(elf: &Path, out_dir: &Path, sd_req: u16) -> Result<(), String> {
    let image = flat_image(elf)?;
    fs::create_dir_all(out_dir)
        .map_err(|error| format!("create {}: {error}", out_dir.display()))?;

    let bin = out_dir.join("firmware.bin");
    let hex = out_dir.join("firmware.hex");
    let uf2 = out_dir.join("firmware.uf2");
    let zip = out_dir.join("firmware.zip");

    fs::write(&bin, &image.bytes).map_err(|error| format!("write {}: {error}", bin.display()))?;
    fs::write(&hex, intel_hex(image.base, &image.bytes))
        .map_err(|error| format!("write {}: {error}", hex.display()))?;
    fs::write(&uf2, uf2_bytes(image.base, &image.bytes))
        .map_err(|error| format!("write {}: {error}", uf2.display()))?;
    fs::write(&zip, dfu_zip(&image.bytes, sd_req))
        .map_err(|error| format!("write {}: {error}", zip.display()))?;

    println!("bin: {}", bin.display());
    println!("hex: {}", hex.display());
    println!("uf2: {}", uf2.display());
    println!("dfu: {}", zip.display());
    Ok(())
}

fn softdevice_fwid(board: &BoardManifest) -> Result<u16, String> {
    match board.softdevice.as_deref() {
        Some("s140-v7") => Ok(0x0123),
        Some("s140-v6") => Ok(0x00B6),
        Some(other) => Err(format!("unsupported SoftDevice {other:?}")),
        None => Err(format!("{} has no SoftDevice", board.name)),
    }
}

struct FlatImage {
    base: u32,
    bytes: Vec<u8>,
}

struct LoadSegment {
    address: u32,
    data: Vec<u8>,
}

fn flat_image(path: &Path) -> Result<FlatImage, String> {
    let file = fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    let segments = load_segments(&file)?;
    let base = segments
        .iter()
        .map(|segment| segment.address)
        .min()
        .ok_or_else(|| format!("{} has no flash load segments", path.display()))?;
    let end = segments
        .iter()
        .map(|segment| segment.address + segment.data.len() as u32)
        .max()
        .ok_or_else(|| format!("{} has no flash load segments", path.display()))?;
    let size = usize::try_from(end.saturating_sub(base))
        .map_err(|_| format!("{} image is too large", path.display()))?;
    let mut bytes = vec![0u8; size];

    for segment in segments {
        let offset = usize::try_from(segment.address - base)
            .map_err(|_| "segment offset overflow".to_owned())?;
        bytes[offset..offset + segment.data.len()].copy_from_slice(&segment.data);
    }

    Ok(FlatImage { base, bytes })
}

fn load_segments(file: &[u8]) -> Result<Vec<LoadSegment>, String> {
    if file.len() < 52 || &file[..4] != b"\x7fELF" {
        return Err("not an ELF file".to_owned());
    }
    if file[4] != 1 || file[5] != 1 {
        return Err("expected a 32-bit little-endian ELF".to_owned());
    }

    let phoff = u32_at(file, 28)? as usize;
    let phentsize = u16_at(file, 42)? as usize;
    let phnum = u16_at(file, 44)? as usize;
    if phentsize < 32 {
        return Err("invalid ELF program-header size".to_owned());
    }

    let mut segments = Vec::new();
    for index in 0..phnum {
        let offset = phoff
            .checked_add(index * phentsize)
            .ok_or_else(|| "ELF program-header offset overflow".to_owned())?;
        let header = file
            .get(offset..offset + phentsize)
            .ok_or_else(|| "truncated ELF program header".to_owned())?;
        let p_type = u32_at(header, 0)?;
        if p_type != 1 {
            continue;
        }
        let p_offset = u32_at(header, 4)? as usize;
        let p_paddr = u32_at(header, 12)?;
        let p_filesz = u32_at(header, 16)? as usize;
        if p_filesz == 0 || p_paddr >= 0x0100_0000 {
            continue;
        }
        let end = p_offset
            .checked_add(p_filesz)
            .ok_or_else(|| "ELF segment offset overflow".to_owned())?;
        let data = file
            .get(p_offset..end)
            .ok_or_else(|| "truncated ELF load segment".to_owned())?
            .to_vec();
        segments.push(LoadSegment {
            address: p_paddr,
            data,
        });
    }
    segments.sort_by_key(|segment| segment.address);
    Ok(segments)
}

fn intel_hex(base: u32, bytes: &[u8]) -> String {
    let mut output = String::new();
    let mut upper = u16::MAX;
    for (index, chunk) in bytes.chunks(16).enumerate() {
        let address = base + (index * 16) as u32;
        let next_upper = (address >> 16) as u16;
        if next_upper != upper {
            let data = [(next_upper >> 8) as u8, next_upper as u8];
            push_hex_record(&mut output, 0, 0x04, &data);
            upper = next_upper;
        }
        push_hex_record(&mut output, address as u16, 0x00, chunk);
    }
    output.push_str(":00000001FF\n");
    output
}

fn push_hex_record(output: &mut String, address: u16, kind: u8, data: &[u8]) {
    let mut sum = data.len() as u8;
    sum = sum.wrapping_add((address >> 8) as u8);
    sum = sum.wrapping_add(address as u8);
    sum = sum.wrapping_add(kind);
    for &byte in data {
        sum = sum.wrapping_add(byte);
    }
    let checksum = (!sum).wrapping_add(1);

    output.push(':');
    output.push_str(&format!("{:02X}{address:04X}{kind:02X}", data.len()));
    for byte in data {
        output.push_str(&format!("{byte:02X}"));
    }
    output.push_str(&format!("{checksum:02X}\n"));
}

fn uf2_bytes(base: u32, bytes: &[u8]) -> Vec<u8> {
    let block_count = bytes.len().div_ceil(256);
    let mut output = Vec::with_capacity(block_count * 512);
    for block_number in 0..block_count {
        let start = block_number * 256;
        let end = (start + 256).min(bytes.len());
        let mut block = [0u8; 512];
        put_u32(&mut block, 0, 0x0A32_4655);
        put_u32(&mut block, 4, 0x9E5D_5157);
        put_u32(&mut block, 8, 0x0000_2000);
        put_u32(&mut block, 12, base + start as u32);
        put_u32(&mut block, 16, 256);
        put_u32(&mut block, 20, block_number as u32);
        put_u32(&mut block, 24, block_count as u32);
        put_u32(&mut block, 28, UF2_FAMILY_NRF52840);
        block[32..32 + (end - start)].copy_from_slice(&bytes[start..end]);
        put_u32(&mut block, 508, 0x0AB1_6F30);
        output.extend_from_slice(&block);
    }
    output
}

fn dfu_zip(bytes: &[u8], sd_req: u16) -> Vec<u8> {
    let crc = crc16_ccitt(bytes);
    let mut dat = Vec::with_capacity(14);
    dat.extend_from_slice(&DFU_DEVICE_TYPE_NRF52840.to_le_bytes());
    dat.extend_from_slice(&DFU_DEVICE_REVISION.to_le_bytes());
    dat.extend_from_slice(&DFU_APPLICATION_VERSION.to_le_bytes());
    dat.extend_from_slice(&1u16.to_le_bytes());
    dat.extend_from_slice(&sd_req.to_le_bytes());
    dat.extend_from_slice(&crc.to_le_bytes());

    let manifest = format!(
        "{{\n    \"manifest\": {{\n        \"application\": {{\n            \"bin_file\": \"firmware.bin\",\n            \"dat_file\": \"firmware.dat\",\n            \"init_packet_data\": {{\n                \"application_version\": {},\n                \"device_revision\": {},\n                \"device_type\": {},\n                \"firmware_crc16\": {},\n                \"softdevice_req\": [\n                    {}\n                ]\n            }}\n        }},\n        \"dfu_version\": 0.5\n    }}\n}}\n",
        DFU_APPLICATION_VERSION, DFU_DEVICE_REVISION, DFU_DEVICE_TYPE_NRF52840, crc, sd_req
    );

    zip_store(&[
        ("firmware.bin", bytes),
        ("firmware.dat", &dat),
        ("manifest.json", manifest.as_bytes()),
    ])
}

fn zip_store(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut output = Vec::new();
    let mut central = Vec::new();

    for (name, data) in entries {
        let offset = output.len() as u32;
        let crc = crc32(data);
        let mut header = [0u8; 30];
        put_u32(&mut header, 0, 0x0403_4B50);
        put_u16(&mut header, 4, 20);
        put_u16(&mut header, 6, 0);
        put_u16(&mut header, 8, 0);
        put_u16(&mut header, 10, 0);
        put_u16(&mut header, 12, 0);
        put_u32(&mut header, 14, crc);
        put_u32(&mut header, 18, data.len() as u32);
        put_u32(&mut header, 22, data.len() as u32);
        put_u16(&mut header, 26, name.len() as u16);
        put_u16(&mut header, 28, 0);
        output.extend_from_slice(&header);
        output.extend_from_slice(name.as_bytes());
        output.extend_from_slice(data);

        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }

    let central_offset = output.len() as u32;
    let central_size = central.len() as u32;
    output.extend_from_slice(&central);
    output.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    output.extend_from_slice(&0u16.to_le_bytes());
    output.extend_from_slice(&0u16.to_le_bytes());
    output.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    output.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    output.extend_from_slice(&central_size.to_le_bytes());
    output.extend_from_slice(&central_offset.to_le_bytes());
    output.extend_from_slice(&0u16.to_le_bytes());
    output
}

fn crc16_ccitt(data: &[u8]) -> u16 {
    let mut crc = 0xFFFFu16;
    for &byte in data {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn u16_at(bytes: &[u8], offset: usize) -> Result<u16, String> {
    let raw = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| "truncated binary value".to_owned())?;
    Ok(u16::from_le_bytes([raw[0], raw[1]]))
}

fn u32_at(bytes: &[u8], offset: usize) -> Result<u32, String> {
    let raw = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| "truncated binary value".to_owned())?;
    Ok(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
}

fn put_u16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::{crc16_ccitt, crc32, intel_hex, uf2_bytes, zip_store};

    #[test]
    fn standard_crc_vectors_match() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc16_ccitt(b"123456789"), 0x29B1);
    }

    #[test]
    fn uf2_uses_the_nrf52840_family_and_256_byte_blocks() {
        let image = [0x5Au8; 300];
        let uf2 = uf2_bytes(0x27000, &image);
        assert_eq!(uf2.len(), 1024);
        assert_eq!(&uf2[0..4], &0x0A32_4655u32.to_le_bytes());
        assert_eq!(&uf2[28..32], &0xADA5_2840u32.to_le_bytes());
        assert_eq!(&uf2[12..16], &0x0002_7000u32.to_le_bytes());
        assert_eq!(&uf2[512 + 12..512 + 16], &0x0002_7100u32.to_le_bytes());
    }

    #[test]
    fn hex_has_an_extended_address_and_terminator() {
        let hex = intel_hex(0x27000, &[0x11, 0x22]);
        assert!(hex.contains(":020000040002"));
        assert!(hex.ends_with(":00000001FF\n"));
    }

    #[test]
    fn zip_store_has_a_central_directory() {
        let zip = zip_store(&[("a", b"one"), ("b", b"two")]);
        assert_eq!(&zip[0..4], &0x0403_4B50u32.to_le_bytes());
        assert!(zip
            .windows(4)
            .any(|window| window == 0x0605_4B50u32.to_le_bytes()));
    }
}
