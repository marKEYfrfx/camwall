//! Helpers for keeping camera credentials out of logs and error messages.

/// Replace the password in a URL's userinfo with `***`.
///
/// Returns `"<unparseable url>"` when the input has no `://`.
pub fn redact_url(url: &str) -> String {
    let Some(scheme_end) = url.find("://") else {
        return "<unparseable url>".to_string();
    };
    let auth_start = scheme_end + 3;
    let auth_len = url[auth_start..].find('/').unwrap_or(url.len() - auth_start);
    let authority = &url[auth_start..auth_start + auth_len];

    let Some(at) = authority.rfind('@') else {
        return url.to_string();
    };
    let userinfo = &authority[..at];
    let Some(colon) = userinfo.find(':') else {
        return url.to_string();
    };
    format!(
        "{}{}:***{}",
        &url[..auth_start],
        &userinfo[..colon],
        &url[auth_start + at..]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_password() {
        assert_eq!(redact_url("rtsp://admin:hunter2@10.0.0.2:554/x"), "rtsp://admin:***@10.0.0.2:554/x");
    }
    #[test]
    fn no_userinfo_unchanged() {
        assert_eq!(redact_url("rtsp://10.0.0.2/x"), "rtsp://10.0.0.2/x");
    }
    #[test]
    fn user_without_password_unchanged() {
        assert_eq!(redact_url("rtsp://admin@host/x"), "rtsp://admin@host/x");
    }
    #[test]
    fn password_containing_at() {
        assert_eq!(redact_url("rtsp://u:p@ss@host/x"), "rtsp://u:***@host/x");
    }
    #[test]
    fn unparseable() {
        assert_eq!(redact_url("not a url"), "<unparseable url>");
    }
}
