package org.proxyma.backend

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertNotNull
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.BeforeEach
import org.junit.jupiter.api.Test
import org.proxyma.backend.organisation.OrgState
import org.proxyma.backend.organisation.OrganisationRepository
import org.proxyma.backend.proxy.ProxyStatusHandler
import org.springframework.beans.factory.annotation.Autowired
import org.springframework.jdbc.core.JdbcTemplate
import tools.jackson.databind.ObjectMapper
import java.sql.Timestamp
import java.time.Clock
import java.time.Instant
import java.time.ZoneOffset
import java.util.UUID

class ProxyStatusHandlerIntegrationTest : IntegrationTestBase() {

	@Autowired
	private lateinit var jdbc: JdbcTemplate

	@Autowired
	private lateinit var organisations: OrganisationRepository

	private val now = Instant.parse("2026-10-18T14:35:12Z")
	private val objectMapper = ObjectMapper()

	@BeforeEach
	fun cleanDatabase() {
		jdbc.update("DELETE FROM platform_audit")
		jdbc.update("DELETE FROM org_audit_entries")
		jdbc.update("DELETE FROM org_config_state")
		jdbc.update("DELETE FROM org_configs")
		jdbc.update("DELETE FROM bans")
		jdbc.update("DELETE FROM org_memberships")
		jdbc.update("DELETE FROM organisations")
		jdbc.update("DELETE FROM refresh_tokens")
		jdbc.update("DELETE FROM users")
	}

	@Test
	fun `an applied ack advances the running version and clears a previous rejection`() {
		val orgId = insertOrg(OrgState.STARTING)
		insertConfigs(orgId, latest = 2, published = 2, applied = null)
		jdbc.update(
			"""
			UPDATE org_configs
			SET rejected_at = ?, rejection = CAST(? AS jsonb)
			WHERE org_id = ? AND version = 2
			""".trimIndent(),
			Timestamp.from(now.minusSeconds(5)),
			"""{"errors":[{"path":"/routes/0","message":"bad"}]}""",
			orgId,
		)

		handler().handleAck(
			"org.$orgId.config.ack",
			"""{"version":2,"status":"applied"}""".toByteArray(),
		)

		val state = configState(orgId)
		assertEquals(2, state["applied_version"])
		assertEquals(Timestamp.from(now), state["updated_at"])

		val config = jdbc.queryForMap(
			"SELECT rejected_at, rejection::text AS rejection FROM org_configs WHERE org_id = ? AND version = 2",
			orgId,
		)
		assertNull(config["rejected_at"])
		assertNull(config["rejection"])

		val org = jdbc.queryForMap(
			"SELECT state, running_config_version, last_heartbeat_at FROM organisations WHERE id = ?",
			orgId,
		)
		assertEquals("STARTING", org["state"])
		assertEquals(2, org["running_config_version"])
		assertNull(org["last_heartbeat_at"])

		// Older or unpublished versions cannot move applied_version backwards or
		// past what was ever published.
		handler().handleAck(
			"org.$orgId.config.ack",
			"""{"version":1,"status":"applied"}""".toByteArray(),
		)
		handler().handleAck(
			"org.$orgId.config.ack",
			"""{"version":3,"status":"applied"}""".toByteArray(),
		)
		assertEquals(2, configState(orgId)["applied_version"])
		assertEquals(2, jdbc.queryForObject(
			"SELECT running_config_version FROM organisations WHERE id = ?",
			Int::class.java,
			orgId,
		))
	}

	@Test
	fun `a rejected ack stores the validation errors without changing the running version`() {
		val orgId = insertOrg(OrgState.ONLINE, runningVersion = 1)
		insertConfigs(orgId, latest = 2, published = 2, applied = 1)

		handler().handleAck(
			"org.$orgId.config.ack",
			"""
			{
			  "version": 2,
			  "status": "rejected",
			  "errors": [
			    {"path": "/routes/1/upstream/url", "message": "must be a valid http or https URL"},
			    {"path": "/detection/custom_sequences/0/value", "message": "hex value must have an even number of digits"}
			  ]
			}
			""".trimIndent().toByteArray(),
		)

		val config = jdbc.queryForMap(
			"SELECT rejected_at, rejection::text AS rejection FROM org_configs WHERE org_id = ? AND version = 2",
			orgId,
		)
		assertEquals(Timestamp.from(now), config["rejected_at"])
		val rejection = objectMapper.readTree(config["rejection"] as String)
		assertEquals(2, rejection.size())
		assertEquals("/routes/1/upstream/url", rejection.get(0).get("path").asString())
		assertEquals(
			"must be a valid http or https URL",
			rejection.get(0).get("message").asString(),
		)

		assertEquals(1, configState(orgId)["applied_version"])
		assertEquals(1, jdbc.queryForObject(
			"SELECT running_config_version FROM organisations WHERE id = ?",
			Int::class.java,
			orgId,
		))
		assertNull(jdbc.queryForObject(
			"SELECT rejected_at FROM org_configs WHERE org_id = ? AND version = 1",
			Timestamp::class.java,
			orgId,
		))

		// An already-applied version cannot be marked rejected.
		handler().handleAck(
			"org.$orgId.config.ack",
			"""{"version":1,"status":"rejected","errors":[{"path":"","message":"no"}]}""".toByteArray(),
		)
		assertNull(jdbc.queryForObject(
			"SELECT rejected_at FROM org_configs WHERE org_id = ? AND version = 1",
			Timestamp::class.java,
			orgId,
		))
	}

	@Test
	fun `malformed and oversized acks are ignored`() {
		val orgId = insertOrg(OrgState.ONLINE, runningVersion = 1)
		insertConfigs(orgId, latest = 2, published = 2, applied = 1)
		val subject = "org.$orgId.config.ack"

		val badPayloads = listOf(
			"".toByteArray(),
			"not json".toByteArray(),
			"[]".toByteArray(),
			"{\"status\":\"applied\"}".toByteArray(),
			"{\"version\":0,\"status\":\"applied\"}".toByteArray(),
			"{\"version\":-1,\"status\":\"applied\"}".toByteArray(),
			"{\"version\":\"2\",\"status\":\"applied\"}".toByteArray(),
			"{\"version\":2.5,\"status\":\"applied\"}".toByteArray(),
			"{\"version\":2,\"status\":\"unknown\"}".toByteArray(),
			"{\"version\":2,\"status\":\"rejected\"}".toByteArray(),
			"{\"version\":2,\"status\":\"rejected\",\"errors\":\"nope\"}".toByteArray(),
			"{\"version\":2,\"status\":\"rejected\",\"errors\":[{\"path\":\"/a\"}]}".toByteArray(),
			"{\"version\":2,\"status\":\"rejected\",\"errors\":[{\"path\":1,\"message\":\"x\"}]}".toByteArray(),
			"{\"version\":2,\"status\":\"applied\",\"pad\":\"${"x".repeat(ProxyStatusHandler.MAX_ACK_BYTES)}\"}".toByteArray(),
		)
		badPayloads.forEach { handler().handleAck(subject, it) }

		val badSubjects = listOf(
			"org.${orgId.toString().uppercase()}.config.ack",
			"org.$orgId.config.ack.extra",
			"org.$orgId.heartbeat",
			"evil.org.$orgId.config.ack",
			"org.${orgId.toString().replace("-", "")}.config.ack",
		)
		badSubjects.forEach {
			handler().handleAck(it, """{"version":2,"status":"applied"}""".toByteArray())
		}

		val state = configState(orgId)
		assertEquals(1, state["applied_version"])
		val config = jdbc.queryForMap(
			"SELECT rejected_at FROM org_configs WHERE org_id = ? AND version = 2",
			orgId,
		)
		assertNull(config["rejected_at"])
		assertEquals(1, jdbc.queryForObject(
			"SELECT running_config_version FROM organisations WHERE id = ?",
			Int::class.java,
			orgId,
		))
	}

	@Test
	fun `heartbeats trust only the subject org and require a bounded valid payload`() {
		val orgA = insertOrg(OrgState.STARTING)
		insertConfigs(orgA, latest = 1, published = 1, applied = null)
		val orgB = insertOrg(OrgState.OFFLINE)

		// The payload cannot redirect a heartbeat to another org.
		handler().handleHeartbeat(
			"org.$orgA.heartbeat",
			"""{"config_version":1,"uptime_seconds":5,"org_id":"$orgB"}""".toByteArray(),
		)

		val a = jdbc.queryForMap(
			"SELECT state, last_heartbeat_at, running_config_version FROM organisations WHERE id = ?",
			orgA,
		)
		assertEquals("ONLINE", a["state"])
		assertEquals(Timestamp.from(now), a["last_heartbeat_at"])
		assertEquals(1, a["running_config_version"])

		val b = jdbc.queryForMap(
			"SELECT state, last_heartbeat_at FROM organisations WHERE id = ?",
			orgB,
		)
		assertEquals("OFFLINE", b["state"])
		assertNull(b["last_heartbeat_at"])

		// A heartbeat cannot claim a config version that was never published.
		handler().handleHeartbeat(
			"org.$orgA.heartbeat",
			"""{"config_version":99,"uptime_seconds":6}""".toByteArray(),
		)
		assertEquals(1, jdbc.queryForObject(
			"SELECT running_config_version FROM organisations WHERE id = ?",
			Int::class.java,
			orgA,
		))

		// A lower version never moves running_config_version backwards.
		handler().handleHeartbeat(
			"org.$orgA.heartbeat",
			"""{"config_version":0,"uptime_seconds":7}""".toByteArray(),
		)
		assertEquals(1, jdbc.queryForObject(
			"SELECT running_config_version FROM organisations WHERE id = ?",
			Int::class.java,
			orgA,
		))

		val untouched = insertOrg(OrgState.STARTING)
		insertConfigs(untouched, latest = 1, published = 1, applied = null)
		val badPayloads = listOf(
			"".toByteArray(),
			"not json".toByteArray(),
			"[]".toByteArray(),
			"{\"config_version\":1}".toByteArray(),
			"{\"uptime_seconds\":1}".toByteArray(),
			"{\"config_version\":-1,\"uptime_seconds\":1}".toByteArray(),
			"{\"config_version\":1,\"uptime_seconds\":-1}".toByteArray(),
			"{\"config_version\":\"1\",\"uptime_seconds\":1}".toByteArray(),
			"{\"config_version\":1.5,\"uptime_seconds\":1}".toByteArray(),
			"{\"config_version\":1,\"uptime_seconds\":1,\"pad\":\"${"x".repeat(ProxyStatusHandler.MAX_HEARTBEAT_BYTES)}\"}".toByteArray(),
		)
		badPayloads.forEach { handler().handleHeartbeat("org.$untouched.heartbeat", it) }
		val badSubjects = listOf(
			"org.${untouched.toString().uppercase()}.heartbeat",
			"org.$untouched.heartbeat.extra",
			"org.$untouched.config.ack",
			"evil.org.$untouched.heartbeat",
		)
		badSubjects.forEach {
			handler().handleHeartbeat(it, """{"config_version":1,"uptime_seconds":1}""".toByteArray())
		}
		val unchanged = jdbc.queryForMap(
			"SELECT state, last_heartbeat_at FROM organisations WHERE id = ?",
			untouched,
		)
		assertEquals("STARTING", unchanged["state"])
		assertNull(unchanged["last_heartbeat_at"])
	}

	@Test
	fun `stale online and starting orgs are marked offline`() {
		val now = Instant.parse("2026-10-18T14:35:12Z")
		val old = now.minusSeconds(60)
		val fresh = now.minusSeconds(10)

		val onlineOld = insertOrg(OrgState.ONLINE, createdAt = old, heartbeat = old)
		val startingOld = insertOrg(OrgState.STARTING, createdAt = old, heartbeat = null)
		val onlineFresh = insertOrg(OrgState.ONLINE, createdAt = old, heartbeat = fresh)
		val startingFresh = insertOrg(OrgState.STARTING, createdAt = fresh, heartbeat = null)
		val creatingOld = insertOrg(OrgState.CREATING, createdAt = old, heartbeat = null)
		val deletingOld = insertOrg(OrgState.DELETING, createdAt = old, heartbeat = old)

		val changed = organisations.markStaleOffline(now.minusSeconds(30), now)

		assertEquals(2, changed)
		assertEquals("OFFLINE", stateOf(onlineOld))
		assertEquals("OFFLINE", stateOf(startingOld))
		assertEquals("ONLINE", stateOf(onlineFresh))
		assertEquals("STARTING", stateOf(startingFresh))
		assertEquals("CREATING", stateOf(creatingOld))
		assertEquals("DELETING", stateOf(deletingOld))
		assertNotNull(jdbc.queryForObject(
			"SELECT updated_at FROM organisations WHERE id = ?",
			Timestamp::class.java,
			onlineOld,
		))
		assertEquals(Timestamp.from(now), jdbc.queryForObject(
			"SELECT updated_at FROM organisations WHERE id = ?",
			Timestamp::class.java,
			onlineOld,
		))
		assertFalse(jdbc.queryForObject(
			"SELECT state = 'OFFLINE' FROM organisations WHERE id = ?",
			Boolean::class.java,
			onlineFresh,
		)!!)
	}

	private fun handler(): ProxyStatusHandler =
		ProxyStatusHandler(
			organisations,
			objectMapper,
			Clock.fixed(now, ZoneOffset.UTC),
		)

	private fun insertOrg(
		state: OrgState,
		createdAt: Instant = now.minusSeconds(120),
		heartbeat: Instant? = null,
		runningVersion: Int? = null,
	): UUID {
		val id = UUID.randomUUID()
		jdbc.update(
			"""
			INSERT INTO organisations (
			    id, name, state, last_heartbeat_at, running_config_version,
			    created_at, updated_at
			) VALUES (?, ?, ?, ?, ?, ?, ?)
			""".trimIndent(),
			id,
			"Org $id",
			state.name,
			heartbeat?.let { Timestamp.from(it) },
			runningVersion,
			Timestamp.from(createdAt),
			Timestamp.from(createdAt),
		)
		return id
	}

	private fun insertConfigs(orgId: UUID, latest: Int, published: Int?, applied: Int?) {
		for (version in 1..latest) {
			jdbc.update(
				"""
				INSERT INTO org_configs (
				    org_id, version, schema_version, document, content_hash, source
				) VALUES (?, ?, 1, '{}'::jsonb, ?, 'default')
				""".trimIndent(),
				orgId,
				version,
				"hash-$version",
			)
		}
		jdbc.update(
			"""
			INSERT INTO org_config_state (org_id, latest_version, published_version, applied_version)
			VALUES (?, ?, ?, ?)
			""".trimIndent(),
			orgId,
			latest,
			published,
			applied,
		)
	}

	private fun configState(orgId: UUID): Map<String, Any?> =
		jdbc.queryForMap(
			"""
			SELECT latest_version, published_version, applied_version, updated_at
			FROM org_config_state
			WHERE org_id = ?
			""".trimIndent(),
			orgId,
		)

	private fun stateOf(orgId: UUID): String =
		jdbc.queryForObject("SELECT state FROM organisations WHERE id = ?", String::class.java, orgId)!!
}
