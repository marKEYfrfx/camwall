use super::devices::{Device, DeviceAction};
use crate::controller::{Event, View};

const SERVICE: &str = "urn:Belkin:service:basicevent:1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SoapRequest {
    SetBinaryState(bool),
    GetBinaryState,
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

pub fn setup_xml(device: &Device) -> String {
    format!(
        r#"<?xml version="1.0"?>
<root xmlns="urn:Belkin:device-1-0">
<specVersion><major>1</major><minor>0</minor></specVersion>
<device>
<deviceType>urn:Belkin:device:controllee:1</deviceType>
<friendlyName>{name}</friendlyName>
<manufacturer>Belkin International Inc.</manufacturer>
<modelName>Socket</modelName>
<modelNumber>1.0</modelNumber>
<modelDescription>Belkin Plugin Socket 1.0</modelDescription>
<UDN>uuid:Socket-1_0-{serial}</UDN>
<serialNumber>{serial}</serialNumber>
<serviceList>
<service>
<serviceType>{SERVICE}</serviceType>
<serviceId>urn:Belkin:serviceId:basicevent1</serviceId>
<controlURL>/upnp/control/basicevent1</controlURL>
<eventSubURL>/upnp/event/basicevent1</eventSubURL>
<SCPDURL>/eventservice.xml</SCPDURL>
</service>
</serviceList>
</device>
</root>
"#,
        name = xml_escape(&device.name),
        serial = device.serial,
    )
}

/// `soap_action` is the SOAPACTION header value, with or without quotes.
pub fn parse_soap(soap_action: &str, body: &str) -> Option<SoapRequest> {
    let action = soap_action.trim().trim_matches('"');
    match action.rsplit_once('#')?.1 {
        "GetBinaryState" => Some(SoapRequest::GetBinaryState),
        "SetBinaryState" => {
            let start = body.find("<BinaryState>")? + "<BinaryState>".len();
            let value = body[start..].split('<').next()?.trim();
            // WeMo sometimes sends forms like "1|1234"; only the lead digit counts.
            if value.starts_with('1') {
                Some(SoapRequest::SetBinaryState(true))
            } else if value.starts_with('0') {
                Some(SoapRequest::SetBinaryState(false))
            } else {
                None
            }
        }
        _ => None,
    }
}

pub fn soap_response(req: &SoapRequest, state: bool) -> String {
    let (name, state) = match req {
        SoapRequest::SetBinaryState(on) => ("SetBinaryStateResponse", *on),
        SoapRequest::GetBinaryState => ("GetBinaryStateResponse", state),
    };
    let v = u8::from(state);
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?><s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/"><s:Body><u:{name} xmlns:u="{SERVICE}"><BinaryState>{v}</BinaryState></u:{name}></s:Body></s:Envelope>"#
    )
}

pub fn event_for(action: &DeviceAction, on: bool) -> Event {
    match (action, on) {
        (DeviceAction::Camera(id), true) => Event::ShowCamera(*id),
        (DeviceAction::AllCameras, true) => Event::ShowGrid,
        (_, false) => Event::ShowHome,
    }
}

pub fn is_on(action: &DeviceAction, view: View) -> bool {
    match (action, view) {
        (DeviceAction::Camera(id), View::Fullscreen(shown)) => *id == shown,
        (DeviceAction::AllCameras, View::Grid) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alexa::devices::{Device, DeviceAction};
    use crate::controller::{Event, View};

    fn dev(name: &str, port: u16) -> Device {
        Device {
            name: name.into(),
            port,
            serial: "cwtest".into(),
            action: DeviceAction::Camera(0),
        }
    }

    #[test]
    fn setup_xml_has_name_type_and_udn() {
        let x = setup_xml(&dev("Driveway Camera", 52000));
        assert!(x.contains("<friendlyName>Driveway Camera</friendlyName>"));
        assert!(x.contains("<deviceType>urn:Belkin:device:controllee:1</deviceType>"));
        assert!(x.contains("<controlURL>/upnp/control/basicevent1</controlURL>"));
        assert!(x.contains("<UDN>uuid:Socket-1_0-cwtest</UDN>"));
    }

    #[test]
    fn setup_xml_escapes_name() {
        let x = setup_xml(&dev("Tom & <Jerry's> \"Cam\"", 1));
        assert!(x.contains(
            "<friendlyName>Tom &amp; &lt;Jerry&apos;s&gt; &quot;Cam&quot;</friendlyName>"
        ));
    }

    #[test]
    fn parses_echo_soap() {
        assert_eq!(
            parse_soap(
                "\"urn:Belkin:service:basicevent:1#SetBinaryState\"",
                include_str!("../../tests/fixtures/echo_set_on.xml")
            ),
            Some(SoapRequest::SetBinaryState(true))
        );
        assert_eq!(
            parse_soap(
                "\"urn:Belkin:service:basicevent:1#GetBinaryState\"",
                include_str!("../../tests/fixtures/echo_get_state.xml")
            ),
            Some(SoapRequest::GetBinaryState)
        );
        assert_eq!(
            parse_soap("\"urn:Belkin:service:basicevent:1#Unknown\"", ""),
            None
        );
    }

    #[test]
    fn parse_soap_unquoted_action_and_value_forms() {
        let set = |v: &str| {
            format!("<u:SetBinaryState><BinaryState>{v}</BinaryState></u:SetBinaryState>")
        };
        let a = "urn:Belkin:service:basicevent:1#SetBinaryState";
        assert_eq!(
            parse_soap(a, &set("0")),
            Some(SoapRequest::SetBinaryState(false))
        );
        assert_eq!(
            parse_soap(a, &set("1|123")),
            Some(SoapRequest::SetBinaryState(true))
        );
        assert_eq!(parse_soap(a, &set("7")), None);
        assert_eq!(parse_soap(a, "<x/>"), None);
    }

    #[test]
    fn get_response_reports_state() {
        assert!(soap_response(&SoapRequest::GetBinaryState, true)
            .contains("<BinaryState>1</BinaryState>"));
        assert!(soap_response(&SoapRequest::GetBinaryState, false)
            .contains("<BinaryState>0</BinaryState>"));
        assert!(
            soap_response(&SoapRequest::GetBinaryState, true).contains("GetBinaryStateResponse")
        );
    }

    #[test]
    fn set_response_echoes_requested_state() {
        let r = soap_response(&SoapRequest::SetBinaryState(true), false);
        assert!(r.contains("SetBinaryStateResponse"));
        assert!(r.contains("<BinaryState>1</BinaryState>"));
        assert!(r.contains("urn:Belkin:service:basicevent:1"));
    }

    #[test]
    fn maps_commands() {
        assert_eq!(
            event_for(&DeviceAction::Camera(1), true),
            Event::ShowCamera(1)
        );
        assert_eq!(event_for(&DeviceAction::AllCameras, true), Event::ShowGrid);
        assert_eq!(event_for(&DeviceAction::Camera(1), false), Event::ShowHome);
        assert_eq!(event_for(&DeviceAction::AllCameras, false), Event::ShowHome);
    }

    #[test]
    fn reports_on_only_for_what_is_showing() {
        assert!(is_on(&DeviceAction::Camera(1), View::Fullscreen(1)));
        assert!(!is_on(&DeviceAction::Camera(0), View::Fullscreen(1)));
        assert!(is_on(&DeviceAction::AllCameras, View::Grid));
        assert!(!is_on(&DeviceAction::AllCameras, View::Fullscreen(0)));
    }
}
