//! Repeater core: wire codecs, seen-packet dedup, LoRa airtime math and
//! a duty-cycle-budgeted TX queue. Protocol-agnostic; no hardware here.

pub mod airtime;
pub mod dedup;
pub mod queue;
pub mod wire;
