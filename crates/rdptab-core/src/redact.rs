//! Privacy redaction helpers for safe diagnostic and `doctor` output.

/// Redacts a hostname or IP address into a deterministic RFC 5737 / `.example.invalid` placeholder.
pub fn redact_host(host: &str) -> String {
    if host.trim().is_empty() {
        return String::new();
    }
    if host.parse::<std::net::IpAddr>().is_ok() {
        "192.0.2.10".to_owned()
    } else {
        "host-1.example.invalid".to_owned()
    }
}

/// Redacts a username while preserving whether a domain prefix was present.
pub fn redact_user(user: &str) -> String {
    if user.trim().is_empty() {
        return String::new();
    }
    if user.contains('\\') {
        "DOMAIN\\user".to_owned()
    } else if user.contains('@') {
        "user@example.invalid".to_owned()
    } else {
        "user".to_owned()
    }
}

/// Redacts local user profile segments inside filesystem paths.
pub fn redact_path(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    for prefix in ["/Users/", "C:/Users/", "c:/Users/", "/home/"] {
        if let Some(idx) = normalized.find(prefix) {
            let after_prefix = &normalized[idx + prefix.len()..];
            let rest = after_prefix
                .find('/')
                .map_or("", |slash| &after_prefix[slash..]);
            return format!("{}{}<user>{}", &normalized[..idx], prefix, rest);
        }
    }
    path.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_hosts_users_and_profile_paths() {
        assert_eq!(redact_host("198.51.100.7"), "192.0.2.10");
        assert_eq!(redact_host("dc01.internal.local"), "host-1.example.invalid");
        assert_eq!(redact_user("CORP\\alice"), "DOMAIN\\user");
        assert_eq!(redact_user("alice@corp.local"), "user@example.invalid");
        assert_eq!(
            redact_path(r"C:\Users\alice\Documents\servers.rdp"),
            "C:/Users/<user>/Documents/servers.rdp"
        );
        assert_eq!(
            redact_path("/home/alice/.config/rdptab"),
            "/home/<user>/.config/rdptab"
        );
    }
}
