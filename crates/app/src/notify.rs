//! Minimal `sd_notify`: tell systemd we are ready (`READY=1`) and still alive
//! (`WATCHDOG=1`) by writing datagrams to the socket named by
//! `$NOTIFY_SOCKET`. Without that variable (not under systemd, or not
//! `Type=notify`) every call does nothing. Address parsing is pure and unit
//! tested in [`camwall_core::sd_notify`].

use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};

use camwall_core::sd_notify::{parse_notify_socket, NotifyAddr};

pub struct Notifier {
    target: Option<(UnixDatagram, SocketAddr)>,
}

impl Notifier {
    /// Read `$NOTIFY_SOCKET` once. Failures are logged and disable
    /// notifications.
    pub fn from_env() -> Self {
        let target = std::env::var("NOTIFY_SOCKET")
            .ok()
            .and_then(|v| match parse_notify_socket(&v) {
                Some(addr) => Some(addr),
                None => {
                    tracing::warn!("ignoring unusable NOTIFY_SOCKET={v:?}");
                    None
                }
            })
            .and_then(|addr| match open(&addr) {
                Ok(t) => Some(t),
                Err(e) => {
                    tracing::warn!("cannot set up systemd notifications: {e}");
                    None
                }
            });
        Notifier { target }
    }

    /// Whether `$NOTIFY_SOCKET` was set and usable.
    pub fn enabled(&self) -> bool {
        self.target.is_some()
    }

    /// Send one notification (for example `"READY=1"`). Errors are logged at
    /// debug level: a missed ping is not worth more.
    pub fn notify(&self, state: &str) {
        if let Some((sock, addr)) = &self.target {
            if let Err(e) = sock.send_to_addr(state.as_bytes(), addr) {
                tracing::debug!("sd_notify {state:?} failed: {e}");
            }
        }
    }
}

fn open(addr: &NotifyAddr) -> std::io::Result<(UnixDatagram, SocketAddr)> {
    let addr = match addr {
        NotifyAddr::Path(p) => SocketAddr::from_pathname(p)?,
        NotifyAddr::Abstract(name) => SocketAddr::from_abstract_name(name)?,
    };
    Ok((UnixDatagram::unbound()?, addr))
}
