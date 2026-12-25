package org.proxyma.backend

import com.jayway.jsonpath.JsonPath
import org.junit.jupiter.api.AfterEach
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertNotNull
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.BeforeEach
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.assertThrows
import org.proxyma.backend.auth.RefreshToken
import org.proxyma.backend.auth.RefreshTokenRepository
import org.proxyma.backend.common.api.ApiException
import org.proxyma.backend.config.ProxymaProperties
import org.proxyma.backend.config.StreamProperties
import org.proxyma.backend.organisation.OrgState
import org.proxyma.backend.organisation.OrganisationRepository
import org.proxyma.backend.security.ProxymaPrincipal
import org.proxyma.backend.security.ratelimit.RateLimitService
import org.proxyma.backend.stream.LiveEventBroker
import org.proxyma.backend.stream.LogAction
import org.proxyma.backend.stream.LogEvent
import org.proxyma.backend.stream.OrgStreamService
import org.proxyma.backend.stream.StreamTicketService
import org.proxyma.backend.user.User
import org.proxyma.backend.user.UserRepository
import org.proxyma.backend.user.UserStatus
import org.springframework.beans.factory.annotation.Autowired
import org.springframework.http.HttpHeaders
import org.springframework.http.HttpStatus
import org.springframework.http.MediaType
import org.springframework.jdbc.core.JdbcTemplate
import org.springframework.test.web.servlet.MockMvc
import org.springframework.test.web.servlet.request.MockMvcRequestBuilders.get
import org.springframework.test.web.servlet.request.MockMvcRequestBuilders.post
import org.springframework.test.web.servlet.result.MockMvcResultMatchers.header
import org.springframework.test.web.servlet.result.MockMvcResultMatchers.jsonPath
import org.springframework.test.web.servlet.result.MockMvcResultMatchers.status
import tools.jackson.databind.ObjectMapper
import java.time.Duration
import java.time.Instant
import java.util.UUID

class OrgStreamServiceIntegrationTest : IntegrationTestBase() {

	@Autowired
	private lateinit var mockMvc: MockMvc

	@Autowired
	private lateinit var jdbc: JdbcTemplate

	@Autowired
	private lateinit var organisations: OrganisationRepository

	@Autowired
	private lateinit var users: UserRepository

	@Autowired
	private lateinit var refreshTokens: RefreshTokenRepository

	@Autowired
	private lateinit var broker: LiveEventBroker

	@Autowired
	private lateinit var objectMapper: ObjectMapper

	private val services = mutableListOf<OrgStreamService>()
	private val start = Instant.parse("2026-10-18T14:35:12Z")

	@BeforeEach
	fun cleanDatabase() {
		jdbc.update("DELETE FROM platform_audit")
		jdbc.update("DELETE FROM org_audit_entries")
		jdbc.update("DELETE FROM org_config_state")
		jdbc.update("DELETE FROM org_configs")
		jdbc.update("DELETE FROM bans")
		jdbc.update("DELETE FROM org_memberships")
		jdbc.update("DELETE FROM organisations")
		jdbc.update("DELETE FROM refresh_tokens")
		jdbc.update("DELETE FROM users")
	}

	@AfterEach
	fun shutdownStreams() {
		services.forEach { it.shutdown() }
		services.clear()
	}

	@Test
	fun `ticket is single-use, org-bound and short lived, and invalid filters do not consume it`() {
		val clock = MutableClock(start)
		val service = newService(clock)
		val fixture = fixture(clock)

		val minted = service.mintTicket(fixture.principal, fixture.orgId)
		assertEquals(30, minted.ticket.expiresIn)
		assertEquals(30, minted.decision.limit)
		assertEquals(29, minted.decision.remaining)

		assertStreamUnauthorized { service.open(UUID.randomUUID(), minted.ticket.ticket, null, null, null) }
		val invalidFilter = assertThrows<ApiException> {
			service.open(fixture.orgId, minted.ticket.ticket, listOf("nope"), null, null)
		}
		assertEquals(HttpStatus.BAD_REQUEST, invalidFilter.status)
		assertEquals("INVALID_PARAMETER", invalidFilter.code)
		val invalidStatus = assertThrows<ApiException> {
			service.open(fixture.orgId, minted.ticket.ticket, null, null, "6xx")
		}
		assertEquals(HttpStatus.BAD_REQUEST, invalidStatus.status)
		assertEquals("INVALID_PARAMETER", invalidStatus.code)

		// The rejected attempts did not consume the ticket.
		val emitter = service.open(fixture.orgId, minted.ticket.ticket, null, null, null)
		SseRecorder().initialize(emitter)
		assertStreamUnauthorized { service.open(fixture.orgId, minted.ticket.ticket, null, null, null) }
		assertStreamUnauthorized { service.open(fixture.orgId, null, null, null, null) }

		val expiring = service.mintTicket(fixture.principal, fixture.orgId).ticket.ticket
		clock.advance(Duration.ofSeconds(31))
		assertStreamUnauthorized { service.open(fixture.orgId, expiring, null, null, null) }
	}

	@Test
	fun `ticket minting checks membership and session binding before the budget`() {
		val clock = MutableClock(start)
		val service = newService(clock)
		val fixture = fixture(clock)

		val outsiderId = UUID.randomUUID()
		val outsider = User(
			id = outsiderId,
			email = "outsider-${UUID.randomUUID()}@example.com",
			passwordHash = "x",
			displayName = "Outsider",
		)
		users.saveAndFlush(outsider)
		val outsiderPrincipal = ProxymaPrincipal(
			userId = outsiderId,
			email = outsider.email,
			displayName = outsider.displayName,
			platformAdmin = false,
			sessionId = UUID.randomUUID(),
			tokenVersion = 0,
		)
		val notMember = assertThrows<ApiException> { service.mintTicket(outsiderPrincipal, fixture.orgId) }
		assertEquals(HttpStatus.NOT_FOUND, notMember.status)
		assertEquals("NOT_FOUND", notMember.code)

		val noSession = assertThrows<ApiException> {
			service.mintTicket(fixture.principal.copy(sessionId = null), fixture.orgId)
		}
		assertEquals(HttpStatus.UNAUTHORIZED, noSession.status)
		assertEquals("UNAUTHORIZED", noSession.code)

		repeat(30) { service.mintTicket(fixture.principal, fixture.orgId) }
		val limited = assertThrows<ApiException> { service.mintTicket(fixture.principal, fixture.orgId) }
		assertEquals(HttpStatus.TOO_MANY_REQUESTS, limited.status)
		assertEquals("RATE_LIMITED", limited.code)
		assertEquals("30", limited.headers.getFirst(RateLimitService.HEADER_LIMIT))
		assertEquals("0", limited.headers.getFirst(RateLimitService.HEADER_REMAINING))
		assertNotNull(limited.headers.getFirst(HttpHeaders.RETRY_AFTER))
	}

	@Test
	fun `stream emits filtered logs and status events in SSE format`() {
		val clock = MutableClock(start)
		val service = newService(clock)
		val fixture = fixture(clock)
		val ticket = service.mintTicket(fixture.principal, fixture.orgId).ticket.ticket
		val emitter = service.open(
			fixture.orgId,
			ticket,
			actions = listOf("allowed"),
			ip = "198.51.100.23",
			status = "2xx",
		)
		val recorder = SseRecorder()
		recorder.initialize(emitter)

		broker.publishLog(fixture.orgId, log("match-1", "::ffff:198.51.100.23", 200, LogAction.ALLOWED))
		broker.publishLog(fixture.orgId, log("filtered-action", "198.51.100.23", 200, LogAction.BLOCKED))
		broker.publishLog(fixture.orgId, log("filtered-ip", "198.51.100.24", 200, LogAction.ALLOWED))
		broker.publishLog(fixture.orgId, log("filtered-status", "198.51.100.23", 404, LogAction.ALLOWED))
		broker.publishLog(UUID.randomUUID(), log("other-org", "198.51.100.23", 200, LogAction.ALLOWED))
		broker.publishConfigStatus(
			fixture.orgId,
			version = 8,
			status = "rejected",
			errors = objectMapper.readTree("""[{"path":"/routes/0","message":"bad"}]"""),
		)
		broker.publishConfigStatus(fixture.orgId, version = 9, status = "applied")
		broker.publishProxyStatus(fixture.orgId, "OFFLINE")
		broker.publishProxyStatus(fixture.orgId, "ONLINE", 9)

		val raw = recorder.awaitRaw {
			it.contains("match-1") &&
				it.contains("event:config_status") &&
				it.contains("event:proxy_status") &&
				it.contains("OFFLINE") &&
				it.contains("ONLINE")
		}
		assertFalse(raw.contains("filtered-action"))
		assertFalse(raw.contains("filtered-ip"))
		assertFalse(raw.contains("filtered-status"))
		assertFalse(raw.contains("other-org"))

		val blocks = raw.split("\n\n").filter { it.isNotBlank() }
		val logBlock = blocks.single { it.contains("id:match-1") }
		assertTrue(logBlock.contains("event:log"))
		val logData = objectMapper.readTree(logBlock.lines().first { it.startsWith("data:") }.removePrefix("data:"))
		assertFalse(logData.has("org_id"))
		assertEquals("match-1", logData.get("id").asString())
		assertEquals("allowed", logData.get("action").asString())

		val rejectedBlock = blocks.single { it.contains("\"status\":\"rejected\"") }
		assertTrue(rejectedBlock.contains("event:config_status"))
		assertFalse(rejectedBlock.lines().any { it.startsWith("id:") })
		val rejectedData = objectMapper.readTree(
			rejectedBlock.lines().first { it.startsWith("data:") }.removePrefix("data:"),
		)
		assertEquals(8, rejectedData.get("version").asInt())
		assertEquals("/routes/0", rejectedData.get("errors").get(0).get("path").asString())

		val appliedBlock = blocks.single { it.contains("\"status\":\"applied\"") }
		val appliedData = objectMapper.readTree(
			appliedBlock.lines().first { it.startsWith("data:") }.removePrefix("data:"),
		)
		assertEquals(9, appliedData.get("version").asInt())
		assertFalse(appliedData.has("errors"))

		val offlineBlock = blocks.single { it.contains("\"state\":\"OFFLINE\"") }
		assertTrue(offlineBlock.contains("event:proxy_status"))
		val offlineData = objectMapper.readTree(
			offlineBlock.lines().first { it.startsWith("data:") }.removePrefix("data:"),
		)
		assertFalse(offlineData.has("running_config_version"))

		val onlineBlock = blocks.single { it.contains("\"state\":\"ONLINE\"") }
		val onlineData = objectMapper.readTree(
			onlineBlock.lines().first { it.startsWith("data:") }.removePrefix("data:"),
		)
		assertEquals(9, onlineData.get("running_config_version").asInt())

		// A client disconnect closes the subscription and stops further delivery.
		recorder.triggerCompletion()
		val before = recorder.raw
		broker.publishLog(fixture.orgId, log("after-disconnect", "198.51.100.23", 200, LogAction.ALLOWED))
		Thread.sleep(150)
		assertEquals(before, recorder.raw)
	}

	@Test
	fun `stream sends an initial connected comment so clients open before the first event`() {
		val clock = MutableClock(start)
		val service = newService(clock)
		val fixture = fixture(clock)
		val ticket = service.mintTicket(fixture.principal, fixture.orgId).ticket.ticket
		val emitter = service.open(fixture.orgId, ticket, null, null, null)
		val recorder = SseRecorder()
		recorder.initialize(emitter)

		val initial = recorder.awaitRaw(Duration.ofMillis(500)) { it.contains(":connected") }
		assertTrue(initial.contains(":connected"))
		assertFalse(initial.contains(":heartbeat"))
		assertFalse(initial.contains("event:"))
		assertFalse(recorder.isComplete())
	}

	@Test
	fun `heartbeat comments are sent on the configured interval`() {
		val clock = MutableClock(start)
		val service = newService(
			clock,
			StreamProperties(
				ticketTtl = Duration.ofSeconds(30),
				ticketRateLimitPerMinute = 30,
				revalidateInterval = Duration.ofMillis(20),
				heartbeatInterval = Duration.ofMillis(100),
			),
		)
		val fixture = fixture(clock)
		val ticket = service.mintTicket(fixture.principal, fixture.orgId).ticket.ticket
		val emitter = service.open(fixture.orgId, ticket, null, null, null)
		val recorder = SseRecorder()
		recorder.initialize(emitter)

		Thread.sleep(60)
		assertFalse(recorder.raw.contains(":heartbeat"))

		clock.advance(Duration.ofMillis(100))
		val first = recorder.awaitRaw { it.contains(":heartbeat") }
		assertTrue(first.contains(":heartbeat"))

		clock.advance(Duration.ofMillis(100))
		recorder.awaitRaw { raw -> raw.split(":heartbeat").size - 1 >= 2 }
		assertFalse(recorder.isComplete())
	}

	@Test
	fun `stream closes when the session, membership, account, token or org becomes invalid`() {
		assertStreamCloses("revoked refresh family") { fixture, clock, _ ->
			val token = refreshTokens.findAll().single { it.familyId == fixture.familyId }
			token.revokedAt = clock.instant()
			refreshTokens.saveAndFlush(token)
		}
		assertStreamCloses("removed membership") { fixture, _, _ ->
			jdbc.update("DELETE FROM org_memberships WHERE org_id = ? AND user_id = ?", fixture.orgId, fixture.userId)
		}
		assertStreamCloses("suspended account") { fixture, clock, _ ->
			val user = users.findById(fixture.userId).orElseThrow()
			user.status = UserStatus.SUSPENDED
			user.suspendedAt = clock.instant()
			users.saveAndFlush(user)
		}
		assertStreamCloses("token version bump") { fixture, _, _ ->
			val user = users.findById(fixture.userId).orElseThrow()
			user.tokenVersion += 1
			users.saveAndFlush(user)
		}
		assertStreamCloses("deleting org") { fixture, _, _ ->
			jdbc.update("UPDATE organisations SET state = 'DELETING' WHERE id = ?", fixture.orgId)
		}
		assertStreamCloses("expired refresh family") { _, clock, _ ->
			clock.advance(Duration.ofDays(2))
		}
	}

	@Test
	fun `http ticket and stream endpoints enforce auth, membership, filters and budgets`() {
		val owner = createHttpOwner("stream-owner")
		val outsider = createHttpOwner("stream-outsider")
		val orgId = createHttpOrg(owner.token, "Stream HTTP")

		mockMvc.perform(
			post("/api/v1/orgs/$orgId/stream/ticket")
				.header(HttpHeaders.AUTHORIZATION, "Bearer ${owner.token}"),
		)
			.andExpect(status().isOk)
			.andExpect(header().string(RateLimitService.HEADER_LIMIT, "30"))
			.andExpect(header().string(RateLimitService.HEADER_REMAINING, "29"))
			.andExpect(header().exists(RateLimitService.HEADER_RESET))
			.andExpect(jsonPath("$.ticket").isNotEmpty)
			.andExpect(jsonPath("$.expires_in").value(30))

		mockMvc.perform(
			post("/api/v1/orgs/$orgId/stream/ticket")
				.header(HttpHeaders.AUTHORIZATION, "Bearer ${outsider.token}"),
		)
			.andExpect(status().isNotFound)
			.andExpect(jsonPath("$.code").value("NOT_FOUND"))

		mockMvc.perform(post("/api/v1/orgs/$orgId/stream/ticket"))
			.andExpect(status().isUnauthorized)
			.andExpect(jsonPath("$.code").value("UNAUTHORIZED"))

		// The GET stream route is public; the ticket itself is validated by the service.
		mockMvc.perform(get("/api/v1/orgs/$orgId/stream"))
			.andExpect(status().isUnauthorized)
			.andExpect(jsonPath("$.code").value("UNAUTHORIZED"))

		mockMvc.perform(get("/api/v1/orgs/$orgId/stream").param("ticket", "unknown"))
			.andExpect(status().isUnauthorized)
			.andExpect(jsonPath("$.code").value("UNAUTHORIZED"))

		mockMvc.perform(
			get("/api/v1/orgs/$orgId/stream")
				.param("ticket", "unknown")
				.param("action", "invalid"),
		)
			.andExpect(status().isBadRequest)
			.andExpect(jsonPath("$.code").value("INVALID_PARAMETER"))

		mockMvc.perform(
			get("/api/v1/orgs/$orgId/stream")
				.param("ticket", "unknown")
				.param("status", "6xx"),
		)
			.andExpect(status().isBadRequest)
			.andExpect(jsonPath("$.code").value("INVALID_PARAMETER"))
	}

	private fun assertStreamCloses(
		description: String,
		trigger: (Fixture, MutableClock, OrgStreamService) -> Unit,
	) {
		val clock = MutableClock(start)
		val service = newService(
			clock,
			StreamProperties(
				ticketTtl = Duration.ofSeconds(30),
				ticketRateLimitPerMinute = 30,
				revalidateInterval = Duration.ofMillis(20),
				heartbeatInterval = Duration.ofSeconds(10),
			),
		)
		val fixture = fixture(clock)
		val ticket = service.mintTicket(fixture.principal, fixture.orgId).ticket.ticket
		val emitter = service.open(fixture.orgId, ticket, null, null, null)
		val recorder = SseRecorder()
		recorder.initialize(emitter)
		assertFalse(recorder.isComplete())

		trigger(fixture, clock, service)

		assertTrue(
			recorder.awaitComplete(Duration.ofSeconds(3)),
			"stream was not closed after $description",
		)
		val afterCloseId = "after-close-${UUID.randomUUID()}"
		broker.publishLog(fixture.orgId, log(afterCloseId, "198.51.100.23", 200, LogAction.ALLOWED))
		Thread.sleep(100)
		assertFalse(recorder.raw.contains(afterCloseId), "closed stream received a log after $description")
	}

	private fun newService(
		clock: MutableClock,
		stream: StreamProperties = StreamProperties(
			ticketTtl = Duration.ofSeconds(30),
			ticketRateLimitPerMinute = 30,
			revalidateInterval = Duration.ofMillis(50),
			heartbeatInterval = Duration.ofSeconds(10),
		),
	): OrgStreamService {
		val properties = ProxymaProperties(stream = stream)
		val service = OrgStreamService(
			organisations = organisations,
			users = users,
			refreshTokens = refreshTokens,
			ticketService = StreamTicketService(properties, clock),
			broker = broker,
			rateLimit = RateLimitService(clock),
			properties = properties,
			clock = clock,
		)
		services += service
		return service
	}

	private fun fixture(clock: MutableClock): Fixture {
		val userId = UUID.randomUUID()
		val user = User(
			id = userId,
			email = "stream-${UUID.randomUUID()}@example.com",
			passwordHash = "x",
			displayName = "Stream User",
		)
		users.saveAndFlush(user)

		val orgId = UUID.randomUUID()
		organisations.insertOrganisation(orgId, "Org $orgId", OrgState.STARTING, clock.instant())
		organisations.insertMembership(orgId, userId, "member", clock.instant())

		val familyId = UUID.randomUUID()
		refreshTokens.saveAndFlush(
			RefreshToken(
				userId = userId,
				tokenHash = UUID.randomUUID().toString(),
				familyId = familyId,
				expiresAt = clock.instant().plus(Duration.ofDays(1)),
				familyExpiresAt = clock.instant().plus(Duration.ofDays(30)),
			),
		)
		return Fixture(
			userId = userId,
			orgId = orgId,
			familyId = familyId,
			principal = ProxymaPrincipal(
				userId = userId,
				email = user.email,
				displayName = user.displayName,
				platformAdmin = false,
				sessionId = familyId,
				tokenVersion = user.tokenVersion,
			),
		)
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

	private fun assertStreamUnauthorized(block: () -> Unit) {
		val error = assertThrows<ApiException> { block() }
		assertEquals(HttpStatus.UNAUTHORIZED, error.status)
		assertEquals("UNAUTHORIZED", error.code)
	}

	private fun createHttpOwner(prefix: String): HttpOwner {
		val email = "$prefix-${UUID.randomUUID()}@example.com"
		mockMvc.perform(
			post("/api/v1/auth/register")
				.contentType(MediaType.APPLICATION_JSON)
				.content("""{"email":"$email","display_name":"Owner","password":"$VALID_PASSWORD"}"""),
		).andExpect(status().isCreated)
		val login = mockMvc.perform(
			post("/api/v1/auth/login")
				.contentType(MediaType.APPLICATION_JSON)
				.content("""{"email":"$email","password":"$VALID_PASSWORD"}"""),
		)
			.andExpect(status().isOk)
			.andReturn()
		val token: String = JsonPath.read(login.response.contentAsString, "$.access_token")
		return HttpOwner(token)
	}

	private fun createHttpOrg(token: String, name: String): UUID {
		val result = mockMvc.perform(
			post("/api/v1/orgs")
				.header(HttpHeaders.AUTHORIZATION, "Bearer $token")
				.contentType(MediaType.APPLICATION_JSON)
				.content(objectMapper.writeValueAsString(mapOf("name" to name))),
		)
			.andExpect(status().isCreated)
			.andReturn()
		return UUID.fromString(JsonPath.read(result.response.contentAsString, "$.id"))
	}

	private data class Fixture(
		val userId: UUID,
		val orgId: UUID,
		val familyId: UUID,
		val principal: ProxymaPrincipal,
	)

	private data class HttpOwner(val token: String)

	companion object {
		private const val VALID_PASSWORD = "correct horse battery staple"
	}
}
