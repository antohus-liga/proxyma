package org.proxyma.backend.proxy

import org.proxyma.backend.config.ProxymaProperties
import org.springframework.stereotype.Component
import java.net.URI
import java.util.UUID

/**
 * Everything Docker needs to create one hardened org proxy.
 *
 * Every field is built by the backend from fixed policy and operator
 * configuration. Nothing here comes from a user request: the only per-org
 * values are the organisation UUID and the port allocated to it.
 */
data class ProxyContainerSpec(
	val orgId: UUID,
	val containerName: String,
	val image: String,
	val network: String,
	val user: String,
	val readOnlyRootfs: Boolean,
	val capDrop: List<String>,
	val securityOptions: List<String>,
	val tmpfs: Map<String, String>,
	val memoryBytes: Long,
	val memorySwapBytes: Long,
	val nanoCpus: Long,
	val pidsLimit: Long,
	val restartPolicy: String,
	val extraHosts: List<String>,
	val labels: Map<String, String>,
	val env: Map<String, String>,
	val bindAddress: String,
	val hostPort: Int,
	val containerPort: Int,
)

@Component
class ProxyContainerSpecFactory(
	private val properties: ProxymaProperties,
) {

	fun create(orgId: UUID, hostPort: Int): ProxyContainerSpec {
		val org = orgId.toString()
		val env = linkedMapOf(
			"PROXYMA_ORG_ID" to org,
			"PROXYMA_NATS_URL" to properties.proxy.containerNatsUrl.trim(),
			"PROXYMA_CONFIG_CONSUMER" to configConsumerName(orgId),
			"PROXYMA_INBOX_PREFIX" to "_INBOX.$org",
			"PROXYMA_LISTEN_ADDR" to "0.0.0.0:$PROXY_PORT",
			"PROXYMA_ALLOW_PRIVATE_UPSTREAMS" to properties.proxy.allowPrivateUpstreams.toString(),
			"PROXYMA_UPSTREAM_DENY" to upstreamDenyList(),
			"PROXYMA_HOST_GATEWAY" to properties.proxy.hostGateway.trim(),
			"PROXYMA_REWRITE_LOCALHOST" to "true",
			"PROXYMA_LOG_FORMAT" to "json",
		)

		return ProxyContainerSpec(
			orgId = orgId,
			containerName = containerName(orgId),
			image = properties.docker.image,
			network = properties.docker.network,
			user = CONTAINER_USER,
			readOnlyRootfs = true,
			capDrop = listOf("ALL"),
			securityOptions = listOf("no-new-privileges:true"),
			tmpfs = mapOf("/tmp" to "rw,noexec,nosuid,size=16m"),
			memoryBytes = properties.proxy.memoryBytes,
			memorySwapBytes = properties.proxy.memoryBytes,
			nanoCpus = properties.proxy.nanoCpus,
			pidsLimit = properties.proxy.pidsLimit,
			restartPolicy = "unless-stopped",
			extraHosts = listOf("${properties.proxy.hostGateway.trim()}:host-gateway"),
			labels = mapOf(
				LABEL_MANAGED to "true",
				LABEL_ORG to org,
			),
			env = env,
			bindAddress = properties.proxy.bindAddress.trim(),
			hostPort = hostPort,
			containerPort = PROXY_PORT,
		)
	}

	/**
	 * Proxyma's own infrastructure is denied by address:port as a second layer
	 * behind the Docker network separation. The list is combined with any extra
	 * operator entries from `PROXYMA_PROXY_UPSTREAM_DENY`.
	 */
	fun upstreamDenyList(): String {
		val entries = linkedSetOf(
			"host.docker.internal:$PROXY_PORT",
			"127.0.0.1:$PROXY_PORT",
			"localhost:$PROXY_PORT",
			"backend:$PROXY_PORT",
			"nats:4222",
			"postgres:5432",
			"clickhouse:8123",
			"clickhouse:9000",
			"127.0.0.1:4222",
			"localhost:4222",
			"127.0.0.1:5432",
			"127.0.0.1:8123",
			"127.0.0.1:9000",
			"127.0.0.1:2375",
			"127.0.0.1:2376",
			"host.docker.internal:2375",
			"host.docker.internal:2376",
		)
		addHostPort(entries, properties.nats.url, defaultPort = 4222)
		addHostPort(entries, properties.proxy.containerNatsUrl, defaultPort = 4222)
		addHostPort(entries, properties.docker.host, defaultPort = null)
		properties.proxy.upstreamDeny
			.split(',')
			.map { it.trim() }
			.filter { it.isNotEmpty() }
			.forEach { entries += it }
		return entries.joinToString(",")
	}

	private fun addHostPort(entries: MutableSet<String>, raw: String, defaultPort: Int?) {
		val uri = runCatching { URI(raw.trim()) }.getOrNull() ?: return
		val host = uri.host?.takeIf { it.isNotBlank() } ?: return
		val port = if (uri.port > 0) uri.port else defaultPort ?: return
		entries += "$host:$port"
	}

	companion object {
		const val PROXY_PORT = 8080
		const val CONTAINER_USER = "65532:65532"
		const val LABEL_MANAGED = "proxyma.managed"
		const val LABEL_ORG = "proxyma.org"

		fun containerName(orgId: UUID): String = "proxyma-proxy-$orgId"
		fun configConsumerName(orgId: UUID): String = "config_$orgId"
	}
}
