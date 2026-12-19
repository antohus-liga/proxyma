//! Route matching and upstream path composition.
//!
//! Routes are ordered and the first match wins. Matching and path rewriting are
//! pure functions over a compiled config snapshot so a request never sees a
//! partially updated route table.

use http::Method;
use url::Url;

use crate::config::compile::{CompiledRoute, RuntimeConfig};

/// A matched route and the upstream URL built for the request.
#[derive(Debug, Clone)]
pub struct RouteTarget<'a> {
    /// The matched compiled route.
    pub route: &'a CompiledRoute,
    /// Complete upstream URL including the forwarded path and query string.
    pub upstream_url: Url,
}

/// Finds the first route matching the method and path.
pub fn match_route<'a>(
    config: &'a RuntimeConfig,
    method: &Method,
    path: &str,
) -> Option<&'a CompiledRoute> {
    config.routes.iter().find(|route| {
        if !path.starts_with(&route.path_prefix) {
            return false;
        }
        match &route.methods {
            None => true,
            Some(methods) => methods.iter().any(|allowed| allowed == method),
        }
    })
}

/// Matches a route and builds the complete upstream target URL.
///
/// `path` and `query` are taken from the incoming request. The query string is
/// preserved verbatim and never included in route matching.
pub fn resolve_route<'a>(
    config: &'a RuntimeConfig,
    method: &Method,
    path: &str,
    query: Option<&str>,
) -> Option<RouteTarget<'a>> {
    let route = match_route(config, method, path)?;
    let upstream_url = build_upstream_url(route, path, query);
    Some(RouteTarget {
        route,
        upstream_url,
    })
}

/// Removes `strip_prefix` when configured and joins the result with the
/// upstream URL's base path. The upstream URL's query is replaced by the
/// incoming request query.
pub fn build_upstream_url(route: &CompiledRoute, path: &str, query: Option<&str>) -> Url {
    let forwarded_path = forwarded_path(route, path);
    let upstream_path = join_upstream_path(route.upstream.path(), &forwarded_path);

    let mut url = route.upstream.clone();
    url.set_path(&upstream_path);
    url.set_query(query);
    url
}

fn forwarded_path(route: &CompiledRoute, path: &str) -> String {
    if !route.strip_prefix {
        return path.to_owned();
    }

    let remainder = path.strip_prefix(&route.path_prefix).unwrap_or(path);
    if remainder.is_empty() {
        "/".to_owned()
    } else if remainder.starts_with('/') {
        remainder.to_owned()
    } else {
        format!("/{remainder}")
    }
}

fn join_upstream_path(base: &str, forwarded: &str) -> String {
    let base = base.trim_end_matches('/');
    let suffix = forwarded.trim_start_matches('/');
    if base.is_empty() {
        format!("/{suffix}")
    } else if suffix.is_empty() {
        format!("{base}/")
    } else {
        format!("{base}/{suffix}")
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::config::compile::compile;
    use crate::config::model::ConfigEnvelope;
    use crate::config::validate::validate_envelope_value;
    use crate::upstream_policy::{UpstreamPolicy, UpstreamPolicyConfig};

    fn policy() -> UpstreamPolicy {
        UpstreamPolicy::new(UpstreamPolicyConfig {
            allow_private_upstreams: true,
            rewrite_localhost: false,
            host_gateway: "host.docker.internal".into(),
            upstream_deny: Vec::new(),
            listen_addr: "0.0.0.0:8080".parse().unwrap(),
        })
        .unwrap()
    }

    fn runtime(config: serde_json::Value) -> RuntimeConfig {
        let envelope = json!({ "version": 1, "schema_version": 1, "config": config });
        let ConfigEnvelope { config, .. } = validate_envelope_value(&envelope, &policy()).unwrap();
        compile(1, &config, &policy()).unwrap()
    }

    fn route_by_id<'a>(runtime: &'a RuntimeConfig, id: &str) -> &'a CompiledRoute {
        runtime.routes.iter().find(|route| route.id == id).unwrap()
    }

    #[test]
    fn first_match_wins_and_methods_fall_through() {
        let runtime = runtime(json!({
            "routes": [
                {
                    "id": "get-api",
                    "match": { "path_prefix": "/api", "methods": ["GET"] },
                    "upstream": { "url": "http://get.internal" }
                },
                {
                    "id": "post-api",
                    "match": { "path_prefix": "/api", "methods": ["POST"] },
                    "upstream": { "url": "http://post.internal" }
                },
                {
                    "id": "fallback",
                    "match": { "path_prefix": "/" },
                    "upstream": { "url": "http://fallback.internal" }
                }
            ]
        }));

        assert_eq!(
            match_route(&runtime, &Method::GET, "/api/items")
                .unwrap()
                .id,
            "get-api"
        );
        assert_eq!(
            match_route(&runtime, &Method::POST, "/api/items")
                .unwrap()
                .id,
            "post-api"
        );
        assert_eq!(
            match_route(&runtime, &Method::DELETE, "/api/items")
                .unwrap()
                .id,
            "fallback"
        );
        assert_eq!(
            match_route(&runtime, &Method::GET, "/health").unwrap().id,
            "fallback"
        );
    }

    #[test]
    fn no_route_match_returns_none() {
        let runtime = runtime(json!({
            "routes": [{
                "id": "api",
                "match": { "path_prefix": "/api", "methods": ["POST"] },
                "upstream": { "url": "http://api.internal" }
            }]
        }));

        assert!(match_route(&runtime, &Method::GET, "/api/items").is_none());
        assert!(match_route(&runtime, &Method::GET, "/other").is_none());
    }

    #[test]
    fn strip_prefix_and_upstream_base_paths_compose() {
        let runtime = runtime(json!({
            "routes": [
                {
                    "id": "strip-base",
                    "match": { "path_prefix": "/api/users" },
                    "upstream": { "url": "http://users.internal/v2" },
                    "strip_prefix": true
                },
                {
                    "id": "strip-trailing-base",
                    "match": { "path_prefix": "/api" },
                    "upstream": { "url": "http://api.internal/v2/" },
                    "strip_prefix": true
                },
                {
                    "id": "keep-base",
                    "match": { "path_prefix": "/app" },
                    "upstream": { "url": "https://app.internal/base/" }
                }
            ]
        }));

        let target =
            resolve_route(&runtime, &Method::GET, "/api/users/42", Some("expand=true")).unwrap();
        assert_eq!(target.route.id, "strip-base");
        assert_eq!(
            target.upstream_url.as_str(),
            "http://users.internal/v2/42?expand=true"
        );

        let root_of_prefix =
            resolve_route(&runtime, &Method::GET, "/api/users", Some("x=1")).unwrap();
        assert_eq!(
            root_of_prefix.upstream_url.as_str(),
            "http://users.internal/v2/?x=1"
        );

        let trailing_base = resolve_route(&runtime, &Method::GET, "/api/items", None).unwrap();
        assert_eq!(
            trailing_base.upstream_url.as_str(),
            "http://api.internal/v2/items"
        );

        let keep_base = resolve_route(
            &runtime,
            &Method::GET,
            "/app/items",
            Some("a=1&b=two%20words"),
        )
        .unwrap();
        assert_eq!(
            keep_base.upstream_url.as_str(),
            "https://app.internal/base/app/items?a=1&b=two%20words"
        );
    }

    #[test]
    fn query_is_preserved_and_replaced_for_upstream() {
        let runtime = runtime(json!({
            "routes": [{
                "id": "api",
                "match": { "path_prefix": "/api" },
                "upstream": { "url": "http://api.internal?upstream=ignored" }
            }]
        }));

        let with_query =
            resolve_route(&runtime, &Method::GET, "/api/items", Some("page=2")).unwrap();
        assert_eq!(
            with_query.upstream_url.as_str(),
            "http://api.internal/api/items?page=2"
        );

        let without_query = resolve_route(&runtime, &Method::GET, "/api/items", None).unwrap();
        assert_eq!(
            without_query.upstream_url.as_str(),
            "http://api.internal/api/items"
        );
    }

    #[test]
    fn root_prefix_and_literal_prefix_edges_are_handled() {
        let root_runtime = runtime(json!({
            "routes": [
                {
                    "id": "root-strip",
                    "match": { "path_prefix": "/" },
                    "upstream": { "url": "http://root.internal" },
                    "strip_prefix": true
                }
            ]
        }));

        let route = route_by_id(&root_runtime, "root-strip");
        assert_eq!(
            build_upstream_url(route, "/health", None).as_str(),
            "http://root.internal/health"
        );
        assert_eq!(
            build_upstream_url(route, "/", None).as_str(),
            "http://root.internal/"
        );

        // The documented matching rule is a literal prefix check, so a route
        // prefix can match the start of a longer segment. Stripping must still
        // produce an absolute path for the upstream URL.
        let literal = runtime(json!({
            "routes": [{
                "id": "literal",
                "match": { "path_prefix": "/api" },
                "upstream": { "url": "http://literal.internal" },
                "strip_prefix": true
            }]
        }));
        let route = route_by_id(&literal, "literal");
        assert_eq!(
            build_upstream_url(route, "/apifoo", None).as_str(),
            "http://literal.internal/foo"
        );
    }

    #[test]
    fn escaped_path_segments_are_not_double_encoded() {
        let runtime = runtime(json!({
            "routes": [{
                "id": "api",
                "match": { "path_prefix": "/api" },
                "upstream": { "url": "http://api.internal/v1" }
            }]
        }));
        let route = route_by_id(&runtime, "api");
        let url = build_upstream_url(route, "/api/a%20b", Some("q=a%2Fb"));
        assert_eq!(url.as_str(), "http://api.internal/v1/api/a%20b?q=a%2Fb");
        assert_eq!(url.path(), "/v1/api/a%20b");
    }
}
