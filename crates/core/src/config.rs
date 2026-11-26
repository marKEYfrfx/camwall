use serde::Deserialize;
use std::path::Path;

use crate::redact::{redact_in_text, redact_url};

const MAX_CAMERAS: usize = 4;
const RESERVED_NAME: &str = "all";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    H264,
    H265,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraConfig {
    pub name: String,
    pub sub_url: String,
    pub sub_codec: Codec,
    pub main_url: String,
    pub main_codec: Codec,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputSize {
    pub width: u32,
    pub height: u32,
}

fn default_timeout() -> u64 {
    120
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_timeout")]
    pub fullscreen_timeout_secs: u64,
    #[serde(default)]
    pub output: Option<OutputSize>,
    #[serde(default, rename = "camera")]
    pub cameras: Vec<CameraConfig>,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read config file: {0}")]
    Io(#[from] std::io::Error),
    // Not toml's own Display, which prints the offending source line. We show
    // only the message, with any URL password in it masked (type and enum
    // errors echo the bad value). The source snippet is never included.
    #[error("config parse error: {}", redact_in_text(.0.message()))]
    Parse(#[from] toml::de::Error),
    #[error("config defines no cameras (add at least one [[camera]])")]
    NoCameras,
    #[error("config defines {0} cameras but at most 4 are supported")]
    TooManyCameras(usize),
    #[error("a camera has an empty name")]
    EmptyName,
    #[error("duplicate camera name \"{0}\" (names must differ ignoring case)")]
    DuplicateName(String),
    #[error("camera name \"{0}\" is reserved")]
    ReservedName(String),
    #[error(
        "camera \"{camera}\" has an invalid url {} (must start with rtsp:// or testsrc://)",
        redact_url(url)
    )]
    BadUrl { camera: String, url: String },
    #[error("fullscreen_timeout_secs must be greater than zero")]
    ZeroTimeout,
}

fn url_ok(url: &str) -> bool {
    url.starts_with("rtsp://") || url.starts_with("testsrc://")
}

pub fn parse(s: &str) -> Result<Config, ConfigError> {
    let mut config: Config = toml::from_str(s)?;

    if config.cameras.is_empty() {
        return Err(ConfigError::NoCameras);
    }
    if config.cameras.len() > MAX_CAMERAS {
        return Err(ConfigError::TooManyCameras(config.cameras.len()));
    }

    let mut seen: Vec<String> = Vec::new();
    for cam in &mut config.cameras {
        let name = cam.name.trim().to_string();
        if name.is_empty() {
            return Err(ConfigError::EmptyName);
        }
        let lower = name.to_lowercase();
        if lower == RESERVED_NAME {
            return Err(ConfigError::ReservedName(name));
        }
        if seen.contains(&lower) {
            return Err(ConfigError::DuplicateName(name));
        }
        seen.push(lower);
        cam.name = name;

        for url in [&cam.sub_url, &cam.main_url] {
            if !url_ok(url) {
                return Err(ConfigError::BadUrl {
                    camera: cam.name.clone(),
                    url: url.clone(),
                });
            }
        }
    }

    if config.fullscreen_timeout_secs == 0 {
        return Err(ConfigError::ZeroTimeout);
    }
    Ok(config)
}

pub fn load(path: &Path) -> Result<Config, ConfigError> {
    parse(&std::fs::read_to_string(path)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: &str = r#"
[[camera]]
name = "Driveway"
sub_url = "rtsp://u:p@10.0.0.2/sub"
sub_codec = "h264"
main_url = "rtsp://u:p@10.0.0.2/main"
main_codec = "h265"
"#;

    fn named(names: &[&str]) -> String {
        names
            .iter()
            .map(|n| ONE.replace("Driveway", n))
            .collect::<Vec<_>>()
            .join("\n")
    }
    fn two_named(a: &str, b: &str) -> String {
        named(&[a, b])
    }

    #[test]
    fn parses_minimal_config_with_default_timeout() {
        let c = parse(ONE).unwrap();
        assert_eq!(c.fullscreen_timeout_secs, 120);
        assert_eq!(c.output, None);
        assert_eq!(c.cameras[0].name, "Driveway");
        assert_eq!(c.cameras[0].main_codec, Codec::H265);
    }
    #[test]
    fn parses_output_size() {
        let c = parse(&format!("[output]\nwidth = 1920\nheight = 1080\n{ONE}")).unwrap();
        assert_eq!(
            c.output,
            Some(OutputSize {
                width: 1920,
                height: 1080
            })
        );
    }
    #[test]
    fn rejects_no_cameras() {
        assert!(matches!(parse(""), Err(ConfigError::NoCameras)));
    }
    #[test]
    fn rejects_five_cameras() {
        assert!(matches!(
            parse(&named(&["a", "b", "c", "d", "e"])),
            Err(ConfigError::TooManyCameras(5))
        ));
    }
    #[test]
    fn rejects_duplicate_names_case_insensitively() {
        assert!(
            matches!(parse(&two_named("Driveway", "driveway")), Err(ConfigError::DuplicateName(n)) if n == "driveway")
        );
    }
    #[test]
    fn rejects_name_all() {
        assert!(matches!(
            parse(&two_named("Porch", "all")),
            Err(ConfigError::ReservedName(_))
        ));
    }
    #[test]
    fn rejects_blank_name() {
        assert!(matches!(
            parse(&two_named("Porch", "  ")),
            Err(ConfigError::EmptyName)
        ));
    }
    #[test]
    fn rejects_unknown_codec() {
        assert!(matches!(
            parse(&ONE.replace("h265", "vp9")),
            Err(ConfigError::Parse(_))
        ));
    }
    #[test]
    fn rejects_unknown_field() {
        assert!(matches!(
            parse(&ONE.replace("sub_url", "sub_ulr")),
            Err(ConfigError::Parse(_))
        ));
    }
    #[test]
    fn parse_error_message_hides_password() {
        let unknown = ONE.replace("main_url", "main_ulr").replace(
            "rtsp://u:p@10.0.0.2/main",
            "rtsp://admin:hunter2@10.0.0.2/main",
        );
        let err = parse(&unknown).unwrap_err();
        assert!(matches!(err, ConfigError::Parse(_)));
        assert!(!err.to_string().contains("hunter2"), "{err}");

        let bad_timeout = format!("fullscreen_timeout_secs = \"rtsp://u:hunter2@x\"\n{ONE}");
        let bad_codec = ONE.replace("\"h265\"", "\"rtsp://u:hunter2@x\"");
        for src in [bad_timeout, bad_codec] {
            let err = parse(&src).unwrap_err();
            assert!(matches!(err, ConfigError::Parse(_)));
            assert!(!err.to_string().contains("hunter2"), "{err}");
        }

        let unterminated = ONE.replace("\"rtsp://u:p@10.0.0.2/sub\"", "\"rtsp://u:hunter2@x/sub");
        let err = parse(&unterminated).unwrap_err();
        assert!(matches!(err, ConfigError::Parse(_)));
        assert!(!err.to_string().contains("hunter2"), "{err}");
    }
    #[test]
    fn rejects_non_rtsp_url() {
        assert!(matches!(
            parse(&ONE.replace("rtsp://u:p@10.0.0.2/sub", "http://x/sub")),
            Err(ConfigError::BadUrl { .. })
        ));
    }
    #[test]
    fn accepts_testsrc_url() {
        assert!(parse(&ONE.replace("rtsp://u:p@10.0.0.2/sub", "testsrc://ball")).is_ok());
    }
    #[test]
    fn rejects_zero_timeout() {
        assert!(matches!(
            parse(&format!("fullscreen_timeout_secs = 0\n{ONE}")),
            Err(ConfigError::ZeroTimeout)
        ));
    }
    #[test]
    fn bad_url_message_hides_password() {
        let err = parse(&ONE.replace("rtsp://u:p@10.0.0.2/sub", "ftp://u:secret@x/")).unwrap_err();
        assert!(!err.to_string().contains("secret"));
    }
    #[test]
    fn names_are_trimmed() {
        let c = parse(&ONE.replace("Driveway", "  Driveway ")).unwrap();
        assert_eq!(c.cameras[0].name, "Driveway");
    }
    #[test]
    fn load_missing_file_is_io_error() {
        assert!(matches!(
            load(std::path::Path::new("/nonexistent/camwall.toml")),
            Err(ConfigError::Io(_))
        ));
    }

    #[test]
    fn example_config_parses() {
        let cfg = parse(include_str!("../../../deploy/config.example.toml")).unwrap();
        assert_eq!(cfg.cameras.len(), 1);
    }
}
