//! Literal malicious-sequence detection.
//!
//! Detection is deliberately literal (no user-supplied regular expressions).
//! Built-in pattern sets and custom text/hex sequences are compiled into
//! Aho-Corasick automatons during config compilation.

pub mod builtin;
pub mod matcher;

pub use matcher::{CompiledDetection, DetectionCompileError};
