//! The one invite link: `twangthang://join#<CODE>`, and the lines
//! and pastes built around it.
//!
//! **No website links.** There is no website yet, so the app never emits an
//! `https://decented.org/twang/join#…` link. It still *accepts* that form
//! (and `http://`, `www.`), so a link made by an older build or by the
//! website, once it exists, opens the game.
//!
//! **No token.** Links used to read `…#CODE.token`. The token was the room's
//! LAN admission token (`HostHandle::lan_token`): random, handed out in the
//! LAN beacon, and rotated whenever the room opens or closes. A joiner never
//! used it. A link join goes by the code alone (relays), and a LAN join gets
//! its token from the beacon. So it carried nothing the code doesn't, and it
//! sat in a public QR and in every chat the link was pasted into, so links
//! no longer carry it. (The gift-wrapped contact invite still has a `token`
//! field in its payload; that is end-to-end encrypted to the invitee and is
//! unchanged.) A link with a `.suffix` after the code, as the old builds made,
//! still parses: the suffix is ignored.
//! The secret part sits in the fragment, so it never reaches the web server.

use decented_net::room::{display_code, normalize_code, CODE_LEN};

/// What the app emits: the custom scheme, registered in the manifest.
pub const INVITE_PREFIX: &str = "twangthang://join#";

/// The scheme form without the fragment.
pub const SCHEME_PREFIX: &str = "twangthang://join";

/// The https App Link form: accepted, never emitted.
const WEB_PREFIXES: [&str; 3] = ["https://decented.org/twang/join", "http://decented.org/twang/join", "https://www.decented.org/twang/join"];

/// Longest ignored suffix accepted after the code.
const MAX_SUFFIX: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InviteLink {
    pub code: String,
}

impl InviteLink {
    pub fn url(&self) -> String {
        format!("{INVITE_PREFIX}{}", self.code)
    }
}

fn suffix_ok(t: &str) -> bool {
    !t.is_empty() && t.len() <= MAX_SUFFIX && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Build the link (`None` if the code is malformed).
pub fn build(code: &str) -> Option<String> {
    let code = normalize_code(code)?;
    Some(InviteLink { code }.url())
}

/// The line the lobby's Copy button puts on the clipboard, ready for a chat:
/// `Join my Twang Thang game: KMT RWX  twangthang://join#KMTRWX`
/// (two spaces before the link). `None` if the code is malformed.
pub fn copy_line(code: &str) -> Option<String> {
    let code = normalize_code(code)?;
    let url = InviteLink { code: code.clone() }.url();
    Some(format!("Join my Twang Thang game: {}  {url}", display_code(&code)))
}

/// Share through a messenger; a new player also needs an installation route.
pub fn share_line(code: &str, download_url: Option<&str>) -> Option<String> {
    let mut line = copy_line(code)?;
    if let Some(url) = download_url {
        line.push_str(&format!("\n\nNeed the app? Download Twang Thang for Android: {url}\nInstall it, then open Play Friends > Join with Code and enter {}.", display_code(&normalize_code(code)?)));
    }
    Some(line)
}

pub fn share_game_line(download_url: &str) -> String {
    format!("Play Twang Thang with me!\nDownload the game for Android: {download_url}\nInstall it, then open the game and sign in with My Signet. I'll send you a room code when we're ready to play.")
}

/// Parse a link (also tolerates surrounding whitespace, `http://`, a `www.`
/// host, a trailing slash before the fragment, and the `twangthang://join`
/// scheme). Anything after a `.` behind the code is ignored.
pub fn parse(text: &str) -> Option<InviteLink> {
    let t = text.trim();
    let (head, frag) = t.split_once('#')?;
    let head = head.trim_end_matches('/');
    let ok = WEB_PREFIXES.iter().chain([&SCHEME_PREFIX]).any(|p| head.eq_ignore_ascii_case(p));
    if !ok {
        return None;
    }
    let code = match frag.split_once('.') {
        Some((code, suffix)) => suffix_ok(suffix).then_some(code)?,
        None => frag,
    };
    if code.chars().count() != CODE_LEN {
        return None;
    }
    Some(InviteLink { code: normalize_code(code)? })
}

/// What the OS opened the app with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Launch {
    /// A good invite link.
    Invite(InviteLink),
    /// An address on our invite path that is not a valid invite (a typo, a
    /// cut-off paste, an expired format): tell the player.
    Invalid,
    /// Something else we own and handle elsewhere (the `twangthang://signin`
    /// callback): not an invite, say nothing.
    Other,
}

/// Sort a launch URL into [`Launch`].
pub fn classify(url: &str) -> Launch {
    if let Some(l) = parse(url) {
        return Launch::Invite(l);
    }
    let t = url.trim().to_ascii_lowercase();
    let ours = ["https://decented.org/twang", "http://decented.org/twang", "https://www.decented.org/twang", SCHEME_PREFIX];
    if ours.iter().any(|p| t.starts_with(p)) {
        Launch::Invalid
    } else {
        Launch::Other
    }
}

/// Find an invite link anywhere in a blob of text (the clipboard check).
pub fn find_in(text: &str) -> Option<InviteLink> {
    if text.len() > 4096 {
        return None;
    }
    text.split_whitespace().find_map(|w| {
        let w = w.trim_end_matches(|c: char| ",.;:!?)>\"'".contains(c));
        (w.contains("decented.org/twang/join#") || w.to_ascii_lowercase().contains("twangthang://join#")).then(|| parse(w)).flatten()
    })
}

/// Pull a room code out of whatever was pasted: a bare code (`kmtrwx`,
/// `KMT RWX`, `kmt-rwx`), the whole line the Copy button makes, or just the
/// link. `None` if no code can be found. Order: an invite link anywhere in
/// the text; then the whole text as a code; then, in prose, the first
/// upper-case six-letter word or pair of adjacent upper-case three-letter
/// words (how a code is shown), so ordinary words are not mistaken for one.
pub fn extract_code(text: &str) -> Option<String> {
    if text.len() > 4096 {
        return None;
    }
    if let Some(l) = find_in(text) {
        return Some(l.code);
    }
    if let Some(c) = normalize_code(text) {
        return Some(c);
    }
    let words: Vec<&str> = text.split_whitespace().map(|w| w.trim_matches(|c: char| !c.is_ascii_alphabetic())).filter(|w| !w.is_empty()).collect();
    let upper = |w: &str| w.chars().all(|c| c.is_ascii_uppercase());
    for (i, w) in words.iter().enumerate() {
        if upper(w) && w.len() == CODE_LEN {
            if let Some(c) = normalize_code(w) {
                return Some(c);
            }
        }
        if let Some(next) = words.get(i + 1) {
            if upper(w) && upper(next) && w.len() == 3 && next.len() == 3 {
                if let Some(c) = normalize_code(&format!("{w}{next}")) {
                    return Some(c);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_and_parse_round_trip() {
        let url = build("kmt rwx").unwrap();
        assert_eq!(url, "twangthang://join#KMTRWX", "the app emits the scheme link, never a website link");
        assert_eq!(parse(&url), Some(InviteLink { code: "KMTRWX".into() }));
        assert_eq!(build("KMTRW"), None);
        assert_eq!(build("KMTRW2"), None);
    }

    #[test]
    fn parse_accepts_variants_and_ignores_an_old_style_suffix() {
        for good in [
            "https://decented.org/twang/join#KMTRWX",
            "  https://decented.org/twang/join#kmtrwx  ",
            "http://decented.org/twang/join#KMTRWX",
            "https://www.decented.org/twang/join/#KMTRWX",
            "HTTPS://DECENTED.ORG/twang/join#KMTRWX",
            "https://decented.org/twang/join#KMTRWX.00ff",
            "https://decented.org/twang/join#KMTRWX.tok_9-x",
            "twangthang://join#KMTRWX",
            "twangthang://join#KMTRWX.ff00",
        ] {
            assert_eq!(parse(good).map(|l| l.code), Some("KMTRWX".into()), "{good}");
        }
        // Whatever follows the code, the link is the same.
        assert_eq!(parse("twangthang://join#KMTRWX.ff00").unwrap().url(), "twangthang://join#KMTRWX");
        assert_eq!(parse("https://decented.org/twang/join#KMTRWX.ff00").unwrap().url(), "twangthang://join#KMTRWX", "an old https link is accepted and re-emitted as the scheme");
    }

    #[test]
    fn parse_rejects_bad_links() {
        for bad in [
            "https://evil.example/twang/join#KMTRWX",
            "https://decented.org/twang/join#KMTRWI",
            "https://decented.org/twang/join#KMT2WX",
            "https://decented.org/twang/join#ABC234",
            "https://decented.org/twang/join#KMTRW",
            "https://decented.org/twang/join#KMTRWXY",
            "https://decented.org/twang/join#KMTRWX.",
            "https://decented.org/twang/join#KMTRWX.a b",
            "https://decented.org/twang/join#",
            "https://decented.org/twang/join",
            "twangthang://join",
            "twangthang://join#nonsense",
            "twangthang://evil#KMTRWX",
            "other://join#KMTRWX",
            "KMTRWX",
            "KMTRWX.ff",
        ] {
            assert!(parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn classify_sorts_launch_urls() {
        let good = InviteLink { code: "KMTRWX".into() };
        assert_eq!(classify("https://decented.org/twang/join#KMTRWX"), Launch::Invite(good.clone()));
        assert_eq!(classify("twangthang://join#KMTRWX.ff00"), Launch::Invite(good));
        assert_eq!(classify("https://decented.org/twang/join#KMTRW"), Launch::Invalid, "short code");
        assert_eq!(classify("https://decented.org/twang/join#ABC234"), Launch::Invalid, "an old 31-character code");
        assert_eq!(classify("https://decented.org/twang/join"), Launch::Invalid, "no fragment");
        assert_eq!(classify("https://decented.org/twang/join#"), Launch::Invalid);
        assert_eq!(classify("HTTPS://DECENTED.ORG/twang/join#nonsense"), Launch::Invalid);
        assert_eq!(classify("twangthang://join"), Launch::Invalid);
        assert_eq!(classify("twangthang://signin"), Launch::Other, "the sign-in callback is not an invite");
        assert_eq!(classify("twangthang://signin?x=join"), Launch::Other);
        assert_eq!(classify("https://evil.example/twang/join#KMTRWX"), Launch::Other);
    }

    #[test]
    fn find_in_picks_a_link_out_of_text() {
        assert_eq!(find_in("join me! https://decented.org/twang/join#XYZNPQ see you").map(|l| l.code), Some("XYZNPQ".into()));
        assert_eq!(find_in("join me! twangthang://join#XYZNPQ see you").map(|l| l.code), Some("XYZNPQ".into()));
        assert_eq!(find_in("no link here"), None);
    }

    #[test]
    fn the_copy_line_has_the_spec_format() {
        assert_eq!(copy_line("kmtrwx").unwrap(), "Join my Twang Thang game: KMT RWX  twangthang://join#KMTRWX");
        assert!(!copy_line("kmtrwx").unwrap().contains("http"), "no website links");
        assert_eq!(copy_line("KMT1WX"), None);
    }

    #[test]
    fn sharing_includes_installation_help_and_keeps_the_code_pasteable() {
        let url = format!("https://nostr.download/{}.apk", "a".repeat(64));
        let shared = share_line("KMTRWX", Some(&url)).unwrap();
        assert!(shared.contains(&url));
        assert!(shared.contains("Install it"));
        assert_eq!(extract_code(&shared).as_deref(), Some("KMTRWX"));
        assert_eq!(share_line("KMTRWX", None), copy_line("KMTRWX"));
        assert!(share_game_line(&url).contains(&url));
    }

    #[test]
    fn paste_extracts_the_code_from_a_bare_code_the_whole_line_or_the_link() {
        let want = Some("KMTRWX".to_string());
        // A bare code, any way a person writes it.
        for bare in ["KMTRWX", "kmtrwx", "KMT RWX", "kmt rwx", "KMT-RWX", " kmt - rwx \n"] {
            assert_eq!(extract_code(bare), want, "{bare:?}");
        }
        // The whole line the Copy button makes, and only its link.
        let line = copy_line("KMTRWX").unwrap();
        assert_eq!(extract_code(&line), want);
        assert_eq!(extract_code("https://decented.org/twang/join#KMTRWX"), want, "an old https link");
        assert_eq!(extract_code("twangthang://join#KMTRWX"), want);
        assert_eq!(extract_code("twangthang://join#KMTRWX.ff00"), want);
        // Inside a chat message, with and without the link.
        assert_eq!(extract_code("hey! Join my Twang Thang game: KMT RWX  twangthang://join#KMTRWX thanks"), want);
        assert_eq!(extract_code("hey! Join my Twang Thang game: KMT RWX  https://decented.org/twang/join#KMTRWX thanks"), want);
        assert_eq!(extract_code("Join my Twang Thang game: KMT RWX"), want);
        assert_eq!(extract_code("Join my Twang Thang game: KMT RWX."), want);
        assert_eq!(extract_code("the code is KMTRWX, see you there"), want);
    }

    #[test]
    fn paste_finds_nothing_in_bad_input() {
        for bad in [
            "",
            "   ",
            "hello world",
            "please come and play with me",
            "KMTRW",
            "KMTRWXY",
            "KMT 1WX",
            "K7W3QP",
            "ABC234",
            "https://decented.org/twang/join#KMTRWI",
            "https://evil.example/twang/join#KMTRWX",
        ] {
            assert_eq!(extract_code(bad), None, "{bad:?}");
        }
        assert_eq!(extract_code(&"KMTRWX ".repeat(1000)), None, "too long to be a pasted code");
    }
}
