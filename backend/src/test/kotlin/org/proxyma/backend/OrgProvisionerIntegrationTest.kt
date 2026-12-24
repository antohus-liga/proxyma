package org.proxyma.backend

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.BeforeEach
import org.junit.jupiter.api.Test
import org.proxyma.backend.config.ProxymaProperties
import org.proxyma.backend.organisation.DefaultProxyConfig
import org.proxyma.backend.organisation.OrgState
import org.proxyma.backend.organisation.OrganisationRepository
import org.proxyma.backend.proxy.OrgProvisioner
import org.proxyma.backend.proxy.ProxyContainerInfo
import org.proxyma.backend.proxy.ProxyContainerRuntime
import org.proxyma.backend.proxy.ProxyContainerSpec
import org.proxyma.backend.proxy.ProxyContainerSpecFactory
import org.proxyma.backend.proxy.ProxyControlPlane
import org.proxyma.backend.proxy.ProxyPortConflictException
import org.proxyma.backend.proxy.ProxyStatusHandler
import org.springframework.beans.factory.annotation.Autowired
import org.springframework.jdbc.core.JdbcTemplate
import tools.jackson.databind.ObjectMapper
import java.sql.Timestamp
import java.time.Clock
import java.time.Instant
import java.time.ZoneOffset
import java.util.UUID

class OrgProvisionerIntegrationTest : IntegrationTestBase() {

	@Autowired
	private lateinit var jdbc: JdbcTemplate

	@Autowired
	private lateinit var organisations: OrganisationRepository

	@Autowired
	private lateinit var properties: ProxymaProperties

	@Autowired
	private lateinit var defaultConfig: DefaultProxyConfig

	private val now = Instant.parse("2026-10-18T14:35:12Z")
	private val objectMapper = ObjectMapper()
	private val events = mutableListOf<String>()
	private val controlPlane = RecordingControlPlane(events)
	private val runtime = FakeContainerRuntime(events)
	private val clock = Clock.fixed(now, ZoneOffset.UTC)
	private val provisioner by lazy {
		OrgProvisioner(
			organisations = organisations,
			controlPlane = controlPlane,
			runtime = runtime,
			specFactory = ProxyContainerSpecFactory(properties),
			properties = properties,
			clock = clock,
		)
	}

	@BeforeEach
	fun reset() {
		jdbc.update("DELETE FROM platform_audit")
		jdbc.update("DELETE FROM org_audit_entries")
		jdbc.update("DELETE FROM org_config_state")
		jdbc.update("DELETE FROM org_configs")
		jdbc.update("DELETE FROM bans")
		jdbc.update("DELETE FROM org_memberships")
		jdbc.update("DELETE FROM organisations")
		jdbc.update("DELETE FROM refresh_tokens")
		jdbc.update("DELETE FROM users")
		events.clear()
		controlPlane.consumers.clear()
		controlPlane.published.clear()
		runtime.containers.clear()
		runtime.created.clear()
		runtime.attempts.clear()
		runtime.started.clear()
		runtime.removed.clear()
		runtime.failPorts.clear()
	}

	@Test
	fun `provisioning sets up NATS before creating a hardened container and is idempotent`() {
		val orgId = createOrgWithConfigV1()

		provisioner.provision(orgId)

		assertEquals(
			listOf(
				"ensureTopology",
				"ensureConsumer:$orgId",
				"publish:$orgId:1:1",
				"find:proxyma-proxy-$orgId",
				"createStart:${properties.proxy.portStart}",
			),
			events,
		)
		assertEquals(listOf(orgId), controlPlane.consumers)
		assertEquals(1, controlPlane.published.size)
		val published = controlPlane.published.single()
		assertEquals(orgId, published.orgId)
		assertEquals(1, published.version)
		assertEquals(1, published.schemaVersion)
		assertEquals(
			objectMapper.readTree(defaultConfig.documentJson),
			objectMapper.readTree(published.documentJson),
		)

		val spec = runtime.created.single()
		assertEquals(orgId, spec.orgId)
		assertEquals(properties.proxy.portStart, spec.hostPort)
		assertEquals(ProxyContainerSpecFactory.CONTAINER_USER, spec.user)
		assertEquals("true", spec.labels[ProxyContainerSpecFactory.LABEL_MANAGED])
		assertEquals(orgId.toString(), spec.labels[ProxyContainerSpecFactory.LABEL_ORG])

		val org = organisations.findById(orgId)!!
		assertEquals(OrgState.STARTING, org.state)
		assertEquals("container-1", org.containerId)
		assertEquals("proxyma-proxy-$orgId", org.containerName)
		assertEquals(properties.proxy.portStart, org.proxyPort)
		val configState = organisations.findConfigState(orgId)!!
		assertEquals(1, configState.latestVersion)
		assertEquals(1, configState.publishedVersion)
		assertNull(configState.appliedVersion)

		// A second pass re-finds the running container and does not create,
		// start or republish anything.
		events.clear()
		provisioner.provision(orgId)
		assertEquals(
			listOf(
				"ensureTopology",
				"ensureConsumer:$orgId",
				"find:proxyma-proxy-$orgId",
			),
			events,
		)
		assertEquals(1, runtime.created.size)
		assertEquals(1, runtime.containers.size)
		assertTrue(runtime.started.isEmpty())
		assertEquals(1, controlPlane.published.size)
		assertEquals(properties.proxy.portStart, organisations.findById(orgId)!!.proxyPort)
		assertEquals("container-1", organisations.findById(orgId)!!.containerId)
	}

	@Test
	fun `an existing stopped managed container is restarted instead of recreated`() {
		val orgId = createOrgWithConfigV1()
		val containerName = ProxyContainerSpecFactory.containerName(orgId)
		runtime.containers[containerName] = ProxyContainerInfo(
			containerId = "existing-container",
			containerName = containerName,
			running = false,
			labels = mapOf(
				ProxyContainerSpecFactory.LABEL_MANAGED to "true",
				ProxyContainerSpecFactory.LABEL_ORG to orgId.toString(),
			),
		)

		provisioner.provision(orgId)

		assertEquals(listOf("existing-container"), runtime.started)
		assertTrue(runtime.created.isEmpty())
		val org = organisations.findById(orgId)!!
		assertEquals("existing-container", org.containerId)
		assertEquals(containerName, org.containerName)
		assertEquals(OrgState.STARTING, org.state)
		assertEquals(1, organisations.findConfigState(orgId)!!.publishedVersion)
	}

	@Test
	fun `a Docker port conflict releases the port and retries with the next free one`() {
		val orgOne = createOrgWithConfigV1()
		provisioner.provision(orgOne)
		assertEquals(properties.proxy.portStart, organisations.findById(orgOne)!!.proxyPort)

		val orgTwo = createOrgWithConfigV1()
		runtime.failPorts += properties.proxy.portStart + 1
		provisioner.provision(orgTwo)

		assertEquals(
			listOf(
				properties.proxy.portStart + 1,
				properties.proxy.portStart + 2,
			),
			runtime.attempts.drop(1),
		)
		val org = organisations.findById(orgTwo)!!
		assertEquals(properties.proxy.portStart + 2, org.proxyPort)
		assertEquals(OrgState.STARTING, org.state)
		assertEquals(2, runtime.created.size)
		assertEquals(
			properties.proxy.portStart + 2,
			runtime.created.last().hostPort,
		)
		// Publishing happened before the port conflict and is not repeated.
		assertEquals(1, controlPlane.published.count { it.orgId == orgTwo })
		assertEquals(1, organisations.findConfigState(orgTwo)!!.publishedVersion)
	}

	@Test
	fun `republishPendingConfigs publishes the latest saved config`() {
		val orgId = createOrgWithConfigV1()
		provisioner.provision(orgId)
		assertEquals(1, organisations.findConfigState(orgId)!!.publishedVersion)

		val versionTwo = """{"routes":[]}"""
		jdbc.update(
			"""
			INSERT INTO org_configs (
			    org_id, version, schema_version, document, content_hash, source
			) VALUES (?, 2, 1, CAST(? AS jsonb), 'hash-2', 'user')
			""".trimIndent(),
			orgId,
			versionTwo,
		)
		jdbc.update(
			"UPDATE org_config_state SET latest_version = 2 WHERE org_id = ?",
			orgId,
		)
		events.clear()

		provisioner.republishPendingConfigs()

		assertEquals(
			listOf(
				"ensureTopology",
				"ensureConsumer:$orgId",
				"publish:$orgId:2:1",
			),
			events,
		)
		val published = controlPlane.published.last()
		assertEquals(2, published.version)
		assertEquals(1, published.schemaVersion)
		assertEquals(
			objectMapper.readTree(versionTwo),
			objectMapper.readTree(published.documentJson),
		)
		assertEquals(2, organisations.findConfigState(orgId)!!.publishedVersion)
		assertTrue(organisations.findPendingPublish().isEmpty())
	}

	@Test
	fun `a heartbeat from the provisioned proxy moves the org online`() {
		val orgId = createOrgWithConfigV1()
		provisioner.provision(orgId)
		assertEquals(OrgState.STARTING, organisations.findById(orgId)!!.state)

		ProxyStatusHandler(organisations, objectMapper, clock).handleHeartbeat(
			"org.$orgId.heartbeat",
			"""{"config_version":1,"uptime_seconds":4}""".toByteArray(),
		)

		val org = organisations.findById(orgId)!!
		assertEquals(OrgState.ONLINE, org.state)
		assertEquals(1, org.runningConfigVersion)
		assertEquals(now, org.lastHeartbeatAt)
		assertEquals(
			Timestamp.from(now),
			jdbc.queryForObject(
				"SELECT last_heartbeat_at FROM organisations WHERE id = ?",
				Timestamp::class.java,
				orgId,
			),
		)
	}

	@Test
	fun `orphan cleanup removes managed containers whose org is gone or deleting`() {
		val existingOrg = createOrgWithConfigV1()
		provisioner.provision(existingOrg)
		val deletingOrg = createOrgWithConfigV1()
		jdbc.update("UPDATE organisations SET state = 'DELETING' WHERE id = ?", deletingOrg)
		val missingOrg = UUID.randomUUID()

		fun managed(orgId: UUID, id: String) {
			runtime.containers[ProxyContainerSpecFactory.containerName(orgId)] = ProxyContainerInfo(
				containerId = id,
				containerName = ProxyContainerSpecFactory.containerName(orgId),
				running = true,
				labels = mapOf(
					ProxyContainerSpecFactory.LABEL_MANAGED to "true",
					ProxyContainerSpecFactory.LABEL_ORG to orgId.toString(),
				),
			)
		}
		managed(deletingOrg, "deleting-container")
		managed(missingOrg, "missing-container")
		// An unlabelled container that happens to use our name is never touched.
		val unlabelledName = ProxyContainerSpecFactory.containerName(UUID.randomUUID())
		runtime.containers[unlabelledName] = ProxyContainerInfo(
			containerId = "unlabelled-container",
			containerName = unlabelledName,
			running = true,
			labels = emptyMap(),
		)

		provisioner.removeOrphanContainers()

		assertEquals(
			setOf("deleting-container", "missing-container"),
			runtime.removed.toSet(),
		)
		assertTrue(runtime.containers.containsKey(ProxyContainerSpecFactory.containerName(existingOrg)))
		assertTrue(runtime.containers.containsKey(unlabelledName))
	}

	private fun createOrgWithConfigV1(): UUID {
		val orgId = UUID.randomUUID()
		organisations.insertOrganisation(orgId, "Org $orgId", OrgState.STARTING, now)
		organisations.insertConfig(
			id = UUID.randomUUID(),
			orgId = orgId,
			version = 1,
			schemaVersion = 1,
			documentJson = defaultConfig.documentJson,
			contentHash = defaultConfig.contentHash,
			source = "default",
			createdByUserId = null,
			now = now,
		)
		organisations.insertConfigState(orgId, latestVersion = 1, now = now)
		return orgId
	}

	private data class PublishedConfig(
		val orgId: UUID,
		val version: Int,
		val schemaVersion: Int,
		val documentJson: String,
	)

	private class RecordingControlPlane(
		private val events: MutableList<String>,
	) : ProxyControlPlane {
		val consumers = mutableListOf<UUID>()
		val published = mutableListOf<PublishedConfig>()

		override fun ensureTopology() {
			events += "ensureTopology"
		}

		override fun ensureConfigConsumer(orgId: UUID) {
			consumers += orgId
			events += "ensureConsumer:$orgId"
		}

		override fun publishConfig(
			orgId: UUID,
			version: Int,
			schemaVersion: Int,
			documentJson: String,
		) {
			published += PublishedConfig(orgId, version, schemaVersion, documentJson)
			events += "publish:$orgId:$version:$schemaVersion"
		}

		override fun ensureSubscriptions(
			onAck: (subject: String, data: ByteArray) -> Unit,
			onHeartbeat: (subject: String, data: ByteArray) -> Unit,
		) = Unit
	}

	private class FakeContainerRuntime(
		private val events: MutableList<String>,
	) : ProxyContainerRuntime {
		val containers = linkedMapOf<String, ProxyContainerInfo>()
		val created = mutableListOf<ProxyContainerSpec>()
		val attempts = mutableListOf<Int>()
		val started = mutableListOf<String>()
		val removed = mutableListOf<String>()
		val failPorts = mutableSetOf<Int>()

		override fun find(containerName: String): ProxyContainerInfo? {
			events += "find:$containerName"
			return containers[containerName]
		}

		override fun createAndStart(spec: ProxyContainerSpec): ProxyContainerInfo {
			attempts += spec.hostPort
			events += "createStart:${spec.hostPort}"
			if (spec.hostPort in failPorts) {
				throw ProxyPortConflictException("port ${spec.hostPort} is already allocated")
			}
			created += spec
			val info = ProxyContainerInfo(
				containerId = "container-${created.size}",
				containerName = spec.containerName,
				running = true,
				labels = spec.labels,
			)
			containers[spec.containerName] = info
			return info
		}

		override fun start(containerId: String) {
			started += containerId
			events += "start:$containerId"
			val entry = containers.entries.firstOrNull { it.value.containerId == containerId } ?: return
			entry.setValue(entry.value.copy(running = true))
		}

		override fun remove(containerId: String) {
			removed += containerId
			val entry = containers.entries.firstOrNull { it.value.containerId == containerId } ?: return
			containers.remove(entry.key)
		}

		override fun listManaged(): List<ProxyContainerInfo> = containers.values.toList()
	}
}
