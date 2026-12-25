package org.proxyma.backend

import com.jayway.jsonpath.JsonPath
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertNotNull
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.BeforeEach
import org.junit.jupiter.api.Test
import org.proxyma.backend.organisation.DefaultProxyConfig
import org.proxyma.backend.organisation.OrganisationRepository
import org.proxyma.backend.proxy.ProxyStatusHandler
import org.proxyma.backend.security.ratelimit.RateLimitService
import org.proxyma.backend.user.UserRepository
import org.springframework.beans.factory.annotation.Autowired
import org.springframework.http.HttpHeaders
import org.springframework.http.MediaType
import org.springframework.jdbc.core.JdbcTemplate
import org.springframework.test.web.servlet.MockMvc
import org.springframework.test.web.servlet.MvcResult
import org.springframework.test.web.servlet.request.MockHttpServletRequestBuilder
import org.springframework.test.web.servlet.request.MockMvcRequestBuilders.get
import org.springframework.test.web.servlet.request.MockMvcRequestBuilders.post
import org.springframework.test.web.servlet.request.MockMvcRequestBuilders.put
import org.springframework.test.web.servlet.result.MockMvcResultMatchers.header
import org.springframework.test.web.servlet.result.MockMvcResultMatchers.jsonPath
import org.springframework.test.web.servlet.result.MockMvcResultMatchers.status
import tools.jackson.databind.ObjectMapper
import java.time.Clock
import java.util.UUID

class ConfigApiIntegrationTest : IntegrationTestBase() {

	@Autowired
	private lateinit var mockMvc: MockMvc

	@Autowired
	private lateinit var jdbc: JdbcTemplate

	@Autowired
	private lateinit var users: UserRepository

	@Autowired
	private lateinit var organisations: OrganisationRepository

	@Autowired
	private lateinit var defaultConfig: DefaultProxyConfig

	@Autowired
	private lateinit var objectMapper: ObjectMapper

	@Autowired
	private lateinit var clock: Clock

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

	@Test
	fun `get returns the stored default config with pending status and ETag`() {
		val owner = createOwner()
		val orgId = createOrg(owner.token, "Defaults")

		val result = mockMvc.perform(
			get("/api/v1/orgs/$orgId/config")
				.header(HttpHeaders.AUTHORIZATION, "Bearer ${owner.token}"),
		)
			.andExpect(status().isOk)
			.andExpect(header().string(HttpHeaders.ETAG, "\"1\""))
			.andExpect(jsonPath("$.version").value(1))
			.andExpect(jsonPath("$.published_version").isEmpty)
			.andExpect(jsonPath("$.applied_version").isEmpty)
			.andExpect(jsonPath("$.status").value("pending"))
			.andExpect(jsonPath("$.updated_at").isNotEmpty)
			.andExpect(jsonPath("$.updated_by").isEmpty)
			.andExpect(jsonPath("$.rejection").isEmpty)
			.andExpect(jsonPath("$.config.rate_limit.requests").value(100))
			.andReturn()

		val body = objectMapper.readTree(result.response.contentAsString)
		assertEquals(
			objectMapper.readTree(defaultConfig.documentJson),
			body.get("config"),
		)
	}

	@Test
	fun `config endpoints hide orgs from non-members before preconditions or validation`() {
		val owner = createOwner()
		val orgId = createOrg(owner.token, "Private")
		val outsider = createOwner("outsider")

		mockMvc.perform(
			get("/api/v1/orgs/$orgId/config")
				.header(HttpHeaders.AUTHORIZATION, "Bearer ${outsider.token}"),
		)
			.andExpect(status().isNotFound)
			.andExpect(jsonPath("$.code").value("NOT_FOUND"))

		mockMvc.perform(
			put("/api/v1/orgs/$orgId/config")
				.header(HttpHeaders.AUTHORIZATION, "Bearer ${outsider.token}")
				.contentType(MediaType.APPLICATION_JSON)
				.content("""{"config":{}}"""),
		)
			.andExpect(status().isNotFound)
			.andExpect(jsonPath("$.code").value("NOT_FOUND"))

		mockMvc.perform(
			post("/api/v1/orgs/$orgId/config/validate")
				.header(HttpHeaders.AUTHORIZATION, "Bearer ${outsider.token}")
				.contentType(MediaType.APPLICATION_JSON)
				.content("""{"config":{"trusted_ips":["nope"]}}"""),
		)
			.andExpect(status().isNotFound)
			.andExpect(jsonPath("$.code").value("NOT_FOUND"))

		mockMvc.perform(
			get("/api/v1/orgs/${UUID.randomUUID()}/config")
				.header(HttpHeaders.AUTHORIZATION, "Bearer ${owner.token}"),
		)
			.andExpect(status().isNotFound)
			.andExpect(jsonPath("$.code").value("NOT_FOUND"))

		assertEquals(1, latestVersion(orgId))
		assertEquals(1L, jdbc.queryForObject("SELECT count(*) FROM org_configs WHERE org_id = ?", Long::class.java, orgId))
	}

	@Test
	fun `put requires If-Match and reports stale or malformed preconditions with current version`() {
		val owner = createOwner()
		val orgId = createOrg(owner.token, "Preconditions")
		val body = envelope("""{"rate_limit":{"enabled":true,"requests":42,"per":"minute"},"routes":[]}""")

		mockMvc.perform(
			put("/api/v1/orgs/$orgId/config")
				.header(HttpHeaders.AUTHORIZATION, "Bearer ${owner.token}")
				.contentType(MediaType.APPLICATION_JSON)
				.content(body),
		)
			.andExpect(status().isPreconditionRequired)
			.andExpect(jsonPath("$.code").value("PRECONDITION_REQUIRED"))
			.andExpect(jsonPath("$.status").value(428))

		listOf("\"2\"", "\"99\"", "\"0\"", "\"abc\"", "\"-1\"", "\"1.5\"").forEach { ifMatch ->
			mockMvc.perform(
				put("/api/v1/orgs/$orgId/config")
					.header(HttpHeaders.AUTHORIZATION, "Bearer ${owner.token}")
					.header(HttpHeaders.IF_MATCH, ifMatch)
					.contentType(MediaType.APPLICATION_JSON)
					.content(body),
			)
				.andExpect(status().isPreconditionFailed)
				.andExpect(header().string(HttpHeaders.ETAG, "\"1\""))
				.andExpect(jsonPath("$.code").value("PRECONDITION_FAILED"))
				.andExpect(jsonPath("$.status").value(412))
				.andExpect(jsonPath("$.current_version").value(1))
		}

		assertEquals(1, latestVersion(orgId))
		assertEquals(1L, jdbc.queryForObject("SELECT count(*) FROM org_configs WHERE org_id = ?", Long::class.java, orgId))
	}

	@Test
	fun `valid update saves a canonical user version and identical update is a no-op`() {
		val owner = createOwner()
		val orgId = createOrg(owner.token, "Canonical")
		val firstDocument = """
			{
			  "rate_limit": { "per": "minute", "requests": 42, "enabled": true },
			  "routes": []
			}
		""".trimIndent()

		val saved = mockMvc.perform(
			put("/api/v1/orgs/$orgId/config")
				.header(HttpHeaders.AUTHORIZATION, "Bearer ${owner.token}")
				.header(HttpHeaders.IF_MATCH, "\"1\"")
				.contentType(MediaType.APPLICATION_JSON)
				.content(envelope(firstDocument)),
		)
			.andExpect(status().isAccepted)
			.andExpect(header().string(HttpHeaders.ETAG, "\"2\""))
			.andExpect(header().string(RateLimitService.HEADER_LIMIT, "30"))
			.andExpect(header().string(RateLimitService.HEADER_REMAINING, "29"))
			.andExpect(header().exists(RateLimitService.HEADER_RESET))
			.andExpect(jsonPath("$.version").value(2))
			.andExpect(jsonPath("$.status").value("pending"))
			.andReturn()
		assertTrue(saved.response.contentAsString.contains("\"version\":2"))

		val stored = jdbc.queryForMap(
			"""
			SELECT version, schema_version, document::text AS document, content_hash,
			       source, created_by_user_id, rejected_at, rejection::text AS rejection
			FROM org_configs
			WHERE org_id = ? AND version = 2
			""".trimIndent(),
			orgId,
		)
		assertEquals(2, stored["version"])
		assertEquals(1, stored["schema_version"])
		assertEquals("user", stored["source"])
		assertEquals(owner.userId, stored["created_by_user_id"])
		assertNull(stored["rejected_at"])
		assertNull(stored["rejection"])
		val canonical = """{"rate_limit":{"enabled":true,"per":"minute","requests":42},"routes":[]}"""
		assertEquals(DefaultProxyConfig.sha256(canonical), stored["content_hash"])
		assertEquals(
			objectMapper.readTree(canonical),
			objectMapper.readTree(stored["document"] as String),
		)
		assertEquals(2, latestVersion(orgId))
		assertNull(jdbc.queryForObject(
			"SELECT published_version FROM org_config_state WHERE org_id = ?",
			Int::class.java,
			orgId,
		))

		// Same config with different member order and whitespace is a no-op.
		val equivalent = """{"routes":[],"rate_limit":{"requests":42,"enabled":true,"per":"minute"}}"""
		mockMvc.perform(
			put("/api/v1/orgs/$orgId/config")
				.header(HttpHeaders.AUTHORIZATION, "Bearer ${owner.token}")
				.header(HttpHeaders.IF_MATCH, "\"2\"")
				.contentType(MediaType.APPLICATION_JSON)
				.content(envelope(equivalent)),
		)
			.andExpect(status().isOk)
			.andExpect(header().string(HttpHeaders.ETAG, "\"2\""))
			.andExpect(header().string(RateLimitService.HEADER_REMAINING, "28"))
			.andExpect(jsonPath("$.version").value(2))
			.andExpect(jsonPath("$.status").value("pending"))

		assertEquals(2, latestVersion(orgId))
		assertEquals(2L, jdbc.queryForObject("SELECT count(*) FROM org_configs WHERE org_id = ?", Long::class.java, orgId))

		val fetched = mockMvc.perform(
			get("/api/v1/orgs/$orgId/config")
				.header(HttpHeaders.AUTHORIZATION, "Bearer ${owner.token}"),
		)
			.andExpect(status().isOk)
			.andExpect(header().string(HttpHeaders.ETAG, "\"2\""))
			.andExpect(jsonPath("$.version").value(2))
			.andExpect(jsonPath("$.published_version").isEmpty)
			.andExpect(jsonPath("$.applied_version").isEmpty)
			.andExpect(jsonPath("$.status").value("pending"))
			.andExpect(jsonPath("$.updated_by.user_id").value(owner.userId.toString()))
			.andExpect(jsonPath("$.updated_by.display_name").value("Owner"))
			.andReturn()
		assertEquals(
			objectMapper.readTree(canonical),
			objectMapper.readTree(fetched.response.contentAsString).get("config"),
		)
	}

	@Test
	fun `invalid config is rejected by validate and put without saving`() {
		val owner = createOwner()
		val orgId = createOrg(owner.token, "Validation")
		val invalid = """
			{
			  "routes": [
			    {"id":"dup","match":{"path_prefix":"/a"},"upstream":{"url":"ftp://example.com"}},
			    {"id":"dup","match":{"path_prefix":"/b"},"upstream":{"url":"http://backend:8080"}}
			  ],
			  "trusted_ips": ["not-an-ip"],
			  "detection": {"custom_sequences": [{"name":"bad","type":"hex","value":"zz"}]}
			}
		""".trimIndent()

		val validation = mockMvc.perform(
			post("/api/v1/orgs/$orgId/config/validate")
				.header(HttpHeaders.AUTHORIZATION, "Bearer ${owner.token}")
				.contentType(MediaType.APPLICATION_JSON)
				.content(envelope(invalid)),
		)
			.andExpect(status().isOk)
			.andExpect(jsonPath("$.valid").value(false))
			.andExpect(jsonPath("$.errors.length()").value(5))
			.andReturn()
		val errors = objectMapper.readTree(validation.response.contentAsString).get("errors")
		val byPath = (0 until errors.size()).associate { index ->
			val error = errors.get(index)
			error.get("path").asString() to error.get("message").asString()
		}
		assertEquals("must be a valid http or https URL", byPath["/routes/0/upstream/url"])
		assertEquals("route id must be unique", byPath["/routes/1/id"])
		assertEquals("upstream target is denied by policy", byPath["/routes/1/upstream/url"])
		assertEquals("must be a valid IP address or CIDR range", byPath["/trusted_ips/0"])
		assertEquals("hex value must contain only hex digits", byPath["/detection/custom_sequences/0/value"])

		listOf("""{"config":[]}""", "{}").forEach { body ->
			mockMvc.perform(
				post("/api/v1/orgs/$orgId/config/validate")
					.header(HttpHeaders.AUTHORIZATION, "Bearer ${owner.token}")
					.contentType(MediaType.APPLICATION_JSON)
					.content(body),
			)
				.andExpect(status().isOk)
				.andExpect(jsonPath("$.valid").value(false))
				.andExpect(jsonPath("$.errors[0].path").value(""))
				.andExpect(jsonPath("$.errors[0].message").value("config must be a JSON object"))
		}

		assertEquals(1, latestVersion(orgId))
		assertEquals(1L, jdbc.queryForObject("SELECT count(*) FROM org_configs WHERE org_id = ?", Long::class.java, orgId))

		mockMvc.perform(
			put("/api/v1/orgs/$orgId/config")
				.header(HttpHeaders.AUTHORIZATION, "Bearer ${owner.token}")
				.header(HttpHeaders.IF_MATCH, "\"1\"")
				.contentType(MediaType.APPLICATION_JSON)
				.content(envelope(invalid)),
		)
			.andExpect(status().`is`(422))
			.andExpect(jsonPath("$.code").value("VALIDATION_FAILED"))
			.andExpect(jsonPath("$.status").value(422))
			.andExpect(jsonPath("$.detail").value("The request has 5 problems."))
			.andExpect(jsonPath("$.errors.length()").value(5))

		mockMvc.perform(
			put("/api/v1/orgs/$orgId/config")
				.header(HttpHeaders.AUTHORIZATION, "Bearer ${owner.token}")
				.header(HttpHeaders.IF_MATCH, "\"1\"")
				.contentType(MediaType.APPLICATION_JSON)
				.content("""{"config":[]}"""),
		)
			.andExpect(status().`is`(422))
			.andExpect(jsonPath("$.errors[0].path").value(""))
			.andExpect(jsonPath("$.errors[0].message").value("config must be a JSON object"))

		assertEquals(1, latestVersion(orgId))
		assertEquals(1L, jdbc.queryForObject("SELECT count(*) FROM org_configs WHERE org_id = ?", Long::class.java, orgId))
	}

	@Test
	fun `get status reflects rejection and later application`() {
		val owner = createOwner()
		val orgId = createOrg(owner.token, "Status")
		val document = """{"rate_limit":{"enabled":true,"requests":42,"per":"minute"},"routes":[]}"""
		mockMvc.perform(
			put("/api/v1/orgs/$orgId/config")
				.header(HttpHeaders.AUTHORIZATION, "Bearer ${owner.token}")
				.header(HttpHeaders.IF_MATCH, "\"1\"")
				.contentType(MediaType.APPLICATION_JSON)
				.content(envelope(document)),
		)
			.andExpect(status().isAccepted)

		jdbc.update("UPDATE org_config_state SET published_version = 2 WHERE org_id = ?", orgId)
		val handler = ProxyStatusHandler(organisations, objectMapper, clock)
		val errors = """[{"path":"/routes/0/upstream/url","message":"bad"}]"""
		handler.handleAck(
			"org.$orgId.config.ack",
			"""{"version":2,"status":"rejected","errors":$errors}""".toByteArray(),
		)

		mockMvc.perform(
			get("/api/v1/orgs/$orgId/config")
				.header(HttpHeaders.AUTHORIZATION, "Bearer ${owner.token}"),
		)
			.andExpect(status().isOk)
			.andExpect(header().string(HttpHeaders.ETAG, "\"2\""))
			.andExpect(jsonPath("$.status").value("rejected"))
			.andExpect(jsonPath("$.published_version").value(2))
			.andExpect(jsonPath("$.applied_version").isEmpty)
			.andExpect(jsonPath("$.rejection[0].path").value("/routes/0/upstream/url"))
			.andExpect(jsonPath("$.rejection[0].message").value("bad"))

		handler.handleAck("org.$orgId.config.ack", """{"version":2,"status":"applied"}""".toByteArray())
		mockMvc.perform(
			get("/api/v1/orgs/$orgId/config")
				.header(HttpHeaders.AUTHORIZATION, "Bearer ${owner.token}"),
		)
			.andExpect(status().isOk)
			.andExpect(jsonPath("$.status").value("applied"))
			.andExpect(jsonPath("$.applied_version").value(2))
			.andExpect(jsonPath("$.rejection").isEmpty)
			.andExpect(jsonPath("$.updated_by.user_id").value(owner.userId.toString()))
	}

	@Test
	fun `heartbeat heals a missed applied ack so get config reports applied`() {
		val owner = createOwner()
		val orgId = createOrg(owner.token, "Heartbeat heal")
		val document = """{"rate_limit":{"enabled":true,"requests":42,"per":"minute"},"routes":[]}"""
		mockMvc.perform(
			put("/api/v1/orgs/$orgId/config")
				.header(HttpHeaders.AUTHORIZATION, "Bearer ${owner.token}")
				.header(HttpHeaders.IF_MATCH, "\"1\"")
				.contentType(MediaType.APPLICATION_JSON)
				.content(envelope(document)),
		)
			.andExpect(status().isAccepted)

		// Simulate an ack that was lost after publishing v2, leaving state behind.
		jdbc.update("UPDATE org_config_state SET published_version = 1 WHERE org_id = ?", orgId)
		val handler = ProxyStatusHandler(organisations, objectMapper, clock)
		handler.handleHeartbeat(
			"org.$orgId.heartbeat",
			"""{"config_version":2,"uptime_seconds":10}""".toByteArray(),
		)

		mockMvc.perform(
			get("/api/v1/orgs/$orgId/config")
				.header(HttpHeaders.AUTHORIZATION, "Bearer ${owner.token}"),
		)
			.andExpect(status().isOk)
			.andExpect(header().string(HttpHeaders.ETAG, "\"2\""))
			.andExpect(jsonPath("$.status").value("applied"))
			.andExpect(jsonPath("$.published_version").value(2))
			.andExpect(jsonPath("$.applied_version").value(2))
	}

	@Test
	fun `config writes are limited to 30 per minute per org with budget and retry headers`() {
		val owner = createOwner()
		val orgId = createOrg(owner.token, "Budget")
		val body = envelope("{}")

		mockMvc.perform(
			put("/api/v1/orgs/$orgId/config")
				.header(HttpHeaders.AUTHORIZATION, "Bearer ${owner.token}")
				.header(HttpHeaders.IF_MATCH, "\"1\"")
				.contentType(MediaType.APPLICATION_JSON)
				.content(body),
		)
			.andExpect(status().isAccepted)
			.andExpect(header().string(RateLimitService.HEADER_LIMIT, "30"))
			.andExpect(header().string(RateLimitService.HEADER_REMAINING, "29"))

		for (expectedRemaining in 28 downTo 0) {
			mockMvc.perform(
				put("/api/v1/orgs/$orgId/config")
					.header(HttpHeaders.AUTHORIZATION, "Bearer ${owner.token}")
					.header(HttpHeaders.IF_MATCH, "\"2\"")
					.contentType(MediaType.APPLICATION_JSON)
					.content(body),
			)
				.andExpect(status().isOk)
				.andExpect(header().string(RateLimitService.HEADER_REMAINING, expectedRemaining.toString()))
		}

		mockMvc.perform(
			put("/api/v1/orgs/$orgId/config")
				.header(HttpHeaders.AUTHORIZATION, "Bearer ${owner.token}")
				.header(HttpHeaders.IF_MATCH, "\"2\"")
				.contentType(MediaType.APPLICATION_JSON)
				.content(body),
		)
			.andExpect(status().isTooManyRequests)
			.andExpect(jsonPath("$.code").value("RATE_LIMITED"))
			.andExpect(header().string(RateLimitService.HEADER_LIMIT, "30"))
			.andExpect(header().string(RateLimitService.HEADER_REMAINING, "0"))
			.andExpect(header().exists(RateLimitService.HEADER_RESET))
			.andExpect(header().exists(HttpHeaders.RETRY_AFTER))

		assertEquals(2, latestVersion(orgId))
	}

	private fun createOwner(prefix: String = "owner"): Owner {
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
		return Owner(users.findByEmail(email)!!.id, token)
	}

	private fun createOrg(token: String, name: String): UUID {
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

	private fun latestVersion(orgId: UUID): Int =
		jdbc.queryForObject(
			"SELECT latest_version FROM org_config_state WHERE org_id = ?",
			Int::class.java,
			orgId,
		)!!

	private fun envelope(configJson: String): String = """{"config":$configJson}"""

	private data class Owner(val userId: UUID, val token: String)

	companion object {
		private const val VALID_PASSWORD = "correct horse battery staple"
	}
}
