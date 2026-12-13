//! Pairing links and the QR codes that carry them.
//!
//! A link holds everything a client needs to pair: the code, every route to
//! the server, and the fingerprint of its certificate, as
//! `kiln://pair?name=box&code=ABCDE-FGHJK&fingerprint=AB:CD:…&route=https%3A%2F%2F…`.
//! It is as good as the code for its ten minutes, so treat it like a password.

use kiln_core::remote::{ServerInfo, PAIR_LINK_PREFIX};

pub fn link(info: &ServerInfo, code: &str) -> String {
    let mut link = format!("{PAIR_LINK_PREFIX}?name={}&code={}", encode(&info.name), encode(code));
    if !info.fingerprint.is_empty() {
        link.push_str(&format!("&fingerprint={}", encode(&info.fingerprint)));
    }
    for route in &info.routes {
        link.push_str(&format!("&route={}", encode(&route.url)));
    }
    for route in info.routes.iter().filter(|route| route.trusted) {
        link.push_str(&format!("&trusted_route={}", encode(&route.url)));
    }
    link
}

/// Percent-encode everything but unreserved characters.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b':' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// `text` as a QR code drawn with block characters, two rows per line, for a terminal.
pub fn qr(text: &str) -> Option<String> {
    let code = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::L).ok()?;
    Some(
        code.render::<qrcode::render::unicode::Dense1x2>()
            .dark_color(qrcode::render::unicode::Dense1x2::Light)
            .light_color(qrcode::render::unicode::Dense1x2::Dark)
            .quiet_zone(true)
            .build(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_core::remote::{Route, RouteKind};

    #[test]
    fn a_link_carries_the_code_routes_and_fingerprint() {
        let info = ServerInfo {
            name: "my box".into(),
            version: "1".into(),
            routes: vec![
                Route { kind: RouteKind::Lan, url: "https://192.168.1.2:7443".into(), trusted: false },
                Route { kind: RouteKind::Tailscale, url: "https://box.ts.net:7443".into(), trusted: true },
            ],
            fingerprint: "AB:CD".into(),
        };
        assert_eq!(
            link(&info, "ABCDE-FGHJK"),
            "kiln://pair?name=my%20box&code=ABCDE-FGHJK&fingerprint=AB:CD\
             &route=https:%2F%2F192.168.1.2:7443&route=https:%2F%2Fbox.ts.net:7443\
             &trusted_route=https:%2F%2Fbox.ts.net:7443"
        );
        assert!(qr(&link(&info, "ABCDE-FGHJK")).unwrap().lines().count() > 10);
    }
}
