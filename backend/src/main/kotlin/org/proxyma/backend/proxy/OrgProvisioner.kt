package org.proxyma.backend.proxy

import org.proxyma.backend.config.ProxymaProperties
import org.proxyma.backend.organisation.OrgConfigStateRecord
import org.proxyma.backend.organisation.OrgState
import org.proxyma.backend.organisation.OrganisationRecord
import org.proxyma.backend.organisation.OrganisationRepository
import org.slf4j.LoggerFactory
import org.springframework.stereotype.Service
import java.time.Clock
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap

/**
 * Brings an organisation's proxy to the state persisted in PostgreSQL.
 *
 * Provisioning is idempotent: NATS topology and the per-org consumer are
 * ensured, any unpublished config is published, and a missing container is
 * created and started. Existing running containers are left alone.
 */
@Service
class OrgProvisioner(
	private val organisations: OrganisationRepository,
	private val controlPlane: ProxyControlPlane,
	private val runtime: ProxyContainerRuntime,
	private val specFactory: ProxyContainerSpecFactory,
	private val properties: ProxymaProperties,
	private val clock: Clock,
) {

	private val log = LoggerFactory.getLogger(javaClass)
	private val locks = ConcurrentHashMap<UUID, Any>()

	fun provision(orgId: UUID) {
		synchronized(lockFor(orgId)) {
			val org = organisations.findById(orgId) ?: return
			if (org.state == OrgState.DELETING) {
				return
			}

			ensureControlPlane(orgId)

			val desiredName = ProxyContainerSpecFactory.containerName(orgId)
			val existing = runtime.find(desiredName)
			if (existing != null) {
				requireManagedForOrg(existing, orgId)
				if (existing.running) {
					if (org.containerId != existing.containerId || org.containerName != existing.containerName) {
						organisations.updateContainer(
							orgId,
							existing.containerId,
							existing.containerName,
							org.state,
							clock.instant(),
						)
					}
					return
				}

				try {
					runtime.start(existing.containerId)
				} catch (ex: ProxyPortConflictException) {
					// The old port was stolen while the container was stopped.
					organisations.releaseProxyPort(orgId, clock.instant())
					ensureContainer(org)
					return
				}
				organisations.updateContainer(
					orgId,
					existing.containerId,
					existing.containerName,
					OrgState.STARTING,
					clock.instant(),
				)
				log.info("Restarted existing proxy container {} for org {}", existing.containerId, orgId)
				return
			}

			ensureContainer(org)
		}
	}

	/**
	 * Republish any config version that has not reached the CONFIG stream yet.
	 * This also covers orgs that are already ONLINE when a later slice adds
	 * config editing.
	 */
	fun republishPendingConfigs() {
		val pending = organisations.findPendingPublish()
		if (pending.isEmpty()) {
			return
		}
		controlPlane.ensureTopology()
		pending.forEach { state ->
			synchronized(lockFor(state.orgId)) {
				val org = organisations.findById(state.orgId) ?: return@synchronized
				if (org.state == OrgState.DELETING) {
					return@synchronized
				}
				controlPlane.ensureConfigConsumer(state.orgId)
				publishPendingConfigLocked(state.orgId)
			}
		}
	}

	/**
	 * Publish the latest pending config for one org after a save commits.
	 * Called from the post-commit listener; the scheduler still retries any
	 * failure on its next pass.
	 */
	fun publishPendingConfig(orgId: UUID): Boolean =
		synchronized(lockFor(orgId)) {
			val org = organisations.findById(orgId) ?: return false
			if (org.state == OrgState.DELETING) {
				return false
			}
			controlPlane.ensureTopology()
			controlPlane.ensureConfigConsumer(orgId)
			publishPendingConfigLocked(orgId)
		}

	/**
	 * Remove managed proxy containers whose org no longer exists or is being
	 * deleted. Unlabelled containers are never touched.
	 */
	fun removeOrphanContainers() {
		runtime.listManaged().forEach { info ->
			if (info.labels[ProxyContainerSpecFactory.LABEL_MANAGED] != "true") {
				return@forEach
			}
			val orgId = info.labels[ProxyContainerSpecFactory.LABEL_ORG]
				?.let { raw -> runCatching { UUID.fromString(raw) }.getOrNull() }
			if (orgId == null) {
				runtime.remove(info.containerId)
				return@forEach
			}
			val org = organisations.findById(orgId)
			if (org == null || org.state == OrgState.DELETING) {
				synchronized(lockFor(orgId)) {
					runtime.remove(info.containerId)
				}
			}
		}
	}

	private fun ensureControlPlane(orgId: UUID) {
		controlPlane.ensureTopology()
		controlPlane.ensureConfigConsumer(orgId)
		publishPendingConfigLocked(orgId)
	}

	private fun publishPendingConfigLocked(orgId: UUID): Boolean {
		val state: OrgConfigStateRecord = organisations.findConfigState(orgId) ?: return false
		if (state.publishedVersion != null && state.publishedVersion >= state.latestVersion) {
			return false
		}
		val config = organisations.findConfig(orgId, state.latestVersion)
			?: throw IllegalStateException("Config version ${state.latestVersion} for org $orgId is missing")
		controlPlane.publishConfig(orgId, config.version, config.schemaVersion, config.documentJson)
		organisations.markPublished(orgId, config.version, clock.instant())
		return true
	}

	private fun ensureContainer(org: OrganisationRecord) {
		val excluded = mutableSetOf<Int>()
		while (true) {
			val port = organisations.allocateProxyPort(
				orgId = org.id,
				start = properties.proxy.portStart,
				end = properties.proxy.portEnd,
				excluded = excluded,
				now = clock.instant(),
			) ?: throw IllegalStateException(
				"No free proxy port in range ${properties.proxy.portStart}-${properties.proxy.portEnd} for org ${org.id}",
			)
			val spec = specFactory.create(org.id, port)
			try {
				val info = runtime.createAndStart(spec)
				organisations.updateContainer(
					org.id,
					info.containerId,
					info.containerName,
					OrgState.STARTING,
					clock.instant(),
				)
				log.info(
					"Started proxy container {} for org {} on {}:{}",
					info.containerId,
					org.id,
					spec.bindAddress,
					port,
				)
				return
			} catch (ex: ProxyPortConflictException) {
				excluded += port
				organisations.releaseProxyPort(org.id, clock.instant())
				log.warn(
					"Proxy port {} for org {} is already in use; trying another port",
					port,
					org.id,
				)
			}
		}
	}

	private fun requireManagedForOrg(info: ProxyContainerInfo, orgId: UUID) {
		val managed = info.labels[ProxyContainerSpecFactory.LABEL_MANAGED] == "true"
		val owner = info.labels[ProxyContainerSpecFactory.LABEL_ORG] == orgId.toString()
		if (!managed || !owner) {
			throw IllegalStateException(
				"Container ${info.containerName} exists but is not managed for org $orgId",
			)
		}
	}

	private fun lockFor(orgId: UUID): Any = locks.computeIfAbsent(orgId) { Any() }
}
