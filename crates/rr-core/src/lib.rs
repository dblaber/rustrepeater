//! Repeater core: seen-packet dedup, LoRa airtime math and a
//! duty-cycle-budgeted TX queue. Protocol-agnostic; no hardware here.
//! Protocol airframes live in rr-meshtastic / rr-meshcore.

pub mod airtime;
pub mod dedup;
pub mod queue;
