package org.proxyma.backend.organisation

import org.proxyma.backend.common.api.ApiError
import org.proxyma.backend.config.ProxymaProperties
import org.proxyma.backend.proxy.ProxyContainerSpecFactory
import org.springframework.core.io.ClassPathResource
import org.springframework.stereotype.Component
import tools.jackson.databind.JsonNode
import tools.jackson.databind.ObjectMapper
import java.math.BigDecimal

/**
 * Validates a proxy config document using the shared JSON Schema plus the
 * semantic rules the proxy applies after decoding. The schema resource is a
 * copy of `proxy/schema/config.schema.json`; a test keeps the two identical.
 */
@Component
class ConfigValidator(
	objectMapper: ObjectMapper,
	private val properties: ProxymaProperties,
	specFactory: ProxyContainerSpecFactory,
) {

	private val schema: JsonNode = ClassPathResource("proxy/config.schema.json").inputStream.use { input ->
		objectMapper.readTree(input)
	}

	private val upstreamPolicy: UpstreamPolicy = UpstreamPolicy(
		allowPrivateUpstreams = properties.proxy.allowPrivateUpstreams,
		rewriteLocalhost = true,
		hostGateway = properties.proxy.hostGateway,
		upstreamDeny = specFactory.upstreamDenyList()
			.split(',')
			.map { it.trim() }
			.filter { it.isNotEmpty() },
	)

	fun validate(document: JsonNode): List<ApiError> {
		if (!document.isObject) {
			return listOf(ApiError("", "config must be a JSON object"))
		}
		val schemaErrors = mutableListOf<ApiError>()
		validateSchema(document, schema, "", schemaErrors)
		if (schemaErrors.isNotEmpty()) {
			return schemaErrors
		}
		return semanticErrors(document)
	}

	private fun validateSchema(
		node: JsonNode,
		rawSchema: JsonNode,
		path: String,
		errors: MutableList<ApiError>,
	) {
		val schemaNode = resolveRef(rawSchema)
		val types = allowedTypes(schemaNode)
		if (types != null && !matchesOneOfTypes(node, types)) {
			errors += ApiError(path, typeMismatchMessage(path, types))
			return
		}

		val enumNode = schemaNode.get("enum")
		if (enumNode != null && enumNode.isArray) {
			val accepted = (0 until enumNode.size()).map { enumNode.get(it) }
			if (accepted.none { it == node }) {
				val choices = accepted.joinToString(", ") { it.toString() }
				errors += ApiError(path, "must be one of: $choices")
			}
		}

		if (node.isObject) {
			validateObject(node, schemaNode, path, errors)
		} else if (node.isArray) {
			validateArray(node, schemaNode, path, errors)
		} else if (node.isString) {
			validateString(node.asString(), schemaNode, path, errors)
		} else if (node.isNumber) {
			validateNumber(node, schemaNode, path, errors)
		}
	}

	private fun validateObject(
		node: JsonNode,
		schemaNode: JsonNode,
		path: String,
		errors: MutableList<ApiError>,
	) {
		val required = schemaNode.get("required")
		if (required != null && required.isArray) {
			for (index in 0 until required.size()) {
				val name = required.get(index).asString()
				if (node.get(name) == null) {
					errors += ApiError(
						joinPointer(path, name),
						"missing required field `$name`",
					)
				}
			}
		}

		val propertiesNode = schemaNode.get("properties")
		val known = mutableSetOf<String>()
		if (propertiesNode != null && propertiesNode.isObject) {
			for (name in propertiesNode.propertyNames()) {
				known += name
				val child = node.get(name) ?: continue
				validateSchema(child, propertiesNode.get(name), joinPointer(path, name), errors)
			}
		}

		val additional = schemaNode.get("additionalProperties")
		if (additional != null && additional.isBoolean && !additional.asBoolean()) {
			for (name in node.propertyNames()) {
				if (name !in known) {
					errors += ApiError(
						joinPointer(path, name),
						"unknown field `$name`",
					)
				}
			}
		}
	}

	private fun validateArray(
		node: JsonNode,
		schemaNode: JsonNode,
		path: String,
		errors: MutableList<ApiError>,
	) {
		val maxItems = intConstraint(schemaNode, "maxItems")
		if (maxItems != null && node.size() > maxItems) {
			errors += ApiError(path, "more than $maxItems items")
		}
		val minItems = intConstraint(schemaNode, "minItems")
		if (minItems != null && node.size() < minItems) {
			errors += ApiError(path, "less than the minimum of $minItems items")
		}
		val items = schemaNode.get("items")
		if (items != null && items.isObject) {
			for (index in 0 until node.size()) {
				validateSchema(node.get(index), items, joinPointer(path, index.toString()), errors)
			}
		}
	}

	private fun validateString(
		value: String,
		schemaNode: JsonNode,
		path: String,
		errors: MutableList<ApiError>,
	) {
		val minLength = intConstraint(schemaNode, "minLength")
		val length = value.codePointCount(0, value.length)
		if (minLength != null && length < minLength) {
			errors += ApiError(path, "less than the minimum of $minLength characters")
		}
		val maxLength = intConstraint(schemaNode, "maxLength")
		if (maxLength != null && length > maxLength) {
			val message = if (path.endsWith("/match/path_prefix")) {
				"must be at most 256 characters"
			} else {
				"greater than the maximum of $maxLength characters"
			}
			errors += ApiError(path, message)
		}
		val pattern = schemaNode.get("pattern")?.takeIf { it.isString }?.asString()
		if (pattern != null) {
			val regex = Regex(pattern)
			val matches = if (pattern.startsWith("^") && pattern.endsWith("$")) {
				regex.matches(value)
			} else {
				regex.containsMatchIn(value)
			}
			if (!matches) {
				val message = when {
					path.startsWith("/routes/") && path.endsWith("/id") ->
						"route id must match [A-Za-z0-9_-]{1,64}"
					path.endsWith("/match/path_prefix") -> "must start with /"
					else -> "must match pattern $pattern"
				}
				errors += ApiError(path, message)
			}
		}
	}

	private fun validateNumber(
		node: JsonNode,
		schemaNode: JsonNode,
		path: String,
		errors: MutableList<ApiError>,
	) {
		val value = node.decimalValue()
		val minimum = decimalConstraint(schemaNode, "minimum")
		if (minimum != null && value < minimum) {
			errors += ApiError(path, rangeMessage(path, "less than the minimum of ${formatNumber(minimum)}"))
		}
		val maximum = decimalConstraint(schemaNode, "maximum")
		if (maximum != null && value > maximum) {
			errors += ApiError(path, rangeMessage(path, "greater than the maximum of ${formatNumber(maximum)}"))
		}
	}

	private fun rangeMessage(path: String, fallback: String): String =
		if (path.endsWith("/ban_seconds")) "must be between 1 and 2592000, or null" else fallback

	private fun typeMismatchMessage(path: String, types: List<String>): String {
		if (path.endsWith("/ban_seconds") && ("integer" in types || "null" in types)) {
			return "must be between 1 and 2592000, or null"
		}
		return "must be of type ${types.joinToString(" or ")}"
	}

	private fun resolveRef(schemaNode: JsonNode): JsonNode {
		val ref = schemaNode.get("\$ref")?.takeIf { it.isString }?.asString() ?: return schemaNode
		if (!ref.startsWith("#/")) {
			return schemaNode
		}
		var current: JsonNode = schema
		ref.removePrefix("#/").split('/').forEach { segment ->
			val decoded = segment.replace("~1", "/").replace("~0", "~")
			current = current.get(decoded) ?: return schemaNode
		}
		return current
	}

	private fun allowedTypes(schemaNode: JsonNode): List<String>? {
		val typeNode = schemaNode.get("type") ?: return null
		return when {
			typeNode.isString -> listOf(typeNode.asString())
			typeNode.isArray -> (0 until typeNode.size()).map { typeNode.get(it).asString() }
			else -> null
		}
	}

	private fun matchesOneOfTypes(node: JsonNode, types: List<String>): Boolean =
		types.any { type ->
			when (type) {
				"object" -> node.isObject
				"array" -> node.isArray
				"string" -> node.isString
				"boolean" -> node.isBoolean
				"integer" -> node.isIntegralNumber
				"number" -> node.isNumber
				"null" -> node.isNull
				else -> false
			}
		}

	private fun intConstraint(schemaNode: JsonNode, key: String): Int? =
		schemaNode.get(key)?.takeIf { it.isIntegralNumber }?.asInt()

	private fun decimalConstraint(schemaNode: JsonNode, key: String): BigDecimal? =
		schemaNode.get(key)?.takeIf { it.isNumber }?.decimalValue()

	private fun formatNumber(value: BigDecimal): String =
		value.stripTrailingZeros().toPlainString()

	private fun semanticErrors(document: JsonNode): List<ApiError> {
		val errors = mutableListOf<ApiError>()

		val routes = document.get("routes")
		if (routes != null && routes.isArray) {
			val seenIds = mutableSetOf<String>()
			for (index in 0 until routes.size()) {
				val route = routes.get(index)
				val id = route.get("id").asString()
				if (!seenIds.add(id)) {
					errors += ApiError("/routes/$index/id", "route id must be unique")
				}
				val methods = route.get("match")?.get("methods")
				if (methods != null && methods.isArray) {
					for (methodIndex in 0 until methods.size()) {
						if (!isValidHttpMethod(methods.get(methodIndex).asString())) {
							errors += ApiError(
								"/routes/$index/match/methods/$methodIndex",
								"must be a valid HTTP method",
							)
						}
					}
				}
				val url = route.get("upstream")!!.get("url")!!.asString()
				when (upstreamPolicy.validateUrl(url)) {
					null -> Unit
					UpstreamPolicy.Error.InvalidUrl ->
						errors += ApiError("/routes/$index/upstream/url", "must be a valid http or https URL")
					UpstreamPolicy.Error.CredentialsNotAllowed ->
						errors += ApiError("/routes/$index/upstream/url", "must not include credentials")
					UpstreamPolicy.Error.Denied ->
						errors += ApiError("/routes/$index/upstream/url", "upstream target is denied by policy")
					UpstreamPolicy.Error.OwnListener ->
						errors += ApiError("/routes/$index/upstream/url", "must not target the proxy listener")
				}
			}
		}

		val trustedIps = document.get("trusted_ips")
		if (trustedIps != null && trustedIps.isArray) {
			for (index in 0 until trustedIps.size()) {
				val raw = trustedIps.get(index).asString()
				if (IpAddresses.parseNetwork(raw) == null) {
					errors += ApiError("/trusted_ips/$index", "must be a valid IP address or CIDR range")
				}
			}
		}

		val sequences = document.get("detection")?.get("custom_sequences")
		if (sequences != null && sequences.isArray) {
			for (index in 0 until sequences.size()) {
				val sequence = sequences.get(index)
				if (sequence.get("type")?.asString() == "hex") {
					val path = "/detection/custom_sequences/$index/value"
					val value = sequence.get("value").asString()
					if (value.toByteArray(Charsets.UTF_8).size % 2 != 0) {
						errors += ApiError(path, "hex value must have an even number of digits")
					} else if (value.any { !it.isAsciiHexDigit() }) {
						errors += ApiError(path, "hex value must contain only hex digits")
					}
				}
			}
		}

		return errors
	}

	private fun Char.isAsciiHexDigit(): Boolean =
		this in '0'..'9' || this in 'a'..'f' || this in 'A'..'F'

	private fun isValidHttpMethod(value: String): Boolean {
		if (value.isEmpty()) return false
		return value.all { char ->
			when (char) {
				'!', '#', '$', '%', '&', '\'', '*', '+', '-', '.', '^', '_', '`', '|', '~' -> true
				else -> char.isLetterOrDigit() && char.code < 128
			}
		}
	}

	private fun joinPointer(base: String, segment: String): String {
		val escaped = segment.replace("~", "~0").replace("/", "~1")
		return if (base.isEmpty()) "/$escaped" else "$base/$escaped"
	}
}
