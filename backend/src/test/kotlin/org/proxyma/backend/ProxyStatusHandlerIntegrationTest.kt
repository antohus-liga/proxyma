package org.proxyma.backend

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertNotNull
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.BeforeEach
import org.junit.jupiter.api.Test
import org.proxyma.backend.config.ProxymaProperties
import org.proxyma.backend.organisation.OrgState
import org.proxyma.backend.organisation.OrganisationRepository
import org.proxyma.backend.proxy.OrgProvisioner
import org.proxyma.backend.proxy.ProxyContainerInfo
import org.proxyma.backend.proxy.ProxyContainerRuntime
import org.proxyma.backend.proxy.ProxyContainerSpec
import org.proxyma.backend.proxy.ProxyContainerSpecFactory
import org.proxyma.backend.proxy.ProxyControlPlane
import org.proxyma.backend.proxy.ProxyLifecycleScheduler
import org.proxyma.backend.proxy.ProxyStatusHandler
import org.proxyma.backend.stream.LiveEventBroker
import org.proxyma.backend.stream.LogFilters
import org.proxyma.backend.stream.StreamEvent
import org.springframework.beans.factory.annotation.Autowired
import org.springframework.jdbc.core.JdbcTemplate
import tools.jackson.databind.ObjectMapper
import java.sql.Timestamp
import java.time.Clock
import java.time.Instant
import java.time.ZoneOffset
import java.util.UUID
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit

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

		// Older versions cannot move applied_version backwards, and versions above
		// latest_version are ignored.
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
	fun `an applied ack advances published version when publish marking lags`() {
		val orgId = insertOrg(OrgState.STARTING)
		insertConfigs(orgId, latest = 5, published = 4, applied = 4)
		val broker = LiveEventBroker(objectMapper)
		val events = subscribe(broker, orgId)
		val handler = ProxyStatusHandler(organisations, objectMapper, Clock.fixed(now, ZoneOffset.UTC), broker)

		handler.handleAck(
			"org.$orgId.config.ack",
			"""{"version":5,"status":"applied"}""".toByteArray(),
		)

		val state = configState(orgId)
		assertEquals(5, state["published_version"])
		assertEquals(5, state["applied_version"])
		assertEquals(5, jdbc.queryForObject(
			"SELECT running_config_version FROM organisations WHERE id = ?",
			Int::class.java,
			orgId,
		))

		val event = events.poll(2, TimeUnit.SECONDS)!!
		assertEquals("config_status", event.event)
		val data = objectMapper.readTree(event.data)
		assertEquals(5, data.get("version").asInt())
		assertEquals("applied", data.get("status").asString())

		// The publisher's later markPublished is a no-op and cannot regress state.
		assertFalse(organisations.markPublished(orgId, 5, now.plusSeconds(1)))
		assertEquals(5, configState(orgId)["published_version"])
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
			"{\"version\":2,\"status\":\"applied\",\"status\":\"applied\"}".toByteArray(),
			"{\"version\":2,\"status\":\"applied\"} {}".toByteArray(),
			byteArrayOf(0xC3.toByte()),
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
		val firstState = configState(orgA)
		assertEquals(1, firstState["published_version"])
		assertEquals(1, firstState["applied_version"])

		val b = jdbc.queryForMap(
			"SELECT state, last_heartbeat_at FROM organisations WHERE id = ?",
			orgB,
		)
		assertEquals("OFFLINE", b["state"])
		assertNull(b["last_heartbeat_at"])

		// A heartbeat cannot claim a config version beyond latest_version.
		handler().handleHeartbeat(
			"org.$orgA.heartbeat",
			"""{"config_version":99,"uptime_seconds":6}""".toByteArray(),
		)
		assertEquals(1, jdbc.queryForObject(
			"SELECT running_config_version FROM organisations WHERE id = ?",
			Int::class.java,
			orgA,
		))
		assertEquals(1, configState(orgA)["applied_version"])

		// A lower version never moves running_config_version or applied_version
		// backwards.
		handler().handleHeartbeat(
			"org.$orgA.heartbeat",
			"""{"config_version":0,"uptime_seconds":7}""".toByteArray(),
		)
		assertEquals(1, jdbc.queryForObject(
			"SELECT running_config_version FROM organisations WHERE id = ?",
			Int::class.java,
			orgA,
		))
		assertEquals(1, configState(orgA)["applied_version"])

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
			"{\"config_version\":1,\"uptime_seconds\":1,\"uptime_seconds\":2}".toByteArray(),
			"{\"config_version\":1,\"uptime_seconds\":1} []".toByteArray(),
			byteArrayOf(0xC3.toByte()),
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

	@Test
	fun `config status events are published only when an ack changes state`() {
		val broker = LiveEventBroker(objectMapper)
		val appliedOrg = insertOrg(OrgState.STARTING)
		insertConfigs(appliedOrg, latest = 2, published = 2, applied = null)
		val appliedEvents = subscribe(broker, appliedOrg)
		val handler = ProxyStatusHandler(organisations, objectMapper, Clock.fixed(now, ZoneOffset.UTC), broker)

		handler.handleAck("org.$appliedOrg.config.ack", """{"version":2,"status":"applied"}""".toByteArray())
		val applied = appliedEvents.poll(2, TimeUnit.SECONDS)!!
		assertEquals("config_status", applied.event)
		assertNull(applied.id)
		val appliedData = objectMapper.readTree(applied.data)
		assertEquals(2, appliedData.get("version").asInt())
		assertEquals("applied", appliedData.get("status").asString())
		assertFalse(appliedData.has("errors"))

		// Repeating the same ack is a no-op and emits nothing.
		handler.handleAck("org.$appliedOrg.config.ack", """{"version":2,"status":"applied"}""".toByteArray())
		assertNull(appliedEvents.poll(150, TimeUnit.MILLISECONDS))

		val rejectedOrg = insertOrg(OrgState.ONLINE, runningVersion = 2)
		insertConfigs(rejectedOrg, latest = 3, published = 3, applied = 2)
		val rejectedEvents = subscribe(broker, rejectedOrg)
		val errors = """[{"path":"/routes/0/upstream/url","message":"bad"}]"""
		handler.handleAck(
			"org.$rejectedOrg.config.ack",
			"""{"version":3,"status":"rejected","errors":$errors}""".toByteArray(),
		)
		val rejected = rejectedEvents.poll(2, TimeUnit.SECONDS)!!
		assertEquals("config_status", rejected.event)
		assertNull(rejected.id)
		val rejectedData = objectMapper.readTree(rejected.data)
		assertEquals(3, rejectedData.get("version").asInt())
		assertEquals("rejected", rejectedData.get("status").asString())
		assertEquals("/routes/0/upstream/url", rejectedData.get("errors").get(0).get("path").asString())

		handler.handleAck(
			"org.$rejectedOrg.config.ack",
			"""{"version":3,"status":"rejected","errors":$errors}""".toByteArray(),
		)
		assertNull(rejectedEvents.poll(150, TimeUnit.MILLISECONDS))
		assertNull(appliedEvents.poll(50, TimeUnit.MILLISECONDS))
	}

	@Test
	fun `proxy status events are published only on actual heartbeat transitions`() {
		val orgId = insertOrg(OrgState.STARTING)
		insertConfigs(orgId, latest = 2, published = 2, applied = 2)
		val broker = LiveEventBroker(objectMapper)
		val events = subscribe(broker, orgId)
		val handler = ProxyStatusHandler(organisations, objectMapper, Clock.fixed(now, ZoneOffset.UTC), broker)

		handler.handleHeartbeat(
			"org.$orgId.heartbeat",
			"""{"config_version":2,"uptime_seconds":1}""".toByteArray(),
		)
		val online = events.poll(2, TimeUnit.SECONDS)!!
		assertEquals("proxy_status", online.event)
		assertNull(online.id)
		val onlineData = objectMapper.readTree(online.data)
		assertEquals("ONLINE", onlineData.get("state").asString())
		assertEquals(2, onlineData.get("running_config_version").asInt())

		// Same state/version and an older version are recorded but emit nothing.
		handler.handleHeartbeat(
			"org.$orgId.heartbeat",
			"""{"config_version":2,"uptime_seconds":2}""".toByteArray(),
		)
		handler.handleHeartbeat(
			"org.$orgId.heartbeat",
			"""{"config_version":0,"uptime_seconds":3}""".toByteArray(),
		)
		assertNull(events.poll(150, TimeUnit.MILLISECONDS))
	}

	@Test
	fun `heartbeat repairs a missed ack and emits config status`() {
		val orgId = insertOrg(OrgState.ONLINE, runningVersion = 5)
		insertConfigs(orgId, latest = 5, published = 5, applied = 4)
		val broker = LiveEventBroker(objectMapper)
		val events = subscribe(broker, orgId)
		val handler = ProxyStatusHandler(organisations, objectMapper, Clock.fixed(now, ZoneOffset.UTC), broker)

		handler.handleHeartbeat(
			"org.$orgId.heartbeat",
			"""{"config_version":5,"uptime_seconds":20}""".toByteArray(),
		)

		val state = configState(orgId)
		assertEquals(5, state["published_version"])
		assertEquals(5, state["applied_version"])

		val event = events.poll(2, TimeUnit.SECONDS)!!
		assertEquals("config_status", event.event)
		assertNull(event.id)
		val data = objectMapper.readTree(event.data)
		assertEquals(5, data.get("version").asInt())
		assertEquals("applied", data.get("status").asString())

		// The same heartbeat again is a no-op and publishes nothing.
		handler.handleHeartbeat(
			"org.$orgId.heartbeat",
			"""{"config_version":5,"uptime_seconds":21}""".toByteArray(),
		)
		assertNull(events.poll(150, TimeUnit.MILLISECONDS))
	}

	@Test
	fun `older heartbeats do not clear a rejected newer config`() {
		val orgId = insertOrg(OrgState.ONLINE, runningVersion = 4)
		insertConfigs(orgId, latest = 5, published = 5, applied = 4)
		jdbc.update(
			"""
			UPDATE org_configs
			SET rejected_at = ?, rejection = CAST(? AS jsonb)
			WHERE org_id = ? AND version = 5
			""".trimIndent(),
			Timestamp.from(now.minusSeconds(5)),
			"""{"errors":[{"path":"/routes/0","message":"bad"}]}""",
			orgId,
		)
		val broker = LiveEventBroker(objectMapper)
		val events = subscribe(broker, orgId)
		val handler = ProxyStatusHandler(organisations, objectMapper, Clock.fixed(now, ZoneOffset.UTC), broker)

		handler.handleHeartbeat(
			"org.$orgId.heartbeat",
			"""{"config_version":4,"uptime_seconds":20}""".toByteArray(),
		)

		val state = configState(orgId)
		assertEquals(4, state["applied_version"])
		assertEquals(Timestamp.from(now.minusSeconds(5)), jdbc.queryForObject(
			"SELECT rejected_at FROM org_configs WHERE org_id = ? AND version = 5",
			Timestamp::class.java,
			orgId,
		))
		assertNull(events.poll(150, TimeUnit.MILLISECONDS))
	}

	@Test
	fun `scheduler publishes offline events for stale proxies only`() {
		val staleOld = insertOrg(
			OrgState.ONLINE,
			createdAt = now.minusSeconds(120),
			heartbeat = now.minusSeconds(60),
			runningVersion = 1,
		)
		val staleStarting = insertOrg(OrgState.STARTING, createdAt = now.minusSeconds(120))
		val fresh = insertOrg(
			OrgState.ONLINE,
			createdAt = now.minusSeconds(120),
			heartbeat = now.minusSeconds(10),
			runningVersion = 1,
		)
		val broker = LiveEventBroker(objectMapper)
		val staleEvents = subscribe(broker, staleOld)
		val startingEvents = subscribe(broker, staleStarting)
		val freshEvents = subscribe(broker, fresh)

		val properties = ProxymaProperties()
		val controlPlane = object : ProxyControlPlane {
			override fun ensureTopology() = Unit
			override fun ensureConfigConsumer(orgId: UUID) = Unit
			override fun publishConfig(orgId: UUID, version: Int, schemaVersion: Int, documentJson: String) = Unit
			override fun ensureSubscriptions(
				onAck: (String, ByteArray) -> Unit,
				onHeartbeat: (String, ByteArray) -> Unit,
			) = Unit
		}
		val runtime = object : ProxyContainerRuntime {
			override fun find(containerName: String): ProxyContainerInfo? = null
			override fun createAndStart(spec: ProxyContainerSpec) =
				ProxyContainerInfo("container-${spec.orgId}", spec.containerName, true, spec.labels)
			override fun start(containerId: String) = Unit
			override fun remove(containerId: String) = Unit
			override fun listManaged(): List<ProxyContainerInfo> = emptyList()
		}
		val clock = Clock.fixed(now, ZoneOffset.UTC)
		val provisioner = OrgProvisioner(
			organisations = organisations,
			controlPlane = controlPlane,
			runtime = runtime,
			specFactory = ProxyContainerSpecFactory(properties),
			properties = properties,
			clock = clock,
		)
		val scheduler = ProxyLifecycleScheduler(
			properties = properties,
			controlPlane = controlPlane,
			statusHandler = ProxyStatusHandler(organisations, objectMapper, clock),
			provisioner = provisioner,
			organisations = organisations,
			clock = clock,
			logHandler = null,
			events = broker,
		)

		scheduler.reconcile()

		val offline = staleEvents.poll(2, TimeUnit.SECONDS)!!
		assertEquals("proxy_status", offline.event)
		assertNull(offline.id)
		val offlineData = objectMapper.readTree(offline.data)
		assertEquals("OFFLINE", offlineData.get("state").asString())
		assertFalse(offlineData.has("running_config_version"))

		val startingOffline = startingEvents.poll(2, TimeUnit.SECONDS)!!
		assertEquals(
			"OFFLINE",
			objectMapper.readTree(startingOffline.data).get("state").asString(),
		)
		assertNull(freshEvents.poll(150, TimeUnit.MILLISECONDS))
		assertEquals("ONLINE", stateOf(fresh))
		// The stale rows were updated; reconciliation may move them to STARTING
		// when it provisions a replacement, but the offline transition happened.
		assertNotNull(jdbc.queryForObject(
			"SELECT last_heartbeat_at FROM organisations WHERE id = ?",
			Timestamp::class.java,
			staleOld,
		))
	}

	private fun subscribe(broker: LiveEventBroker, orgId: UUID): LinkedBlockingQueue<StreamEvent> {
		val queue = LinkedBlockingQueue<StreamEvent>()
		broker.subscribe(orgId, LogFilters.NONE, { queue.offer(it) }, {})
		return queue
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
