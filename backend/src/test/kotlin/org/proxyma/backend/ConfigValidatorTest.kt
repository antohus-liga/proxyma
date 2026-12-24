package org.proxyma.backend

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import org.proxyma.backend.config.ProxymaProperties
import org.proxyma.backend.organisation.ConfigValidator
import org.proxyma.backend.proxy.ProxyContainerSpecFactory
import org.springframework.core.io.ClassPathResource
import tools.jackson.databind.ObjectMapper
import java.nio.file.Files
import java.nio.file.Path

class ConfigValidatorTest {

	private val objectMapper = ObjectMapper()
	private val properties = ProxymaProperties()
	private val validator = ConfigValidator(
		objectMapper,
		properties,
		ProxyContainerSpecFactory(properties),
	)

	@Test
	fun `schema resource matches the proxy schema`() {
		val backendSchema = ClassPathResource("proxy/config.schema.json").inputStream.use { it.readBytes() }
		val proxySchema = Files.readAllBytes(proxyRoot().resolve("schema/config.schema.json"))
		assertTrue(backendSchema.contentEquals(proxySchema), "backend config schema drifted from proxy schema")
	}

	@Test
	fun `valid proxy fixtures are accepted`() {
		val files = Files.list(fixtures("valid")).use { stream ->
			stream.filter { it.fileName.toString().endsWith(".json") }.sorted().toList()
		}
		assertTrue(files.isNotEmpty())
		files.forEach { file ->
			val envelope = objectMapper.readTree(Files.readAllBytes(file))
			val errors = validator.validate(envelope.get("config"))
			assertEquals(emptyList<Any>(), errors, "expected $file to be valid")
		}
	}

	@Test
	fun `invalid proxy fixtures report the same error paths and messages`() {
		val files = Files.list(fixtures("invalid")).use { stream ->
			stream.filter { it.fileName.toString().endsWith(".json") && !it.fileName.toString().endsWith(".expected.json") }
				.sorted()
				.toList()
		}
		assertTrue(files.isNotEmpty())
		files.forEach { file ->
			val envelope = objectMapper.readTree(Files.readAllBytes(file))
			val expectedFile = file.resolveSibling(file.fileName.toString().removeSuffix(".json") + ".expected.json")
			val expected = objectMapper.readTree(Files.readAllBytes(expectedFile)).get("errors")
			val actual = validator.validate(envelope.get("config"))
			assertEquals(expected.size(), actual.size, "error count for $file")
			for (index in 0 until expected.size()) {
				val exp = expected.get(index)
				val act = actual[index]
				assertEquals(exp.get("path").asString(), act.path, "path for $file error $index")
				assertTrue(
					act.message.contains(exp.get("message").asString()),
					"message for $file error $index: '${act.message}' should contain '${exp.get("message").asString()}'",
				)
			}
		}
	}

	@Test
	fun `semantic checks cover duplicate ids, methods, credentials and listener policy`() {
		val document = objectMapper.readTree(
			"""
			{
			  "routes": [
			    {"id":"dup","match":{"path_prefix":"/a","methods":["GET","bad method"]},
			     "upstream":{"url":"http://user:pass@example.com"}},
			    {"id":"dup","match":{"path_prefix":"/b"},
			     "upstream":{"url":"http://backend:8080"}},
			    {"id":"self","match":{"path_prefix":"/c"},
			     "upstream":{"url":"http://localhost:8080"}}
			  ],
			  "trusted_ips": ["203.0.113.10", "10.0.0.0/33"]
			}
			""".trimIndent(),
		)
		val errors = validator.validate(document)
		val byPath = errors.associateBy { it.path }
		assertEquals("route id must be unique", byPath["/routes/1/id"]?.message)
		assertEquals("must be a valid HTTP method", byPath["/routes/0/match/methods/1"]?.message)
		assertEquals("must not include credentials", byPath["/routes/0/upstream/url"]?.message)
		assertEquals("upstream target is denied by policy", byPath["/routes/1/upstream/url"]?.message)
		assertEquals("upstream target is denied by policy", byPath["/routes/2/upstream/url"]?.message)
		assertEquals("must be a valid IP address or CIDR range", byPath["/trusted_ips/1"]?.message)
	}

	private fun proxyRoot(): Path =
		listOf(Path.of("..", "proxy"), Path.of("proxy"))
			.first { Files.isDirectory(it.resolve("schema")) }

	private fun fixtures(kind: String): Path = proxyRoot().resolve("tests/fixtures/config/$kind")
}
