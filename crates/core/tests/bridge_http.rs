use camwall_core::alexa::devices::{Device, DeviceAction};
use camwall_core::alexa::server::serve_device_http;
use camwall_core::controller::{Event, View};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};

const PORT: u16 = 52100;
const SET_ON: &str = include_str!("fixtures/echo_set_on.xml");
const GET_STATE: &str = include_str!("fixtures/echo_get_state.xml");
const SET_ACTION: &str = "\"urn:Belkin:service:basicevent:1#SetBinaryState\"";
const GET_ACTION: &str = "\"urn:Belkin:service:basicevent:1#GetBinaryState\"";

async fn connect() -> TcpStream {
    for _ in 0..40 {
        if let Ok(s) = TcpStream::connect(("127.0.0.1", PORT)).await {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("server did not come up on port {PORT}");
}

async fn request(raw: String) -> String {
    let mut s = connect().await;
    s.write_all(raw.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    s.read_to_end(&mut out).await.unwrap();
    String::from_utf8_lossy(&out).into_owned()
}

fn post(action: &str, body: &str) -> String {
    format!(
        "POST /upnp/control/basicevent1 HTTP/1.1\r\nHost: x\r\nSOAPACTION: {action}\r\n\
         Content-Type: text/xml; charset=\"utf-8\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

#[tokio::test]
async fn device_http_flow() {
    let device = Device {
        name: "Porch Camera".into(),
        port: PORT,
        serial: "cwtest".into(),
        action: DeviceAction::Camera(1),
    };
    let (tx, mut rx) = mpsc::channel(8);
    let (view_tx, view_rx) = watch::channel(View::Grid);
    tokio::spawn(serve_device_http(device, tx, view_rx));

    let r = request("GET /setup.xml HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n".into()).await;
    assert!(r.starts_with("HTTP/1.1 200"), "{r}");
    assert!(r.contains("Porch Camera"), "{r}");

    let r = request(post(SET_ACTION, SET_ON)).await;
    assert!(r.starts_with("HTTP/1.1 200"), "{r}");
    assert_eq!(rx.recv().await, Some(Event::ShowCamera(1)));

    view_tx.send(View::Fullscreen(1)).unwrap();
    let r = request(post(GET_ACTION, GET_STATE)).await;
    assert!(r.starts_with("HTTP/1.1 200"), "{r}");
    assert!(r.contains("<BinaryState>1</BinaryState>"), "{r}");

    let r = request(post("\"urn:Belkin:service:basicevent:1#Bogus\"", "<x/>")).await;
    assert!(r.starts_with("HTTP/1.1 400"), "{r}");
}
