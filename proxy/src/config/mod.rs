//! Configuration model, validation, compilation and runtime snapshots.

pub mod compile;
pub mod model;
pub mod runtime;
pub mod validate;

pub use compile::{
    CompiledAutoBlock, CompiledAutoBlockRule, CompiledRoute, RateLimit, RouteRateLimit,
    RuntimeConfig, compile,
};
pub use model::{
    AutoBlockConfig, AutoBlockRule, AutoBlockTrigger, BuiltinConfig, ClientIpConfig, Config,
    ConfigEnvelope, CustomSequence, DetectionAction, DetectionConfig, InspectPart, RateLimitConfig,
    RouteConfig, RouteMatch, SUPPORTED_SCHEMA_VERSION, SequenceType, UpstreamConfig, WindowUnit,
    default_auto_block_rules,
};
pub use runtime::{ConfigStore, VersionDecision, classify_version};
pub use validate::{
    ValidationError, ValidationFailure, validate_config_value, validate_envelope_bytes,
    validate_envelope_value,
};
