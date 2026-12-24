package org.proxyma.backend.stream

enum class LogAction(val wire: String) {
	ALLOWED("allowed"),
	RATE_LIMITED("rate_limited"),
	BLOCKED("blocked"),
	MALICIOUS("malicious");

	companion object {
		fun fromWire(value: String): LogAction? = entries.firstOrNull { it.wire == value }
	}
}

/**
 * A validated request log entry. The organisation ID is intentionally absent:
 * it is derived from the NATS subject and never from the payload.
 */
data class LogEvent(
	val id: String,
	val timestamp: String,
	val clientIp: String,
	val method: String,
	val path: String,
	val status: Int,
	val upstream: String,
	val latencyMs: Long,
	val action: LogAction,
	val rule: String,
	val configVersion: Long,
) {
	fun toMap(): Map<String, Any?> = linkedMapOf(
		"id" to id,
		"timestamp" to timestamp,
		"client_ip" to clientIp,
		"method" to method,
		"path" to path,
		"status" to status,
		"upstream" to upstream,
		"latency_ms" to latencyMs,
		"action" to action.wire,
		"rule" to rule,
		"config_version" to configVersion,
	)
}
