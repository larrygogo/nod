//! Shared credential patterns for local policy validation and outward-facing review text.
use regex_lite::Regex;
use std::sync::OnceLock;

pub(crate) fn detect(text: &str) -> Vec<&'static str> {
    static RULES: OnceLock<Vec<(&str, Regex)>> = OnceLock::new();
    RULES
        .get_or_init(|| {
            let pats: [(&str, &str); 13] = [
                (
                    "GitHub token",
                    r"\b(gh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{40,})",
                ),
                ("GitLab token", r"\bglpat-[A-Za-z0-9_-]{20,}"),
                ("GitLab token", r"\b(glft|gldt|glsoat)-[A-Za-z0-9_-]{20,}"),
                ("API key", r"\bsk-[A-Za-z0-9_-]{20,}"),
                ("Slack token", r"\bxox[abposr]-[A-Za-z0-9-]{10,}"),
                ("AWS key", r"\bAKIA[0-9A-Z]{16}\b"),
                ("AWS STS key", r"\bASIA[0-9A-Z]{16}\b"),
                ("Google API key", r"\bAIza[0-9A-Za-z_-]{35}\b"),
                ("HuggingFace token", r"\bhf_[A-Za-z0-9]{20,}"),
                ("npm token", r"\bnpm_[A-Za-z0-9]{20,}"),
                (
                    "JWT",
                    r"\beyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}",
                ),
                ("URL credentials", r"https?://[^\s/:@]+:[^\s/@]+@"),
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

#[cfg(test)]
mod tests {
    use super::detect;

    #[test]
    fn detects_added_credential_patterns() {
        let cases = [
            ("ASIAIOSFODNN7EXAMPLE", "AWS STS key"),
            ("AIzaSyA12345678901234567890123456789012", "Google API key"),
            ("glft-0123456789abcdefghij", "GitLab token"),
            ("gldt-0123456789abcdefghij", "GitLab token"),
            ("glsoat-0123456789abcdefghij", "GitLab token"),
            ("hf_0123456789abcdefghij", "HuggingFace token"),
            ("npm_0123456789abcdefghij", "npm token"),
            (
                "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U",
                "JWT",
            ),
            ("https://user:secret@example.com/repo.git", "URL credentials"),
        ];
        for (input, label) in cases {
            assert!(
                detect(input).contains(&label),
                "expected {label} for {input}"
            );
        }
        assert!(detect("https://example.com/user/repo").is_empty());
        assert!(detect("plain text with no secrets").is_empty());
    }
}
