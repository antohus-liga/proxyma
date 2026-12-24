package org.proxyma.backend.proxy

import org.proxyma.backend.config.ProxymaProperties
import org.proxyma.backend.organisation.OrganisationRepository
import org.proxyma.backend.stream.LiveEventBroker
import org.proxyma.backend.stream.LogIngestionHandler
import org.slf4j.LoggerFactory
import org.springframework.beans.factory.annotation.Autowired
import org.springframework.boot.autoconfigure.condition.ConditionalOnProperty
import org.springframework.boot.context.event.ApplicationReadyEvent
import org.springframework.context.event.EventListener
import org.springframework.scheduling.annotation.Scheduled
import org.springframework.stereotype.Component
import java.time.Clock

/**
 * Bootstraps the NATS side of the lifecycle and periodically reconciles
 * PostgreSQL, NATS and Docker. Every step is retried on the next pass, so a
 * temporarily unavailable NATS or Docker daemon does not crash the backend.
 */
@Component
@ConditionalOnProperty(
	prefix = "proxyma.proxy",
	name = ["background-enabled"],
	havingValue = "true",
	matchIfMissing = true,
)
class ProxyLifecycleScheduler @Autowired constructor(
	private val properties: ProxymaProperties,
	private val controlPlane: ProxyControlPlane,
	private val statusHandler: ProxyStatusHandler,
	private val provisioner: OrgProvisioner,
	private val organisations: OrganisationRepository,
	private val clock: Clock,
	private val logHandler: LogIngestionHandler?,
	private val events: LiveEventBroker?,
) {

	constructor(
		properties: ProxymaProperties,
		controlPlane: ProxyControlPlane,
		statusHandler: ProxyStatusHandler,
		provisioner: OrgProvisioner,
		organisations: OrganisationRepository,
		clock: Clock,
	) : this(properties, controlPlane, statusHandler, provisioner, organisations, clock, null, null)

	private val log = LoggerFactory.getLogger(javaClass)

	@EventListener(ApplicationReadyEvent::class)
	fun onStartup() {
		reconcile()
	}

	@Scheduled(fixedDelayString = "\${proxyma.proxy.reconcile-interval-ms:5000}")
	fun scheduledReconcile() {
		reconcile()
	}

	fun reconcile() {
		val now = clock.instant()

		runCatching {
			controlPlane.ensureTopology()
			controlPlane.ensureSubscriptions(
				onAck = statusHandler::handleAck,
				onHeartbeat = statusHandler::handleHeartbeat,
				onLog = { subject, data -> logHandler?.handle(subject, data) },
			)
		}.onFailure {
			log.warn("NATS control plane is not ready yet: {}", it.message)
		}

		runCatching {
			val offlineIds = organisations.markStaleOfflineIds(
				now.minus(properties.proxy.heartbeatTimeout),
				now,
			)
			offlineIds.forEach { orgId ->
				runCatching { events?.publishProxyStatus(orgId, "OFFLINE") }
					.onFailure { error -> log.warn("Failed to publish offline status for {}: {}", orgId, error.message) }
			}
		}.onFailure {
			log.warn("Failed to mark stale proxies offline: {}", it.message)
		}

		runCatching {
			provisioner.republishPendingConfigs()
		}.onFailure {
			log.warn("Failed to republish pending configs: {}", it.message)
		}

		runCatching {
			organisations.findForReconciliation().forEach { org ->
				runCatching {
					provisioner.provision(org.id)
				}.onFailure { error ->
					log.warn("Failed to reconcile org {}: {}", org.id, error.message)
				}
			}
		}.onFailure {
			log.warn("Failed to load orgs for reconciliation: {}", it.message)
		}

		runCatching {
			provisioner.removeOrphanContainers()
		}.onFailure {
			log.warn("Failed to remove orphan proxy containers: {}", it.message)
		}
	}
}
