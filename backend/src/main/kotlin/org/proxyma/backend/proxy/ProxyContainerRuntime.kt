package org.proxyma.backend.proxy

data class ProxyContainerInfo(
	val containerId: String,
	val containerName: String,
	val running: Boolean,
	val labels: Map<String, String>,
)

class ProxyPortConflictException(
	message: String,
	cause: Throwable? = null,
) : RuntimeException(message, cause)

/**
 * The small Docker surface the lifecycle needs. Keeping it behind an interface
 * lets lifecycle tests run without a Docker daemon.
 */
interface ProxyContainerRuntime {
	fun find(containerName: String): ProxyContainerInfo?
	fun createAndStart(spec: ProxyContainerSpec): ProxyContainerInfo
	fun start(containerId: String)
	fun remove(containerId: String)
	fun listManaged(): List<ProxyContainerInfo>
}
