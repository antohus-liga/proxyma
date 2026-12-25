package org.proxyma.backend.config

import java.time.Duration

@org.springframework.boot.context.properties.ConfigurationProperties(prefix = "proxyma")
data class ProxymaProperties(
	val jwt: JwtProperties = JwtProperties(),
	val auth: AuthProperties = AuthProperties(),
	val cors: CorsProperties = CorsProperties(),
	val http: HttpProperties = HttpProperties(),
	val admin: AdminProperties = AdminProperties(),
	val nats: NatsProperties = NatsProperties(),
	val docker: DockerProperties = DockerProperties(),
	val proxy: ProxyProperties = ProxyProperties(),
	val config: ConfigProperties = ConfigProperties(),
	val stream: StreamProperties = StreamProperties(),
)

data class ConfigProperties(
	val writeRateLimitPerMinute: Int = 30,
)

data class StreamProperties(
	val ticketTtl: Duration = Duration.ofSeconds(30),
	val ticketRateLimitPerMinute: Int = 30,
	val revalidateInterval: Duration = Duration.ofSeconds(1),
	val heartbeatInterval: Duration = Duration.ofSeconds(15),
)

data class NatsProperties(
	val url: String = "nats://127.0.0.1:4222",
	val connectionTimeout: Duration = Duration.ofSeconds(5),
	val reconnectWait: Duration = Duration.ofSeconds(2),
)

data class DockerProperties(
	val host: String = "unix:///var/run/docker.sock",
	val image: String = "proxyma-proxy:local",
	val network: String = "proxyma-data",
	val connectTimeout: Duration = Duration.ofSeconds(5),
	val responseTimeout: Duration = Duration.ofSeconds(30),
)

data class ProxyProperties(
	/** When false, tests can exercise the API without background NATS or Docker work. */
	val backgroundEnabled: Boolean = true,
	val reconcileIntervalMs: Long = 5000,
	val heartbeatTimeout: Duration = Duration.ofSeconds(30),
	val bindAddress: String = "127.0.0.1",
	val publicHost: String = "127.0.0.1",
	val portStart: Int = 20_000,
	val portEnd: Int = 20_999,
	/** NATS URL as seen from a proxy container on the data network. */
	val containerNatsUrl: String = "nats://nats:4222",
	val hostGateway: String = "host.docker.internal",
	val allowPrivateUpstreams: Boolean = true,
	/** Extra backend-built deny entries; empty uses the local infrastructure defaults. */
	val upstreamDeny: String = "",
	val memoryBytes: Long = 128L * 1024 * 1024,
	val nanoCpus: Long = 1_000_000_000L,
	val pidsLimit: Long = 128,
)

data class HttpProperties(
	/**
	 * Reverse proxies whose X-Forwarded-For header is trusted. The default is
	 * loopback, which covers the Vite dev proxy; add the proxy's address when it
	 * runs on another machine. Never add a network that clients can connect from
	 * directly.
	 */
	val trustedProxies: List<String> = listOf("127.0.0.1/32", "::1/128"),
)

data class JwtProperties(
	val secret: String = "",
	val issuer: String = "proxyma",
)

data class AuthProperties(
	val accessTokenTtl: Duration = Duration.ofMinutes(15),
	val adminAccessTokenTtl: Duration = Duration.ofMinutes(5),
	val refreshTokenTtl: Duration = Duration.ofDays(7),
	/**
	 * Absolute lifetime of a refresh-token family. Sliding expiry renews the
	 * token on every rotation, but this deadline is set once at login and never
	 * moves, so a session (or a stolen copy of it) cannot be renewed forever.
	 */
	val sessionTtl: Duration = Duration.ofDays(30),
	/** How long a just-rotated refresh token is treated as a race, not theft. */
	val refreshReuseGrace: Duration = Duration.ofSeconds(30),
	val cookie: CookieProperties = CookieProperties(),
	val password: PasswordProperties = PasswordProperties(),
	val argon2: Argon2Properties = Argon2Properties(),
	val rateLimit: RateLimitProperties = RateLimitProperties(),
)

data class CookieProperties(
	val name: String = "proxyma_refresh",
	val path: String = "/api/v1/auth",
	val secure: Boolean = true,
	val sameSite: String = "Strict",
	val domain: String? = null,
)

data class PasswordProperties(
	val minLength: Int = 10,
	val maxLength: Int = 128,
)

data class Argon2Properties(
	val saltLength: Int = 16,
	val hashLength: Int = 32,
	val parallelism: Int = 1,
	val memoryKibibytes: Int = 19_456,
	val iterations: Int = 2,
)

data class RateLimitProperties(
	val registerPerMinute: Int = 10,
	val loginPerMinute: Int = 10,
	val accountLoginPerMinute: Int = 10,
	val refreshPerMinute: Int = 30,
)

data class CorsProperties(
	val allowedOrigins: List<String> = emptyList(),
)

data class AdminProperties(
	/** The admin panel is off unless the operator explicitly enables it. */
	val enabled: Boolean = false,
	/**
	 * Optional source-network allowlist. Empty means "no network restriction".
	 * Entries are IPv4/IPv6 addresses or CIDR ranges.
	 */
	val allowedCidrs: List<String> = emptyList(),
	val rateLimit: AdminRateLimitProperties = AdminRateLimitProperties(),
)

data class AdminRateLimitProperties(
	/** General budget for every `/admin/...` endpoint, per admin. */
	val requestsPerMinute: Int = 120,
	/** Stricter budget for suspend and force-logout, per admin. */
	val riskyPerMinute: Int = 10,
)
