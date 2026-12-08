//! Host simulator and protocol playground.
//!
//! This binary is deliberately small. It gives contributors a way to exercise
//! the host-buildable crates before a board is on the desk, and it is the
//! future home of the virtual radio and virtual time loop.

#![forbid(unsafe_code)]

use std::env;
use std::process::ExitCode;

use oximesh_boards::SUPPORTED_BOARDS;
use oximesh_crypto::{crc32, node_num_from_public_key};
use oximesh_phone::{encode, Decoder, MAX_PAYLOAD};
use oximesh_time::{Millis, Throttle};

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();

    match args.first().map(String::as_str) {
        None | Some("help") | Some("--help") => {
            print_help();
            ExitCode::SUCCESS
        }
        Some("boards") => {
            print_boards();
            ExitCode::SUCCESS
        }
        Some("frame") => {
            demo_frame();
            ExitCode::SUCCESS
        }
        Some("crc") => {
            demo_crc();
            ExitCode::SUCCESS
        }
        Some("time") => {
            demo_time();
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("unknown command: {other}");
            print_help();
            ExitCode::FAILURE
        }
    }
}

fn print_help() {
    println!("oximesh-sim - OxiMesh host playground");
    println!();
    println!("usage: cargo run -p oximesh-sim -- <command>");
    println!();
    println!("commands:");
    println!("  boards   list the first supported boards");
    println!("  frame    encode and decode a StreamAPI frame");
    println!("  crc      show the CRC-32 and node-number helpers");
    println!("  time     show wrap-safe time and throttle behaviour");
    println!("  help     show this text");
}

fn print_boards() {
    for board in SUPPORTED_BOARDS {
        println!(
            "{:<24} mcu={:?} radio={:?} display={:?} gps={} psram={} ext-flash={} ble={:?}",
            board.name,
            board.mcu,
            board.radio,
            board.display,
            board.has_gps,
            board.has_psram,
            board.has_external_flash,
            board.ble,
        );
    }
}

fn demo_frame() {
    let payload = b"hello from oximesh-sim";
    let mut frame = [0u8; MAX_PAYLOAD + 4];

    let written = match encode(payload, &mut frame) {
        Ok(written) => written,
        Err(error) => {
            eprintln!("failed to encode frame: {error:?}");
            return;
        }
    };

    println!("encoded {} bytes: {:02x?}", written, &frame[..written]);

    let mut decoder = Decoder::new();
    for &byte in &frame[..written] {
        match decoder.push(byte) {
            Ok(Some(decoded)) => {
                println!(
                    "decoded {} bytes: {}",
                    decoded.len(),
                    String::from_utf8_lossy(decoded)
                );
                return;
            }
            Ok(None) => {}
            Err(error) => {
                eprintln!("failed to decode frame: {error:?}");
                return;
            }
        }
    }

    eprintln!("frame ended before a payload was complete");
}

fn demo_crc() {
    let key = [0x42u8; 32];
    println!("crc32(\"123456789\") = 0x{:08X}", crc32(b"123456789"));
    println!(
        "node number for a 0x42-filled key = 0x{:08X}",
        node_num_from_public_key(&key)
    );
}

fn demo_time() {
    let start = Millis::from_millis(0xFFFF_FFF0);
    let now = Millis::from_millis(0x10);

    println!("elapsed across wrap: {} ms", now.elapsed_since(start));

    let mut throttle = Throttle::from_millis(0xFFFF_FFF0);
    println!("throttle fires at 0x10: {}", throttle.fire(now, 0x20));
    println!(
        "throttle fires again immediately: {}",
        throttle.fire(now, 0x20)
    );
}
