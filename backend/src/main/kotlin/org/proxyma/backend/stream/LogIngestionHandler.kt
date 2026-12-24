package org.proxyma.backend.stream

import org.proxyma.backend.organisation.IpAddresses
import org.slf4j.LoggerFactory
import org.springframework.stereotype.Component
import tools.jackson.databind.DeserializationFeature
import tools.jackson.databind.JsonNode
import tools.jackson.databind.ObjectMapper
import java.nio.ByteBuffer
import java.nio.charset.CharacterCodingException
import java.nio.charset.CodingErrorAction
import java.nio.charset.StandardCharsets
import java.time.Instant
import java.util.UUID

/**
 * Validates untrusted request-log payloads arriving from proxies and forwards
 * normalized entries to the live fan-out. The organisation always comes from
 * the NATS subject; `org_id` in the payload is ignored.
 */
@Component
class LogIngestionHandler(
	private val broker: LiveEventBroker,
	private val objectMapper: ObjectMapper,
) {

	private val log = LoggerFactory.getLogger(javaClass)
	private val strictReader = objectMapper.reader(
		DeserializationFeature.FAIL_ON_TRAILING_TOKENS,
		DeserializationFeature.FAIL_ON_READING_DUP_TREE_KEY,
	)

	fun handle(subject: String, data: ByteArray) {
		val orgId = parseOrgId(subject) ?: run {
			log.warn("Ignoring log with malformed subject")
			return
		}
		if (data.size > MAX_LOG_BYTES) {
			log.warn("Ignoring oversized log for org {}", orgId)
			return
		}
		val event = parse(data) ?: run {
			log.warn("Ignoring malformed log for org {}", orgId)
			return
		}
		broker.publishLog(orgId, event)
	}

	private fun parse(data: ByteArray): LogEvent? {
		if (data.isEmpty()) {
			return null
		}
		val text = decodeStrictUtf8(data) ?: return null
		val root = try {
			strictReader.readTree(text)
		} catch (_: Exception) {
			null
		} ?: return null
		if (!root.isObject) {
			return null
		}
		if (root.propertyNames().any { it !in ALLOWED_FIELDS }) {
			return null
		}

		val id = stringField(root, "id") ?: return null
		if (id.isEmpty() || id.length > MAX_ID_CHARS || !ID_PATTERN.matches(id)) {
			return null
		}
		val timestamp = stringField(root, "timestamp") ?: return null
		if (timestamp.length > MAX_TIMESTAMP_CHARS ||
			runCatching { Instant.parse(timestamp) }.isFailure
		) {
			return null
		}
		val clientIp = stringField(root, "client_ip") ?: return null
		if (clientIp.length > MAX_CLIENT_IP_CHARS || IpAddresses.parseLiteral(clientIp) == null) {
			return null
		}
		val method = stringField(root, "method") ?: return null
		if (method.isEmpty() || length(method) > MAX_METHOD_CHARS) {
			return null
		}
		val path = stringField(root, "path") ?: return null
		if (length(path) > MAX_PATH_CHARS) {
			return null
		}
		val status = integralInt(root, "status") ?: return null
		if (status !in 100..599) {
			return null
		}
		val upstream = stringField(root, "upstream") ?: return null
		if (length(upstream) > MAX_UPSTREAM_CHARS) {
			return null
		}
		val latencyMs = integralLong(root, "latency_ms") ?: return null
		if (latencyMs < 0) {
			return null
		}
		val action = stringField(root, "action")
			?.let(LogAction::fromWire)
			?: return null
		val rule = stringField(root, "rule") ?: return null
		if (length(rule) > MAX_RULE_CHARS) {
			return null
		}
		val configVersion = integralLong(root, "config_version") ?: return null
		if (configVersion < 0) {
			return null
		}

		return LogEvent(
			id = id,
			timestamp = timestamp,
			clientIp = clientIp,
			method = method,
			path = path,
			status = status,
			upstream = upstream,
			latencyMs = latencyMs,
			action = action,
			rule = rule,
			configVersion = configVersion,
		)
	}

	private fun stringField(node: JsonNode, name: String): String? =
		node.get(name)?.takeIf { it.isString }?.asString()

	private fun integralInt(node: JsonNode, name: String): Int? =
		node.get(name)?.takeIf { it.isIntegralNumber && it.canConvertToInt() }?.asInt()

	private fun integralLong(node: JsonNode, name: String): Long? =
		node.get(name)?.takeIf { it.isIntegralNumber && it.canConvertToLong() }?.asLong()

	private fun length(value: String): Int = value.codePointCount(0, value.length)

	private fun decodeStrictUtf8(data: ByteArray): String? =
		try {
			StandardCharsets.UTF_8.newDecoder()
				.onMalformedInput(CodingErrorAction.REPORT)
				.onUnmappableCharacter(CodingErrorAction.REPORT)
				.decode(ByteBuffer.wrap(data))
				.toString()
		} catch (_: CharacterCodingException) {
			null
		}

	private fun parseOrgId(subject: String): UUID? {
		val match = LOG_SUBJECT.matchEntire(subject) ?: return null
		return runCatching { UUID.fromString(match.groupValues[1]) }.getOrNull()
	}

	companion object {
		const val MAX_LOG_BYTES = 8 * 1024
		private const val MAX_ID_CHARS = 64
		private const val MAX_TIMESTAMP_CHARS = 64
		private const val MAX_CLIENT_IP_CHARS = 45
		private const val MAX_METHOD_CHARS = 16
		private const val MAX_PATH_CHARS = 2048
		private const val MAX_UPSTREAM_CHARS = 64
		private const val MAX_RULE_CHARS = 128
		private val ID_PATTERN = Regex("^[A-Za-z0-9_-]+$")
		private val LOG_SUBJECT =
			Regex("^org\\.([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})\\.logs$")
		private val ALLOWED_FIELDS = setOf(
			"id",
			"org_id",
			"timestamp",
			"client_ip",
			"method",
			"path",
			"status",
			"upstream",
			"latency_ms",
			"action",
			"rule",
			"config_version",
		)
	}
}
