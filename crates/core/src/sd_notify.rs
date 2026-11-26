//! Parsing of systemd's `$NOTIFY_SOCKET` (the socket for `sd_notify`
//! messages such as `READY=1` and `WATCHDOG=1`). The sending side lives in
//! the app crate.

use std::path::PathBuf;

/// Where `sd_notify` datagrams go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotifyAddr {
    /// A Unix socket at a filesystem path.
    Path(PathBuf),
    /// A Linux abstract socket: the name without the leading `@`.
    Abstract(Vec<u8>),
}

/// Parse `$NOTIFY_SOCKET`: an absolute path, or `@name` for an abstract
/// socket. Anything else (empty, relative, `vsock:`) is `None`, meaning
/// notifications are off.
pub fn parse_notify_socket(value: &str) -> Option<NotifyAddr> {
    if let Some(name) = value.strip_prefix('@') {
        return (!name.is_empty()).then(|| NotifyAddr::Abstract(name.as_bytes().to_vec()));
    }
    value
        .starts_with('/')
        .then(|| NotifyAddr::Path(PathBuf::from(value)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_path_socket() {
        assert_eq!(
            parse_notify_socket("/run/systemd/notify"),
            Some(NotifyAddr::Path("/run/systemd/notify".into()))
        );
    }

    #[test]
    fn parses_abstract_socket() {
        assert_eq!(
            parse_notify_socket("@/org/freedesktop/systemd1/notify/123"),
            Some(NotifyAddr::Abstract(
                b"/org/freedesktop/systemd1/notify/123".to_vec()
            ))
        );
    }

    #[test]
    fn rejects_unusable_values() {
        for v in ["", "@", "relative/sock", "vsock:2:1234"] {
            assert_eq!(parse_notify_socket(v), None, "{v:?}");
        }
    }
}
