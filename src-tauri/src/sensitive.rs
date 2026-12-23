//! Shared credential patterns for local policy validation and outward-facing review text.
use regex_lite::Regex;
use std::sync::OnceLock;

pub(crate) fn detect(text: &str) -> Vec<&'static str> {
    static RULES: OnceLock<Vec<(&str, Regex)>> = OnceLock::new();
    RULES
        .get_or_init(|| {
            let pats: [(&str, &str); 6] = [
                (
                    "GitHub token",
                    r"\b(gh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{40,})",
                ),
                ("GitLab token", r"\bglpat-[A-Za-z0-9_-]{20,}"),
                ("API key", r"\bsk-[A-Za-z0-9_-]{20,}"),
                ("Slack token", r"\bxox[abposr]-[A-Za-z0-9-]{10,}"),
                ("AWS key", r"\bAKIA[0-9A-Z]{16}\b"),
                ("private key", r"-----BEGIN [A-Z ]*PRIVATE KEY-----"),
            ];

            pats.into_iter()
                .map(|(name, pattern)| (name, Regex::new(pattern).expect("credential pattern")))
                .collect()
        })
        .iter()
        .filter_map(|(name, pattern)| pattern.is_match(text).then_some(*name))
        .collect()
}
