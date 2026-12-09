//! Announces the host on the LAN over mDNS, so viewers list it. Besides its
//! name and port it says what viewers show before connecting: see
//! `periscope_core::hosts::txt`.

use anyhow::Context;
use mdns_sd::{ServiceDaemon, ServiceInfo};
use periscope_core::hosts::txt;
use periscope_core::identity::Fingerprint;
use periscope_core::{PROTOCOL_VERSION, SERVICE_TYPE};

pub struct Announcer {
    mdns: ServiceDaemon,
    name: String,
    port: u16,
    fingerprint: Fingerprint,
    screens: usize,
    service: bool,
}

impl Announcer {
    /// Starts announcing; the host is not busy.
    pub fn start(
        name: &str,
        port: u16,
        fingerprint: Fingerprint,
        screens: usize,
        service: bool,
    ) -> anyhow::Result<Self> {
        let mdns = ServiceDaemon::new().context("could not start mDNS")?;
        let this = Self {
            mdns,
            name: name.to_string(),
            port,
            fingerprint,
            screens,
            service,
        };
        this.register(false)?;
        Ok(this)
    }

    /// Says whether a viewer is connected. Viewers show the host as in use
    /// meanwhile. A failure only means the list is out of date, so it is
    /// printed rather than returned.
    pub fn set_busy(&self, busy: bool) {
        if let Err(err) = self.register(busy) {
            eprintln!("could not update the mDNS announcement: {err:#}");
        }
    }

    /// Registers the service again with new properties. mDNS sends the
    /// change to the viewers that are listening.
    fn register(&self, busy: bool) -> anyhow::Result<()> {
        let os = if cfg!(windows) {
            "windows"
        } else if cfg!(target_os = "macos") {
            "macos"
        } else {
            "linux"
        };
        let flag = |on: bool| if on { "1" } else { "0" };
        let info = ServiceInfo::new(
            SERVICE_TYPE,
            &self.name,
            &format!("{}.local.", self.name),
            "",
            self.port,
            &[
                (txt::VERSION, PROTOCOL_VERSION.to_string().as_str()),
                (txt::APP, env!("CARGO_PKG_VERSION")),
                (txt::FINGERPRINT, self.fingerprint.to_hex().as_str()),
                (txt::OS, os),
                (txt::SCREENS, self.screens.to_string().as_str()),
                (txt::SERVICE, flag(self.service)),
                (txt::BUSY, flag(busy)),
            ][..],
        )?
        .enable_addr_auto();
        self.mdns
            .register(info)
            .context("could not announce on mDNS")
    }
}
