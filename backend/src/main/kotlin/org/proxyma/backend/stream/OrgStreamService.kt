package org.proxyma.backend.stream

import jakarta.annotation.PreDestroy
import org.proxyma.backend.auth.RefreshTokenRepository
import org.proxyma.backend.common.api.ApiException
import org.proxyma.backend.config.ProxymaProperties
import org.proxyma.backend.organisation.OrgState
import org.proxyma.backend.organisation.OrganisationRepository
import org.proxyma.backend.security.ProxymaPrincipal
import org.proxyma.backend.security.ratelimit.RateLimitService
import org.proxyma.backend.user.UserRepository
import org.proxyma.backend.user.UserStatus
import org.slf4j.LoggerFactory
import org.springframework.http.HttpStatus
import org.springframework.http.MediaType
import org.springframework.stereotype.Service
import org.springframework.web.servlet.mvc.method.annotation.SseEmitter
import java.time.Clock
import java.time.Duration
import java.time.Instant
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledExecutorService
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong

@Service
class OrgStreamService(
	private val organisations: OrganisationRepository,
	private val users: UserRepository,
	private val refreshTokens: RefreshTokenRepository,
	private val ticketService: StreamTicketService,
	private val broker: LiveEventBroker,
	private val rateLimit: RateLimitService,
	private val properties: ProxymaProperties,
	private val clock: Clock,
) {

	data class MintedTicket(
		val ticket: StreamTicketResponse,
		val decision: RateLimitService.Decision,
	)

	private val log = LoggerFactory.getLogger(javaClass)
	private val activeStreams = ConcurrentHashMap<Long, ActiveStream>()
	private val nextStreamId = AtomicLong()
	private val heartbeatInterval: Duration = properties.stream.heartbeatInterval
		.takeIf { !it.isZero && !it.isNegative }
		?: Duration.ofSeconds(15)
	private val scheduler: ScheduledExecutorService = Executors.newSingleThreadScheduledExecutor { runnable ->
		Thread(runnable, "proxyma-stream-revalidator").apply { isDaemon = true }
	}

	init {
		val tickMillis = minOf(properties.stream.revalidateInterval, heartbeatInterval)
			.toMillis()
			.coerceAtLeast(10L)
		scheduler.scheduleWithFixedDelay(
			{
				runCatching { tick(clock.instant()) }
					.onFailure { error -> log.warn("Live stream revalidation pass failed: {}", error.message) }
			},
			tickMillis,
			tickMillis,
			TimeUnit.MILLISECONDS,
		)
	}

	fun mintTicket(principal: ProxymaPrincipal, orgId: UUID): MintedTicket {
		// Membership comes before rate limiting so an outsider cannot probe or
		// burn the org's ticket budget.
		organisations.findForMember(orgId, principal.userId) ?: throw notFound()
		val sessionId = principal.sessionId ?: throw streamUnauthorized(
			"The access token is missing its session binding.",
		)
		val decision = rateLimit.enforce(
			scope = "stream:ticket",
			subject = principal.userId.toString(),
			limit = properties.stream.ticketRateLimitPerMinute,
			window = Duration.ofMinutes(1),
		)
		val issued = ticketService.issue(
			userId = principal.userId,
			orgId = orgId,
			sessionId = sessionId,
			tokenVersion = principal.tokenVersion,
		)
		return MintedTicket(
			StreamTicketResponse(issued.ticket, issued.expiresInSeconds),
			decision,
		)
	}

	fun open(
		orgId: UUID,
		rawTicket: String?,
		actions: List<String>?,
		ip: String?,
		status: String?,
	): SseEmitter {
		val filters = LogFilters.parse(actions, ip, status)
		val claims = ticketService.consume(rawTicket, orgId) ?: throw streamUnauthorized(
			"The stream ticket is missing, expired or invalid.",
		)
		val now = clock.instant()
		if (!isSessionValid(claims, orgId, now)) {
			throw streamUnauthorized("The stream session is no longer valid.")
		}

		val emitter = SseEmitter(0L)
		val stream = ActiveStream(
			id = nextStreamId.incrementAndGet(),
			orgId = orgId,
			claims = claims,
			emitter = emitter,
			nextHeartbeatAt = now.plus(heartbeatInterval),
		)
		activeStreams[stream.id] = stream
		emitter.onCompletion { closeStream(stream, complete = false) }
		emitter.onTimeout { closeStream(stream, complete = true) }
		emitter.onError { closeStream(stream, complete = false) }

		val subscription = broker.subscribe(
			orgId = orgId,
			filters = filters,
			onEvent = { event -> stream.send(event) },
			onOverflow = {
				log.debug("Closing slow live stream for org {}", orgId)
				closeStream(stream, complete = true)
			},
		)
		stream.attach(subscription)
		// Flush headers immediately so EventSource fires `open` before the first
		// log event or heartbeat. Without an initial frame Spring leaves the
		// response uncommitted, making idle reconnects wait up to one heartbeat.
		stream.sendConnected()
		return emitter
	}

	private fun tick(now: Instant) {
		for (stream in activeStreams.values.toList()) {
			if (stream.isClosed()) {
				activeStreams.remove(stream.id, stream)
				continue
			}
			try {
				if (!isSessionValid(stream.claims, stream.orgId, now)) {
					closeStream(stream, complete = true)
					continue
				}
				if (!now.isBefore(stream.nextHeartbeatAt)) {
					stream.nextHeartbeatAt = now.plus(heartbeatInterval)
					stream.sendHeartbeat()
				}
			} catch (error: Exception) {
				log.warn("Live stream check failed for org {}: {}", stream.orgId, error.message)
			}
		}
	}

	private fun isSessionValid(
		claims: StreamTicketService.TicketClaims,
		orgId: UUID,
		now: Instant,
	): Boolean {
		if (claims.orgId != orgId) {
			return false
		}
		val user = users.findById(claims.userId).orElse(null) ?: return false
		if (user.status != UserStatus.ACTIVE) {
			return false
		}
		if (user.tokenVersion != claims.tokenVersion) {
			return false
		}
		val membership = organisations.findForMember(orgId, claims.userId) ?: return false
		if (membership.organisation.state == OrgState.DELETING) {
			return false
		}
		return refreshTokens.countActiveFamily(claims.sessionId, claims.userId, now) > 0L
	}

	private fun closeStream(stream: ActiveStream, complete: Boolean) {
		val outcome = stream.close()
		if (!outcome.wasOpen) {
			return
		}
		activeStreams.remove(stream.id, stream)
		outcome.subscription?.let { subscription -> runCatching { subscription.close() } }
		if (complete) {
			runCatching { stream.emitter.complete() }
		}
	}

	@PreDestroy
	fun shutdown() {
		activeStreams.values.forEach { closeStream(it, complete = true) }
		scheduler.shutdownNow()
	}

	private inner class ActiveStream(
		val id: Long,
		val orgId: UUID,
		val claims: StreamTicketService.TicketClaims,
		val emitter: SseEmitter,
		@Volatile var nextHeartbeatAt: Instant,
	) {
		private val stateLock = Any()
		private val writeLock = Any()
		@Volatile
		private var closed = false
		private var subscription: LiveEventBroker.LiveSubscription? = null

		fun isClosed(): Boolean = closed

		fun attach(subscription: LiveEventBroker.LiveSubscription) {
			val closeNow = synchronized(stateLock) {
				if (closed) {
					true
				} else {
					this.subscription = subscription
					false
				}
			}
			if (closeNow) {
				runCatching { subscription.close() }
			}
		}

		fun close(): CloseOutcome {
			val subscription: LiveEventBroker.LiveSubscription?
			synchronized(stateLock) {
				if (closed) {
					return CloseOutcome(wasOpen = false, subscription = null)
				}
				closed = true
				subscription = this.subscription
				this.subscription = null
			}
			return CloseOutcome(wasOpen = true, subscription = subscription)
		}

		fun send(event: StreamEvent) {
			val builder = SseEmitter.event().name(event.event)
			if (event.id != null) {
				builder.id(event.id)
			}
			builder.data(event.data, MediaType.APPLICATION_JSON)
			write(builder)
		}

		fun sendHeartbeat() {
			write(SseEmitter.event().comment("heartbeat"))
		}

		fun sendConnected() {
			write(SseEmitter.event().comment("connected"))
		}

		private fun write(builder: SseEmitter.SseEventBuilder) {
			if (closed) {
				return
			}
			try {
				synchronized(writeLock) {
					if (closed) {
						return
					}
					emitter.send(builder)
				}
			} catch (error: Exception) {
				log.debug("Closing live stream for org {} after write failure: {}", orgId, error.message)
				closeStream(this, complete = true)
			}
		}
	}

	private data class CloseOutcome(
		val wasOpen: Boolean,
		val subscription: LiveEventBroker.LiveSubscription?,
	)

	private fun notFound() = ApiException(
		status = HttpStatus.NOT_FOUND,
		code = "NOT_FOUND",
		message = "The requested organisation does not exist.",
	)

	private fun streamUnauthorized(detail: String) = ApiException(
		status = HttpStatus.UNAUTHORIZED,
		code = "UNAUTHORIZED",
		message = detail,
	)
}
