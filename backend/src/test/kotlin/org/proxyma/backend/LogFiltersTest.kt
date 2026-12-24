package org.proxyma.backend

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertNotNull
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.assertThrows
import org.proxyma.backend.common.api.ApiException
import org.proxyma.backend.organisation.IpAddresses
import org.proxyma.backend.stream.LogAction
import org.proxyma.backend.stream.LogEvent
import org.proxyma.backend.stream.LogFilters
import org.springframework.http.HttpStatus

class LogFiltersTest {

	@Test
	fun `empty filters match every log entry`() {
		val filters = LogFilters.parse(null, null, null)
		assertEquals(LogFilters.NONE, filters)
		assertTrue(filters.matches(log(action = LogAction.MALICIOUS, ip = "2001:db8::1", status = 503)))
	}

	@Test
	fun `actions, canonical IP and status class combine as an AND filter`() {
		val filters = LogFilters.parse(
			actions = listOf("blocked", "rate_limited"),
			ip = "::ffff:198.51.100.23",
			status = "5xx",
		)
		assertEquals(setOf(LogAction.BLOCKED, LogAction.RATE_LIMITED), filters.actions)
		assertEquals(IpAddresses.parseLiteral("198.51.100.23"), filters.ip)
		assertEquals(5, filters.statusClass)
		assertNull(filters.statusCode)

		assertTrue(filters.matches(log(action = LogAction.BLOCKED, ip = "198.51.100.23", status = 503)))
		assertTrue(filters.matches(log(action = LogAction.RATE_LIMITED, ip = "::ffff:198.51.100.23", status = 599)))
		assertFalse(filters.matches(log(action = LogAction.ALLOWED, ip = "198.51.100.23", status = 503)))
		assertFalse(filters.matches(log(action = LogAction.BLOCKED, ip = "198.51.100.24", status = 503)))
		assertFalse(filters.matches(log(action = LogAction.BLOCKED, ip = "198.51.100.23", status = 404)))
	}

	@Test
	fun `status filters accept exact three-digit codes and classes only`() {
		val code = LogFilters.parse(null, null, "404")
		assertEquals(404, code.statusCode)
		assertNull(code.statusClass)
		assertTrue(code.matches(log(status = 404)))
		assertFalse(code.matches(log(status = 405)))

		val classFilter = LogFilters.parse(null, null, "2xx")
		assertEquals(2, classFilter.statusClass)
		assertTrue(classFilter.matches(log(status = 204)))
		assertFalse(classFilter.matches(log(status = 304)))

		listOf("", "20", "2000", "600", "0xx", "6xx", "2XX", "abc").forEach { value ->
			val error = assertThrows<ApiException> { LogFilters.parse(null, null, value) }
			assertEquals(HttpStatus.BAD_REQUEST, error.status)
			assertEquals("INVALID_PARAMETER", error.code)
		}
	}

	@Test
	fun `unknown actions and invalid ips are rejected with invalid parameter`() {
		listOf("deny", "ALLOWED", "", "allowed ").forEach { value ->
			val error = assertThrows<ApiException> {
				LogFilters.parse(listOf("allowed", value), null, null)
			}
			assertEquals(HttpStatus.BAD_REQUEST, error.status)
			assertEquals("INVALID_PARAMETER", error.code)
		}

		listOf("example.com", "999.1.1.1", "198.51.100.23/24", " 198.51.100.23", "").forEach { value ->
			val error = assertThrows<ApiException> { LogFilters.parse(null, value, null) }
			assertEquals(HttpStatus.BAD_REQUEST, error.status)
			assertEquals("INVALID_PARAMETER", error.code)
		}
	}

	@Test
	fun `IPv6 values compare by address rather than spelling`() {
		val filters = LogFilters.parse(null, "2001:0db8:0:0:0:0:0:1", null)
		assertNotNull(filters.ip)
		assertTrue(filters.matches(log(ip = "2001:db8::1")))
		assertFalse(filters.matches(log(ip = "2001:db8::2")))
	}

	private fun log(
		action: LogAction = LogAction.ALLOWED,
		ip: String = "198.51.100.23",
		status: Int = 200,
	) = LogEvent(
		id = "01JA7Y6Z8K5Q3V4M2N1P0R9S8T",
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
