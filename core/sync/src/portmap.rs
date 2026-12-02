//! R1b: asking the home router for one port (PCP, RFC 6887, then NAT-PMP,
//! RFC 6886, then UPnP IGD in `upnp`), so a home computer can relay for
//! members.
//!
//! The SL's conditions (PM1–PM11, `docs/design/relay-r1b-portmap.md`):
//! - only the default gateway is ever asked, on its port 5351 (PM6);
//! - answers are untrusted: fixed sizes, the request's opcode, protocol and
//!   ports, and for PCP our nonce, or they're ignored (PM7);
//! - one port per transport, our own listen port, a 1 h lease renewed at
//!   half (PM3, PM4); a delete is the same request with lifetime 0;
//! - a mapping is never proof: R1's dial-back decides (PM5);
//! - an external address that is private, shared (100.64/10) or not the
//!   one members observe means double NAT: no mapping (PM2);
//! - the external address is never logged above debug (PM11).
//!
//! IPv4 only for now (TL on #646).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

/// The port PCP and NAT-PMP servers listen on.
pub(crate) const SERVER_PORT: u16 = 5351;
/// Lease asked for (PM4); renewed at half.
pub(crate) const LEASE: Duration = Duration::from_secs(3600);
/// PCP and NAT-PMP together, before UPnP is tried (TL on #646).
pub(crate) const BUDGET: Duration = Duration::from_secs(2);

/// TCP or UDP.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Proto {
    Tcp,
    Udp,
}

/// Which protocol a gateway answered (remembered per gateway, TL on #646).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Via {
    Pcp,
    NatPmp,
    /// UPnP IGD (R1b-2).
    Upnp,
}

/// What the router granted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Granted {
    pub external: Ipv4Addr,
    pub port: u16,
    pub lifetime: Duration,
    pub via: Via,
    /// PCP: the nonce this mapping was made with; its renewals and its
    /// delete must carry it (RFC 6887 §11.2; TL B2 on #646). Zero otherwise.
    pub nonce: [u8; 12],
}

/// Why no mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The router answered no (any non-success result).
    Refused,
    /// No usable answer within the budget (no PCP or NAT-PMP here).
    NoAnswer,
}

// ---- PCP (RFC 6887) -------------------------------------------------------

const PCP_VERSION: u8 = 2;
const PCP_MAP: u8 = 1;
const PCP_LEN: usize = 60;

fn mapped_v6(ip: Ipv4Addr) -> [u8; 16] {
    ip.to_ipv6_mapped().octets()
}

fn proto_number(proto: Proto) -> u8 {
    match proto {
        Proto::Tcp => 6,
        Proto::Udp => 17,
    }
}

/// A PCP MAP request: header (24) plus the MAP payload (36). `lifetime` 0
/// deletes.
pub(crate) fn pcp_request(client: Ipv4Addr, nonce: [u8; 12], proto: Proto, port: u16, lifetime: u32) -> [u8; PCP_LEN] {
    let mut b = [0u8; PCP_LEN];
    b[0] = PCP_VERSION;
    b[1] = PCP_MAP;
    b[4..8].copy_from_slice(&lifetime.to_be_bytes());
    b[8..24].copy_from_slice(&mapped_v6(client));
    b[24..36].copy_from_slice(&nonce);
    b[36] = proto_number(proto);
    b[40..42].copy_from_slice(&port.to_be_bytes());
    // Suggest the same external port; any external address (::ffff:0.0.0.0).
    b[42..44].copy_from_slice(&if lifetime == 0 { 0 } else { port }.to_be_bytes());
    b[44..60].copy_from_slice(&mapped_v6(Ipv4Addr::UNSPECIFIED));
    b
}

/// A PCP answer to our MAP: `Ok` granted, `Err(Refused)` any failure
/// result, `None` not an answer to it (ignored). A NAT-PMP-only gateway
/// answers version 0: `Some(Err(NoAnswer))`, so NAT-PMP is tried.
pub(crate) fn pcp_answer(b: &[u8], nonce: [u8; 12], proto: Proto, port: u16) -> Option<Result<Granted, Refusal>> {
    if b.len() >= 4 && b[0] == 0 {
        // NAT-PMP's "unsupported version" (RFC 6887 §9).
        return Some(Err(Refusal::NoAnswer));
    }
    if b.len() != PCP_LEN || b[0] != PCP_VERSION || b[1] != 0x80 | PCP_MAP {
        return None;
    }
    if b[24..36] != nonce || b[36] != proto_number(proto) || u16::from_be_bytes([b[40], b[41]]) != port {
        return None;
    }
    if b[3] != 0 {
        return Some(Err(Refusal::Refused));
    }
    let lifetime = u32::from_be_bytes([b[4], b[5], b[6], b[7]]);
    let external_port = u16::from_be_bytes([b[42], b[43]]);
    let ip: [u8; 16] = b[44..60].try_into().ok()?;
    let external = Ipv6Addr::from(ip).to_ipv4_mapped()?;
    Some(Ok(Granted { external, port: external_port, lifetime: Duration::from_secs(lifetime.into()), via: Via::Pcp, nonce }))
}

// ---- NAT-PMP (RFC 6886) ---------------------------------------------------

/// The external address request (opcode 0).
pub(crate) const NATPMP_ADDRESS: [u8; 2] = [0, 0];

fn natpmp_op(proto: Proto) -> u8 {
    match proto {
        Proto::Udp => 1,
        Proto::Tcp => 2,
    }
}

/// A NAT-PMP map request; `lifetime` 0 deletes.
pub(crate) fn natpmp_request(proto: Proto, port: u16, lifetime: u32) -> [u8; 12] {
    let mut b = [0u8; 12];
    b[1] = natpmp_op(proto);
    b[4..6].copy_from_slice(&port.to_be_bytes());
    b[6..8].copy_from_slice(&if lifetime == 0 { 0 } else { port }.to_be_bytes());
    b[8..12].copy_from_slice(&lifetime.to_be_bytes());
    b
}

/// The answer to the address request: the external IPv4, or a refusal.
pub(crate) fn natpmp_address(b: &[u8]) -> Option<Result<Ipv4Addr, Refusal>> {
    if b.len() != 12 || b[0] != 0 || b[1] != 128 {
        return None;
    }
    if u16::from_be_bytes([b[2], b[3]]) != 0 {
        return Some(Err(Refusal::Refused));
    }
    Some(Ok(Ipv4Addr::new(b[8], b[9], b[10], b[11])))
}

/// The answer to our map request: (external port, lifetime), or a refusal.
pub(crate) fn natpmp_answer(b: &[u8], proto: Proto, port: u16) -> Option<Result<(u16, Duration), Refusal>> {
    if b.len() != 16 || b[0] != 0 || b[1] != 128 + natpmp_op(proto) || u16::from_be_bytes([b[8], b[9]]) != port {
        return None;
    }
    if u16::from_be_bytes([b[2], b[3]]) != 0 {
        return Some(Err(Refusal::Refused));
    }
    let external_port = u16::from_be_bytes([b[10], b[11]]);
    let lifetime = u32::from_be_bytes([b[12], b[13], b[14], b[15]]);
    Some(Ok((external_port, Duration::from_secs(lifetime.into()))))
}

// ---- The gateway ----------------------------------------------------------

/// The default IPv4 gateway and our address on its interface, or `None`
/// (no route, or a gateway that isn't on a private LAN: PM6). No packet is
/// sent: the route table is read, and connecting a UDP socket only makes
/// the system pick the interface.
pub(crate) fn gateway() -> Option<(Ipv4Addr, Ipv4Addr)> {
    let gw = default_gateway()?;
    if !(gw.is_private() || gw.is_link_local()) {
        return None;
    }
    let probe = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    probe.connect((gw, SERVER_PORT)).ok()?;
    match probe.local_addr().ok()?.ip() {
        IpAddr::V4(me) if !me.is_unspecified() => Some((gw, me)),
        _ => None,
    }
}

/// Linux: the default route in `/proc/net/route` (gateway flag set).
#[cfg(target_os = "linux")]
fn default_gateway() -> Option<Ipv4Addr> {
    let table = std::fs::read_to_string("/proc/net/route").ok()?;
    parse_proc_route(&table)
}

#[cfg(any(target_os = "linux", test))]
fn parse_proc_route(table: &str) -> Option<Ipv4Addr> {
    table.lines().skip(1).find_map(|line| {
        let f: Vec<&str> = line.split_whitespace().collect();
        let (dest, gw, flags) = (f.get(1)?, f.get(2)?, f.get(3)?);
        let flags = u32::from_str_radix(flags, 16).ok()?;
        // RTF_UP | RTF_GATEWAY, destination 0.0.0.0.
        if *dest != "00000000" || flags & 0x3 != 0x3 {
            return None;
        }
        // Little-endian hex of the address bytes.
        Some(Ipv4Addr::from(u32::from_str_radix(gw, 16).ok()?.to_le_bytes()))
    })
}

/// Windows: the best route toward a public address (a lookup only, nothing
/// is sent), its next hop (SL on #646: no subprocess, no new crate).
#[cfg(windows)]
fn default_gateway() -> Option<Ipv4Addr> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{GetBestRoute, MIB_IPFORWARDROW};
    // SAFETY: a plain out-struct of integers, filled by the call.
    let mut row: MIB_IPFORWARDROW = unsafe { std::mem::zeroed() };
    let dest = u32::from_ne_bytes([1, 1, 1, 1]);
    // SAFETY: `row` is a valid, writable MIB_IPFORWARDROW.
    let err = unsafe { GetBestRoute(dest, 0, &mut row) };
    if err != 0 || row.dwForwardNextHop == 0 {
        return None;
    }
    Some(Ipv4Addr::from(row.dwForwardNextHop.to_ne_bytes()))
}

/// Elsewhere (macOS for now): no mapping (deferred, TL on #646).
#[cfg(not(any(target_os = "linux", windows)))]
fn default_gateway() -> Option<Ipv4Addr> {
    None
}

// ---- PM2 ------------------------------------------------------------------

/// PM2: an external address we may map behind. Not private, shared
/// (100.64/10), loopback, link-local or unspecified; and, when members have
/// observed us (`observed`, seen by 2 or more), the same address. With
/// fewer observers it stays unproven: R1's dial-back decides (PM5).
pub(crate) fn external_ok(external: Ipv4Addr, observed: &[IpAddr]) -> bool {
    let [a, b, ..] = external.octets();
    let shared = a == 100 && (b & 0xc0) == 64;
    if external.is_private() || shared || external.is_loopback() || external.is_link_local() || external.is_unspecified() {
        return false;
    }
    observed.is_empty() || observed.contains(&IpAddr::V4(external))
}

// ---- The exchange ---------------------------------------------------------

/// SL A2 on #646: a granted lease is capped at [`LEASE`]; for a map (not a
/// delete), 0 or an absurd one (over a day) is a refusal.
fn lease_ok(granted: Granted, asked: u32) -> Result<Granted, Refusal> {
    if asked == 0 {
        return Ok(granted);
    }
    if granted.lifetime.is_zero() || granted.lifetime > Duration::from_secs(86_400) {
        return Err(Refusal::Refused);
    }
    Ok(Granted { lifetime: granted.lifetime.min(LEASE), ..granted })
}

/// One map (or delete, `lifetime` 0) with `gateway`, PCP first unless the
/// gateway is known to speak NAT-PMP only, all within `budget`. `client` is
/// our LAN address on the gateway's interface. Retries every 250 ms (twice
/// as long each time) while the budget lasts.
///
/// SL A1 on #646: the socket is bound to `client` (the LAN interface) and
/// connected to `gateway` (the default gateway, port 5351), so the system
/// drops anything from another source; it's closed when this returns.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn exchange(
    gateway: SocketAddr,
    client: Ipv4Addr,
    proto: Proto,
    port: u16,
    lifetime: u32,
    prefer: Option<Via>,
    nonce: Option<[u8; 12]>,
    budget: Duration,
) -> Result<Granted, Refusal> {
    let pcp = if prefer == Some(Via::Upnp) {
        Err(Refusal::NoAnswer)
    } else {
        pcp_natpmp(gateway, client, proto, port, lifetime, prefer, nonce, budget).await
    };
    // R1b-2: neither PCP nor NAT-PMP here; UPnP IGD, the common case.
    let granted = match (pcp, gateway.ip()) {
        (Err(Refusal::NoAnswer), std::net::IpAddr::V4(gw)) =>
            crate::upnp::exchange(gw, client, proto, port, lifetime).await,
        (other, _) => other,
    };
    granted.and_then(|g| lease_ok(g, lifetime))
}

/// PCP then NAT-PMP. `nonce`: the mapping's own, to renew or delete it
/// (TL B2); `None` makes a fresh one for a new mapping.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn pcp_natpmp(
    gateway: SocketAddr,
    client: Ipv4Addr,
    proto: Proto,
    port: u16,
    lifetime: u32,
    prefer: Option<Via>,
    nonce: Option<[u8; 12]>,
    budget: Duration,
) -> Result<Granted, Refusal> {
    let deadline = tokio::time::Instant::now() + budget;
    let socket = tokio::net::UdpSocket::bind((client, 0)).await.map_err(|_| Refusal::NoAnswer)?;
    socket.connect(gateway).await.map_err(|_| Refusal::NoAnswer)?;
    if prefer != Some(Via::NatPmp) {
        let nonce = nonce.unwrap_or_else(|| {
            let mut fresh = [0u8; 12];
            rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut fresh);
            fresh
        });
        let request = pcp_request(client, nonce, proto, port, lifetime);
        match ask(&socket, &request, deadline, |b| pcp_answer(b, nonce, proto, port)).await {
            Some(Err(Refusal::NoAnswer)) | None => {}
            Some(answer) => return answer,
        }
    }
    // NAT-PMP: the external address, then the map.
    let external = match ask(&socket, &NATPMP_ADDRESS, deadline, natpmp_address).await {
        Some(Ok(ip)) => ip,
        Some(Err(e)) => return Err(e),
        None => return Err(Refusal::NoAnswer),
    };
    let request = natpmp_request(proto, port, lifetime);
    match ask(&socket, &request, deadline, |b| natpmp_answer(b, proto, port)).await {
        Some(Ok((mapped, lifetime))) => Ok(Granted { external, port: mapped, lifetime, via: Via::NatPmp, nonce: [0; 12] }),
        Some(Err(e)) => Err(e),
        None => Err(Refusal::NoAnswer),
    }
}

/// Sends `request` (resent with backoff) until `read` makes sense of an
/// answer or `deadline` passes. Anything else that arrives is ignored.
async fn ask<T>(
    socket: &tokio::net::UdpSocket,
    request: &[u8],
    deadline: tokio::time::Instant,
    read: impl Fn(&[u8]) -> Option<T>,
) -> Option<T> {
    let mut wait = Duration::from_millis(250);
    let mut buf = [0u8; 128];
    loop {
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        let _ = socket.send(request).await;
        let until = (tokio::time::Instant::now() + wait).min(deadline);
        loop {
            match tokio::time::timeout_at(until, socket.recv(&mut buf)).await {
                Ok(Ok(len)) => {
                    if let Some(answer) = read(&buf[..len]) {
                        return Some(answer);
                    }
                }
                // ICMP "port unreachable" (ConnectionRefused or Reset): no
                // server here. No answer at once, never a resend spin (TL B1
                // on #646).
                Ok(Err(_)) => return None,
                Err(_) => break,
            }
        }
        wait = (wait * 2).min(Duration::from_secs(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcp_reply(req: &[u8; PCP_LEN], result: u8, external: Ipv4Addr, port: u16) -> [u8; PCP_LEN] {
        let mut b = [0u8; PCP_LEN];
        b[0] = PCP_VERSION;
        b[1] = 0x80 | PCP_MAP;
        b[3] = result;
        b[4..8].copy_from_slice(&3600u32.to_be_bytes());
        b[24..42].copy_from_slice(&req[24..42]);
        b[42..44].copy_from_slice(&port.to_be_bytes());
        b[44..60].copy_from_slice(&mapped_v6(external));
        b
    }

    #[test]
    fn pcp_round_trip_and_junk_is_ignored() {
        let nonce = [7; 12];
        let lan = Ipv4Addr::new(192, 168, 1, 5);
        let ext = Ipv4Addr::new(203, 0, 113, 9);
        let req = pcp_request(lan, nonce, Proto::Tcp, 4100, 3600);
        assert_eq!((req[0], req[1], &req[8..24]), (2, 1, &mapped_v6(lan)[..]));
        let ok = pcp_answer(&pcp_reply(&req, 0, ext, 4100), nonce, Proto::Tcp, 4100);
        assert_eq!(ok, Some(Ok(Granted { external: ext, port: 4100, lifetime: LEASE, via: Via::Pcp, nonce })));
        // Another nonce, protocol or port, or a short answer: not ours.
        assert_eq!(pcp_answer(&pcp_reply(&req, 0, ext, 4100), [8; 12], Proto::Tcp, 4100), None);
        assert_eq!(pcp_answer(&pcp_reply(&req, 0, ext, 4100), nonce, Proto::Udp, 4100), None);
        assert_eq!(pcp_answer(&pcp_reply(&req, 0, ext, 4100), nonce, Proto::Tcp, 4101), None);
        assert_eq!(pcp_answer(&pcp_reply(&req, 0, ext, 4100)[..59], nonce, Proto::Tcp, 4100), None);
        // A failure result, and a NAT-PMP-only gateway's answer.
        assert_eq!(pcp_answer(&pcp_reply(&req, 2, ext, 4100), nonce, Proto::Tcp, 4100), Some(Err(Refusal::Refused)));
        assert_eq!(pcp_answer(&[0, 129, 0, 1], nonce, Proto::Tcp, 4100), Some(Err(Refusal::NoAnswer)));
        // A delete asks for no external port.
        let del = pcp_request(lan, nonce, Proto::Tcp, 4100, 0);
        assert_eq!((&del[4..8], &del[42..44]), (&[0, 0, 0, 0][..], &[0, 0][..]));
    }

    #[test]
    fn natpmp_round_trip_and_junk_is_ignored() {
        let req = natpmp_request(Proto::Udp, 4100, 3600);
        assert_eq!(req[..2], [0, 1]);
        let mut ans = [0u8; 16];
        ans[1] = 129;
        ans[8..10].copy_from_slice(&4100u16.to_be_bytes());
        ans[10..12].copy_from_slice(&4200u16.to_be_bytes());
        ans[12..16].copy_from_slice(&3600u32.to_be_bytes());
        assert_eq!(natpmp_answer(&ans, Proto::Udp, 4100), Some(Ok((4200, LEASE))));
        assert_eq!(natpmp_answer(&ans, Proto::Tcp, 4100), None);
        assert_eq!(natpmp_answer(&ans, Proto::Udp, 4101), None);
        assert_eq!(natpmp_answer(&ans[..15], Proto::Udp, 4100), None);
        ans[3] = 2;
        assert_eq!(natpmp_answer(&ans, Proto::Udp, 4100), Some(Err(Refusal::Refused)));
        let addr = [0, 128, 0, 0, 0, 0, 0, 1, 198, 51, 100, 4];
        assert_eq!(natpmp_address(&addr), Some(Ok(Ipv4Addr::new(198, 51, 100, 4))));
        assert_eq!(natpmp_address(&addr[..11]), None);
    }

    #[test]
    fn pm2_no_mapping_behind_double_nat() {
        let ext = Ipv4Addr::new(203, 0, 113, 9);
        assert!(external_ok(ext, &[]), "unproven, R1 decides");
        assert!(external_ok(ext, &[IpAddr::V4(ext)]));
        assert!(!external_ok(ext, &[IpAddr::V4(Ipv4Addr::new(198, 51, 100, 1))]), "members see another address");
        for bad in ["10.0.0.1", "192.168.0.1", "172.16.5.5", "100.64.0.1", "100.127.255.1", "127.0.0.1", "169.254.1.1", "0.0.0.0"] {
            assert!(!external_ok(bad.parse().unwrap(), &[]), "{bad}");
        }
    }

    #[test]
    fn the_linux_default_route_is_read() {
        let table = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\n\
                     eth0\t0001A8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\n\
                     eth0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\n";
        assert_eq!(parse_proc_route(table), Some(Ipv4Addr::new(192, 168, 1, 1)));
        assert_eq!(parse_proc_route("Iface\tDestination\tGateway\tFlags\n"), None);
    }

    #[tokio::test]
    async fn icmp_unreachable_is_no_answer_at_once() {
        // A closed port: the system reports ICMP unreachable on receive
        // (TL B1 on #646: no resend spin, no overflow).
        let closed = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let start = std::time::Instant::now();
        let got = pcp_natpmp(closed, Ipv4Addr::LOCALHOST, Proto::Tcp, 4100, 3600, None, None, Duration::from_secs(10)).await;
        assert_eq!(got, Err(Refusal::NoAnswer));
        assert!(start.elapsed() < Duration::from_secs(9), "waited out the budget: {:?}", start.elapsed());
    }

    #[test]
    fn granted_leases_are_capped_and_absurd_ones_refused() {
        let g = |secs| Granted { external: Ipv4Addr::new(203, 0, 113, 9), port: 1, lifetime: Duration::from_secs(secs), via: Via::Pcp, nonce: [0; 12] };
        assert_eq!(lease_ok(g(1800), 3600), Ok(g(1800)));
        assert_eq!(lease_ok(g(7200), 3600), Ok(g(3600)));
        assert_eq!(lease_ok(g(0), 3600), Err(Refusal::Refused));
        assert_eq!(lease_ok(g(100_000), 3600), Err(Refusal::Refused));
        assert_eq!(lease_ok(g(0), 0), Ok(g(0)), "a delete's answer");
    }

    #[tokio::test]
    async fn the_exchange_falls_back_to_natpmp_within_the_budget() {
        // A fake NAT-PMP-only gateway on loopback.
        let gw = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let at = gw.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0u8; 128];
            loop {
                let Ok((len, from)) = gw.recv_from(&mut buf).await else { return };
                let reply: Vec<u8> = match (len, buf[0], buf[1]) {
                    (PCP_LEN, 2, _) => vec![0, 129, 0, 1],
                    (2, 0, 0) => vec![0, 128, 0, 0, 0, 0, 0, 1, 203, 0, 113, 9],
                    (12, 0, 2) => {
                        let mut a = vec![0, 130, 0, 0, 0, 0, 0, 1];
                        a.extend_from_slice(&buf[4..6]);
                        a.extend_from_slice(&buf[6..8]);
                        a.extend_from_slice(&buf[8..12]);
                        a
                    }
                    _ => continue,
                };
                let _ = gw.send_to(&reply, from).await;
            }
        });
        let got = pcp_natpmp(at, Ipv4Addr::LOCALHOST, Proto::Tcp, 4100, 3600, None, None, BUDGET).await;
        assert_eq!(got, Ok(Granted { external: Ipv4Addr::new(203, 0, 113, 9), port: 4100, lifetime: LEASE, via: Via::NatPmp, nonce: [0; 12] }));
        // Nothing listening: no answer, within the budget.
        let silent = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let start = std::time::Instant::now();
        let got = pcp_natpmp(silent.local_addr().unwrap(), Ipv4Addr::LOCALHOST, Proto::Tcp, 4100, 3600, None, None, Duration::from_millis(600)).await;
        assert_eq!(got, Err(Refusal::NoAnswer));
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
