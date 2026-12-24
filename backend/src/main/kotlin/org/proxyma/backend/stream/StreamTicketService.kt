package org.proxyma.backend.stream

import org.proxyma.backend.config.ProxymaProperties
import org.springframework.stereotype.Service
import java.security.SecureRandom
import java.time.Clock
import java.time.Instant
import java.util.Base64
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicLong

/**
 * In-memory, single-use SSE tickets. A ticket is bound to the user, org,
 * refresh-token family (`sid`) and token version that requested it, and expires
 * after a short TTL. Only one backend instance is supported, so no shared store
 * is needed.
 */
@Service
class StreamTicketService(
	private val properties: ProxymaProperties,
	private val clock: Clock,
) {

	data class TicketClaims(
		val userId: UUID,
		val orgId: UUID,
		val sessionId: UUID,
		val tokenVersion: Int,
	)

	data class IssuedTicket(
		val ticket: String,
		val expiresInSeconds: Long,
	)

	private data class StoredTicket(
		val claims: TicketClaims,
		val expiresAt: Instant,
	)

	private val random = SecureRandom()
	private val tickets = ConcurrentHashMap<String, StoredTicket>()
	private val issueCount = AtomicLong()

	fun issue(
		userId: UUID,
		orgId: UUID,
		sessionId: UUID,
		tokenVersion: Int,
	): IssuedTicket {
		val now = clock.instant()
		cleanup(now)
		val raw = randomToken()
		val ttl = properties.stream.ticketTtl
		tickets[raw] = StoredTicket(
			claims = TicketClaims(userId, orgId, sessionId, tokenVersion),
			expiresAt = now.plus(ttl),
		)
		return IssuedTicket(raw, ttl.seconds)
	}

	fun consume(rawTicket: String?, orgId: UUID): TicketClaims? {
		if (rawTicket.isNullOrBlank()) {
			return null
		}
		val stored = tickets[rawTicket] ?: return null
		if (stored.claims.orgId != orgId) {
			return null
		}
		// Atomic single-use consume: concurrent requests cannot both win.
		if (!tickets.remove(rawTicket, stored)) {
			return null
		}
		if (!clock.instant().isBefore(stored.expiresAt)) {
			return null
		}
		return stored.claims
	}

	private fun cleanup(now: Instant) {
		if (issueCount.incrementAndGet() % 64 != 0L) {
			return
		}
		tickets.entries.removeIf { (_, stored) -> !stored.expiresAt.isAfter(now) }
	}

	private fun randomToken(): String {
		val bytes = ByteArray(32)
		random.nextBytes(bytes)
		return Base64.getUrlEncoder().withoutPadding().encodeToString(bytes)
	}
}
