package org.proxyma.backend.stream

import org.slf4j.LoggerFactory
import org.springframework.stereotype.Component
import tools.jackson.databind.JsonNode
import tools.jackson.databind.ObjectMapper
import java.util.UUID
import java.util.concurrent.CopyOnWriteArraySet
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

data class StreamEvent(
	val event: String,
	val id: String?,
	val data: String,
)

sealed interface LiveEvent {
	val eventName: String
	val id: String?
	fun data(): Map<String, Any?>
}

data class LogLiveEvent(val log: LogEvent) : LiveEvent {
	override val eventName: String = "log"
	override val id: String = log.id
	override fun data(): Map<String, Any?> = log.toMap()
}

data class ConfigStatusLiveEvent(
	val version: Int,
	val status: String,
	val errors: JsonNode? = null,
) : LiveEvent {
	override val eventName: String = "config_status"
	override val id: String? = null
	override fun data(): Map<String, Any?> = linkedMapOf<String, Any?>(
		"version" to version,
		"status" to status,
	).apply {
		if (errors != null) {
			put("errors", errors)
		}
	}
}

data class ProxyStatusLiveEvent(
	val state: String,
	val runningConfigVersion: Int? = null,
) : LiveEvent {
	override val eventName: String = "proxy_status"
	override val id: String? = null
	override fun data(): Map<String, Any?> = linkedMapOf<String, Any?>(
		"state" to state,
	).apply {
		if (state == "ONLINE" || runningConfigVersion != null) {
			put("running_config_version", runningConfigVersion)
		}
	}
}

/**
 * Bounded in-memory fan-out of live backend events, grouped by organisation.
 *
 * Every subscriber has its own queue and virtual-thread worker, so a slow or
 * disconnected browser cannot block log ingestion or other subscribers. A full
 * queue closes the subscription and calls its overflow callback, which drops
 * the SSE connection instead of buffering without limit.
 */
@Component
class LiveEventBroker(
	private val objectMapper: ObjectMapper,
) {

	private val log = LoggerFactory.getLogger(javaClass)
	private val subscribersByOrg = java.util.concurrent.ConcurrentHashMap<UUID, CopyOnWriteArraySet<Subscriber>>()
	private val subscriberSequence = AtomicLong()

	fun subscribe(
		orgId: UUID,
		filters: LogFilters,
		onEvent: (StreamEvent) -> Unit,
		onOverflow: () -> Unit,
	): LiveSubscription {
		val subscriber = Subscriber(orgId, filters, onEvent, onOverflow)
		subscribersByOrg.computeIfAbsent(orgId) { CopyOnWriteArraySet() }.add(subscriber)
		subscriber.start()
		return LiveSubscription { subscriber.close() }
	}

	fun publishLog(orgId: UUID, log: LogEvent) {
		publish(orgId, LogLiveEvent(log))
	}

	fun publishConfigStatus(
		orgId: UUID,
		version: Int,
		status: String,
		errors: JsonNode? = null,
	) {
		publish(orgId, ConfigStatusLiveEvent(version, status, errors))
	}

	fun publishProxyStatus(
		orgId: UUID,
		state: String,
		runningConfigVersion: Int? = null,
	) {
		publish(orgId, ProxyStatusLiveEvent(state, runningConfigVersion))
	}

	private fun publish(orgId: UUID, event: LiveEvent) {
		val subscribers = subscribersByOrg[orgId] ?: return
		if (subscribers.isEmpty()) {
			return
		}
		val payload = try {
			objectMapper.writeValueAsString(event.data())
		} catch (error: Exception) {
			log.warn("Could not serialize live event {} for org {}: {}", event.eventName, orgId, error.message)
			return
		}
		val streamEvent = StreamEvent(event.eventName, event.id, payload)
		subscribers.forEach { subscriber ->
			if (event is LogLiveEvent && !subscriber.filters.matches(event.log)) {
				return@forEach
			}
			subscriber.offer(streamEvent)
		}
	}

	private fun remove(subscriber: Subscriber) {
		subscribersByOrg[subscriber.orgId]?.remove(subscriber)
	}

	private inner class Subscriber(
		val orgId: UUID,
		val filters: LogFilters,
		private val onEvent: (StreamEvent) -> Unit,
		private val onOverflow: () -> Unit,
	) {
		private val queue = LinkedBlockingQueue<Any>(QUEUE_CAPACITY)
		private val closed = AtomicBoolean(false)
		private val stopMarker = Any()
		private val threadName = "live-stream-${subscriberSequence.incrementAndGet()}"

		fun start() {
			Thread.ofVirtual().name(threadName).start { run() }
		}

		fun offer(event: StreamEvent) {
			if (closed.get()) {
				return
			}
			if (!queue.offer(event)) {
				fail()
			}
		}

		fun close() {
			if (closed.compareAndSet(false, true)) {
				queue.offer(stopMarker)
				remove(this)
			}
		}

		fun fail() {
			if (closed.compareAndSet(false, true)) {
				queue.offer(stopMarker)
				remove(this)
				// Never run the disconnect callback on the publishing thread:
				// completing an SSE response can block on a slow socket lock.
				Thread.ofVirtual().name("live-overflow-$threadName").start {
					runCatching { onOverflow() }
						.onFailure { log.debug("Stream overflow callback failed: {}", it.message) }
				}
			}
		}

		private fun run() {
			try {
				while (!closed.get()) {
					val item = queue.take()
					if (item === stopMarker) {
						break
					}
					if (closed.get()) {
						break
					}
					onEvent(item as StreamEvent)
				}
			} catch (_: InterruptedException) {
				Thread.currentThread().interrupt()
			} catch (error: Exception) {
				log.debug("Live stream subscription failed: {}", error.message)
				fail()
			}
		}
	}

	class LiveSubscription internal constructor(
		private val onClose: () -> Unit,
	) : AutoCloseable {
		override fun close() {
			onClose()
		}
	}

	companion object {
		const val QUEUE_CAPACITY = 256
	}
}
