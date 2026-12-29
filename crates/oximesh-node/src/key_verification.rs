// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Two people make sure that their nodes have each other's real key (C++
//! `KeyVerificationModule`).
//!
//! 1. A asks B, with its key.
//! 2. B shows a six-digit number and answers with its key and a hash of the
//!    number, the nonce and both keys.
//! 3. B's owner tells A's owner the number, by voice for instance. A checks
//!    it against the hash and proves to B that it knows it, PKI encrypted.
//! 4. Both apps show the same eight characters; each owner accepts.
//!
//! Steps 1 and 2 go out on the channel, also when we have the peer's key: it
//! may not have ours, and could not read them (C++ encrypts them, and the
//! exchange stops there). Who asks PKI encrypted is answered like that.
//!
//! A key learned on the way is only used for this exchange until its owner
//! accepts. The app does all the talking (`ClientNotification`, admin
//! `key_verification`); the node's own screen shows nothing.

use core::cell::RefCell;
use core::fmt::Write as _;

use critical_section::Mutex;
use heapless::{String, Vec};
use micropb::{MessageDecode, MessageEncode, PbEncoder};
use oximesh_crypto::sha256_parts;
use oximesh_mesh::PacketHeader;
use oximesh_phone::{KeyNotice, NotificationKind};
use oximesh_proto::meshtastic::{
    Data, KeyVerification, KeyVerificationAdmin, KeyVerificationAdmin_::MessageType,
    LogRecord_::Level, MeshPacket, MeshPacket_, PortNum,
};

use crate::state::{self, RadioCommand, RADIO_COMMANDS};

/// Without progress the exchange ends.
const IDLE_MS: u32 = 60_000;
/// It ends after this in any case.
const SESSION_MS: u32 = 3 * 60_000;
/// After one that another node began, before the next one.
const REMOTE_PAUSE_MS: u32 = 60_000;

type Key = [u8; 32];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Step {
    #[default]
    Idle,
    /// A: asked, waits for B's answer.
    Asked,
    /// A: waits for its owner to enter the number.
    WantsNumber,
    /// B: showed the number, waits for the proof.
    WantsProof,
    /// A or B: waits for its owner to accept.
    WantsOwner,
}

#[derive(Default)]
struct Session {
    step: Step,
    nonce: u64,
    peer: u32,
    /// Begun by the other node.
    remote: bool,
    /// The proof that both know the number.
    proof: Key,
    /// A hash of the proof, sent before the number is known.
    promise: Key,
    /// The peer's key when the NodeDB has none.
    pending: Option<Key>,
    started_ms: u32,
    progress_ms: u32,
}

/// Us: the node number and public key that go in the hash.
#[derive(Clone, Copy)]
struct Me {
    num: u32,
    key: Key,
}

#[derive(Default)]
struct Verifier {
    session: Session,
    remote_ended_ms: Option<u32>,
}

static VERIFIER: Mutex<RefCell<Option<Verifier>>> = Mutex::new(RefCell::new(None));

fn with<R>(f: impl FnOnce(&mut Verifier) -> R) -> R {
    critical_section::with(|cs| {
        f(VERIFIER
            .borrow(cs)
            .borrow_mut()
            .get_or_insert_with(Verifier::default))
    })
}

fn me() -> Option<Me> {
    let identity = state::pki_identity()?;
    Some(Me {
        num: state::our_num(),
        key: *identity.public_key(),
    })
}

/// The unproven key of the node we are busy with, to read its packets of
/// this port and nothing else.
pub fn pending_key(node: u32) -> Option<Key> {
    with(|verifier| verifier.pending(node))
}

/// The same key to send our proof with.
pub fn proof_key(node: u32) -> Option<Key> {
    with(|verifier| {
        let proving = verifier.session.step == Step::WantsOwner && !verifier.session.remote;
        verifier.pending(node).filter(|_| proving)
    })
}

/// The owner's wish, from the app.
pub fn on_admin(request: &KeyVerificationAdmin) {
    let now = state::now_ms();
    with(|verifier| verifier.expire(now, true));
    let right_nonce = with(|verifier| verifier.session.nonce == request.nonce);
    match request.message_type {
        MessageType::InitiateVerification => ask(request.remote_nodenum, now),
        MessageType::ProvideSecurityNumber if right_nonce => {
            if let Some(number) = request.security_number() {
                enter(*number, now);
            }
        }
        MessageType::DoVerify if right_nonce => {
            if let Some((peer, key)) = with(|verifier| verifier.accept(now)) {
                if state::commit_verified_key(peer, key) {
                    state::log(format_args!("keys: 0x{peer:08x} verified"));
                    send_our_info(peer);
                }
            }
        }
        MessageType::DoNotVerify => with(|verifier| verifier.end(now)),
        _ => {}
    }
}

fn ask(peer: u32, now: u32) {
    if state::owner_is_licensed() {
        // The proof goes PKI encrypted, which a ham node does not do.
        state::notify_phone(
            Level::Warning,
            NotificationKind::Plain,
            0,
            "Key verification is unavailable in licensed (ham) mode",
        );
        return;
    }
    let Some(me) = me() else { return };
    let mut nonce = [0u8; 8];
    state::random_bytes(&mut nonce);
    let message = with(|verifier| verifier.ask(peer, u64::from_le_bytes(nonce), me, now));
    if let Some(message) = message {
        send(peer, 0, 0, false, &message);
    }
}

fn enter(number: u32, now: u32) {
    let Some(me) = me() else { return };
    let (peer, nonce) = with(|verifier| (verifier.session.peer, verifier.session.nonce));
    let Some(key) = state::peer_public_key(peer).or_else(|| pending_key(peer)) else {
        return;
    };
    let Some(message) = with(|verifier| verifier.enter(number, key, me, now)) else {
        state::log(format_args!("keys: the number is not right"));
        return;
    };
    send(peer, 0, 0, true, &message);
    let code = with(|verifier| code(&verifier.session.proof));
    notify_final(peer, nonce, true, code);
}

/// A packet to us. True when it needs no other answer.
pub fn on_packet(header: &PacketHeader, data: &Data, channel: usize, pki: bool) -> bool {
    let mut message = KeyVerification::default();
    if data.portnum != PortNum::KeyVerificationApp
        || message.decode_from_bytes(&data.payload).is_err()
    {
        return false;
    }
    let from = header.from.as_u32();
    let now = state::now_ms();
    let known_key = state::peer_public_key(from);
    match with(|verifier| verifier.receive(from, &message, pki, known_key, now)) {
        Received::Answer => {
            let notice = KeyNotice::NumberRequest;
            notify(
                from,
                message.nonce,
                notice,
                "Enter Security Number for Key Verification",
            );
            return true;
        }
        Received::Proof(code) => {
            notify_final(from, message.nonce, false, code);
            return true;
        }
        Received::Other => {}
    }
    if !data.want_response || state::owner_is_licensed() {
        return true;
    }
    let Some(me) = me() else { return true };
    let number = state::random_u32() % 999_999 + 1;
    let answer = with(|verifier| verifier.answer(from, &message, known_key, number, me, now));
    if let Some(answer) = answer {
        send(from, channel, header.id.as_u32(), pki, &answer);
        let mut text = String::<80>::new();
        let _ = write!(
            text,
            "Incoming Key Verification.\nSecurity Number\n{:03} {:03}",
            number / 1000,
            number % 1000
        );
        notify(from, message.nonce, KeyNotice::Number(number), &text);
    }
    true
}

/// What a packet of an exchange was.
#[derive(Debug, PartialEq, Eq)]
enum Received {
    /// B's answer: now the owner enters the number.
    Answer,
    /// A's proof, with the characters to show.
    Proof(String<10>),
    /// Something else, maybe a new request.
    Other,
}

impl Verifier {
    fn pending(&self, node: u32) -> Option<Key> {
        let session = &self.session;
        (session.step != Step::Idle && session.peer == node)
            .then_some(session.pending)
            .flatten()
    }

    fn end(&mut self, now: u32) {
        if self.session.remote {
            self.remote_ended_ms = Some(now);
        }
        self.session = Session::default();
    }

    /// Ends an exchange that took too long, as of when its time was up: the
    /// pause after it runs from there.
    fn expire(&mut self, now: u32, progress: bool) {
        let session = &mut self.session;
        if session.step == Step::Idle {
            return;
        }
        let session_over = now.wrapping_sub(session.started_ms).checked_sub(SESSION_MS);
        let idle_over = now.wrapping_sub(session.progress_ms).checked_sub(IDLE_MS);
        // The longer ago of the two; `None` is less than any time.
        if let Some(over) = session_over.max(idle_over) {
            self.end(now.wrapping_sub(over));
        } else if progress {
            session.progress_ms = now;
        }
    }

    fn ask(&mut self, peer: u32, nonce: u64, me: Me, now: u32) -> Option<KeyVerification> {
        self.expire(now, false);
        if self.session.step != Step::Idle {
            return None;
        }
        self.session = Session {
            step: Step::Asked,
            nonce,
            peer,
            started_ms: now,
            progress_ms: now,
            ..Session::default()
        };
        Some(message(nonce, &me.key, None))
    }

    fn answer(
        &mut self,
        from: u32,
        request: &KeyVerification,
        known_key: Option<Key>,
        number: u32,
        me: Me,
        now: u32,
    ) -> Option<KeyVerification> {
        let paused = self
            .remote_ended_ms
            .is_some_and(|ended| now.wrapping_sub(ended) < REMOTE_PAUSE_MS);
        if self.session.step != Step::Idle || paused {
            return None;
        }
        let key = known_key.or_else(|| request.hash1.as_slice().try_into().ok())?;
        let proof = proof(number, request.nonce, (from, &key), (me.num, &me.key));
        let promise = promise(request.nonce, &proof);
        self.session = Session {
            step: Step::WantsProof,
            nonce: request.nonce,
            peer: from,
            remote: true,
            proof,
            promise,
            pending: known_key.is_none().then_some(key),
            started_ms: now,
            progress_ms: now,
        };
        Some(message(request.nonce, &me.key, Some(&promise)))
    }

    fn receive(
        &mut self,
        from: u32,
        message: &KeyVerification,
        pki: bool,
        known_key: Option<Key>,
        now: u32,
    ) -> Received {
        self.expire(now, false);
        let session = &mut self.session;
        if from != session.peer || message.nonce != session.nonce {
            return Received::Other;
        }
        let first: Option<Key> = message.hash1.as_slice().try_into().ok();
        let second: Option<Key> = message.hash2.as_slice().try_into().ok();
        match (session.step, first, second) {
            (Step::Asked, Some(key), Some(promise)) => {
                session.promise = promise;
                session.pending = known_key.is_none().then_some(key);
                session.step = Step::WantsNumber;
                session.progress_ms = now;
                Received::Answer
            }
            (Step::WantsProof, Some(proof), _) if pki && proof == session.proof => {
                session.step = Step::WantsOwner;
                session.progress_ms = now;
                Received::Proof(code(&proof))
            }
            _ => Received::Other,
        }
    }

    fn enter(&mut self, number: u32, key: Key, me: Me, now: u32) -> Option<KeyVerification> {
        let session = &mut self.session;
        if session.step != Step::WantsNumber {
            return None;
        }
        let peer = (session.peer, &key);
        let proof = proof(number, session.nonce, (me.num, &me.key), peer);
        if promise(session.nonce, &proof) != session.promise {
            return None;
        }
        session.proof = proof;
        session.step = Step::WantsOwner;
        session.progress_ms = now;
        Some(message(session.nonce, &proof, None))
    }

    /// The owner accepts: the node, and its key when it is new.
    fn accept(&mut self, now: u32) -> Option<(u32, Option<Key>)> {
        let accepted = (self.session.step == Step::WantsOwner)
            .then_some((self.session.peer, self.session.pending));
        self.end(now);
        accepted
    }
}

/// Hash 1 of C++: of the number, the nonce, and the asking and the asked
/// node with their keys.
fn proof(number: u32, nonce: u64, asking: (u32, &Key), asked: (u32, &Key)) -> Key {
    sha256_parts(&[
        &number.to_le_bytes(),
        &nonce.to_le_bytes(),
        &asking.0.to_le_bytes(),
        &asked.0.to_le_bytes(),
        asking.1,
        asked.1,
    ])
}

/// Hash 2 of C++.
fn promise(nonce: u64, proof: &Key) -> Key {
    sha256_parts(&[&nonce.to_le_bytes(), proof])
}

/// The characters both owners see (C++ `generateVerificationCode`).
fn code(proof: &Key) -> String<10> {
    let mut code = String::new();
    for (index, byte) in proof.iter().take(9).enumerate() {
        let character = if index == 4 { b' ' } else { (byte >> 2) + b'0' };
        let _ = code.push(char::from(character));
    }
    code
}

fn message(nonce: u64, first: &Key, second: Option<&Key>) -> KeyVerification {
    let mut message = KeyVerification {
        nonce,
        ..KeyVerification::default()
    };
    let _ = message.hash1.extend_from_slice(first);
    if let Some(second) = second {
        let _ = message.hash2.extend_from_slice(second);
    }
    message
}

fn send(to: u32, channel: usize, request_id: u32, pki: bool, message: &KeyVerification) {
    let mut data = Data::default();
    data.set_portnum(PortNum::KeyVerificationApp);
    data.want_response = request_id == 0;
    if request_id != 0 {
        data.set_request_id(request_id);
    }
    let mut payload = Vec::new();
    if message.encode(&mut PbEncoder::new(&mut payload)).is_ok() {
        data.payload = payload;
        send_data(to, channel, pki, data);
    }
}

/// So the peer sees who we are right away (C++ `sendOurNodeInfo`).
fn send_our_info(to: u32) {
    let mut data = Data::default();
    if oximesh_mesh::payload::encode_user(&state::our_user(), &mut data).is_ok() {
        send_data(to, 0, false, data);
    }
}

fn send_data(to: u32, channel: usize, pki: bool, data: Data) {
    let packet = MeshPacket {
        to,
        channel: channel as _,
        hop_limit: state::hop_limit(),
        pki_encrypted: pki,
        payload_variant: Some(MeshPacket_::PayloadVariant::Decoded(data)),
        ..MeshPacket::default()
    };
    let _ = RADIO_COMMANDS.try_send(RadioCommand::SendPacket(packet));
}

fn notify(peer: u32, nonce: u64, notice: KeyNotice, text: &str) {
    let name = state::node_long_name(peer);
    let kind = NotificationKind::KeyVerification {
        nonce,
        name: name.unwrap_or_else(|| String::try_from("Unknown").unwrap_or_default()),
        notice,
    };
    state::notify_phone(Level::Warning, kind, 0, text);
}

fn notify_final(peer: u32, nonce: u64, sender: bool, code: String<10>) {
    let mut text = String::<120>::new();
    let _ = write!(
        text,
        "Final confirmation for {} manual key verification Verification: \n{code}",
        if sender { "outgoing" } else { "incoming" }
    );
    notify(peer, nonce, KeyNotice::Final { sender, code }, &text);
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Me = Me {
        num: 0x1111_1111,
        key: [0xAA; 32],
    };
    const B: Me = Me {
        num: 0x2222_2222,
        key: [0xBB; 32],
    };
    const NUMBER: u32 = 123_456;
    const NONCE: u64 = 0x0102_0304_0506_0708;

    /// Both sides up to where A's owner has to enter the number.
    fn until_the_number(a_known: Option<Key>, b_known: Option<Key>) -> (Verifier, Verifier) {
        let (mut a, mut b) = (Verifier::default(), Verifier::default());
        let request = a.ask(B.num, NONCE, A, 0).unwrap();
        assert_eq!(
            b.receive(A.num, &request, false, a_known, 1),
            Received::Other
        );
        let answer = b.answer(A.num, &request, a_known, NUMBER, B, 1).unwrap();
        assert_eq!(
            a.receive(B.num, &answer, false, b_known, 2),
            Received::Answer
        );
        (a, b)
    }

    #[test]
    fn strangers_end_with_each_others_key() {
        let (mut a, mut b) = until_the_number(None, None);
        assert_eq!(a.pending(B.num), Some(B.key));
        assert_eq!(b.pending(A.num), Some(A.key));
        assert_eq!(b.pending(B.num), None);
        let proof = a.enter(NUMBER, B.key, A, 3).unwrap();
        let Received::Proof(shown) = b.receive(A.num, &proof, true, None, 4) else {
            panic!("no proof");
        };
        assert_eq!(shown, code(&a.session.proof));
        assert_eq!(shown.len(), 9);
        assert_eq!(a.accept(5), Some((B.num, Some(B.key))));
        assert_eq!(b.accept(5), Some((A.num, Some(A.key))));
        assert_eq!(a.session.step, Step::Idle);
        assert_eq!(b.pending(A.num), None);
    }

    #[test]
    fn a_wrong_number_key_or_channel_proves_nothing() {
        let (mut a, mut b) = until_the_number(Some(A.key), Some(B.key));
        assert_eq!(a.pending(B.num), None);
        assert!(a.enter(NUMBER + 1, B.key, A, 3).is_none());
        assert!(a.enter(NUMBER, [0xCC; 32], A, 3).is_none());
        assert_eq!(a.accept(3), None);
        let (mut a, mut b2) = until_the_number(Some(A.key), Some(B.key));
        let proof = a.enter(NUMBER, B.key, A, 3).unwrap();
        // Not PKI encrypted, of another node, or of another exchange.
        assert_eq!(b2.receive(A.num, &proof, false, None, 4), Received::Other);
        assert_eq!(b2.receive(0x33, &proof, true, None, 4), Received::Other);
        let mut other = proof.clone();
        other.nonce += 1;
        assert_eq!(b2.receive(A.num, &other, true, None, 4), Received::Other);
        assert_eq!(b2.accept(5), None);
        // B's owner cannot accept before the proof.
        assert_eq!(b.accept(5), None);
    }

    #[test]
    fn a_key_in_the_middle_is_noticed() {
        // B knows A's real key; the request carries another one.
        let (mut a, mut b) = (Verifier::default(), Verifier::default());
        let mut request = a.ask(B.num, NONCE, A, 0).unwrap();
        request.hash1 = Vec::from_slice(&[0xEE; 32]).unwrap();
        let answer = b.answer(A.num, &request, None, NUMBER, B, 1).unwrap();
        a.receive(B.num, &answer, false, None, 2);
        assert!(a.enter(NUMBER, B.key, A, 3).is_none());
    }

    #[test]
    fn an_exchange_ends_and_remote_ones_wait() {
        let mut b = Verifier::default();
        let request = message(NONCE, &A.key, None);
        b.receive(A.num, &request, false, None, 0);
        assert!(b.answer(A.num, &request, None, NUMBER, B, 0).is_some());
        assert!(
            b.answer(0x33, &request, None, NUMBER, B, 1).is_none(),
            "busy"
        );
        b.expire(IDLE_MS - 1, false);
        assert_eq!(b.session.step, Step::WantsProof);
        b.expire(IDLE_MS, false);
        assert_eq!(b.session.step, Step::Idle);
        let again = IDLE_MS + REMOTE_PAUSE_MS;
        assert!(b
            .answer(A.num, &request, None, NUMBER, B, again - 1)
            .is_none());
        assert!(b.answer(A.num, &request, None, NUMBER, B, again).is_some());
        // Nobody looked in the meantime: the pause is over all the same.
        let mut late = Verifier::default();
        assert!(late.answer(A.num, &request, None, NUMBER, B, 0).is_some());
        late.expire(again, false);
        assert!(late
            .answer(A.num, &request, None, NUMBER, B, again)
            .is_some());
        // The app keeps it alive, but not for ever.
        for minute in 0..6 {
            b.expire(again + minute * 30_000, true);
            assert_ne!(b.session.step, Step::Idle);
        }
        b.expire(again + SESSION_MS, true);
        assert_eq!(b.session.step, Step::Idle);
    }

    #[test]
    fn the_hashes_are_those_of_cpp() {
        // sha256(number, nonce, A, B, key A, key B), little-endian.
        let mut bytes = std::vec::Vec::new();
        bytes.extend_from_slice(&[0x40, 0xE2, 0x01, 0x00]);
        bytes.extend_from_slice(&[8, 7, 6, 5, 4, 3, 2, 1]);
        bytes.extend_from_slice(&[0x11; 4]);
        bytes.extend_from_slice(&[0x22; 4]);
        bytes.extend_from_slice(&[0xAA; 32]);
        bytes.extend_from_slice(&[0xBB; 32]);
        let whole = sha256_parts(&[&bytes]);
        assert_eq!(
            proof(NUMBER, NONCE, (A.num, &A.key), (B.num, &B.key)),
            whole
        );
        assert_eq!(code(&[0xFF; 32]).as_str(), "oooo oooo");
        assert_eq!(code(&[0; 32]).as_str(), "0000 0000");
    }
}
