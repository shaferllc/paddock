//! Phone/device testing helpers: pick the Mac's LAN address, build the iOS
//! `.mobileconfig` that installs the local CA, and render QR codes.
//!
//! Everything here is pure (no sockets bound, no daemon state) so it can be unit
//! tested with fake interface lists and fixed certificates. The LAN-facing server
//! that uses it lives in `paddockd::device`.

use std::net::Ipv4Addr;

/// One IPv4 address on one network interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Iface {
    pub name: String,
    pub ip: Ipv4Addr,
    pub up: bool,
}

/// Interface-name prefixes that are never "the LAN": tunnels, VM/container
/// bridges, Apple peer-to-peer radios and the loopback.
const SKIP_PREFIXES: &[&str] = &[
    "lo",
    "utun",
    "tun",
    "tap",
    "awdl",
    "llw",
    "bridge",
    "docker",
    "podman",
    "cni-",
    "veth",
    "br-",
    "vmnet",
    "vboxnet",
    "virbr",
    "tailscale",
    "zt",
    "ppp",
    "gif",
    "stf",
    "anpi",
    "ap",
    "wg",
];

/// Whether `ip` is an RFC 1918 private address (what a home/office LAN uses).
/// CGNAT (100.64/10, Tailscale), link-local and loopback are deliberately not.
pub fn is_private_lan(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 10 || (o[0] == 172 && (16..=31).contains(&o[1])) || (o[0] == 192 && o[1] == 168)
}

fn name_rank(name: &str) -> u8 {
    // Lower is better. Wi-Fi/Ethernet on macOS are en*, on Linux eth*/wlan*/enp*/wlp*.
    match name {
        "en0" => 0,
        n if n.starts_with("en") => 1,
        n if n.starts_with("eth") || n.starts_with("wl") => 2,
        _ => 3,
    }
}

/// Choose the address a phone on the same Wi-Fi would use to reach this machine.
///
/// Candidates must be up, RFC 1918, and not on a tunnel/VM/bridge interface.
/// Among those the primary Wi-Fi/Ethernet name wins, then 192.168 over 10. over
/// 172.16/12. Returns `None` rather than guessing when nothing qualifies.
pub fn pick_lan_ip(ifaces: &[Iface]) -> Option<Ipv4Addr> {
    ifaces
        .iter()
        .filter(|i| i.up && is_private_lan(i.ip))
        .filter(|i| !SKIP_PREFIXES.iter().any(|p| i.name.starts_with(p)))
        .min_by_key(|i| {
            let o = i.ip.octets();
            let ip_rank = if o[0] == 192 {
                0
            } else if o[0] == 10 {
                1
            } else {
                2
            };
            (name_rank(&i.name), ip_rank)
        })
        .map(|i| i.ip)
}

/// Parse BSD/macOS `ifconfig` output.
pub fn parse_ifconfig(text: &str) -> Vec<Iface> {
    let mut out = Vec::new();
    let mut name = String::new();
    let mut up = false;
    for line in text.lines() {
        if !line.starts_with(char::is_whitespace) && line.contains(':') {
            let (n, rest) = line.split_once(':').unwrap_or((line, ""));
            name = n.trim().to_string();
            // "flags=8863<UP,BROADCAST,...>"
            up = rest
                .split('<')
                .nth(1)
                .and_then(|f| f.split('>').next())
                .map(|f| f.split(',').any(|x| x == "UP"))
                .unwrap_or(false);
        } else if let Some(rest) = line.trim().strip_prefix("inet ") {
            if let Some(ip) = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<Ipv4Addr>().ok())
            {
                out.push(Iface {
                    name: name.clone(),
                    ip,
                    up,
                });
            }
        }
    }
    out
}

/// Parse Linux `ip -o -4 addr show` output (`2: eth0    inet 192.168.1.5/24 ...`).
pub fn parse_ip_addr(text: &str) -> Vec<Iface> {
    text.lines()
        .filter_map(|line| {
            let mut it = line.split_whitespace();
            it.next()?; // index
            let name = it.next()?.trim_end_matches(':').to_string();
            if it.next()? != "inet" {
                return None;
            }
            let ip = it.next()?.split('/').next()?.parse().ok()?;
            Some(Iface { name, ip, up: true })
        })
        .collect()
}

/// Best-effort LAN IPv4 for this machine. `PADDOCK_LAN_IP` overrides detection
/// (it must still be a private LAN address, so it can never widen the bind to
/// `0.0.0.0`).
pub fn detect_lan_ip() -> Option<Ipv4Addr> {
    if let Some(ip) = crate::env::var("PADDOCK_LAN_IP").and_then(|s| s.parse::<Ipv4Addr>().ok()) {
        return is_private_lan(ip).then_some(ip);
    }
    #[cfg(unix)]
    {
        type Parser = fn(&str) -> Vec<Iface>;
        let attempts: [(&str, &[&str], Parser); 2] = [
            ("/sbin/ifconfig", &[], parse_ifconfig),
            ("ip", &["-o", "-4", "addr", "show"], parse_ip_addr),
        ];
        for (cmd, args, parse) in attempts {
            if let Ok(o) = std::process::Command::new(cmd).args(args).output() {
                if let Some(ip) = pick_lan_ip(&parse(&String::from_utf8_lossy(&o.stdout))) {
                    return Some(ip);
                }
            }
        }
    }
    // Fallback: ask the kernel which source address it would use for an outbound
    // route. UDP connect sends nothing.
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("192.0.2.1:9").ok()?;
    match sock.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(ip) if is_private_lan(ip) => Some(ip),
        _ => None,
    }
}

/// The PEM `CERTIFICATE` blocks of `pem`, and nothing else. `None` when the input
/// has no certificate or contains any private-key material — so a mixed file can
/// never leak a key through the device helper.
pub fn public_certs_only(pem: &str) -> Option<String> {
    if pem.contains("PRIVATE KEY") {
        return None;
    }
    let mut out = String::new();
    let mut inside = false;
    for line in pem.lines() {
        let l = line.trim();
        if l == "-----BEGIN CERTIFICATE-----" {
            inside = true;
        }
        if inside {
            out.push_str(l);
            out.push('\n');
        }
        if l == "-----END CERTIFICATE-----" {
            inside = false;
        }
    }
    (!out.is_empty() && !inside).then_some(out)
}

/// Base64 body of the first certificate in a PEM (this *is* the DER, base64'd,
/// which is what a plist `<data>` element holds).
pub fn cert_base64(pem: &str) -> Option<String> {
    let pem = public_certs_only(pem)?;
    let body: String = pem
        .lines()
        .skip(1)
        .take_while(|l| !l.starts_with("-----END"))
        .collect();
    (!body.is_empty()).then_some(body)
}

/// A stable UUID-shaped string derived from `seed` (FNV-1a, two lanes). Not a
/// security primitive — it only has to be deterministic and distinct per CA.
fn uuid_from(seed: &str, salt: u8) -> String {
    let mut h = [0xcbf29ce484222325u64, 0x84222325cbf29ce4u64];
    for (lane, hv) in h.iter_mut().enumerate() {
        for b in [salt, lane as u8].iter().chain(seed.as_bytes()) {
            *hv ^= *b as u64;
            *hv = hv.wrapping_mul(0x100000001b3);
        }
    }
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&h[0].to_be_bytes());
    b[8..].copy_from_slice(&h[1].to_be_bytes());
    b[6] = (b[6] & 0x0f) | 0x50; // version 5-shaped (name-based)
    b[8] = (b[8] & 0x3f) | 0x80; // RFC 4122 variant
    let x: String = b.iter().map(|v| format!("{v:02X}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &x[0..8],
        &x[8..12],
        &x[12..16],
        &x[16..20],
        &x[20..32]
    )
}

/// The iOS/macOS configuration profile that installs `ca_pem` as a root
/// certificate: a top-level `Configuration` payload wrapping one
/// `com.apple.security.root` payload whose `PayloadContent` is the base64 DER.
/// Output is a pure function of the certificate (deterministic UUIDs).
///
/// After installing the profile iOS still requires the user to enable full
/// trust under Settings > General > About > Certificate Trust Settings.
pub fn mobileconfig(ca_pem: &str) -> Option<String> {
    let b64 = cert_base64(ca_pem)?;
    let outer = uuid_from(&b64, 1);
    let inner = uuid_from(&b64, 2);
    // Wrap the base64 at 64 columns like Apple-generated profiles.
    let wrapped: Vec<&str> = b64
        .as_bytes()
        .chunks(64)
        .map(|c| std::str::from_utf8(c).unwrap_or(""))
        .collect();
    let data = wrapped.join("\n\t\t\t");
    Some(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>PayloadContent</key>
	<array>
		<dict>
			<key>PayloadCertificateFileName</key>
			<string>paddock-local-ca.cer</string>
			<key>PayloadContent</key>
			<data>
			{data}
			</data>
			<key>PayloadDescription</key>
			<string>Trusts the Paddock local development CA.</string>
			<key>PayloadDisplayName</key>
			<string>Paddock Local CA</string>
			<key>PayloadIdentifier</key>
			<string>io.paddock.local-ca.cert.{inner}</string>
			<key>PayloadType</key>
			<string>com.apple.security.root</string>
			<key>PayloadUUID</key>
			<string>{inner}</string>
			<key>PayloadVersion</key>
			<integer>1</integer>
		</dict>
	</array>
	<key>PayloadDescription</key>
	<string>Installs the Paddock local CA so https://*.test sites are trusted on this device.</string>
	<key>PayloadDisplayName</key>
	<string>Paddock Local CA</string>
	<key>PayloadIdentifier</key>
	<string>io.paddock.local-ca.{outer}</string>
	<key>PayloadOrganization</key>
	<string>Paddock</string>
	<key>PayloadRemovalDisallowed</key>
	<false/>
	<key>PayloadType</key>
	<string>Configuration</string>
	<key>PayloadUUID</key>
	<string>{outer}</string>
	<key>PayloadVersion</key>
	<integer>1</integer>
</dict>
</plist>
"#
    ))
}

/// QR code as a standalone SVG document.
pub fn qr_svg(text: &str) -> Option<String> {
    let code = qrcode::QrCode::new(text.as_bytes()).ok()?;
    Some(
        code.render::<qrcode::render::svg::Color>()
            .min_dimensions(240, 240)
            .quiet_zone(true)
            .build(),
    )
}

/// QR code for a terminal: two module rows per text line using half-block
/// characters. Dark modules are drawn as the terminal's dark cell and light
/// modules (and the 2-module quiet zone) as full light blocks, so the code has
/// real contrast whatever the terminal theme.
pub fn qr_text(text: &str) -> Option<String> {
    let code = qrcode::QrCode::new(text.as_bytes()).ok()?;
    let w = code.width();
    let dark = |x: i64, y: i64| -> bool {
        x >= 0
            && y >= 0
            && (x as usize) < w
            && (y as usize) < w
            && code[(x as usize, y as usize)] == qrcode::Color::Dark
    };
    let q = 2i64;
    let mut out = String::new();
    let mut y = -q;
    while y < w as i64 + q {
        for x in -q..w as i64 + q {
            let (top, bot) = (dark(x, y), dark(x, y + 1));
            out.push_str(match (top, bot) {
                (true, true) => " ",
                (true, false) => "\u{2584}",
                (false, true) => "\u{2580}",
                (false, false) => "\u{2588}",
            });
        }
        out.push('\n');
        y += 2;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn i(name: &str, ip: &str, up: bool) -> Iface {
        Iface {
            name: name.into(),
            ip: ip.parse().unwrap(),
            up,
        }
    }

    #[test]
    fn prefers_wifi_over_tunnels_vms_and_cgnat() {
        let ifs = [
            i("lo0", "127.0.0.1", true),
            i("utun3", "10.8.0.2", true),
            i("bridge100", "192.168.64.1", true),
            i("utun4", "100.101.102.103", true),
            i("en5", "10.0.0.7", true),
            i("en0", "192.168.1.20", true),
            i("docker0", "172.17.0.1", true),
        ];
        assert_eq!(pick_lan_ip(&ifs), Some("192.168.1.20".parse().unwrap()));
    }

    #[test]
    fn ignores_down_link_local_and_public() {
        let ifs = [
            i("en0", "192.168.1.20", false),
            i("en1", "169.254.3.4", true),
            i("en2", "8.8.8.8", true),
        ];
        assert_eq!(pick_lan_ip(&ifs), None);
        assert_eq!(pick_lan_ip(&[]), None);
    }

    #[test]
    fn falls_back_through_name_then_ip_rank() {
        let ifs = [i("eth0", "172.20.0.5", true), i("en3", "10.1.1.1", true)];
        assert_eq!(pick_lan_ip(&ifs), Some("10.1.1.1".parse().unwrap()));
        let ifs = [i("en4", "10.1.1.1", true), i("en4", "192.168.5.5", true)];
        assert_eq!(pick_lan_ip(&ifs), Some("192.168.5.5".parse().unwrap()));
    }

    #[test]
    fn parses_macos_ifconfig() {
        let t = "lo0: flags=8049<UP,LOOPBACK,RUNNING,MULTICAST> mtu 16384\n\tinet 127.0.0.1 netmask 0xff000000\n\tinet6 ::1 prefixlen 128\nen0: flags=8863<UP,BROADCAST,SMART,RUNNING,SIMPLEX,MULTICAST> mtu 1500\n\tether aa:bb\n\tinet 192.168.1.20 netmask 0xffffff00 broadcast 192.168.1.255\nen1: flags=8822<BROADCAST,SMART,SIMPLEX,MULTICAST> mtu 1500\n\tinet 10.9.9.9 netmask 0xff000000\n";
        let v = parse_ifconfig(t);
        assert_eq!(v.len(), 3);
        assert!(v[1].up && v[1].name == "en0");
        assert!(!v[2].up);
        assert_eq!(pick_lan_ip(&v), Some("192.168.1.20".parse().unwrap()));
    }

    #[test]
    fn parses_linux_ip_addr() {
        let t = "1: lo    inet 127.0.0.1/8 scope host lo\n2: eth0    inet 10.0.0.4/24 brd 10.0.0.255 scope global eth0\n3: docker0    inet 172.17.0.1/16 scope global docker0\n";
        let v = parse_ip_addr(t);
        assert_eq!(v.len(), 3);
        assert_eq!(pick_lan_ip(&v), Some("10.0.0.4".parse().unwrap()));
    }

    const PEM: &str = "-----BEGIN CERTIFICATE-----\nMIIBszCCAVmgAwIBAgIUQ0FGRQ==\nabcd\n-----END CERTIFICATE-----\n";

    #[test]
    fn never_exposes_key_material() {
        assert!(public_certs_only(PEM).is_some());
        let mixed = format!("{PEM}-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n");
        assert_eq!(public_certs_only(&mixed), None);
        assert_eq!(mobileconfig(&mixed), None);
        assert_eq!(public_certs_only("garbage"), None);
        assert_eq!(
            public_certs_only("-----BEGIN CERTIFICATE-----\nAAA\n"),
            None
        );
    }

    #[test]
    fn mobileconfig_snapshot() {
        let m = mobileconfig(PEM).unwrap();
        assert_eq!(m, mobileconfig(PEM).unwrap(), "deterministic");
        assert!(m.contains("<string>com.apple.security.root</string>"));
        assert!(m.contains("<string>Configuration</string>"));
        assert!(m.contains("MIIBszCCAVmgAwIBAgIUQ0FGRQ==abcd"));
        assert!(m.contains("<key>PayloadRemovalDisallowed</key>\n\t<false/>"));
        let outer = uuid_from("MIIBszCCAVmgAwIBAgIUQ0FGRQ==abcd", 1);
        assert!(m.contains(&format!("<string>{outer}</string>")));
        assert_eq!(outer, "BA688FB5-CF31-5B65-A0C7-2B04438CD2F7");
    }

    #[test]
    fn qr_renders_svg_and_text() {
        let svg = qr_svg("http://192.168.1.20:8765/").unwrap();
        assert!(svg.starts_with("<?xml") && svg.contains("<svg"));
        let t = qr_text("http://192.168.1.20:8765/").unwrap();
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(lines.len(), 15);
        assert!(lines.iter().all(|l| l.chars().count() == 29));
        assert_eq!(t, qr_text("http://192.168.1.20:8765/").unwrap());
    }
}
