package org.proxyma.backend.proxy

import org.proxyma.backend.organisation.OrgConfigSavedEvent
import org.slf4j.LoggerFactory
import org.springframework.beans.factory.annotation.Qualifier
import org.springframework.boot.autoconfigure.condition.ConditionalOnProperty
import org.springframework.stereotype.Component
import org.springframework.transaction.event.TransactionPhase
import org.springframework.transaction.event.TransactionalEventListener
import java.util.concurrent.Executor

/**
 * Publishes a saved config to NATS after its PostgreSQL transaction commits.
 * The HTTP response does not wait for NATS; the scheduler retries any failure.
 */
@Component
@ConditionalOnProperty(
	prefix = "proxyma.proxy",
	name = ["background-enabled"],
	havingValue = "true",
	matchIfMissing = true,
)
class OrgConfigSavedListener(
	private val provisioner: OrgProvisioner,
	@Qualifier("proxyLifecycleExecutor") private val executor: Executor,
) {

	private val log = LoggerFactory.getLogger(javaClass)

	@TransactionalEventListener(phase = TransactionPhase.AFTER_COMMIT, fallbackExecution = true)
	fun onConfigSaved(event: OrgConfigSavedEvent) {
		try {
			executor.execute {
				try {
					provisioner.publishPendingConfig(event.orgId)
				} catch (ex: Exception) {
					log.warn(
						"Publishing config v{} for org {} failed; reconciliation will retry: {}",
						event.version,
						event.orgId,
						ex.message,
					)
				}
			}
		} catch (ex: RuntimeException) {
			log.warn("Could not queue config publish for org {}: {}", event.orgId, ex.message)
		}
	}
}
