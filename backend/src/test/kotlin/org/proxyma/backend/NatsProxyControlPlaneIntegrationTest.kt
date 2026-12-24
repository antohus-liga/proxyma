package org.proxyma.backend

import io.nats.client.Connection
import io.nats.client.Nats
import io.nats.client.PullSubscribeOptions
import io.nats.client.api.AckPolicy
import io.nats.client.api.DeliverPolicy
import org.junit.jupiter.api.AfterEach
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertNotNull
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.BeforeEach
import org.junit.jupiter.api.Test
import org.proxyma.backend.config.NatsProperties
import org.proxyma.backend.config.ProxymaProperties
import org.proxyma.backend.organisation.OrgState
import org.proxyma.backend.organisation.OrganisationRepository
import org.proxyma.backend.proxy.NatsProxyControlPlane
import org.proxyma.backend.proxy.ProxyStatusHandler
import org.springframework.beans.factory.annotation.Autowired
import org.springframework.jdbc.core.JdbcTemplate
import org.testcontainers.containers.GenericContainer
import org.testcontainers.containers.wait.strategy.Wait
import org.testcontainers.junit.jupiter.Container
import org.testcontainers.junit.jupiter.Testcontainers
import tools.jackson.databind.ObjectMapper
import java.sql.Timestamp
import java.time.Clock
import java.time.Duration
import java.time.Instant
import java.time.ZoneOffset
import java.util.UUID
import java.util.concurrent.CountDownLatch
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

@Testcontainers(disabledWithoutDocker = true)
class NatsProxyControlPlaneIntegrationTest : IntegrationTestBase() {

	@Autowired
	private lateinit var jdbc: JdbcTemplate

	@Autowired
	private lateinit var organisations: OrganisationRepository

	private val objectMapper = ObjectMapper()
	private val now = Instant.parse("2026-10-18T14:35:12Z")
	private var controlPlane: NatsProxyControlPlane? = null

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

	@AfterEach
	fun closeControlPlane() {
		controlPlane?.close()
		controlPlane = null
	}

	@Test
	fun `topology creates the streams and KV bucket and the per-org consumer matches the contract`() {
		val orgId = UUID.randomUUID()
		val cp = controlPlane()
		cp.ensureTopology()
		cp.ensureTopology()
		cp.ensureConfigConsumer(orgId)
		cp.ensureConfigConsumer(orgId)

		withAdmin { admin ->
			val jsm = admin.jetStreamManagement()
			assertTrue(jsm.streamNames.containsAll(listOf(
				NatsProxyControlPlane.CONFIG_STREAM,
				NatsProxyControlPlane.ACK_STREAM,
				NatsProxyControlPlane.LOG_STREAM,
				NatsProxyControlPlane.EVENT_STREAM,
			)))

			val config = jsm.getStreamInfo(NatsProxyControlPlane.CONFIG_STREAM).config
			assertEquals(listOf("org.*.config"), config.subjects)
			assertEquals(io.nats.client.api.RetentionPolicy.Limits, config.retentionPolicy)
			assertEquals(io.nats.client.api.StorageType.File, config.storageType)
			assertEquals(1L, config.maxMsgsPerSubject)
			assertEquals(NatsProxyControlPlane.MAX_CONFIG_BYTES.toLong(), config.maxMsgSize)
			assertTrue(config.allowDirect)

			val acks = jsm.getStreamInfo(NatsProxyControlPlane.ACK_STREAM).config
			assertEquals(listOf("org.*.config.ack"), acks.subjects)
			assertEquals(io.nats.client.api.RetentionPolicy.Limits, acks.retentionPolicy)
			assertEquals(io.nats.client.api.StorageType.File, acks.storageType)
			assertEquals(Duration.ofHours(1), acks.maxAge)
			assertEquals(64L * 1024 * 1024, acks.maxBytes)

			val logs = jsm.getStreamInfo(NatsProxyControlPlane.LOG_STREAM).config
			assertEquals(listOf("org.*.logs"), logs.subjects)
			assertEquals(Duration.ofHours(24), logs.maxAge)
			assertEquals(512L * 1024 * 1024, logs.maxBytes)

			val events = jsm.getStreamInfo(NatsProxyControlPlane.EVENT_STREAM).config
			assertEquals(listOf("org.*.events.ban"), events.subjects)
			assertEquals(Duration.ofDays(7), events.maxAge)
			assertEquals(256L * 1024 * 1024, events.maxBytes)

			assertTrue(admin.keyValueManagement().bucketNames.contains(NatsProxyControlPlane.BANS_BUCKET))
			val kv = admin.keyValueManagement().getStatus(NatsProxyControlPlane.BANS_BUCKET)
			assertEquals(1L, kv.maxHistoryPerKey)
			assertEquals(io.nats.client.api.StorageType.File, kv.storageType)
			assertEquals(1024L, kv.maxValueSize)
			assertEquals(1024L, kv.backingStreamInfo.config.maxMsgSize)

			val consumer = jsm.getConsumerInfo(
				NatsProxyControlPlane.CONFIG_STREAM,
				NatsProxyControlPlane.configConsumerName(orgId),
			)
			assertEquals("config_$orgId", consumer.name)
			val cc = consumer.consumerConfiguration
			assertEquals("config_$orgId", cc.durable)
			assertEquals("config_$orgId", cc.name)
			assertEquals("org.$orgId.config", cc.filterSubject)
			assertEquals(io.nats.client.api.DeliverPolicy.LastPerSubject, cc.deliverPolicy)
			assertEquals(io.nats.client.api.AckPolicy.Explicit, cc.ackPolicy)
			assertEquals(Duration.ofSeconds(30), cc.ackWait)
			assertEquals(1L, cc.maxAckPending)
			assertEquals(10L, cc.maxDeliver)
			assertEquals(io.nats.client.api.ReplayPolicy.Instant, cc.replayPolicy)
		}
	}

	@Test
	fun `publishing config stores the versioned envelope and delivers it to the org consumer`() {
		val orgId = UUID.randomUUID()
		val cp = controlPlane()
		cp.ensureTopology()
		cp.ensureConfigConsumer(orgId)

		val documentV1 = """{"routes":[],"rate_limit":{"enabled":true}}"""
		cp.publishConfig(orgId, version = 7, schemaVersion = 1, documentJson = documentV1)

		withAdmin { admin ->
			val info = admin.jetStreamManagement().getStreamInfo(NatsProxyControlPlane.CONFIG_STREAM)
			val stored = admin.jetStreamManagement().getMessage(
				NatsProxyControlPlane.CONFIG_STREAM,
				info.streamState.lastSequence,
			)
			assertEquals("org.$orgId.config", stored.subject)
			val envelope = objectMapper.readTree(stored.data)
			assertEquals(7, envelope.get("version").asInt())
			assertEquals(1, envelope.get("schema_version").asInt())
			assertEquals(objectMapper.readTree(documentV1), envelope.get("config"))
			assertEquals(setOf("version", "schema_version", "config"), envelope.propertyNames().toSet())

			val subscription = admin.jetStream().subscribe(
				"org.$orgId.config",
				PullSubscribeOptions.bind(
					NatsProxyControlPlane.CONFIG_STREAM,
					NatsProxyControlPlane.configConsumerName(orgId),
				),
			)
			try {
				val first = subscription.fetch(1, Duration.ofSeconds(5))
				assertEquals(1, first.size)
				assertEquals("org.$orgId.config", first.single().subject)
				assertEquals(
					objectMapper.readTree(stored.data),
					objectMapper.readTree(first.single().data),
				)
				first.single().ackSync(Duration.ofSeconds(5))

				val documentV2 = """{"routes":[{"id":"api"}]}"""
				cp.publishConfig(orgId, version = 8, schemaVersion = 1, documentJson = documentV2)
				val second = subscription.fetch(1, Duration.ofSeconds(5))
				assertEquals(1, second.size)
				val envelopeV2 = objectMapper.readTree(second.single().data)
				assertEquals(8, envelopeV2.get("version").asInt())
				assertEquals(objectMapper.readTree(documentV2), envelopeV2.get("config"))
				second.single().ackSync(Duration.ofSeconds(5))

				val consumer = admin.jetStreamManagement().getConsumerInfo(
					NatsProxyControlPlane.CONFIG_STREAM,
					NatsProxyControlPlane.configConsumerName(orgId),
				)
				assertEquals(0L, consumer.numAckPending)
			} finally {
				subscription.unsubscribe()
			}
		}
	}

	@Test
	fun `durable log consumer delivers pre-existing logs and always acks poison entries`() {
		val orgId = UUID.randomUUID()
		val subject = "org.$orgId.logs"
		val cp = controlPlane()
		cp.ensureTopology()
		withAdmin { admin ->
			runCatching {
				admin.jetStreamManagement().deleteConsumer(
					NatsProxyControlPlane.LOG_STREAM,
					NatsProxyControlPlane.BACKEND_LOG_CONSUMER,
				)
			}
			admin.jetStreamManagement().purgeStream(NatsProxyControlPlane.LOG_STREAM)
			admin.jetStream().publish(subject, """{"id":"first"}""".toByteArray())
		}

		val poisonSeen = CountDownLatch(1)
		val secondReceived = LinkedBlockingQueue<String>()
		val callbackInvoked = AtomicBoolean(false)
		cp.ensureSubscriptions(
			onAck = { _, _ -> },
			onHeartbeat = { _, _ -> },
			onLog = { callbackSubject, data ->
				if (!callbackInvoked.getAndSet(true)) {
					poisonSeen.countDown()
					throw RuntimeException("poison log for $callbackSubject")
				}
				secondReceived.offer("$callbackSubject:${data.decodeToString()}")
			},
		)

		assertTrue(poisonSeen.await(5, TimeUnit.SECONDS), "pre-existing log was not delivered")
		withAdmin { admin ->
			val consumer = admin.jetStreamManagement().getConsumerInfo(
				NatsProxyControlPlane.LOG_STREAM,
				NatsProxyControlPlane.BACKEND_LOG_CONSUMER,
			)
			val cc = consumer.consumerConfiguration
			assertEquals(NatsProxyControlPlane.BACKEND_LOG_CONSUMER, cc.durable)
			assertEquals(NatsProxyControlPlane.BACKEND_LOG_CONSUMER, cc.name)
			assertEquals("org.*.logs", cc.filterSubject)
			assertEquals(DeliverPolicy.All, cc.deliverPolicy)
			assertEquals(AckPolicy.Explicit, cc.ackPolicy)
			assertEquals(Duration.ofSeconds(30), cc.ackWait)

			// The poison message was acknowledged; a following entry is delivered.
			admin.jetStream().publish(subject, """{"id":"second"}""".toByteArray())
		}

		val second = secondReceived.poll(5, TimeUnit.SECONDS)
		assertNotNull(second)
		assertTrue(second!!.startsWith("$subject:"))
		assertTrue(second.contains("\"second\""))

		withAdmin { admin ->
			awaitUntil("log consumer ack pending to drain") {
				admin.jetStreamManagement().getConsumerInfo(
					NatsProxyControlPlane.LOG_STREAM,
					NatsProxyControlPlane.BACKEND_LOG_CONSUMER,
				).numAckPending == 0L
			}
		}
	}

	@Test
	fun `acks, rejections and heartbeats flow through NATS into the database`() {
		val appliedOrg = createOrgForHandler(latest = 2, published = 2, applied = null)
		val rejectedOrg = createOrgForHandler(
			latest = 2,
			published = 2,
			applied = 1,
			runningVersion = 1,
		)
		val cp = controlPlane()
		cp.ensureTopology()
		cp.ensureConfigConsumer(appliedOrg)
		cp.ensureConfigConsumer(rejectedOrg)
		val handler = ProxyStatusHandler(
			organisations,
			objectMapper,
			Clock.fixed(now, ZoneOffset.UTC),
		)
		cp.ensureSubscriptions(handler::handleAck, handler::handleHeartbeat)
		cp.ensureSubscriptions(handler::handleAck, handler::handleHeartbeat)

		withAdmin { admin ->
			val js = admin.jetStream()

			js.publish(
				"org.$appliedOrg.config.ack",
				"""{"version":2,"status":"applied"}""".toByteArray(),
			)
			awaitUntil("applied ack for $appliedOrg") {
				organisations.findConfigState(appliedOrg)?.appliedVersion == 2
			}
			assertEquals(
				2,
				jdbc.queryForObject(
					"SELECT running_config_version FROM organisations WHERE id = ?",
					Int::class.java,
					appliedOrg,
				),
			)

			admin.publish(
				"org.$appliedOrg.heartbeat",
				"""{"config_version":2,"uptime_seconds":12}""".toByteArray(),
			)
			awaitUntil("heartbeat for $appliedOrg") {
				organisations.findById(appliedOrg)?.state == OrgState.ONLINE
			}
			val online = organisations.findById(appliedOrg)!!
			assertEquals(Instant.parse("2026-10-18T14:35:12Z"), online.lastHeartbeatAt)
			assertEquals(2, online.runningConfigVersion)

			js.publish(
				"org.$rejectedOrg.config.ack",
				"""
				{
				  "version": 2,
				  "status": "rejected",
				  "errors": [
				    {"path": "/routes/1/upstream/url", "message": "must be a valid http or https URL"}
				  ]
				}
				""".trimIndent().toByteArray(),
			)
			awaitUntil("rejected ack for $rejectedOrg") {
				jdbc.queryForObject(
					"SELECT rejected_at FROM org_configs WHERE org_id = ? AND version = 2",
					Timestamp::class.java,
					rejectedOrg,
				) != null
			}
			val rejection = jdbc.queryForMap(
				"SELECT rejection::text AS rejection FROM org_configs WHERE org_id = ? AND version = 2",
				rejectedOrg,
			)
			val error = objectMapper.readTree(rejection["rejection"] as String).get(0)
			assertEquals("/routes/1/upstream/url", error.get("path").asString())
			assertEquals("must be a valid http or https URL", error.get("message").asString())
			assertEquals(1, organisations.findConfigState(rejectedOrg)?.appliedVersion)
			assertEquals(1, organisations.findById(rejectedOrg)?.runningConfigVersion)

			// The proxy re-acknowledges an equal version after applying it; the
			// rejection is cleared and the running version advances.
			js.publish(
				"org.$rejectedOrg.config.ack",
				"""{"version":2,"status":"applied"}""".toByteArray(),
			)
			awaitUntil("applied ack clearing rejection for $rejectedOrg") {
				organisations.findConfigState(rejectedOrg)?.appliedVersion == 2
			}
			assertNull(jdbc.queryForObject(
				"SELECT rejected_at FROM org_configs WHERE org_id = ? AND version = 2",
				Timestamp::class.java,
				rejectedOrg,
			))
			assertEquals(2, organisations.findById(rejectedOrg)?.runningConfigVersion)
		}
	}

	private fun controlPlane(): NatsProxyControlPlane =
		NatsProxyControlPlane(
			ProxymaProperties(nats = NatsProperties(url = natsUrl())),
			objectMapper,
		).also { controlPlane = it }

	private fun natsUrl(): String = "nats://${nats.host}:${nats.getMappedPort(4222)}"

	private fun withAdmin(block: (Connection) -> Unit) {
		val admin = Nats.connect(natsUrl())
		try {
			block(admin)
		} finally {
			admin.close()
		}
	}

	private fun createOrgForHandler(
		latest: Int,
		published: Int?,
		applied: Int?,
		runningVersion: Int? = null,
	): UUID {
		val orgId = UUID.randomUUID()
		jdbc.update(
			"""
			INSERT INTO organisations (
			    id, name, state, running_config_version, created_at, updated_at
			) VALUES (?, ?, ?, ?, ?, ?)
			""".trimIndent(),
			orgId,
			"Org $orgId",
			OrgState.STARTING.name,
			runningVersion,
			Timestamp.from(now.minusSeconds(120)),
			Timestamp.from(now.minusSeconds(120)),
		)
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
		return orgId
	}

	private fun awaitUntil(description: String, condition: () -> Boolean) {
		val deadline = System.nanoTime() + Duration.ofSeconds(10).toNanos()
		while (System.nanoTime() < deadline) {
			if (runCatching(condition).getOrDefault(false)) {
				return
			}
			Thread.sleep(50)
		}
		assertTrue(condition(), "Timed out waiting for $description")
	}

	companion object {
		@Container
		@JvmStatic
		val nats: GenericContainer<*> = GenericContainer("nats:2.11-alpine")
			.withCommand("-js", "-sd", "/data")
			.withExposedPorts(4222)
			.waitingFor(Wait.forLogMessage(".*Server is ready.*", 1))
	}
}
