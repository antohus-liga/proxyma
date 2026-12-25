package org.proxyma.backend

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertNotNull
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import org.proxyma.backend.stream.LiveEventBroker
import org.proxyma.backend.stream.LogFilters
import org.proxyma.backend.stream.LogIngestionHandler
import org.proxyma.backend.stream.StreamEvent
import tools.jackson.databind.ObjectMapper
import tools.jackson.databind.node.ObjectNode
import java.util.UUID
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit

class LogIngestionHandlerTest {

	private val mapper = ObjectMapper()

	@Test
	fun `valid log is normalized with org derived from subject and payload org ignored`() {
		val broker = LiveEventBroker(mapper)
		val orgA = UUID.randomUUID()
		val orgB = UUID.randomUUID()
		val eventsA = Receiver(broker, orgA)
		val eventsB = Receiver(broker, orgB)
		val handler = LogIngestionHandler(broker, mapper)

		val payload = BASE.replace("b7a1e2d4-0000-0000-0000-000000000000", orgB.toString())
		handler.handle("org.$orgA.logs", payload.toByteArray())

		val event = eventsA.poll()
		assertNotNull(event)
		assertEquals("log", event!!.event)
		assertEquals("01JA7Y6Z8K5Q3V4M2N1P0R9S8T", event.id)
		val data = mapper.readTree(event.data)
		assertEquals(
			setOf(
				"id", "timestamp", "client_ip", "method", "path", "status",
				"upstream", "latency_ms", "action", "rule", "config_version",
			),
			data.propertyNames().toSet(),
		)
		assertNull(data.get("org_id"))
		assertEquals("allowed", data.get("action").asString())
		assertEquals(200, data.get("status").asInt())
		assertEquals(18, data.get("latency_ms").asLong())
		assertEquals(7, data.get("config_version").asLong())
		assertNull(eventsB.poll(150))

		// A payload without org_id is also accepted; the subject remains authoritative.
		val noOrgId = payload(mapper) { it.remove("org_id") }
		assertTrue(noOrgId.size < LogIngestionHandler.MAX_LOG_BYTES)
		handler.handle("org.$orgA.logs", noOrgId)
		assertEquals("01JA7Y6Z8K5Q3V4M2N1P0R9S8T", eventsA.poll()!!.id)
	}

	@Test
	fun `all accepted actions and exact field limits are normalized`() {
		val broker = LiveEventBroker(mapper)
		val org = UUID.randomUUID()
		val receiver = Receiver(broker, org)
		val handler = LogIngestionHandler(broker, mapper)

		val accepted = listOf(
			payload(mapper) { it.put("id", "a".repeat(64)); it.put("action", "allowed") },
			payload(mapper) { it.put("id", "valid_rate_limited"); it.put("action", "rate_limited") },
			payload(mapper) { it.put("id", "valid_blocked"); it.put("action", "blocked") },
			payload(mapper) { it.put("id", "valid_malicious"); it.put("action", "malicious") },
			payload(mapper) { it.put("method", "ABCDEFGHIJKLMNOP") },
			payload(mapper) { it.put("path", "p".repeat(2048)) },
			payload(mapper) { it.put("upstream", "u".repeat(64)) },
			payload(mapper) { it.put("rule", "r".repeat(128)) },
			payload(mapper) { it.put("client_ip", "2001:db8:85a3::8a2e:370:7334") },
			payload(mapper) { it.put("timestamp", "2026-10-18T14:35:12+02:00") },
			payload(mapper) { it.put("status", 599) },
		)
		accepted.forEach { handler.handle("org.$org.logs", it) }

		repeat(accepted.size) {
			assertNotNull(receiver.poll())
		}
		assertNull(receiver.poll(100))
	}

	@Test
	fun `malformed subjects and malformed payloads are dropped without publishing`() {
		val broker = LiveEventBroker(mapper)
		val org = UUID.randomUUID()
		val receiver = Receiver(broker, org)
		val handler = LogIngestionHandler(broker, mapper)

		val badSubjects = listOf(
			"org.${org.toString().uppercase()}.logs",
			"org.$org.logs.extra",
			"org.${org.toString().replace("-", "")}.logs",
			"evil.org.$org.logs",
			"org.$org.heartbeat",
			"",
		)
		badSubjects.forEach { handler.handle(it, payload(mapper) { it.put("id", "badsub") }) }

		val badPayloads = listOf(
			ByteArray(0),
			byteArrayOf(0xC3.toByte()),
			"not json".toByteArray(),
			"[]".toByteArray(),
			"\"text\"".toByteArray(),
			"null".toByteArray(),
			"$BASE {}".toByteArray(),
			(BASE.dropLast(1) + ""","id":"duplicate"}""").toByteArray(),
			payload(mapper) { it.put("extra", true) },
		)
		badPayloads.forEach { handler.handle("org.$org.logs", it) }

		handler.handle("org.$org.logs", payload(mapper) { it.put("id", "SENTINEL") })
		val first = receiver.poll()
		assertNotNull(first)
		assertEquals("SENTINEL", first!!.id)
		assertNull(receiver.poll(150))
	}

	@Test
	fun `field type, range, length and required checks reject invalid entries`() {
		val broker = LiveEventBroker(mapper)
		val org = UUID.randomUUID()
		val receiver = Receiver(broker, org)
		val handler = LogIngestionHandler(broker, mapper)

		val invalid = mutableListOf<ByteArray>()
		listOf(
			"id", "timestamp", "client_ip", "method", "path", "status",
			"upstream", "latency_ms", "action", "rule", "config_version",
		).forEach { field ->
			invalid += payload(mapper) { it.remove(field) }
		}
		val invalidFieldValues: List<ByteArray> = listOf(
			payload(mapper) { it.put("id", "") },
			payload(mapper) { it.put("id", 123) },
			payload(mapper) { it.put("id", "x".repeat(65)) },
			payload(mapper) { it.put("id", "bad/id") },
			payload(mapper) { it.put("id", "with space") },
			payload(mapper) { it.put("id", "é") },
			payload(mapper) { it.put("timestamp", "not-a-time") },
			payload(mapper) { it.put("timestamp", "x".repeat(65)) },
			payload(mapper) { it.put("client_ip", "example.com") },
			payload(mapper) { it.put("client_ip", "999.1.1.1") },
			payload(mapper) { it.put("client_ip", " 198.51.100.23") },
			payload(mapper) { it.put("method", "") },
			payload(mapper) { it.put("method", "m".repeat(17)) },
			payload(mapper) { it.put("path", "p".repeat(2049)) },
			payload(mapper) { it.put("status", 99) },
			payload(mapper) { it.put("status", 600) },
			payload(mapper) { it.put("status", 200.5) },
			payload(mapper) { it.put("status", "200") },
			payload(mapper) { it.put("upstream", "u".repeat(65)) },
			payload(mapper) { it.put("latency_ms", -1) },
			payload(mapper) { it.put("latency_ms", 1.5) },
			payload(mapper) { it.put("latency_ms", "18") },
			payload(mapper) { it.put("action", "deny") },
			payload(mapper) { it.put("rule", "r".repeat(129)) },
			payload(mapper) { it.put("config_version", -1) },
			payload(mapper) { it.put("config_version", 1.5) },
			payload(mapper) { it.put("config_version", "7") },
		)
		invalid.addAll(invalidFieldValues)

		invalid.forEach { handler.handle("org.$org.logs", it) }

		handler.handle("org.$org.logs", payload(mapper) { it.put("id", "SENTINEL") })
		val first = receiver.poll(2000)
		assertNotNull(first)
		assertEquals("SENTINEL", first!!.id, "an invalid payload was accepted")
		assertNull(receiver.poll(150))
	}

	@Test
	fun `the 8 KiB size limit is inclusive and oversized entries are dropped`() {
		val broker = LiveEventBroker(mapper)
		val org = UUID.randomUUID()
		val receiver = Receiver(broker, org)
		val handler = LogIngestionHandler(broker, mapper)

		val exact = boundaryPayload(LogIngestionHandler.MAX_LOG_BYTES)
		assertEquals(LogIngestionHandler.MAX_LOG_BYTES, exact.size)
		handler.handle("org.$org.logs", exact)
		assertEquals("boundary", receiver.poll()!!.id)

		val oversized = boundaryPayload(LogIngestionHandler.MAX_LOG_BYTES + 1)
		assertEquals(LogIngestionHandler.MAX_LOG_BYTES + 1, oversized.size)
		handler.handle("org.$org.logs", oversized)
		assertNull(receiver.poll(150))

		handler.handle("org.$org.logs", payload(mapper) { it.put("id", "SENTINEL") })
		assertEquals("SENTINEL", receiver.poll()!!.id)
		assertNull(receiver.poll(100))
	}

	private fun payload(mapper: ObjectMapper, mutate: (ObjectNode) -> Unit): ByteArray {
		val node = mapper.readTree(BASE) as ObjectNode
		mutate(node)
		return mapper.writeValueAsBytes(node)
	}

	private fun boundaryPayload(totalBytes: Int): ByteArray {
		val skeleton = BASE.replace(
			"01JA7Y6Z8K5Q3V4M2N1P0R9S8T",
			"boundary",
		).replace(
			"\"org_id\":\"b7a1e2d4-0000-0000-0000-000000000000\"",
			"\"org_id\":\"\"",
		)
		val padding = totalBytes - skeleton.toByteArray(Charsets.UTF_8).size
		require(padding >= 0)
		val filled = skeleton.replace(
			"\"org_id\":\"\"",
			"\"org_id\":\"${"x".repeat(padding)}\"",
		)
		return filled.toByteArray(Charsets.UTF_8)
	}

	private class Receiver(
		broker: LiveEventBroker,
		orgId: UUID,
	) {
		private val queue = LinkedBlockingQueue<StreamEvent>()
		private val subscription = broker.subscribe(
			orgId = orgId,
			filters = LogFilters.NONE,
			onEvent = { queue.offer(it) },
			onOverflow = {},
		)

		fun poll(timeoutMillis: Long = 2000): StreamEvent? =
			queue.poll(timeoutMillis, TimeUnit.MILLISECONDS)

		fun close() = subscription.close()
	}

	companion object {
		private const val BASE =
			"""{"id":"01JA7Y6Z8K5Q3V4M2N1P0R9S8T","org_id":"b7a1e2d4-0000-0000-0000-000000000000","timestamp":"2026-10-18T14:35:12.482Z","client_ip":"198.51.100.23","method":"GET","path":"/api/users","status":200,"upstream":"users-api","latency_ms":18,"action":"allowed","rule":"","config_version":7}"""
	}
}
