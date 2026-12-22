//! Built-in literal detection pattern sets.
//!
//! These are intentionally simple literal fragments, not regular expressions.
//! The pattern sets are toggled through `detection.builtin.*`.

use crate::config::model::BuiltinConfig;

/// One built-in literal pattern tied to a rule name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuiltinPattern {
    /// Rule name reported in logs, e.g. `sql_injection`.
    pub set: &'static str,
    /// Literal bytes to match.
    pub pattern: &'static [u8],
    /// Whether ASCII matching is case-insensitive.
    pub case_insensitive: bool,
}

const SQL_INJECTION: &[&[u8]] = &[
    b"' or 1=1",
    b"\" or 1=1",
    b"or 1=1",
    b"' or '1'='1",
    b"union select",
    b"union all select",
    b"--",
    b"/*",
    b"'; drop table",
    b"sleep(",
    b"benchmark(",
];

const PATH_TRAVERSAL: &[&[u8]] = &[
    b"../",
    b"..\\",
    b"%2e%2e%2f",
    b"%2e%2e/",
    b"..%2f",
    b"%2e%2e%5c",
    b"..%5c",
    b"%2e%2e\\",
];

const XSS: &[&[u8]] = &[
    b"<script",
    b"</script",
    b"javascript:",
    b"vbscript:",
    b"onerror=",
    b"onload=",
    b"onclick=",
    b"onmouseover=",
    b"<iframe",
    b"<img",
    b"eval(",
];

const COMMAND_INJECTION: &[&[u8]] = &[
    b"; rm",
    b";rm",
    b"&& cat",
    b"&&cat",
    b"| cat",
    b"|cat",
    b"$(",
    b"`",
    b"; sh",
    b";sh",
    b"; cat",
    b";cat",
    b"/bin/sh",
    b"/bin/bash",
];

const NULL_BYTES: &[&[u8]] = &[b"%00", b"\x00"];

/// Returns all enabled built-in patterns in deterministic order.
pub fn enabled_patterns(config: &BuiltinConfig) -> Vec<BuiltinPattern> {
    let mut patterns = Vec::new();
    if config.sql_injection {
        add_set(&mut patterns, "sql_injection", SQL_INJECTION);
    }
    if config.path_traversal {
        add_set(&mut patterns, "path_traversal", PATH_TRAVERSAL);
    }
    if config.xss {
        add_set(&mut patterns, "xss", XSS);
    }
    if config.command_injection {
        add_set(&mut patterns, "command_injection", COMMAND_INJECTION);
    }
    if config.null_bytes {
        add_set(&mut patterns, "null_bytes", NULL_BYTES);
    }
    patterns
}

fn add_set(
    patterns: &mut Vec<BuiltinPattern>,
    set: &'static str,
    values: &'static [&'static [u8]],
) {
    patterns.extend(values.iter().map(|pattern| BuiltinPattern {
        set,
        pattern,
        // Case-insensitive ASCII matching keeps encoded uppercase forms and
        // keyword casing covered without user-supplied regexes.
        case_insensitive: true,
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_sets_are_enabled_by_default() {
        let patterns = enabled_patterns(&BuiltinConfig::default());
        for set in [
            "sql_injection",
            "path_traversal",
            "xss",
            "command_injection",
            "null_bytes",
        ] {
            assert!(patterns.iter().any(|pattern| pattern.set == set), "{set}");
        }
        assert!(patterns.iter().all(|pattern| !pattern.pattern.is_empty()));
    }

    #[test]
    fn disabled_sets_are_omitted() {
        let config = BuiltinConfig {
            sql_injection: false,
            path_traversal: false,
            xss: false,
            command_injection: false,
            null_bytes: true,
        };
        let patterns = enabled_patterns(&config);
        assert!(patterns.iter().all(|pattern| pattern.set == "null_bytes"));
    }
}
