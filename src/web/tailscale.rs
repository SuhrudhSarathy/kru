//! This computer's place on the tailnet, as `tailscale status` tells it.

use std::net::IpAddr;
use std::process::{Command, Stdio};

use serde::Deserialize;

/// Where the `tailscale` program may be: on the `PATH`, or inside the macOS
/// app, which doesn't add it there.
const PROGRAMS: &[&str] = &[
    "tailscale",
    "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
];

#[derive(Debug, PartialEq, Eq)]
pub struct Tailnet {
    pub addresses: Vec<IpAddr>,
    /// The MagicDNS name, e.g. `laptop.tail1234.ts.net`.
    pub name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Status {
    backend_state: String,
    #[serde(rename = "Self")]
    this: Option<Node>,
}

#[derive(Deserialize)]
struct Node {
    #[serde(rename = "TailscaleIPs")]
    addresses: Option<Vec<IpAddr>>,
    #[serde(rename = "DNSName", default)]
    name: String,
}

/// Asks Tailscale for this computer's addresses. `None` if it isn't
/// installed or connected.
pub fn tailnet() -> Option<Tailnet> {
    let output = PROGRAMS.iter().find_map(|program| {
        Command::new(program)
            .args(["status", "--json", "--peers=false"])
            // Otherwise the macOS app may open its window instead.
            .env("TAILSCALE_BE_CLI", "1")
            .stdin(Stdio::null())
            .output()
            .ok()
    })?;
    parse(&output.stdout)
}

fn parse(status: &[u8]) -> Option<Tailnet> {
    let status: Status = serde_json::from_slice(status).ok()?;
    let this = status.this.filter(|_| status.backend_state == "Running")?;
    let addresses = this.addresses.filter(|all| !all.is_empty())?;
    let name = this.name.trim_end_matches('.').to_string();
    Some(Tailnet {
        addresses,
        name: Some(name).filter(|name| !name.is_empty()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_addresses_and_name_when_connected() {
        let status = r#"{"BackendState":"Running","Self":{
            "DNSName":"laptop.tail1234.ts.net.",
            "TailscaleIPs":["100.101.102.103","fd7a:115c:a1e0::1"]}}"#;
        let tailnet = parse(status.as_bytes()).unwrap();
        assert_eq!(tailnet.addresses.len(), 2);
        assert_eq!(tailnet.name.as_deref(), Some("laptop.tail1234.ts.net"));

        let stopped = r#"{"BackendState":"Stopped","Self":{"TailscaleIPs":null}}"#;
        assert_eq!(parse(stopped.as_bytes()), None);
        assert_eq!(parse(b""), None);
    }
}
