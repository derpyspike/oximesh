// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Jennifer Sanchez (@derpyspike) and OxiMesh contributors
//! Cryptographic helpers shared by the firmware.
//!
//! The C++ firmware uses two independent layers:
//!
//! - channel encryption: AES-CTR with a channel-wide PSK;
//! - per-peer PKI: X25519 ECDH, SHA-256 and AES-256-CCM.
//!
//! Both layers are implemented here over RustCrypto primitives. The
//! format-sensitive helpers stay public because firmware storage and the phone
//! API need the same nonce and node-number rules.

#![forbid(unsafe_code)]
#![no_std]

use aes::cipher::{KeyIvInit, StreamCipher};
use ccm::aead::{AeadInPlace, KeyInit};
use ccm::consts::{U12, U13, U8};
use ccm::Ccm;
use ctr::Ctr32BE;
use curve25519_dalek::edwards::EdwardsPoint;
use curve25519_dalek::montgomery::MontgomeryPoint;
use curve25519_dalek::scalar::Scalar;
use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256, Sha512};
use x25519_dalek::{PublicKey, StaticSecret};

/// Errors returned by the cryptographic helpers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CryptoError {
    /// A channel PSK was neither empty nor 16 or 32 bytes.
    InvalidPskLength(usize),
    /// The AES key length was not 16 or 32 bytes.
    InvalidKeyLength,
    /// An X25519 public key was weak or the shared secret was all zeroes.
    InvalidPublicKey,
    /// A PKI payload was too short or did not fit the output buffer.
    InvalidPkiLength,
    /// AES-CCM authentication failed.
    PkiAuthentication,
}

/// A channel encryption key.
///
/// The C++ firmware treats an empty PSK as "no crypto", a 16-byte PSK as
/// AES-128 and a 32-byte PSK as AES-256. One-byte shorthand PSKs are expanded
/// by the channel layer before they reach this type.
#[derive(Clone)]
pub enum ChannelKey {
    /// No channel encryption.
    None,
    /// AES-128 channel key.
    Aes128([u8; 16]),
    /// AES-256 channel key.
    Aes256([u8; 32]),
    /// AES-128 channel key on an AEAD channel (Nexus `use_aead`): AES-CCM
    /// with a 12-byte tag instead of AES-CTR (C++ `encryptPacketCCM`).
    Aes128Ccm([u8; 16]),
    /// AES-256 channel key on an AEAD channel.
    Aes256Ccm([u8; 32]),
}

/// The AES-CCM tag on an AEAD channel packet (C++ `AEAD_TAG_SIZE`,
/// `MESHTASTIC_AEAD_OVERHEAD`).
pub const AEAD_TAG_LEN: usize = 12;

/// AES-CCM for AEAD channels: `L = 2` as in C++ `aes-ccm.cpp` (13-byte
/// nonce), 12-byte tag.
type ChannelCcm128 = Ccm<aes::Aes128, U12, U13>;
type ChannelCcm256 = Ccm<aes::Aes256, U12, U13>;

impl ChannelKey {
    /// Builds a key from a channel PSK.
    pub fn from_psk(psk: &[u8]) -> Result<Self, CryptoError> {
        match psk.len() {
            0 => Ok(Self::None),
            16 => {
                let mut key = [0u8; 16];
                key.copy_from_slice(psk);
                Ok(Self::Aes128(key))
            }
            32 => {
                let mut key = [0u8; 32];
                key.copy_from_slice(psk);
                Ok(Self::Aes256(key))
            }
            other => Err(CryptoError::InvalidPskLength(other)),
        }
    }

    /// Returns the raw key bytes, or an empty slice for [`ChannelKey::None`].
    ///
    /// This is for compatibility code that needs the resolved key bytes (for
    /// example a secondary channel borrowing the primary key). It is not a
    /// general-purpose key export API.
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Self::None => &[],
            Self::Aes128(key) | Self::Aes128Ccm(key) => key,
            Self::Aes256(key) | Self::Aes256Ccm(key) => key,
        }
    }

    /// The same key on an AEAD channel (`on`) or a plain one. A channel
    /// without a key stays without (C++ `fixupChannel` clears `use_aead`
    /// when the key is empty).
    pub fn with_aead(self, on: bool) -> Self {
        match (self, on) {
            (Self::Aes128(key) | Self::Aes128Ccm(key), true) => Self::Aes128Ccm(key),
            (Self::Aes256(key) | Self::Aes256Ccm(key), true) => Self::Aes256Ccm(key),
            (Self::Aes128(key) | Self::Aes128Ccm(key), false) => Self::Aes128(key),
            (Self::Aes256(key) | Self::Aes256Ccm(key), false) => Self::Aes256(key),
            (Self::None, _) => Self::None,
        }
    }

    /// True on an AEAD channel: packets use [`ChannelKey::seal`] and
    /// [`ChannelKey::open`] instead of AES-CTR.
    pub fn is_aead(&self) -> bool {
        matches!(self, Self::Aes128Ccm(_) | Self::Aes256Ccm(_))
    }

    /// C++ `encryptPacketCCM`: encrypts the first `len` bytes of `buf` in
    /// place and writes the tag after them; returns `len + AEAD_TAG_LEN`.
    /// The nonce is the channel nonce (packet id, sender), the additional
    /// data `from` then `to`, both little-endian.
    pub fn seal(
        &self,
        from: u32,
        to: u32,
        packet_id: u32,
        len: usize,
        buf: &mut [u8],
    ) -> Result<usize, CryptoError> {
        let total = len + AEAD_TAG_LEN;
        if buf.len() < total {
            return Err(CryptoError::InvalidPkiLength);
        }
        let nonce = channel_nonce(from, packet_id);
        let aad = aead_aad(from, to);
        let (plain, rest) = buf.split_at_mut(len);
        let tag = match self {
            Self::Aes128Ccm(key) => ChannelCcm128::new_from_slice(key)
                .map_err(|_| CryptoError::InvalidKeyLength)?
                .encrypt_in_place_detached((&nonce[..13]).into(), &aad, plain)
                .map(|tag| {
                    let mut out = [0u8; AEAD_TAG_LEN];
                    out.copy_from_slice(&tag);
                    out
                }),
            Self::Aes256Ccm(key) => ChannelCcm256::new_from_slice(key)
                .map_err(|_| CryptoError::InvalidKeyLength)?
                .encrypt_in_place_detached((&nonce[..13]).into(), &aad, plain)
                .map(|tag| {
                    let mut out = [0u8; AEAD_TAG_LEN];
                    out.copy_from_slice(&tag);
                    out
                }),
            _ => return Err(CryptoError::InvalidKeyLength),
        }
        .map_err(|_| CryptoError::PkiAuthentication)?;
        rest[..AEAD_TAG_LEN].copy_from_slice(&tag);
        Ok(total)
    }

    /// C++ `decryptPacketCCM`: checks the tag at the end of `buf` and
    /// decrypts the rest in place; returns the plaintext length. A failed
    /// check is an error, never a CTR fallback.
    pub fn open(
        &self,
        from: u32,
        to: u32,
        packet_id: u32,
        buf: &mut [u8],
    ) -> Result<usize, CryptoError> {
        if buf.len() <= AEAD_TAG_LEN {
            return Err(CryptoError::InvalidPkiLength);
        }
        let len = buf.len() - AEAD_TAG_LEN;
        let nonce = channel_nonce(from, packet_id);
        let aad = aead_aad(from, to);
        let (cipher, tag) = buf.split_at_mut(len);
        let tag: &[u8] = tag;
        match self {
            Self::Aes128Ccm(key) => ChannelCcm128::new_from_slice(key)
                .map_err(|_| CryptoError::InvalidKeyLength)?
                .decrypt_in_place_detached((&nonce[..13]).into(), &aad, cipher, tag.into()),
            Self::Aes256Ccm(key) => ChannelCcm256::new_from_slice(key)
                .map_err(|_| CryptoError::InvalidKeyLength)?
                .decrypt_in_place_detached((&nonce[..13]).into(), &aad, cipher, tag.into()),
            _ => return Err(CryptoError::InvalidKeyLength),
        }
        .map_err(|_| CryptoError::PkiAuthentication)?;
        Ok(len)
    }

    /// Encrypts a Meshtastic payload in place.
    ///
    /// The nonce is built from the sender and packet ID, so the same function
    /// is used for decryption.
    pub fn encrypt_in_place(&self, from: u32, packet_id: u32, data: &mut [u8]) {
        let nonce = channel_nonce(from, packet_id);
        self.apply_ctr(&nonce, data);
    }

    /// Decrypts a Meshtastic payload in place.
    pub fn decrypt_in_place(&self, from: u32, packet_id: u32, data: &mut [u8]) {
        self.encrypt_in_place(from, packet_id, data);
    }

    fn apply_ctr(&self, nonce: &[u8; 16], data: &mut [u8]) {
        let result = match self {
            // An AEAD channel never uses CTR (see `seal`/`open`).
            Self::None | Self::Aes128Ccm(_) | Self::Aes256Ccm(_) => return,
            Self::Aes128(key) => aes_ctr_apply_in_place(key, nonce, data),
            Self::Aes256(key) => aes_ctr_apply_in_place(key, nonce, data),
        };

        // The key lengths are fixed by the enum variants, so the only possible
        // error is an internal length mismatch. There is nothing sensible to
        // do on the radio path; leaving the buffer unchanged is safer than a
        // panic. The public raw helper returns the error for callers that can
        // handle it.
        debug_assert!(result.is_ok());
        let _ = result;
    }
}

impl core::fmt::Debug for ChannelKey {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // Never print key material.
        match self {
            Self::None => formatter.write_str("ChannelKey::None"),
            Self::Aes128(_) => formatter.write_str("ChannelKey::Aes128([REDACTED])"),
            Self::Aes256(_) => formatter.write_str("ChannelKey::Aes256([REDACTED])"),
            Self::Aes128Ccm(_) => formatter.write_str("ChannelKey::Aes128Ccm([REDACTED])"),
            Self::Aes256Ccm(_) => formatter.write_str("ChannelKey::Aes256Ccm([REDACTED])"),
        }
    }
}

/// Applies AES-CTR with a 32-bit big-endian counter.
///
/// The C++ firmware uses RadioLib's `CTR` with `setCounterSize(4)`; the
/// RFC 3686 vectors in `test_AES_CTR()` pin that the counter is big-endian.
pub fn aes_ctr_apply_in_place(
    key: &[u8],
    nonce: &[u8; 16],
    data: &mut [u8],
) -> Result<(), CryptoError> {
    match key.len() {
        16 => {
            let mut cipher = Ctr32BE::<aes::Aes128>::new_from_slices(key, nonce)
                .map_err(|_| CryptoError::InvalidKeyLength)?;
            cipher.apply_keystream(data);
            Ok(())
        }
        32 => {
            let mut cipher = Ctr32BE::<aes::Aes256>::new_from_slices(key, nonce)
                .map_err(|_| CryptoError::InvalidKeyLength)?;
            cipher.apply_keystream(data);
            Ok(())
        }
        _ => Err(CryptoError::InvalidKeyLength),
    }
}

/// Builds the channel nonce for a packet.
///
/// Layout copied from `CryptoEngine::initNonce()` with `extraNonce = 0`:
///
/// ```text
/// bytes 0..8   packet id, little-endian u64 (the high half is zero)
/// bytes 8..12  sender node number, little-endian u32
/// bytes 12..16 counter, starts at zero
/// ```
pub fn channel_nonce(from: u32, packet_id: u32) -> [u8; 16] {
    let mut nonce = [0u8; 16];
    nonce[0..8].copy_from_slice(&u64::from(packet_id).to_le_bytes());
    nonce[8..12].copy_from_slice(&from.to_le_bytes());
    nonce
}

/// C++ `initAad`: the sender then the destination, little-endian.
fn aead_aad(from: u32, to: u32) -> [u8; 8] {
    let mut aad = [0u8; 8];
    aad[..4].copy_from_slice(&from.to_le_bytes());
    aad[4..].copy_from_slice(&to.to_le_bytes());
    aad
}

/// Builds the PKI nonce for a packet.
///
/// This deliberately mirrors the **actual** C++ `initNonce()` code, not the
/// comment above it: `extraNonce` is written at byte offset 4, overwriting the
/// high half of the packet number. The C++ `test_PKC` vector pins that layout.
pub fn pki_nonce(from: u32, packet_id: u32, extra_nonce: u32) -> [u8; 16] {
    let mut nonce = [0u8; 16];
    nonce[0..4].copy_from_slice(&packet_id.to_le_bytes());
    nonce[4..8].copy_from_slice(&extra_nonce.to_le_bytes());
    nonce[8..12].copy_from_slice(&from.to_le_bytes());
    nonce
}

/// Length of a Curve25519 public or private key in bytes.
pub const CURVE25519_KEY_LEN: usize = 32;

/// Length of an XEdDSA signature in bytes.
pub const XEDDSA_SIGNATURE_LEN: usize = 64;

/// Number of bytes in a pairwise Routing.ack_proof.
pub const ACK_PROOF_LEN: usize = 8;

/// Length of an AES block in bytes.
pub const AES_BLOCK_LEN: usize = 16;

/// MAC length used by Meshtastic PKI packets.
///
/// Mirrors `MESHTASTIC_PKC_OVERHEAD` in the C++ firmware: 8 bytes of CCM MAC
/// plus a 4-byte `extraNonce`.
pub const PKI_MAC_LEN: usize = 8;

/// Total clear-text overhead of a Meshtastic PKI packet.
pub const PKI_OVERHEAD: usize = PKI_MAC_LEN + 4;

/// AES-256-CCM used by Meshtastic PKI packets.
///
/// The C++ `aes-ccm.cpp` fixes `L = 2`, so the nonce is 13 bytes and the
/// plaintext length is encoded as a big-endian u16. `M = 8` matches
/// `PKI_MAC_LEN`.
type PkiCcm = Ccm<aes::Aes256, U8, U13>;

/// A Curve25519 key pair used for Meshtastic PKI.
///
/// The private key is not printable and the type deliberately does not expose
/// it through `Debug`.
#[derive(Clone)]
pub struct PkiIdentity {
    private: [u8; CURVE25519_KEY_LEN],
    public: [u8; CURVE25519_KEY_LEN],
}

impl PkiIdentity {
    /// Builds an identity from a stored 32-byte private key.
    pub fn from_private(private: [u8; CURVE25519_KEY_LEN]) -> Self {
        let secret = StaticSecret::from(private);
        let public = PublicKey::from(&secret).to_bytes();
        Self { private, public }
    }

    /// Generates an identity from caller-supplied entropy.
    ///
    /// The firmware passes bytes from the hardware RNG; host tests pass a
    /// deterministic buffer so key handling is reproducible.
    pub fn generate(fill: impl FnOnce(&mut [u8; CURVE25519_KEY_LEN])) -> Self {
        let mut private = [0u8; CURVE25519_KEY_LEN];
        fill(&mut private);
        Self::from_private(private)
    }

    /// The Curve25519 public key.
    pub const fn public_key(&self) -> &[u8; CURVE25519_KEY_LEN] {
        &self.public
    }

    /// The stored private key. Treat the return value as secret material.
    pub const fn private_key(&self) -> &[u8; CURVE25519_KEY_LEN] {
        &self.private
    }

    /// The Meshtastic node number derived from this identity.
    pub fn node_num(&self) -> u32 {
        node_num_from_public_key(&self.public)
    }

    /// Derives the PKI shared key with a peer.
    ///
    /// The result is `SHA256(X25519(our private, peer public))`, matching
    /// `CryptoEngine::setCryptoSharedSecret()`.
    pub fn shared_key(&self, peer: &[u8; CURVE25519_KEY_LEN]) -> Result<[u8; 32], CryptoError> {
        pki_shared_key(&self.private, peer)
    }

    /// Encrypts `plaintext` for `peer`.
    ///
    /// `out` receives the ciphertext followed by the 8-byte MAC and the
    /// 4-byte little-endian `extra_nonce`. Returns the total cleared length.
    pub fn encrypt(
        &self,
        peer: &[u8; CURVE25519_KEY_LEN],
        from: u32,
        packet_id: u32,
        extra_nonce: u32,
        plaintext: &[u8],
        out: &mut [u8],
    ) -> Result<usize, CryptoError> {
        pki_encrypt(
            &self.private,
            peer,
            from,
            packet_id,
            extra_nonce,
            plaintext,
            out,
        )
    }

    /// Decrypts a PKI payload from `peer`.
    ///
    /// `payload` is the on-air body: ciphertext, 8-byte MAC, then the
    /// 4-byte `extra_nonce`. Returns the plaintext length.
    pub fn decrypt(
        &self,
        peer: &[u8; CURVE25519_KEY_LEN],
        from: u32,
        packet_id: u32,
        payload: &[u8],
        out: &mut [u8],
    ) -> Result<usize, CryptoError> {
        pki_decrypt(&self.private, peer, from, packet_id, payload, out)
    }
}

impl core::fmt::Debug for PkiIdentity {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("PkiIdentity")
            .field("public", &self.public)
            .field("private", &"[REDACTED]")
            .finish()
    }
}

/// Derives the PKI shared key from raw key bytes.
pub fn pki_shared_key(
    private: &[u8; CURVE25519_KEY_LEN],
    peer: &[u8; CURVE25519_KEY_LEN],
) -> Result<[u8; 32], CryptoError> {
    let secret = StaticSecret::from(*private);
    let peer = PublicKey::from(*peer);
    let shared = secret.diffie_hellman(&peer);
    if shared.as_bytes() == &[0u8; 32] {
        return Err(CryptoError::InvalidPublicKey);
    }
    Ok(Sha256::digest(shared.as_bytes()).into())
}

/// Encrypts one Meshtastic PKI payload.
///
/// The nonce layout is [`pki_nonce`], the key is the SHA-256 of the X25519
/// shared secret, and AES-256-CCM uses an 8-byte tag with no AAD. The
/// `extra_nonce` is appended after the tag, exactly like
/// `CryptoEngine::encryptCurve25519()`.
pub fn pki_encrypt(
    private: &[u8; CURVE25519_KEY_LEN],
    peer: &[u8; CURVE25519_KEY_LEN],
    from: u32,
    packet_id: u32,
    extra_nonce: u32,
    plaintext: &[u8],
    out: &mut [u8],
) -> Result<usize, CryptoError> {
    let total = plaintext
        .len()
        .checked_add(PKI_OVERHEAD)
        .ok_or(CryptoError::InvalidPkiLength)?;
    if out.len() < total {
        return Err(CryptoError::InvalidPkiLength);
    }

    let key = pki_shared_key(private, peer)?;
    let nonce_bytes = pki_nonce(from, packet_id, extra_nonce);
    let nonce = ccm::aead::Nonce::<PkiCcm>::from_slice(&nonce_bytes[..13]);
    let cipher = PkiCcm::new_from_slice(&key).map_err(|_| CryptoError::InvalidKeyLength)?;

    out[..plaintext.len()].copy_from_slice(plaintext);
    let tag = cipher
        .encrypt_in_place_detached(nonce, &[], &mut out[..plaintext.len()])
        .map_err(|_| CryptoError::PkiAuthentication)?;

    out[plaintext.len()..plaintext.len() + PKI_MAC_LEN].copy_from_slice(&tag);
    out[plaintext.len() + PKI_MAC_LEN..total].copy_from_slice(&extra_nonce.to_le_bytes());
    Ok(total)
}

/// Decrypts one Meshtastic PKI payload.
pub fn pki_decrypt(
    private: &[u8; CURVE25519_KEY_LEN],
    peer: &[u8; CURVE25519_KEY_LEN],
    from: u32,
    packet_id: u32,
    payload: &[u8],
    out: &mut [u8],
) -> Result<usize, CryptoError> {
    if payload.len() <= PKI_OVERHEAD {
        return Err(CryptoError::InvalidPkiLength);
    }

    let ciphertext_len = payload.len() - PKI_OVERHEAD;
    if out.len() < ciphertext_len {
        return Err(CryptoError::InvalidPkiLength);
    }

    let tag = &payload[ciphertext_len..ciphertext_len + PKI_MAC_LEN];
    let extra_nonce = u32::from_le_bytes([
        payload[ciphertext_len + PKI_MAC_LEN],
        payload[ciphertext_len + PKI_MAC_LEN + 1],
        payload[ciphertext_len + PKI_MAC_LEN + 2],
        payload[ciphertext_len + PKI_MAC_LEN + 3],
    ]);

    let key = pki_shared_key(private, peer)?;
    let nonce_bytes = pki_nonce(from, packet_id, extra_nonce);
    let nonce = ccm::aead::Nonce::<PkiCcm>::from_slice(&nonce_bytes[..13]);
    let cipher = PkiCcm::new_from_slice(&key).map_err(|_| CryptoError::InvalidKeyLength)?;

    out[..ciphertext_len].copy_from_slice(&payload[..ciphertext_len]);
    cipher
        .decrypt_in_place_detached(nonce, &[], &mut out[..ciphertext_len], tag.into())
        .map_err(|_| CryptoError::PkiAuthentication)?;

    Ok(ciphertext_len)
}

/// Signs a message with the XEdDSA construction used by Meshtastic.
///
/// The Curve25519 private key is clamped, converted to an Ed25519 key pair,
/// and its public point is normalized to sign bit zero. `random` is the
/// XEdDSA hedge (the first 32 bytes of the C++ signature buffer). The returned
/// signature is the usual 32-byte `R` followed by 32-byte `s`.
pub fn xeddsa_sign(
    private: &[u8; CURVE25519_KEY_LEN],
    message: &[u8],
    random: [u8; 32],
) -> [u8; XEDDSA_SIGNATURE_LEN] {
    let mut scalar_bytes = *private;
    scalar_bytes[0] &= 0xF8;
    scalar_bytes[31] &= 0x7F;
    scalar_bytes[31] |= 0x40;

    let mut scalar = Scalar::from_bytes_mod_order(scalar_bytes);
    let mut public = EdwardsPoint::mul_base(&scalar).compress().to_bytes();
    if public[31] & 0x80 != 0 {
        scalar = -scalar;
        scalar_bytes = scalar.to_bytes();
        public[31] &= 0x7F;
    }

    let prefix_digest = Sha512::digest(scalar_bytes);
    let mut nonce = Sha512::new();
    nonce.update(&prefix_digest[32..64]);
    nonce.update(message);
    nonce.update(random);
    let nonce: [u8; 64] = nonce.finalize().into();
    let r = Scalar::from_bytes_mod_order_wide(&nonce);

    let r_point = EdwardsPoint::mul_base(&r).compress().to_bytes();

    let mut challenge = Sha512::new();
    challenge.update(r_point);
    challenge.update(public);
    challenge.update(message);
    let challenge: [u8; 64] = challenge.finalize().into();
    let k = Scalar::from_bytes_mod_order_wide(&challenge);

    let s = r + k * scalar;
    let mut signature = [0u8; XEDDSA_SIGNATURE_LEN];
    signature[..32].copy_from_slice(&r_point);
    signature[32..].copy_from_slice(&s.to_bytes());
    signature
}

/// Verifies a Meshtastic XEdDSA signature with the sender's Curve25519 key.
pub fn xeddsa_verify(
    public: &[u8; CURVE25519_KEY_LEN],
    message: &[u8],
    signature: &[u8; XEDDSA_SIGNATURE_LEN],
) -> bool {
    let Some(edwards) = MontgomeryPoint(*public).to_edwards(0) else {
        return false;
    };
    let mut ed_public = edwards.compress().to_bytes();
    ed_public[31] &= 0x7F;

    let Ok(key) = VerifyingKey::from_bytes(&ed_public) else {
        return false;
    };
    let signature = Signature::from_bytes(signature);
    key.verify_strict(message, &signature).is_ok()
}

/// SHA-256 of the public keys known to be weak (C++ `LOW_ENTROPY_HASHES`,
/// `NodeDB.h`): keys from the pre-2.8 low-entropy key generation.
const LOW_ENTROPY_HASHES: [[u8; 32]; 24] = [
    [
        0xf4, 0x7e, 0xcc, 0x17, 0xe6, 0xb4, 0xa3, 0x22, 0xec, 0xee, 0xd9, 0x08, 0x4f, 0x39, 0x63,
        0xea, 0x80, 0x75, 0xe1, 0x24, 0xce, 0x05, 0x36, 0x69, 0x63, 0xb2, 0xcb, 0xc0, 0x28, 0xd3,
        0x34, 0x8b,
    ],
    [
        0x5a, 0x9e, 0xa2, 0xa6, 0x8a, 0xa6, 0x66, 0xc1, 0x5f, 0x55, 0x00, 0x64, 0xa3, 0xa6, 0xfe,
        0x71, 0xc0, 0xbb, 0x82, 0xc3, 0x32, 0x3d, 0x7a, 0x7a, 0xe3, 0x6e, 0xfd, 0xdd, 0xad, 0x3a,
        0x66, 0xb9,
    ],
    [
        0xb3, 0xdf, 0x3b, 0x2e, 0x67, 0xb6, 0xd5, 0xf8, 0xdf, 0x76, 0x2c, 0x45, 0x5e, 0x2e, 0xbd,
        0x16, 0xc5, 0xf8, 0x67, 0xaa, 0x15, 0xf8, 0x92, 0x0b, 0xdf, 0x5a, 0x66, 0x50, 0xac, 0x0d,
        0xbb, 0x2f,
    ],
    [
        0x3b, 0x8f, 0x86, 0x3a, 0x38, 0x1f, 0x77, 0x39, 0xa9, 0x4e, 0xef, 0x91, 0x18, 0x5a, 0x62,
        0xe1, 0xaa, 0x9d, 0x36, 0xea, 0xce, 0x60, 0x35, 0x8d, 0x9d, 0x1f, 0xf4, 0xb8, 0xc9, 0x13,
        0x6a, 0x5d,
    ],
    [
        0x36, 0x7e, 0x2d, 0xe1, 0x84, 0x5f, 0x42, 0x52, 0x29, 0x11, 0x0a, 0x25, 0x64, 0x54, 0x6a,
        0x6b, 0xfd, 0xb6, 0x65, 0xff, 0x15, 0x1a, 0x51, 0x71, 0x22, 0x40, 0x57, 0xf6, 0x91, 0x9b,
        0x64, 0x58,
    ],
    [
        0x16, 0x77, 0xeb, 0xa4, 0x52, 0x91, 0xfb, 0x26, 0xcf, 0x8f, 0xd7, 0xd9, 0xd1, 0x5d, 0xc4,
        0x68, 0x73, 0x75, 0xed, 0xc5, 0x95, 0x58, 0xee, 0x90, 0x56, 0xd4, 0x2f, 0x31, 0x29, 0xf7,
        0x8c, 0x1f,
    ],
    [
        0x31, 0x8c, 0xa9, 0x5e, 0xed, 0x3c, 0x12, 0xbf, 0x97, 0x9c, 0x47, 0x8e, 0x98, 0x9d, 0xc2,
        0x3e, 0x86, 0x23, 0x90, 0x29, 0xc8, 0xb0, 0x20, 0xf8, 0xb1, 0xb0, 0xaa, 0x19, 0x2a, 0xcf,
        0x0a, 0x54,
    ],
    [
        0xa4, 0x8a, 0x99, 0x0e, 0x51, 0xdc, 0x12, 0x20, 0xf3, 0x13, 0xf5, 0x2b, 0x3a, 0xe2, 0x43,
        0x42, 0xc6, 0x52, 0x98, 0xcd, 0xbb, 0xca, 0xb1, 0x31, 0xa0, 0xd4, 0xd6, 0x30, 0xf3, 0x27,
        0xfb, 0x49,
    ],
    [
        0xd2, 0x3f, 0x13, 0x8d, 0x22, 0x04, 0x8d, 0x07, 0x59, 0x58, 0xa0, 0xf9, 0x55, 0xcf, 0x30,
        0xa0, 0x2e, 0x2f, 0xca, 0x80, 0x20, 0xe4, 0xde, 0xa1, 0xad, 0xd9, 0x58, 0xb3, 0x43, 0x2b,
        0x22, 0x70,
    ],
    [
        0x40, 0x41, 0xec, 0x6a, 0xd2, 0xd6, 0x03, 0xe4, 0x9a, 0x9e, 0xbd, 0x6c, 0x0a, 0x9b, 0x75,
        0xa4, 0xbc, 0xab, 0x6f, 0xa7, 0x95, 0xff, 0x2d, 0xf6, 0xe9, 0xb9, 0xab, 0x4c, 0x0c, 0x1c,
        0xd0, 0x3b,
    ],
    [
        0x22, 0x49, 0x32, 0x2b, 0x00, 0xf9, 0x22, 0xfa, 0x17, 0x02, 0xe9, 0x64, 0x82, 0xf0, 0x4d,
        0x1b, 0xc7, 0x04, 0xfc, 0xdc, 0x8c, 0x5e, 0xb6, 0xd9, 0x16, 0xd6, 0x37, 0xce, 0x59, 0xaa,
        0x09, 0x49,
    ],
    [
        0x48, 0x6f, 0x1e, 0x48, 0x97, 0x88, 0x64, 0xac, 0xe8, 0xeb, 0x30, 0xa3, 0xc3, 0xe1, 0xcf,
        0x97, 0x39, 0xa6, 0x55, 0x5b, 0x5f, 0xbf, 0x18, 0xb7, 0x3a, 0xdf, 0xa8, 0x75, 0xe7, 0x9d,
        0xe0, 0x1e,
    ],
    [
        0x09, 0xb4, 0xe2, 0x6d, 0x28, 0x98, 0xc9, 0x47, 0x66, 0x46, 0xbf, 0xff, 0x58, 0x17, 0x91,
        0xaa, 0xc3, 0xbf, 0x4a, 0x9d, 0x0b, 0x88, 0xb1, 0xf1, 0x03, 0xdd, 0x61, 0xd7, 0xba, 0x9e,
        0x64, 0x98,
    ],
    [
        0x39, 0x39, 0x84, 0xe0, 0x22, 0x2f, 0x7d, 0x78, 0x45, 0x18, 0x72, 0xb4, 0x13, 0xd2, 0x01,
        0x2f, 0x3c, 0xa1, 0xb0, 0xfe, 0x39, 0xd0, 0xf1, 0x3c, 0x72, 0xd6, 0xef, 0x54, 0xd5, 0x77,
        0x22, 0xa0,
    ],
    [
        0x0a, 0xda, 0x5f, 0xec, 0xff, 0x5c, 0xc0, 0x2e, 0x5f, 0xc4, 0x8d, 0x03, 0xe5, 0x80, 0x59,
        0xd3, 0x5d, 0x49, 0x86, 0xe9, 0x8d, 0xf6, 0xf6, 0x16, 0x35, 0x3d, 0xf9, 0x9b, 0x29, 0x55,
        0x9e, 0x64,
    ],
    [
        0x08, 0x56, 0xf0, 0xd7, 0xef, 0x77, 0xd6, 0x11, 0x1c, 0x8f, 0x95, 0x2d, 0x3c, 0xdf, 0xb1,
        0x22, 0xbf, 0x60, 0x9b, 0xe5, 0xa9, 0xc0, 0x6e, 0x4b, 0x01, 0xdc, 0xd1, 0x57, 0x44, 0xb2,
        0xa5, 0xcf,
    ],
    [
        0x2c, 0xb2, 0x77, 0x85, 0xd6, 0xb7, 0x48, 0x9c, 0xfe, 0xbc, 0x80, 0x26, 0x60, 0xf4, 0x6d,
        0xce, 0x11, 0x31, 0xa2, 0x1e, 0x33, 0x0a, 0x6d, 0x2b, 0x00, 0xfa, 0x0c, 0x90, 0x95, 0x8f,
        0x5c, 0x6b,
    ],
    [
        0xfa, 0x59, 0xc8, 0x6e, 0x94, 0xee, 0x75, 0xc9, 0x9a, 0xb0, 0xfe, 0x89, 0x36, 0x40, 0xc9,
        0x99, 0x4a, 0x3b, 0xf4, 0xaa, 0x12, 0x24, 0xa2, 0x0f, 0xf9, 0xd1, 0x08, 0xcb, 0x78, 0x19,
        0xaa, 0xe5,
    ],
    [
        0x6e, 0x42, 0x7a, 0x4a, 0x8c, 0x61, 0x62, 0x22, 0xa1, 0x89, 0xd3, 0xa4, 0xc2, 0x19, 0xa3,
        0x83, 0x53, 0xa7, 0x7a, 0x0a, 0x89, 0xe2, 0x54, 0x52, 0x62, 0x3d, 0xe7, 0xca, 0x8c, 0xf6,
        0x6a, 0x60,
    ],
    [
        0x20, 0x27, 0x2f, 0xba, 0x0c, 0x99, 0xd7, 0x29, 0xf3, 0x11, 0x35, 0x89, 0x9d, 0x0e, 0x24,
        0xa1, 0xc3, 0xcb, 0xdf, 0x8a, 0xf1, 0xc6, 0xfe, 0xd0, 0xd7, 0x9f, 0x92, 0xd6, 0x8f, 0x59,
        0xbf, 0xe4,
    ],
    [
        0x91, 0x70, 0xb4, 0x7c, 0xfb, 0xff, 0xa0, 0x59, 0x6a, 0x25, 0x1c, 0xa9, 0x9e, 0xe9, 0x43,
        0x81, 0x5d, 0x74, 0xb1, 0xb1, 0x09, 0x28, 0x00, 0x4a, 0xaf, 0xe3, 0xfc, 0xa9, 0x4e, 0x27,
        0x76, 0x4c,
    ],
    [
        0x85, 0xfe, 0x7c, 0xec, 0xb6, 0x78, 0x74, 0xc3, 0xec, 0xe1, 0x32, 0x7f, 0xb0, 0xb7, 0x02,
        0x74, 0xf9, 0x23, 0xd8, 0xe7, 0xfa, 0x14, 0xe6, 0xee, 0x66, 0x44, 0xb1, 0x8c, 0xa5, 0x2f,
        0x7e, 0xd2,
    ],
    [
        0x8e, 0x66, 0x65, 0x7b, 0x3b, 0x6f, 0x7e, 0xcc, 0x57, 0xb4, 0x57, 0xea, 0xcc, 0x83, 0xf5,
        0xaa, 0xf7, 0x65, 0xa3, 0xce, 0x93, 0x72, 0x13, 0xc1, 0xb6, 0x46, 0x7b, 0x29, 0x45, 0xb5,
        0xc8, 0x93,
    ],
    [
        0xcc, 0x11, 0xfb, 0x1a, 0xab, 0xa1, 0x31, 0x87, 0x6a, 0xc6, 0xde, 0x88, 0x87, 0xa9, 0xb9,
        0x59, 0x37, 0x82, 0x8d, 0xb2, 0xcc, 0xd8, 0x97, 0x40, 0x9a, 0x5c, 0x8f, 0x40, 0x55, 0xcb,
        0x4c, 0x3e,
    ],
];

/// C++ `checkLowEntropyPublicKey`: the public key is one of the known weak
/// ones (its SHA-256 is on C++'s list).
pub fn is_low_entropy_public_key(public_key: &[u8]) -> bool {
    if public_key.len() != CURVE25519_KEY_LEN {
        return false;
    }
    let hash: [u8; 32] = Sha256::digest(public_key).into();
    LOW_ENTROPY_HASHES.contains(&hash)
}

/// CRC-32/ISO-HDLC, matching the C++ firmware's `crc32Buffer()`.
///
/// This is a simple bit-at-a-time implementation. It is used for node-number
/// derivation and storage checks, not for per-packet hot-path hashing. If a
/// profile shows it on the radio path, replace it with a table while keeping
/// this function's tests as the contract.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;

    for &byte in data {
        crc ^= u32::from(byte);

        // The reflected CRC-32 polynomial used by Ethernet, gzip and zlib.
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }

    !crc
}

/// Derives the Meshtastic node number from a public key.
///
/// Nexus treats the CRC-32 of the 32-byte public key as the node number, so
/// restoring a key pair also restores the identity peers know.
pub fn node_num_from_public_key(public_key: &[u8; CURVE25519_KEY_LEN]) -> u32 {
    crc32(public_key)
}

/// Compares two byte slices without an early exit on the first difference.
///
/// The length is public information, so returning early for a length mismatch
/// is fine. The loop itself keeps going over every byte, which is what makes
/// the comparison suitable for MACs and key material.
pub fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }

    let mut difference = 0u8;
    for (&a, &b) in left.iter().zip(right) {
        difference |= a ^ b;
    }

    difference == 0
}

/// SHA-256 over `parts`, one after the other.
pub fn sha256_parts(parts: &[&[u8]]) -> [u8; 32] {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update(part);
    }
    hash.finalize().into()
}

/// HMAC-SHA256 over `parts`. The key is a fixed 32 bytes: it fits the 64-byte
/// block, so it is padded with zeros as RFC 2104 says, and a longer key (which
/// RFC 2104 hashes first) cannot be passed at all.
fn hmac_sha256_parts(key: &[u8; 32], parts: &[&[u8]]) -> [u8; 32] {
    let mut block = [0u8; 64];
    block[..32].copy_from_slice(key);

    let mut inner = Sha256::new();
    for byte in &block {
        inner.update([byte ^ 0x36]);
    }
    for part in parts {
        inner.update(part);
    }
    let inner = inner.finalize();

    let mut outer = Sha256::new();
    for byte in &block {
        outer.update([byte ^ 0x5c]);
    }
    outer.update(inner);
    outer.finalize().into()
}

/// Computes the pairwise ACK proof carried in `Routing.ack_proof`.
pub fn ack_proof(
    shared_key: &[u8; 32],
    from: u32,
    to: u32,
    request_id: u32,
    routing: &[u8],
) -> [u8; ACK_PROOF_LEN] {
    let mut prefix = [0u8; 15];
    prefix[..3].copy_from_slice(b"ack");
    prefix[3..7].copy_from_slice(&from.to_le_bytes());
    prefix[7..11].copy_from_slice(&to.to_le_bytes());
    prefix[11..15].copy_from_slice(&request_id.to_le_bytes());
    let digest = hmac_sha256_parts(shared_key, &[&prefix, routing]);
    let mut proof = [0u8; ACK_PROOF_LEN];
    proof.copy_from_slice(&digest[..ACK_PROOF_LEN]);
    proof
}

/// Verifies a pairwise ACK proof in constant time.
pub fn verify_ack_proof(
    shared_key: &[u8; 32],
    from: u32,
    to: u32,
    request_id: u32,
    routing: &[u8],
    claimed: &[u8],
) -> bool {
    if claimed.len() != ACK_PROOF_LEN {
        return false;
    }
    let expected = ack_proof(shared_key, from, to, request_id, routing);
    constant_time_eq(&expected, claimed)
}

#[cfg(test)]
mod tests {

    #[test]
    fn the_weak_key_list_is_cpps_and_ordinary_keys_pass() {
        // First and last entry as C++ NodeDB.h LOW_ENTROPY_HASHES.
        assert_eq!(LOW_ENTROPY_HASHES[0][..4], [0xf4, 0x7e, 0xcc, 0x17]);
        assert_eq!(LOW_ENTROPY_HASHES[23][28..], [0x55, 0xcb, 0x4c, 0x3e]);
        let mut sorted = LOW_ENTROPY_HASHES;
        sorted.sort_unstable();
        assert!(sorted.windows(2).all(|pair| pair[0] != pair[1]));
        let identity = PkiIdentity::from_private([7; 32]);
        assert!(!is_low_entropy_public_key(identity.public_key()));
        assert!(!is_low_entropy_public_key(&[0; 32]));
        assert!(!is_low_entropy_public_key(&[0; 31]));
    }
    use super::{
        ack_proof, aes_ctr_apply_in_place, channel_nonce, constant_time_eq, crc32,
        is_low_entropy_public_key, node_num_from_public_key, pki_decrypt, pki_encrypt, pki_nonce,
        pki_shared_key, verify_ack_proof, xeddsa_sign, xeddsa_verify, ChannelKey, CryptoError,
        PkiIdentity, LOW_ENTROPY_HASHES,
    };

    fn hex<const N: usize>(text: &str) -> [u8; N] {
        let mut out = [0u8; N];

        for (index, chunk) in text.as_bytes().chunks(2).enumerate() {
            let high = (chunk[0] as char).to_digit(16).expect("hex digit") as u8;
            let low = (chunk[1] as char).to_digit(16).expect("hex digit") as u8;
            out[index] = (high << 4) | low;
        }

        out
    }

    #[test]
    fn crc32_matches_the_standard_check_value() {
        // The canonical CRC-32/ISO-HDLC check vector.
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn crc32_is_empty_for_empty_input() {
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn node_num_is_the_crc_of_the_public_key() {
        let key = [0x42u8; 32];
        assert_eq!(node_num_from_public_key(&key), crc32(&key));
    }

    #[test]
    fn ack_proof_matches_an_independent_hmac_vector() {
        let key = [0x42u8; 32];
        let proof = ack_proof(&key, 1, 2, 3, b"abc");
        assert_eq!(&proof, &[0x8A, 0xAB, 0x67, 0xFA, 0xE1, 0xF2, 0x1D, 0xBC]);
        assert!(verify_ack_proof(&key, 1, 2, 3, b"abc", &proof));
        assert!(!verify_ack_proof(&key, 1, 2, 4, b"abc", &proof));
    }

    #[test]
    fn constant_time_eq_handles_equal_and_different_inputs() {
        assert!(constant_time_eq(b"same bytes", b"same bytes"));
        assert!(!constant_time_eq(b"same bytes", b"same bytex"));
        assert!(!constant_time_eq(b"short", b"longer"));
    }

    #[test]
    fn aes_ctr_matches_the_rfc3686_vectors_used_by_the_cpp_tests() {
        // These are the same two vectors as test_AES_CTR() in the oracle.
        let key_256: [u8; 32] =
            hex("776BEFF2851DB06F4C8A0542C8696F6C6A81AF1EEC96B4D37FC1D689E6C1C104");
        let nonce_256: [u8; 16] = hex("00000060DB5672C97AA8F0B200000001");
        let mut plain_256 = *b"Single block msg";
        aes_ctr_apply_in_place(&key_256, &nonce_256, &mut plain_256).unwrap();
        assert_eq!(plain_256, hex("145AD01DBF824EC7560863DC71E3E0C0"));

        let key_128: [u8; 16] = hex("AE6852F8121067CC4BF7A5765577F39E");
        let nonce_128: [u8; 16] = hex("00000030000000000000000000000001");
        let mut plain_128 = *b"Single block msg";
        aes_ctr_apply_in_place(&key_128, &nonce_128, &mut plain_128).unwrap();
        assert_eq!(plain_128, hex("E4095D4FB7A7B3792D6175A3261311B8"));
    }

    #[test]
    fn aead_channel_packets_match_cpp_encrypt_packet_ccm() {
        // Known answers from the C++ `aes_ccm_ae` (src/mesh/aes-ccm.cpp of
        // Nexus v2.8.202, built on the host with OpenSSL AES) with
        // `encryptPacketCCM`'s nonce and additional data, M = 12.
        fn hex(text: &str, out: &mut [u8; 64]) -> usize {
            let digits = text.as_bytes().iter().filter(|c| !c.is_ascii_whitespace());
            let mut len = 0;
            let mut high = None;
            for &digit in digits {
                let value = (digit as char).to_digit(16).unwrap() as u8;
                match high.take() {
                    None => high = Some(value),
                    Some(high) => {
                        out[len] = high << 4 | value;
                        len += 1;
                    }
                }
            }
            len
        }
        let plain: [u8; 40] = core::array::from_fn(|i| (i as u8).wrapping_mul(7));
        let k128: [u8; 16] = core::array::from_fn(|i| 0x10 + i as u8);
        let k256: [u8; 32] = core::array::from_fn(|i| 0xA0 + i as u8);
        let cases = [
            (
                ChannelKey::Aes128(k128).with_aead(true),
                0x5F00_1234,
                0xFFFF_FFFF,
                0x0A0B_0C0D,
                10,
                "d697d6c9091b18f25d3a57b0639d11aef9bbd25eaa28",
            ),
            (
                ChannelKey::Aes256(k256).with_aead(true),
                0x1234_5678,
                0x9ABC_DEF0,
                0xCAFE_BABE,
                40,
                "58caafa7001fb1c33637a2dcc18d8221026371d5851681f3199c90234cb0ccae\
                 45ad8654e6443b62a32a09e8cebc3214fd6c42e5",
            ),
        ];
        for (key, from, to, id, len, expected) in cases {
            let mut expected_bytes = [0u8; 64];
            let expected_len = hex(expected, &mut expected_bytes);
            let expected = &expected_bytes[..expected_len];
            let mut buf = [0u8; 64];
            buf[..len].copy_from_slice(&plain[..len]);
            let total = key.seal(from, to, id, len, &mut buf).unwrap();
            assert_eq!(&buf[..total], expected);
            // And back; a changed byte, sender or destination fails.
            let mut back = buf;
            assert_eq!(key.open(from, to, id, &mut back[..total]), Ok(len));
            assert_eq!(&back[..len], &plain[..len]);
            for tamper in [0, total - 1] {
                let mut bad = buf;
                bad[tamper] ^= 1;
                assert!(key.open(from, to, id, &mut bad[..total]).is_err());
            }
            let mut bad = buf;
            assert!(key.open(from, to ^ 1, id, &mut bad[..total]).is_err());
        }
        assert!(!ChannelKey::None.with_aead(true).is_aead());
    }

    #[test]
    fn channel_nonce_matches_the_cpp_layout() {
        let nonce = channel_nonce(0x1122_3344, 0x5566_7788);

        assert_eq!(
            nonce,
            [
                0x88, 0x77, 0x66, 0x55, // packet id, little-endian u64
                0x00, 0x00, 0x00, 0x00, 0x44, 0x33, 0x22, 0x11, // sender, little-endian u32
                0x00, 0x00, 0x00, 0x00, // block counter
            ]
        );
    }

    #[test]
    fn pki_nonce_matches_the_cpp_pkc_vector() {
        // From test_PKC(): fromNode 0x0929, packetNum 0x13b2d662,
        // extraNonce 0x2b796a03. The expected C++ nonce is
        // 62 d6 b2 13 03 6a 79 2b 29 09 00 00 00 ...
        let nonce = pki_nonce(0x0929, 0x13B2_D662, 0x2B79_6A03);

        assert_eq!(
            &nonce[..13],
            &[0x62, 0xD6, 0xB2, 0x13, 0x03, 0x6A, 0x79, 0x2B, 0x29, 0x09, 0x00, 0x00, 0x00]
        );
    }

    #[test]
    fn pki_keypair_derivation_matches_rfc7748() {
        // RFC 7748 section 6.1 Alice key pair.
        let private = hex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
        let public = hex("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a");

        let identity = PkiIdentity::from_private(private);
        assert_eq!(identity.public_key(), &public);
        assert_eq!(identity.node_num(), crc32(&public));
    }

    #[test]
    fn pki_shared_key_matches_the_cpp_dh_vector() {
        // From test_Curve25519() in the oracle. The C++ test checks the raw
        // X25519 output first and then SHA256 of it; pki_shared_key is the
        // hashed form used by PKI packets.
        let private = hex("10300724f3bea134eb1575245ef26ff9b8ccd59849cd98ce1a59002fe1d5986c");
        let public = hex("f7e13a1a067d2f4e1061bf9936fde5be6b0c2494a8f809cbac7f290ef719e91c");

        let shared = pki_shared_key(&private, &public).unwrap();
        assert_eq!(
            &shared[..8],
            &[0x24, 0xBE, 0xCD, 0x5D, 0xFE, 0xD9, 0xE9, 0x28]
        );
    }

    #[test]
    fn pki_decrypts_the_cpp_pkc_vector() {
        // Raw MeshPacket payload from test_PKC(): 10 plaintext bytes, 8-byte
        // MAC and the 4-byte extra nonce. Header fields: from 0x0929,
        // id 0x13b2d662, channel 0.
        let private = hex("a00330633e63522f8a4d81ec6d9d1e6617f6c8ffd3a4c698229537d44e522277");
        let peer = hex("db18fc50eea47f00251cb784819a3cf5fc361882597f589f0d7ff820e8064457");
        let payload = hex::<22>("40df24abfcc30a17a3d9046726099e796a1c036a792b");
        let mut plain = [0u8; 64];

        let len = pki_decrypt(&private, &peer, 0x0929, 0x13B2_D662, &payload, &mut plain)
            .expect("C++ PKC vector decrypts");
        assert_eq!(len, 10);
        assert_eq!(&plain[..len], &hex::<10>("08011204746573744800"));
    }

    #[test]
    fn pki_encrypt_reproduces_the_cpp_pkc_vector() {
        let private = hex("a00330633e63522f8a4d81ec6d9d1e6617f6c8ffd3a4c698229537d44e522277");
        let peer = hex("db18fc50eea47f00251cb784819a3cf5fc361882597f589f0d7ff820e8064457");
        let plain = hex::<10>("08011204746573744800");
        let expected = hex::<22>("40df24abfcc30a17a3d9046726099e796a1c036a792b");
        let mut payload = [0u8; 32];

        let len = pki_encrypt(
            &private,
            &peer,
            0x0929,
            0x13B2_D662,
            0x2B79_6A03,
            &plain,
            &mut payload,
        )
        .unwrap();
        assert_eq!(len, expected.len());
        assert_eq!(&payload[..len], &expected);
    }

    #[test]
    fn xeddsa_signs_and_verifies() {
        let identity = PkiIdentity::generate(|private| {
            private.copy_from_slice(&[
                0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE,
                0xFF, 0x00, 0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0xDE, 0xF0, 0x0F, 0x1E, 0x2D, 0x3C,
                0x4B, 0x5A, 0x69, 0x78,
            ]);
        });
        let message = b"meshtastic signed packet";
        let random = [0x42u8; 32];

        let signature = xeddsa_sign(identity.private_key(), message, random);
        assert!(xeddsa_verify(identity.public_key(), message, &signature));
        assert_eq!(
            signature,
            xeddsa_sign(identity.private_key(), message, random),
            "the same hedge must produce the same signature"
        );
        assert!(!xeddsa_verify(
            identity.public_key(),
            b"tampered",
            &signature
        ));

        let other = PkiIdentity::from_private([0x99; 32]);
        assert!(!xeddsa_verify(other.public_key(), message, &signature));
    }

    #[test]
    fn xeddsa_matches_the_cpp_signature_vector() {
        // Produced by the oracle Crypto library's XEdDSA::sign() with
        // private = [0x11; 32], message = "meshtastic signed packet" and the
        // first 32 signature bytes pre-filled with 0x42 as the hedge.
        let expected = hex::<64>(
            "c67ce89ee47d0e988faf211b8df2d7607f24b997d015777ac2973fd3d4c98a40eea23140c08c58401b45288b1a789bda7aafcaeb15f8d81841f35b9a868e0509",
        );
        let signature = xeddsa_sign(&[0x11; 32], b"meshtastic signed packet", [0x42; 32]);
        assert_eq!(signature, expected);

        let identity = PkiIdentity::from_private([0x11; 32]);
        assert!(xeddsa_verify(
            identity.public_key(),
            b"meshtastic signed packet",
            &signature
        ));
    }

    #[test]
    fn channel_key_encrypts_and_decrypts_with_an_independent_vector() {
        // AES-128-CTR with key 00..0f and the nonce produced by from
        // 0x11223344 / packet id 0x55667788. The expected bytes were produced
        // independently with OpenSSL's aes-128-ctr.
        let psk: [u8; 16] = core::array::from_fn(|index| index as u8);
        let key = ChannelKey::from_psk(&psk).unwrap();
        let mut payload = *b"hello meshtastic";
        let expected: [u8; 16] = hex("734723DFF1D5E961B8DA903D9FD47A36");

        key.encrypt_in_place(0x1122_3344, 0x5566_7788, &mut payload);
        assert_eq!(payload, expected);

        key.decrypt_in_place(0x1122_3344, 0x5566_7788, &mut payload);
        assert_eq!(&payload, b"hello meshtastic");
    }

    #[test]
    fn channel_key_rejects_an_invalid_psk_length() {
        assert!(matches!(
            ChannelKey::from_psk(&[0u8; 15]),
            Err(CryptoError::InvalidPskLength(15))
        ));
    }
}
