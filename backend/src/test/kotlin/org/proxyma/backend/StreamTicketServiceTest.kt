package org.proxyma.backend

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertNotEquals
import org.junit.jupiter.api.Assertions.assertNotNull
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Test
import org.proxyma.backend.config.ProxymaProperties
import org.proxyma.backend.stream.StreamTicketService
import java.time.Duration
import java.time.Instant
import java.util.UUID

class StreamTicketServiceTest {

	private val clock = MutableClock(Instant.parse("2026-10-18T14:35:12Z"))
	private val service = StreamTicketService(ProxymaProperties(), clock)

	@Test
	fun `token binds user, org, session and token version and is single use`() {
		val userId = UUID.randomUUID()
		val orgId = UUID.randomUUID()
		val otherOrg = UUID.randomUUID()
		val sessionId = UUID.randomUUID()

		val first = service.issue(userId, orgId, sessionId, tokenVersion = 3)
		val second = service.issue(userId, orgId, sessionId, tokenVersion = 3)
		assertEquals(30, first.expiresInSeconds)
		assertNotEquals(first.ticket, second.ticket)

		// A ticket presented for another org is rejected without consuming it.
		assertNull(service.consume(first.ticket, otherOrg))
		val claims = service.consume(first.ticket, orgId)
		assertNotNull(claims)
		assertEquals(StreamTicketService.TicketClaims(userId, orgId, sessionId, 3), claims)
		assertNull(service.consume(first.ticket, orgId))
		assertEquals(StreamTicketService.TicketClaims(userId, orgId, sessionId, 3), service.consume(second.ticket, orgId))
		assertNull(service.consume(second.ticket, orgId))
	}

	@Test
	fun `tickets expire after the configured ttl`() {
		val userId = UUID.randomUUID()
		val orgId = UUID.randomUUID()
		val sessionId = UUID.randomUUID()

		val almostExpired = service.issue(userId, orgId, sessionId, 0)
		clock.advance(Duration.ofSeconds(29))
		assertNotNull(service.consume(almostExpired.ticket, orgId))

		val atDeadline = service.issue(userId, orgId, sessionId, 0)
		clock.advance(Duration.ofSeconds(30))
		assertNull(service.consume(atDeadline.ticket, orgId))

		val gone = service.issue(userId, orgId, sessionId, 0)
		clock.advance(Duration.ofSeconds(31))
		assertNull(service.consume(gone.ticket, orgId))
	}

	@Test
	fun `missing or blank tickets are rejected`() {
		val orgId = UUID.randomUUID()
		assertNull(service.consume(null, orgId))
		assertNull(service.consume("", orgId))
		assertNull(service.consume("   ", orgId))
		assertNull(service.consume("unknown-ticket", orgId))
	}
}
