//! Compiled literal sequence matcher.

use aho_corasick::{AhoCorasick, AhoCorasickBuilder};
use http::HeaderMap;
use percent_encoding::percent_decode_str;

use super::builtin::enabled_patterns;
use crate::config::model::{
    BuiltinConfig, DetectionAction, DetectionConfig, InspectPart, SequenceType,
};

/// Error returned while compiling detection settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectionCompileError {
    /// Index of a custom sequence that failed, when applicable.
    pub custom_sequence_index: Option<usize>,
    /// Human-readable reason.
    pub message: &'static str,
}

impl DetectionCompileError {
    fn matcher(message: &'static str) -> Self {
        Self {
            custom_sequence_index: None,
            message,
        }
    }

    fn custom(index: usize, message: &'static str) -> Self {
        Self {
            custom_sequence_index: Some(index),
            message,
        }
    }
}

/// Compiled, immutable detection configuration.
#[derive(Debug, Clone)]
pub struct CompiledDetection {
    enabled: bool,
    action: DetectionAction,
    inspect_path: bool,
    inspect_query: bool,
    inspect_headers: bool,
    inspect_body: bool,
    max_body_bytes: usize,
    sensitive: Option<CompiledMatcher>,
    insensitive: Option<CompiledMatcher>,
}

impl CompiledDetection {
    /// Compiles detection settings into immutable Aho-Corasick automatons.
    pub fn compile(config: &DetectionConfig) -> Result<Self, DetectionCompileError> {
        let mut sensitive_entries: Vec<(Vec<u8>, String)> = Vec::new();
        let mut insensitive_entries: Vec<(Vec<u8>, String)> = Vec::new();

        for builtin in enabled_patterns(&config.builtin) {
            let target = if builtin.case_insensitive {
                &mut insensitive_entries
            } else {
                &mut sensitive_entries
            };
            target.push((builtin.pattern.to_vec(), builtin.set.to_owned()));
        }

        for (index, sequence) in config.custom_sequences.iter().enumerate() {
            let (bytes, case_insensitive) = match sequence.sequence_type {
                SequenceType::Text => (
                    sequence.value.as_bytes().to_vec(),
                    sequence.case_insensitive,
                ),
                SequenceType::Hex => (
                    decode_hex(&sequence.value).ok_or_else(|| {
                        DetectionCompileError::custom(index, "invalid hex sequence")
                    })?,
                    false,
                ),
            };
            if bytes.is_empty() {
                return Err(DetectionCompileError::custom(
                    index,
                    "sequence must not be empty",
                ));
            }
            if case_insensitive {
                insensitive_entries.push((bytes, sequence.name.clone()));
            } else {
                sensitive_entries.push((bytes, sequence.name.clone()));
            }
        }

        let sensitive = build_matcher(sensitive_entries, false)?;
        let insensitive = build_matcher(insensitive_entries, true)?;

        let inspect_path = config.inspect.contains(&InspectPart::Path);
        let inspect_query = config.inspect.contains(&InspectPart::Query);
        let inspect_headers = config.inspect.contains(&InspectPart::Headers);
        let inspect_body = config.inspect.contains(&InspectPart::Body);

        Ok(Self {
            enabled: config.enabled,
            action: config.action,
            inspect_path,
            inspect_query,
            inspect_headers,
            inspect_body,
            max_body_bytes: usize::try_from(config.max_body_bytes).unwrap_or(usize::MAX),
            sensitive,
            insensitive,
        })
    }

    /// Whether detection is enabled.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Action configured for a detection match.
    pub fn action(&self) -> DetectionAction {
        self.action
    }

    /// Maximum body prefix bytes that are inspected.
    pub fn max_body_bytes(&self) -> usize {
        self.max_body_bytes
    }

    /// Whether the request pipeline needs to read a body prefix before
    /// forwarding.
    pub fn requires_body_prefix(&self) -> bool {
        self.enabled
            && self.inspect_body
            && self.max_body_bytes > 0
            && (self.sensitive.is_some() || self.insensitive.is_some())
    }

    /// Scans the configured request parts and returns the matched rule name.
    ///
    /// Path and query strings are scanned both raw and percent-decoded. Header
    /// names and values are scanned raw. The body prefix is truncated to
    /// `max_body_bytes` even if the caller passes more.
    pub fn scan(
        &self,
        path: &str,
        query: Option<&str>,
        headers: &HeaderMap,
        body_prefix: &[u8],
    ) -> Option<String> {
        if !self.enabled {
            return None;
        }

        if self.inspect_path
            && let Some(rule) = self.scan_text_raw_and_decoded(path)
        {
            return Some(rule);
        }

        if self.inspect_query
            && let Some(query) = query
            && let Some(rule) = self.scan_text_raw_and_decoded(query)
        {
            return Some(rule);
        }

        if self.inspect_headers {
            for (name, value) in headers {
                if let Some(rule) = self.scan_bytes(name.as_str().as_bytes()) {
                    return Some(rule);
                }
                if let Some(rule) = self.scan_bytes(value.as_bytes()) {
                    return Some(rule);
                }
            }
        }

        if self.inspect_body {
            let len = body_prefix.len().min(self.max_body_bytes);
            if len > 0
                && let Some(rule) = self.scan_bytes(&body_prefix[..len])
            {
                return Some(rule);
            }
        }

        None
    }

    /// Scans one byte slice.
    pub fn scan_bytes(&self, bytes: &[u8]) -> Option<String> {
        if !self.enabled {
            return None;
        }
        let sensitive = self
            .sensitive
            .as_ref()
            .and_then(|matcher| matcher.find_with_position(bytes));
        let insensitive = self
            .insensitive
            .as_ref()
            .and_then(|matcher| matcher.find_with_position(bytes));

        match (sensitive, insensitive) {
            (Some((left_pos, left_rule)), Some((right_pos, right_rule))) => {
                if left_pos <= right_pos {
                    Some(left_rule)
                } else {
                    Some(right_rule)
                }
            }
            (Some((_, rule)), None) | (None, Some((_, rule))) => Some(rule),
            (None, None) => None,
        }
    }

    fn scan_text_raw_and_decoded(&self, value: &str) -> Option<String> {
        if let Some(rule) = self.scan_bytes(value.as_bytes()) {
            return Some(rule);
        }
        let decoded = percent_decode_str(value).collect::<Vec<u8>>();
        if decoded != value.as_bytes() {
            self.scan_bytes(&decoded)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone)]
struct CompiledMatcher {
    automaton: AhoCorasick,
    rules: Vec<String>,
}

impl CompiledMatcher {
    fn find_with_position(&self, haystack: &[u8]) -> Option<(usize, String)> {
        let matched = self.automaton.find(haystack)?;
        let rule = self.rules.get(matched.pattern().as_usize())?.clone();
        Some((matched.start(), rule))
    }
}

fn build_matcher(
    entries: Vec<(Vec<u8>, String)>,
    case_insensitive: bool,
) -> Result<Option<CompiledMatcher>, DetectionCompileError> {
    let mut patterns: Vec<Vec<u8>> = Vec::new();
    let mut rules: Vec<String> = Vec::new();
    for (pattern, rule) in entries {
        if pattern.is_empty() {
            continue;
        }
        if patterns.iter().any(|existing| existing == &pattern) {
            continue;
        }
        patterns.push(pattern);
        rules.push(rule);
    }
    if patterns.is_empty() {
        return Ok(None);
    }

    let automaton = AhoCorasickBuilder::new()
        .ascii_case_insensitive(case_insensitive)
        .build(&patterns)
        .map_err(|_| DetectionCompileError::matcher("failed to build detection matcher"))?;

    Ok(Some(CompiledMatcher { automaton, rules }))
}

fn decode_hex(value: &str) -> Option<Vec<u8>> {
    if !value.len().is_multiple_of(2) || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let high = hex_value(pair[0])?;
        let low = hex_value(pair[1])?;
        decoded.push((high << 4) | low);
    }
    Some(decoded)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Convenience constructor using the default built-in set configuration.
pub fn default_builtin_config() -> BuiltinConfig {
    BuiltinConfig::default()
}

#[cfg(test)]
mod tests {
    use http::HeaderName;

    use super::*;
    use crate::config::model::{BuiltinConfig, CustomSequence};

    fn detection(config: DetectionConfig) -> CompiledDetection {
        CompiledDetection::compile(&config).unwrap()
    }

    fn only_custom(sequences: Vec<CustomSequence>) -> CompiledDetection {
        detection(DetectionConfig {
            builtin: BuiltinConfig {
                sql_injection: false,
                path_traversal: false,
                xss: false,
                command_injection: false,
                null_bytes: false,
            },
            custom_sequences: sequences,
            ..DetectionConfig::default()
        })
    }

    #[test]
    fn detects_each_builtin_set() {
        let compiled = detection(DetectionConfig::default());
        let headers = HeaderMap::new();

        let cases = [
            ("/search", Some("q=1 OR 1=1"), "sql_injection"),
            ("/static/../../etc/passwd", None, "path_traversal"),
            ("/<script>alert(1)</script>", None, "xss"),
            ("/run; rm -rf /", None, "command_injection"),
            ("/bad\x00path", None, "null_bytes"),
        ];

        for (path, query, expected) in cases {
            assert_eq!(
                compiled.scan(path, query, &headers, b"").as_deref(),
                Some(expected),
                "path={path:?} query={query:?}"
            );
        }
        assert_eq!(compiled.scan("/ok", None, &headers, b""), None);
        assert_eq!(
            compiled
                .scan("/run", Some("x=%00"), &headers, b"")
                .as_deref(),
            Some("null_bytes")
        );
        assert_eq!(
            compiled
                .scan("/x", Some("q=<script>alert(1)</script>"), &headers, b"")
                .as_deref(),
            Some("xss")
        );
    }

    #[test]
    fn builtin_sets_can_be_disabled() {
        let compiled = detection(DetectionConfig {
            builtin: BuiltinConfig {
                sql_injection: false,
                path_traversal: false,
                xss: false,
                command_injection: false,
                null_bytes: false,
            },
            ..DetectionConfig::default()
        });
        assert_eq!(
            compiled.scan("/x/../%00<script>", None, &HeaderMap::new(), b"; rm"),
            None
        );
    }

    #[test]
    fn custom_text_respects_case_sensitivity() {
        let sequence = CustomSequence {
            name: "scanner".into(),
            sequence_type: SequenceType::Text,
            value: "sqlmap".into(),
            case_insensitive: false,
        };
        let compiled = only_custom(vec![sequence]);
        let headers = HeaderMap::new();
        assert_eq!(
            compiled.scan("/sqlmap", None, &headers, b"").as_deref(),
            Some("scanner")
        );
        assert_eq!(compiled.scan("/SQLMAP", None, &headers, b""), None);

        let insensitive = only_custom(vec![CustomSequence {
            name: "scanner-ci".into(),
            sequence_type: SequenceType::Text,
            value: "sqlmap".into(),
            case_insensitive: true,
        }]);
        assert_eq!(
            insensitive.scan("/SQLMAP", None, &headers, b"").as_deref(),
            Some("scanner-ci")
        );
    }

    #[test]
    fn custom_hex_matches_decoded_bytes_and_ignores_case_flag() {
        let compiled = only_custom(vec![CustomSequence {
            name: "crlf".into(),
            sequence_type: SequenceType::Hex,
            value: "0d0a0d0a".into(),
            case_insensitive: true,
        }]);
        let headers = HeaderMap::new();
        assert_eq!(
            compiled
                .scan("/x", None, &headers, b"abc\r\n\r\ndef")
                .as_deref(),
            Some("crlf")
        );
        assert_eq!(compiled.scan("/x", None, &headers, b"abc\r\ndef"), None);

        let upper = only_custom(vec![CustomSequence {
            name: "upper".into(),
            sequence_type: SequenceType::Hex,
            value: "0D0A".into(),
            case_insensitive: false,
        }]);
        assert_eq!(
            upper.scan("/x", None, &headers, b"a\r\nb").as_deref(),
            Some("upper")
        );
    }

    #[test]
    fn invalid_hex_is_a_compile_error() {
        for value in ["0", "zz", "0g"] {
            let config = DetectionConfig {
                custom_sequences: vec![CustomSequence {
                    name: "bad".into(),
                    sequence_type: SequenceType::Hex,
                    value: value.into(),
                    case_insensitive: false,
                }],
                ..DetectionConfig::default()
            };
            let error = CompiledDetection::compile(&config).unwrap_err();
            assert_eq!(error.custom_sequence_index, Some(0), "{value}");
        }
    }

    #[test]
    fn path_and_query_are_scanned_raw_and_percent_decoded() {
        let compiled = only_custom(vec![CustomSequence {
            name: "dotdot".into(),
            sequence_type: SequenceType::Text,
            value: "../".into(),
            case_insensitive: false,
        }]);
        let headers = HeaderMap::new();
        assert_eq!(compiled.scan("/safe", None, &headers, b""), None);
        assert_eq!(
            compiled
                .scan("/%2e%2e%2fetc", None, &headers, b"")
                .as_deref(),
            Some("dotdot")
        );
        assert_eq!(
            compiled
                .scan("/%2e.", Some("x=%2e%2e%2f"), &headers, b"")
                .as_deref(),
            Some("dotdot")
        );
        assert_eq!(
            compiled
                .scan("/safe", Some("next=%2e%2e%2f"), &headers, b"")
                .as_deref(),
            Some("dotdot")
        );
    }

    #[test]
    fn headers_names_and_values_are_scanned() {
        let compiled = only_custom(vec![CustomSequence {
            name: "scanner".into(),
            sequence_type: SequenceType::Text,
            value: "sqlmap".into(),
            case_insensitive: true,
        }]);
        let mut headers = HeaderMap::new();
        headers.insert(
            HeaderName::from_static("x-agent"),
            "SQLMAP/1.0".parse().unwrap(),
        );
        assert_eq!(
            compiled.scan("/clean", None, &headers, b"").as_deref(),
            Some("scanner")
        );

        let mut name_headers = HeaderMap::new();
        name_headers.insert(
            HeaderName::from_static("x-sqlmap"),
            "clean".parse().unwrap(),
        );
        assert_eq!(
            compiled.scan("/clean", None, &name_headers, b"").as_deref(),
            Some("scanner")
        );
    }

    #[test]
    fn inspect_parts_control_what_is_scanned() {
        let sequence = vec![CustomSequence {
            name: "marker".into(),
            sequence_type: SequenceType::Text,
            value: "bad".into(),
            case_insensitive: false,
        }];
        let path_only = detection(DetectionConfig {
            inspect: vec![InspectPart::Path],
            builtin: BuiltinConfig {
                sql_injection: false,
                path_traversal: false,
                xss: false,
                command_injection: false,
                null_bytes: false,
            },
            custom_sequences: sequence.clone(),
            ..DetectionConfig::default()
        });
        let mut headers = HeaderMap::new();
        headers.insert("x-test", "bad".parse().unwrap());
        assert_eq!(
            path_only.scan("/bad", None, &headers, b"bad").as_deref(),
            Some("marker")
        );
        assert_eq!(path_only.scan("/good", None, &headers, b"bad"), None);
        assert_eq!(path_only.scan("/good", Some("bad"), &headers, b""), None);

        let body_only = detection(DetectionConfig {
            inspect: vec![InspectPart::Body],
            builtin: BuiltinConfig {
                sql_injection: false,
                path_traversal: false,
                xss: false,
                command_injection: false,
                null_bytes: false,
            },
            custom_sequences: sequence,
            ..DetectionConfig::default()
        });
        assert_eq!(
            body_only.scan("/bad", None, &headers, b"bad"),
            Some("marker".into())
        );
        assert_eq!(body_only.scan("/good", None, &headers, b"good"), None);
    }

    #[test]
    fn body_prefix_is_limited_and_body_requirement_is_reported() {
        let sequences = vec![CustomSequence {
            name: "marker".into(),
            sequence_type: SequenceType::Text,
            value: "needle".into(),
            case_insensitive: false,
        }];
        let builtin_off = BuiltinConfig {
            sql_injection: false,
            path_traversal: false,
            xss: false,
            command_injection: false,
            null_bytes: false,
        };
        let compiled = detection(DetectionConfig {
            max_body_bytes: 6,
            builtin: builtin_off.clone(),
            custom_sequences: sequences.clone(),
            ..DetectionConfig::default()
        });
        let headers = HeaderMap::new();
        assert_eq!(compiled.max_body_bytes(), 6);
        assert!(compiled.requires_body_prefix());
        assert_eq!(
            compiled.scan("/x", None, &headers, b"needle"),
            Some("marker".into())
        );
        assert_eq!(compiled.scan("/x", None, &headers, b"xxxxxxneedle"), None);

        let zero = detection(DetectionConfig {
            max_body_bytes: 0,
            builtin: builtin_off,
            custom_sequences: sequences,
            ..DetectionConfig::default()
        });
        assert!(!zero.requires_body_prefix());
        assert_eq!(zero.scan("/x", None, &headers, b"needle"), None);
    }

    #[test]
    fn disabled_detection_never_matches() {
        let compiled = detection(DetectionConfig {
            enabled: false,
            ..DetectionConfig::default()
        });
        assert!(!compiled.is_enabled());
        assert!(!compiled.requires_body_prefix());
        assert_eq!(
            compiled.scan("/../<script>", Some("x=1 or 1=1"), &HeaderMap::new(), b"\0"),
            None
        );
    }

    #[test]
    fn action_is_preserved() {
        let compiled = detection(DetectionConfig {
            action: DetectionAction::Log,
            ..DetectionConfig::default()
        });
        assert_eq!(compiled.action(), DetectionAction::Log);
    }
}
