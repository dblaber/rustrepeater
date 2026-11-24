//! Device discovery: which CH341 adapters are plugged in, and how to pick
//! exactly one of them.
//!
//! Bus/address change on every replug and reboot (§ AGENTS "CH341 on the dev
//! host"), so the *stable* selector is the USB topology path (`bus-port.port`,
//! the same string Linux uses in `/dev/bus/usb` comments and `lsusb -t`). With
//! two adapters on the bench — the case a repeater with a second radio hits —
//! pinning by port path is the only thing that survives moving the cable.

use rusb::{Device, GlobalContext};

use crate::device::{DEFAULT_PID, DEFAULT_VID};
use crate::error::{Error, Result};

/// How to pick one adapter. Every field is optional; `None` does not
/// constrain. Combining them is an AND.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selector {
    pub vid: Option<u16>,
    pub pid: Option<u16>,
    /// `lsbus` bus number (changes on replug).
    pub bus: Option<u8>,
    /// Device address on that bus (changes on replug).
    pub address: Option<u8>,
    /// Physical topology, e.g. `"3-2.4"` (bus 3, hub port 2, port 4). Stable
    /// across replugs into the same socket; a bare port list (`"2.4"`) also
    /// matches, ignoring the bus number.
    pub port: Option<String>,
    /// `iSerialNumber`, when the chip exposes one (bare CH341 parts usually
    /// do not, MeshToad boards included — then use `port`).
    pub serial: Option<String>,
}

impl Selector {
    pub fn vid(&self) -> u16 {
        self.vid.unwrap_or(DEFAULT_VID)
    }

    pub fn pid(&self) -> u16 {
        self.pid.unwrap_or(DEFAULT_PID)
    }

    /// Nothing to filter on beyond vid/pid.
    pub fn is_open(&self) -> bool {
        self.bus.is_none() && self.address.is_none() && self.port.is_none() && self.serial.is_none()
    }

    /// Parses a command-line device selector — the CLI's `--usb`, the
    /// daemon's `--usb` override. Accepted forms (case-insensitive, ANDed):
    ///
    /// * `3:7` or `bus=3,addr=7` — enumeration numbers, which move on every
    ///   replug and reboot
    /// * `3-2.4` or `port=3-2.4` — physical USB topology; the stable choice
    ///   when two adapters are plugged in (`list()` prints it)
    /// * `serial:ABC123` or `serial=ABC123` — `iSerialNumber` (the MeshToad's
    ///   CH341 does expose one — see `devices`)
    /// * `vid=0x1a86,pid=0x5512` — vendor/product override, combinable
    pub fn parse(spec: &str) -> std::result::Result<Selector, Error> {
        let s = spec.trim();
        if s.is_empty() {
            return Err(Error::BadSelector(
                "empty selector (try --usb 3:7 or --usb port=3-2.4)".into(),
            ));
        }
        let mut sel = Selector::default();
        let bare = !s.contains('=') && is_port_path(s);
        let tokens: Vec<&str> = if bare {
            vec![s]
        } else {
            s.split(',').map(|t| t.trim()).collect()
        };
        for tok in tokens {
            if tok.is_empty() {
                continue;
            }
            let (k, v) = match tok.split_once('=') {
                Some((k, v)) => (k.trim().to_ascii_lowercase(), v.trim().to_string()),
                None if tok.contains(':') => {
                    let (k, v) = tok.split_once(':').expect("checked");
                    if k.trim().parse::<u8>().is_ok() {
                        // "3:7" — both halves are numbers: bus:addr
                        ("busaddr".to_string(), tok.to_string())
                    } else {
                        // "serial:ABC"
                        (k.trim().to_ascii_lowercase(), v.trim().to_string())
                    }
                }
                None => (String::new(), tok.to_string()),
            };
            match k.as_str() {
                "" => {
                    // bare forms: "3:7" (bus:addr) or "3-2.4" (port path)
                    if is_port_path(&v) {
                        sel.port = Some(v);
                    } else {
                        return Err(Error::BadSelector(format!(
                            "{spec:?}: want bus:addr, port=<path> or serial=<s>"
                        )));
                    }
                }
                "busaddr" | "bus:addr" => {
                    let (b, a) = v.split_once(':').ok_or_else(|| {
                        Error::BadSelector(format!("{spec:?}: bus:addr wants a colon"))
                    })?;
                    sel.bus = Some(parse_num("bus", b)?);
                    sel.address = Some(parse_num("addr", a)?);
                }
                "bus" => sel.bus = Some(parse_num("bus", &v)?),
                "addr" | "address" => sel.address = Some(parse_num("addr", &v)?),
                "port" | "path" | "serial" | "ser" => {
                    if v.trim().is_empty() {
                        return Err(Error::BadSelector(format!("{k}= was empty")));
                    }
                    if k == "port" || k == "path" {
                        sel.port = Some(v)
                    } else {
                        sel.serial = Some(v)
                    }
                }
                "vid" | "pid" => {
                    let n = parse_hex16(&k, &v)?;
                    if k == "vid" {
                        sel.vid = Some(n)
                    } else {
                        sel.pid = Some(n)
                    }
                }
                other => {
                    return Err(Error::BadSelector(format!(
                        "unknown key {other:?} (bus|addr|port|serial|vid|pid)"
                    )))
                }
            }
        }
        Ok(sel)
    }
}

/// `0x`-tolerant hex, for vid/pid.
fn parse_hex16(what: &str, v: &str) -> std::result::Result<u16, Error> {
    let v = v.trim();
    let digits = v.strip_prefix("0x").or(v.strip_prefix("0X")).unwrap_or(v);
    u16::from_str_radix(digits, 16).map_err(|e| Error::BadSelector(format!("{what}={v:?}: {e}")))
}

fn parse_num<T: std::str::FromStr>(what: &str, v: &str) -> std::result::Result<T, Error>
where
    <T as std::str::FromStr>::Err: std::fmt::Display,
{
    v.trim()
        .parse::<T>()
        .map_err(|e| Error::BadSelector(format!("{what}={v:?}: {e}")))
}

/// A bare USB topology path (`3`, `3-2`, `2.4`) as opposed to `bus:addr`.
fn is_port_path(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_digit() || c == '-' || c == '.')
        && s.split(['-', '.'])
            .all(|p| p.is_empty() || p.parse::<u8>().is_ok())
}

/// A visible adapter, as the `devices` listing shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub bus: u8,
    pub address: u8,
    /// Linux topology path (see [`Selector::port`]).
    pub port: String,
    pub vid: u16,
    pub pid: u16,
    /// Read by briefly opening the device; `None` when it is busy or the
    /// descriptor is absent (true of most CH341s).
    pub product: Option<String>,
    pub serial: Option<String>,
}

impl std::fmt::Display for DeviceInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "bus {} addr {} port {} {:04x}:{:04x}{}",
            self.bus,
            self.address,
            self.port,
            self.vid,
            self.pid,
            self.product
                .as_deref()
                .map(|p| format!(" {p:?}"))
                .unwrap_or_default(),
        )
    }
}

/// Linux-style topology path: `"<bus>-<port>.<port>…"` (what `lsusb -t` and
/// udev use). Empty port list degenerates to the bus alone.
pub fn port_path(bus: u8, ports: &[u8]) -> String {
    if ports.is_empty() {
        return format!("{bus}-0");
    }
    format!(
        "{bus}-{}",
        ports.iter().fold(String::new(), |mut a, p| {
            if !a.is_empty() {
                a.push('.');
            }
            a.push_str(&p.to_string());
            a
        })
    )
}

/// All adapters matching `vid`/`pid` (defaults when `None`), best-effort
/// enriched with product/serial strings. Order is libusb's (bus, address).
pub fn list(vid: Option<u16>, pid: Option<u16>) -> Result<Vec<DeviceInfo>> {
    let (vid, pid) = (vid.unwrap_or(DEFAULT_VID), pid.unwrap_or(DEFAULT_PID));
    let mut out = Vec::new();
    for dev in rusb::devices()?.iter() {
        let Ok(desc) = dev.device_descriptor() else {
            continue; // no permission to read the descriptor: not ours to list
        };
        if desc.vendor_id() != vid || desc.product_id() != pid {
            continue;
        }
        let ports = dev.port_numbers().unwrap_or_default();
        let (product, serial) = match dev.open() {
            Ok(h) => {
                let p = h
                    .read_product_string_ascii(&desc)
                    .ok()
                    .filter(|s| !s.trim().is_empty());
                let s = h
                    .read_serial_number_string_ascii(&desc)
                    .ok()
                    .filter(|s| !s.trim().is_empty());
                (p, s)
            }
            Err(_) => (None, None),
        };
        out.push(DeviceInfo {
            bus: dev.bus_number(),
            address: dev.address(),
            port: port_path(dev.bus_number(), &ports),
            vid,
            pid,
            product,
            serial,
        });
    }
    Ok(out)
}

/// Port-path test: `"3-2.4"` matches only bus 3; `"2.4"` matches the same
/// socket topology on any bus (handy when the bus number moved).
fn port_matches(want: &str, have: &str) -> bool {
    let strip = |s: &str| match s.split_once('-') {
        Some((bus, ports)) if bus.parse::<u8>().is_ok() => ports.to_string(),
        _ => s.to_string(),
    };
    if want == have {
        return true;
    }
    match (want.split_once('-'), have.split_once('-')) {
        // "2.4" (ports only) vs "3-2.4": bus prefix absent on the wanted side.
        (None, Some((_, _))) => strip(want) == strip(have),
        _ => false,
    }
}

pub(crate) fn matches(sel: &Selector, info: &DeviceInfo) -> bool {
    if sel.bus.is_some_and(|b| b != info.bus) {
        return false;
    }
    if sel.address.is_some_and(|a| a != info.address) {
        return false;
    }
    if let Some(want) = &sel.port {
        if !port_matches(want.trim(), &info.port) {
            return false;
        }
    }
    if sel.serial.is_some() && sel.serial.as_deref() != info.serial.as_deref() {
        return false;
    }
    true
}

/// Pick exactly one adapter, with errors that name what is actually plugged
/// in (a bare "ambiguous" is useless once there are two radios on the bench).
pub(crate) fn find(sel: &Selector) -> Result<(DeviceInfo, Device<GlobalContext>)> {
    let all = list(Some(sel.vid()), Some(sel.pid()))?;
    let devs = rusb::devices()?;
    let mut hits: Vec<(DeviceInfo, Device<GlobalContext>)> = Vec::new();
    for dev in devs.iter() {
        let Some(info) = all
            .iter()
            .find(|i| i.bus == dev.bus_number() && i.address == dev.address())
        else {
            continue;
        };
        if matches(sel, info) {
            hits.push((info.clone(), dev.clone()));
        }
    }
    match hits.len() {
        1 => Ok(hits.pop().unwrap()),
        0 if all.is_empty() => Err(Error::NotFound {
            vid: sel.vid(),
            pid: sel.pid(),
        }),
        0 => Err(Error::NoMatch {
            want: describe(sel),
            list: render(&all),
        }),
        n => {
            let mut e = Error::Ambiguous {
                count: n,
                list: render(&hits.iter().map(|(i, _)| i.clone()).collect::<Vec<_>>()),
            };
            if !sel.is_open() {
                e = e.with_hint(format!("selector {} matched all {n}", describe(sel)));
            }
            Err(e)
        }
    }
}

fn describe(sel: &Selector) -> String {
    let mut bits = Vec::new();
    if let Some(b) = sel.bus {
        bits.push(format!("bus={b}"));
    }
    if let Some(a) = sel.address {
        bits.push(format!("addr={a}"));
    }
    if let Some(p) = &sel.port {
        bits.push(format!("port={p}"));
    }
    if let Some(s) = &sel.serial {
        bits.push(format!("serial={s:?}"));
    }
    if bits.is_empty() {
        "any".to_string()
    } else {
        bits.join(" ")
    }
}

fn render(list: &[DeviceInfo]) -> String {
    if list.is_empty() {
        return "  (none)".to_string();
    }
    list.iter()
        .map(|d| format!("  {d}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_paths_look_like_linux_ones() {
        assert_eq!(port_path(3, &[2, 4]), "3-2.4");
        assert_eq!(port_path(1, &[1]), "1-1");
        assert_eq!(port_path(5, &[]), "5-0");
    }

    #[test]
    fn selectors_default_to_the_meshtoad_ids() {
        let s = Selector::default();
        assert_eq!((s.vid(), s.pid()), (DEFAULT_VID, DEFAULT_PID));
        assert!(s.is_open());
    }

    #[test]
    fn listing_never_fails_on_a_host_without_ch341() {
        // No hardware needed: an empty (or busy-enumerated) host is fine.
        let v = list(Some(0xDEAD), Some(0xBEAF)).unwrap();
        assert!(v.is_empty());
    }

    #[test]
    fn port_matching_accepts_bare_ports() {
        let sel = |p: &str| Selector {
            port: Some(p.into()),
            ..Default::default()
        };
        let info = DeviceInfo {
            bus: 3,
            address: 7,
            port: "3-2.4".into(),
            vid: DEFAULT_VID,
            pid: DEFAULT_PID,
            product: None,
            serial: None,
        };
        assert!(matches(&sel("3-2.4"), &info));
        assert!(matches(&sel("2.4"), &info), "ports-only matches any bus");
        assert!(!matches(&sel("2.5"), &info));
        assert!(!matches(&sel("3-2.5"), &info));
        // bus+addr selectors are unaffected by the port path
        let by_addr = Selector {
            address: Some(7),
            ..Default::default()
        };
        assert!(matches(&by_addr, &info));
        assert!(!matches(
            &Selector {
                address: Some(8),
                ..Default::default()
            },
            &info
        ));
    }

    #[test]
    fn selector_parsing_accepts_every_documented_form() {
        let cases = [
            "3:7",
            "bus=3,addr=7",
            "busaddr=3:7",
            "3-2.4",
            "port=3-2.4",
            "2.4",
            "serial=ABC",
            "serial:ABC",
            "vid=0x1a86,pid=0x5512,port=2.4",
            "  PORT=3-2  ",
        ];
        for c in cases {
            let s = Selector::parse(c).unwrap_or_else(|e| panic!("{c:?}: {e}"));
            assert!(!s.is_open(), "{c:?} constrains nothing");
        }
        let s = Selector::parse("bus=3,addr=7").unwrap();
        assert_eq!((s.bus, s.address), (Some(3), Some(7)));
        let s = Selector::parse("port=3-2.4").unwrap();
        assert_eq!(s.port.as_deref(), Some("3-2.4"));
        let s = Selector::parse("2.4").unwrap();
        assert_eq!(s.port.as_deref(), Some("2.4"));
        let s = Selector::parse("vid=0x1a86,pid=0x5512,bus=3").unwrap();
        assert_eq!((s.vid(), s.pid()), (0x1A86, 0x5512));
        assert_eq!(s.bus, Some(3));
    }

    #[test]
    fn selector_parsing_rejects_junk() {
        for c in ["", "nonsense", "bus=abc", "mode=3", "port=", "addr=999"] {
            let e = Selector::parse(c)
                .err()
                .unwrap_or_else(|| panic!("{c:?} accepted"));
            assert!(matches!(e, Error::BadSelector(_)), "{c:?} gave {e:?}");
        }
    }

    #[test]
    fn error_rendering_names_the_adapters() {
        let info = DeviceInfo {
            bus: 3,
            address: 4,
            port: "3-2".into(),
            vid: DEFAULT_VID,
            pid: DEFAULT_PID,
            product: Some("USB2.0-Serial".into()),
            serial: None,
        };
        let s = render(&[info.clone(), info]);
        assert_eq!(s.lines().count(), 2, "{s}");
        assert!(s.contains("bus 3 addr 4 port 3-2"), "{s}");
        assert!(s.contains("USB2.0-Serial"), "{s}");
        assert_eq!(render(&[]), "  (none)");
        assert_eq!(describe(&Selector::default()), "any");
        assert_eq!(
            describe(&Selector {
                bus: Some(3),
                port: Some("2.4".into()),
                ..Default::default()
            }),
            "bus=3 port=2.4"
        );
    }
}
