package org.proxyma.backend

import com.jayway.jsonpath.JsonPath
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.BeforeEach
import org.junit.jupiter.api.Test
import org.proxyma.backend.auth.RefreshTokenRepository
import org.proxyma.backend.organisation.DefaultProxyConfig
import org.proxyma.backend.user.UserRepository
import org.springframework.beans.factory.annotation.Autowired
import org.springframework.http.HttpHeaders
import org.springframework.http.MediaType
import org.springframework.jdbc.core.JdbcTemplate
import org.springframework.test.web.servlet.MockMvc
import org.springframework.test.web.servlet.MvcResult
import org.springframework.test.web.servlet.request.MockMvcRequestBuilders.get
import org.springframework.test.web.servlet.request.MockMvcRequestBuilders.post
import org.springframework.test.web.servlet.result.MockMvcResultMatchers.jsonPath
import org.springframework.test.web.servlet.result.MockMvcResultMatchers.status
import tools.jackson.databind.ObjectMapper
import java.sql.Timestamp
import java.time.Instant
import java.util.UUID

class OrganisationIntegrationTest : IntegrationTestBase() {

	@Autowired
	private lateinit var mockMvc: MockMvc

	@Autowired
	private lateinit var jdbc: JdbcTemplate

	@Autowired
	private lateinit var users: UserRepository

	@Autowired
	private lateinit var refreshTokens: RefreshTokenRepository

	@Autowired
	private lateinit var defaultConfig: DefaultProxyConfig

	@Autowired
	private lateinit var objectMapper: ObjectMapper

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
	fun `creating an org stores the owner, default config and provisioning state atomically`() {
		val email = uniqueEmail()
		register(email)
		val token = accessToken(login(email))

		val result = mockMvc.perform(
			post("/api/v1/orgs")
				.header(HttpHeaders.AUTHORIZATION, "Bearer $token")
				.contentType(MediaType.APPLICATION_JSON)
				.content("""{"name":"  Acme  "}"""),
		)
			.andExpect(status().isCreated)
			.andExpect(jsonPath("$.name").value("Acme"))
			.andExpect(jsonPath("$.role").value("owner"))
			.andExpect(jsonPath("$.state").value("STARTING"))
			.andExpect(jsonPath("$.created_at").isNotEmpty)
			.andReturn()

		val orgId = UUID.fromString(JsonPath.read(result.response.contentAsString, "$.id"))
		val userId = users.findByEmail(email)!!.id

		val org = jdbc.queryForMap(
			"""
			SELECT name, state, container_id, container_name, proxy_port,
			       last_heartbeat_at, running_config_version
			FROM organisations
			WHERE id = ?
			""".trimIndent(),
			orgId,
		)
		assertEquals("Acme", org["name"])
		assertEquals("STARTING", org["state"])
		assertNull(org["container_id"])
		assertNull(org["container_name"])
		assertNull(org["proxy_port"])
		assertNull(org["last_heartbeat_at"])
		assertNull(org["running_config_version"])

		val membership = jdbc.queryForMap(
			"SELECT role FROM org_memberships WHERE org_id = ? AND user_id = ?",
			orgId,
			userId,
		)
		assertEquals("owner", membership["role"])

		val configs = jdbc.queryForList(
			"""
			SELECT version, schema_version, document::text AS document, content_hash,
			       source, created_by_user_id, rejected_at, rejection
			FROM org_configs
			WHERE org_id = ?
			""".trimIndent(),
			orgId,
		)
		assertEquals(1, configs.size)
		val config = configs.single()
		assertEquals(1, config["version"])
		assertEquals(1, config["schema_version"])
		assertEquals(defaultConfig.contentHash, config["content_hash"])
		assertEquals("default", config["source"])
		assertNull(config["created_by_user_id"])
		assertNull(config["rejected_at"])
		assertNull(config["rejection"])
		assertEquals(
			objectMapper.readTree(defaultConfig.documentJson),
			objectMapper.readTree(config["document"] as String),
		)

		val state = jdbc.queryForMap(
			"""
			SELECT latest_version, published_version, applied_version
			FROM org_config_state
			WHERE org_id = ?
			""".trimIndent(),
			orgId,
		)
		assertEquals(1, state["latest_version"])
		assertNull(state["published_version"])
		assertNull(state["applied_version"])
	}

	@Test
	fun `a user can own only one organisation`() {
		val email = uniqueEmail()
		register(email)
		val token = accessToken(login(email))

		createOrg(token, "Acme")

		mockMvc.perform(
			post("/api/v1/orgs")
				.header(HttpHeaders.AUTHORIZATION, "Bearer $token")
				.contentType(MediaType.APPLICATION_JSON)
				.content("""{"name":"Second"}"""),
		)
			.andExpect(status().isConflict)
			.andExpect(jsonPath("$.code").value("ORG_ALREADY_OWNED"))
			.andExpect(jsonPath("$.status").value(409))

		assertEquals(1L, jdbc.queryForObject("SELECT count(*) FROM organisations", Long::class.java))
	}

	@Test
	fun `an organisation name must be 1 to 64 characters after trimming`() {
		val email = uniqueEmail()
		register(email)
		val token = accessToken(login(email))

		listOf("", "   ", "x".repeat(65)).forEach { name ->
			mockMvc.perform(
				post("/api/v1/orgs")
					.header(HttpHeaders.AUTHORIZATION, "Bearer $token")
					.contentType(MediaType.APPLICATION_JSON)
					.content(objectMapper.writeValueAsString(mapOf("name" to name))),
			)
				.andExpect(status().`is`(422))
				.andExpect(jsonPath("$.code").value("VALIDATION_FAILED"))
				.andExpect(jsonPath("$.errors[0].path").value("/name"))
		}
		assertEquals(0L, jdbc.queryForObject("SELECT count(*) FROM organisations", Long::class.java))

		// Exactly 64 characters is accepted, and surrounding whitespace is not
		// counted against the limit.
		val accepted = "x".repeat(64)
		mockMvc.perform(
			post("/api/v1/orgs")
				.header(HttpHeaders.AUTHORIZATION, "Bearer $token")
				.contentType(MediaType.APPLICATION_JSON)
				.content(objectMapper.writeValueAsString(mapOf("name" to "  $accepted  "))),
		)
			.andExpect(status().isCreated)
			.andExpect(jsonPath("$.name").value(accepted))
	}

	@Test
	fun `list and detail are scoped to memberships and expose the proxy endpoint`() {
		val ownerEmail = uniqueEmail("owner")
		val memberEmail = uniqueEmail("member")
		val outsiderEmail = uniqueEmail("outsider")
		register(ownerEmail)
		register(memberEmail)
		register(outsiderEmail)
		val ownerToken = accessToken(login(ownerEmail))
		val memberToken = accessToken(login(memberEmail))
		val outsiderToken = accessToken(login(outsiderEmail))

		val ownerOrgId = createOrg(ownerToken, "Owner Org")
		val memberOwnOrgId = createOrg(memberToken, "Member Own Org")
		val memberId = users.findByEmail(memberEmail)!!.id
		jdbc.update(
			"INSERT INTO org_memberships (org_id, user_id, role) VALUES (?, ?, 'member')",
			ownerOrgId,
			memberId,
		)

		val heartbeat = Instant.parse("2026-10-18T14:35:12Z")
		jdbc.update(
			"""
			UPDATE organisations
			SET state = 'ONLINE', proxy_port = 20017, last_heartbeat_at = ?,
			    running_config_version = 2
			WHERE id = ?
			""".trimIndent(),
			Timestamp.from(heartbeat),
			ownerOrgId,
		)

		val ownerList = mockMvc.perform(
			get("/api/v1/orgs")
				.header(HttpHeaders.AUTHORIZATION, "Bearer $ownerToken"),
		)
			.andExpect(status().isOk)
			.andExpect(jsonPath("$.items.length()").value(1))
			.andExpect(jsonPath("$.items[0].id").value(ownerOrgId.toString()))
			.andExpect(jsonPath("$.items[0].name").value("Owner Org"))
			.andExpect(jsonPath("$.items[0].role").value("owner"))
			.andExpect(jsonPath("$.items[0].state").value("ONLINE"))
			.andReturn()
		assertTrue(!ownerList.response.contentAsString.contains("Member Own Org"))

		val memberList = mockMvc.perform(
			get("/api/v1/orgs")
				.header(HttpHeaders.AUTHORIZATION, "Bearer $memberToken"),
		)
			.andExpect(status().isOk)
			.andExpect(jsonPath("$.items.length()").value(2))
			.andReturn()
		val items: List<Map<String, Any?>> =
			JsonPath.read(memberList.response.contentAsString, "$.items")
		val roles = items.associate { (it["id"] as String) to it["role"] }
		assertEquals(
			mapOf(ownerOrgId.toString() to "member", memberOwnOrgId.toString() to "owner"),
			roles,
		)

		mockMvc.perform(
			get("/api/v1/orgs/$ownerOrgId")
				.header(HttpHeaders.AUTHORIZATION, "Bearer $ownerToken"),
		)
			.andExpect(status().isOk)
			.andExpect(jsonPath("$.id").value(ownerOrgId.toString()))
			.andExpect(jsonPath("$.role").value("owner"))
			.andExpect(jsonPath("$.state").value("ONLINE"))
			.andExpect(jsonPath("$.proxy.url").value("http://127.0.0.1:20017"))
			.andExpect(jsonPath("$.proxy.last_heartbeat_at").value("2026-10-18T14:35:12Z"))
			.andExpect(jsonPath("$.proxy.running_config_version").value(2))
			.andExpect(jsonPath("$.created_at").isNotEmpty)

		mockMvc.perform(
			get("/api/v1/orgs/$ownerOrgId")
				.header(HttpHeaders.AUTHORIZATION, "Bearer $memberToken"),
		)
			.andExpect(status().isOk)
			.andExpect(jsonPath("$.role").value("member"))

		mockMvc.perform(
			get("/api/v1/orgs/$ownerOrgId")
				.header(HttpHeaders.AUTHORIZATION, "Bearer $outsiderToken"),
		)
			.andExpect(status().isNotFound)
			.andExpect(jsonPath("$.code").value("NOT_FOUND"))

		mockMvc.perform(
			get("/api/v1/orgs/${UUID.randomUUID()}")
				.header(HttpHeaders.AUTHORIZATION, "Bearer $ownerToken"),
		)
			.andExpect(status().isNotFound)
			.andExpect(jsonPath("$.code").value("NOT_FOUND"))

		mockMvc.perform(get("/api/v1/orgs"))
			.andExpect(status().isUnauthorized)
			.andExpect(jsonPath("$.code").value("UNAUTHORIZED"))

		mockMvc.perform(
			get("/api/v1/orgs")
				.header(HttpHeaders.AUTHORIZATION, "Bearer $outsiderToken"),
		)
			.andExpect(status().isOk)
			.andExpect(jsonPath("$.items.length()").value(0))
	}

	@Test
	fun `a newly created org has no proxy url until a port is allocated`() {
		val email = uniqueEmail()
		register(email)
		val token = accessToken(login(email))
		val orgId = createOrg(token, "Pending")

		mockMvc.perform(
			get("/api/v1/orgs/$orgId")
				.header(HttpHeaders.AUTHORIZATION, "Bearer $token"),
		)
			.andExpect(status().isOk)
			.andExpect(jsonPath("$.proxy.url").isEmpty())
			.andExpect(jsonPath("$.proxy.last_heartbeat_at").isEmpty())
			.andExpect(jsonPath("$.proxy.running_config_version").isEmpty())

		val org = jdbc.queryForMap("SELECT state, proxy_port FROM organisations WHERE id = ?", orgId)
		assertEquals("STARTING", org["state"])
		assertNull(org["proxy_port"])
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

	private fun register(email: String) {
		mockMvc.perform(
			post("/api/v1/auth/register")
				.contentType(MediaType.APPLICATION_JSON)
				.content("""{"email":"$email","display_name":"Test User","password":"$VALID_PASSWORD"}"""),
		).andExpect(status().isCreated)
	}

	private fun login(email: String): MvcResult =
		mockMvc.perform(
			post("/api/v1/auth/login")
				.contentType(MediaType.APPLICATION_JSON)
				.content("""{"email":"$email","password":"$VALID_PASSWORD"}"""),
		)
			.andExpect(status().isOk)
			.andReturn()

	private fun accessToken(result: MvcResult): String =
		JsonPath.read(result.response.contentAsString, "$.access_token")

	private fun uniqueEmail(prefix: String = "user") =
		"$prefix-${UUID.randomUUID()}@example.com"

	companion object {
		private const val VALID_PASSWORD = "correct horse battery staple"
	}
}
