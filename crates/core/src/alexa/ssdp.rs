use super::devices::Device;
use std::net::Ipv4Addr;

const ANSWERED_TARGETS: [&str; 3] = ["urn:Belkin:device:**", "upnp:rootdevice", "ssdp:all"];

/// Returns the ST value if `datagram` is an M-SEARCH we should answer.
/// Accepts CRLF or bare LF line endings and case-insensitive header names.
pub fn search_target(datagram: &str) -> Option<String> {
    let mut lines = datagram.lines();
    let first = lines.next()?.trim();
    if !first.to_ascii_uppercase().starts_with("M-SEARCH") {
        return None;
    }
    for line in lines {
        if let Some((key, value)) = line.split_once(':') {
            if key.trim().eq_ignore_ascii_case("st") {
                let value = value.trim();
                return ANSWERED_TARGETS
                    .iter()
                    .any(|t| t.eq_ignore_ascii_case(value))
                    .then(|| value.to_string());
            }
        }
    }
    None
}

pub fn search_response(device: &Device, host: Ipv4Addr, st: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\n\
         CACHE-CONTROL: max-age=86400\r\n\
         EXT:\r\n\
         LOCATION: http://{host}:{port}/setup.xml\r\n\
         OPT: \"http://schemas.upnp.org/upnp/1/0/\"; ns=01\r\n\
         01-NLS: {serial}\r\n\
         SERVER: Unspecified, UPnP/1.0, Unspecified\r\n\
         ST: {st}\r\n\
         USN: uuid:Socket-1_0-{serial}::{st}\r\n\
         \r\n",
        port = device.port,
        serial = device.serial,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alexa::devices::{Device, DeviceAction};

    const MSEARCH: &str = include_str!("../../tests/fixtures/echo_msearch.txt");

    fn dev(name: &str, port: u16) -> Device {
        Device {
            name: name.into(),
            port,
            serial: "cwtest".into(),
            action: DeviceAction::Camera(0),
        }
    }

    #[test]
    fn answers_belkin_rootdevice_and_all_searches() {
        assert_eq!(
            search_target(MSEARCH).as_deref(),
            Some("urn:Belkin:device:**")
        );
        assert!(
            search_target(&MSEARCH.replace("urn:Belkin:device:**", "upnp:rootdevice")).is_some()
        );
        assert!(search_target(&MSEARCH.replace("urn:Belkin:device:**", "ssdp:all")).is_some());
        assert!(search_target(&MSEARCH.replace(
            "urn:Belkin:device:**",
            "urn:dial-multiscreen-org:service:dial:1"
        ))
        .is_none());
        assert!(search_target("NOTIFY * HTTP/1.1\r\n\r\n").is_none());
    }

    #[test]
    fn accepts_bare_lf_line_endings() {
        let lf = MSEARCH.replace("\r\n", "\n");
        assert!(!lf.contains('\r'));
        assert_eq!(search_target(&lf).as_deref(), Some("urn:Belkin:device:**"));
    }

    #[test]
    fn matches_headers_case_insensitively() {
        let lower = MSEARCH.replace("ST:", "st:");
        assert!(search_target(&lower).is_some());
    }

    #[test]
    fn response_points_at_device_setup_xml() {
        let r = search_response(
            &dev("Driveway Camera", 52000),
            "192.168.1.5".parse().unwrap(),
            "urn:Belkin:device:**",
        );
        assert!(r.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(r.contains("LOCATION: http://192.168.1.5:52000/setup.xml\r\n"));
        assert!(r.contains("ST: urn:Belkin:device:**\r\n"));
        assert!(r.contains("USN: uuid:Socket-1_0-cwtest::urn:Belkin:device:**\r\n"));
        assert!(r.ends_with("\r\n\r\n"));
    }

    #[test]
    fn response_header_order_matches_spec() {
        let r = search_response(&dev("X", 1), "10.0.0.2".parse().unwrap(), "ssdp:all");
        let keys: Vec<&str> = r
            .split("\r\n")
            .skip(1)
            .filter(|l| !l.is_empty())
            .map(|l| l.split(':').next().unwrap())
            .collect();
        assert_eq!(
            keys,
            [
                "CACHE-CONTROL",
                "EXT",
                "LOCATION",
                "OPT",
                "01-NLS",
                "SERVER",
                "ST",
                "USN"
            ]
        );
    }
}
