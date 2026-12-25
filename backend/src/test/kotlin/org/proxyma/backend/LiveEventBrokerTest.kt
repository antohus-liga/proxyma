package org.proxyma.backend

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertNotNull
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import org.proxyma.backend.stream.LiveEventBroker
import org.proxyma.backend.stream.LogAction
import org.proxyma.backend.stream.LogEvent
import org.proxyma.backend.stream.LogFilters
import org.proxyma.backend.stream.StreamEvent
import tools.jackson.databind.ObjectMapper
import java.time.Duration
import java.util.UUID
import java.util.concurrent.CountDownLatch
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger

class LiveEventBrokerTest {

	private val mapper = ObjectMapper()
	private val broker = LiveEventBroker(mapper)

	@Test
	fun `events are scoped per org, filtered server-side and serialized without org id`() {
		val orgA = UUID.randomUUID()
		val orgB = UUID.randomUUID()
		val allowedFilter = LogFilters.parse(listOf("allowed"), "198.51.100.23", "2xx")
		val queueA = LinkedBlockingQueue<StreamEvent>()
		val queueB = LinkedBlockingQueue<StreamEvent>()
		val subscriptionA = broker.subscribe(orgA, allowedFilter, { queueA.offer(it) }, {})
		val subscriptionB = broker.subscribe(orgB, LogFilters.NONE, { queueB.offer(it) }, {})

		broker.publishLog(orgA, log("log-a", "198.51.100.23", 200, LogAction.ALLOWED))
		broker.publishLog(orgA, log("log-filtered", "198.51.100.23", 200, LogAction.BLOCKED))
		broker.publishLog(orgA, log("log-wrong-ip", "198.51.100.24", 200, LogAction.ALLOWED))
		broker.publishLog(orgB, log("log-b", "198.51.100.23", 200, LogAction.ALLOWED))
		broker.publishConfigStatus(orgA, 8, "rejected", mapper.readTree("""[{"path":"/routes/0","message":"bad"}]"""))
		broker.publishProxyStatus(orgA, "OFFLINE")
		broker.publishProxyStatus(orgA, "ONLINE", 8)

		val firstA = queueA.poll(2, TimeUnit.SECONDS)!!
		assertEquals("log", firstA.event)
		assertEquals("log-a", firstA.id)
		val logJson = mapper.readTree(firstA.data)
		assertFalse(logJson.has("org_id"))
		assertEquals("log-a", logJson.get("id").asString())
		assertEquals("allowed", logJson.get("action").asString())
		assertEquals(200, logJson.get("status").asInt())

		val configEvent = queueA.poll(2, TimeUnit.SECONDS)!!
		assertEquals("config_status", configEvent.event)
		assertNull(configEvent.id)
		val configJson = mapper.readTree(configEvent.data)
		assertEquals(8, configJson.get("version").asInt())
		assertEquals("rejected", configJson.get("status").asString())
		assertEquals("/routes/0", configJson.get("errors").get(0).get("path").asString())

		val offlineEvent = queueA.poll(2, TimeUnit.SECONDS)!!
		assertEquals("proxy_status", offlineEvent.event)
		assertNull(offlineEvent.id)
		val offlineJson = mapper.readTree(offlineEvent.data)
		assertEquals("OFFLINE", offlineJson.get("state").asString())
		assertFalse(offlineJson.has("running_config_version"))

		val onlineEvent = queueA.poll(2, TimeUnit.SECONDS)!!
		val onlineJson = mapper.readTree(onlineEvent.data)
		assertEquals("ONLINE", onlineJson.get("state").asString())
		assertEquals(8, onlineJson.get("running_config_version").asInt())

		val eventB = queueB.poll(2, TimeUnit.SECONDS)!!
		assertEquals("log-b", eventB.id)
		// Filtered entries and other orgs' events never reached A or B.
		assertNull(queueA.poll(150, TimeUnit.MILLISECONDS))
		assertNull(queueB.poll(150, TimeUnit.MILLISECONDS))

		subscriptionA.close()
		broker.publishLog(orgA, log("log-after-close", "198.51.100.23", 200, LogAction.ALLOWED))
		assertNull(queueA.poll(150, TimeUnit.MILLISECONDS))
		assertNull(queueB.poll(150, TimeUnit.MILLISECONDS))
		subscriptionB.close()
	}

	@Test
	fun `slow subscriber overflows without blocking publishers and is closed`() {
		val org = UUID.randomUUID()
		val entered = CountDownLatch(1)
		val release = CountDownLatch(1)
		val overflowed = CountDownLatch(1)
		val deliveries = AtomicInteger()
		var subscription: LiveEventBroker.LiveSubscription? = null
		subscription = broker.subscribe(
			orgId = org,
			filters = LogFilters.NONE,
			onEvent = {
				deliveries.incrementAndGet()
				entered.countDown()
				release.await(5, TimeUnit.SECONDS)
			},
			onOverflow = { overflowed.countDown() },
		)
		assertNotNull(subscription)

		broker.publishLog(org, log("slow-first", "198.51.100.23", 200, LogAction.ALLOWED))
		assertTrue(entered.await(2, TimeUnit.SECONDS), "worker did not start")

		val started = System.nanoTime()
		for (index in 0..LiveEventBroker.QUEUE_CAPACITY) {
			broker.publishLog(org, log("slow-$index", "198.51.100.23", 200, LogAction.ALLOWED))
		}
		val elapsed = Duration.ofNanos(System.nanoTime() - started)
		assertTrue(elapsed < Duration.ofSeconds(2), "publishing blocked for $elapsed")
		assertTrue(overflowed.await(2, TimeUnit.SECONDS), "overflow callback was not invoked")

		release.countDown()
		broker.publishLog(org, log("slow-after-overflow", "198.51.100.23", 200, LogAction.ALLOWED))
		Thread.sleep(150)
		assertEquals(1, deliveries.get(), "overflowing subscriber kept receiving events")
		subscription.close()
	}

	private fun log(
		id: String,
		ip: String,
		status: Int,
		action: LogAction,
	) = LogEvent(
		id = id,
		timestamp = "2026-10-18T14:35:12.482Z",
		clientIp = ip,
		method = "GET",
		path = "/api/users",
		status = status,
		upstream = "users-api",
		latencyMs = 18,
		action = action,
		rule = "",
		configVersion = 7,
	)
}
