package org.proxyma.backend.organisation

import org.springframework.core.io.ClassPathResource
import org.springframework.stereotype.Component
import tools.jackson.databind.ObjectMapper
import java.security.MessageDigest

/**
 * The explicit default proxy document stored as config v1 for every new org.
 * It mirrors the proxy's `new-org-defaults` fixture so the dashboard and the
 * running proxy agree on every optional field.
 */
@Component
class DefaultProxyConfig(
	objectMapper: ObjectMapper,
) {

	val documentJson: String = ClassPathResource("proxy/new-org-defaults.json").inputStream.use { input ->
		val tree = objectMapper.readTree(input)
		require(tree.isObject) { "new-org-defaults.json must contain a JSON object" }
		objectMapper.writeValueAsString(tree)
	}
	val contentHash: String = sha256(documentJson)

	companion object {
		fun sha256(value: String): String =
			MessageDigest.getInstance("SHA-256")
				.digest(value.toByteArray(Charsets.UTF_8))
				.joinToString("") { "%02x".format(it) }
	}
}
