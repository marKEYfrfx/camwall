//! Helpers for keeping camera credentials out of logs and error messages.

/// Replace the password in a URL's userinfo with `***`.
///
/// Returns `"<unparseable url>"` when the input has no `://`.
pub fn redact_url(url: &str) -> String {
    let Some(scheme_end) = url.find("://") else {
        return "<unparseable url>".to_string();
    };
    let auth_start = scheme_end + 3;
    let auth_len = url[auth_start..]
        .find('/')
        .unwrap_or(url.len() - auth_start);
    let auth_end = auth_start + auth_len;

    format!(
        "{}{}{}",
        &url[..auth_start],
        mask_password(&url[auth_start..auth_end]),
        &url[auth_end..]
    )
}

/// Mask the password in every URL found inside free text (for example an
/// error message that echoes a config value). An authority runs from after
/// `://` to the first `/`, whitespace, `"`, backtick, `'` or end of text.
/// Text without credentials is returned unchanged.
pub fn redact_in_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find("://") {
        let auth_start = pos + 3;
        out.push_str(&rest[..auth_start]);
        let after = &rest[auth_start..];
        let auth_len = after
            .find(|c: char| c == '/' || c.is_whitespace() || matches!(c, '"' | '`' | '\''))
            .unwrap_or(after.len());
        out.push_str(&mask_password(&after[..auth_len]));
        rest = &after[auth_len..];
    }
    out.push_str(rest);
    out
}

/// Given a URL authority (`user:pass@host:port`), replace the password with
/// `***`. Authorities without a password are returned unchanged.
fn mask_password(authority: &str) -> String {
    let Some(at) = authority.rfind('@') else {
        return authority.to_string();
    };
    let userinfo = &authority[..at];
    let Some(colon) = userinfo.find(':') else {
        return authority.to_string();
    };
    format!("{}:***{}", &userinfo[..colon], &authority[at..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_password() {
        assert_eq!(
            redact_url("rtsp://admin:hunter2@10.0.0.2:554/x"),
            "rtsp://admin:***@10.0.0.2:554/x"
        );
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
    fn text_masks_echoed_url() {
        assert_eq!(
            redact_in_text(r#"invalid type: string "rtsp://u:hunter2@x", expected u64"#),
            r#"invalid type: string "rtsp://u:***@x", expected u64"#
        );
        assert_eq!(
            redact_in_text("unknown variant `rtsp://u:hunter2@x`, expected `h264`"),
            "unknown variant `rtsp://u:***@x`, expected `h264`"
        );
    }
    #[test]
    fn text_masks_multiple_urls() {
        assert_eq!(
            redact_in_text("a rtsp://u:p1@h1/x and rtsp://v:p2@h2:554 end"),
            "a rtsp://u:***@h1/x and rtsp://v:***@h2:554 end"
        );
    }
    #[test]
    fn text_without_urls_unchanged() {
        assert_eq!(redact_in_text("expected u64, got 5"), "expected u64, got 5");
        assert_eq!(redact_in_text("rtsp://10.0.0.2/x"), "rtsp://10.0.0.2/x");
    }
    #[test]
    fn unparseable() {
        assert_eq!(redact_url("not a url"), "<unparseable url>");
    }
}
