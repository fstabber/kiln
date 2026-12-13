//! The machine's Tailscale name and addresses, and a certificate for the name.
//!
//! `tailscale cert` gets a Let's Encrypt certificate for the machine's tailnet
//! name, so clients on the tailnet trust the server without pinning anything.
//! Tailscale keeps the certificate and renews it when it nears expiry; the
//! server asks again twice a day and serves whatever it gets.

use crate::sys;
use serde::Deserialize;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How often the certificate is asked for again.
pub const RENEW_EVERY: Duration = Duration::from_secs(12 * 60 * 60);
const STATUS_TIMEOUT: Duration = Duration::from_secs(10);
/// Issuing a certificate goes through Let's Encrypt, which can take a while.
const CERT_TIMEOUT: Duration = Duration::from_secs(120);

/// This machine on its tailnet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    /// Such as `box.tail1234.ts.net`.
    pub name: String,
    pub ips: Vec<IpAddr>,
    /// The tailnet can issue certificates for `name`.
    pub can_issue: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Status {
    backend_state: String,
    #[serde(rename = "Self")]
    me: Option<Peer>,
    #[serde(default)]
    cert_domains: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Peer {
    #[serde(rename = "DNSName", default)]
    dns_name: String,
    #[serde(rename = "TailscaleIPs", default)]
    tailscale_ips: Vec<IpAddr>,
}

/// This machine's name and addresses, from the running Tailscale.
pub fn node() -> Result<Node, String> {
    let output = sys::run("tailscale", &["status", "--json", "--peers=false"], STATUS_TIMEOUT)?;
    if !output.success {
        return Err(format!("`tailscale status` failed: {}", output.reason()));
    }
    parse(&output.stdout)
}

fn parse(json: &str) -> Result<Node, String> {
    let status: Status = serde_json::from_str(json).map_err(|e| format!("Unexpected `tailscale status` output: {e}"))?;
    if status.backend_state != "Running" {
        return Err(format!(
            "Tailscale is {}, not connected. Run `tailscale up`.",
            status.backend_state.to_lowercase()
        ));
    }
    let me = status.me.ok_or("`tailscale status` did not describe this machine.")?;
    let name = me.dns_name.trim_end_matches('.').to_string();
    if name.is_empty() {
        return Err("This machine has no tailnet name. Turn on MagicDNS in the Tailscale admin console.".into());
    }
    let can_issue = status.cert_domains.unwrap_or_default().contains(&name);
    Ok(Node { name, ips: me.tailscale_ips, can_issue })
}

/// Have Tailscale write a certificate for `node` into `dir`. Returns the
/// certificate and key files.
pub fn cert(node: &Node, dir: &Path) -> Result<(PathBuf, PathBuf), String> {
    if !node.can_issue {
        return Err(format!(
            "The tailnet does not issue certificates for {}. Turn on HTTPS certificates in the Tailscale \
             admin console (DNS → HTTPS Certificates).",
            node.name
        ));
    }
    crate::config::create_private_dir(dir).map_err(|e| format!("Could not make {}: {e}", dir.display()))?;
    let cert = dir.join("tailscale.crt");
    let key = dir.join("tailscale.key");
    let output = sys::run(
        "tailscale",
        &["cert", "--cert-file", &cert.to_string_lossy(), "--key-file", &key.to_string_lossy(), &node.name],
        CERT_TIMEOUT,
    )?;
    if !output.success {
        let reason = output.reason();
        let hint = if reason.contains("denied") || reason.contains("permission") || reason.contains("operator") {
            format!(
                " Let this account manage Tailscale with `sudo tailscale set --operator={}`, then try again.",
                sys::user_name()
            )
        } else {
            String::new()
        };
        return Err(format!("`tailscale cert` failed: {reason}.{hint}"));
    }
    Ok((cert, key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_gives_the_name_and_addresses() {
        let node = parse(r#"{"BackendState":"Running","Self":{"DNSName":"box.tail1.ts.net.","TailscaleIPs":["100.64.0.7","fd7a:115c:a1e0::7"]},
            "CertDomains":["box.tail1.ts.net"]}"#).unwrap();
        assert_eq!(node.name, "box.tail1.ts.net");
        assert_eq!(node.ips.len(), 2);
        assert!(node.can_issue);
        let stopped = parse(r#"{"BackendState":"Stopped","Self":null,"CertDomains":null}"#).unwrap_err();
        assert!(stopped.contains("tailscale up"), "{stopped}");
        let nameless = parse(r#"{"BackendState":"Running","Self":{"DNSName":"","TailscaleIPs":[]},"CertDomains":null}"#);
        assert!(nameless.unwrap_err().contains("MagicDNS"));
    }
}
