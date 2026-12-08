//! Finds hosts on the LAN over mDNS.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use mdns_sd::{ServiceDaemon, ServiceEvent};
use periscope_core::SERVICE_TYPE;
use periscope_core::identity::Fingerprint;
use periscope_core::trust::TrustStore;

pub struct Host {
    pub name: String,
    pub addr: SocketAddr,
    /// Whether the host announces a fingerprint this viewer has paired with.
    /// A hint for choosing; the TLS check after connecting decides.
    pub paired: bool,
}

/// Browses for `wait` and returns a host, paired ones first. Lists them all
/// when there are several, so the user can pick one by address next time.
pub fn find_host(wait: Duration, trusted: &TrustStore) -> anyhow::Result<Host> {
    let mdns = ServiceDaemon::new().context("could not start mDNS")?;
    let events = mdns.browse(SERVICE_TYPE).context("could not browse mDNS")?;
    let deadline = Instant::now() + wait;
    let mut hosts: Vec<Host> = Vec::new();

    while let Ok(event) = events.recv_deadline(deadline) {
        if let ServiceEvent::ServiceResolved(service) = event {
            let name = mdns_sd::instance_name_unescaped(&service.fullname)
                .trim_end_matches(&format!(".{SERVICE_TYPE}"))
                .to_string();
            let ip = service
                .addresses
                .iter()
                .map(|ip| ip.to_ip_addr())
                .find(|ip| ip.is_ipv4());
            let paired = service
                .txt_properties
                .get_property_val_str("fp")
                .and_then(|hex| Fingerprint::from_hex(hex).ok())
                .is_some_and(|fp| trusted.get(fp).is_some());
            if let Some(ip) = ip
                && !hosts.iter().any(|h| h.name == name)
            {
                hosts.push(Host {
                    name,
                    addr: SocketAddr::new(ip, service.port),
                    paired,
                });
            }
        }
    }
    let _ = mdns.shutdown();

    if hosts.len() > 1 {
        println!("Hosts found:");
        for host in &hosts {
            let note = if host.paired { " (paired)" } else { "" };
            println!("  {} at {}{note}", host.name, host.addr);
        }
    }
    if hosts.is_empty() {
        bail!(
            "no host found on the LAN; is periscope-host running, and is mDNS allowed through the firewall?"
        );
    }
    let first = hosts.iter().position(|h| h.paired).unwrap_or(0);
    Ok(hosts.remove(first))
}
