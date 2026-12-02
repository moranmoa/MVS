//! R1b-2: UPnP IGD port mapping, hand-written to the SL's conditions
//! (PM6–PM8 in `sec-lead-port-mapping.md`, `docs/design/relay-r1b-portmap.md`):
//! - discovery is SSDP on the LAN only: an M-SEARCH from our LAN address
//!   with TTL 1, answers accepted only from the default gateway, and a
//!   `LOCATION` whose host is that gateway (no other host, no redirect);
//! - the description and SOAP go over plain HTTP to that host only, capped
//!   at [`MAX_BODY`] and [`HTTP_FOR`]; parsing is a bounded tag scan, no XML
//!   library, no entities; only the control URL on the same host is used;
//! - a client only: no listener, no `SUBSCRIBE`, no inbound SSDP.
//! - the mapping: our own port, to our own LAN address, a 3600 s lease,
//!   the description "MVS"; routers that only take permanent leases
//!   (error 725) are refused, never mapped forever (PM4).
//! - SL U1/U2 on #646: `GetSpecificPortMappingEntry` first. A port held by
//!   another device or program is never mapped over (some routers would,
//!   silently), and only our own entry (our LAN address, "MVS") is ever
//!   deleted. Our leftover from before a restart is taken over the next
//!   time we map, or lapses within its lease; we don't contact the router
//!   just to clean up while not relaying (PM1).

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::portmap::{Granted, Proto, Refusal, Via};

const SSDP: SocketAddr = SocketAddr::V4(std::net::SocketAddrV4::new(Ipv4Addr::new(239, 255, 255, 250), 1900));
/// The largest description or SOAP answer read (PM7).
pub(crate) const MAX_BODY: usize = 64 * 1024;
/// How long one HTTP exchange may take (PM7).
const HTTP_FOR: Duration = Duration::from_secs(3);
/// How long SSDP answers are awaited.
const SEARCH_FOR: Duration = Duration::from_secs(2);
/// The lease asked for (PM4).
const LEASE: u32 = 3600;
/// Our mappings' description (PM4: how ours are told apart).
pub(crate) const DESCRIPTION: &str = "MVS";

const SERVICES: [&str; 3] = [
    "urn:schemas-upnp-org:service:WANIPConnection:2",
    "urn:schemas-upnp-org:service:WANIPConnection:1",
    "urn:schemas-upnp-org:service:WANPPPConnection:1",
];

/// The gateway's WAN connection service: where to send SOAP.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Service {
    pub host: SocketAddr,
    pub path: String,
    pub kind: &'static str,
}

/// A `http://host[:port]/path` URL whose host is exactly `gateway`
/// (PM6), and whose port is 80 or unprivileged; `None` otherwise.
pub(crate) fn gateway_url(url: &str, gateway: Ipv4Addr) -> Option<(SocketAddr, String)> {
    let rest = url.strip_prefix("http://")?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().ok()?),
        None => (authority, 80),
    };
    if host.parse::<Ipv4Addr>().ok()? != gateway || (port != 80 && port < 1024) {
        return None;
    }
    if path.len() > 512 || !path.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    Some((SocketAddr::from((gateway, port)), path.to_string()))
}

/// The `LOCATION` of an SSDP answer, if it is an IGD answer.
pub(crate) fn ssdp_location(answer: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(answer).ok()?;
    let mut lines = text.split("\r\n");
    if !lines.next()?.starts_with("HTTP/1.1 200") {
        return None;
    }
    let mut location = None;
    let mut igd = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "location" => location = Some(value.to_string()),
            "st" => igd = value.starts_with("urn:schemas-upnp-org:device:InternetGatewayDevice:"),
            _ => {}
        }
    }
    location.filter(|_| igd)
}

/// The text inside the first `<tag>…</tag>` of `xml` (any namespace
/// prefix), trimmed; no entities are expanded.
fn tag<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let mut from = 0;
    while let Some(i) = xml[from..].find('<') {
        let start = from + i + 1;
        let end = start + xml[start..].find('>')?;
        let name = &xml[start..end];
        let local = name.rsplit(':').next().unwrap_or(name);
        if local == tag {
            let body = end + 1;
            let close = body + xml[body..].find("</")?;
            return Some(xml[body..close].trim());
        }
        from = end;
    }
    None
}

/// The WAN connection service in a device description: its type and
/// control URL, which must be on the gateway (PM6, PM7).
pub(crate) fn service_of(description: &str, gateway: Ipv4Addr, location: SocketAddr) -> Option<Service> {
    for kind in SERVICES {
        let mut from = 0;
        while let Some(i) = description[from..].find("<service>") {
            let start = from + i;
            let end = start + description[start..].find("</service>")?;
            let block = &description[start..end];
            from = end;
            if tag(block, "serviceType") != Some(kind) {
                continue;
            }
            let control = tag(block, "controlURL")?;
            let (host, path) = if control.starts_with('/') {
                (location, control.to_string())
            } else {
                gateway_url(control, gateway)?
            };
            if path.len() > 512 || !path.bytes().all(|b| b.is_ascii_graphic()) {
                return None;
            }
            return Some(Service { host, path, kind });
        }
    }
    None
}

/// One HTTP/1.1 exchange with the gateway: status and body (at most
/// [`MAX_BODY`], plain or chunked), within [`HTTP_FOR`]. No redirects.
async fn http(to: SocketAddr, request: String) -> Option<(u16, String)> {
    tokio::time::timeout(HTTP_FOR, async {
        let mut stream = tokio::net::TcpStream::connect(to).await.ok()?;
        stream.write_all(request.as_bytes()).await.ok()?;
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = stream.read(&mut buf).await.ok()?;
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
            if raw.len() > MAX_BODY + 4096 {
                return None;
            }
        }
        parse_http(&raw)
    })
    .await
    .ok()?
}

/// Status and body of a whole HTTP answer; `None` if malformed or over the
/// cap.
pub(crate) fn parse_http(raw: &[u8]) -> Option<(u16, String)> {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..split]).ok()?;
    let mut body = &raw[split + 4..];
    let status: u16 = head.split(' ').nth(1)?.parse().ok()?;
    let chunked = head
        .split("\r\n")
        .any(|l| l.to_ascii_lowercase().starts_with("transfer-encoding:") && l.to_ascii_lowercase().contains("chunked"));
    let mut out = Vec::new();
    if chunked {
        loop {
            let line_end = body.windows(2).position(|w| w == b"\r\n")?;
            let size = usize::from_str_radix(std::str::from_utf8(&body[..line_end]).ok()?.split(';').next()?.trim(), 16).ok()?;
            body = &body[line_end + 2..];
            if size == 0 {
                break;
            }
            if size > body.len() || out.len() + size > MAX_BODY {
                return None;
            }
            out.extend_from_slice(&body[..size]);
            body = body.get(size + 2..)?;
        }
    } else {
        if body.len() > MAX_BODY {
            return None;
        }
        out.extend_from_slice(body);
    }
    Some((status, String::from_utf8(out).ok()?))
}

fn get(host: SocketAddr, path: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n")
}

fn soap(service: &Service, action: &str, args: &[(&str, String)]) -> String {
    let fields: String = args.iter().map(|(k, v)| format!("<{k}>{v}</{k}>")).collect();
    let body = format!(
        "<?xml version=\"1.0\"?><s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body><u:{action} xmlns:u=\"{kind}\">{fields}\
         </u:{action}></s:Body></s:Envelope>",
        kind = service.kind
    );
    format!(
        "POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: text/xml; charset=\"utf-8\"\r\n\
         SOAPAction: \"{kind}#{action}\"\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{body}",
        path = service.path,
        host = service.host,
        kind = service.kind,
        len = body.len()
    )
}

/// SSDP: the gateway's description URL, asked from `client` (our LAN
/// address) with TTL 1; only an answer from `gateway` counts (PM6).
async fn discover(gateway: Ipv4Addr, client: Ipv4Addr) -> Option<(SocketAddr, String)> {
    let socket = tokio::net::UdpSocket::bind((client, 0)).await.ok()?;
    socket.set_multicast_ttl_v4(1).ok()?;
    let search = "M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 1\r\n\
                  ST: urn:schemas-upnp-org:device:InternetGatewayDevice:1\r\n\r\n";
    socket.send_to(search.as_bytes(), SSDP).await.ok()?;
    let deadline = tokio::time::Instant::now() + SEARCH_FOR;
    let mut buf = [0u8; 2048];
    while let Ok(Ok((len, from))) = tokio::time::timeout_at(deadline, socket.recv_from(&mut buf)).await {
        if from.ip() != std::net::IpAddr::V4(gateway) {
            continue;
        }
        if let Some(url) = ssdp_location(&buf[..len]).and_then(|l| gateway_url(&l, gateway)) {
            return Some(url);
        }
    }
    None
}

/// The gateway's WAN connection service, from its description.
pub(crate) async fn service_at(gateway: Ipv4Addr, location: (SocketAddr, String)) -> Option<Service> {
    let (host, path) = location;
    let (status, description) = http(host, get(host, &path)).await?;
    if status != 200 {
        return None;
    }
    service_of(&description, gateway, host)
}

/// Maps (or with `lifetime` 0 deletes) `port` through `service`.
/// Who holds `port` on the router now (SL U1/U2 on #646).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Holder {
    /// No mapping on that port.
    Free,
    /// Ours: our LAN address and our description.
    Us,
    /// Someone else's (another device, or another program).
    Other,
}

/// `GetSpecificPortMappingEntry`: is `port` free, ours or another's? A
/// "no such entry" fault (714) is free; any other failure is `None`.
pub(crate) async fn holder(service: &Service, client: Ipv4Addr, protocol: &str, port: u16) -> Option<Holder> {
    let args = [("NewRemoteHost", String::new()), ("NewExternalPort", port.to_string()), ("NewProtocol", protocol.to_string())];
    let (status, body) = http(service.host, soap(service, "GetSpecificPortMappingEntry", &args)).await?;
    if status != 200 {
        return (tag(&body, "errorCode") == Some("714")).then_some(Holder::Free);
    }
    let ours = tag(&body, "NewInternalClient") == Some(client.to_string().as_str())
        && tag(&body, "NewPortMappingDescription") == Some(DESCRIPTION);
    Some(if ours { Holder::Us } else { Holder::Other })
}

pub(crate) async fn map_with(service: &Service, client: Ipv4Addr, proto: Proto, port: u16, lifetime: u32) -> Result<Granted, Refusal> {
    let protocol = match proto {
        Proto::Tcp => "TCP",
        Proto::Udp => "UDP",
    }
    .to_string();
    let held = holder(service, client, &protocol, port).await;
    if lifetime == 0 {
        // U2: only our own entry is ever deleted; none, or another's, is
        // left alone (nothing of ours to remove).
        if held != Some(Holder::Us) {
            return Ok(Granted { external: Ipv4Addr::UNSPECIFIED, port, lifetime: Duration::ZERO, via: Via::Upnp, nonce: [0; 12] });
        }
        let args = [("NewRemoteHost", String::new()), ("NewExternalPort", port.to_string()), ("NewProtocol", protocol)];
        let (status, _) = http(service.host, soap(service, "DeletePortMapping", &args)).await.ok_or(Refusal::NoAnswer)?;
        return if status == 200 {
            Ok(Granted { external: Ipv4Addr::UNSPECIFIED, port, lifetime: Duration::ZERO, via: Via::Upnp, nonce: [0; 12] })
        } else {
            Err(Refusal::Refused)
        };
    }
    // U1: another's mapping on that port is never overwritten (some routers
    // would, silently); an unknown answer is a refusal too.
    match held {
        Some(Holder::Free | Holder::Us) => {}
        Some(Holder::Other) | None => return Err(Refusal::Refused),
    }
    let (status, body) =
        http(service.host, soap(service, "GetExternalIPAddress", &[])).await.ok_or(Refusal::NoAnswer)?;
    if status != 200 {
        return Err(Refusal::Refused);
    }
    let external: Ipv4Addr = tag(&body, "NewExternalIPAddress").and_then(|ip| ip.parse().ok()).ok_or(Refusal::Refused)?;
    let args = [
        ("NewRemoteHost", String::new()),
        ("NewExternalPort", port.to_string()),
        ("NewProtocol", protocol),
        ("NewInternalPort", port.to_string()),
        ("NewInternalClient", client.to_string()),
        ("NewEnabled", "1".to_string()),
        ("NewPortMappingDescription", DESCRIPTION.to_string()),
        ("NewLeaseDuration", LEASE.min(lifetime).to_string()),
    ];
    let (status, _) = http(service.host, soap(service, "AddPortMapping", &args)).await.ok_or(Refusal::NoAnswer)?;
    if status != 200 {
        // Includes 725 (only permanent leases): never mapped forever (PM4).
        return Err(Refusal::Refused);
    }
    Ok(Granted { external, port, lifetime: Duration::from_secs(LEASE.min(lifetime).into()), via: Via::Upnp, nonce: [0; 12] })
}

/// The whole UPnP path: discover, read the description, then map or
/// delete. `NoAnswer` when there is no IGD on this LAN.
pub(crate) async fn exchange(gateway: Ipv4Addr, client: Ipv4Addr, proto: Proto, port: u16, lifetime: u32) -> Result<Granted, Refusal> {
    let location = discover(gateway, client).await.ok_or(Refusal::NoAnswer)?;
    let service = service_at(gateway, location).await.ok_or(Refusal::NoAnswer)?;
    map_with(&service, client, proto, port, lifetime).await
}

#[cfg(test)]
mod tests {
    use super::*;

    const GW: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 1);

    #[test]
    fn only_the_gateways_own_urls_are_followed() {
        assert_eq!(
            gateway_url("http://192.168.1.1:49152/desc.xml", GW),
            Some((SocketAddr::from((GW, 49152)), "/desc.xml".into()))
        );
        assert_eq!(gateway_url("http://192.168.1.1/x", GW).map(|(a, _)| a.port()), Some(80));
        for bad in [
            "http://192.168.1.2:49152/desc.xml", // another LAN host
            "http://203.0.113.5:49152/desc.xml", // the internet
            "http://router.local:49152/desc.xml", // a name
            "https://192.168.1.1:49152/desc.xml", // not plain HTTP
            "http://192.168.1.1:22/desc.xml",     // an odd privileged port
            "http://192.168.1.1:49152/a b",       // junk in the path
        ] {
            assert_eq!(gateway_url(bad, GW), None, "{bad}");
        }
    }

    #[test]
    fn ssdp_answers_are_read_strictly() {
        let ok = b"HTTP/1.1 200 OK\r\nST: urn:schemas-upnp-org:device:InternetGatewayDevice:1\r\nLOCATION: http://192.168.1.1:5000/rootDesc.xml\r\n\r\n";
        assert_eq!(ssdp_location(ok).as_deref(), Some("http://192.168.1.1:5000/rootDesc.xml"));
        let not_igd = b"HTTP/1.1 200 OK\r\nST: upnp:rootdevice\r\nLOCATION: http://192.168.1.1:5000/x\r\n\r\n";
        assert_eq!(ssdp_location(not_igd), None);
        assert_eq!(ssdp_location(b"NOTIFY * HTTP/1.1\r\n\r\n"), None);
    }

    #[test]
    fn the_wan_service_is_found_and_kept_on_the_gateway() {
        let at = SocketAddr::from((GW, 5000));
        let desc = "<root><device><serviceList><service><serviceType>urn:schemas-upnp-org:service:Layer3Forwarding:1</serviceType>\
                    <controlURL>/l3f</controlURL></service><service><serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</serviceType>\
                    <controlURL>/ctl/IPConn</controlURL></service></serviceList></device></root>";
        let s = service_of(desc, GW, at).unwrap();
        assert_eq!((s.host, s.path.as_str(), s.kind), (at, "/ctl/IPConn", SERVICES[1]));
        let elsewhere = desc.replace("/ctl/IPConn", "http://198.51.100.7/ctl");
        assert_eq!(service_of(&elsewhere, GW, at), None, "a control URL off the gateway");
        assert_eq!(service_of("<root/>", GW, at), None);
    }

    #[test]
    fn http_answers_are_capped_and_chunks_joined() {
        assert_eq!(parse_http(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi"), Some((200, "hi".into())));
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhi\r\n3\r\n th\r\n0\r\n\r\n";
        assert_eq!(parse_http(chunked), Some((200, "hi th".into())));
        let mut big = b"HTTP/1.1 200 OK\r\n\r\n".to_vec();
        big.resize(big.len() + MAX_BODY + 1, b'x');
        assert_eq!(parse_http(&big), None, "over the cap");
        assert_eq!(parse_http(b"garbage"), None);
    }

    /// A fake IGD on loopback: description, external address, add and
    /// delete; `add_status` is what AddPortMapping answers.
    async fn fake_igd(add_status: u16) -> (SocketAddr, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        fake_igd_held(add_status, None).await
    }

    /// The fake IGD, with the port already held by (client, description).
    async fn fake_igd_held(
        add_status: u16,
        held: Option<(&'static str, &'static str)>,
    ) -> (SocketAddr, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let seen: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
        let log = seen.clone();
        let mut holder: Option<(String, String)> = held.map(|(c, d)| (c.to_string(), d.to_string()));
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else { return };
                let mut buf = vec![0u8; 8192];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let (status, body) = if req.starts_with("GET /desc.xml") {
                    (200, "<root><service><serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</serviceType><controlURL>/ctl</controlURL></service></root>".to_string())
                } else if req.contains("#GetExternalIPAddress") {
                    (200, "<s:Envelope><s:Body><u:R><NewExternalIPAddress>203.0.113.9</NewExternalIPAddress></u:R></s:Body></s:Envelope>".to_string())
                } else if req.contains("#GetSpecificPortMappingEntry") {
                    match &holder {
                        Some((client, desc)) => (200, format!(
                            "<s:Envelope><s:Body><u:R><NewInternalClient>{client}</NewInternalClient>\
                             <NewPortMappingDescription>{desc}</NewPortMappingDescription></u:R></s:Body></s:Envelope>"
                        )),
                        None => (500, "<s:Envelope><s:Body><s:Fault><detail><UPnPError><errorCode>714</errorCode></UPnPError></detail></s:Fault></s:Body></s:Envelope>".to_string()),
                    }
                } else if req.contains("#AddPortMapping") {
                    log.lock().unwrap().push(req.clone());
                    if add_status == 200 {
                        holder = Some((tag(&req, "NewInternalClient").unwrap_or("").to_string(), DESCRIPTION.to_string()));
                    }
                    (add_status, String::new())
                } else if req.contains("#DeletePortMapping") {
                    log.lock().unwrap().push(req.clone());
                    holder = None;
                    (200, String::new())
                } else {
                    (404, String::new())
                };
                let answer = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                let _ = s.write_all(answer.as_bytes()).await;
            }
        });
        (at, seen)
    }

    #[tokio::test]
    async fn maps_and_deletes_through_a_fake_igd() {
        let (at, seen) = fake_igd(200).await;
        let gw = Ipv4Addr::LOCALHOST;
        let service = service_at(gw, (at, "/desc.xml".into())).await.expect("the WAN service");
        let lan = Ipv4Addr::new(192, 168, 1, 5);
        let got = map_with(&service, lan, Proto::Tcp, 4100, 3600).await.unwrap();
        assert_eq!((got.external, got.port, got.lifetime, got.via), (Ipv4Addr::new(203, 0, 113, 9), 4100, Duration::from_secs(3600), Via::Upnp));
        let add = seen.lock().unwrap()[0].clone();
        for want in ["<NewInternalClient>192.168.1.5<", "<NewLeaseDuration>3600<", "<NewPortMappingDescription>MVS<", "<NewProtocol>TCP<"] {
            assert!(add.contains(want), "{want} missing in {add}");
        }
        map_with(&service, lan, Proto::Tcp, 4100, 0).await.unwrap();
        assert!(seen.lock().unwrap()[1].contains("#DeletePortMapping"));
        // A router that only takes permanent leases (725): refused, never 0.
        let (at, seen) = fake_igd(500).await;
        let service = service_at(gw, (at, "/desc.xml".into())).await.unwrap();
        assert_eq!(map_with(&service, lan, Proto::Tcp, 4100, 3600).await, Err(Refusal::Refused));
        assert_eq!(seen.lock().unwrap().len(), 1, "no second try with a permanent lease");
    }

    /// SL U1/U2 on #646: another's mapping on the port is never overwritten
    /// nor deleted; only our own (our LAN address and "MVS") is.
    #[tokio::test]
    async fn only_our_own_mapping_is_made_over_or_deleted() {
        let gw = Ipv4Addr::LOCALHOST;
        let lan = Ipv4Addr::new(192, 168, 1, 5);
        // Another device holds the port: refused, nothing sent.
        let (at, seen) = fake_igd_held(200, Some(("192.168.1.9", "Game console"))).await;
        let service = service_at(gw, (at, "/desc.xml".into())).await.unwrap();
        assert_eq!(map_with(&service, lan, Proto::Tcp, 4100, 3600).await, Err(Refusal::Refused));
        assert!(map_with(&service, lan, Proto::Tcp, 4100, 0).await.is_ok(), "a delete of nothing of ours");
        assert!(seen.lock().unwrap().is_empty(), "touched another's mapping: {:?}", seen.lock().unwrap());
        // Our address, but another program's description: left alone too.
        let (at, seen) = fake_igd_held(200, Some(("192.168.1.5", "Some app"))).await;
        let service = service_at(gw, (at, "/desc.xml".into())).await.unwrap();
        assert_eq!(map_with(&service, lan, Proto::Tcp, 4100, 3600).await, Err(Refusal::Refused));
        assert!(map_with(&service, lan, Proto::Tcp, 4100, 0).await.is_ok());
        assert!(seen.lock().unwrap().is_empty());
        // Our own leftover (a restart): taken over, then deleted.
        let (at, seen) = fake_igd_held(200, Some(("192.168.1.5", "MVS"))).await;
        let service = service_at(gw, (at, "/desc.xml".into())).await.unwrap();
        assert!(map_with(&service, lan, Proto::Tcp, 4100, 3600).await.is_ok());
        assert!(map_with(&service, lan, Proto::Tcp, 4100, 0).await.is_ok());
        let seen = seen.lock().unwrap();
        assert!(seen[0].contains("#AddPortMapping") && seen[1].contains("#DeletePortMapping"), "{seen:?}");
    }
}
