package org.proxyma.backend.proxy

import org.proxyma.backend.organisation.OrgState
import org.proxyma.backend.organisation.OrganisationRepository
import org.proxyma.backend.stream.LiveEventBroker
import org.slf4j.LoggerFactory
import org.springframework.beans.factory.annotation.Autowired
import org.springframework.stereotype.Component
import tools.jackson.databind.DeserializationFeature
import tools.jackson.databind.JsonNode
import tools.jackson.databind.ObjectMapper
import java.nio.ByteBuffer
import java.nio.charset.CharacterCodingException
import java.nio.charset.CodingErrorAction
import java.nio.charset.StandardCharsets
import java.time.Clock
import java.util.UUID

/**
 * Parses proxy status messages and applies them to PostgreSQL.
 *
 * Subjects are matched against the canonical org UUID because that is the only
 * trusted source of the organisation identity. Payload fields are shape- and
 * size-checked just like any other data arriving from a proxy.
 */
@Component
class ProxyStatusHandler @Autowired constructor(
	private val organisations: OrganisationRepository,
	private val objectMapper: ObjectMapper,
	private val clock: Clock,
	private val events: LiveEventBroker?,
) {

	constructor(
		organisations: OrganisationRepository,
		objectMapper: ObjectMapper,
		clock: Clock,
	) : this(organisations, objectMapper, clock, null)

	private val log = LoggerFactory.getLogger(javaClass)
	private val strictReader = objectMapper.reader(
		DeserializationFeature.FAIL_ON_TRAILING_TOKENS,
		DeserializationFeature.FAIL_ON_READING_DUP_TREE_KEY,
	)

	fun handleAck(subject: String, data: ByteArray) {
		val orgId = parseOrgId(subject, ACK_SUBJECT) ?: run {
			log.warn("Ignoring config ack with malformed subject")
			return
		}
		if (data.size > MAX_ACK_BYTES) {
			log.warn("Ignoring oversized config ack for org {}", orgId)
			return
		}
		val root = parseObject(data) ?: run {
			log.warn("Ignoring malformed config ack for org {}", orgId)
			return
		}
		val version = positiveInt(root.get("version")) ?: run {
			log.warn("Ignoring config ack with invalid version for org {}", orgId)
			return
		}
		val now = clock.instant()

		when (val status = stringField(root, "status")) {
			"applied" -> {
				if (organisations.recordApplied(orgId, version, now)) {
					events?.publishConfigStatus(orgId, version, "applied")
				}
			}
			"rejected" -> {
				val errors = root.get("errors")
				if (errors == null || !errors.isArray) {
					log.warn("Ignoring rejected config ack without errors for org {} version {}", orgId, version)
					return
				}
				if (!errors.all(::validErrorEntry)) {
					log.warn("Ignoring rejected config ack with malformed errors for org {} version {}", orgId, version)
					return
				}
				if (organisations.recordRejection(orgId, version, objectMapper.writeValueAsString(errors), now)) {
					events?.publishConfigStatus(orgId, version, "rejected", errors)
				}
			}
			else -> log.warn("Ignoring config ack with unknown status for org {} version {}", orgId, version)
		}
	}

	fun handleHeartbeat(subject: String, data: ByteArray) {
		val orgId = parseOrgId(subject, HEARTBEAT_SUBJECT) ?: run {
			log.warn("Ignoring heartbeat with malformed subject")
			return
		}
		if (data.size > MAX_HEARTBEAT_BYTES) {
			log.warn("Ignoring oversized heartbeat for org {}", orgId)
			return
		}
		val root = parseObject(data) ?: run {
			log.warn("Ignoring malformed heartbeat for org {}", orgId)
			return
		}
		val configVersion = nonNegativeInt(root.get("config_version"))
		val uptime = nonNegativeInt(root.get("uptime_seconds"))
		if (configVersion == null || uptime == null) {
			log.warn("Ignoring heartbeat with invalid fields for org {}", orgId)
			return
		}
		val now = clock.instant()
		val before = organisations.findById(orgId)
		val beforeConfig = organisations.findConfigState(orgId)
		if (organisations.recordHeartbeat(orgId, configVersion, now)) {
			val after = organisations.findById(orgId)
			if (after != null &&
				(before == null ||
					before.state != after.state ||
					before.runningConfigVersion != after.runningConfigVersion)
			) {
				if (after.state == OrgState.ONLINE) {
					events?.publishProxyStatus(orgId, OrgState.ONLINE.name, after.runningConfigVersion)
				}
			}

			val afterConfig = organisations.findConfigState(orgId)
			val previousApplied = beforeConfig?.appliedVersion
			val healedVersion = afterConfig?.appliedVersion
			if (healedVersion != null &&
				(previousApplied == null || healedVersion > previousApplied)
			) {
				events?.publishConfigStatus(orgId, healedVersion, "applied")
			}
		}
	}

	private fun parseObject(data: ByteArray): JsonNode? =
		try {
			val text = StandardCharsets.UTF_8.newDecoder()
				.onMalformedInput(CodingErrorAction.REPORT)
				.onUnmappableCharacter(CodingErrorAction.REPORT)
				.decode(ByteBuffer.wrap(data))
				.toString()
			val node = strictReader.readTree(text)
			if (node != null && node.isObject) node else null
		} catch (_: CharacterCodingException) {
			null
		} catch (_: Exception) {
			null
		}

	private fun positiveInt(node: JsonNode?): Int? =
		node?.takeIf { it.isIntegralNumber && it.canConvertToInt() }
			?.asInt()
			?.takeIf { it > 0 }

	private fun nonNegativeInt(node: JsonNode?): Int? =
		node?.takeIf { it.isIntegralNumber && it.canConvertToInt() }
			?.asInt()
			?.takeIf { it >= 0 }

	private fun stringField(node: JsonNode, name: String): String? =
		node.get(name)?.takeIf { it.isString }?.asString()

	private fun validErrorEntry(node: JsonNode): Boolean =
		node.isObject &&
			stringField(node, "path") != null &&
			stringField(node, "message") != null

	private fun parseOrgId(subject: String, pattern: Regex): UUID? {
		val match = pattern.matchEntire(subject) ?: return null
		return runCatching { UUID.fromString(match.groupValues[1]) }.getOrNull()
	}

	companion object {
		private val ACK_SUBJECT =
			Regex("^org\\.([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})\\.config\\.ack$")
		private val HEARTBEAT_SUBJECT =
			Regex("^org\\.([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})\\.heartbeat$")
		const val MAX_ACK_BYTES = 8 * 1024
		const val MAX_HEARTBEAT_BYTES = 256
	}
}
