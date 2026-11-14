//! Platform glue: screen layout, pointer input, data directory, profile.

#[cfg(target_os = "android")]
pub mod android;
pub mod ble;
#[cfg(target_os = "android")]
pub mod ble_android;
pub mod ble_fake;
pub mod crash;
pub mod data_dir;
pub mod input;
pub mod lan;
pub mod lifecycle;
pub mod os;
pub mod touch_diary;
pub mod viewport;

pub use input::{Pointer, Tap, Thumbs, TouchPhase};
pub use viewport::{Insets, Rect, Viewport, FIELD_H, FIELD_W};

/// The hook that binds a socket talking to local peers to the Wi-Fi network, so
/// a VPN does not swallow it (Android only; `None` elsewhere).
pub fn lan_socket_hook() -> Option<decented_net::LanSocketHook> {
    #[cfg(target_os = "android")]
    {
        Some(android::lan_socket_hook())
    }
    #[cfg(not(target_os = "android"))]
    {
        None
    }
}

/// Whether a VPN is carrying the phone's internet traffic (Android's own
/// answer: any network with TRANSPORT_VPN; true when it cannot be asked). Always false elsewhere.
pub fn vpn_active() -> bool {
    #[cfg(target_os = "android")]
    {
        android::vpn_active()
    }
    #[cfg(not(target_os = "android"))]
    {
        false
    }
}

/// True on platforms whose primary input is touch.
pub const TOUCH_PLATFORM: bool = cfg!(target_os = "android");

/// Logical window size of the desktop build.
pub const DESKTOP_SIZE: (f32, f32) = (450.0, 900.0);

/// What a failed network step says when the app has no network access at all
/// (GrapheneOS's per-app Network permission is off; Android never prompts for it).
pub const NO_NETWORK: &str = "Twang Thang has no network access. Check its Network permission in Android's app settings.";

/// The app may not open sockets at all: creating a UDP socket is refused
/// (EACCES), as when Android's INTERNET access (GrapheneOS: the Network
/// permission) is off for this app. False whenever the socket opens.
pub fn no_network_access() -> bool {
    match std::net::UdpSocket::bind(("0.0.0.0", 0)) {
        Ok(_) => false,
        Err(e) => {
            let denied = e.kind() == std::io::ErrorKind::PermissionDenied;
            if denied {
                log::warn!("network: sockets are refused ({e}); the app has no network access");
            }
            denied
        }
    }
}

/// What a failed network step says when the phone has no way out: airplane
/// mode, Wi-Fi and mobile data off (ENETUNREACH).
pub const NO_CONNECTION: &str = "No internet connection. Check Wi-Fi or mobile data, then try again.";

/// What a failed lookup of a relay's address says (the host does not exist,
/// or the DNS server cannot be asked).
pub const NO_LOOKUP: &str = "Couldn't look up the relay's address. Check your internet connection.";

/// What the OS's words in a failure text say went wrong with the network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetFailure {
    /// The app may not use the network (EACCES / EPERM): its Network
    /// permission is off.
    Refused,
    /// No route (ENETUNREACH): airplane mode, no Wi-Fi or data.
    Unreachable,
    /// The address could not be looked up.
    Lookup,
}

/// Read the OS's own forms out of a failure text: `(os error N)` (Rust's
/// `io::Error` display), `code: N,` / `kind: ...` (its Debug), the resolver's
/// and libc's phrases for DNS and for no route. The bare words "permission
/// denied" are not enough: a relay's own reply (NIP-01 `restricted: permission
/// denied`) can say them. `None` for anything else, a relay rejection included.
pub fn classify_network_failure(why: &str) -> Option<NetFailure> {
    let w = why.to_ascii_lowercase();
    let code = |n: &str| w.contains(&format!("(os error {n})")) || w.contains(&format!("code: {n},"));
    // 1 EPERM, 13 EACCES, 101 ENETUNREACH.
    if code("1") || code("13") || w.contains("kind: permissiondenied") {
        return Some(NetFailure::Refused);
    }
    if code("101") || w.contains("kind: networkunreachable") || w.contains("network is unreachable") {
        return Some(NetFailure::Unreachable);
    }
    const LOOKUP: [&str; 7] = [
        "failed to lookup address",
        "name or service not known",
        "no address associated with hostname",
        "temporary failure in name resolution",
        "nodename nor servname",
        "dns error",
        "dns lookup",
    ];
    LOOKUP.iter().any(|p| w.contains(p)).then_some(NetFailure::Lookup)
}

/// `reason`, or [`NO_NETWORK`] when the app has no network access (`denied`).
pub fn network_or(denied: bool, reason: String) -> String {
    if denied {
        NO_NETWORK.to_string()
    } else {
        reason
    }
}

#[cfg(test)]
mod network_tests {
    use super::*;

    #[test]
    fn a_failure_says_no_network_access_only_when_sockets_are_refused() {
        assert!(!no_network_access(), "the test machine can open a socket");
        assert_eq!(network_or(false, "Couldn't reach the relays.".into()), "Couldn't reach the relays.");
        assert_eq!(network_or(true, "Couldn't reach the relays.".into()), NO_NETWORK);
    }

    #[test]
    fn the_operating_systems_own_words_are_told_apart() {
        use NetFailure::*;
        for (text, kind) in [
            ("IO error: Permission denied (os error 13)", Refused),
            ("Os { code: 13, kind: PermissionDenied, message: \"Permission denied\" }", Refused),
            ("Operation not permitted (os error 1)", Refused),
            ("Network is unreachable (os error 101)", Unreachable),
            ("Os { code: 101, kind: NetworkUnreachable, message: \"Network is unreachable\" }", Unreachable),
            ("relay.damus.io: IO error: Network is unreachable (os error 101) [Connect]", Unreachable),
            ("failed to lookup address information: Temporary failure in name resolution", Lookup),
            ("failed to lookup address information: Name or service not known", Lookup),
            ("failed to lookup address information: No address associated with hostname", Lookup),
            ("dns error: failed to lookup address information", Lookup),
        ] {
            assert_eq!(classify_network_failure(text), Some(kind), "{text}");
        }
        for no in [
            "blocked: not on the allow list",
            "auth-required: sign in first",
            "restricted: permission denied",
            "blocked: Permission denied for this pubkey",
            "relay said no to the event",
            "timed out",
            "Connection refused (os error 111)",
            "certificate has expired (os error 10)",
            "rate-limited: slow down (code: 12, retry)",
            "",
        ] {
            assert_eq!(classify_network_failure(no), None, "{no}");
        }
    }
}
