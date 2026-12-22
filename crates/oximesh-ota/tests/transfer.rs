// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Whole updates between two slots in RAM, over links that lose and
//! damage frames.

use oximesh_crypto::PkiIdentity;
use oximesh_ota::{
    read_chunk, stored_manifest, verify_stored, Event, Manifest, Message, Receiver, Refusal, Slot,
    Stream, BLOCK_LEN, CHUNK_LEN, HASH_LEN, MANIFEST_LEN, MAX_MESSAGE_LEN, NAME_LEN, TRAILER_LEN,
};

/// 40 sectors: room for a 35-block image and the trailer.
const CAPACITY: usize = 40 * BLOCK_LEN;

struct RamSlot {
    bytes: Vec<u8>,
    /// Sector erases.
    erases: usize,
}

impl RamSlot {
    fn erased() -> Self {
        Self {
            bytes: vec![0xFF; CAPACITY],
            erases: 0,
        }
    }
}

impl Slot for RamSlot {
    fn capacity(&self) -> u32 {
        self.bytes.len() as u32
    }

    fn read(&mut self, offset: u32, out: &mut [u8]) -> bool {
        let at = offset as usize;
        out.copy_from_slice(&self.bytes[at..at + out.len()]);
        true
    }

    fn erase_block(&mut self, offset: u32) -> bool {
        assert_eq!(offset as usize % BLOCK_LEN, 0);
        let at = offset as usize;
        self.bytes[at..at + BLOCK_LEN].fill(0xFF);
        self.erases += 1;
        true
    }

    fn write(&mut self, offset: u32, bytes: &[u8]) -> bool {
        let at = offset as usize;
        assert_eq!(at % 4, 0, "flash writes start on a 4-byte boundary");
        assert!(bytes.len() <= MANIFEST_LEN.max(CHUNK_LEN));
        // NOR flash only takes a write into erased bytes.
        assert!(
            self.bytes[at..at + bytes.len()]
                .iter()
                .all(|&byte| byte == 0xFF),
            "write into bytes that are not erased"
        );
        self.bytes[at..at + bytes.len()].copy_from_slice(bytes);
        true
    }
}

fn name(text: &str) -> [u8; NAME_LEN] {
    let mut out = [0u8; NAME_LEN];
    out[..text.len()].copy_from_slice(text.as_bytes());
    out
}

/// A repeatable pseudo-random image.
fn image(len: usize, seed: u32) -> Vec<u8> {
    let mut state = seed;
    (0..len)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        })
        .collect()
}

/// What a host tool does: the image, its table and manifest into a slot.
fn serving_slot(image: &[u8], build: u32) -> (RamSlot, Manifest) {
    let mut table = Vec::new();
    let manifest = Manifest::describe(
        image,
        name("heltec-v3"),
        name("2.8.2-test"),
        build,
        |hash| {
            table.extend_from_slice(&hash);
        },
    );
    let mut slot = RamSlot::erased();
    slot.bytes[..image.len()].copy_from_slice(image);
    let trailer = CAPACITY - TRAILER_LEN as usize;
    slot.bytes[trailer..trailer + table.len()].copy_from_slice(&table);
    let at = CAPACITY - BLOCK_LEN;
    slot.bytes[at..at + MANIFEST_LEN].copy_from_slice(&manifest.to_bytes());
    (slot, manifest)
}

/// The frames a server sends for one request.
fn serve(slot: &mut RamSlot, request: &Message<'_>) -> Vec<Vec<u8>> {
    let manifest = stored_manifest(slot).expect("serving slot has a manifest");
    let &Message::Get {
        id,
        stream,
        block,
        chunks,
    } = request
    else {
        panic!("a receiver only sends requests");
    };
    assert_eq!(id, manifest.id());
    let mut frames = Vec::new();
    for chunk in 0..32u8 {
        if chunks & (1 << chunk) == 0 {
            continue;
        }
        let mut bytes = [0u8; CHUNK_LEN];
        let len =
            read_chunk(slot, &manifest, stream, block, chunk, &mut bytes).expect("chunk exists");
        let mut out = [0u8; MAX_MESSAGE_LEN];
        let n = Message::Data {
            id,
            stream,
            block,
            chunk,
            bytes: &bytes[..len],
        }
        .encode(&mut out);
        frames.push(out[..n].to_vec());
    }
    frames
}

struct Outcome {
    requests: usize,
    image_requests: usize,
    rejected: usize,
    last: Event,
}

/// Runs a receiver against a server until it stops asking. `damage` may
/// drop (`None`) or change each frame.
fn run(
    receiver: &mut Receiver,
    source: &mut RamSlot,
    target: &mut RamSlot,
    mut damage: impl FnMut(Vec<u8>) -> Option<Vec<u8>>,
) -> Outcome {
    let mut outcome = Outcome {
        requests: 0,
        image_requests: 0,
        rejected: 0,
        last: Event::Ignored,
    };
    while let Some(request) = receiver.request(target) {
        outcome.requests += 1;
        assert!(outcome.requests < 10_000, "the transfer does not end");
        // The request crosses the wire too.
        let mut wire = [0u8; MAX_MESSAGE_LEN];
        let n = request.encode(&mut wire);
        let request = Message::decode(&wire[..n]).expect("request decodes");
        if matches!(
            request,
            Message::Get {
                stream: Stream::Image,
                ..
            }
        ) {
            outcome.image_requests += 1;
        }
        for frame in serve(source, &request) {
            let Some(frame) = damage(frame) else { continue };
            let Some(message) = Message::decode(&frame) else {
                continue;
            };
            outcome.last = receiver.handle(&message, target);
            match outcome.last {
                Event::BlockRejected | Event::TableRejected => outcome.rejected += 1,
                Event::Failed => return outcome,
                _ => {}
            }
        }
    }
    outcome
}

const IMAGE_LEN: usize = 100_000;
const IMAGE_BLOCKS: usize = IMAGE_LEN.div_ceil(BLOCK_LEN);

#[test]
fn a_manifest_survives_the_wire_and_names_itself() {
    let (_, manifest) = serving_slot(&image(IMAGE_LEN, 1), 7);
    let bytes = manifest.to_bytes();
    assert_eq!(Manifest::from_bytes(&bytes), Some(manifest.clone()));
    assert_eq!(manifest.board(), "heltec-v3");
    assert_eq!(manifest.version(), "2.8.2-test");
    assert_eq!(manifest.blocks(Stream::Image) as usize, IMAGE_BLOCKS);
    assert_eq!(
        manifest.stream_len(Stream::Table) as usize,
        IMAGE_BLOCKS * HASH_LEN
    );

    let mut other = manifest.clone();
    other.build += 1;
    assert_ne!(other.id(), manifest.id());

    let mut wrong_magic = bytes;
    wrong_magic[0] ^= 1;
    assert_eq!(Manifest::from_bytes(&wrong_magic), None);
    let mut unknown_flag = bytes;
    unknown_flag[5] |= 0x80;
    assert_eq!(Manifest::from_bytes(&unknown_flag), None);
    assert_eq!(Manifest::from_bytes(&bytes[..MANIFEST_LEN - 1]), None);
}

#[test]
fn a_signature_covers_every_field() {
    let signer = PkiIdentity::from_private([0x42; 32]);
    let stranger = PkiIdentity::from_private([0x43; 32]);
    let (_, mut manifest) = serving_slot(&image(IMAGE_LEN, 1), 7);
    assert!(!manifest.signed_by(signer.public_key()));

    manifest.sign(&[0x42; 32], [9; 32]);
    assert!(manifest.signed_by(signer.public_key()));
    assert!(!manifest.signed_by(stranger.public_key()));
    // The signed manifest survives the wire.
    let again = Manifest::from_bytes(&manifest.to_bytes()).expect("decodes");
    assert!(again.signed_by(signer.public_key()));

    for change in [
        |m: &mut Manifest| m.build += 1,
        |m: &mut Manifest| m.downgrade = true,
        |m: &mut Manifest| m.image_size += 1,
        |m: &mut Manifest| m.image_hash[0] ^= 1,
        |m: &mut Manifest| m.table_hash[31] ^= 1,
        |m: &mut Manifest| m.board[0] ^= 1,
        |m: &mut Manifest| m.version[0] ^= 1,
    ] {
        let mut changed = manifest.clone();
        change(&mut changed);
        assert!(!changed.signed_by(signer.public_key()));
    }
}

#[test]
fn a_node_refuses_another_board_and_an_older_build() {
    let (_, mut manifest) = serving_slot(&image(IMAGE_LEN, 1), 7);
    assert_eq!(manifest.refusal("heltec-v3", 6), None);
    assert_eq!(manifest.refusal("heltec-v4", 6), Some(Refusal::OtherBoard));
    assert_eq!(manifest.refusal("heltec-v3", 7), Some(Refusal::NotNewer));
    assert_eq!(manifest.refusal("heltec-v3", 8), Some(Refusal::NotNewer));
    manifest.downgrade = true;
    assert_eq!(manifest.refusal("heltec-v3", 8), None);
    assert_eq!(manifest.refusal("heltec-v4", 8), Some(Refusal::OtherBoard));
}

#[test]
fn messages_survive_the_wire() {
    let (_, manifest) = serving_slot(&image(IMAGE_LEN, 1), 7);
    let chunk = [0xA5u8; CHUNK_LEN];
    let messages = [
        Message::Offer(manifest.clone()),
        Message::Get {
            id: 0x1234_5678,
            stream: Stream::Table,
            block: 513,
            chunks: 0x001F_FFFF,
        },
        Message::Data {
            id: 0x1234_5678,
            stream: Stream::Image,
            block: 513,
            chunk: 20,
            bytes: &chunk,
        },
        Message::Data {
            id: 1,
            stream: Stream::Image,
            block: 0,
            chunk: 0,
            bytes: &chunk[..1],
        },
        Message::Result { id: 9, code: 3 },
        Message::Query,
    ];
    for message in &messages {
        let mut out = [0u8; MAX_MESSAGE_LEN];
        let n = message.encode(&mut out);
        assert_eq!(Message::decode(&out[..n]).as_ref(), Some(message));
        // One byte more or less is not that message.
        assert_ne!(Message::decode(&out[..n - 1]).as_ref(), Some(message));
    }

    // An offer has to carry its own manifest's id.
    let mut out = [0u8; MAX_MESSAGE_LEN];
    let n = Message::Offer(manifest).encode(&mut out);
    out[1] ^= 1;
    assert_eq!(Message::decode(&out[..n]), None);
    assert_eq!(Message::decode(&[]), None);
    assert_eq!(Message::decode(&[0x77, 0, 0, 0, 0]), None);
}

#[test]
fn an_update_arrives_whole_over_a_clean_link() {
    let image = image(IMAGE_LEN, 1);
    let (mut source, manifest) = serving_slot(&image, 7);
    let mut target = RamSlot::erased();
    let mut receiver = Receiver::start(manifest.clone(), &mut target).expect("fits");
    assert_eq!(receiver.progress(), (0, IMAGE_BLOCKS as u16));

    let outcome = run(&mut receiver, &mut source, &mut target, Some);
    assert_eq!(outcome.last, Event::Complete);
    assert!(receiver.is_complete());
    assert_eq!(
        receiver.progress(),
        (IMAGE_BLOCKS as u16, IMAGE_BLOCKS as u16)
    );
    // One request for the table block, one per image block.
    assert_eq!(outcome.requests, 1 + IMAGE_BLOCKS);
    assert_eq!(&target.bytes[..IMAGE_LEN], &image[..]);
    assert!(verify_stored(&mut target, &manifest));
    // The target can now serve the same update.
    assert_eq!(stored_manifest(&mut target), Some(manifest));
}

#[test]
fn an_update_arrives_whole_when_a_third_of_the_frames_is_lost() {
    let image = image(IMAGE_LEN, 2);
    let (mut source, manifest) = serving_slot(&image, 7);
    let mut target = RamSlot::erased();
    let mut receiver = Receiver::start(manifest.clone(), &mut target).expect("fits");

    let mut state = 12345u32;
    let outcome = run(&mut receiver, &mut source, &mut target, |frame| {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (!(state >> 16).is_multiple_of(3)).then_some(frame)
    });
    assert_eq!(outcome.last, Event::Complete);
    assert!(outcome.requests > 1 + IMAGE_BLOCKS);
    assert_eq!(outcome.rejected, 0);
    assert_eq!(&target.bytes[..IMAGE_LEN], &image[..]);
    assert!(verify_stored(&mut target, &manifest));
}

#[test]
fn a_damaged_block_is_erased_and_asked_for_again() {
    let image = image(IMAGE_LEN, 3);
    let (mut source, manifest) = serving_slot(&image, 7);
    let mut target = RamSlot::erased();
    let mut receiver = Receiver::start(manifest.clone(), &mut target).expect("fits");

    // Every 40th frame has one payload byte changed, as a stranger's
    // frame with the right header would.
    let mut count = 0usize;
    let outcome = run(&mut receiver, &mut source, &mut target, |mut frame| {
        count += 1;
        if count.is_multiple_of(40) {
            let last = frame.len() - 1;
            frame[last] ^= 0x01;
        }
        Some(frame)
    });
    assert_eq!(outcome.last, Event::Complete);
    assert!(outcome.rejected > 0);
    assert_eq!(&target.bytes[..IMAGE_LEN], &image[..]);
    // Manifest, table and each image block once, and once more for every
    // block that had to go.
    assert_eq!(target.erases, 1 + 1 + IMAGE_BLOCKS + outcome.rejected);
}

#[test]
fn a_transfer_resumes_after_a_reboot_without_asking_again() {
    let image = image(IMAGE_LEN, 4);
    let (mut source, manifest) = serving_slot(&image, 7);
    let mut target = RamSlot::erased();
    let mut receiver = Receiver::start(manifest.clone(), &mut target).expect("fits");

    // The link dies after 300 frames.
    let mut budget = 300usize;
    let mut requests = 0usize;
    while budget > 0 {
        let request = receiver.request(&mut target).expect("not complete yet");
        requests += 1;
        for frame in serve(&mut source, &request) {
            if budget == 0 {
                break;
            }
            budget -= 1;
            receiver.handle(&Message::decode(&frame).expect("decodes"), &mut target);
        }
    }
    let (stored, total) = receiver.progress();
    assert!(stored > 5 && stored < total);
    let erases = target.erases;

    // Reboot: nothing but the slot is left.
    let mut receiver = Receiver::start(manifest.clone(), &mut target).expect("resumes");
    assert_eq!(receiver.progress(), (stored, total));
    assert_eq!(target.erases, erases, "resuming writes nothing");
    let outcome = run(&mut receiver, &mut source, &mut target, Some);
    assert_eq!(outcome.last, Event::Complete);
    assert_eq!(outcome.image_requests, usize::from(total - stored));
    assert_eq!(
        outcome.requests, outcome.image_requests,
        "the table is not fetched again"
    );
    assert!(requests > 0);
    assert_eq!(&target.bytes[..IMAGE_LEN], &image[..]);
}

#[test]
fn only_changed_blocks_travel_when_the_slot_holds_a_similar_image() {
    let old = image(IMAGE_LEN, 5);
    let mut new = old.clone();
    // Blocks 3 and 17 differ.
    new[3 * BLOCK_LEN + 10] ^= 0xFF;
    new[17 * BLOCK_LEN + 4000] ^= 0xFF;
    let (mut source, manifest) = serving_slot(&new, 8);
    let (mut target, old_manifest) = serving_slot(&old, 7);
    assert_ne!(manifest.id(), old_manifest.id());

    let mut receiver = Receiver::start(manifest.clone(), &mut target).expect("fits");
    let outcome = run(&mut receiver, &mut source, &mut target, Some);
    assert_eq!(outcome.last, Event::Complete);
    assert_eq!(outcome.image_requests, 2);
    assert_eq!(&target.bytes[..IMAGE_LEN], &new[..]);
    assert!(verify_stored(&mut target, &manifest));
}

#[test]
fn a_table_that_is_not_the_manifests_is_refused() {
    let image = image(IMAGE_LEN, 6);
    let (mut source, manifest) = serving_slot(&image, 7);
    let mut target = RamSlot::erased();
    let mut receiver = Receiver::start(manifest.clone(), &mut target).expect("fits");

    // The first frame (a table chunk) is changed once.
    let mut first = true;
    let outcome = run(&mut receiver, &mut source, &mut target, |mut frame| {
        if core::mem::take(&mut first) {
            let last = frame.len() - 1;
            frame[last] ^= 0x01;
        }
        Some(frame)
    });
    assert_eq!(outcome.rejected, 1);
    assert_eq!(outcome.last, Event::Complete);
    assert_eq!(&target.bytes[..IMAGE_LEN], &image[..]);
}

#[test]
fn chunks_of_another_update_or_block_are_ignored() {
    let image = image(IMAGE_LEN, 7);
    let (_, manifest) = serving_slot(&image, 7);
    let mut target = RamSlot::erased();
    let mut receiver = Receiver::start(manifest.clone(), &mut target).expect("fits");
    let id = manifest.id();
    let bytes = [0u8; CHUNK_LEN];
    let data = |id, stream, block, chunk, len: usize| Message::Data {
        id,
        stream,
        block,
        chunk,
        bytes: &bytes[..len],
    };
    // The receiver waits for table block 0, which is 25 entries long.
    let table_len = IMAGE_BLOCKS * HASH_LEN;
    assert_eq!(
        receiver.handle(&data(id + 1, Stream::Table, 0, 0, CHUNK_LEN), &mut target),
        Event::Ignored
    );
    assert_eq!(
        receiver.handle(&data(id, Stream::Image, 0, 0, CHUNK_LEN), &mut target),
        Event::Ignored
    );
    assert_eq!(
        receiver.handle(&data(id, Stream::Table, 1, 0, CHUNK_LEN), &mut target),
        Event::Ignored
    );
    assert_eq!(
        receiver.handle(&data(id, Stream::Table, 0, 2, CHUNK_LEN), &mut target),
        Event::Ignored
    );
    assert_eq!(
        receiver.handle(&data(id, Stream::Table, 0, 40, CHUNK_LEN), &mut target),
        Event::Ignored
    );
    assert_eq!(
        receiver.handle(&data(id, Stream::Table, 0, 0, CHUNK_LEN - 1), &mut target),
        Event::Ignored
    );
    assert_eq!(
        receiver.handle(&Message::Query, &mut target),
        Event::Ignored
    );
    assert_eq!(
        receiver.handle(&data(id, Stream::Table, 0, 0, CHUNK_LEN), &mut target),
        Event::Stored
    );
    // The same chunk again changes nothing.
    assert_eq!(
        receiver.handle(&data(id, Stream::Table, 0, 0, CHUNK_LEN), &mut target),
        Event::Ignored
    );
    assert_eq!(table_len - CHUNK_LEN, 200);
    assert_eq!(
        target.erases, 2,
        "the manifest sector and the first table sector"
    );
}

#[test]
fn an_image_that_does_not_fit_is_not_started() {
    let fits = CAPACITY - TRAILER_LEN as usize;
    let (_, manifest) = serving_slot(&image(fits, 8), 7);
    assert!(Receiver::start(manifest, &mut RamSlot::erased()).is_some());

    let mut too_big =
        Manifest::describe(&image(fits + 1, 8), name("heltec-v3"), name("x"), 7, |_| {});
    let mut target = RamSlot::erased();
    assert!(Receiver::start(too_big.clone(), &mut target).is_none());
    assert_eq!(target.erases, 0);
    // A stored manifest whose image would reach into the trailer is not served.
    too_big.image_size = fits as u32 + 1;
    let at = CAPACITY - BLOCK_LEN;
    target.bytes[at..at + MANIFEST_LEN].copy_from_slice(&too_big.to_bytes());
    assert_eq!(stored_manifest(&mut target), None);
}

#[test]
fn the_host_tool_and_this_crate_make_the_same_manifest() {
    // `scripts/ota-host.py` made this manifest for the same image: the
    // two implementations agree on every byte and on the update id.
    const FROM_PYTHON: &str = "4f584f5401000000f6bc1e6b102700006e97d8601cb17906a4819e0fcc8d03150d3e4331353ecaa516c0084cadad54dd8ac444b7a8350b198cf8a3a0b6dc52823490c8dbc3c2d392a6c64e2b51ffc13768656c7465632d7633000000000000000000000000000000322e382e322d4f78695f746573740000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000";
    let image: Vec<u8> = (0..10_000u32).map(|i| ((i * 7 + 3) % 256) as u8).collect();
    let manifest = Manifest::describe(
        &image,
        name("heltec-v3"),
        name("2.8.2-Oxi_test"),
        1_797_176_566,
        |_| {},
    );
    let hex: String = manifest
        .to_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(hex, FROM_PYTHON);
    assert_eq!(manifest.id().to_le_bytes(), [0xbc, 0xd9, 0x7c, 0xb7]);
}
