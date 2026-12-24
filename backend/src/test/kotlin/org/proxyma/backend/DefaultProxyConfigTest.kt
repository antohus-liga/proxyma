package org.proxyma.backend

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import org.proxyma.backend.organisation.DefaultProxyConfig
import tools.jackson.databind.ObjectMapper
import java.nio.file.Files
import java.nio.file.Path

class DefaultProxyConfigTest {

	private val objectMapper = ObjectMapper()

	@Test
	fun `backend default inner config matches the proxy fixture`() {
		val fixturePath = listOf(
			Path.of("..", "proxy", "tests", "fixtures", "config", "valid", "new-org-defaults.json"),
			Path.of("proxy", "tests", "fixtures", "config", "valid", "new-org-defaults.json"),
		).firstOrNull { Files.exists(it) }
		assertTrue(fixturePath != null, "proxy new-org-defaults fixture must exist")

		val fixture = objectMapper.readTree(fixturePath!!.toFile())
		val defaults = DefaultProxyConfig(objectMapper)

		assertEquals(1, fixture.get("version").asInt())
		assertEquals(1, fixture.get("schema_version").asInt())
		assertEquals(fixture.get("config"), objectMapper.readTree(defaults.documentJson))
		assertEquals(DefaultProxyConfig.sha256(defaults.documentJson), defaults.contentHash)
	}
}
