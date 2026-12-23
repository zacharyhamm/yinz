//! Which URLs Yinz opens outside itself, shared by the context menu and the clients that open them.

const ALLOWED_SCHEMES: [&str; 6] = ["http", "https", "ftp", "ftps", "mailto", "file"];

pub fn scheme_of(uri: &str) -> Option<&str> {
    let (scheme, _) = uri.split_once(':')?;
    if scheme.is_empty() {
        return None;
    }
    Some(scheme)
}

pub fn is_openable(uri: &str) -> bool {
    if uri.is_empty() || uri.len() > 2048 {
        return false;
    }
    if uri.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let Some(scheme) = scheme_of(uri) else {
        return false;
    };
    if !scheme
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return false;
    }
    ALLOWED_SCHEMES
        .iter()
        .any(|allowed| scheme.eq_ignore_ascii_case(allowed))
}
