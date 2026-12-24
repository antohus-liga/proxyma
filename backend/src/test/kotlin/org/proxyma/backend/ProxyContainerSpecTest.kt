package org.proxyma.backend

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import org.proxyma.backend.config.DockerProperties
import org.proxyma.backend.config.NatsProperties
import org.proxyma.backend.config.ProxyProperties
import org.proxyma.backend.config.ProxymaProperties
import org.proxyma.backend.proxy.ProxyContainerSpecFactory
import java.util.UUID

class ProxyContainerSpecTest {

	private val orgId = UUID.fromString("b7a1e2d4-0000-4000-8000-000000000001")

	@Test
	fun `the container is hardened and fixed by backend policy`() {
		val properties = ProxymaProperties(
			docker = DockerProperties(
				host = "unix:///var/run/docker.sock",
				image = "registry.example/proxyma-proxy:sha-123",
				network = "proxyma-data",
			),
			proxy = ProxyProperties(
				upstreamDeny = " internal.example:9000 , 10.0.0.5:8080 ",
				memoryBytes = 64L * 1024 * 1024,
				nanoCpus = 500_000_000L,
				pidsLimit = 42,
				bindAddress = "127.0.0.1",
				portStart = 20_000,
				portEnd = 20_999,
			),
		)
		val factory = ProxyContainerSpecFactory(properties)

		val spec = factory.create(orgId, hostPort = 20_017)

		assertEquals("proxyma-proxy-$orgId", spec.containerName)
		assertEquals("registry.example/proxyma-proxy:sha-123", spec.image)
		assertEquals("proxyma-data", spec.network)
		assertEquals("65532:65532", spec.user)
		assertTrue(spec.readOnlyRootfs)
		assertEquals(listOf("ALL"), spec.capDrop)
		assertEquals(listOf("no-new-privileges:true"), spec.securityOptions)
		assertEquals(mapOf("/tmp" to "rw,noexec,nosuid,size=16m"), spec.tmpfs)
		assertEquals(64L * 1024 * 1024, spec.memoryBytes)
		assertEquals(spec.memoryBytes, spec.memorySwapBytes)
		assertEquals(500_000_000L, spec.nanoCpus)
		assertEquals(42L, spec.pidsLimit)
		assertEquals("unless-stopped", spec.restartPolicy)
		assertEquals(listOf("host.docker.internal:host-gateway"), spec.extraHosts)
		assertEquals(
			mapOf(
				"proxyma.managed" to "true",
				"proxyma.org" to orgId.toString(),
			),
			spec.labels,
		)
		assertEquals("127.0.0.1", spec.bindAddress)
		assertEquals(20_017, spec.hostPort)
		assertEquals(8080, spec.containerPort)
	}

	@Test
	fun `the environment comes only from fixed proxy settings`() {
		val factory = ProxyContainerSpecFactory(ProxymaProperties())
		val spec = factory.create(orgId, hostPort = 20_001)

		assertEquals(
			linkedMapOf(
				"PROXYMA_ORG_ID" to orgId.toString(),
				"PROXYMA_NATS_URL" to "nats://nats:4222",
				"PROXYMA_CONFIG_CONSUMER" to "config_$orgId",
				"PROXYMA_INBOX_PREFIX" to "_INBOX.$orgId",
				"PROXYMA_LISTEN_ADDR" to "0.0.0.0:8080",
				"PROXYMA_ALLOW_PRIVATE_UPSTREAMS" to "true",
				"PROXYMA_UPSTREAM_DENY" to factory.upstreamDenyList(),
				"PROXYMA_HOST_GATEWAY" to "host.docker.internal",
				"PROXYMA_REWRITE_LOCALHOST" to "true",
				"PROXYMA_LOG_FORMAT" to "json",
			),
			spec.env,
		)
	}

	@Test
	fun `the deny list always contains local infrastructure and operator extras`() {
		val properties = ProxymaProperties(
			nats = NatsProperties(url = "nats://127.0.0.1:4222"),
			docker = DockerProperties(host = "tcp://127.0.0.1:2375"),
			proxy = ProxyProperties(
				containerNatsUrl = "tls://nats.internal:4443",
				upstreamDeny = "internal.example:9000, 10.0.0.5:8080",
			),
		)
		val deny = ProxyContainerSpecFactory(properties).upstreamDenyList().split(',')

		assertTrue(deny.containsAll(listOf(
			"host.docker.internal:8080",
			"127.0.0.1:8080",
			"localhost:8080",
			"nats:4222",
			"postgres:5432",
			"clickhouse:8123",
			"clickhouse:9000",
			"127.0.0.1:4222",
			"127.0.0.1:5432",
			"127.0.0.1:8123",
			"127.0.0.1:9000",
			"127.0.0.1:2375",
			"127.0.0.1:2376",
			"host.docker.internal:2375",
			"host.docker.internal:2376",
			"nats.internal:4443",
			"internal.example:9000",
			"10.0.0.5:8080",
		)))
		assertFalse(deny.any { it.isBlank() })
		assertEquals(deny.size, deny.toSet().size, "deny entries must be unique")
	}

	@Test
	fun `every org gets a distinct consumer name`() {
		assertEquals("config_$orgId", ProxyContainerSpecFactory.configConsumerName(orgId))
		assertEquals("proxyma-proxy-$orgId", ProxyContainerSpecFactory.containerName(orgId))
	}
}
