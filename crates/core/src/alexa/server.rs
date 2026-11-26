//! Network side of the WeMo emulation: SSDP discovery plus one HTTP server
//! per device. Protocol details live in the sibling pure modules.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket as StdUdpSocket};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::{mpsc, watch};

use super::devices::Device;
use super::ssdp::{search_response, search_target};
use super::wemo::{event_for, is_on, parse_soap, setup_xml, soap_response, SoapRequest};
use crate::controller::{Event, View};

const SSDP_ADDR: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const SSDP_PORT: u16 = 1900;
const RETRY_DELAY: Duration = Duration::from_secs(10);
const XML: &str = "text/xml; charset=\"utf-8\"";
/// SSDP replies re-detect the host IP at most this often, so a DHCP address
/// change is picked up without a restart.
const HOST_IP_REFRESH: Duration = Duration::from_secs(60);

/// Whether the host IP last checked at `checked` should be detected again.
pub fn host_ip_refresh_due(checked: Instant, now: Instant) -> bool {
    now.saturating_duration_since(checked) >= HOST_IP_REFRESH
}

/// The address put in SSDP replies, refreshed by [`HostIp::current`].
struct HostIp {
    ip: Ipv4Addr,
    checked: Instant,
}

impl HostIp {
    fn new(ip: Ipv4Addr) -> Self {
        HostIp {
            ip,
            checked: Instant::now(),
        }
    }

    /// The host IP, re-detected if the last check is over a minute old. On
    /// a detection error the previous address is kept.
    fn current(&mut self, now: Instant) -> Ipv4Addr {
        if host_ip_refresh_due(self.checked, now) {
            self.checked = now;
            match detect_host_ip() {
                Ok(ip) if ip != self.ip => {
                    tracing::info!("alexa: host IP changed from {} to {ip}", self.ip);
                    self.ip = ip;
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(
                    "alexa: cannot re-detect host IP: {e}; still using {}",
                    self.ip
                ),
            }
        }
        self.ip
    }
}

/// Local IPv4 address the OS would use to reach the multicast group.
/// Connecting a UDP socket sends nothing.
pub fn detect_host_ip() -> std::io::Result<Ipv4Addr> {
    let sock = StdUdpSocket::bind("0.0.0.0:0")?;
    sock.connect((SSDP_ADDR, SSDP_PORT))?;
    match sock.local_addr()? {
        SocketAddr::V4(a) if !a.ip().is_unspecified() => Ok(*a.ip()),
        other => Err(std::io::Error::other(format!(
            "no usable IPv4 address (got {other})"
        ))),
    }
}

#[derive(Clone)]
struct AppState {
    device: Device,
    events: mpsc::Sender<Event>,
    view: watch::Receiver<View>,
}

async fn setup(State(st): State<AppState>) -> Response {
    ([(header::CONTENT_TYPE, "text/xml")], setup_xml(&st.device)).into_response()
}

async fn control(State(st): State<AppState>, headers: HeaderMap, body: String) -> Response {
    let action = headers
        .get("soapaction")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let Some(req) = parse_soap(action, &body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let state = match &req {
        SoapRequest::SetBinaryState(on) => {
            let ev = event_for(&st.device.action, *on);
            if st.events.send(ev).await.is_err() {
                tracing::warn!("alexa: '{}': event receiver is gone", st.device.name);
            }
            *on
        }
        SoapRequest::GetBinaryState => is_on(&st.device.action, *st.view.borrow()),
    };
    ([(header::CONTENT_TYPE, XML)], soap_response(&req, state)).into_response()
}

/// Serves setup.xml and SOAP control for one device. Returns `Err` if the
/// port cannot be bound or the server fails.
pub async fn serve_device_http(
    device: Device,
    events: mpsc::Sender<Event>,
    view: watch::Receiver<View>,
) -> std::io::Result<()> {
    let listener = TcpListener::bind(("0.0.0.0", device.port)).await?;
    tracing::info!("alexa: '{}' on port {}", device.name, device.port);
    let app = Router::new()
        .route("/setup.xml", get(setup))
        .route("/upnp/control/basicevent1", post(control))
        .with_state(AppState {
            device,
            events,
            view,
        });
    axum::serve(listener, app).await
}

/// Replies (one per device) for a single received datagram; empty if it is
/// not an M-SEARCH we answer.
pub fn ssdp_replies(datagram: &str, devices: &[Device], host: Ipv4Addr) -> Vec<String> {
    match search_target(datagram) {
        Some(st) => devices
            .iter()
            .map(|d| search_response(d, host, &st))
            .collect(),
        None => Vec::new(),
    }
}

fn ssdp_socket() -> std::io::Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    sock.set_reuse_address(true)?;
    #[cfg(unix)]
    sock.set_reuse_port(true)?;
    sock.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, SSDP_PORT).into())?;
    sock.join_multicast_v4(&SSDP_ADDR, &Ipv4Addr::UNSPECIFIED)?;
    sock.set_nonblocking(true)?;
    UdpSocket::from_std(sock.into())
}

/// Answers SSDP M-SEARCH for our devices, advertising `host` (re-detected
/// at most once a minute). Returns `Err` on socket setup failure or a fatal
/// receive error.
pub async fn serve_ssdp(devices: Vec<Device>, host: Ipv4Addr) -> std::io::Result<()> {
    let sock = ssdp_socket()?;
    tracing::info!("alexa: ssdp listening on {SSDP_ADDR}:{SSDP_PORT}");
    let mut host = HostIp::new(host);
    let mut buf = [0u8; 2048];
    loop {
        let (n, from) = sock.recv_from(&mut buf).await?;
        let Ok(text) = std::str::from_utf8(&buf[..n]) else {
            continue;
        };
        if search_target(text).is_none() {
            continue;
        }
        let replies = ssdp_replies(text, &devices, host.current(Instant::now()));
        if replies.is_empty() {
            continue;
        }
        tracing::debug!("alexa: answering M-SEARCH from {from}");
        for r in replies {
            if let Err(e) = sock.send_to(r.as_bytes(), from).await {
                tracing::warn!("alexa: ssdp reply to {from} failed: {e}");
            }
        }
    }
}

/// Runs SSDP and all device HTTP servers, restarting any that fail. Never
/// returns.
pub async fn run_bridge(
    devices: Vec<Device>,
    events: mpsc::Sender<Event>,
    view: watch::Receiver<View>,
) {
    let host = loop {
        match detect_host_ip() {
            Ok(ip) => break ip,
            Err(e) => {
                tracing::warn!("alexa: cannot detect host IP: {e}; retrying in 10s");
                tokio::time::sleep(RETRY_DELAY).await;
            }
        }
    };

    let mut tasks = Vec::new();
    let ssdp_devices = devices.clone();
    tasks.push(tokio::spawn(async move {
        loop {
            // Always sleep after the future ends, even on Ok, so this can't spin.
            if let Err(e) = serve_ssdp(ssdp_devices.clone(), host).await {
                tracing::warn!("alexa: ssdp failed: {e}; restarting in 10s");
            }
            tokio::time::sleep(RETRY_DELAY).await;
        }
    }));
    for device in devices {
        let (events, view) = (events.clone(), view.clone());
        tasks.push(tokio::spawn(async move {
            loop {
                if let Err(e) =
                    serve_device_http(device.clone(), events.clone(), view.clone()).await
                {
                    tracing::warn!("alexa: '{}' failed: {e}; restarting in 10s", device.name);
                }
                tokio::time::sleep(RETRY_DELAY).await;
            }
        }));
    }
    for t in tasks {
        let _ = t.await;
    }
    std::future::pending::<()>().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alexa::devices::{Device, DeviceAction};
    use std::net::Ipv4Addr;

    fn two_devices() -> Vec<Device> {
        vec![
            Device {
                name: "A Camera".into(),
                port: 52000,
                serial: "cw1".into(),
                action: DeviceAction::Camera(0),
            },
            Device {
                name: "All Cameras".into(),
                port: 52001,
                serial: "cw2".into(),
                action: DeviceAction::AllCameras,
            },
        ]
    }

    #[test]
    fn msearch_gets_one_reply_per_device() {
        let m = include_str!("../../tests/fixtures/echo_msearch.txt");
        let r = ssdp_replies(m, &two_devices(), Ipv4Addr::new(192, 168, 1, 9));
        assert_eq!(r.len(), 2);
        assert!(r[0].contains("192.168.1.9:52000"), "{}", r[0]);
        assert!(r[1].contains("192.168.1.9:52001"), "{}", r[1]);
    }

    #[test]
    fn host_ip_is_rechecked_once_a_minute() {
        let t = std::time::Instant::now();
        assert!(!host_ip_refresh_due(t, t));
        assert!(!host_ip_refresh_due(t, t + Duration::from_secs(59)));
        assert!(host_ip_refresh_due(t, t + Duration::from_secs(60)));
    }

    #[test]
    fn notify_gets_no_reply() {
        let n = "NOTIFY * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nNT: upnp:rootdevice\r\nNTS: ssdp:alive\r\n\r\n";
        assert!(ssdp_replies(n, &two_devices(), Ipv4Addr::new(192, 168, 1, 9)).is_empty());
    }
}
