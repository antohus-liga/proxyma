//! The request pipeline.
//!
//! Each request takes one immutable config snapshot and uses it for its whole
//! life. The order of checks is part of the contract: ban, route, trusted-IP
//! bypass, rate limit, detection, forward, log.

use std::net::IpAddr;
use std::sync::Arc;

use http::header::{CONTENT_LENGTH, HOST};
use http::{HeaderMap, Request, Response, StatusCode};
use hyper::body::Incoming;
use time::OffsetDateTime;

use super::body::{self, BodyError, ProxyBody};
use super::client::SendError;
use super::forward::{self, ForwardOutcome};
use super::response;
use crate::bans::AutoInsertOutcome;
use crate::client_ip;
use crate::config::compile::RuntimeConfig;
use crate::config::model::{AutoBlockTrigger, DetectionAction};
use crate::log_entry::{Action, LogEntry, LogEntryInput};
use crate::rate_limit::RateLimitOutcome;
use crate::routing;
use crate::settings::Settings;
use crate::state::SharedState;

/// Handles one HTTP request and always returns a response.
pub async fn handle(
    request: Request<Incoming>,
    peer_ip: IpAddr,
    state: Arc<SharedState>,
    settings: Arc<Settings>,
) -> Response<ProxyBody> {
    let started = tokio::time::Instant::now();
    let config = state.config().load();
    let wall_now = OffsetDateTime::now_utc();

    let (parts, incoming_body) = request.into_parts();
    let method = parts.method;
    let method_text = method.as_str().to_owned();
    let path = parts.uri.path().to_owned();
    let query = parts.uri.query().map(str::to_owned);
    let client_ip = client_ip::resolve(config.client_ip_source, peer_ip, &parts.headers);

    // 1. Ban check.
    if state.bans().is_banned(client_ip, wall_now) {
        let response = response::error_response(StatusCode::FORBIDDEN);
        log_request(
            &state,
            &config,
            client_ip,
            &method_text,
            &path,
            Some(response.status()),
            "",
            started,
            Action::Blocked,
            "ban",
        );
        return response;
    }

    // 2. Route match.
    let Some(target) = routing::resolve_route(&config, &method, &path, query.as_deref()) else {
        let response = response::error_response(StatusCode::NOT_FOUND);
        log_request(
            &state,
            &config,
            client_ip,
            &method_text,
            &path,
            Some(response.status()),
            "",
            started,
            Action::Allowed,
            "",
        );
        return response;
    };
    let route = target.route;
    let upstream_id = route.id.clone();
    let trusted = client_ip::is_trusted(client_ip, &config.trusted_ips);

    // 3. Rate limit (trusted IPs bypass).
    if !trusted
        && let RateLimitOutcome::Limited {
            retry_after_seconds,
        } = state
            .rate_limits()
            .check(&config, route, client_ip, started)
    {
        record_auto_ban(
            &state,
            &config,
            client_ip,
            AutoBlockTrigger::RateLimitExceeded,
            started,
            wall_now,
        );
        let response = response::rate_limited_response(retry_after_seconds);
        log_request(
            &state,
            &config,
            client_ip,
            &method_text,
            &path,
            Some(response.status()),
            &upstream_id,
            started,
            Action::RateLimited,
            "rate_limit_exceeded",
        );
        return response;
    }

    // Optional request-body hard cap, checked early when Content-Length is known.
    let body_cap = (settings.max_request_body_bytes > 0).then_some(settings.max_request_body_bytes);
    if let Some(length) = content_length(&parts.headers)
        && body_cap.is_some_and(|cap| length > cap)
    {
        let response = response::error_response(StatusCode::PAYLOAD_TOO_LARGE);
        log_request(
            &state,
            &config,
            client_ip,
            &method_text,
            &path,
            Some(response.status()),
            &upstream_id,
            started,
            Action::Blocked,
            "body_limit",
        );
        return response;
    }

    // 4. Detection (trusted IPs bypass).
    let mut action = Action::Allowed;
    let mut rule = String::new();
    let mut prefixed_body: Option<ProxyBody> = None;
    let mut incoming_body = Some(incoming_body);

    if !trusted && config.detection.is_enabled() {
        let mut matched = config
            .detection
            .scan(&path, query.as_deref(), &parts.headers, &[]);

        if matched.is_none() && config.detection.requires_body_prefix() {
            let body = incoming_body.take().expect("request body is present");
            match body::buffer_prefix(
                body,
                config.detection.max_body_bytes(),
                settings.client_body_idle_timeout,
                body_cap,
            )
            .await
            {
                Ok((prefix, rest)) => {
                    prefixed_body = Some(rest);
                    matched =
                        config
                            .detection
                            .scan(&path, query.as_deref(), &parts.headers, &prefix);
                }
                Err(BodyError::TooLarge) => {
                    let response = response::error_response(StatusCode::PAYLOAD_TOO_LARGE);
                    log_request(
                        &state,
                        &config,
                        client_ip,
                        &method_text,
                        &path,
                        Some(response.status()),
                        &upstream_id,
                        started,
                        Action::Blocked,
                        "body_limit",
                    );
                    return response;
                }
                Err(BodyError::Timeout) => {
                    let response = response::error_response(StatusCode::REQUEST_TIMEOUT);
                    log_request(
                        &state,
                        &config,
                        client_ip,
                        &method_text,
                        &path,
                        Some(response.status()),
                        &upstream_id,
                        started,
                        Action::Allowed,
                        "",
                    );
                    return response;
                }
                Err(BodyError::Read(_)) => {
                    let response = response::error_response(StatusCode::BAD_REQUEST);
                    log_request(
                        &state,
                        &config,
                        client_ip,
                        &method_text,
                        &path,
                        Some(response.status()),
                        &upstream_id,
                        started,
                        Action::Allowed,
                        "",
                    );
                    return response;
                }
            }
        }

        if let Some(matched) = matched {
            match config.detection.action() {
                DetectionAction::Block => {
                    record_auto_ban(
                        &state,
                        &config,
                        client_ip,
                        AutoBlockTrigger::MaliciousRequest,
                        started,
                        wall_now,
                    );
                    let response =
                        response::close_connection(response::error_response(StatusCode::FORBIDDEN));
                    log_request(
                        &state,
                        &config,
                        client_ip,
                        &method_text,
                        &path,
                        Some(response.status()),
                        &upstream_id,
                        started,
                        Action::Malicious,
                        &matched,
                    );
                    return response;
                }
                DetectionAction::Log => {
                    action = Action::Malicious;
                    rule = matched;
                }
            }
        }
    }

    // 5. Forward.
    let original_host = parts.headers.get(HOST).cloned();
    let body = match prefixed_body {
        Some(rest) => rest,
        None => body::limited_request(
            incoming_body.take().expect("request body is present"),
            settings.client_body_idle_timeout,
            body_cap,
        ),
    };

    let response = match forward::forward(
        state.http_client(),
        route,
        &target.upstream_url,
        method,
        parts.headers,
        body,
        client_ip,
        original_host,
    )
    .await
    {
        Ok(response) => response,
        Err(outcome) => {
            let (status, action, rule) = outcome_mapping(&outcome);
            let response = response::error_response(status);
            log_request(
                &state,
                &config,
                client_ip,
                &method_text,
                &path,
                Some(response.status()),
                &upstream_id,
                started,
                action,
                rule,
            );
            return response;
        }
    };

    let status = response.status();
    log_request(
        &state,
        &config,
        client_ip,
        &method_text,
        &path,
        Some(status),
        &upstream_id,
        started,
        action,
        &rule,
    );

    let (mut response_parts, incoming) = response.into_parts();
    forward::strip_response_headers(&mut response_parts.headers);
    let body = body::limited_response(incoming, settings.upstream_body_idle_timeout);
    Response::from_parts(response_parts, body)
}

fn outcome_mapping(outcome: &ForwardOutcome) -> (StatusCode, Action, &'static str) {
    match outcome {
        ForwardOutcome::Build(error) => (error.status(), Action::Allowed, ""),
        ForwardOutcome::Send(SendError::Body(BodyError::TooLarge)) => {
            (StatusCode::PAYLOAD_TOO_LARGE, Action::Blocked, "body_limit")
        }
        ForwardOutcome::Send(error) => (error.status(), Action::Allowed, ""),
    }
}

fn record_auto_ban(
    state: &SharedState,
    config: &RuntimeConfig,
    ip: IpAddr,
    trigger: AutoBlockTrigger,
    now_instant: tokio::time::Instant,
    now_wall: OffsetDateTime,
) {
    let Some(triggered) = state
        .auto_block()
        .record_violation(config, ip, trigger, now_instant)
    else {
        return;
    };

    let record = triggered.ban_record(ip, now_wall);
    match state.bans().insert_auto(record.clone(), now_wall) {
        AutoInsertOutcome::Inserted => {
            if state.event_tx().try_send(record).is_err() {
                tracing::warn!("ban event queue is full; dropping event");
            }
        }
        AutoInsertOutcome::AlreadyBanned => {}
        AutoInsertOutcome::CapReached => {
            tracing::warn!("active ban cap reached; auto-block stopped creating bans");
        }
    }
}

fn content_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()
}

#[allow(clippy::too_many_arguments)]
fn log_request(
    state: &SharedState,
    config: &RuntimeConfig,
    client_ip: IpAddr,
    method: &str,
    path: &str,
    status: Option<StatusCode>,
    upstream: &str,
    started: tokio::time::Instant,
    action: Action,
    rule: &str,
) {
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let entry = LogEntry::new(
        state.org_id(),
        LogEntryInput {
            client_ip,
            method,
            path,
            status: status.map(|status| status.as_u16()).unwrap_or(500),
            upstream,
            latency_ms,
            action,
            rule,
            config_version: config.version,
        },
        OffsetDateTime::now_utc(),
    );

    if state.log_tx().try_send(entry).is_err() {
        tracing::warn!("request log buffer is full; dropping log entry");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcome_mapping_covers_local_failures() {
        assert_eq!(
            outcome_mapping(&ForwardOutcome::Send(SendError::Timeout)),
            (StatusCode::GATEWAY_TIMEOUT, Action::Allowed, "")
        );
        assert_eq!(
            outcome_mapping(&ForwardOutcome::Send(SendError::Connect("refused".into()))),
            (StatusCode::BAD_GATEWAY, Action::Allowed, "")
        );
        assert_eq!(
            outcome_mapping(&ForwardOutcome::Send(SendError::Body(BodyError::TooLarge))),
            (StatusCode::PAYLOAD_TOO_LARGE, Action::Blocked, "body_limit")
        );
        assert_eq!(
            outcome_mapping(&ForwardOutcome::Send(SendError::Body(BodyError::Timeout))),
            (StatusCode::REQUEST_TIMEOUT, Action::Allowed, "")
        );
    }

    #[test]
    fn content_length_parses_valid_values_only() {
        let mut headers = HeaderMap::new();
        assert_eq!(content_length(&headers), None);
        headers.insert(CONTENT_LENGTH, "42".parse().unwrap());
        assert_eq!(content_length(&headers), Some(42));
        headers.insert(CONTENT_LENGTH, "nope".parse().unwrap());
        assert_eq!(content_length(&headers), None);
    }
}
