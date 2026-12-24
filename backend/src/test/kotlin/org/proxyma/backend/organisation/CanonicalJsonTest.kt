package org.proxyma.backend.organisation

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Test
import tools.jackson.databind.ObjectMapper

class CanonicalJsonTest {

	private val mapper = ObjectMapper()

	@Test
	fun `canonical encoding sorts keys recursively and normalizes numbers`() {
		val value = mapper.readTree(
			"""
			{
			  "z": [1, 1.0, 2e0, -0, 1.500],
			  "a": { "b": "text", "a": null, "c": true },
			  "m": -0.0
			}
			""".trimIndent(),
		)
		assertEquals(
			"""{"a":{"a":null,"b":"text","c":true},"m":0,"z":[1,1,2,0,1.5]}""",
			CanonicalJson.encode(mapper, value),
		)
	}

	@Test
	fun `different member order and whitespace encode identically`() {
		val first = mapper.readTree("""{"a":1,"b":{"c":2,"d":3}}""")
		val second = mapper.readTree("""{ "b": { "d": 3, "c": 2 }, "a": 1 }""")
		assertEquals(CanonicalJson.encode(mapper, first), CanonicalJson.encode(mapper, second))
	}
}
