//! The friend link as the app shows and reads it:
//! `twangthang://friend#<payload>`, and the copy line
//! `Play Twang Thang with me: twangthang://friend#…`.
//!
//! The wire is `decented-invite` (friend-link-kit); this is only the app's wording and the
//! places a link can arrive from (an OS intent, the clipboard, a paste).

use decented_signet::FriendLink;

/// The scheme and host the app puts in a link it shares.
pub const SHARE_PREFIX: &str = "twangthang://friend";

/// The share sheet's subject.
pub const SHARE_SUBJECT: &str = "Play Twang Thang with me";

/// The line a share sheet or a copy carries.
pub fn copy_line(link: &FriendLink) -> String {
    format!("Play Twang Thang with me: {}", link.encode(SHARE_PREFIX))
}

/// A link in pasted text (the link alone, or the whole copy line), or the
/// reason in plain words.
pub fn find_in(text: &str, now: u64) -> Result<FriendLink, &'static str> {
    use decented_signet::FriendLinkError as E;
    if text.len() > 8192 {
        return Err("That doesn't look like a friend link.");
    }
    FriendLink::find_in(text, now).map_err(|e| match e {
        E::NotFound => "No friend link found there.",
        E::Expired => "That friend link has expired.",
        _ => "That friend link isn't valid.",
    })
}

/// What an OS launch URL is, as far as friend links go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Launch {
    Link(FriendLink),
    /// On our friend address, but not a good link: the words to tell the player.
    Invalid(&'static str),
    /// Not a friend link at all.
    Other,
}

pub fn classify(url: &str, now: u64) -> Launch {
    if !url.trim().to_ascii_lowercase().starts_with("twangthang://friend") {
        return Launch::Other;
    }
    match find_in(url, now) {
        Ok(l) => Launch::Link(l),
        Err(e) => Launch::Invalid(e),
    }
}

/// "6 days", "5 hours", "12 minutes" until `exp`.
pub fn expires_in(exp: u64, now: u64) -> String {
    let left = exp.saturating_sub(now);
    let (n, unit) = match left {
        0..=3_599 => ((left / 60).max(1), "minute"),
        3_600..=86_399 => (left / 3_600, "hour"),
        _ => (left / 86_400, "day"),
    };
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::Keys;

    const NOW: u64 = 1_800_000_000;

    fn link() -> FriendLink {
        FriendLink::new(Keys::generate().public_key(), vec!["wss://r.example".into()], "twangthang", NOW, 7 * 86_400).unwrap()
    }

    #[test]
    fn the_copy_line_is_found_again_and_a_bare_link_too() {
        let l = link();
        let line = copy_line(&l);
        assert!(line.starts_with("Play Twang Thang with me: twangthang://friend#"));
        assert_eq!(find_in(&line, NOW).unwrap(), l);
        assert_eq!(find_in(&l.encode(SHARE_PREFIX), NOW).unwrap(), l);
        assert_eq!(find_in(&format!("hey!\n{line}\nthanks"), NOW).unwrap(), l);
        assert_eq!(find_in("nothing here", NOW), Err("No friend link found there."));
        assert_eq!(find_in(&line, l.exp), Err("That friend link has expired."));
        assert_eq!(find_in("twangthang://friend#abc", NOW), Err("That friend link isn't valid."));
    }

    #[test]
    fn launch_urls_are_sorted() {
        let l = link();
        assert_eq!(classify(&l.encode(SHARE_PREFIX), NOW), Launch::Link(l.clone()));
        assert_eq!(classify("TWANGTHANG://friend#zzz", NOW), Launch::Invalid("That friend link isn't valid."));
        assert_eq!(classify("twangthang://join#KMTRWX", NOW), Launch::Other);
        assert_eq!(classify("twangthang://signin?x=1", NOW), Launch::Other);
    }

    #[test]
    fn expiry_in_words() {
        assert_eq!(expires_in(NOW + 6 * 86_400 + 5, NOW), "6 days");
        assert_eq!(expires_in(NOW + 86_400, NOW), "1 day");
        assert_eq!(expires_in(NOW + 5 * 3_600, NOW), "5 hours");
        assert_eq!(expires_in(NOW + 120, NOW), "2 minutes");
        assert_eq!(expires_in(NOW + 5, NOW), "1 minute");
        assert_eq!(expires_in(NOW - 5, NOW), "1 minute");
    }
}
