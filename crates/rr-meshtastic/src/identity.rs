//! A Meshtastic 2.x identity: a Curve25519 keypair, the node number it *is*,
//! and the XEdDSA signature firmware demands on identity traffic.
//!
//! This is not an optional extra. Two independent rules in firmware 2.8.3 make an
//! unsigned or invented identity unusable on a modern mesh:
//!
//! * `NodeDB::refusesUnsignedIdentity` (`NodeDB.cpp:4550`) will not accept an
//!   unsigned PKC key exchange, so a node that cannot sign can never hand a peer
//!   its public key; and
//! * `Router::verifyFirstContactNodeInfo` **drops the first NODEINFO from an
//!   unknown node outright** under `packet_signature_policy != COMPATIBLE` unless
//!   it carries a 64-byte signature that verifies against the key inside its own
//!   `User` payload. A node is only ever created from an accepted NodeInfo, so
//!   without that signature we are not merely unverified — we are invisible.
//!
//! The rule that makes the rest hang together is that **the node number comes
//! from the key, not from the operator**: `NodeDB.cpp:658` and `:4998` both do
//! `my_node_num = crc32Buffer(public_key, 32)` and the receiver re-checks it
//! before storing. An invented `!aabbccdd` is rejected on sight, which is why
//! [`Identity::node_num`] sits beside [`Identity::public_key`] here rather than
//! the daemon carrying a node id string of its own.
//!
//! XEdDSA (RFC 8410 §7.4, the `Crypto` library firmware vendors) is Curve25519
//! key material used to make an ordinary Ed25519 signature. One Montgomery key
//! has two Edwards keys — one per sign bit — and the protocol normalises to
//! **sign bit 0**: `XEdDSA::priv_curve_to_ed_keys` clamps, encodes `a·B`, and
//! negates `a` when that encoding carries a sign bit, while
//! `CryptoEngine::curve_to_ed_pub` clears the bit unconditionally on receipt. We
//! do the same, and [`tests::both_sign_bit_branches_sign_and_verify`] is what
//! proves it: omit the negation and signatures verify for exactly *half* of all
//! keys, which for a daemon that next transmits three hours from now is the
//! worst possible failure mode.
//!
//! Documented deviation: current firmware calls a seven-argument `XEdDSA::sign`
//! whose extra argument seeds an RNG `Z` hedge into the *signer's* nonce
//! (`r = H(prefix ‖ Z ‖ msg)`). `Z` is never transmitted and the verifier
//! re-derives `k` from `R ‖ A ‖ msg` regardless, so the deterministic
//! six-argument form implemented here — the one the vendored library and
//! MeshCore use — verifies at firmware identically. It is also the form whose
//! steps can be pinned in a test.

use std::path::PathBuf;

use curve25519_dalek::edwards::EdwardsPoint;
use curve25519_dalek::montgomery::MontgomeryPoint;
use curve25519_dalek::scalar::Scalar;
use curve25519_dalek::traits::IsIdentity;
use ed25519_dalek::{Signature as EdSignature, VerifyingKey};
use sha2::{Digest, Sha512};

/// `CryptoEngine::private_key`, pre-clamp.
pub const SECRET_LEN: usize = 32;
/// `User.public_key` — a Curve25519 key, **not** an Ed25519 one.
pub const PUBLIC_LEN: usize = 32;
/// `XEDDSA_SIGNATURE_SIZE` (`CryptoEngine.h`). A signature that is neither
/// absent nor exactly this long is treated as malformed and dropped.
pub const SIGNATURE_LEN: usize = 64;
/// `XEDDSA_SIGNED_HEADER_LEN = 1 + 8 * 4 + 1`: version, eight little-endian
/// words, flags. Fixed length on purpose — firmware's comment explains that a
/// conditional layout would let payload bytes be re-split into header fields,
/// which is a signature-preserving edit.
pub const SIGNED_HEADER_LEN: usize = 34;
/// `XEDDSA_SIGNING_VERSION`.
pub const SIGNING_VERSION: u8 = 0x01;
/// `XEDDSA_SIGNED_FLAG_WANT_RESPONSE`.
pub const FLAG_WANT_RESPONSE: u8 = 0x01;
/// `XEDDSA_SIGNED_FLAG_HAS_BITFIELD`.
pub const FLAG_HAS_BITFIELD: u8 = 0x02;
/// `meshtastic_PortNum_NODEINFO_APP`.
pub const PORTNUM_NODEINFO_APP: u32 = 4;

/// `meshtastic_PortNum_POSITION_APP = 3`
/// (`references/firmware/src/mesh/generated/meshtastic/portnums.pb.h:43`).
///
/// Defined beside the nodeinfo port because both are the port a signed
/// self-broadcast travels in, and one shared constant is what stops
/// [`crate::position`] and this signer disagreeing about which number a frame
/// carries.
pub const PORTNUM_POSITION_APP: u32 = 3;
/// `meshtastic_HardwareModel` we publish. UNSET is what firmware itself sends
/// when it has no board model to claim, and proto3 elides a zero enum, so a peer
/// simply shows the node as unknown hardware — honest for a CH341 on a PC, which
/// is not a board in their catalogue. (`VIRTUAL_NODE` exists, and claiming it
/// would be a claim about our hardware rather than about our software.)
pub const HW_MODEL_UNSET: u32 = 0;
/// `long_name` budget: the 24 bytes of UTF-8 the proto comment tells clients to
/// enforce (the C buffer is 40).
pub const LONG_NAME_MAX: usize = 24;
/// `short_name` budget: `char short_name[5]` minus the terminator.
pub const SHORT_NAME_MAX: usize = 4;

/// CRC-32 exactly as firmware's `crc32Buffer()` computes it: reflected, poly
/// `0xEDB88320`, init `0xFFFFFFFF`, final inversion — the zlib checksum.
///
/// The polynomial is not ours to pick: this is what turns a public key into a
/// node number, and every peer runs it too. Pinned to the standard check value
/// `crc32("123456789") == 0xCBF43926`.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// The envelope half of the signed bytes: everything
/// `CryptoEngine::buildSigningBuffer` writes ahead of the payload, so a signature
/// covers the routing it travelled with and not just the `User` bytes inside it.
///
/// `packet_id` is **not** a `Data` field — `Data` has no `id`. It is the radio
/// header's `id`, passed to `CryptoEngine::xeddsa_sign` as its own argument, and
/// it is what stops a captured signature being replayable as a new packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SigningMeta {
    /// `p->from`, little endian as always on this wire.
    pub from: u32,
    /// The radio header's packet id.
    pub packet_id: u32,
    /// `p->to`. Covered on purpose: without it a signed broadcast can be
    /// re-addressed as a direct message and still verify.
    pub to: u32,
    /// `p->decoded.portnum`.
    pub portnum: u32,
    /// `p->decoded.request_id`; 0 for a broadcast, the queried packet's id for a
    /// NodeInfo reply.
    pub request_id: u32,
    /// `p->decoded.reply_id`; 0 unless this is a reply, which a periodic
    /// nodeinfo broadcast is not.
    pub reply_id: u32,
    /// `p->decoded.emoji`; 0 for everything this daemon sends.
    pub emoji: u32,
    /// `p->decoded.want_response` — flag bit 0.
    pub want_response: bool,
    /// `Some(..)` when `Data.bitfield` is on the wire — flag bit 1. Firmware sets
    /// the field on every packet it originates (`Router.cpp` `perhapsEncode`), so
    /// `Some(0)` is the ordinary value for a broadcast, not an oddity.
    pub bitfield: Option<u32>,
}

impl SigningMeta {
    /// Flags: bit 0 `want_response`, bit 1 "`bitfield` is present". Presence, not
    /// the bitfield's own bit 1, decides bit 1 here.
    pub fn flags(&self) -> u8 {
        u8::from(self.want_response) * FLAG_WANT_RESPONSE
            + u8::from(self.bitfield.is_some()) * FLAG_HAS_BITFIELD
    }

    /// The exact bytes that get signed, in firmware's order, because the order
    /// *is* the format:
    /// `version ‖ from ‖ packetId ‖ to ‖ portnum ‖ request_id ‖ reply_id ‖
    ///  emoji ‖ bitfield ‖ flags ‖ payload`, all words little endian.
    pub fn signing_buffer(&self, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(SIGNED_HEADER_LEN + payload.len());
        out.push(SIGNING_VERSION);
        for word in [
            self.from,
            self.packet_id,
            self.to,
            self.portnum,
            self.request_id,
            self.reply_id,
            self.emoji,
            // An absent bitfield still writes four zero bytes: only the flags
            // byte says it was absent, so the header never changes length.
            self.bitfield.unwrap_or(0),
        ] {
            out.extend_from_slice(&word.to_le_bytes());
        }
        out.push(self.flags());
        out.extend_from_slice(payload);
        out
    }
}

/// A Curve25519 identity we can sign with, plus everything derived from it.
///
/// This struct holds the private key, because the caller has to be able to
/// *store it*: a new keypair every boot is a new node number every boot, and a
/// node whose identity resets is worse than a node that stays anonymous.
#[derive(Clone)]
pub struct Identity {
    /// The seed as the key file holds it — the raw curve secret, which is also
    /// what a node's `CryptoEngine::private_key` stores.
    secret: [u8; SECRET_LEN],
    /// The scalar bytes `XEdDSA::sign` is handed: the clamped secret, negated
    /// when the sign-bit-0 normalisation asks for it. `deriveKeys` hashes
    /// **these** bytes for the nonce prefix and unpacks them as `a`, so they are
    /// kept verbatim rather than reconstructed from the scalar: in the
    /// un-negated branch they are an unreduced 255-bit value, and hashing the
    /// reduced form instead would change every signature this daemon makes.
    ed_secret: [u8; SECRET_LEN],
    /// `a`: `ed_secret` as a scalar. `s = r + k·a` is done mod ℓ, so reducing the
    /// unreduced branch is sound.
    ed_scalar: Scalar,
    /// `A`: `ed_secret · B`, encoded with sign bit 0 — the key a verifier derives
    /// from [`Identity::public_key`] and checks our signature against. Never
    /// transmitted: a peer computes it.
    ed_public: [u8; PUBLIC_LEN],
    /// `CryptoEngine::public_key`: what `User.public_key` carries and what
    /// [`Identity::node_num`] is the CRC of.
    public: [u8; PUBLIC_LEN],
}

impl Identity {
    /// A fresh random identity. The caller must persist [`Identity::secret`]:
    /// a new keypair is a new node number, and a node whose identity resets
    /// every boot is worse than no nodeinfo at all.
    pub fn generate() -> Self {
        let mut secret = [0u8; SECRET_LEN];
        loop {
            rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut secret);
            let me = Self::from_secret(secret);
            // Firmware loops on exactly this ("Weak public key generated, try
            // again"): u = 0 and the small-order points give a key no peer can
            // use for PKI and a node number that hashes nothing meaningful.
            if !me.is_weak() {
                return me;
            }
        }
    }

    /// Adopt a stored secret. Clamping is idempotent, so a file written by
    /// firmware — which saves the clamped scalar — loads to the same node number
    /// it had on the node.
    pub fn from_secret(secret: [u8; SECRET_LEN]) -> Self {
        // The same three lines as `CryptoEngine::regeneratePublicKey` and
        // `XEdDSA::priv_curve_to_ed_keys`.
        let mut clamped = secret;
        clamped[0] &= 0xF8;
        clamped[31] &= 0x7F;
        clamped[31] |= 0x40;

        // The X25519 public key: the Montgomery ladder on base point u = 9.
        // `mul_base_clamped` clamps internally, so the raw seed is the right
        // input — X25519 is defined on the unreduced 256-bit scalar. Never pass
        // it the negated scalar below: that is a mod-ℓ representative, not a
        // Curve25519 key, and it would change the node number.
        let public = *MontgomeryPoint::mul_base_clamped(secret).as_bytes();

        let mut ed_secret = clamped;
        let mut point = EdwardsPoint::mul_base(&Scalar::from_bytes_mod_order(clamped));
        if point.compress().as_bytes()[31] & 0x80 != 0 {
            // Half of all keys land here. `ed_secret` becomes the canonical
            // reduced bytes of −a, which is what `sc_muladd(-1, ...)` gives
            // firmware, and negating the point flips the encoded sign bit.
            let negated = -Scalar::from_bytes_mod_order(clamped);
            ed_secret = *negated.as_bytes();
            point = EdwardsPoint::mul_base(&negated);
        }
        debug_assert_eq!(
            point.compress().as_bytes()[31] & 0x80,
            0,
            "A must carry no sign bit: curve_to_ed_pub clears it on the way in"
        );
        Self {
            secret,
            ed_secret,
            ed_scalar: Scalar::from_bytes_mod_order(ed_secret),
            ed_public: *point.compress().as_bytes(),
            public,
        }
    }

    /// u = 0, u = 1 and the small-order points: no usable shared secret, and the
    /// same rejection firmware applies to a key it has just generated.
    fn is_weak(&self) -> bool {
        match MontgomeryPoint(self.public).to_edwards(0) {
            None => true,
            Some(point) => point.is_small_order() || point.is_identity(),
        }
    }

    /// The seed to store. Loading these bytes back with [`Identity::from_secret`]
    /// reproduces the same node number, because clamping them again is a no-op.
    pub fn secret(&self) -> [u8; SECRET_LEN] {
        self.secret
    }

    /// The bytes for `User.public_key`, and the bytes the node number is the CRC
    /// of. Curve25519, not Ed25519: a peer that got an Edwards key here could not
    /// use it for PKI, which is the difference between a node that can be
    /// privately messaged and one that cannot.
    pub fn public_key(&self) -> [u8; PUBLIC_LEN] {
        self.public
    }

    /// The Ed25519 key `CryptoEngine::curve_to_ed_pub` derives from
    /// [`Identity::public_key`] and verifies against.
    pub fn ed_public_key(&self) -> [u8; PUBLIC_LEN] {
        self.ed_public
    }

    /// `my_node_num` = `crc32Buffer(public_key, 32)`. Not a choice:
    /// `Router::verifyFirstContactNodeInfo` drops a first-contact NodeInfo whose
    /// key does not hash to the sender's address.
    pub fn node_num(&self) -> u32 {
        crc32(&self.public)
    }

    /// The `!xxxxxxxx` string `User.id` carries — the id every app renders, and
    /// the one firmware coerces a received `User.id` to.
    pub fn node_id(&self) -> String {
        format!("!{:08x}", self.node_num())
    }

    /// Sign `payload` together with the routing metadata in `meta`.
    pub fn sign(&self, meta: &SigningMeta, payload: &[u8]) -> [u8; SIGNATURE_LEN] {
        self.sign_buffer(&meta.signing_buffer(payload))
    }

    /// XEdDSA over a buffer the caller has already assembled, following the
    /// vendored `XEdDSA::sign` step for step:
    ///
    /// ```text
    /// prefix = SHA512(ed_secret)[32..64]
    /// r      = reduce_q(SHA512(prefix ‖ M))
    /// R      = r·B
    /// k      = reduce_q(SHA512(R ‖ A ‖ M))
    /// s      = r + k·a          (mod ℓ)
    /// ```
    ///
    /// That prefix is the whole reason this is hand-written rather than
    /// `ed25519_dalek::SigningKey::sign`: dalek's key type is a *seed* it expands
    /// itself (`SHA512(seed)[..32]` as `a`), and an arbitrary Curve25519 scalar
    /// is not one. Handing dalek our scalar as a seed would sign under a
    /// different key entirely — one whose public key nobody has.
    pub fn sign_buffer(&self, msg: &[u8]) -> [u8; SIGNATURE_LEN] {
        // "Very important, we hash the private key to get a secret for the nonce
        // hash" — deriveKeys. The upper half is the prefix; the *bytes* are `a`.
        let hash = Sha512::digest(self.ed_secret);

        // Firmware: `hash.update(prefix,32); hash.update(msg); reduceQFromBuffer`
        // — one hash of the concatenation, then reduction of all 512 bits, which
        // is exactly what `from_bytes_mod_order_wide` does.
        let r = Scalar::from_bytes_mod_order_wide(
            &Sha512::new()
                .chain_update(&hash[32..])
                .chain_update(msg)
                .finalize()
                .into(),
        );
        let big_r = EdwardsPoint::mul_base(&r).compress();
        let k = Scalar::from_bytes_mod_order_wide(
            &Sha512::new()
                .chain_update(big_r.as_bytes())
                .chain_update(self.ed_public)
                .chain_update(msg)
                .finalize()
                .into(),
        );
        let s = r + k * self.ed_scalar;

        let mut sig = [0u8; SIGNATURE_LEN];
        sig[..32].copy_from_slice(big_r.as_bytes());
        sig[32..].copy_from_slice(s.as_bytes());
        sig
    }

    /// The receiver's question, asked the way `checkXeddsaReceivePolicy` asks it:
    /// map the Curve25519 key from the wire to Edwards with the sign bit cleared,
    /// then verify. Checked with `verify_strict`, which is *stricter* than
    /// firmware's `ed25519_try` (it also rejects non-canonical `s` and
    /// small-order `A`), so `true` here means shipped firmware accepts it too —
    /// the safe direction for a daemon that cannot see its own packets dropped.
    pub fn verify(
        public: &[u8; PUBLIC_LEN],
        meta: &SigningMeta,
        payload: &[u8],
        sig: &[u8; SIGNATURE_LEN],
    ) -> bool {
        verify_ed25519(public, &meta.signing_buffer(payload), sig)
    }
}

/// `CryptoEngine::curve_to_ed_pub`: `y = (u − 1) / (u + 1)` with the sign bit
/// forced to zero — `MontgomeryPoint::to_edwards(0)` in dalek's words. `None` for
/// a u that is not on the curve (it is on the twist); firmware does not check and
/// we call that unverifiable, which under STRICT means "dropped".
pub fn ed_public_from_curve(public: &[u8; PUBLIC_LEN]) -> Option<[u8; PUBLIC_LEN]> {
    let point = MontgomeryPoint(*public).to_edwards(0)?;
    Some(*point.compress().as_bytes())
}

/// Verify `sig` over `msg` against the Edwards key derived from a Curve25519
/// public key. Standalone so a caller holding only a captured frame's key — a
/// decode path, a test against a fixture — can ask the same question.
pub fn verify_ed25519(public: &[u8; PUBLIC_LEN], msg: &[u8], sig: &[u8; SIGNATURE_LEN]) -> bool {
    let Some(ed) = ed_public_from_curve(public) else {
        return false;
    };
    let Ok(key) = VerifyingKey::from_bytes(&ed) else {
        return false;
    };
    key.verify_strict(msg, &EdSignature::from_bytes(sig))
        .is_ok()
}

/// `meshtastic_Config_DeviceConfig_Role` numbers for our [`crate::role::Role`],
/// from `config.pb.h`: `CLIENT = 0`, `CLIENT_MUTE = 1`, `ROUTER = 2`,
/// `ROUTER_LATE = 11`.
///
/// The enum is not contiguous and the near-miss is a trap: `4` is `REPEATER`, a
/// different role with different firmware behaviour, and `ROUTER_LATE` sits past
/// `TAK_TRACKER`. These go in `User.role`, which is how a peer *renders* us; they
/// are not what selects our rebroadcast timing, which [`crate::role`] resolves
/// per slot.
pub fn role_number(role: crate::role::Role) -> u32 {
    use crate::role::Role;
    match role {
        Role::Client => 0,
        Role::ClientMute => 1,
        Role::Router => 2,
        Role::RouterLate => 11,
    }
}

/// What to say about ourselves in `User`.
#[derive(Debug, Clone, Copy)]
pub struct UserProfile<'a> {
    pub long_name: &'a str,
    pub short_name: &'a str,
    /// The `DeviceConfig.Role` number peers see — see [`role_number`]. A
    /// repeater that publishes `client` tells every app in range something false
    /// about why it repeats.
    pub role: u32,
    /// `meshtastic_HardwareModel`; [`HW_MODEL_UNSET`] for a host-side radio.
    pub hw_model: u32,
}

/// One identity broadcast: the encrypted-ready `Data` bytes plus the radio header
/// values the signature is bound to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Broadcast {
    /// The `meshtastic_Data` bytes: NODEINFO_APP, our `User` (key included), the
    /// bitfield, and the 64-byte signature.
    pub data: Vec<u8>,
    /// The header's `from` **and** the first signed word. Not a choice: it is
    /// [`Identity::node_num`].
    pub from: u32,
    /// The header's `id`, which is signed because a packet id is how a peer tells
    /// two broadcasts apart.
    pub packet_id: u32,
    /// The header's `to`.
    pub to: u32,
}

/// Encode `meshtastic_User`: our id, names, role and **public key**.
///
/// Field numbers are `mesh.proto`: id 1, long_name 2, short_name 3, macaddr 4
/// (deprecated), hw_model 5, is_licensed 6, role 7, public_key 8, and only the
/// fields firmware would set are encoded, in declaration order. Proto3 default
/// elision means `hw_model = UNSET` and `role = CLIENT` are absent on the wire;
/// `macaddr` is deprecated and `is_licensed` is false for an unlicensed ISM
/// device, so neither is sent.
///
/// `public_key` is appended by [`signed_nodeinfo`], because the same bytes are
/// what the node number hashes and what the signature verifies under: keeping
/// them in one place is what stops the payload carrying a key that does not match
/// the address.
pub fn user_payload(id: &str, profile: &UserProfile, public_key: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(id.len() + profile.long_name.len() + PUBLIC_LEN + 16);
    field_bytes(&mut out, 1, id.as_bytes());
    field_bytes(&mut out, 2, profile.long_name.as_bytes());
    field_bytes(&mut out, 3, profile.short_name.as_bytes());
    // field 4 macaddr: deprecated, not sent.
    field_varint(&mut out, 5, profile.hw_model);
    // field 6 is_licensed: false, not sent.
    field_varint(&mut out, 7, profile.role);
    field_bytes(&mut out, 8, public_key);
    out
}

/// Build the signed `Data` for one nodeinfo broadcast.
///
/// The signature covers the `User` payload *and* the envelope it travels in, so
/// this returns the envelope ([`Broadcast::from`], [`Broadcast::to`],
/// [`Broadcast::packet_id`]) alongside the bytes: the frame that goes out has to
/// carry those same values or the signature is void. A caller cannot
/// desynchronise them by construction.
///
/// `want_response` is false on firmware's periodic path (`sendOurNodeInfo` passes
/// `requestReplies`, which is only set when its generation counter moved — a
/// reboot-adjacent event this daemon has no equivalent of). `ok_to_mqtt` is a
/// decision rather than a side effect, because the bit is signed.
///
/// `Data.dest` and `Data.source` are deliberately absent: firmware leaves them
/// zero for a self-originated packet, and they are the two envelope fields the
/// signature does *not* cover, so there is nothing to gain from sending them.
pub fn signed_nodeinfo(
    me: &Identity,
    packet_id: u32,
    to: u32,
    profile: &UserProfile<'_>,
    want_response: bool,
    ok_to_mqtt: bool,
) -> Broadcast {
    let from = me.node_num();
    let user = user_payload(&me.node_id(), profile, &me.public_key());
    // `Router.h`: ok_to_mqtt bit 0, want_response bit 1.
    let bitfield = u32::from(ok_to_mqtt) | (u32::from(want_response) << 1);
    let meta = SigningMeta {
        from,
        packet_id,
        to,
        portnum: PORTNUM_NODEINFO_APP,
        request_id: 0,
        reply_id: 0,
        emoji: 0,
        want_response,
        // Present on everything this daemon originates, like firmware.
        bitfield: Some(bitfield),
    };
    let signature = me.sign(&meta, &user);

    let mut data = Vec::with_capacity(user.len() + SIGNATURE_LEN + 16);
    field_varint(&mut data, 1, PORTNUM_NODEINFO_APP);
    field_bytes(&mut data, 2, &user);
    if want_response {
        field_bool(&mut data, 3);
    }
    // `bitfield` is `proto3 optional` and `has_bitfield` is true, so an explicit
    // zero goes on the wire — and the signature's flags byte says it is there,
    // which is precisely what distinguishes that from omitting the field.
    field_varint_present(&mut data, 9, bitfield);
    field_bytes(&mut data, 10, &signature);

    Broadcast {
        data,
        from,
        packet_id,
        to,
    }
}

/// The `Data` for a **NodeInfo reply**, unicast to the node that asked
/// (`NodeInfoModule::allocReply` → framework `setReplyTo`,
/// `fw:src/mesh/MeshModule.cpp:264-283`).
///
/// Differs from [`signed_nodeinfo`] in exactly the fields `setReplyTo` sets:
/// `to` is the requester's `from` (not the broadcast id), and
/// `decoded.request_id` is the **request's** packet id, which is what lets the
/// requester match our answer to its own request. Firmware leaves `reply_id` at
/// 0 — `request_id` is the pairing key — and keeps `want_response` clear
/// because an answer asks nothing back.
///
/// The signature covers these envelope words (`mesh.proto` `SigningMeta`), so a
/// reply is signed under any policy that signs nodeinfo at all (`Router.cpp`,
/// the `setReplyTo` caller) — a unicast is PKI-excluded and carries the key
/// peers will use.
#[allow(clippy::too_many_arguments)]
pub fn signed_nodeinfo_reply(
    me: &Identity,
    packet_id: u32,
    to: u32,
    request_id: u32,
    profile: &UserProfile<'_>,
) -> Broadcast {
    let from = me.node_num();
    let user = user_payload(&me.node_id(), profile, &me.public_key());
    // `ok_to_mqtt` stays false, exactly as in the broadcast: a reply is not the
    // daemon's identity on the bus, and only the operator's own table decides
    // that (none does).
    let meta = SigningMeta {
        from,
        packet_id,
        to,
        portnum: PORTNUM_NODEINFO_APP,
        request_id,
        reply_id: 0,
        emoji: 0,
        want_response: false,
        bitfield: Some(0),
    };
    let signature = me.sign(&meta, &user);

    let mut data = Vec::with_capacity(user.len() + SIGNATURE_LEN + 20);
    field_varint(&mut data, 1, PORTNUM_NODEINFO_APP);
    field_bytes(&mut data, 2, &user);
    // `request_id` (field 6) is `proto3 optional` in `Data`, so a reply carries
    // it explicitly — a zero would be indistinguishable from an answer to a
    // packet id of 0.
    // `mesh.proto.Data.request_id` is `fixed32` (wire type 5). Writing it as a
    // varint leaves it unread by every conforming decoder, including ours.
    field_fixed32(&mut data, 6, request_id);
    field_varint_present(&mut data, 9, 0);
    field_bytes(&mut data, 10, &signature);

    Broadcast {
        data,
        from,
        packet_id,
        to,
    }
}

/// Build the signed `Data` for a **position** broadcast — the payload
/// `PositionModule::allocPositionPacket` returns, signed the way firmware signs
/// one.
///
/// Position is unlike nodeinfo in one way that matters:
/// `Router::perhapsEncode` signs position packets **even when unicast**
/// (`references/firmware/src/mesh/Router.cpp:1247-1253`), because a position is
/// PKI-excluded and a signature is its only authentication. So this always
/// attaches a signature, and the signature covers the position payload plus the
/// envelope words, exactly as [`signed_nodeinfo`] does — the reason a wrong
/// frame here is dropped by `checkXeddsaReceivePolicy` rather than decoded.
///
/// `payload` is the `mesh.proto.Position` bytes from
/// [`crate::position::encode_truncated`], not a `Data` envelope: this function
/// wraps it the way firmware wraps a port-specific payload into `Data`.
pub fn signed_position(
    me: &Identity,
    packet_id: u32,
    to: u32,
    payload: &[u8],
    want_response: bool,
    ok_to_mqtt: bool,
) -> Broadcast {
    let from = me.node_num();
    // `Router.h`: ok_to_mqtt bit 0, want_response bit 1 — the same pair
    // `signed_nodeinfo` uses, and the same meaning.
    let bitfield = u32::from(ok_to_mqtt) | (u32::from(want_response) << 1);
    let meta = SigningMeta {
        from,
        packet_id,
        to,
        portnum: crate::position::PORTNUM_POSITION_APP,
        request_id: 0,
        reply_id: 0,
        emoji: 0,
        want_response,
        bitfield: Some(bitfield),
    };
    let signature = me.sign(&meta, payload);

    let mut data = Vec::with_capacity(payload.len() + SIGNATURE_LEN + 16);
    field_varint(&mut data, 1, crate::position::PORTNUM_POSITION_APP);
    field_bytes(&mut data, 2, payload);
    if want_response {
        field_bool(&mut data, 3);
    }
    field_varint_present(&mut data, 9, bitfield);
    field_bytes(&mut data, 10, &signature);

    Broadcast {
        data,
        from,
        packet_id,
        to,
    }
}

/// A decoded `Data` message, read the way a receiver reads it.
///
/// The counterpart to [`signed_nodeinfo`], and it exists for the same reason the
/// signing half does: the signature lives in `Data.xeddsa_signature` (field 10),
/// *not* inside the portnum payload, so anything that wants to check a frame has
/// to know the envelope layout. A caller that instead subtracts an expected
/// `User` length from the buffer is one proto field away from verifying the wrong
/// bytes — and a wrong verification either rejects every real frame or accepts a
/// forged one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedData {
    /// `Data.portnum`.
    pub portnum: u32,
    /// `Data.payload`: the portnum-specific message, `User` for NODEINFO_APP.
    pub payload: Vec<u8>,
    /// `Data.want_response`.
    pub want_response: bool,
    /// `Data.request_id`: the packet id being answered, `0` unless this is a
    /// reply. Covered by the signature, so a receiver that drops it accepts a
    /// reply it cannot verify and rejects every real one.
    pub request_id: u32,
    /// `Data.reply_id`: 0 for a reply (`request_id` is the pairing key), set on
    /// a retransmission of one.
    pub reply_id: u32,
    /// `Data.bitfield`: `None` when the field is absent, which is a different
    /// signed buffer from an explicit zero (see [`SigningMeta::flags`]).
    pub bitfield: Option<u32>,
    /// `Data.xeddsa_signature`.
    pub signature: [u8; SIGNATURE_LEN],
}

impl SignedData {
    /// The signing buffer's metadata for this packet, as the receiver's
    /// `CryptoEngine::decryptSignature` builds it: the three words from the
    /// header plus what the decoded envelope itself says.
    pub fn meta(&self, from: u32, packet_id: u32, to: u32) -> SigningMeta {
        SigningMeta {
            from,
            packet_id,
            to,
            portnum: self.portnum,
            request_id: self.request_id,
            reply_id: self.reply_id,
            emoji: 0,
            want_response: self.want_response,
            bitfield: self.bitfield,
        }
    }

    /// Verify this packet's signature against `public` (the sender's Curve25519
    /// identity) under the envelope in the header.
    pub fn verify(&self, public: &[u8; PUBLIC_LEN], from: u32, packet_id: u32, to: u32) -> bool {
        Identity::verify(
            public,
            &self.meta(from, packet_id, to),
            &self.payload,
            &self.signature,
        )
    }
}

/// Decode the `meshtastic_Data` fields the signature depends on.
///
/// Returns `None` for a buffer that is not a plausible `Data` message, so a caller
/// can tell "no signature" from "this was never a Data packet" — the same
/// distinction [`crate::crypto::data_decode`] draws for the text path.
pub fn parse_data(buf: &[u8]) -> Option<SignedData> {
    let mut out = SignedData {
        portnum: 0,
        payload: Vec::new(),
        want_response: false,
        request_id: 0,
        reply_id: 0,
        bitfield: None,
        signature: [0u8; SIGNATURE_LEN],
    };
    let mut seen_sig = false;
    let mut i = 0;
    while i < buf.len() {
        let (key, used) = read_varint(buf, i)?;
        i += used;
        let field = key >> 3;
        match key & 7 {
            0 => {
                let (value, used) = read_varint(buf, i)?;
                i += used;
                match field {
                    1 => out.portnum = value as u32,
                    3 => out.want_response = value != 0,
                    // Fields 4 and 6 are the two ids a signed reply carries;
                    // `setReplyTo` writes the request's id into 6.
                    4 => out.reply_id = value as u32,
                    6 => out.request_id = value as u32,
                    9 => out.bitfield = Some(value as u32),
                    _ => {}
                }
            }
            2 => {
                let (len, used) = read_varint(buf, i)?;
                i += used;
                let end = i.checked_add(len as usize)?;
                let chunk = buf.get(i..end)?;
                match field {
                    2 => out.payload = chunk.to_vec(),
                    // `CryptoEngine::decryptSignature` copies `p->xn_sa_signature`,
                    // which is exactly 64 bytes; anything else is not a signature.
                    10 if chunk.len() == SIGNATURE_LEN => {
                        out.signature.copy_from_slice(chunk);
                        seen_sig = true;
                    }
                    _ => {}
                }
                i = end;
            }
            // Wire type 5: fixed32. `Data.request_id`/`reply_id` live here, and a
            // reply whose ids were skipped decodes to zeros — a signature over
            // the real id then fails against the zeros we read back.
            5 => {
                let v = u32::from_le_bytes(buf.get(i..i + 4)?.try_into().ok()?);
                i += 4;
                match field {
                    6 => out.request_id = v,
                    7 => out.reply_id = v,
                    _ => {}
                }
            }
            1 => i += 8,
            _ => return None,
        }
    }
    // A missing `portnum` is proto3 for 0 (VALID), which is a legal portnum value,
    // so it is not a parse failure; the signature is what this function requires.
    seen_sig.then_some(out)
}

/// Read a protobuf varint at `at`; returns `(value, bytes consumed)`.
fn read_varint(buf: &[u8], at: usize) -> Option<(u64, usize)> {
    let mut value: u64 = 0;
    let mut shift = 0u32;
    let mut used = 0usize;
    loop {
        let byte = *buf.get(at + used)?;
        value |= u64::from(byte & 0x7f) << shift;
        used += 1;
        if byte & 0x80 == 0 {
            return Some((value, used));
        }
        shift += 7;
        if shift >= 64 {
            return None;
        }
    }
}

/// Truncate to a byte budget without splitting a UTF-8 sequence.
///
/// Splitting a multi-byte character mid-sequence would put invalid UTF-8 on the
/// wire and on a peer's OLED, so the cut backs off to the previous character
/// boundary. See [`LONG_NAME_MAX`] and [`SHORT_NAME_MAX`].
pub fn truncate_utf8(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_string()
}

/// Protobuf: a varint field, skipped when zero — what nanopb does with a proto3
/// field that has no `has_` flag, and why `hw_model = UNSET` costs nothing.
fn field_varint(out: &mut Vec<u8>, number: u32, value: u32) {
    if value != 0 {
        field_varint_present(out, number, value);
    }
}

/// Protobuf: a varint field that is **present**, even at zero.
fn field_varint_present(out: &mut Vec<u8>, number: u32, value: u32) {
    // Tag = field number << 3 | wire type; every one of these is wire type 0
    // (varint), spelled out in the shift below rather than as `| 0`.
    out.extend(varint(u64::from(number << 3)));
    out.extend(varint(u64::from(value)));
}

/// Protobuf: a **fixed32** field (wire type 5), written even at zero.
///
/// `Data.request_id` / `Data.reply_id` are `fixed32` in `mesh.proto`, not
/// varint: a reply that spelled one as a varint would leave the field the peer
/// matches on unread, which is exactly how a correct answer stays unanswered.
fn field_fixed32(out: &mut Vec<u8>, number: u32, value: u32) {
    out.extend(varint(u64::from((number << 3) | 5)));
    out.extend_from_slice(&value.to_le_bytes());
}

/// Protobuf: a `true` bool. A false one is absent, which is proto3 for these.
fn field_bool(out: &mut Vec<u8>, number: u32) {
    // Tag = field number << 3 | wire type; every one of these is wire type 0
    // (varint), spelled out in the shift below rather than as `| 0`.
    out.extend(varint(u64::from(number << 3)));
    out.push(1);
}

/// Protobuf: a length-delimited field, skipped when empty — nanopb only encodes
/// fields that are `has_`, and an empty string is not one.
fn field_bytes(out: &mut Vec<u8>, number: u32, value: &[u8]) {
    if value.is_empty() {
        return;
    }
    out.extend(varint(u64::from((number << 3) | 2)));
    out.extend(varint(value.len() as u64));
    out.extend_from_slice(value);
}

pub(crate) fn varint(mut value: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(5);
    loop {
        let byte = u8::try_from(value & 0x7f).unwrap_or(0);
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return out;
        }
        out.push(byte | 0x80);
    }
}

/// Read a stored secret: one non-comment line, hex or base64.
///
/// Hex first, for the reason MeshCore's seed reader gives: 64 hex characters are
/// also a legal base64 alphabet, so base64-first would decode a hex file to 48
/// bytes and reject it for the wrong length.
pub fn parse_secret_text(text: &str) -> Option<[u8; SECRET_LEN]> {
    use base64::Engine as _;
    let line = text
        .lines()
        .map(str::trim)
        .rev()
        .find(|l| !l.is_empty() && !l.starts_with('#'))?;
    let bytes = if line.len() == SECRET_LEN * 2 && line.bytes().all(|b| b.is_ascii_hexdigit()) {
        (0..line.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&line[i..i + 2], 16).ok())
            .collect::<Option<Vec<u8>>>()?
    } else {
        base64::engine::general_purpose::STANDARD
            .decode(line)
            .ok()?
    };
    bytes.try_into().ok()
}

/// The key file we create when `[nodeinfo] key` does not exist yet.
///
/// The wording is deliberate. This file *is* the node: the number peers store is
/// the CRC of the public key inside it, so losing it is not cosmetic — it is a
/// different node, and every peer keeps the NodeInfo the old key signed.
pub fn format_secret_file(secret: &[u8; SECRET_LEN], node_id: &str) -> String {
    use base64::Engine as _;
    format!(
        "# rustrepeater Meshtastic identity — this file IS a private key.\n\
         # node_id={node_id}\n\
         # The node number is crc32 of the public key, so losing this file means a new\n\
         # node id: peers keep the NodeInfo the old key signed. Written 0600; do not commit.\n\
         {}\n",
        base64::engine::general_purpose::STANDARD.encode(secret)
    )
}

/// Where a Meshtastic identity belongs when nobody names a path: the per-user
/// config directory, never the working directory. MeshCore's key once landed
/// beside the source tree because its default was relative; this does not.
pub fn default_key_path() -> Option<PathBuf> {
    let base = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(|h| PathBuf::from(h).join(".config"))?,
    };
    Some(base.join("rustrepeater").join("mt-identity.key"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta() -> SigningMeta {
        SigningMeta {
            from: 0xF00D_1A2B,
            packet_id: 0xDEAD_BEEF,
            to: 0xFFFF_FFFF,
            portnum: PORTNUM_NODEINFO_APP,
            request_id: 0,
            reply_id: 0,
            emoji: 0,
            want_response: false,
            bitfield: Some(0),
        }
    }

    fn profile<'a>(long: &'a str, short: &'a str, role: u32) -> UserProfile<'a> {
        UserProfile {
            long_name: long,
            short_name: short,
            role,
            hw_model: HW_MODEL_UNSET,
        }
    }

    #[test]
    fn crc32_is_the_zlib_crc_firmware_calls() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"a"), 0xE8B7_BE43);
    }

    #[test]
    fn the_node_number_is_the_crc_of_the_public_key() {
        let me = Identity::from_secret([0x11; SECRET_LEN]);
        assert_eq!(me.node_num(), crc32(&me.public_key()));
        assert_eq!(me.node_id(), format!("!{:08x}", me.node_num()));
        assert_eq!(me.node_id().len(), 9);
    }

    /// The birational map, checked against the *receiver's* derivation: the
    /// Edwards point we sign under has to be the one a peer computes from the
    /// X25519 key we publish. If these disagree, the node number and the
    /// signature describe different keys and every peer drops us — and each half
    /// passes alone, so nothing in our own logs would explain it.
    #[test]
    fn the_montgomery_and_edwards_views_of_one_key_agree() {
        for seed in 0..64u8 {
            let me = Identity::from_secret([seed; SECRET_LEN]);
            let derived = ed_public_from_curve(&me.public_key()).expect("u is on the curve");
            assert_eq!(
                derived,
                me.ed_public_key(),
                "seed {seed}: the verifier's A is not our A"
            );
            assert_eq!(
                me.ed_public_key()[31] & 0x80,
                0,
                "seed {seed}: A carries a sign bit; curve_to_ed_pub clears it"
            );
        }
    }

    /// The negation test. A missing negate verifies for exactly the keys whose
    /// natural encoding has no sign bit, so a suite of one or two keys would pass
    /// and the daemon would fail for a minority of fresh identities. This asserts
    /// both branches happened *and* that both verify.
    #[test]
    fn both_sign_bit_branches_sign_and_verify() {
        let (mut negated, mut plain) = (0u32, 0u32);
        for seed in 0..96u32 {
            let secret = [seed as u8 ^ 0x5A, (seed * 7) as u8, 0x11, 0x93];
            let secret = {
                let mut s = [0u8; SECRET_LEN];
                for (i, b) in s.iter_mut().enumerate() {
                    *b = secret[i % 4]
                        .wrapping_add(seed as u8)
                        .wrapping_mul(3 + i as u8);
                }
                s
            };
            let me = Identity::from_secret(secret);

            let mut clamped = secret;
            clamped[0] &= 0xF8;
            clamped[31] &= 0x7F;
            clamped[31] |= 0x40;
            let needed = EdwardsPoint::mul_base(&Scalar::from_bytes_mod_order(clamped))
                .compress()
                .as_bytes()[31]
                & 0x80
                != 0;
            if needed {
                negated += 1;
            } else {
                plain += 1;
            }

            let payload = b"nodeinfo payload";
            let sig = me.sign(&meta(), payload);
            assert!(
                Identity::verify(&me.public_key(), &meta(), payload, &sig),
                "seed {seed} (negated={needed}) must verify the way the receiver verifies"
            );
            // The key file's round trip: storing the seed and reloading keeps the
            // node number and the signing key.
            let reloaded = Identity::from_secret(me.secret());
            assert_eq!(reloaded.node_num(), me.node_num(), "seed {seed}");
            assert_eq!(reloaded.ed_public_key(), me.ed_public_key(), "seed {seed}");
        }
        assert!(
            negated > 8,
            "only {negated} negated keys — a suite that \
                              silently skipped the negate would not have noticed"
        );
        assert!(plain > 8, "only {plain} un-negated keys");
    }

    #[test]
    fn the_signed_buffer_is_firmwares_fixed_thirty_four_byte_prelude() {
        let m = SigningMeta {
            from: 0x1122_3344,
            packet_id: 0x5566_7788,
            to: 0xFFFF_FFFF,
            portnum: PORTNUM_NODEINFO_APP,
            request_id: 9,
            reply_id: 0,
            emoji: 0,
            want_response: true,
            bitfield: None,
        };
        assert_eq!(m.flags(), FLAG_WANT_RESPONSE);
        let buf = m.signing_buffer(b"AB");
        assert_eq!(buf.len(), SIGNED_HEADER_LEN + 2);
        assert_eq!(
            buf,
            [
                &[SIGNING_VERSION][..],
                0x1122_3344u32.to_le_bytes().as_slice(),
                0x5566_7788u32.to_le_bytes().as_slice(),
                0xFFFF_FFFFu32.to_le_bytes().as_slice(),
                PORTNUM_NODEINFO_APP.to_le_bytes().as_slice(),
                9u32.to_le_bytes().as_slice(),
                0u32.to_le_bytes().as_slice(),
                0u32.to_le_bytes().as_slice(),
                // Absent bitfield still writes four zero bytes: the header is
                // fixed length, so payload bytes cannot be re-split as header.
                0u32.to_le_bytes().as_slice(),
                &[FLAG_WANT_RESPONSE][..],
                b"AB".as_slice(),
            ]
            .concat()
        );

        // Present-but-zero: same length, different flags — which is the point.
        let present = SigningMeta {
            bitfield: Some(0),
            ..m
        };
        assert_eq!(present.flags(), FLAG_WANT_RESPONSE | FLAG_HAS_BITFIELD);
        let with = present.signing_buffer(b"AB");
        assert_eq!(with.len(), buf.len());
        // The bitfield word is the last four bytes of the prelude, at 29..33;
        // the flags byte follows at 33. Absent and present-zero differ only in
        // the flags byte, which is exactly what makes them different messages.
        assert_eq!(&with[..29], &buf[..29]);
        assert_eq!(&with[29..33], &[0, 0, 0, 0]);
        assert_eq!(buf[33], FLAG_WANT_RESPONSE);
        assert_eq!(with[33], FLAG_WANT_RESPONSE | FLAG_HAS_BITFIELD);

        // And they are different signatures over different buffers: stripping the
        // field is not the same as sending it empty.
        let me = Identity::from_secret([7; SECRET_LEN]);
        let sig = me.sign(&present, b"AB");
        assert!(Identity::verify(&me.public_key(), &present, b"AB", &sig));
        assert!(!Identity::verify(&me.public_key(), &m, b"AB", &sig));
    }

    #[test]
    fn a_signature_is_bound_to_every_field_it_covers() {
        let me = Identity::from_secret([0x42; SECRET_LEN]);
        let payload = b"payload";
        let sig = me.sign(&meta(), payload);
        assert!(Identity::verify(&me.public_key(), &meta(), payload, &sig));

        for (what, m) in [
            ("from", SigningMeta { from: 1, ..meta() }),
            (
                "packet_id",
                SigningMeta {
                    packet_id: 1,
                    ..meta()
                },
            ),
            ("to", SigningMeta { to: 1, ..meta() }),
            (
                "portnum",
                SigningMeta {
                    portnum: 1,
                    ..meta()
                },
            ),
            (
                "request_id",
                SigningMeta {
                    request_id: 1,
                    ..meta()
                },
            ),
            (
                "reply_id",
                SigningMeta {
                    reply_id: 1,
                    ..meta()
                },
            ),
            ("emoji", SigningMeta { emoji: 1, ..meta() }),
            (
                "want_response",
                SigningMeta {
                    want_response: true,
                    ..meta()
                },
            ),
            (
                "bitfield",
                SigningMeta {
                    bitfield: Some(1),
                    ..meta()
                },
            ),
            (
                "bitfield absent",
                SigningMeta {
                    bitfield: None,
                    ..meta()
                },
            ),
        ] {
            assert!(
                !Identity::verify(&me.public_key(), &m, payload, &sig),
                "a changed {what} must not verify"
            );
        }

        assert!(!Identity::verify(
            &me.public_key(),
            &meta(),
            b"payloaD",
            &sig
        ));
        assert!(!Identity::verify(
            &me.public_key(),
            &meta(),
            b"payloa",
            &sig
        ));
        let mut tampered = sig;
        tampered[7] ^= 1;
        assert!(!Identity::verify(
            &me.public_key(),
            &meta(),
            payload,
            &tampered
        ));
        // A different key, same everything else.
        let other = Identity::from_secret([0x43; SECRET_LEN]);
        assert!(!Identity::verify(
            &other.public_key(),
            &meta(),
            payload,
            &sig
        ));
    }

    #[test]
    fn an_independent_ed25519_verifier_agrees_with_our_signer() {
        // `ed25519_dalek::VerifyingKey::verify_strict` on a key derived by
        // `ed_public_from_curve`: nothing of our signing path in the check.
        let me = Identity::generate();
        let sig = me.sign(&meta(), b"x");
        let ed = ed_public_from_curve(&me.public_key()).unwrap();
        let key = VerifyingKey::from_bytes(&ed).unwrap();
        assert!(key
            .verify_strict(&meta().signing_buffer(b"x"), &EdSignature::from_bytes(&sig))
            .is_ok());
    }

    #[test]
    fn role_numbers_are_the_firmware_enum_not_our_own_ordering() {
        use crate::role::Role;
        assert_eq!(role_number(Role::Client), 0);
        assert_eq!(role_number(Role::ClientMute), 1);
        assert_eq!(role_number(Role::Router), 2);
        // 4 is REPEATER; ROUTER_LATE is 11. Pinned because the enum is not
        // contiguous and a guessed 4 would publish a role we do not behave as.
        assert_eq!(role_number(Role::RouterLate), 11);
    }

    #[test]
    fn a_user_payload_is_the_protobuf_firmware_parses() {
        let me = Identity::from_secret([0x07; SECRET_LEN]);
        let user = user_payload(
            &me.node_id(),
            &profile("rustrepeater bench", "rb", 2),
            &me.public_key(),
        );
        // id 1, long_name 2, short_name 3, role 7, public_key 8. Field 5
        // (hw_model = UNSET) and field 6 are elided by proto3 defaults.
        let mut want = vec![0x0a, 0x09];
        want.extend_from_slice(me.node_id().as_bytes());
        want.extend_from_slice(&[0x12, b"rustrepeater bench".len() as u8]);
        want.extend_from_slice(b"rustrepeater bench");
        want.extend_from_slice(&[0x1a, 0x02]);
        want.extend_from_slice(b"rb");
        want.extend_from_slice(&[0x38, 0x02]);
        want.push(0x42);
        want.push(PUBLIC_LEN as u8);
        want.extend_from_slice(&me.public_key());
        assert_eq!(user, want);
    }

    #[test]
    fn a_signed_nodeinfo_carries_our_key_and_our_signature() {
        let me = Identity::generate();
        let b = signed_nodeinfo(
            &me,
            0x1234_5678,
            0xFFFF_FFFF,
            &profile("bench", "b", 2),
            false,
            false,
        );
        assert_eq!(b.from, me.node_num());
        assert_eq!(b.packet_id, 0x1234_5678);
        assert_eq!(b.to, 0xFFFF_FFFF);

        // Read the Data back the way a receiver does, then verify against the key
        // inside the User payload — that is the first-contact rule.
        let data = Fields::parse(&b.data);
        assert_eq!(data.varint(1), Some(u64::from(PORTNUM_NODEINFO_APP)));
        let user = data.bytes(2).expect("payload");
        let sig = data.bytes(10).expect("signature");
        assert_eq!(sig.len(), SIGNATURE_LEN);
        assert_eq!(
            data.varint(9),
            Some(0),
            "firmware always sends the bitfield; an explicit zero must be on the wire"
        );
        assert_eq!(data.varint(3), None, "want_response false is absent");
        assert_eq!(data.varint(4), None, "dest is not ours to send");
        assert_eq!(data.varint(5), None, "source is not ours to send");

        let user_fields = Fields::parse(&user);
        assert_eq!(
            user_fields.string(1).as_deref(),
            Some(me.node_id().as_str())
        );
        assert_eq!(user_fields.string(2).as_deref(), Some("bench"));
        assert_eq!(user_fields.string(3).as_deref(), Some("b"));
        assert_eq!(user_fields.varint(7), Some(2), "DeviceConfig ROUTER");
        assert_eq!(user_fields.varint(5), None, "hw_model UNSET is absent");
        let published = user_fields.bytes(8).expect("public_key");
        assert_eq!(published, me.public_key().to_vec());
        assert_eq!(
            crc32(&published),
            b.from,
            "the published key must hash to the published address"
        );

        let sig: [u8; SIGNATURE_LEN] = sig.try_into().unwrap();
        assert!(Identity::verify(
            &me.public_key(),
            &SigningMeta {
                from: b.from,
                packet_id: b.packet_id,
                to: b.to,
                portnum: PORTNUM_NODEINFO_APP,
                request_id: 0,
                reply_id: 0,
                emoji: 0,
                want_response: false,
                bitfield: Some(0),
            },
            &user,
            &sig
        ));
    }

    #[test]
    fn a_broadcast_repeats_the_key_it_was_signed_with_in_its_own_payload() {
        // A User whose key does not hash to the sender's address is the one thing
        // a receiver is certain to reject, so assert the two agree across several
        // identities rather than for one lucky key.
        for _ in 0..8 {
            let me = Identity::generate();
            let b = signed_nodeinfo(&me, 1, 0xFFFF_FFFF, &profile("n", "N", 0), false, true);
            let user = Fields::parse(&b.data).bytes(2).unwrap();
            let published = Fields::parse(&user).bytes(8).unwrap();
            assert_eq!(published, me.public_key().to_vec());
            assert_eq!(crc32(&published), b.from);
            assert_eq!(
                Fields::parse(&b.data).varint(9),
                Some(1u64),
                "ok_to_mqtt is bit 0"
            );
        }
    }

    #[test]
    fn want_response_and_mqtt_consent_are_signed_together_with_their_bits() {
        let me = Identity::generate();
        let b = signed_nodeinfo(&me, 5, 0xFFFF_FFFF, &profile("n", "N", 0), true, true);
        let data = Fields::parse(&b.data);
        assert_eq!(data.varint(3), Some(1), "want_response true is on the wire");
        assert_eq!(
            data.varint(9),
            Some(0b11),
            "bit 0 mqtt, bit 1 want_response"
        );
        let user = data.bytes(2).unwrap();
        let sig: [u8; SIGNATURE_LEN] = data.bytes(10).unwrap().try_into().unwrap();
        assert!(Identity::verify(
            &me.public_key(),
            &SigningMeta {
                from: me.node_num(),
                packet_id: 5,
                to: 0xFFFF_FFFF,
                portnum: PORTNUM_NODEINFO_APP,
                request_id: 0,
                reply_id: 0,
                emoji: 0,
                want_response: true,
                bitfield: Some(0b11),
            },
            &user,
            &sig
        ));
    }

    #[test]
    fn names_are_truncated_to_bytes_not_characters() {
        assert_eq!(
            truncate_utf8("rustrepeater bench", LONG_NAME_MAX),
            "rustrepeater bench"
        );
        // LONG_NAME_MAX is 24, so this only truncates against a shorter cap:
        // the cut is at 18 **bytes**, and the trailing `!` is what goes.
        assert_eq!(
            truncate_utf8("rustrepeater bench!", 18),
            "rustrepeater bench"
        );
        // 4 bytes each: three fit in 13, four would be 16.
        assert_eq!(truncate_utf8("😀😀😀😀", 13), "😀😀😀");
        assert_eq!(truncate_utf8("😀", 3), "");
        let foxes = "🦊".repeat(20);
        let cut = truncate_utf8(&foxes, LONG_NAME_MAX);
        assert_eq!(cut.len(), 24);
        assert!(cut.is_char_boundary(cut.len()));
        assert_eq!(truncate_utf8("", LONG_NAME_MAX), "");
        assert_eq!(truncate_utf8("AB", SHORT_NAME_MAX), "AB");
    }

    #[test]
    fn a_secret_file_round_trips_as_hex_or_base64() {
        let me = Identity::generate();
        let text = format_secret_file(&me.secret(), &me.node_id());
        assert!(text.starts_with('#'));
        assert_eq!(parse_secret_text(&text), Some(me.secret()));
        let hex: String = me.secret().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            parse_secret_text(&format!("# comment\n{hex}\n")),
            Some(me.secret()),
            "hex must win: 64 hex chars are also a legal base64 alphabet"
        );
        // The identity a file describes is stable across the round trip.
        assert_eq!(
            Identity::from_secret(parse_secret_text(&text).unwrap()).node_id(),
            me.node_id()
        );
        assert_eq!(parse_secret_text(""), None);
        assert_eq!(parse_secret_text("# only a comment\n"), None);
        assert_eq!(parse_secret_text("not a key\n"), None);
        assert_eq!(parse_secret_text("aabb\n"), None, "wrong length");
    }

    #[test]
    fn generate_never_hands_back_a_weak_public_key() {
        for _ in 0..16 {
            let me = Identity::generate();
            assert!(!me.is_weak());
            assert_ne!(me.node_num(), 0);
            assert_eq!(me.node_id().len(), 9);
            assert!(ed_public_from_curve(&me.public_key()).is_some());
        }
        // A degenerate key cannot verify, and verifying it must not panic.
        assert!(!Identity::verify(
            &[0u8; PUBLIC_LEN],
            &meta(),
            b"x",
            &[0u8; SIGNATURE_LEN]
        ));
    }

    /// The minimal reader this module needs: enough protobuf to read back what it
    /// wrote, so the encoders are graded by a parser that did not write them.
    struct Fields {
        entries: Vec<(u32, u8, Vec<u8>)>,
    }

    impl Fields {
        fn parse(mut buf: &[u8]) -> Self {
            let mut entries = Vec::new();
            while !buf.is_empty() {
                let (head, n) = read_varint(buf).expect("field header");
                buf = &buf[n..];
                let (number, wire) = (
                    u32::try_from(head >> 3).unwrap(),
                    u8::try_from(head & 7).unwrap(),
                );
                match wire {
                    0 => {
                        let (value, n) = read_varint(buf).expect("varint");
                        buf = &buf[n..];
                        entries.push((number, wire, value.to_le_bytes().to_vec()));
                    }
                    2 => {
                        let (len, n) = read_varint(buf).expect("length");
                        buf = &buf[n..];
                        let end = usize::try_from(len).unwrap();
                        assert!(end <= buf.len(), "a length runs past the buffer");
                        entries.push((number, wire, buf[..end].to_vec()));
                        buf = &buf[end..];
                    }
                    other => panic!("unexpected wire type {other}"),
                }
            }
            Self { entries }
        }

        fn varint(&self, number: u32) -> Option<u64> {
            self.entries
                .iter()
                .find(|(n, w, _)| *n == number && *w == 0)
                .map(|(_, _, v)| u64::from_le_bytes(v.clone().try_into().unwrap()))
        }

        fn bytes(&self, number: u32) -> Option<Vec<u8>> {
            self.entries
                .iter()
                .find(|(n, w, _)| *n == number && *w == 2)
                .map(|(_, _, v)| v.clone())
        }

        fn string(&self, number: u32) -> Option<String> {
            self.bytes(number).map(|b| String::from_utf8(b).unwrap())
        }
    }

    /// A sender and a receiver must agree on where the signature is. This is the
    /// round trip the daemon's self-check depends on: what we sign, a peer reads
    /// back out of the same bytes and verifies under the same header.
    #[test]
    fn a_signed_packet_reads_back_as_the_packet_that_was_signed() {
        let me = Identity::from_secret([0x42; SECRET_LEN]);
        let profile = profile("rustrepeater bench", "RPT", 2);
        let bc = signed_nodeinfo(&me, 0x1122_3344, 0xFFFF_FFFF, &profile, false, false);

        let data = parse_data(&bc.data).expect("the packet we build carries a signature");
        assert_eq!(data.portnum, PORTNUM_NODEINFO_APP);
        assert!(!data.want_response);
        assert_eq!(data.bitfield, Some(0), "an explicit zero is on the wire");
        let user = data.payload.clone();
        assert_eq!(
            user,
            user_payload(&me.node_id(), &profile, &me.public_key()),
            "the signed payload is the User message, not the envelope"
        );
        assert!(
            data.verify(&me.public_key(), bc.from, bc.packet_id, bc.to),
            "the packet must verify under the header it was built for"
        );

        // And the signature is bound to the envelope: change one word of the
        // header and the same bytes no longer verify.
        assert!(!data.verify(&me.public_key(), bc.from + 1, bc.packet_id, bc.to));
        assert!(!data.verify(&me.public_key(), bc.from, bc.packet_id + 1, bc.to));
        assert!(!data.verify(&me.public_key(), bc.from, bc.packet_id, 0x0A0B_0C0D));
        let other = Identity::from_secret([0x43; SECRET_LEN]);
        assert!(
            !data.verify(&other.public_key(), bc.from, bc.packet_id, bc.to),
            "a different identity must not verify our packet"
        );
    }

    #[test]
    fn want_response_and_bitfield_move_the_signature_and_the_decoder_notices() {
        let me = Identity::from_secret([0x77; SECRET_LEN]);
        let profile = profile("bench", "BEN", 0);
        // `Router.h`: `ok_to_mqtt` is bit 0, `want_response` bit 1 — both set here.
        let bc = signed_nodeinfo(&me, 5, 0xFFFF_FFFF, &profile, true, true);
        let data = parse_data(&bc.data).expect("signed");
        assert!(data.want_response, "field 3 is on the wire");
        assert_eq!(
            data.bitfield,
            Some(0b11),
            "want_response is bit 1 of bitfield"
        );
        assert!(data.verify(&me.public_key(), bc.from, bc.packet_id, bc.to));

        // Neither flag: `bitfield` is written as an explicit zero, and the
        // signature covers that word.
        let plain = signed_nodeinfo(&me, 6, 0xFFFF_FFFF, &profile, false, false);
        let data = parse_data(&plain.data).expect("signed");
        assert!(!data.want_response);
        assert_eq!(
            data.bitfield,
            Some(0),
            "a `proto3 optional` field set to zero is still present"
        );
        assert!(data.verify(&me.public_key(), plain.from, plain.packet_id, plain.to));
        assert!(
            !data.verify(&me.public_key(), plain.from, plain.packet_id + 1, plain.to),
            "the bitfield is inside the signature, so a re-encoded Data voids it"
        );
    }

    #[test]
    fn an_unsigned_packet_reports_no_signature_rather_than_garbage() {
        // What a plain text packet looks like: portnum + payload, no field 10.
        let mut buf = vec![0x08, 1, 0x12, 3, b'h', b'i', b'!'];
        assert!(parse_data(&buf).is_none());
        // A field 10 of the wrong length is not a signature either.
        buf = vec![0x08, 4, 0x12, 1, 0x00, 0x52, 3, 0xAA, 0xBB, 0xCC];
        assert!(parse_data(&buf).is_none());
    }

    fn read_varint(mut buf: &[u8]) -> Option<(u64, usize)> {
        let mut value = 0u64;
        for (i, &byte) in buf.iter().enumerate().take(10) {
            buf = &buf[1..];
            value |= u64::from(byte & 0x7f) << (7 * i);
            if byte & 0x80 == 0 {
                return Some((value, i + 1));
            }
        }
        None
    }
    /// The reply is verifiable by the node that asked, and only when the
    /// envelope matches: `request_id` is inside the signature, so a verifier
    /// that zeroes it rejects every real reply (the bug this test caught in our
    /// own `SignedData::meta`).
    #[test]
    fn a_nodeinfo_reply_verifies_over_its_requests_id() {
        let me = Identity::from_secret([0x11u8; SECRET_LEN]);
        let profile = UserProfile {
            long_name: "bench",
            short_name: "BCH",
            role: 0,
            hw_model: crate::identity::HW_MODEL_UNSET,
        };
        let requester = 0xDEAD_BEEFu32;
        let request_id = 0x0BAD_F00Du32;
        let bc = signed_nodeinfo_reply(&me, 4242, requester, request_id, &profile);

        let parised = parse_data(&bc.data).expect("a signed Data");
        assert_eq!(parised.portnum, PORTNUM_NODEINFO_APP);
        assert!(!parised.want_response, "an answer asks nothing back");
        assert_eq!(parised.request_id, request_id, "the answered packet's id");
        assert_eq!(bc.to, requester, "`setReplyTo`: to = requester's from");
        assert_eq!(bc.from, me.node_num());

        // The receiver builds the meta from the header + this Data, so this is
        // the exact verifier firmware runs.
        let meta = parised.meta(bc.from, bc.packet_id, bc.to);
        assert_eq!(meta.request_id, request_id, "the signature covers the id");
        assert!(Identity::verify(
            &me.public_key(),
            &meta,
            &parised.payload,
            &parised.signature
        ));
        // A verifier that dropped `request_id` — the zero it used to hardcode —
        // would reject it. That is the bug this test exists for.
        let mut wrong = meta;
        wrong.request_id = 0;
        assert!(
            !Identity::verify(
                &me.public_key(),
                &wrong,
                &parised.payload,
                &parised.signature
            ),
            "zeroing request_id must not verify: the id is signed"
        );
        // And the signature is over the requester's address, not a broadcast's.
        let mut rebroadcast = meta;
        rebroadcast.to = crate::BROADCAST;
        assert!(!Identity::verify(
            &me.public_key(),
            &rebroadcast,
            &parised.payload,
            &parised.signature
        ));
    }
}
