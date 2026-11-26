use std::path::Path;

/// Parse a DRM mode line such as `1600x900` or `1920x1080i`.
pub fn parse_mode(line: &str) -> Option<(u32, u32)> {
    let line = line.trim();
    let (w, rest) = split_digits(line);
    let rest = rest.strip_prefix('x')?;
    let (h, _suffix) = split_digits(rest);
    let (w, h) = (w.parse::<u32>().ok()?, h.parse::<u32>().ok()?);
    (w > 0 && h > 0).then_some((w, h))
}

fn split_digits(s: &str) -> (&str, &str) {
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    s.split_at(end)
}

/// Walk a DRM sysfs root and return the preferred mode of the first
/// connected connector (sorted by name).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn detect_display_in(root: &Path) -> Option<(u32, u32)> {
    let mut entries: Vec<_> = std::fs::read_dir(root)
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().contains('-'))
        .collect();
    entries.sort_by_key(|e| e.file_name());
    entries.into_iter().find_map(|e| {
        let dir = e.path();
        let status = std::fs::read_to_string(dir.join("status")).ok()?;
        if status.trim() != "connected" {
            return None;
        }
        let modes = std::fs::read_to_string(dir.join("modes")).ok()?;
        parse_mode(modes.lines().next()?)
    })
}

/// Detect the connected display's resolution (Linux DRM only).
#[cfg(target_os = "linux")]
pub fn detect_display() -> Option<(u32, u32)> {
    detect_display_in(Path::new("/sys/class/drm"))
}

/// Detect the connected display's resolution (Linux DRM only).
#[cfg(not(target_os = "linux"))]
pub fn detect_display() -> Option<(u32, u32)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn parses_drm_mode_lines() {
        assert_eq!(parse_mode("1600x900\n"), Some((1600, 900)));
        assert_eq!(parse_mode("1920x1080i"), Some((1920, 1080)));
        assert_eq!(parse_mode(""), None);
        assert_eq!(parse_mode("0x900"), None);
        assert_eq!(parse_mode("abc"), None);
        assert_eq!(parse_mode("1920x"), None);
    }
    #[test]
    fn detects_first_connected_connector() {
        let root = std::env::temp_dir().join(format!("camwall-drm-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let a = root.join("card1-HDMI-A-1");
        let b = root.join("card1-HDMI-A-2");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::create_dir_all(root.join("card1")).unwrap();
        fs::write(a.join("status"), "connected\n").unwrap();
        fs::write(a.join("modes"), "1600x900\n1280x720\n").unwrap();
        fs::write(b.join("status"), "disconnected\n").unwrap();
        let got = detect_display_in(&root);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(got, Some((1600, 900)));
    }
}
