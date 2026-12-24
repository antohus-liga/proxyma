package org.proxyma.backend.proxy

import org.proxyma.backend.organisation.OrgCreatedEvent
import org.slf4j.LoggerFactory
import org.springframework.beans.factory.annotation.Qualifier
import org.springframework.boot.autoconfigure.condition.ConditionalOnProperty
import org.springframework.stereotype.Component
import org.springframework.transaction.event.TransactionPhase
import org.springframework.transaction.event.TransactionalEventListener
import java.util.concurrent.Executor

/**
 * Kicks off proxy provisioning after the org creation transaction commits. The
 * HTTP response does not wait for NATS or Docker; failures are retried by the
 * reconciliation loop.
 */
@Component
@ConditionalOnProperty(
	prefix = "proxyma.proxy",
	name = ["background-enabled"],
	havingValue = "true",
	matchIfMissing = true,
)
class OrgCreatedListener(
	private val provisioner: OrgProvisioner,
	@Qualifier("proxyLifecycleExecutor") private val executor: Executor,
) {

	private val log = LoggerFactory.getLogger(javaClass)

	@TransactionalEventListener(phase = TransactionPhase.AFTER_COMMIT, fallbackExecution = true)
	fun onOrgCreated(event: OrgCreatedEvent) {
		try {
			executor.execute {
				try {
					provisioner.provision(event.orgId)
				} catch (ex: Exception) {
					log.warn(
						"Initial proxy provisioning failed for org {}; reconciliation will retry: {}",
						event.orgId,
						ex.message,
					)
				}
			}
		} catch (ex: RuntimeException) {
			log.warn("Could not queue proxy provisioning for org {}: {}", event.orgId, ex.message)
		}
	}
}
