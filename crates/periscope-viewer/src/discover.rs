//! Finds hosts on the LAN over mDNS.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use mdns_sd::{ServiceDaemon, ServiceEvent};
use periscope_core::SERVICE_TYPE;

pub struct Host {
    pub name: String,
    pub addr: SocketAddr,
}

/// Browses for `wait` and returns the first host found. Lists the others,
/// so the user can pick one by address next time.
pub fn find_host(wait: Duration) -> anyhow::Result<Host> {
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
            if let Some(ip) = ip
                && !hosts.iter().any(|h| h.name == name)
            {
                hosts.push(Host {
                    name,
                    addr: SocketAddr::new(ip, service.port),
                });
            }
        }
    }
    let _ = mdns.shutdown();

    if hosts.len() > 1 {
        println!("Hosts found:");
        for host in &hosts {
            println!("  {} at {}", host.name, host.addr);
        }
    }
    if hosts.is_empty() {
        bail!(
            "no host found on the LAN; is periscope-host running, and is mDNS allowed through the firewall?"
        );
    }
    Ok(hosts.remove(0))
}
