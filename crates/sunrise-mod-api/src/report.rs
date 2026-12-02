//! Text a mod keeps for a bug report, as the engine keeps its own.
use sunrise_system::scrub::Scrubber;

/// `text` as the engine's bug reports and repro exports keep it: each of `private_terms` (a
/// world's name, a server's address, an account name) becomes `<private>` wherever it appears,
/// then the user folder's name in paths and this machine's user name become `<user>`, e-mail
/// addresses `<email>`, IP addresses `<ip>` and UUIDs `<uuid>`, and the host of a
/// `Connecting to <host>, <port>` line `<private>`. Terms under 3 characters are ignored, as
/// they would blank out ordinary words; longer terms are replaced first.
///
/// It is the engine's one scrubber (`sunrise-system`'s), so a mod's report hides what the
/// engine's would. It needs no host and runs on any thread: a mod scrubs a large log on its own
/// thread, not in a frame. Cost: one pass over `text` per term and per rule.
pub fn scrub_for_report(text: &str, private_terms: &[&str]) -> String {
    private_terms
        .iter()
        .fold(Scrubber::new(), |scrubber, term| scrubber.term(*term))
        .scrub(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_terms_and_the_scrubbers_own_rules_are_hidden() {
        let text = "Saved Secret World to 10.0.0.7 as a@b.example, id \
                    123e4567-e89b-12d3-a456-426614174000; ab stays";
        assert_eq!(
            scrub_for_report(text, &["Secret World", "ab"]),
            "Saved <private> to <ip> as <email>, id <uuid>; ab stays"
        );
    }
}
