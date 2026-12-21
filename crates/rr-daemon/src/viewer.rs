//! What a heard frame **is**, in words — the interpretation the snoop packet
//! viewer shows.
//!
//! The operator's complaint that started this module: a dialog that prints
//! `portnum=1` and a protobuf field dump tells an operator nothing. `portnum`
//! is an enum and the payload's schema belongs to that enum, so the daemon —
//! which knows both — should say *"text message"* and show the text, and should
//! say *"port 67 (TELEMETRY_APP), 24 bytes, this daemon does not decode it"*
//! when it cannot. The three rules this file is written around:
//!
//! * **A name we did not earn is not printed.** Port and field names come from
//!   the firmware tables in [`rustmesh_meshtastic::ports`], cited there line by line;
//!   anything outside them is shown as the number it is.
//! * **An unreadable frame gets a reason, not a blank.** "Encrypted with the
//!   PSK of channel hash `0x08`, which no armed channel holds" is actionable;
//!   an empty content panel is not. The published default key gets said too —
//!   the daemon tried it, and that is a fact the row already carries.
//! * **Hex is last, and only hex.** The structure tree and the raw bytes stay
//!   available (a person debugging a frame needs them) but never stand in for
//!   the interpretation.
//!
//! The one-credential rule applies here in a milder form: this
//! view renders what the scan loop already decoded and put on the snoop ring.
//! It never decrypts, never re-reads the radio, and never invents a plaintext
//! for a frame that opened to nothing.

use crate::server::SnoopEntry;
use rustmesh_meshtastic::ports::{self, Decoded, Msg, Value as Pv};
use serde_json::{json, Value};

/// Interpret one snoop row.
///
/// `plain` is the bytes an armed channel opened the frame to — for a Meshtastic
/// frame that is `Data`, exactly what the engine stored when it decoded the
/// payload ([`rustmesh_meshtastic::ports::decode`]'s contract). `None` for a frame
/// that never opened, which is the case `reason` exists for.
pub fn view(e: &SnoopEntry, plain: Option<&[u8]>) -> Value {
    match e.protocol.as_str() {
        "meshtastic" => meshtastic(e, plain),
        "meshcore" => meshcore(e, plain),
        // A protocol this daemon does not name gets its row, not an invention.
        other => json!({
            "protocol": other,
            "summary": format!("a {other} packet, {} bytes", e.len),
            "caveats": ["this daemon does not interpret this protocol"],
        }),
    }
}

/// A Meshtastic frame: the addressing the header carries, and what the opened
/// `Data` says. The header is public air — hash, not key — so an encrypted
/// frame still gets its full addressing.
fn meshtastic(e: &SnoopEntry, plain: Option<&[u8]>) -> Value {
    let mut caveats: Vec<String> = Vec::new();
    let mut content: Option<Value> = None;
    let mut structure: Option<Value> = None;
    let mut reason: Option<String> = None;

    // --- the port's own interpretation, when we have an opened Data ---------
    let mut portnum: Option<u32> = None;
    if let Some(buf) = plain {
        match ports::read_message(buf) {
            None => {
                reason = Some(
                    "the channel key decrypted this packet, but the bytes are not a `Data` message \
                     (`mesh.proto:2325`) — shown as hex rather than forced into fields"
                        .to_string(),
                );
                caveats.push("decrypted, but not a parseable `Data` message".to_string());
            }
            Some(fields) => {
                portnum = ports::field(&fields, 1)
                    .and_then(|f| f.value.as_u64())
                    .map(|v| v as u32);
                structure = Some(data_tree(&fields));
                match portnum {
                    None => {
                        reason = Some(
                            "a `Data` with no `portnum` field: proto3 elides a zero, so this is \
                             `UNKNOWN_APP` (0) — a message the mesh does not understand"
                                .to_string(),
                        );
                    }
                    Some(n) => {
                        let payload = ports::field(&fields, 2).and_then(|f| f.value.bytes());
                        content = Some(match ports::decode(n, payload.unwrap_or(&[])) {
                            Decoded::Text { text, lossy } => {
                                if lossy {
                                    caveats.push(
                                        "the text was not valid UTF-8; it is shown with the \
                                         replacement characters firmware would show"
                                            .to_string(),
                                    );
                                }
                                json!({"kind": "text", "text": text})
                            }
                            Decoded::Position(p) => {
                                json!({"kind": "position", "position": position_json(&p)})
                            }
                            Decoded::User(u) => {
                                json!({"kind": "nodeinfo", "nodeinfo": user_json(&u)})
                            }
                            Decoded::Routing(r) => {
                                json!({"kind": "routing", "routing": routing_json(&r)})
                            }
                            Decoded::RouteDiscovery(rd) => {
                                json!({"kind": "route_discovery", "route_discovery": route_json(&rd)})
                            }
                            Decoded::Waypoint(w) => {
                                json!({"kind": "waypoint", "waypoint": waypoint_json(&w)})
                            }
                            Decoded::Undecoded => {
                                let p = ports::portnum(n);
                                reason = Some(format!(
                                    "port {} ({}) — {}; {} bytes, which this daemon does not decode",
                                    p.number,
                                    p.name,
                                    p.carries,
                                    payload.map_or(0, <[u8]>::len)
                                ));
                                json!({"kind": "undecoded", "bytes": payload.map_or(0, <[u8]>::len)})
                            }
                        });
                        // A name from a NODEINFO_APP packet (4) is a **claim**: the
                        // daemon does not verify the signature on it (fact 19).
                        if n == 4 {
                            caveats.push(
                                "a name in a NodeInfo packet is what that node calls itself — this \
                                 daemon does not verify it"
                                    .to_string(),
                            );
                        }
                    }
                }
            }
        }
    } else {
        reason = Some(why_not_readable(e));
    }

    // The request fields come from the same opened `Data` the port decoder read,
    // so one decode serves both the summary and the `request` block below.
    let req = plain.and_then(rustmesh_meshtastic::crypto::data_request);

    // --- the summary: one line that says what this frame is -----------------
    let port_name = portnum.map(ports::portnum);
    // Read in this order on purpose: what we *opened* beats what the header
    // claims, and the header beats nothing. A frame whose port we name but do
    // not parse says so with the port's own name — it does not get a summary
    // that reads like its content was understood.
    let kind = content.as_ref().and_then(|c| c["kind"].as_str());
    let what = match kind {
        Some("text") => "text message".to_string(),
        Some("position") => "position update".to_string(),
        Some("nodeinfo") => "NodeInfo (identity packet)".to_string(),
        Some("routing") => "routing reply".to_string(),
        Some("route_discovery") => "traceroute".to_string(),
        Some("waypoint") => "waypoint".to_string(),
        _ => match &port_name {
            Some(p) if content.is_none() && e.channel_hash.is_some() => {
                format!("encrypted {} packet", p.name.to_lowercase())
            }
            Some(p) => format!("{} packet", p.name.to_lowercase()),
            None => "radio frame".to_string(),
        },
    };
    let mut summary = format!("Meshtastic {what}");
    if let Some(f) = &e.from {
        summary.push_str(&format!(" from {f}"));
    }
    if let Some(t) = &e.to {
        // The engine writes both addresses as bare uppercase hex
        // (`format!("{:08X}", …)`), so the broadcast test is on that form.
        summary.push_str(&if t.eq_ignore_ascii_case("ffffffff") {
            " to the broadcast address".to_string()
        } else {
            format!(" to {t}")
        });
    }
    match (&e.channel, e.channel_hash) {
        (Some(name), Some(h)) => summary.push_str(&format!(" on {name} (hash {h:#04x})")),
        (None, Some(h)) => summary.push_str(&format!(" on channel hash {h:#04x}")),
        (Some(name), None) => summary.push_str(&format!(" on {name}")),
        (None, None) => summary.push_str(" on an unnamed channel"),
    }
    if let Some(hs) = e.hop_start {
        let relays = hs.saturating_sub(e.hops.unwrap_or(hs));
        summary.push_str(&format!(
            ", {} relay{} in",
            relays,
            if relays == 1 { "" } else { "s" }
        ));
    }
    if req.is_some_and(|d| d.want_response) {
        // The word the row was missing: this is not a report, it is a question.
        summary.push_str(" — the sender asked for a reply");
    }
    if e.dup {
        summary.push_str(" — a repeat hearing of a packet already seen");
    }

    let mut out = json!({"protocol": "meshtastic", "summary": summary, "caveats": caveats});
    if let Some(pn) = port_name {
        out["port"] = json!({
            "number": pn.number,
            "name": pn.name,
            "carries": pn.carries,
            "known": pn.known,
        });
    }
    // The addressing as fields too: the summary line is for reading, and a page
    // that labels a row needs the parts. `relays_in` is the pair the header
    // gives — `hop_start - hop_limit` is how far the frame has come, which
    // `hops` alone does not say (it counts down).
    if e.from.is_some() || e.to.is_some() || e.hops.is_some() {
        out["address"] = json!({
            "from": e.from,
            "to": e.to,
            "broadcast": e
                .to
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case("ffffffff")),
            "hop_limit": e.hops,
            "hop_start": e.hop_start,
            "relays_in": e.hop_start.map(|s| s.saturating_sub(e.hops.unwrap_or(s))),
        });
    }
    // --- is this frame asking for an answer? --------------------------------
    // The request's own fields live in the opened `Data`, not the header, so
    // this is only readable on a frame a key opened. Until now a
    // `want_response` NODEINFO_APP addressed to this node printed as an
    // ordinary packet, hiding the one thing the operator could act on: it is a
    // *request*, and this daemon relays it and does not answer (audit gaps
    // 24/26 — "no TX path for a frame the scan loop did not schedule"). Said
    // plainly rather than left as a field nobody reads.
    if let Some(d) = req {
        if d.want_response || d.request_id.is_some() || d.reply_id.is_some() {
            out["request"] = json!({
                "want_response": d.want_response,
                "request_id": d.request_id.map(|v| format!("{v:08X}")),
                "reply_id": d.reply_id.map(|v| format!("{v:08X}")),
                "in_message_dest": d.dest.map(|v| format!("{v:08X}")),
                "in_message_source": d.source.map(|v| format!("{v:08X}")),
                "bitfield": d.bitfield,
                "note": format!(
                    "a node's module answers these with `setReplyTo` (`to` = the \
                         requester, `request_id` = the request's id). This daemon relays packets but \
                         does not originate a new traceroute request.{}",
                    if d.bitfield.is_some_and(|b| b & 0x04 != 0) {
                        " The sender marked it automation (bit 2, self-reported)."
                    } else {
                        ""
                    }
                ),
            });
        }
    }
    if let Some(c) = content {
        out["content"] = c;
    }
    if let Some(r) = reason {
        out["reason"] = json!(r);
    }
    if let Some(s) = structure {
        out["structure"] = s;
    }
    out
}

/// Why a frame we could not open is what it is. Every branch says which key was
/// tried, because "encrypted" alone sends an operator hunting for a setting
/// they already changed.
fn why_not_readable(e: &SnoopEntry) -> String {
    match (e.channel_hash, e.channel.as_deref()) {
        (Some(h), Some(name)) => format!(
            "decrypted on {name} (hash {h:#04x}) but the plaintext was not kept for this row"
        ),
        (Some(h), None) if e.tried_default => format!(
            "encrypted with a PSK whose channel hash is {h:#04x}, which no active channel key holds — the published default key did not decrypt it either"
        ),
        (Some(h), None) => format!(
            "encrypted with a PSK whose channel hash is {h:#04x}, which no active channel key holds: configure a channel key for this hash to read the packet"
        ),
        (None, _) => "no radio header could be parsed, so the channel, the sender and the port \
                     are all unknown; the radio frame is shown as hex"
            .to_string(),
    }
}

/// The `Data` tree: every field that is on the wire, named where firmware names
/// it, and nested one level for the port's own message.
fn data_tree(fields: &[ports::Field]) -> Value {
    let portnum = fields
        .iter()
        .find(|f| f.number == 1)
        .and_then(|f| f.value.as_u64())
        .map(|v| v as u32);
    fields
        .iter()
        .map(|f| {
            let name = f.name(Msg::Data).map(|s| s.to_string());
            let mut row = json!({
                "number": f.number,
                "name": name,
                "wire": f.wire.as_str(),
                "value": value_json(&f.value),
            });
            // The port's payload is the one nested message worth expanding: it
            // is what the operator is actually looking at.
            if f.number == 2 {
                if let Some(msg) = portnum.and_then(ports::payload_message) {
                    if let Some(inner) = f.value.bytes().and_then(ports::read_message) {
                        row["message"] = json!(msg.as_str());
                        row["fields"] = json!(inner
                            .iter()
                            .map(|g| json!({
                                "number": g.number,
                                "name": g.name(msg).map(|s| s.to_string()),
                                "wire": g.wire.as_str(),
                                "value": value_json(&g.value),
                            }))
                            .collect::<Vec<_>>());
                    }
                }
            }
            row
        })
        .collect()
}

fn value_json(v: &Pv) -> Value {
    match v {
        // A varint is shown as the unsigned number the wire carries: whether it
        // was meant as signed is the schema's business, and where the schema is
        // known the typed decoders above have already applied it.
        Pv::Varint(n) | Pv::Fixed64(n) => json!(*n),
        Pv::Fixed32(n) => json!(*n),
        Pv::Bytes(b) => match std::str::from_utf8(b) {
            // Text where it is text: a viewer that shows `"test"` as
            // `74657374` is the thing this module exists to stop.
            Ok(s) if !s.is_empty() && s.chars().all(|c| !c.is_control() || c == '\n') => json!(s),
            _ => json!(crate::hex::encode(b)),
        },
    }
}

fn position_json(p: &ports::Position) -> Value {
    let mut out = serde_json::Map::new();
    if let (Some(lat), Some(lon)) = (p.latitude_i, p.longitude_i) {
        out.insert("lat".into(), json!(ports::degrees(lat)));
        out.insert("lon".into(), json!(ports::degrees(lon)));
    } else {
        out.insert("lat".into(), Value::Null);
        out.insert("lon".into(), Value::Null);
        out.insert(
            "note".into(),
            json!("the packet carried no latitude or longitude"),
        );
    }
    out.insert("altitude_m".into(), json!(p.altitude_m));
    out.insert("time".into(), json!(p.time));
    if let Some(b) = p.precision_bits {
        out.insert("precision_bits".into(), json!(b));
    }
    if let Some(s) = p.location_source {
        out.insert(
            "location_source".into(),
            json!(ports::enum_name(Msg::Position, 5, s as u64).unwrap_or("unknown")),
        );
    }
    Value::Object(out)
}

fn user_json(u: &ports::User) -> Value {
    json!({
        "id": u.id,
        "long_name": u.long_name,
        "short_name": u.short_name,
        "hw_model": u.hw_model.map(|m| json!({
            "raw": m,
            "name": ports::hw_model_name(m).unwrap_or("unknown to this build"),
        })),
        "role": u.role.map(|r| json!({
            "raw": r,
            "name": ports::enum_name(Msg::User, 7, r as u64).unwrap_or("unknown"),
        })),
        "has_public_key": u.has_public_key,
    })
}

fn routing_json(r: &ports::Routing) -> Value {
    // An empty Routing is a successful ack (proto3 elides a zero error_reason).
    match r.error_reason {
        Some(c) => json!({
            "kind": "error",
            "error_reason": {"raw": c, "name": ports::enum_name(Msg::Routing, 3, c as u64).unwrap_or("unknown")},
        }),
        None if r.route_request.is_some() || r.route_reply.is_some() => json!({
            "kind": "route",
            "route_request": r.route_request.as_ref().map(route_json),
            "route_reply": r.route_reply.as_ref().map(route_json),
        }),
        None => {
            json!({"kind": "ack", "note": "an empty Routing: the ack firmware sends on success"})
        }
    }
}

fn route_json(rd: &ports::RouteDiscovery) -> Value {
    json!({
        "route": rd.route.iter().map(|n| format!("!{n:08x}")).collect::<Vec<_>>(),
        // `null` at a position is firmware's "this hop's SNR was never
        // measured" sentinel (INT8_MIN), not a reading of 0 dB and not a hole
        // in our decode; the arrays stay index-aligned with `route` so a page
        // can pair them without re-deriving the padding.
        "snr_towards": rd.snr_towards,
        "route_back": rd.route_back.iter().map(|n| format!("!{n:08x}")).collect::<Vec<_>>(),
        "snr_back": rd.snr_back,
        "snr_note": "dB, as measured by each node that appended itself; null is firmware's INT8_MIN sentinel for a hop whose level was never measured",
    })
}

fn waypoint_json(w: &ports::Waypoint) -> Value {
    json!({
        "id": w.id,
        "lat": w.latitude_i.map(ports::degrees),
        "lon": w.longitude_i.map(ports::degrees),
        "name": w.name,
        "description": w.description,
    })
}

/// A MeshCore frame. Its payload is encrypted to a group secret we either hold
/// or do not, and its **flood path is public air** — the relay bytes in front of
/// a frame are how a MeshCore net is read at all (fact 20), so those are shown
/// even when nothing else can be.
fn meshcore(e: &SnoopEntry, plain: Option<&[u8]>) -> Value {
    let mut caveats: Vec<String> = Vec::new();
    // `kind` is one of three documented values, so the two kinds of MeshCore
    // text — a group broadcast and a direct unicast — are separated by the
    // frame's own type name, which the row carries as `packet`. Calling a
    // `TXT_MSG` a group text is exactly the confusion gap 12 is about.
    let kind = match (e.kind.as_str(), e.packet.as_deref()) {
        ("advert", _) => "advert (an identity announcement)",
        ("text", Some("TXT")) => "direct text (encrypted to one node)",
        ("text", _) => "group text",
        ("ack", _) => "ack",
        ("pulse", _) => "peer pulse",
        (other, _) => other,
    };
    let mut summary = format!("MeshCore {kind}");
    if let Some(n) = &e.name {
        // On a MeshCore advert, `from` is the node id the engine took from the
        // advertised **public key**, never from the flood path (fact 19) — so the
        // two belong together in the line that names the node.
        summary.push_str(&match e.from.as_deref() {
            Some(id) => format!(" announced as node {id}, claiming the name {n:?}"),
            None => format!(" announced as {n:?}"),
        });
    }
    if let Some(ch) = &e.channel {
        summary.push_str(&format!(" on {ch}"));
    }
    let path = path_entries(e.path.as_deref(), e.hops);
    // A TRACE is the one MeshCore frame whose header path is **not** a relay
    // list: every relay appends its quarter-dB SNR there instead of its hash
    // (`mc:src/Mesh.cpp:61` — "append SNR (Not hash!)"). Reading those bytes as
    // relays would name nodes that were never on the path, so the row is
    // rendered as levels and the note says so.
    let is_trace = e.packet.as_deref() == Some("TRACE");
    let path = if is_trace {
        path.into_iter()
            .filter_map(|p| u8::from_str_radix(p.trim_start_matches("0x"), 16).ok())
            .map(|b| format!("{:+.2} dB", b as i8 as f64 / 4.0))
            .collect()
    } else {
        path
    };
    if let Some(h) = e.hops {
        summary.push_str(&if is_trace {
            format!(
                ", {} level{} collected ({})",
                h,
                if h == 1 { "" } else { "s" },
                if path.is_empty() {
                    "none yet".to_string()
                } else {
                    path.join(" · ")
                }
            )
        } else {
            format!(
                ", {} relay{} in ({})",
                h,
                if h == 1 { "" } else { "s" },
                if path.is_empty() {
                    "no relay path".to_string()
                } else {
                    path.join(" → ")
                }
            )
        });
    }
    if e.dup {
        summary.push_str(" — a repeat hearing of a packet already seen");
    }
    // An advert's identity is a claim before it is anything else, and the caveat
    // belongs to the row whether or not the advert carried a name.
    if e.kind == "advert" {
        caveats.push(
            "an advert's node id and name are signed by whoever sent it; this daemon parses the \
             payload and does not verify the Ed25519 signature, so both are claims"
                .to_string(),
        );
    }
    // Gap 13: a framed type reads only so far. The caveat belongs beside the
    // advert's, before `caveats` moves into `out` — a push after that point
    // edits a vec the document no longer holds.
    if e.mc_framing.is_some() {
        caveats.push(
            "this is the packet's cleartext header, which Mesh::onRecvPacket reads before any \
             secret is used; the payload behind it still needs a key this daemon does not hold"
                .to_string(),
        );
    }
    let mut out = json!({"protocol": "meshcore", "summary": summary, "caveats": caveats});
    // MeshCore addressing is the flood path, and it is public air even when the
    // payload is not: `Mesh::routeRecvPacket` appends each relay's own hash, so
    // who repeated a frame is readable without any secret (fact 20).
    out["address"] = json!({
        "route": e.route,
        "hops": e.hops,
        "path": path,
        "from": e.from,
        "mc_dest_hash": e.mc_dest_hash.map(|h| format!("0x{h:02x}")),
        "mc_src_hash": e.mc_src_hash.map(|h| format!("0x{h:02x}")),
    });
    // A unicast's two addressing bytes are read off the wire, not resolved:
    // `Mesh::onRecvPacket` compares `dest_hash` with `self_id.isHashMatch` and
    // looks the sender up by `src_hash` in **its own** contacts
    // (`mc:src/Mesh.cpp:147,150`), and this daemon holds no contacts — it is a
    // passive listener with no pairing. So the honest statement is the byte and
    // what kind of thing it is, the same rule as `path_note` below.
    if e.mc_dest_hash.is_some() || e.mc_src_hash.is_some() {
        out["address"]["unicast_note"] = json!(
            "a MeshCore unicast carries dest_hash and src_hash in the clear, one byte each \
             (Mesh::onRecvPacket); each is a node's public-key prefix, so naming it needs that \
             node's identity, which this daemon does not hold"
        );
    }
    if !path.is_empty() {
        out["path"] = json!(path);
        out["path_note"] = json!(if is_trace {
            "a TRACE path holds one quarter-dB SNR per relay already crossed \
             (Mesh.cpp:61), not a node id — these are levels, and the hop list \
             the originator aimed sits at the end of the payload"
        } else {
            "a MeshCore flood-path byte is the relaying node's public-key prefix (fact \
                 29), so it resolves only against an identity the daemon has seen"
        });
    }
    // --- content: by what the frame *is*, not by whether a key opened it ----
    if e.kind == "advert" {
        // An advert is not encrypted and the engine deliberately leaves it
        // `decoded: false` (its identity is a claim, not a decryption), so this
        // branch is what stops an advert being reported as unreadable.
        out["content"] = json!({
            "kind": "advert",
            "node_id": e.from,
            "name": e.name,
            "note": "the node id is the leading bytes of the advertised public key (fact 19); \
                     the name is what that node calls itself",
        });
    } else if let Some(framing) = &e.mc_framing {
        // Gap 13: a payload this daemon *frames* but does not open. The framing
        // is what `Mesh::onRecvPacket` reads before any secret is touched, so it
        // is served as-is and the caveat says the rest stays sealed.
        out["content"] = json!({"kind": "meshcore_framing", "framing": framing});
    } else if let Some(text) = e.text.as_deref() {
        out["content"] = json!({"kind": "text", "text": text});
    } else if let Some(buf) = plain.filter(|_| e.decoded) {
        out["content"] = json!({"kind": "text", "text": String::from_utf8_lossy(buf)});
    } else if e.decoded {
        out["reason"] = json!(
            "the group text decrypted and its MAC checked, but this row kept no copy of the text"
        );
    } else if let Some(name) = e.channel.as_deref() {
        // The hash matched an armed row and the MAC check failed: a different
        // fact from "we have no secret for this", and the one the engine records
        // by setting `channel` without `decoded`.
        let hash = e
            .channel_hash
            .map(|h| format!(" (on-air hash {h:#04x})"))
            .unwrap_or_default();
        out["reason"] = json!(format!(
            "this is traffic on {name} (hash {hash}) — the hash matched an active channel key but the MAC check failed, so the text is not shown"
        ));
    } else if let Some(h) = e.channel_hash {
        out["reason"] = json!(format!(
            "encrypted to a group channel this daemon has no secret for (on-air hash \
             {h:#04x}){}",
            if e.tried_default {
                "; the published default key was tried and did not decrypt it either"
            } else {
                ""
            }
        ));
    } else {
        out["reason"] =
            json!("the packet could not be parsed far enough to read a channel or an identity");
    }
    // MeshCore payloads are not protobuf, so there is no field tree to print —
    // which is not the same as nothing to show. This is the frame's own layout,
    // stated as the row's fields rather than as a parse of retained bytes.
    let flood_path = if path.is_empty() {
        if is_trace {
            "none collected yet".to_string()
        } else {
            "empty (this node transmitted it)".to_string()
        }
    } else {
        path.join(" ")
    };
    let mut structure = vec![
        json!({"number": null, "name": "header", "wire": "u8",
               "value": format!("{} packet", e.kind)}),
        json!({"number": null, "name": "route", "wire": "u8", "value": e.route}),
        json!({"number": null,
               // The same array, two names: a TRACE's is a level list, every
               // other type's is a relay list (Mesh.cpp:61).
               "name": if is_trace { "snr_levels" } else { "flood_path" },
               "wire": "bytes", "value": flood_path, "hops": e.hops}),
        json!({"number": null, "name": "payload", "wire": "bytes", "value": format!("{} bytes transmitted", e.len)}),
    ];
    if e.kind == "advert" {
        structure.push(
            json!({"number": null, "name": "payload layout", "wire": "layout",
            "value": "pubkey(32) | timestamp(4 LE) | Ed25519 signature(64) | advert data(<=32)"}),
        );
    }
    out["structure"] = json!(structure);
    out["structure_note"] = json!(
        "MeshCore is not protobuf: this is the frame's own layout (fact 19), read off \
             what the scan loop recorded"
    );
    out
}

/// The flood path as the entries MeshCore appended. Shipped builds use a
/// one-byte hash, so that is the default; when the row's byte count and hop
/// count disagree the hop count wins, because `Frame::path_hops` is
/// `path.len() / hash_size` and that is the number the row carries.
fn path_entries(path: Option<&str>, hops: Option<u8>) -> Vec<String> {
    let Some(hex) = path else {
        return Vec::new();
    };
    let Some(bytes) = decode_hex(hex) else {
        // A path this cannot read is shown as the string it is, not dropped.
        return if hex.is_empty() {
            Vec::new()
        } else {
            vec![hex.to_string()]
        };
    };
    if bytes.is_empty() {
        return Vec::new();
    }
    let size = match hops {
        Some(h) if h > 0 && bytes.len() % h as usize == 0 => bytes.len() / h as usize,
        _ => 1,
    };
    bytes
        .chunks(size)
        .map(|c| format!("0x{}", crate::hex::encode(c)))
        .collect()
}

/// Hex in the form [`crate::hex::encode`] writes it (lowercase, no separators).
/// `None` for anything that is not whole bytes, so a caller says "unreadable"
/// rather than showing half a value.
fn decode_hex(s: &str) -> Option<Vec<u8>> {
    let nib = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    let b = s.as_bytes();
    if !b.len().is_multiple_of(2) {
        return None;
    }
    b.chunks(2)
        .map(|p| Some(nib(p[0])? << 4 | nib(p[1])?))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mt() -> SnoopEntry {
        let mut e = SnoopEntry::new("meshtastic", "longfast", 40);
        e.kind = "text".into();
        // The engine's own form for both addresses: `format!("{:08X}", …)`.
        e.from = Some("40893FB6".into());
        e.to = Some("FFFFFFFF".into());
        e.channel = Some("dmb".into());
        e.channel_hash = Some(0x78);
        e.hops = Some(5);
        e.hop_start = Some(7);
        e
    }

    /// A text payload: `Data{portnum: 1, payload: "hi"}` — the **opened `Data`
    /// message**, which is what [`SnoopEntry::decoded_data`] carries and what
    /// `view` reads `portnum` out of. Not [`SnoopEntry::decoded_payload`]: that
    /// one is just the inner `"hi"`, because that is what firmware uplinks.
    fn data_text(text: &str) -> Vec<u8> {
        let mut v = vec![0x08, 0x01, 0x12, text.len() as u8];
        v.extend_from_slice(text.as_bytes());
        v
    }

    /// A `Data` shaped like a **request**: `NODEINFO_APP` with
    /// `want_response` set and the `setReplyTo` fields filled in, built the way
    /// nanopb writes it — `portnum` 1 varint, `want_response` 3 varint,
    /// `dest`/`source`/`request_id` 4/5/6 as fixed32 (`mesh.pb.h:2621-2631`).
    fn data_request(portnum: u32, req_id: u32) -> Vec<u8> {
        let mut v = vec![0x08, portnum as u8, 0x18, 0x01];
        v.push(0x25);
        v.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        v.push(0x2d);
        v.extend_from_slice(&0x4089_3FB6u32.to_le_bytes());
        v.push(0x35);
        v.extend_from_slice(&req_id.to_le_bytes());
        v
    }

    #[test]
    fn a_frame_asking_for_an_answer_says_so_and_names_the_id_to_answer_with() {
        let mut e = mt();
        e.kind = "nodeinfo".into();
        let v = view(&e, Some(&data_request(4, 0x1234_ABCD)));
        assert_eq!(v["request"]["want_response"], true);
        // The id a reply must carry, in the same 8-hex form as the addresses.
        assert_eq!(v["request"]["request_id"], "1234ABCD");
        assert_eq!(v["request"]["in_message_source"], "40893FB6");
        assert!(
            v["summary"].as_str().unwrap().contains("asked for a reply"),
            "{}",
            v["summary"]
        );
        // The gap is stated, not hidden: relaying is not answering.
        assert!(v["request"]["note"]
            .as_str()
            .unwrap()
            .contains("does not originate a new traceroute request"));
    }

    #[test]
    fn a_frame_that_asks_for_nothing_gets_no_request_block() {
        // The absent case is the common one — proto3 never writes a false — and
        // an empty block on every text message would be noise read as a second
        // answer.
        let v = view(&mt(), Some(&data_text("ping")));
        assert!(
            v["request"].is_null(),
            "a plain text packet is not a request: {v}"
        );
        assert!(!v["summary"].as_str().unwrap().contains("asked for a reply"));
    }

    #[test]
    fn a_text_packet_is_named_as_a_text_packet() {
        let v = view(&mt(), Some(&data_text("ping")));
        assert_eq!(v["content"]["kind"], "text");
        assert_eq!(v["content"]["text"], "ping");
        assert_eq!(v["port"]["name"], "TEXT_MESSAGE_APP");
        assert!(v["summary"].as_str().unwrap().contains("text message"));
        assert!(v["summary"].as_str().unwrap().contains("from 40893FB6"));
        assert!(v["summary"]
            .as_str()
            .unwrap()
            .contains("to the broadcast address"));
        assert!(v["summary"].as_str().unwrap().contains("2 relays in"));
        assert_eq!(v["address"]["relays_in"], 2);
        assert_eq!(v["address"]["broadcast"], true);
        assert!(
            v["reason"].is_null(),
            "an opened frame has no refusal to explain"
        );
    }

    #[test]
    fn an_encrypted_frame_is_told_with_the_hash_and_which_keys_were_tried() {
        let mut e = mt();
        e.kind = "frame".into();
        e.decoded = false;
        e.channel = None;
        e.channel_hash = Some(0x08);
        e.tried_default = true;
        let v = view(&e, None);
        let r = v["reason"].as_str().unwrap();
        assert!(r.contains("0x08"), "{r}");
        assert!(r.contains("default key"), "{r}");
        assert!(
            v["content"].is_null(),
            "nothing was read, so nothing is shown"
        );
        assert_eq!(
            v["port"],
            Value::Null,
            "no port is known through the ciphertext"
        );
    }

    #[test]
    fn a_port_we_name_but_do_not_decode_names_itself_and_says_why() {
        // TELEMETRY_APP (67) carrying two varint fields: named, not parsed.
        let mut payload = vec![0x08, 0x2a];
        payload.extend_from_slice(&[0x15, 0x00, 0x00, 0x20, 0x41]);
        let mut buf = vec![0x08, 67, 0x12, payload.len() as u8];
        buf.extend_from_slice(&payload);
        let v = view(&mt(), Some(&buf));
        assert_eq!(v["port"]["name"], "TELEMETRY_APP");
        assert_eq!(v["content"]["kind"], "undecoded");
        let reason = v["reason"].as_str().unwrap();
        assert!(
            reason.contains("TELEMETRY_APP") && reason.contains("does not decode"),
            "{reason}"
        );
    }

    #[test]
    fn a_nodeinfo_name_is_marked_as_a_claim() {
        // `User{id: 1, long_name: 4}` inside `Data{portnum: NODEINFO_APP, payload: 2}`.
        let mut user = vec![0x0a, 0x09];
        user.extend_from_slice(b"!aabbccdd");
        user.extend_from_slice(&[0x12, 0x04, b't', b'e', b's', b't']);
        let mut buf = vec![0x08, 0x04, 0x12, user.len() as u8];
        buf.extend_from_slice(&user);
        let v = view(&mt(), Some(&buf));
        assert_eq!(v["content"]["kind"], "nodeinfo");
        assert_eq!(v["port"]["name"], "NODEINFO_APP");
        assert_eq!(v["content"]["nodeinfo"]["long_name"], "test");
        assert!(
            v["caveats"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c.as_str().unwrap().contains("does not verify")),
            "{v}"
        );
    }

    #[test]
    fn bytes_that_are_not_a_data_message_are_refused_not_invented() {
        let mut e = mt();
        e.decoded = true;
        let v = view(&e, Some(b"\xff\xff\xff\xff\xff\xff"));
        assert!(v["content"].is_null());
        assert!(v["reason"]
            .as_str()
            .unwrap()
            .contains("not a `Data` message"));
    }

    #[test]
    fn a_meshcore_advert_shows_its_path_and_that_the_name_is_unsigned_here() {
        let mut e = SnoopEntry::new("meshcore", "meshcore-us", 134);
        e.kind = "advert".into();
        e.name = Some("Corruptedstack Rep".into());
        e.path = Some("b4".into());
        e.hops = Some(1);
        let v = view(&e, None);
        assert!(v["summary"].as_str().unwrap().contains("advert"));
        assert!(v["summary"].as_str().unwrap().contains("0xb4"));
        assert_eq!(v["path"][0], "0xb4");
        assert!(v["path_note"]
            .as_str()
            .unwrap()
            .contains("public-key prefix"));
        assert!(
            v["caveats"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c.as_str().unwrap().contains("does not verify")),
            "{v}"
        );
    }

    #[test]
    fn an_unknown_protocol_is_still_answered_with_what_it_is() {
        let mut e = SnoopEntry::new("zigbee", "other", 12);
        e.kind = "frame".into();
        let v = view(&e, None);
        assert_eq!(v["protocol"], "zigbee");
        assert!(v["summary"].as_str().unwrap().contains("12 bytes"));
        assert!(v["caveats"][0]
            .as_str()
            .unwrap()
            .contains("does not interpret"));
    }

    /// The committed Meshtastic fixture (`examples/airframes.hexl`) is
    /// `gen-frames` output: a real 16-byte header and real AES-CTR ciphertext
    /// from the same codec the scan loop uses, which `replay` decrypts with
    /// `examples/config.replay.toml`. Grading the viewer on it means the bytes
    /// were not written by whoever wrote the test.
    #[test]
    fn a_fixture_frame_is_named_from_its_own_bytes() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/examples");
        let cfg = crate::config::load(std::path::Path::new(&format!("{dir}/config.replay.toml")))
            .expect("the replay fixture's config");
        let (name, psk) = match &cfg.channel {
            Some(c) => (
                c.name.clone(),
                c.psk().expect("the fixture channel has a psk"),
            ),
            None => panic!("config.replay.toml has no [channel]"),
        };
        let line = include_str!("../examples/airframes.hexl")
            .lines()
            .find_map(|l| l.trim().strip_prefix("mt "))
            .expect("the fixture has an mt frame")
            .to_string();
        let frame = decode_hex(&line).expect("a hex frame");
        let h = rustmesh_meshtastic::RadioHeader::decode(&frame).expect("a 16-byte header");
        let mut plain = frame[rustmesh_meshtastic::HEADER_LEN..].to_vec();
        rustmesh_meshtastic::crypto::aes_ctr(
            &psk,
            &rustmesh_meshtastic::crypto::nonce(h.from, h.id),
            &mut plain,
        );
        let (portnum, payload) =
            rustmesh_meshtastic::crypto::data_decode(&plain).expect("the fixture frame decrypts");

        // The row exactly as `handle_rx` fills it, from the header just read.
        let mut e = SnoopEntry::new("meshtastic", "longfast", frame.len());
        e.kind = "text".into();
        e.decoded = true;
        e.from = Some(format!("{:08X}", h.from));
        e.to = Some(format!("{:08X}", h.to));
        e.channel = Some(name);
        e.channel_hash = Some(h.channel_hash);
        e.hops = Some(h.hop_limit);
        e.hop_start = Some(h.hop_start);
        e.portnum = Some(portnum);

        let v = view(&e, Some(&plain));
        assert_eq!(v["port"]["number"], portnum);
        assert_eq!(v["port"]["name"], "TEXT_MESSAGE_APP");
        assert_eq!(v["content"]["kind"], "text");
        assert_eq!(
            v["content"]["text"],
            String::from_utf8_lossy(&payload).as_ref()
        );
        assert!(v["summary"].as_str().unwrap().contains("text message"));
        // The field tree stays beside the words, and the payload is shown as the
        // text it is rather than as hex.
        let tree = v["structure"].as_array().unwrap();
        let field2 = tree
            .iter()
            .find(|f| f["number"] == 2)
            .expect("Data.payload is on the wire");
        assert_eq!(field2["name"], "payload");
        assert_eq!(field2["value"], String::from_utf8_lossy(&payload).as_ref());
    }

    /// The live-capture fixture: a real repeater's advert, heard on air by
    /// `monitor`. The row is built the way `handle_mc` builds it — `Frame::parse`
    /// for the header fields, `relay::parse_advert` for the identity — so this
    /// grades the viewer against the same bytes the scan loop puts on the ring.
    #[test]
    fn a_captured_advert_is_read_as_the_identity_it_claims() {
        let line = include_str!("../examples/airframes-live.hexl")
            .lines()
            .find_map(|l| l.trim().strip_prefix("mc "))
            .expect("the fixture has an mc frame")
            .to_string();
        let frame = decode_hex(&line).expect("a hex frame");
        let f = rustmesh_meshcore::Frame::parse(&frame).expect("a real MeshCore frame");
        let adv = rustmesh_meshcore::relay::parse_advert(f.payload).expect("a real advert");
        let mut e = SnoopEntry::new("meshcore", "meshcore-us", frame.len());
        e.route = Some(if f.is_flood() { "flood" } else { "direct" }.into());
        e.hops = Some(f.path_hops() as u8);
        e.path = Some(crate::hex::encode(f.path));
        e.kind = "advert".into();
        e.from = Some(adv.node_id());
        e.name = adv.name.clone();

        let v = view(&e, None);
        assert_eq!(v["content"]["kind"], "advert");
        assert_eq!(v["content"]["node_id"], "b40142", "the public-key prefix");
        assert_eq!(
            v["content"]["name"], "\u{1F98A} Corruptedstack Rep",
            "the name verbatim, emoji and all: it is a claim, not a label we choose"
        );
        assert!(
            v["reason"].is_null(),
            "an advert is not an unreadable frame: {v}"
        );
        assert!(
            v["caveats"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c.as_str().unwrap().contains("does not verify")),
            "{v}"
        );
        assert!(v["summary"].as_str().unwrap().contains("node b40142"));
        assert!(v["structure"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["name"] == "payload layout"));
        assert!(v["structure_note"]
            .as_str()
            .unwrap()
            .contains("not protobuf"));
    }

    /// A relayed copy of the same advert carries the relaying node's hash in the
    /// flood path, and the viewer has to show that path as entries — this is the
    /// pair in the fixture: node `b40142`'s advert, then `0x35`'s copy of it.
    #[test]
    fn a_captured_relayed_advert_shows_who_repeated_it() {
        let line = include_str!("../examples/airframes-live.hexl")
            .lines()
            .filter_map(|l| l.trim().strip_prefix("mc "))
            .find(|l| l.starts_with("1101"))
            .expect("the fixture has a stamped copy")
            .to_string();
        let frame = decode_hex(&line).expect("a hex frame");
        let f = rustmesh_meshcore::Frame::parse(&frame).expect("a real MeshCore frame");
        let mut e = SnoopEntry::new("meshcore", "meshcore-us", frame.len());
        e.route = Some("flood".into());
        e.hops = Some(f.path_hops() as u8);
        e.path = Some(crate::hex::encode(f.path));
        e.kind = "advert".into();
        let v = view(&e, None);
        assert_eq!(f.path_hops(), 1, "one relay put its hash on this copy");
        assert_eq!(v["address"]["hops"], 1);
        let path: Vec<&str> = v["path"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().unwrap())
            .collect();
        assert_eq!(path, vec!["0x35"], "the stamp of the node that copied it");
        assert!(v["summary"].as_str().unwrap().contains("0x35"));
        assert!(v["path_note"]
            .as_str()
            .unwrap()
            .contains("public-key prefix"));
    }

    /// The same array, a different meaning: a **TRACE**'s header path holds one
    /// quarter-dB SNR per relay (`mc:src/Mesh.cpp:61` — "append SNR (Not
    /// hash!)"), not a relay's public-key prefix. Rendering those bytes as
    /// relays would name nodes that were never on the path.
    #[test]
    fn a_trace_shows_its_levels_and_not_a_relay_list() {
        let mut raw = vec![(rustmesh_meshcore::PT_TRACE << 2) | 0x02, 0x02];
        raw.extend_from_slice(&[0x2cu8, 0xF6]); // +11 dB, then -2.5 dB
        raw.extend_from_slice(&0xC0FFEEu32.to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.push(0); // path_sz 0: one-byte hop entries
        raw.extend_from_slice(&[0x7du8, 0x42]); // the list the originator aimed
        let f = rustmesh_meshcore::Frame::parse(&raw).expect("a direct TRACE parses");
        let mut e = SnoopEntry::new("meshcore", "meshcore-us", raw.len());
        e.route = Some("direct".into());
        e.kind = "frame".into();
        e.packet = Some(f.type_name().to_string());
        e.hops = Some(f.path_hops() as u8);
        e.path = Some(crate::hex::encode(f.path));
        e.mc_framing = crate::server::McFramingView::of(f.framing());
        let v = view(&e, None);

        let path: Vec<&str> = v["path"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().unwrap())
            .collect();
        assert_eq!(
            path,
            vec!["+11.00 dB", "-2.50 dB"],
            "levels, not two relay stamps"
        );
        assert!(
            v["path_note"].as_str().unwrap().contains("not a node id"),
            "the note says what these bytes are: {}",
            v["path_note"]
        );
        assert!(
            !v["path_note"]
                .as_str()
                .unwrap()
                .contains("public-key prefix"),
            "a TRACE path is not an identity list"
        );
        assert!(v["summary"].as_str().unwrap().contains("+11.00 dB"));
        assert!(
            !v["summary"].as_str().unwrap().contains("relay"),
            "the line must not call them relays: {}",
            v["summary"]
        );
        let names: Vec<&str> = v["structure"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap())
            .collect();
        assert!(
            names.contains(&"snr_levels") && !names.contains(&"flood_path"),
            "the layout tree names the array for what it is: {names:?}"
        );
    }

    /// Gap 12's rendering half. Two things a viewer must not get wrong about a
    /// MeshCore text: which kind it is — `kind` is one of three documented
    /// buckets, so a unicast `TXT` and a `GRP_TXT` broadcast both arrive as
    /// `"text"` and only `packet` separates them — and that the two addressing
    /// bytes are hashes rather than addresses. A page that printed
    /// `From: 0x7d` would be claiming an address the wire does not carry.
    #[test]
    fn a_direct_text_is_not_called_a_group_text_and_its_hashes_are_labelled() {
        let mut direct = SnoopEntry::new("meshcore", "meshcore-us", 44);
        direct.kind = "text".into();
        direct.packet = Some("TXT".into());
        direct.mc_dest_hash = Some(0x4d);
        direct.mc_src_hash = Some(0x7d);
        let v = view(&direct, None);
        let s = v["summary"].as_str().unwrap();
        assert!(s.contains("direct text"), "{s}");
        assert!(
            !s.contains("group text"),
            "a unicast is not a broadcast: {s}"
        );
        assert_eq!(v["address"]["mc_dest_hash"], "0x4d");
        assert_eq!(v["address"]["mc_src_hash"], "0x7d");
        assert!(
            v["address"]["unicast_note"]
                .as_str()
                .unwrap()
                .contains("public-key prefix"),
            "the bytes are labelled as hashes: {v}"
        );

        // The broadcast keeps its name and carries no addressing at all.
        let mut group = SnoopEntry::new("meshcore", "meshcore-us", 44);
        group.kind = "text".into();
        group.packet = Some("GRP_TXT".into());
        let g = view(&group, None);
        assert!(g["summary"].as_str().unwrap().contains("group text"));
        assert!(
            g["address"]["unicast_note"].is_null(),
            "a broadcast invents no peers: {g}"
        );
    }

    /// The MeshCore case that is neither "we read it" nor "we have no key": the
    /// on-air hash matched an armed secret and the MAC check failed. The engine
    /// records that as `channel` set with `decoded: false`, and the viewer has to
    /// say the MAC failed rather than claim no secret matched.
    #[test]
    fn a_meshcore_text_whose_mac_did_not_check_says_the_mac_failed() {
        let mut e = SnoopEntry::new("meshcore", "meshcore-us", 44);
        e.kind = "text".into();
        e.route = Some("flood".into());
        e.channel_hash = Some(0x11);
        e.channel = Some("dmb".into());
        e.decoded = false;
        let v = view(&e, None);
        let r = v["reason"].as_str().unwrap();
        assert!(r.contains("dmb"), "{r}");
        assert!(r.contains("MAC check failed"), "{r}");
        assert!(v["content"].is_null(), "no text is shown");
    }

    /// And the case it must not be confused with: no armed secret answers the
    /// hash at all, with the published default tried too.
    #[test]
    fn a_meshcore_text_no_secret_answers_names_the_hash() {
        let mut e = SnoopEntry::new("meshcore", "meshcore-us", 44);
        e.kind = "text".into();
        e.route = Some("flood".into());
        e.channel_hash = Some(0x9c);
        e.tried_default = true;
        let v = view(&e, None);
        let r = v["reason"].as_str().unwrap();
        assert!(r.contains("0x9c"), "{r}");
        assert!(r.contains("default key was tried"), "{r}");
    }

    /// The live row, shaped the way `engine::handle_rx` fills it: the opened
    /// `Data` message in [`SnoopEntry::decoded_data`], the port's own payload in
    /// [`SnoopEntry::decoded_payload`] (the bus uplinks the payload, so both have
    /// to exist and they are not the same bytes). Graded through
    /// [`SnoopDetail::of`] and not just [`view`], because the bug this pins was
    /// one field being handed to a reader of the other: every decoded Meshtastic
    /// frame on air answered "opened, but not a parseable `Data`".
    #[test]
    fn the_viewer_opens_the_bytes_the_engine_keeps_them_in() {
        let mut e = mt();
        e.decoded_payload = Some(b"ping".to_vec());
        e.decoded_data = Some(data_text("ping"));
        let d = crate::server::SnoopDetail::of(&e);
        assert_eq!(
            d.plain_hex.as_deref(),
            Some(crate::hex::encode(e.decoded_data.as_deref().unwrap()).as_str()),
            "the hex the page shows is the message, not the text inside it"
        );
        let v = view(&d.entry, d.plain.as_deref());
        assert_eq!(v["content"]["kind"], "text");
        assert_eq!(v["content"]["text"], "ping");
        assert!(
            v["reason"].is_null(),
            "an opened frame is never left with a reason: {}",
            v["reason"]
        );
    }

    /// The other half: a row that carries only a port payload — a MeshCore group
    /// text, whose plaintext *is* the message — still opens, so the fallback in
    /// [`SnoopDetail::of`] is a path, not decoration.
    #[test]
    fn a_row_with_only_a_payload_still_opens() {
        let mut e = SnoopEntry::new("meshcore", "meshcore-us", 44);
        e.kind = "text".into();
        e.route = Some("flood".into());
        e.channel_hash = Some(0x11);
        e.decoded_payload = Some(b"hello".to_vec());
        let d = crate::server::SnoopDetail::of(&e);
        assert_eq!(d.plain.as_deref(), Some(&b"hello"[..]));
        assert_eq!(d.plain_hex.as_deref(), Some("68656c6c6f"));
    }

    /// Gap 13's rendering half: a frame this daemon *frames* but cannot open
    /// shows its cleartext header, and says what stays sealed — the difference
    /// between "we read this far" and "this is all there is".
    #[test]
    fn a_framed_meshcore_type_renders_its_header_not_a_blank() {
        let mut e = SnoopEntry::new("meshcore", "meshcore-us", 12);
        e.kind = "frame".into();
        e.packet = Some("ACK".into());
        e.route = Some("flood".into());
        e.mc_framing = Some(crate::server::McFramingView::Ack { crc: 0xDEAD_BEEF });
        let v = view(&e, None);
        // The framing is content, not a reason: the row is not called unreadable
        // merely because its payload stayed sealed.
        assert_eq!(v["content"]["kind"], "meshcore_framing");
        assert_eq!(v["content"]["framing"]["type"], "ack");
        assert_eq!(v["content"]["framing"]["crc"], 0xDEAD_BEEFu32);
        assert!(v.get("reason").is_none(), "a framed type is not a refusal");
        let caveats = v["caveats"].to_string();
        assert!(
            caveats.contains("cleartext header"),
            "the caveat says what was read: {caveats}"
        );

        // A CONTROL sub-type is a number, and stays one: this module names
        // payload types, not control frames.
        let mut c = SnoopEntry::new("meshcore", "meshcore-us", 4);
        c.packet = Some("CONTROL".into());
        c.mc_framing = Some(crate::server::McFramingView::Control {
            sub: 9,
            wants_release: true,
        });
        let v = view(&c, None);
        assert_eq!(v["content"]["framing"]["sub"], 9);
        assert_eq!(v["content"]["framing"]["wants_release"], true);
        assert!(
            v["content"]["framing"].get("name").is_none(),
            "no invented sub-type name"
        );
    }
}
