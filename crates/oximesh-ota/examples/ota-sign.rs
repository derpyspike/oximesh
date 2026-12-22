// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Signs an update manifest on the host.
//!
//! ```text
//! ota-sign public <key file>             prints the public key (hex)
//! ota-sign sign <key file> <signed hex>  prints the signature (hex)
//! ota-sign verify <public hex> <signed hex> <signature hex>
//! ```
//!
//! The key file holds a Curve25519 private key as 64 hex digits. `<signed
//! hex>` is the first 128 bytes of the manifest, as `scripts/ota-host.py
//! --print-signed` prints them. The private key is never printed.

use std::io::Read;

use oximesh_crypto::{xeddsa_sign, xeddsa_verify, PkiIdentity};

fn hex(text: &str) -> Vec<u8> {
    let text = text.trim();
    assert!(text.len().is_multiple_of(2), "hex text has an odd length");
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hex digits"))
        .collect()
}

fn print_hex(bytes: &[u8]) {
    let text: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    println!("{text}");
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let usage = "usage: ota-sign public <key file> | ota-sign sign <key file> <signed hex>";
    if args.get(1).map(String::as_str) == Some("verify") {
        let public: [u8; 32] = hex(args.get(2).expect(usage))
            .try_into()
            .expect("32-byte public key");
        let signed = hex(args.get(3).expect(usage));
        let signature: [u8; 64] = hex(args.get(4).expect(usage))
            .try_into()
            .expect("64-byte signature");
        let good = xeddsa_verify(&public, &signed, &signature);
        println!("{}", if good { "good" } else { "BAD" });
        std::process::exit(i32::from(!good));
    }
    let key_file = args.get(2).expect(usage);
    let private: [u8; 32] = hex(&std::fs::read_to_string(key_file).expect("key file"))
        .try_into()
        .expect("the key file holds 64 hex digits");
    match args.get(1).map(String::as_str) {
        Some("public") => print_hex(PkiIdentity::from_private(private).public_key()),
        Some("sign") => {
            let signed = hex(args.get(3).expect(usage));
            assert_eq!(
                signed.len(),
                128,
                "the signed part of a manifest is 128 bytes"
            );
            let mut random = [0u8; 32];
            std::fs::File::open("/dev/urandom")
                .and_then(|mut file| file.read_exact(&mut random))
                .expect("random bytes");
            print_hex(&xeddsa_sign(&private, &signed, random));
        }
        _ => panic!("{usage}"),
    }
}
