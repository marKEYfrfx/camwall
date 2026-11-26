use crate::config::CameraConfig;
use crate::controller::CameraId;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceAction {
    Camera(CameraId),
    AllCameras,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub name: String,
    pub port: u16,
    pub serial: String,
    pub action: DeviceAction,
}

/// FNV-1a 64-bit. Hand-written because `DefaultHasher` is not stable across
/// Rust versions, and serials must survive rebuilds.
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in bytes {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn serial_for(name: &str) -> String {
    format!(
        "cw{:010x}",
        fnv1a_64(name.to_lowercase().as_bytes()) & 0xff_ffff_ffff
    )
}

/// One device per camera ("<Name> Camera"), then "All Cameras", on
/// consecutive ports starting at `base_port`.
pub fn devices(cameras: &[CameraConfig], base_port: u16) -> Vec<Device> {
    let mut out: Vec<Device> = cameras
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let name = format!("{} Camera", c.name);
            Device {
                serial: serial_for(&name),
                name,
                port: base_port + i as u16,
                action: DeviceAction::Camera(i),
            }
        })
        .collect();
    let name = "All Cameras".to_string();
    out.push(Device {
        serial: serial_for(&name),
        name,
        port: base_port + cameras.len() as u16,
        action: DeviceAction::AllCameras,
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CameraConfig, Codec};

    fn cams(names: &[&str]) -> Vec<CameraConfig> {
        names
            .iter()
            .map(|n| CameraConfig {
                name: n.to_string(),
                sub_url: "rtsp://u:p@10.0.0.1/sub".into(),
                sub_codec: Codec::H264,
                main_url: "rtsp://u:p@10.0.0.1/main".into(),
                main_codec: Codec::H264,
            })
            .collect()
    }

    #[test]
    fn devices_named_and_ported_in_order_with_all_cameras_last() {
        let d = devices(&cams(&["Driveway", "Porch"]), 52000);
        assert_eq!(
            d.iter()
                .map(|d| (d.name.as_str(), d.port))
                .collect::<Vec<_>>(),
            vec![
                ("Driveway Camera", 52000),
                ("Porch Camera", 52001),
                ("All Cameras", 52002)
            ]
        );
        assert!(matches!(d[2].action, DeviceAction::AllCameras));
    }

    #[test]
    fn serial_depends_on_name_not_position() {
        let a = devices(&cams(&["Driveway", "Porch"]), 52000);
        let b = devices(&cams(&["Porch", "Driveway"]), 52000);
        assert_eq!(a[0].serial, b[1].serial);
        assert_eq!(a[0].serial, devices(&cams(&["Driveway"]), 52000)[0].serial);
        assert_ne!(a[0].serial, a[1].serial);
    }

    #[test]
    fn serial_is_case_insensitive_and_well_formed() {
        let a = devices(&cams(&["Driveway"]), 52000);
        let b = devices(&cams(&["DRIVEWAY"]), 52000);
        assert_eq!(a[0].serial, b[0].serial);
        assert_eq!(a[0].serial.len(), 12);
        assert!(a[0].serial.starts_with("cw"));
    }

    #[test]
    fn fnv1a_known_values() {
        assert_eq!(fnv1a_64(b""), 0xcbf29ce484222325);
        assert_eq!(fnv1a_64(b"a"), 0xaf63dc4c8601ec8c);
    }
}
