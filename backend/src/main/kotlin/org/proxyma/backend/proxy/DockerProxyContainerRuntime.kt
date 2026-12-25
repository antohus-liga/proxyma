package org.proxyma.backend.proxy

import com.github.dockerjava.api.DockerClient
import com.github.dockerjava.api.command.InspectContainerResponse
import com.github.dockerjava.api.exception.DockerException
import com.github.dockerjava.api.exception.NotFoundException
import com.github.dockerjava.api.model.Bind
import com.github.dockerjava.api.model.Capability
import com.github.dockerjava.api.model.ExposedPort
import com.github.dockerjava.api.model.InternetProtocol
import com.github.dockerjava.api.model.PortBinding
import com.github.dockerjava.api.model.Ports
import com.github.dockerjava.api.model.RestartPolicy
import org.slf4j.LoggerFactory
import org.springframework.stereotype.Component

/**
 * Docker Engine API implementation of the proxy container runtime.
 *
 * All container parameters come from [ProxyContainerSpec]; this class never
 * accepts an image, command, bind mount, environment entry or capability from
 * a request. Container lookup and orphan cleanup only touch containers carrying
 * the `proxyma.managed=true` label.
 */
@Component
class DockerProxyContainerRuntime(
	private val docker: DockerClient,
) : ProxyContainerRuntime {

	private val log = LoggerFactory.getLogger(javaClass)

	override fun find(containerName: String): ProxyContainerInfo? =
		try {
			docker.inspectContainerCmd(containerName).exec().toInfo()
		} catch (_: NotFoundException) {
			null
		}

	override fun createAndStart(spec: ProxyContainerSpec): ProxyContainerInfo {
		val hostConfig = hostConfig(spec)
		val createdId = try {
			docker.createContainerCmd(spec.image)
				.withName(spec.containerName)
				.withLabels(spec.labels)
				.withEnv(spec.env.entries.map { (key, value) -> "$key=$value" })
				.withExposedPorts(ExposedPort(spec.containerPort, InternetProtocol.TCP))
				.withUser(spec.user)
				.withAttachStdout(true)
				.withAttachStderr(true)
				.withHostConfig(hostConfig)
				.exec()
				.id
		} catch (ex: DockerException) {
			throw mapCreateFailure(ex)
		}

		try {
			docker.startContainerCmd(createdId).exec()
		} catch (ex: DockerException) {
			runCatching { docker.removeContainerCmd(createdId).withForce(true).exec() }
				.onFailure { cleanupError -> log.debug("Failed to clean up container after start error", cleanupError) }
			throw mapStartFailure(ex)
		}

		return ProxyContainerInfo(
			containerId = createdId,
			containerName = spec.containerName,
			running = true,
			labels = spec.labels,
		)
	}

	override fun start(containerId: String) {
		try {
			docker.startContainerCmd(containerId).exec()
		} catch (ex: DockerException) {
			throw mapStartFailure(ex)
		}
	}

	override fun remove(containerId: String) {
		try {
			docker.removeContainerCmd(containerId)
				.withForce(true)
				.withRemoveVolumes(true)
				.exec()
		} catch (_: NotFoundException) {
			// Already gone.
		}
	}

	override fun listManaged(): List<ProxyContainerInfo> =
		docker.listContainersCmd()
			.withShowAll(true)
			.withLabelFilter(mapOf(ProxyContainerSpecFactory.LABEL_MANAGED to "true"))
			.exec()
			.map { container ->
				ProxyContainerInfo(
					containerId = container.id,
					containerName = container.names?.firstOrNull()?.removePrefix("/").orEmpty(),
					running = container.state == "running",
					labels = container.labels ?: emptyMap(),
				)
			}

	private fun hostConfig(spec: ProxyContainerSpec): com.github.dockerjava.api.model.HostConfig {
		val exposedPort = ExposedPort(spec.containerPort, InternetProtocol.TCP)
		val portBinding = PortBinding(
			Ports.Binding.bindIpAndPort(spec.bindAddress, spec.hostPort),
			exposedPort,
		)
		return com.github.dockerjava.api.model.HostConfig.newHostConfig()
			.withNetworkMode(spec.network)
			.withPortBindings(portBinding)
			.withExtraHosts(*spec.extraHosts.toTypedArray())
			.withRestartPolicy(RestartPolicy.unlessStoppedRestart())
			.withReadonlyRootfs(spec.readOnlyRootfs)
			.withCapDrop(Capability.ALL)
			.withSecurityOpts(spec.securityOptions)
			.withTmpFs(spec.tmpfs)
			.withMemory(spec.memoryBytes)
			.withMemorySwap(spec.memorySwapBytes)
			.withNanoCPUs(spec.nanoCpus)
			.withPidsLimit(spec.pidsLimit)
			.withPrivileged(false)
			.withPublishAllPorts(false)
			.withAutoRemove(false)
			// No user-controlled or persisted binds/volumes are added.
			.withBinds(emptyList<Bind>())
	}

	private fun InspectContainerResponse.toInfo(): ProxyContainerInfo =
		ProxyContainerInfo(
			containerId = id,
			containerName = name?.removePrefix("/").orEmpty(),
			running = state?.running == true,
			labels = config?.labels ?: emptyMap(),
		)

	private fun mapCreateFailure(ex: DockerException): RuntimeException {
		val message = ex.message.orEmpty()
		if (isPortConflictMessage(message)) {
			return ProxyPortConflictException("Docker refused the proxy port: $message", ex)
		}
		return ex
	}

	private fun mapStartFailure(ex: DockerException): RuntimeException {
		val message = ex.message.orEmpty()
		if (isPortConflictMessage(message)) {
			return ProxyPortConflictException("Docker refused the proxy port: $message", ex)
		}
		return ex
	}

	private fun isPortConflictMessage(message: String): Boolean {
		val lower = message.lowercase()
		return "port is already allocated" in lower ||
			"address already in use" in lower ||
			"failed programming external connectivity" in lower ||
			"port already in use" in lower ||
			("bind" in lower && "port" in lower && ("in use" in lower || "allocated" in lower))
	}
}
