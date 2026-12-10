//! Finds hosts on the LAN over mDNS.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use mdns_sd::{ResolvedService, ServiceDaemon, ServiceEvent};
use periscope_core::SERVICE_TYPE;
use periscope_core::hosts::Seen;
use periscope_core::trust::TrustStore;

/// A change in what is on the network.
pub enum Change {
    Found(Seen),
    /// The host of this name went away.
    Gone(String),
    /// mDNS asked the network again. Nothing changed; a chance to stop.
    Asked,
}

/// A search started by [`watch`]. Dropping it stops the search, its mDNS
/// daemon and its thread.
pub struct Watch {
    mdns: ServiceDaemon,
}

impl Drop for Watch {
    fn drop(&mut self) {
        // The thread's events end when the daemon does.
        let _ = self.mdns.shutdown();
    }
}

/// Browses on a thread of its own, telling `change` about each host that
/// comes and goes, until `change` returns false or the [`Watch`] is
/// dropped.
pub fn watch(mut change: impl FnMut(Change) -> bool + Send + 'static) -> anyhow::Result<Watch> {
    let mdns = ServiceDaemon::new().context("could not start mDNS")?;
    let events = mdns.browse(SERVICE_TYPE).context("could not browse mDNS")?;
    let daemon = mdns.clone();
    let spawned = std::thread::Builder::new()
        .name("mdns".into())
        .spawn(move || {
            while let Ok(event) = events.recv() {
                let keep_going = match event {
                    ServiceEvent::ServiceResolved(service) => match seen(&service) {
                        Some(host) => change(Change::Found(host)),
                        None => true,
                    },
                    ServiceEvent::ServiceRemoved(_, fullname) => {
                        change(Change::Gone(instance(&fullname)))
                    }
                    ServiceEvent::SearchStarted(_) => change(Change::Asked),
                    _ => true,
                };
                if !keep_going {
                    break;
                }
            }
            let _ = daemon.shutdown();
        });
    if let Err(err) = spawned {
        let _ = mdns.shutdown();
        return Err(err).context("could not start looking for hosts");
    }
    Ok(Watch { mdns })
}

/// The host's name, from the service's full name.
fn instance(fullname: &str) -> String {
    mdns_sd::instance_name_unescaped(fullname)
        .trim_end_matches(&format!(".{SERVICE_TYPE}"))
        .to_string()
}

/// What a resolved service says about its host, if it has an IPv4 address.
fn seen(service: &ResolvedService) -> Option<Seen> {
    let ip = service
        .addresses
        .iter()
        .map(|ip| ip.to_ip_addr())
        .filter_map(|ip| match ip {
            std::net::IpAddr::V4(v4) => Some(v4),
            std::net::IpAddr::V6(_) => None,
        })
        .min_by_key(|ip| periscope_core::hosts::address_rank(*ip))?;
    Some(Seen::from_txt(
        &instance(&service.fullname),
        SocketAddr::new(ip.into(), service.port),
        |key| {
            service
                .txt_properties
                .get_property_val_str(key)
                .map(str::to_string)
        },
    ))
}

/// A host found by [`find_host`].
pub struct Host {
    pub name: String,
    pub addr: SocketAddr,
}

/// Browses for `wait` and returns a host, paired ones first. Lists them all
/// when there are several, so the user can pick one by address next time.
pub fn find_host(wait: Duration, trusted: &TrustStore) -> anyhow::Result<Host> {
    let mdns = ServiceDaemon::new().context("could not start mDNS")?;
    let events = mdns.browse(SERVICE_TYPE).context("could not browse mDNS")?;
    let deadline = Instant::now() + wait;
    let mut hosts: Vec<(Seen, bool)> = Vec::new();

    while let Ok(event) = events.recv_deadline(deadline) {
        if let ServiceEvent::ServiceResolved(service) = event
            && let Some(host) = seen(&service)
            && !hosts.iter().any(|(h, _)| h.name == host.name)
        {
            // A hint for choosing; the TLS check after connecting decides.
            let paired = host.fingerprint.is_some_and(|fp| trusted.get(fp).is_some());
            hosts.push((host, paired));
        }
    }
    let _ = mdns.shutdown();

    if hosts.len() > 1 {
        say!("Hosts found:");
        for (host, paired) in &hosts {
            let note = if *paired { " (paired)" } else { "" };
            say!("  {} at {}{note}", crate::printable(&host.name), host.addr);
        }
    }
    if hosts.is_empty() {
        bail!(
            "no host found on the LAN; is periscope-host running, and is mDNS allowed through the firewall?"
        );
    }
    let first = hosts.iter().position(|(_, paired)| *paired).unwrap_or(0);
    let (host, _) = hosts.remove(first);
    Ok(Host {
        name: host.name,
        addr: host.addr,
    })
}
